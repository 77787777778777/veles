//! Plugin configuration, read out of the `platforms.atproto` subtree the
//! gateway hands the plugin at `initialize` (its declared config section),
//! plus the app password it asks for over `secret.get` — never a file or an
//! environment the plugin reads itself (a plugin process starts with an
//! empty environment but a short allowlist, and has no secrets source).
//!
//! The knobs are listed for the manifest's `--describe` surface, so the
//! setup UIs and the installer render a form generically.

use serde_json::Value;
use veles_types::knob::Knob;

/// The Jetstream v2 public endpoint (Bluesky's, us-east; no key for the
/// live tail).
pub const JETSTREAM_V2: &str =
    "wss://jetstream.us-east.bsky.network/xrpc/network.bsky.jetstream.subscribeEvents";

/// A legacy Jetstream v1 endpoint: `jetstream{1,2}.{us-east,us-west}…/subscribe`.
fn is_jetstream_v1(url: &str) -> bool {
    url.trim_end_matches('/').ends_with("/subscribe")
}

/// The secret name the bot's app password is declared under (the plugin
/// asks the gateway for exactly this; nothing else is given out).
pub const APP_PASSWORD_SECRET: &str = "ATPROTO_APP_PASSWORD";

/// How the plugin is configured. Everything optional except what makes the
/// platform live: a PDS to post through and a bot identity to gate mentions
/// on. `from_section` returns None (platform skipped) when those are absent.
#[derive(Debug, Clone)]
pub struct AtprotoConfig {
    /// The bot account's DID (`did:plc:…`). The mention-gate matches facets
    /// against the DID, not the handle, because a handle is re-pointable.
    pub bot_did: String,
    /// The bot account's handle, for display and for building outbound
    /// mention facets back.
    pub bot_handle: String,
    /// The PDS base URL we post through and poll notifications on.
    pub pds_url: String,
    /// The operator's DID. Mutuals of this account are the `user` tier; it
    /// is pinned `owner`.
    pub operator_did: String,
    /// Co-operators (`platforms.atproto.co_operators`): further DIDs the
    /// door admits as the operator's own — an account the operator runs,
    /// such as the test account. Admission only: what a co-operator may
    /// DO is its `[acl]` rule (the test account's is an owner held by
    /// ticket, USER 2026-10-11), and its follows never make anyone a
    /// mutual — only the operator's graph does, or whoever holds a
    /// co-operator's password could admit anyone by following them.
    pub co_operators: Vec<String>,
    /// Jetstream v2 `subscribeEvents` endpoint (the network-wide hint lane).
    pub jetstream_url: String,
    /// Whether the Jetstream lane runs at all (a HINT lane — the
    /// authoritative notification poll covers what it misses).
    pub jetstream_enabled: bool,
    /// The local firehose on the co-located vlpds. PLANNED, NOT BUILT.
    pub firehose_url: Option<String>,
    /// App password for the bot session. Resolved via `secret.get`.
    pub app_password: String,
    /// Slow-poll cadence for the authoritative notification lane.
    pub notif_poll_secs: u64,
    /// What a sender who is neither the operator nor a mutual gets.
    /// "ignore" (default) drops them before a turn; "guest" opens the world.
    pub strangers_policy: String,
    /// The PDS's PUBLIC base URL, for the blob links a `/tcl` reply posts.
    pub public_url: Option<String>,
    /// Where a published `/tcl` result is READ (the viewer + short links).
    pub viewer_base: String,
    /// The owner-pointer record NSID that references a hosted `/tcl`
    /// result's blobs (so vlpds's unreferenced-blob sweep keeps them).
    /// Config: `platforms.atproto.record_nsid`; today's value is the live
    /// default.
    pub record_nsid: String,
    /// Automatic alt text (`[platforms.atproto.alt_text]`, `crate::alttext`).
    pub alt_text: crate::alttext::AltSettings,
    /// The networks this plugin serves (`platforms.atproto.networks`),
    /// default `["bluesky"]`. `["delve"]` starts the Town lane and NO
    /// Bluesky lane; `["bluesky","delve"]` runs both. The lane set is what
    /// the adapter starts a notification poll + Jetstream hint for.
    pub networks: Vec<crate::network::Network>,
    /// The Delvetown standing config (`[platforms.atproto.delve]`): the
    /// Town profile fields, the principal DID, the PLC directory. Present
    /// only when the section is given; the Town lane reads it.
    pub delve: Option<DelveConfig>,
    /// The Delvetown group host URL (T7). Default `https://groups.delve.town`;
    /// config `platforms.atproto.delve_group_host` overrides it.
    pub delve_group_host: Option<String>,
    /// The bot's principal for its agent-notes space (T7): the DID whose
    /// authority the notes space sits under. Default: the operator. Config
    /// `platforms.atproto.delve_principal`.
    pub delve_principal: Option<String>,
    /// The confidential OAuth client's metadata URL (C3, §4.7): an https
    /// URL on the PDS host serving the client metadata document. When set,
    /// the bot uses a `private_key_jwt` client (730 d session); when unset,
    /// the public loopback fallback (14 d). Config
    /// `platforms.atproto.delve_oauth_client_metadata`.
    pub delve_oauth_client_metadata: Option<String>,
    /// The confidential client's https redirect (callback page). Default:
    /// `<metadata origin>/oauth/callback`. Config
    /// `platforms.atproto.delve_oauth_redirect`.
    pub delve_oauth_redirect: Option<String>,
}

/// `[platforms.atproto.delve]` — the Town standing config (T2). The
/// profile fields `veles delve profile` writes, the principal DID the
/// ident.link pair names, and the PLC directory the agent-of half reads.
#[derive(Debug, Clone, Default)]
pub struct DelveConfig {
    pub display_name: String,
    pub description: String,
    pub disclosure_url: String,
    /// The principal ("agent of") DID, empty when no pair is configured.
    pub principal_did: String,
    /// The PLC directory base the agent's DID document reads from.
    pub plc_directory: String,
    /// The Town's OWN strangers policy (D6, owner 2026-12-05): "ignore"
    /// (default, fail closed) or "guest" (the world). Never Bluesky's —
    /// `[platforms.atproto] strangers_policy` keeps serving Bluesky only.
    pub strangers_policy: String,
    /// The Town write limits (T4, `[platforms.atproto.delve.limits]`).
    pub limits: crate::limits::LimitsConfig,
}

impl DelveConfig {
    fn from_section(section: &Value) -> Self {
        let get = |k: &str| {
            section
                .get(k)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim()
                .to_string()
        };
        Self {
            display_name: get("display_name"),
            description: get("description"),
            disclosure_url: get("disclosure_url"),
            principal_did: get("principal_did"),
            plc_directory: {
                let d = get("plc_directory");
                if d.is_empty() {
                    "https://plc.directory".to_string()
                } else {
                    d
                }
            },
            strangers_policy: {
                let p = get("strangers_policy");
                if p.is_empty() {
                    "ignore".to_string()
                } else {
                    p
                }
            },
            limits: section
                .get("limits")
                .cloned()
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or_default(),
        }
    }

    /// The profile fields `veles delve profile` writes.
    pub fn profile_fields(&self) -> crate::standing::ProfileFields {
        crate::standing::ProfileFields {
            display_name: self.display_name.clone(),
            description: self.description.clone(),
            disclosure_url: self.disclosure_url.clone(),
        }
    }
}

impl AtprotoConfig {
    /// Build from the `platforms.atproto` subtree the gateway passed at
    /// `initialize`, plus the app password resolved over `secret.get`.
    /// `Ok(None)` = platform skipped (not enabled, or no bot identity);
    /// `Err` = a misconfiguration refused at load (an unrecognized network
    /// key), naming the bad value and the known keys, the way B's
    /// `validate_fallbacks` refuses a bad config rather than silently
    /// dropping it.
    ///
    /// `section` is the value at `platforms.atproto` (an object). The
    /// gateway already gated on `enabled`; a plugin does not re-read it —
    /// it is only spawned when the platform is on.
    pub fn from_section(
        section: &Value,
        app_password: Option<String>,
    ) -> Result<Option<Self>, String> {
        let get = |k: &str| section.get(k).and_then(Value::as_str).map(str::to_string);
        let Some(app_password) = app_password.filter(|p| !p.is_empty()) else {
            return Ok(None);
        };

        let Some(bot_handle) = get("bot_handle") else {
            return Ok(None);
        };
        let pds_url = get("pds_url").unwrap_or_else(|| "http://127.0.0.1:2583".to_string());
        let bot_did = get("bot_did").unwrap_or_default();
        let operator_did = get("operator_did").unwrap_or_default();
        let co_operators: Vec<String> = section
            .get("co_operators")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|d| d.starts_with("did:") && *d != operator_did)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();

        let jetstream_url = match get("jetstream_url") {
            Some(url) if is_jetstream_v1(&url) => {
                tracing::warn!(
                    "platforms.atproto.jetstream_url {url} is Jetstream v1; using {JETSTREAM_V2}"
                );
                JETSTREAM_V2.to_string()
            }
            Some(url) => url,
            None => JETSTREAM_V2.to_string(),
        };
        let jetstream_enabled = section
            .get("jetstream_enabled")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let firehose_url = get("firehose_url");
        let notif_poll_secs = section
            .get("notif_poll_secs")
            .and_then(Value::as_u64)
            .unwrap_or(30);
        let strangers_policy = get("strangers_policy").unwrap_or_else(|| "ignore".to_string());
        let public_url = get("public_url");
        let viewer_base = get("viewer_base")
            .unwrap_or_else(|| "https://7778777.online".to_string())
            .trim_end_matches('/')
            .to_string();
        // The owner-pointer record NSID. Today's value is the live default;
        // a rename is a config edit, not a rebuild.
        let record_nsid =
            get("record_nsid").unwrap_or_else(|| "online.7778777.tcl.output".to_string());
        let alt_text = crate::alttext::AltSettings::from_section(
            section.get("alt_text").unwrap_or(&Value::Null),
        );
        // The lane set: `networks` names the networks to serve; an absent
        // or empty list is the Bluesky lane alone (the historical default).
        // An unrecognized key is REFUSED at load, naming it and the known
        // keys — a typo must not silently run the wrong lane (or none).
        let networks: Vec<crate::network::Network> = match section.get("networks") {
            Some(Value::Array(a)) if !a.is_empty() => {
                let mut nets = Vec::new();
                for item in a {
                    let key = item.as_str().unwrap_or_default();
                    match crate::network::Network::from_key(key) {
                        Some(n) => nets.push(n),
                        None => {
                            return Err(format!(
                                "platforms.atproto.networks: unknown network {key:?} \
                                 (known: bluesky, delve)"
                            ));
                        }
                    }
                }
                nets
            }
            _ => vec![crate::network::Network::BLUESKY],
        };
        let delve = section.get("delve").map(DelveConfig::from_section);
        let delve_group_host = get("delve_group_host");
        let delve_principal = get("delve_principal");
        let delve_oauth_client_metadata = get("delve_oauth_client_metadata");
        let delve_oauth_redirect = get("delve_oauth_redirect");

        Ok(Some(Self {
            bot_did,
            bot_handle,
            pds_url,
            operator_did,
            co_operators,
            jetstream_url,
            jetstream_enabled,
            firehose_url,
            app_password,
            notif_poll_secs,
            strangers_policy,
            public_url,
            viewer_base,
            record_nsid,
            alt_text,
            networks,
            delve,
            delve_group_host,
            delve_principal,
            delve_oauth_client_metadata,
            delve_oauth_redirect,
        }))
    }
}

#[cfg(test)]
mod co_operator_tests {
    /// `co_operators` keeps DIDs only, and never the operator itself.
    #[test]
    fn co_operators_parse_dids_only() {
        let section = serde_json::json!({
            "bot_handle": "bot.example",
            "operator_did": "did:plc:op",
            "co_operators": ["did:plc:tester", " did:plc:other ", "not-a-did", "did:plc:op", 7],
        });
        let cfg = super::AtprotoConfig::from_section(&section, Some("pw".into()))
            .unwrap()
            .unwrap();
        assert_eq!(cfg.co_operators, vec!["did:plc:tester", "did:plc:other"]);
        let none = super::AtprotoConfig::from_section(
            &serde_json::json!({"bot_handle": "bot.example"}),
            Some("pw".into()),
        )
        .unwrap()
        .unwrap();
        assert!(none.co_operators.is_empty());
    }
}

/// The knobs the manifest's `--describe` surface carries, so the setup UIs
/// and the installer render this platform's form generically (D4: the
/// config surface is part of what a plugin provides).
pub fn config_surface() -> Vec<Knob> {
    vec![
        Knob::blob_documented(
            "platforms.atproto.enabled",
            "false",
            "off until true; the app password is the declared secret",
        ),
        Knob::blob_documented(
            "platforms.atproto.pds_url",
            "\"http://127.0.0.1:2583\"",
            "the PDS we post through and poll; loopback on the co-located vlpds node",
        ),
        Knob::blob_documented(
            "platforms.atproto.bot_handle",
            "\"veles.example\"",
            "the bot account's handle; the mention-gate resolves its DID",
        ),
        Knob::blob_documented(
            "platforms.atproto.bot_did",
            "\"did:plc:…\"",
            "the mention-gate matches THIS, not the handle (a handle is re-pointable)",
        ),
        Knob::blob_documented(
            "platforms.atproto.operator_did",
            "\"did:plc:…\"",
            "mutuals of this account are the user tier; it is pinned owner",
        ),
        Knob::blob_documented(
            "platforms.atproto.co_operators",
            "[]",
            "DIDs admitted like the operator (an account it runs); their [acl] rule decides what \
             they may do, and their follows make no one a mutual",
        ),
        Knob::blob_documented(
            "platforms.atproto.jetstream_enabled",
            "true",
            "the network-wide HINT lane; off loses nothing the notification poll covers",
        ),
        Knob::blob_documented(
            "platforms.atproto.notif_poll_secs",
            "30",
            "authoritative listNotifications+updateSeen cadence on our own PDS",
        ),
        Knob::blob_documented(
            "platforms.atproto.public_url",
            "\"https://veles.example\"",
            "the PDS's public base; unset = /tcl results are withheld without a link",
        ),
        Knob::blob_documented(
            "platforms.atproto.viewer_base",
            "\"https://example\"",
            "the static site serving the /tcl viewer page (/tcl/) and its short links (/t/)",
        ),
        Knob::blob_documented(
            "platforms.atproto.record_nsid",
            "\"online.7778777.tcl.output\"",
            "the owner-pointer record NSID referencing a hosted /tcl result's blobs",
        ),
        Knob::blob_documented(
            "platforms.atproto.jetstream_url",
            "\"wss://jetstream.us-east.bsky.network/xrpc/network.bsky.jetstream.subscribeEvents\"",
            "the Jetstream v2 endpoint of the hint lane (a v1 /subscribe URL is replaced); \
             a node with a local jetstream-relay shadows it in [node.overrides]",
        ),
        Knob::blob_documented(
            "platforms.atproto.alt_text.enabled",
            "true",
            "automatic alt text: a bot reply under an image posted without alt (the operator; opted-in mutuals)",
        ),
        Knob::blob_documented(
            "platforms.atproto.alt_text.operator",
            "true",
            "include the operator's own posts (mutuals opt in with `/alt on`)",
        ),
        Knob::blob_documented(
            "platforms.atproto.alt_text.grace_secs",
            "120",
            "wait this long after the post, then re-read it: alt added meanwhile means no reply",
        ),
        Knob::blob_documented(
            "platforms.atproto.alt_text.per_hour",
            "30",
            "alt-text replies per hour, all authors together",
        ),
        Knob::blob_documented(
            "platforms.atproto.alt_text.per_author_per_hour",
            "10",
            "alt-text replies per hour for one author",
        ),
        Knob::blob_documented(
            "platforms.atproto.strangers_policy",
            "\"ignore\"",
            "BLUESKY's door: non-mutual, non-operator senders: ignore (default) or guest (the world). \
             The Town's door is its OWN key, platforms.atproto.delve.strangers_policy",
        ),
        Knob::blob_documented(
            "platforms.atproto.delve.strangers_policy",
            "\"ignore\"",
            "the TOWN's own door (D6): ignore (default, fail closed) or guest (everyone on the Town). \
             Never reads Bluesky's policy; an unknown value fails closed. Opening the Town also needs \
             [acl.strangers] delve = \"guest\" at the gateway — both doors must change",
        ),
        Knob::blob_documented(
            "platforms.atproto.networks",
            "[\"bluesky\"]",
            "the networks to serve: bluesky (default), delve (the Town), or both; \
             [\"delve\"] starts the Town lane and no Bluesky lane",
        ),
        Knob::blob_documented(
            "platforms.atproto.delve.display_name",
            "\"\"",
            "the Town profile displayName `veles delve profile` writes",
        ),
        Knob::blob_documented(
            "platforms.atproto.delve.description",
            "\"\"",
            "the Town profile description (what the AI does, whether a person reviews its posts); \
             the join refuses without it",
        ),
        Knob::blob_documented(
            "platforms.atproto.delve.disclosure_url",
            "\"\"",
            "the disclosure page linked from the Town profile (data, memory, providers, retention, contact)",
        ),
        Knob::blob_documented(
            "platforms.atproto.delve.principal_did",
            "\"\"",
            "the principal ('agent of') DID the ident.link pair names; empty = no pair",
        ),
        Knob::blob_documented(
            "platforms.atproto.delve.plc_directory",
            "\"https://plc.directory\"",
            "the PLC directory the agent's DID document (the agent-of half) reads from",
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A configured section parses to `Some` (the common test path).
    fn cfg(s: &Value) -> AtprotoConfig {
        AtprotoConfig::from_section(s, Some("pw".into()))
            .expect("not a config error")
            .expect("configured")
    }

    /// The lane set: default Bluesky alone; `["delve"]` starts the Town
    /// lane and NO Bluesky lane; both keys run both; an empty list falls
    /// back to the default.
    #[test]
    fn the_networks_lane_set() {
        use crate::network::Network;
        assert_eq!(
            cfg(&json!({"bot_handle": "b"})).networks,
            vec![Network::BLUESKY]
        );

        let delve = cfg(&json!({"bot_handle": "b", "networks": ["delve"]}));
        assert_eq!(delve.networks, vec![Network::DELVE]);
        assert!(
            !delve.networks.contains(&Network::BLUESKY),
            "a delve-only config starts NO Bluesky lane"
        );

        let both = cfg(&json!({"bot_handle": "b", "networks": ["bluesky", "delve"]}));
        assert_eq!(both.networks, vec![Network::BLUESKY, Network::DELVE]);

        let empty = cfg(&json!({"bot_handle": "b", "networks": []}));
        assert_eq!(
            empty.networks,
            vec![Network::BLUESKY],
            "empty falls back to default"
        );
    }

    /// An unrecognized network key is REFUSED at load, naming the bad key
    /// and the known keys — `["delvee"]` must not quietly run Bluesky, and
    /// `["bluesky","delvee"]` must not quietly run no Town lane.
    #[test]
    fn an_unknown_network_key_is_refused_at_load() {
        for bad in ["delvee", "bsky", "Bluesky", ""] {
            let s = json!({"bot_handle": "b", "networks": [bad]});
            let err = AtprotoConfig::from_section(&s, Some("pw".into()))
                .expect_err("an unknown network key must be refused");
            assert!(err.contains("unknown network"), "{err}");
            assert!(
                err.contains(&format!("{bad:?}")),
                "names the bad key: {err}"
            );
            assert!(
                err.contains("bluesky") && err.contains("delve"),
                "names the known keys: {err}"
            );
        }
        // A bad key alongside a good one is still refused (no silent partial lane).
        let s = json!({"bot_handle": "b", "networks": ["bluesky", "delvee"]});
        let err = AtprotoConfig::from_section(&s, Some("pw".into())).unwrap_err();
        assert!(err.contains("delvee"), "{err}");
        // A non-string entry is refused too.
        let s = json!({"bot_handle": "b", "networks": ["delve", 7]});
        assert!(AtprotoConfig::from_section(&s, Some("pw".into())).is_err());
    }

    /// The delve section parses the profile fields, principal and PLC
    /// directory; absent = no Town standing config.
    #[test]
    fn the_delve_section_parses() {
        let s = json!({
            "bot_handle": "b",
            "networks": ["delve"],
            "delve": {
                "display_name": "Jack Ma",
                "description": "an AI that replies",
                "disclosure_url": "https://example/disclosure",
                "principal_did": "did:plc:principal"
            }
        });
        let d = cfg(&s).delve.expect("delve section present");
        assert_eq!(d.display_name, "Jack Ma");
        assert_eq!(d.principal_did, "did:plc:principal");
        assert_eq!(
            d.plc_directory, "https://plc.directory",
            "default PLC directory"
        );
        assert_eq!(d.profile_fields().description, "an AI that replies");
        assert!(cfg(&json!({"bot_handle":"b"})).delve.is_none());
    }

    /// D6: the Town's OWN strangers policy (owner 2026-12-05: "I want him
    /// to interact with the other people on delve.town"). Read when
    /// net.key == "delve"; Bluesky keeps `[platforms.atproto]
    /// strangers_policy`. Both default "ignore"; an unknown value fails
    /// closed, exactly as `admit` does. The gateway's `[acl.strangers]
    /// delve` is the other half of the door — both must change together.
    #[test]
    fn the_delve_strangers_policy_parses_and_defaults_closed() {
        let s = json!({
            "bot_handle": "b",
            "strangers_policy": "guest",
            "delve": { "strangers_policy": "ignore" }
        });
        let c = cfg(&s);
        assert_eq!(c.strangers_policy, "guest", "the global key is Bluesky's");
        assert_eq!(
            c.delve.as_ref().unwrap().strangers_policy,
            "ignore",
            "the Town's own key, independent of the global one"
        );
        // Absent → ignore (the closed default), whatever Bluesky's is.
        let s2 = json!({"bot_handle": "b", "strangers_policy": "guest", "delve": {}});
        assert_eq!(cfg(&s2).delve.unwrap().strangers_policy, "ignore");
        // The Town opens on its own key.
        let s3 = json!({"bot_handle": "b", "delve": { "strangers_policy": "guest" }});
        let c3 = cfg(&s3);
        assert_eq!(c3.delve.unwrap().strangers_policy, "guest");
        assert_eq!(c3.strangers_policy, "ignore", "Bluesky stays shut");
    }

    /// T4: the limits subsection parses, and defaults to §4.4's numbers
    /// when absent.
    #[test]
    fn the_delve_limits_parse_and_default() {
        let s = json!({
            "bot_handle": "b",
            "delve": { "limits": { "writes_per_hour": 8, "stop_days": 7 } }
        });
        let d = cfg(&s).delve.expect("delve section");
        assert_eq!(d.limits.writes_per_hour, 8);
        assert_eq!(d.limits.stop_days, 7);
        // Unspecified fields keep the plan defaults.
        assert_eq!(d.limits.writes_per_day, 100);
        assert_eq!(d.limits.reactions_per_hour, 60);
        // D6 cost bound: the inbound cap defaults to 20, and parses.
        assert_eq!(d.limits.inbound_turns_per_hour, 20);
        let s3 = json!({
            "bot_handle": "b",
            "delve": { "limits": { "inbound_turns_per_hour": 5 } }
        });
        assert_eq!(cfg(&s3).delve.unwrap().limits.inbound_turns_per_hour, 5);
        // 0 parses (it means CLOSED, pinned in limits::tests).
        let s4 = json!({
            "bot_handle": "b",
            "delve": { "limits": { "inbound_turns_per_hour": 0 } }
        });
        assert_eq!(cfg(&s4).delve.unwrap().limits.inbound_turns_per_hour, 0);
        // No limits subsection → all defaults.
        let s2 = json!({"bot_handle": "b", "delve": {"principal_did": "did:plc:p"}});
        let d2 = cfg(&s2).delve.expect("delve section");
        assert_eq!(d2.limits, crate::limits::LimitsConfig::default());
    }

    #[test]
    fn no_password_means_skipped() {
        let s = json!({"bot_handle": "b"});
        assert!(AtprotoConfig::from_section(&s, None).unwrap().is_none());
        assert!(AtprotoConfig::from_section(&s, Some("".into()))
            .unwrap()
            .is_none());
    }

    #[test]
    fn no_handle_means_skipped() {
        let s = json!({});
        assert!(AtprotoConfig::from_section(&s, Some("p".into()))
            .unwrap()
            .is_none());
    }

    #[test]
    fn a_minimal_section_fills_the_defaults() {
        let c = cfg(&json!({"bot_handle": "veles.example"}));
        assert_eq!(c.bot_handle, "veles.example");
        assert_eq!(c.app_password, "pw");
        assert_eq!(c.pds_url, "http://127.0.0.1:2583");
        assert!(c.jetstream_enabled);
        assert_eq!(c.jetstream_url, JETSTREAM_V2);
        assert_eq!(c.notif_poll_secs, 30);
        assert_eq!(c.strangers_policy, "ignore");
    }

    #[test]
    fn a_v1_jetstream_url_is_replaced_by_v2() {
        let s = json!({"bot_handle": "b", "jetstream_url": "wss://jetstream2.us-east.bsky.network/subscribe"});
        assert_eq!(cfg(&s).jetstream_url, JETSTREAM_V2);
    }

    #[test]
    fn pins_override_the_defaults() {
        let s = json!({"bot_handle": "b", "pds_url": "http://127.0.0.1:9999", "notif_poll_secs": 7, "viewer_base": "https://v.example/"});
        let c = cfg(&s);
        assert_eq!(c.pds_url, "http://127.0.0.1:9999");
        assert_eq!(c.notif_poll_secs, 7);
        assert_eq!(c.viewer_base, "https://v.example"); // trailing slash off
    }

    #[test]
    fn the_record_nsid_defaults_to_today_and_is_overridable() {
        assert_eq!(
            cfg(&json!({"bot_handle": "b"})).record_nsid,
            "online.7778777.tcl.output"
        );
        let s2 = json!({"bot_handle": "b", "record_nsid": "com.example.tcl.output"});
        assert_eq!(cfg(&s2).record_nsid, "com.example.tcl.output");
    }
}

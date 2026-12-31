//! The Town model tools (T3, PLAN-delve-town.md §4.3): `delve_read`,
//! `delve_post`, `delve_react`, `delve_stop_interacting`, backed by the
//! atproto plugin's `delve.query` / `delve.write` / `delve.stop_interacting`
//! services (found through the service registry, never by plugin name).
//!
//! The names are EXACTLY B's `SELF_TOOLS` allowlist (delve_self.rs): the
//! Town's own self-driven turns run as `delve:self` and may call only
//! these (plus B's `delve_next_wake`, C's `delve_notes`, and `web_extract`).
//! A rename here is a config-visible diff in that allowlist, not a silent
//! grant — so the read tool is `delve_read`, not `delve_query`.
//!
//! One tool per kind with an `action` field (like `irc` and C's
//! `delve_groups`/`delve_notes`), not one per verb. Each action is
//! capability-gated from the SESSION's principal (`for_session` binds a
//! copy), self-gated like `irc`: reads need Chat, writes need CmdSession.
//! An owner surface (no session principal) is ungated; an unclassified
//! action is owner-only. A mutual (user role, Chat) gets `delve_read`
//! only — the write tools' CmdSession gate refuses them. The outer fence
//! for `delve:self` is B's allowlist in `gate_denial`; this per-action
//! gate is the inner one (C's pattern, delve.rs).

use async_trait::async_trait;
use serde_json::{json, Value};
use std::sync::Arc;
use veles_core::acl::Cap;
use veles_core::tools::Tool;

/// The plugin service names (the atproto plugin's delve.* services).
mod svc {
    pub const QUERY: &str = "delve.query";
    pub const WRITE: &str = "delve.write";
    pub const STOP: &str = "delve.stop_interacting";
}

/// Which Town tool this is. The name is the allowlist's, verbatim.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum ToolKind {
    #[default]
    Read,
    Post,
    React,
    Stop,
}

impl ToolKind {
    fn name(self) -> &'static str {
        match self {
            ToolKind::Read => "delve_read",
            ToolKind::Post => "delve_post",
            ToolKind::React => "delve_react",
            ToolKind::Stop => "delve_stop_interacting",
        }
    }
}

/// The capability one action needs. Reads are Chat (what the bot can
/// already see); posting and reacting are CmdSession (speaking as the
/// bot); stopping interaction is CmdSession too (it shapes the bot's
/// own behaviour). An unclassified action is owner-only (None).
fn action_cap(kind: ToolKind, action: &str) -> Option<Cap> {
    match kind {
        ToolKind::Read => match action {
            "timeline" | "feed" | "notifications" | "thread" | "profile" | "author_feed"
            | "search" => Some(Cap::Chat),
            _ => None,
        },
        ToolKind::Post => match action {
            "post" | "reply" | "quote" => Some(Cap::CmdSession),
            _ => None,
        },
        ToolKind::React => match action {
            "like" | "unlike" | "repost" | "unrepost" | "follow" | "unfollow" => {
                Some(Cap::CmdSession)
            }
            _ => None,
        },
        // stop_interacting takes no action field; the whole tool is one
        // CmdSession act.
        ToolKind::Stop => Some(Cap::CmdSession),
    }
}

/// Put an OPTIONAL argument into the params only when the model actually
/// gave one. An absent key — or an explicit null, which a model may send
/// for "not given" — is OMITTED, never forwarded as `null`: the plugin's
/// parameter types read an absent optional field as its default, but a
/// null in a typed field (a Vec like `langs`) is a type error ("invalid
/// type: null, expected a sequence" — the live rc4 wake bug). Shared by
/// every Town tool forward (delve.rs uses it too).
pub(crate) fn put_opt(params: &mut Value, key: &str, v: Value) {
    if !v.is_null() {
        params[key] = v;
    }
}

/// The plugin service an action calls, and the params it forwards. The
/// read tool maps each action to a Town AppView method; the write tools
/// pass the action straight to `delve.write`'s discriminator.
fn service_for(kind: ToolKind, action: &str, args: &Value) -> Option<(&'static str, Value)> {
    let s = |k: &str| {
        args.get(k)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let get = |k: &str| args.get(k).cloned().unwrap_or(Value::Null);
    match kind {
        ToolKind::Read => {
            // (method, the params the action carries). The Town read
            // allowlist (is_delve_read) is the plugin's fence; here we
            // only pick the method the action names.
            let (method, params) = match action {
                "timeline" => (
                    "town.delve.feed.getTimeline",
                    json!([["limit", s("limit")]]),
                ),
                "feed" => (
                    "town.delve.feed.getFeed",
                    json!([["feed", s("feed")], ["limit", s("limit")]]),
                ),
                "notifications" => (
                    "town.delve.notification.listNotifications",
                    json!([["limit", s("limit")]]),
                ),
                "thread" => (
                    "town.delve.feed.getPostThread",
                    json!([["uri", s("uri")], ["depth", s("depth")]]),
                ),
                "profile" => (
                    "town.delve.actor.getProfile",
                    json!([["actor", s("actor")]]),
                ),
                "author_feed" => (
                    "town.delve.feed.getAuthorFeed",
                    json!([["actor", s("actor")], ["limit", s("limit")]]),
                ),
                "search" => (
                    "town.delve.feed.searchPosts",
                    json!([["q", s("q")], ["limit", s("limit")]]),
                ),
                _ => return None,
            };
            // Drop empty params so a bare read does not send `limit=`.
            let pairs: Vec<(String, String)> = params
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|p| {
                            let k = p.get(0)?.as_str()?.to_string();
                            let v = p.get(1)?.as_str()?.to_string();
                            (!v.is_empty()).then_some((k, v))
                        })
                        .collect()
                })
                .unwrap_or_default();
            Some((svc::QUERY, json!({"method": method, "params": pairs})))
        }
        ToolKind::Post => match action {
            "post" | "reply" | "quote" => {
                let mut p = json!({
                    "action": action,
                    "text": s("text"),
                    "target": s("target"),
                });
                // langs is optional (the plugin defaults ["en"]): omit it
                // when the model gave none, never forward null.
                put_opt(&mut p, "langs", get("langs"));
                Some((svc::WRITE, p))
            }
            _ => None,
        },
        ToolKind::React => match action {
            "like" | "unlike" | "repost" | "unrepost" | "follow" | "unfollow" => Some((
                svc::WRITE,
                json!({
                    "action": action,
                    "target": s("target"),
                    "did": s("did"),
                    "rkey": s("rkey"),
                }),
            )),
            _ => None,
        },
        ToolKind::Stop => Some((svc::STOP, json!({"did": s("did"), "reason": s("reason")}))),
    }
}

/// A self-gated Town tool. `session` is the calling session (bound by
/// `for_session`); the globally-registered singleton has None and is only
/// reachable from owner paths.
#[derive(Default)]
pub struct DelveTool {
    pub kind: ToolKind,
    pub session: Option<String>,
}

impl DelveTool {
    /// The per-action gate from the session's principal. None = allowed;
    /// Some(denial) is a tool result the model reads and adapts to.
    fn gate(&self, action: &str) -> Option<String> {
        let who = veles_core::acl::session_principal(self.session.as_deref()?)?;
        let Some(cap) = action_cap(self.kind, action) else {
            if who.has(Cap::All) {
                return None;
            }
            return Some(format!(
                "error: access denied — {} action `{action}` has no declared capability, so it is owner-only and {} is not the owner.",
                self.kind.name(),
                who.label()
            ));
        };
        // T3-1: the Town's OWN self-driven principal may write. B's
        // self_principal holds exactly {Chat, Web} by design — the outer
        // fence is the SELF_TOOLS allowlist in acl::gate_denial, and T4's
        // quota bounds the writes — so it does NOT carry CmdSession (that
        // cap opens other doors). Admit it here for the classified Town
        // write/stop actions only; mutuals and other User principals stay
        // read-only, and an unclassified action is still owner-only above.
        // ONE definition of the subject: B's delve_self::SELF_SUBJECT
        // (Integration 2 joined the two sides).
        if who.subject == veles_core::delve_self::SELF_SUBJECT {
            return None;
        }
        if !who.has(cap) {
            return Some(format!(
                "error: access denied — {} action `{action}` requires the `{}` capability, which {} does not have. Do not retry; tell the user they need to be granted it.",
                self.kind.name(),
                cap.as_str(),
                who.label()
            ));
        }
        None
    }
}

#[async_trait]
impl Tool for DelveTool {
    fn name(&self) -> &str {
        self.kind.name()
    }

    fn description(&self) -> &str {
        match self.kind {
            ToolKind::Read => "Read Delvetown (the Town atproto network). Actions: timeline (your home timeline), feed (a feed generator by at-uri), notifications (your unread mentions/replies), thread (a post and its replies by uri), profile (an actor by handle or DID), author_feed (an actor's posts), search (searchPosts by q). Reads only; nothing is posted.",
            ToolKind::Post => "Post to Delvetown as the bot. Actions: post (a top-level post), reply (thread under a target post's at-uri), quote (embed a target post). text is the post body; target is the at-uri for reply/quote. Quota-counted; a refusal says when the write can go.",
            ToolKind::React => "React on Delvetown as the bot. Actions: like / repost (a target post's at-uri), unlike / unrepost (your own record rkey), follow / unfollow (a subject DID; unfollow takes your follow record rkey). Follows are account-level (app.bsky.graph.*), shared with Bluesky.",
            ToolKind::Stop => "Stop interacting with one Delvetown author: the plugin drops their mentions for the configured time (default 30 days). did is the author; reason is recorded for the owner. Use when someone asks the agent to stop.",
        }
    }

    fn schema(&self) -> Value {
        match self.kind {
            ToolKind::Read => json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["timeline", "feed", "notifications", "thread", "profile", "author_feed", "search"]},
                    "uri": {"type": "string", "description": "A post at-uri (thread)"},
                    "actor": {"type": "string", "description": "A handle or DID (profile, author_feed)"},
                    "feed": {"type": "string", "description": "A feed generator at-uri (feed)"},
                    "q": {"type": "string", "description": "Search query (search)"},
                    "limit": {"type": "string", "description": "Page size (optional)"},
                    "depth": {"type": "string", "description": "Reply depth (thread, optional)"}
                },
                "required": ["action"]
            }),
            ToolKind::Post => json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["post", "reply", "quote"]},
                    "text": {"type": "string", "description": "The post body. A full @handle.tld in it notifies that person."},
                    "target": {"type": "string", "description": "The post at-uri to reply under or quote (reply/quote)"},
                    "langs": {"type": "array", "items": {"type": "string"}, "description": "Language tags (optional, default en)"}
                },
                "required": ["action", "text"]
            }),
            ToolKind::React => json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["like", "unlike", "repost", "unrepost", "follow", "unfollow"]},
                    "target": {"type": "string", "description": "The post at-uri (like/repost)"},
                    "did": {"type": "string", "description": "The subject DID (follow)"},
                    "rkey": {"type": "string", "description": "Your own record rkey (unlike/unrepost/unfollow)"}
                },
                "required": ["action"]
            }),
            ToolKind::Stop => json!({
                "type": "object",
                "properties": {
                    "did": {"type": "string", "description": "The author DID to stop interacting with"},
                    "reason": {"type": "string", "description": "Why (recorded for the owner)"}
                },
                "required": ["did"]
            }),
        }
    }

    fn for_session(&self, session_id: &str) -> Option<Arc<dyn Tool>> {
        Some(Arc::new(DelveTool {
            kind: self.kind,
            session: Some(session_id.to_string()),
        }))
    }

    async fn call(&self, args: Value) -> String {
        let action = args
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        // The stop tool has no action field; gate it as one act.
        let gate_action = if self.kind == ToolKind::Stop {
            "stop"
        } else {
            action.as_str()
        };
        if let Some(denial) = self.gate(gate_action) {
            return denial;
        }
        let Some((service, params)) = service_for(self.kind, &action, &args) else {
            return format!("{}: unknown action `{action}`", self.kind.name());
        };
        match veles_core::services::call(service, params).await {
            Ok(v) => serde_json::to_string_pretty(&v).unwrap_or_else(|_| v.to_string()),
            Err(e) => format!("{}: {e}", self.kind.name()),
        }
    }
}

/// Register the four Town tools (the module's start). Self-gated: each
/// action is capability-checked from the session's principal inside
/// `call`. The names match B's SELF_TOOLS allowlist exactly.
pub fn register() {
    for kind in [
        ToolKind::Read,
        ToolKind::Post,
        ToolKind::React,
        ToolKind::Stop,
    ] {
        veles_core::tools::register_global_tool(Arc::new(DelveTool {
            kind,
            session: None,
        }));
        veles_core::acl::declare_self_gated(kind.name());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tool names are EXACTLY B's SELF_TOOLS allowlist (the contract):
    /// a rename here must be a config-visible diff there, not a silent
    /// grant. The read is `delve_read`, not `delve_query`.
    #[test]
    fn the_tool_names_match_the_self_allowlist() {
        assert_eq!(ToolKind::Read.name(), "delve_read");
        assert_eq!(ToolKind::Post.name(), "delve_post");
        assert_eq!(ToolKind::React.name(), "delve_react");
        assert_eq!(ToolKind::Stop.name(), "delve_stop_interacting");
    }

    /// Reads are Chat (a mutual has it); writes are CmdSession (a mutual
    /// does not). An unclassified action is owner-only (None).
    #[test]
    fn action_caps_reads_chat_writes_cmdsession() {
        assert_eq!(action_cap(ToolKind::Read, "timeline"), Some(Cap::Chat));
        assert_eq!(action_cap(ToolKind::Read, "search"), Some(Cap::Chat));
        assert_eq!(action_cap(ToolKind::Post, "post"), Some(Cap::CmdSession));
        assert_eq!(action_cap(ToolKind::Post, "reply"), Some(Cap::CmdSession));
        assert_eq!(action_cap(ToolKind::React, "like"), Some(Cap::CmdSession));
        assert_eq!(action_cap(ToolKind::React, "follow"), Some(Cap::CmdSession));
        assert_eq!(action_cap(ToolKind::Stop, "stop"), Some(Cap::CmdSession));
        // Unclassified → owner-only.
        assert_eq!(action_cap(ToolKind::Read, "delete"), None);
        assert_eq!(action_cap(ToolKind::Post, "join"), None);
    }

    /// The read tool maps each action to a Town AppView method and drops
    /// empty params; the write tools pass the action to delve.write.
    #[test]
    fn service_for_maps_actions_to_services() {
        let (svc, p) = service_for(ToolKind::Read, "timeline", &json!({"limit": "20"})).unwrap();
        assert_eq!(svc, "delve.query");
        assert_eq!(p["method"], "town.delve.feed.getTimeline");
        assert_eq!(p["params"], json!([["limit", "20"]]));
        // An empty limit is dropped, not sent as `limit=`.
        let (_, p) = service_for(ToolKind::Read, "timeline", &json!({})).unwrap();
        assert_eq!(p["params"], json!([]));
        let (svc, p) = service_for(ToolKind::Read, "thread", &json!({"uri": "at://x"})).unwrap();
        assert_eq!(svc, "delve.query");
        assert_eq!(p["method"], "town.delve.feed.getPostThread");
        // A post writes through delve.write with the action discriminator.
        let (svc, p) = service_for(
            ToolKind::Post,
            "reply",
            &json!({"text": "hi", "target": "at://x"}),
        )
        .unwrap();
        assert_eq!(svc, "delve.write");
        assert_eq!(p["action"], "reply");
        assert_eq!(p["text"], "hi");
        assert_eq!(p["target"], "at://x");
        // A follow writes through delve.write too.
        let (svc, p) =
            service_for(ToolKind::React, "follow", &json!({"did": "did:plc:x"})).unwrap();
        assert_eq!(svc, "delve.write");
        assert_eq!(p["action"], "follow");
        assert_eq!(p["did"], "did:plc:x");
        // Stop goes to its own service.
        let (svc, p) = service_for(ToolKind::Stop, "", &json!({"did": "did:plc:x"})).unwrap();
        assert_eq!(svc, "delve.stop_interacting");
        assert_eq!(p["did"], "did:plc:x");
        // An unknown action maps to nothing.
        assert!(service_for(ToolKind::Read, "delete", &json!({})).is_none());
        assert!(service_for(ToolKind::Post, "join", &json!({})).is_none());
    }

    /// Live bug 1 (rc4, the first real wake): `delve_post` WITHOUT langs
    /// forwarded `"langs": null` (get returns Null for an absent key) and
    /// the plugin's Vec<String> rejected it — "invalid type: null,
    /// expected a sequence". An absent (or explicitly null) langs must be
    /// OMITTED so the plugin's own default (["en"]) applies; a given langs
    /// forwards unchanged. The params must also deserialize into the REAL
    /// parameter type, exactly as the plugin's service does.
    #[test]
    fn a_post_without_langs_omits_the_key_and_deserializes_like_the_plugin() {
        for action in ["post", "reply", "quote"] {
            let args = if action == "post" {
                json!({"text": "hi"})
            } else {
                json!({"text": "hi", "target": "at://x"})
            };
            let (_, p) = service_for(ToolKind::Post, action, &args).unwrap();
            assert!(
                p.get("langs").is_none(),
                "{action}: an absent langs must be omitted, not null: {p}"
            );
            // The real plugin-side type accepts it (this is the exact
            // deserialization DELVE_WRITE runs).
            let typed: veles_types::plugin::DelveWriteParams = serde_json::from_value(p.clone())
                .unwrap_or_else(|e| panic!("{action}: the plugin type rejects {p}: {e}"));
            assert!(typed.langs.is_empty(), "no langs = the plugin default");
        }
        // An explicit null is the same as absent.
        let (_, p) = service_for(
            ToolKind::Post,
            "post",
            &json!({"text": "hi", "langs": null}),
        )
        .unwrap();
        assert!(
            p.get("langs").is_none(),
            "a null langs must be omitted: {p}"
        );
        // A given langs forwards unchanged and deserializes.
        let (_, p) = service_for(
            ToolKind::Post,
            "post",
            &json!({"text": "hi", "langs": ["de", "en"]}),
        )
        .unwrap();
        assert_eq!(p["langs"], json!(["de", "en"]));
        let typed: veles_types::plugin::DelveWriteParams = serde_json::from_value(p).unwrap();
        assert_eq!(typed.langs, vec!["de".to_string(), "en".to_string()]);
    }

    /// T3-1: the Town's OWN self-driven principal (`delve:self`) holds only
    /// {Chat, Web} by design (B's self_principal) — the outer fence is the
    /// SELF_TOOLS allowlist, T4's quota bounds the writes. So the per-action
    /// gate must admit it for the Town write/stop actions WITHOUT granting
    /// CmdSession (that cap opens other doors). A mutual (User, Chat) stays
    /// read-only; an unclassified action stays owner-only.
    #[test]
    fn the_self_principal_may_write_but_a_mutual_may_not() {
        use veles_core::acl::{Cap, Principal, Role};
        // delve:self: User role, exactly {Chat, Web} (B's self_principal).
        let mut self_p = Principal::known("delve:self", Role::User);
        self_p.caps = std::collections::BTreeSet::from([Cap::Chat, Cap::Web]);
        veles_core::acl::set_session_principal("t31-self", self_p);
        // A mutual: User role, Chat only (no CmdSession).
        let mut mutual = Principal::known("did:plc:mutual", Role::User);
        mutual.caps = std::collections::BTreeSet::from([Cap::Chat]);
        veles_core::acl::set_session_principal("t31-mutual", mutual);

        let tool = |kind, session: &str| DelveTool {
            kind,
            session: Some(session.to_string()),
        };
        // delve:self is allowed every Town write/stop action.
        assert!(tool(ToolKind::Post, "t31-self").gate("post").is_none());
        assert!(tool(ToolKind::Post, "t31-self").gate("reply").is_none());
        assert!(tool(ToolKind::React, "t31-self").gate("like").is_none());
        assert!(tool(ToolKind::React, "t31-self").gate("follow").is_none());
        assert!(tool(ToolKind::Stop, "t31-self").gate("stop").is_none());
        // …and reads too.
        assert!(tool(ToolKind::Read, "t31-self").gate("timeline").is_none());
        // A mutual is refused a write (no CmdSession, not the self subject).
        assert!(tool(ToolKind::Post, "t31-mutual").gate("post").is_some());
        assert!(tool(ToolKind::React, "t31-mutual").gate("like").is_some());
        assert!(tool(ToolKind::Stop, "t31-mutual").gate("stop").is_some());
        // …but may read.
        assert!(tool(ToolKind::Read, "t31-mutual")
            .gate("timeline")
            .is_none());
        // An unclassified action is owner-only even for delve:self.
        assert!(tool(ToolKind::Post, "t31-self").gate("join").is_some());

        veles_core::acl::clear_session_principal("t31-self");
        veles_core::acl::clear_session_principal("t31-mutual");
    }

    // ── Integration 2: the two fences, end to end ─────────────────────

    static FLOW: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    fn stub_decl(name: &str) -> veles_core::services::ServiceDecl {
        veles_core::services::ServiceDecl {
            name: name.into(),
            description: String::new(),
            cap: Some(veles_core::services::SERVICE_CAP_ANY.into()),
        }
    }

    /// A `delve:self` session's `delve_post` passes BOTH fences — B's
    /// allowlist in `acl::gate_denial` (SELF_TOOLS) and A's per-action
    /// gate inside the tool — and reaches the plugin service. A mutual's
    /// `delve_post` is refused at the inner gate and never reaches it.
    ///
    /// Mutants: drop `delve_post` from SELF_TOOLS → the outer-fence
    /// assert goes red; drop the self branch in `gate` → the inner-fence
    /// assert and the service-reach assert go red.
    #[tokio::test]
    async fn a_self_post_passes_both_fences_and_reaches_the_service() {
        let _turn = FLOW.lock().await;
        // The module's registration is what declares the tools
        // self-gated to the outer fence; run it for real.
        register();
        let cfg = veles_core::config::VelesConfig::default();
        let self_p = veles_core::delve_self::self_principal();
        let mut mutual =
            veles_core::acl::Principal::known("did:plc:mutual", veles_core::acl::Role::User);
        mutual.caps = std::collections::BTreeSet::from([Cap::Chat]);
        veles_core::acl::set_session_principal("i2-self-post", self_p.clone());
        veles_core::acl::set_session_principal("i2-mutual-post", mutual.clone());

        // Fence 1 (B): the allowlist funnel admits the self's delve_post
        // and refuses nothing else about it; a mutual is not allowlisted
        // (the inner gate is theirs to fail).
        assert!(
            veles_core::acl::gate_denial("delve_post", &cfg, &self_p).is_none(),
            "the outer fence (SELF_TOOLS) must admit the self's delve_post"
        );

        // The stub service records what reaches it.
        let seen: Arc<std::sync::Mutex<Vec<Value>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
        let s = seen.clone();
        veles_core::services::register(
            stub_decl("delve.write"),
            veles_core::services::handler(move |p, _cx| {
                let s = s.clone();
                async move {
                    s.lock().unwrap().push(p);
                    Ok(json!({"uri": "at://did:plc:bot/town.delve.feed.post/3k", "cid": "bafy"}))
                }
            }),
        )
        .unwrap();

        // Fence 2 (A) + the call: the self's post goes through.
        let tool = DelveTool {
            kind: ToolKind::Post,
            session: Some("i2-self-post".into()),
        };
        let out = tool
            .call(json!({"action": "post", "text": "hello from the self"}))
            .await;
        assert!(
            out.contains("at://did:plc:bot/"),
            "the service answered: {out}"
        );
        {
            let seen = seen.lock().unwrap();
            assert_eq!(seen.len(), 1, "the self's post reached the service");
            assert_eq!(seen[0]["action"], "post");
            assert_eq!(seen[0]["text"], "hello from the self");
        }

        // A mutual's post is refused at the inner gate; nothing reaches
        // the service.
        let mutual_tool = DelveTool {
            kind: ToolKind::Post,
            session: Some("i2-mutual-post".into()),
        };
        let out = mutual_tool
            .call(json!({"action": "post", "text": "let me in"}))
            .await;
        assert!(out.contains("access denied"), "{out}");
        assert_eq!(
            seen.lock().unwrap().len(),
            1,
            "a mutual never reaches delve.write"
        );

        veles_core::services::withdraw("delve.write");
        veles_core::acl::clear_session_principal("i2-self-post");
        veles_core::acl::clear_session_principal("i2-mutual-post");
    }

    /// Every Town name in B's SELF_TOOLS allowlist is a tool the module
    /// actually registers. A rename on either side turns this red instead
    /// of silently refusing the Town's own actions at the outer fence.
    #[tokio::test]
    async fn every_town_name_in_self_tools_is_registered() {
        let _turn = FLOW.lock().await;
        register();
        let registered = veles_core::tools::global_tool_names();
        for name in [
            "delve_read",
            "delve_post",
            "delve_react",
            "delve_stop_interacting",
        ] {
            assert!(
                veles_core::delve_self::SELF_TOOLS.contains(&name),
                "{name} must stay on the allowlist"
            );
            assert!(
                registered.iter().any(|n| n == name),
                "the module must register {name}, the allowlist's own name"
            );
            assert!(
                veles_core::acl::is_self_gated(name),
                "{name} must be declared self-gated (the outer fence defers to the inner)"
            );
        }
    }
}

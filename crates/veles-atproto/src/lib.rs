// An adapter/composition crate: its spawn sites are its OWN work (a
// connection task, the composition root driving a runtime), not a module
// calling into core. The M3 hop (clippy.toml) is core/frontends business.
#![allow(clippy::disallowed_methods)]

//! veles-plugin-atproto — the atproto/Bluesky platform, as a veles process
//! plugin (PLAN-plugins-installer.md, Phase 3). It was a crate linked into
//! the gateway; now it is an executable the gateway spawns and talks
//! JSON-RPC to, linking only `veles-plugin-sdk` + `veles-types`.
//!
//! Two halves in one crate, sharing one upstream connection set:
//!
//! 1. **The event filter.** Owns the bot's upstream lanes — the Jetstream
//!    v2 stream (network-wide hint lane, NO signatures; on the VPS the
//!    local jetstream-relay, which also serves courier) and the
//!    notification poll on our own PDS (the authoritative backstop).
//!    Chat is invisible to both lanes.
//!
//! 2. **The platform plugin.** Consumes the filter, gates on an explicit
//!    mention of the bot's DID, resolves the sender's relation (the door),
//!    hands the turn to the gateway (`host.inbound`), and posts the reply
//!    (`deliver`). The repo services (post.create, repo.delete_record,
//!    hosted.delete) do the byte-moving an approve/delete needs, and
//!    appview.query reads as the bot (the trigger engine's link previews),
//!    and repo.get_record reads one public record raw (what a block hides
//!    from those previews), because the PDS session lives here, not in core.
//!
//! What it needs from the gateway it asks for over the protocol: the config
//! subtree at `initialize` (`platforms.atproto`), the app password by
//! `secret.get`, a mutual's `user` grant by `pairing.grant_scoped`, and the
//! thread-room roster by `thread_room.register`. It never reads a config
//! file, an environment, or a store itself.

pub mod alttext;
pub mod config;
pub mod delve_services;
pub mod event;
pub mod filter;
pub mod groups;
pub mod identity;
pub mod limits;
pub mod network;
pub mod notify;
pub mod oauth;
pub mod pds;
pub mod post;
pub mod rich;
pub mod spaces;
pub mod standing;

mod adapter;
pub use adapter::AtprotoAdapter;

/// The plugin's config knobs, for the manifest's `--describe` surface (the
/// setup UIs and the installer render the form generically from it).
pub use config::config_surface;

/// The platform key everywhere — ACL scopes, `[display.platforms.*]`, the
/// session key. Single-instance, so it registers the default route.
pub const PLATFORM: &str = "atproto";

/// Install this process's rustls crypto provider before anything builds
/// a TLS config: veles's own (`veles_types::tls`, PLAN-pq.md D5), `minimal`
/// unless `VELES_TLS_CURVES` says otherwise. The gateway starts every
/// process plugin with that variable set to its own `[tls] curves`
/// (`pluginhost`), so the plugin refuses what the gateway refuses. The
/// plugin links rustls through reqwest (the PDS client) and
/// tokio-tungstenite (Jetstream), both of which take the process
/// default. With ring and aws-lc-rs both in the build, rustls refuses
/// to pick one, and `ClientConfig::builder()` panicked with "Could not
/// automatically determine the process-level CryptoProvider" on the
/// first connect (2026-10-09: the Jetstream task died at start, the
/// notification poll carried on); the explicit install is what decides.
/// Idempotent: a second install of the same mode is a no-op.
pub fn install_crypto_provider() {
    use veles_types::tls::Curves;
    // An unknown word fails closed, to `minimal`.
    let mode = Curves::from_env().unwrap_or_else(|e| {
        tracing::warn!("atproto: {e}; connecting with `minimal`");
        None
    });
    let mode = mode.unwrap_or(Curves::Minimal);
    if let Err(in_force) = veles_types::tls::install(mode) {
        tracing::warn!(
            "atproto: tls curves `{}` asked for, `{}` already installed",
            mode.as_str(),
            in_force.as_str()
        );
    }
}

/// The plugin's manifest (`--describe` prints it, the gateway reads it at
/// spawn). One process; the lease matches the old linked adapter's, so the
/// pool runs mixed versions while nodes upgrade.
pub fn manifest() -> veles_plugin_sdk::Manifest {
    use veles_plugin_sdk::proto::{Instances, PlatformDecl, SecretDecl, ServiceDecl};
    veles_plugin_sdk::Manifest {
        name: "atproto".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        protocol: veles_plugin_sdk::PROTOCOL,
        description: "atproto/Bluesky: the event filter + the public-feed platform".into(),
        instances: Instances::Single,
        lease: Some("singleton:atproto".into()),
        platforms: vec![
            PlatformDecl {
                key: PLATFORM.into(),
                public_feed: true,
            },
            // T3: the Town lane is a public feed too, so the gateway's
            // public-reply policy applies to a `delve` turn without
            // editing `is_public_feed`. The module declares it on the bus
            // at start (the process-host claims routes but does not wire
            // public_feed itself).
            PlatformDecl {
                key: "delve".into(),
                public_feed: true,
            },
        ],
        config_sections: vec!["platforms.atproto".into()],
        knobs: config_surface(),
        secrets: vec![SecretDecl {
            name: config::APP_PASSWORD_SECRET.into(),
            description: "the bot account's app password (createSession)".into(),
            required: true,
        }],
        // Generic repo services (R5): what is posted, deleted or taken
        // down is the caller's decision (the slopdrop module's approve
        // and delete); the plugin keeps no knowledge of any ledger. No
        // cap: internal, core and in-process modules only.
        services: vec![
            ServiceDecl {
                name: veles_plugin_sdk::proto::method::POST_CREATE.into(),
                description: "post text as the bot, threaded under a post when asked".into(),
                cap: None,
            },
            ServiceDecl {
                name: veles_plugin_sdk::proto::method::REPO_DELETE_RECORD.into(),
                description: "delete one record of the bot's repo (collection + rkey)".into(),
                cap: None,
            },
            // Which account the repo services act as: public, like the
            // reads below — a caller about to delete must be able to
            // check ownership without a grant.
            ServiceDecl {
                name: veles_plugin_sdk::proto::method::REPO_WHOAMI.into(),
                description: "the bot's session DID and handle (ownership checks)".into(),
                cap: Some(veles_plugin_sdk::proto::SERVICE_CAP_ANY.into()),
            },
            ServiceDecl {
                name: veles_plugin_sdk::proto::method::HOSTED_DELETE.into(),
                description: "take a hosted copy down: its short links and pointer records".into(),
                cap: None,
            },
            // A read, so every caller may: a script can preview a link
            // too. The writes above stay internal (core and modules):
            // third-party code must not post or delete as the bot.
            ServiceDecl {
                name: veles_plugin_sdk::proto::method::APPVIEW_QUERY.into(),
                description: "one read-only AppView query (app.bsky.*.get*) as the bot".into(),
                cap: Some(veles_plugin_sdk::proto::SERVICE_CAP_ANY.into()),
            },
            // Public data, so every caller may, as above.
            ServiceDecl {
                name: veles_plugin_sdk::proto::method::REPO_GET_RECORD.into(),
                description: "one public record by AT URI, raw, with no viewer (so what a \
                              block hides reads), or found: false when it was deleted"
                    .into(),
                cap: Some(veles_plugin_sdk::proto::SERVICE_CAP_ANY.into()),
            },
            // Delvetown standing (T2). status is a read; join and profile
            // are OPERATOR acts (D4) — internal, core and in-process
            // modules only (the /delve command gates the owner with
            // Cap::All). The invite code rides join's params, read from a
            // file by the caller and never logged.
            ServiceDecl {
                name: veles_plugin_sdk::proto::method::DELVE_STATUS.into(),
                description: "the bot's standing in Delvetown: membership, the bot label, \
                              the Town profile, and each half of the ident.link principal pair"
                    .into(),
                cap: Some(veles_plugin_sdk::proto::SERVICE_CAP_ANY.into()),
            },
            ServiceDecl {
                name: veles_plugin_sdk::proto::method::DELVE_JOIN.into(),
                description: "join Delvetown (participation aiSystem); refuses without the \
                              bot label and a Town description; the invite is never logged"
                    .into(),
                cap: None,
            },
            ServiceDecl {
                name: veles_plugin_sdk::proto::method::DELVE_PROFILE.into(),
                description: "write the Town profile from config and ensure the bot \
                              self-label, read-merge-write with swapRecord"
                    .into(),
                cap: None,
            },
            // T7 (PLAN-delve-town.md): Delvetown groups, notes and the invite
            // inbox, over the bot's OAuth session (Spaces). Internal (core
            // and in-process modules only), like the repo writes above —
            // third-party code must not join groups or write notes as the
            // bot. The model reaches them through veles-atproto-cmd's tools,
            // which gate per action. Dispatched in delve_services.rs.
            ServiceDecl {
                name: crate::delve_services::OAUTH_STATUS.into(),
                description: "the bot's Delvetown OAuth session: held, scope, expiry".into(),
                cap: None,
            },
            ServiceDecl {
                name: crate::delve_services::OAUTH_BEGIN.into(),
                description: "begin the one browser consent for the bot's OAuth session".into(),
                cap: None,
            },
            ServiceDecl {
                name: crate::delve_services::OAUTH_FINISH.into(),
                description: "finish the consent from the browser's redirect address".into(),
                cap: None,
            },
            ServiceDecl {
                name: crate::delve_services::OAUTH_CLIENT_METADATA.into(),
                description: "generate the confidential client key (0600) and print its metadata document to publish".into(),
                cap: None,
            },
            ServiceDecl {
                name: crate::delve_services::OAUTH_LOGIN.into(),
                description: "headless consent as the bot (its stored password), then the code exchange; session stored 0600".into(),
                cap: None,
            },
            ServiceDecl {
                name: crate::delve_services::GROUPS_LIST.into(),
                description: "the bot's Delvetown groups".into(),
                cap: None,
            },
            ServiceDecl {
                name: crate::delve_services::GROUPS_INVITES.into(),
                description: "the bot's group invites (ensures the invite inbox)".into(),
                cap: None,
            },
            ServiceDecl {
                name: crate::delve_services::GROUPS_JOIN.into(),
                description: "ask to join a group; confirm on admission".into(),
                cap: None,
            },
            ServiceDecl {
                name: crate::delve_services::GROUPS_FEED.into(),
                description: "read the bot's posts in a group's feed".into(),
                cap: None,
            },
            ServiceDecl {
                name: crate::delve_services::GROUPS_POST.into(),
                description: "post or reply in a group's feed".into(),
                cap: None,
            },
            ServiceDecl {
                name: crate::delve_services::NOTES_LIST.into(),
                description: "list the bot's agent notes".into(),
                cap: None,
            },
            ServiceDecl {
                name: crate::delve_services::NOTES_GET.into(),
                description: "read one agent note".into(),
                cap: None,
            },
            ServiceDecl {
                name: crate::delve_services::NOTES_CREATE.into(),
                description: "create an agent note".into(),
                cap: None,
            },
            ServiceDecl {
                name: crate::delve_services::NOTES_UPDATE.into(),
                description: "update an agent note".into(),
                cap: None,
            },
            ServiceDecl {
                name: crate::delve_services::NOTES_DELETE.into(),
                description: "delete an agent note".into(),
                cap: None,
            },
            // T3: the Town surface. query is a read (any caller — the
            // delve_read tool); write and stop_interacting are internal
            // (core + in-process modules), the delve_post / delve_react /
            // delve_stop_interacting tools gating the caller per action.
            ServiceDecl {
                name: veles_plugin_sdk::proto::method::DELVE_QUERY.into(),
                description: "one read-only Town AppView query (town.delve.*.get*/search*/list*) \
                              as the bot, proxied to the Town AppView"
                    .into(),
                cap: Some(veles_plugin_sdk::proto::SERVICE_CAP_ANY.into()),
            },
            ServiceDecl {
                name: veles_plugin_sdk::proto::method::DELVE_WRITE.into(),
                description: "one Town write as the bot: post, reply, quote, like, unlike, \
                              repost, unrepost, follow, unfollow (follows in app.bsky.graph.*)"
                    .into(),
                cap: None,
            },
            ServiceDecl {
                name: veles_plugin_sdk::proto::method::DELVE_STOP_INTERACTING.into(),
                description: "stop interacting with one author: drop their mentions for the \
                              configured time (default 30 days)"
                    .into(),
                cap: None,
            },
            // X2: the Town write gate (core PUSHES every pause change here;
            // the plugin PULLS delve.autonomy_state on boot). NOT delve.pause
            // — that name is core's owner door {action, reason}.
            ServiceDecl {
                name: veles_plugin_sdk::proto::method::DELVE_WRITE_GATE.into(),
                description: "pause or resume the Town's writes AND mention turns; while \
                              paused delve.write refuses with the reason and no Town turn \
                              opens; the owner's reads and doors keep working"
                    .into(),
                cap: None,
            },
        ],
        uses: vec![
            veles_plugin_sdk::proto::UseDecl {
                name: veles_plugin_sdk::proto::method::VISION_DESCRIBE.into(),
                optional: true,
                description: "automatic alt text for images posted without it (core)".into(),
            },
            veles_plugin_sdk::proto::UseDecl {
                name: veles_plugin_sdk::proto::method::BSKY_EVENT.into(),
                optional: true,
                description: "Bluesky event triggers: likes, reposts, follows, quotes, replies \
                              and mentions to the slopdrop module"
                    .into(),
            },
            // T4: the plugin reports a membership suspension/withdrawal or
            // a refused session to B's autonomy (core provides it).
            veles_plugin_sdk::proto::UseDecl {
                name: veles_plugin_sdk::proto::method::DELVE_ALERT.into(),
                optional: true,
                description: "report a Town membership suspension/withdrawal or a refused \
                              session to the autonomy (core)"
                    .into(),
            },
            // X2: the boot-pull. Core's persisted pause state is
            // authoritative; the plugin applies it when it comes online.
            veles_plugin_sdk::proto::UseDecl {
                name: veles_plugin_sdk::proto::method::DELVE_AUTONOMY_STATE.into(),
                optional: true,
                description: "pull the Town's persisted pause state on boot and apply it to \
                              the write gate (core)"
                    .into(),
            },
        ],
        hooks: Vec::new(),
        enabled_env: None,
        required_env: None,
        points: Vec::new(),
    }
}

#[cfg(test)]
mod manifest_tests {
    /// The installer and both setup frontends must receive the same
    /// connector-owned options from --describe, not a second hand list.
    #[test]
    fn manifest_carries_the_atproto_config_surface() {
        let expected = super::config_surface();
        let encoded = serde_json::to_value(super::manifest()).expect("manifest serializes");
        let actual: Vec<veles_types::Knob> = serde_json::from_value(encoded["knobs"].clone())
            .expect("manifest exposes its config knobs");
        assert_eq!(actual, expected);
        assert!(actual.iter().any(|k| k.path == "platforms.atproto.pds_url"));
    }

    /// T3: the plugin declares `delve` a public feed beside `atproto`, and
    /// the delve.query / delve.write / delve.stop_interacting services.
    /// The gateway's public-feed rules key on the PlatformDecl, so a Town
    /// reply is a public-feed post without editing `is_public_feed`.
    #[test]
    fn manifest_declares_the_delve_public_feed_and_services() {
        let m = super::manifest();
        let delve = m
            .platforms
            .iter()
            .find(|p| p.key == "delve")
            .expect("a delve PlatformDecl");
        assert!(delve.public_feed, "delve is a public feed");
        assert!(
            m.platforms
                .iter()
                .any(|p| p.key == "atproto" && p.public_feed),
            "atproto stays a public feed"
        );
        for svc in ["delve.query", "delve.write", "delve.stop_interacting"] {
            assert!(
                m.services.iter().any(|s| s.name == svc),
                "the manifest declares {svc}"
            );
        }
        // The read is open (any caller); the writes are internal (core +
        // modules), gated per action by the tools that call them.
        let q = m.services.iter().find(|s| s.name == "delve.query").unwrap();
        assert_eq!(q.cap.as_deref(), Some(veles_types::plugin::SERVICE_CAP_ANY));
        let w = m.services.iter().find(|s| s.name == "delve.write").unwrap();
        assert!(w.cap.is_none(), "delve.write is internal");
    }

    /// Integration 3 X2: the plugin's write-pause service is `delve.write_gate`
    /// {paused, reason}, NOT `delve.pause`. Core owns `delve.pause` {action,
    /// reason} as the one owner door (delve_wake::register_services); a plugin
    /// providing the same name stacked incompatible params on top of it
    /// (services::insert let the cover land silently), so a caller of core's
    /// door hit the plugin's handler and failed serde. The renamed service
    /// collides with nothing, and core PUSHES every pause change to it.
    ///
    /// RED on the current code: the manifest still declares `delve.pause`
    /// and has no `delve.write_gate`.
    #[test]
    fn manifest_provides_write_gate_not_the_core_pause_door() {
        let m = super::manifest();
        assert!(
            m.services.iter().any(|s| s.name == "delve.write_gate"),
            "the plugin provides delve.write_gate (the Town write pause)"
        );
        assert!(
            !m.services.iter().any(|s| s.name == "delve.pause"),
            "the plugin must NOT provide delve.pause — that is core's owner door"
        );
        // The gate is internal (core + in-process modules call it), like the
        // other Town write services.
        let g = m
            .services
            .iter()
            .find(|s| s.name == "delve.write_gate")
            .unwrap();
        assert!(g.cap.is_none(), "delve.write_gate is internal");
        // delve.alert stays a USE (the plugin reports to core), not a provide.
        assert!(
            m.uses.iter().any(|u| u.name == "delve.alert"),
            "the plugin still reports membership/session signals via delve.alert"
        );
    }
}

#[cfg(test)]
mod crypto_tests {
    /// After the install a config builds whatever provider set the
    /// build enabled; without it a two-provider build panics here.
    #[test]
    fn a_tls_config_builds_after_the_provider_is_installed() {
        super::install_crypto_provider();
        super::install_crypto_provider(); // twice: idempotent
        let cfg = rustls::ClientConfig::builder()
            .with_root_certificates(rustls::RootCertStore::empty())
            .with_no_client_auth();
        assert!(cfg.alpn_protocols.is_empty());
        assert_eq!(
            rustls::crypto::CryptoProvider::get_default().map(|p| !p.cipher_suites.is_empty()),
            Some(true),
            "a process-level provider is installed"
        );
        // The test binary's environment does not set the override, so
        // the plugin's default is `minimal` (PLAN-pq.md D5).
        if veles_types::tls::Curves::from_env() == Ok(None) {
            assert_eq!(
                veles_types::tls::installed_mode(),
                Some(veles_types::tls::Curves::Minimal)
            );
        }
    }
}

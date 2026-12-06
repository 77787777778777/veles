//! The `/atproto` command as an in-process MODULE (the shape of
//! PLAN-plugins-installer.md R5): the host-facing shell — the manifest,
//! `start(cx)`, `stop`. The module FILE is crates/veles-module-atproto-cmd,
//! which exports this.
//!
//! There is nothing to start but the command: no config of its own, no
//! state dir, no tasks. The byte-moving lives in the atproto plugin,
//! wherever it runs; without it the command says so (the service
//! registry's own "no running plugin provides …" names it).

use std::future::Future;
use std::pin::Pin;

use veles_core::rustplugins::{ModuleContext, VelesPlugin};
use veles_types::plugin::{Instances, Manifest};

#[derive(Default)]
pub struct AtprotoCmdModule;

/// The manifest the module exports (crates/veles-module-atproto-cmd).
/// One instance, no lease: the command is stateless, so every node may
/// load it — the delete itself lands where the atproto plugin runs.
pub fn manifest() -> Manifest {
    Manifest {
        name: "atproto-cmd".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        protocol: 1,
        description: "the /atproto owner command: basic administration of the \
                      bot's atproto account (delete one of its own records, verify-first), \
                      independent of the slopdrop bridge. /delve is the builtin's; this \
                      module's delve_* tools and the plugin's delve.* services back it"
            .into(),
        instances: Instances::Single,
        lease: None,
        platforms: Vec::new(),
        config_sections: Vec::new(),
        knobs: Vec::new(),
        secrets: Vec::new(),
        services: Vec::new(),
        // The delete moves bytes through the atproto plugin's generic
        // repo services, where it runs; without it the command says so.
        uses: [
            (
                veles_types::plugin::method::REPO_WHOAMI,
                "whose repo a delete would land in (the session DID)",
            ),
            (
                veles_types::plugin::method::REPO_GET_RECORD,
                "the record must be there before it is deleted",
            ),
            (
                veles_types::plugin::method::REPO_DELETE_RECORD,
                "the delete itself",
            ),
            (
                veles_types::plugin::method::DELVE_STATUS,
                "the bot's standing in the Town (/delve status)",
            ),
            (
                veles_types::plugin::method::DELVE_JOIN,
                "join the Town (/delve join, owner)",
            ),
            (
                veles_types::plugin::method::DELVE_PROFILE,
                "write the Town profile and bot label (/delve profile, owner)",
            ),
            // T9: the bot's one-time OAuth consent (/delve oauth, owner) —
            // the operator door that unlocks Spaces. Internal services the
            // in-process module calls, like join/profile.
            (
                veles_types::plugin::method::DELVE_OAUTH_STATUS,
                "whether an OAuth session is held (/delve oauth status, owner)",
            ),
            (
                veles_types::plugin::method::DELVE_OAUTH_CLIENT_METADATA,
                "the client metadata to publish (/delve oauth metadata, owner)",
            ),
            (
                veles_types::plugin::method::DELVE_OAUTH_BEGIN,
                "the authorize URL for the consent (/delve oauth begin, owner)",
            ),
            (
                veles_types::plugin::method::DELVE_OAUTH_FINISH,
                "complete the consent (/delve oauth finish, owner)",
            ),
            (
                veles_types::plugin::method::DELVE_OAUTH_LOGIN,
                "headless consent as the bot (/delve oauth login, owner)",
            ),
            // T7: the delve_groups / delve_notes tools call these.
            ("delve.groups.list", "the bot's Delvetown groups"),
            ("delve.groups.invites", "group invites awaiting the bot"),
            (
                "delve.groups.join",
                "ask to join a group; confirm on admission",
            ),
            ("delve.groups.feed", "read the bot's posts in a group feed"),
            ("delve.groups.post", "post or reply in a group feed"),
            ("delve.notes.list", "list the bot's agent notes"),
            ("delve.notes.get", "read one agent note"),
            ("delve.notes.create", "create an agent note"),
            ("delve.notes.update", "update an agent note"),
            ("delve.notes.delete", "delete an agent note"),
            (
                veles_types::plugin::method::DELVE_QUERY,
                "the delve_read tool's Town AppView reads",
            ),
            (
                veles_types::plugin::method::DELVE_WRITE,
                "the delve_post / delve_react tools' Town writes",
            ),
            (
                veles_types::plugin::method::DELVE_STOP_INTERACTING,
                "the delve_stop_interacting tool drops an author's mentions",
            ),
        ]
        .into_iter()
        .map(|(name, why)| veles_types::plugin::UseDecl {
            name: name.into(),
            optional: true,
            description: why.into(),
        })
        .collect(),
        hooks: Vec::new(),
        enabled_env: None,
        required_env: None,
        points: Vec::new(),
    }
}

impl VelesPlugin for AtprotoCmdModule {
    fn name(&self) -> &str {
        "atproto-cmd"
    }

    fn version(&self) -> &str {
        env!("CARGO_PKG_VERSION")
    }

    fn start(
        &self,
        _cx: ModuleContext,
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<()>> + Send + '_>> {
        Box::pin(async move {
            crate::command::register().map_err(|e| anyhow::anyhow!("/atproto: {e}"))?;
            // X1: /delve is the BUILTIN's name on every surface (the shared
            // dispatcher forwards join/profile/status-standing to this
            // plugin's delve.* services). The module no longer registers a
            // second /delve — that split the command by surface.
            crate::delve::register();
            crate::delve_tools::register();
            // T3: declare `delve` a public feed on the bus. The process
            // plugin's manifest carries PlatformDecl{delve, public_feed},
            // but the process-host claims routes without wiring
            // public_feed; this in-process module runs in the gateway, so
            // it declares it here (owner-tagged, purged with the module).
            // The start runtime carries the module's owner tag.
            veles_core::bus::declare_public_feed("delve");
            veles_core::module::log(
                tracing::Level::INFO,
                "atproto-cmd: /atproto registered (delete one of the bot's own records, \
                 verify-first); /delve is the builtin's (Town standing forwarded to the \
                 plugin's delve.* services); \
                 delve_groups + delve_notes tools registered (T7); \
                 delve_read/delve_post/delve_react/delve_stop_interacting tools registered; \
                 delve declared a public feed",
            );
            Ok(())
        })
    }
}

//! The `delve_groups` and `delve_notes` model tools (T7, PLAN-delve-town.md):
//! Delvetown groups, the invite inbox and the agent's notes, backed by the
//! atproto plugin's `delve.*` services (found through the service registry,
//! never by plugin name — the same posture `/atproto` takes).
//!
//! Two single tools with an `action` field (like `irc` and `a2a`), not one
//! per verb: compact schemas, and the model already uses that shape. Each
//! action is capability-gated from the SESSION's principal (`for_session`
//! binds a copy), self-gated like `irc`: reads need Chat, writes need
//! CmdSession, joining a group needs CmdAdmin. An owner surface (no
//! session principal) is ungated; an unclassified action is owner-only.
//!
//! The plugin refuses before any request when the session lacks Spaces
//! (no OAuth session, host without Spaces, missing scope); these tools
//! pass that refusal through as a tool result the model can act on.

use async_trait::async_trait;
use serde_json::{json, Value};
use std::sync::Arc;
use veles_core::acl::Cap;
use veles_core::tools::Tool;

/// The service names (the atproto plugin's delve.* services).
mod svc {
    pub const GROUPS_LIST: &str = "delve.groups.list";
    pub const GROUPS_INVITES: &str = "delve.groups.invites";
    pub const GROUPS_JOIN: &str = "delve.groups.join";
    pub const GROUPS_FEED: &str = "delve.groups.feed";
    pub const GROUPS_POST: &str = "delve.groups.post";
    pub const NOTES_LIST: &str = "delve.notes.list";
    pub const NOTES_GET: &str = "delve.notes.get";
    pub const NOTES_CREATE: &str = "delve.notes.create";
    pub const NOTES_UPDATE: &str = "delve.notes.update";
    pub const NOTES_DELETE: &str = "delve.notes.delete";
}

/// The capability one action needs. Reads are Chat (what the bot can
/// already see); posting is CmdSession (speaking as the bot); joining a
/// group changes its membership, so CmdAdmin.
fn action_cap(action: &str) -> Option<Cap> {
    Some(match action {
        "list" | "invites" | "feed" | "get" => Cap::Chat,
        "post" | "create" | "update" | "delete" => Cap::CmdSession,
        "join" => Cap::CmdAdmin,
        _ => return None,
    })
}

/// The plugin service an action calls, and the params it forwards.
/// Optional arguments (invite/message/reply/title/tags) go through
/// `delve_tools::put_opt`: an absent or null one is OMITTED, never
/// forwarded as null (the plugin reads an absent optional as its default;
/// a null in a typed field is a type error — the live rc4 wake bug).
fn service_for(tool: &str, action: &str, args: &Value) -> Option<(&'static str, Value)> {
    let get = |k: &str| args.get(k).cloned().unwrap_or(Value::Null);
    let s = |k: &str| {
        args.get(k)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let opt = |p: &mut Value, k: &str| crate::delve_tools::put_opt(p, k, get(k));
    match (tool, action) {
        ("delve_groups", "list") => Some((svc::GROUPS_LIST, json!({}))),
        ("delve_groups", "invites") => Some((svc::GROUPS_INVITES, json!({}))),
        ("delve_groups", "join") => {
            let mut p = json!({"group": s("group")});
            opt(&mut p, "invite");
            opt(&mut p, "message");
            Some((svc::GROUPS_JOIN, p))
        }
        ("delve_groups", "feed") => Some((svc::GROUPS_FEED, json!({"group": s("group")}))),
        ("delve_groups", "post") => {
            let mut p = json!({"group": s("group"), "text": s("text")});
            opt(&mut p, "reply");
            Some((svc::GROUPS_POST, p))
        }
        ("delve_notes", "list") => Some((svc::NOTES_LIST, json!({}))),
        ("delve_notes", "get") => Some((svc::NOTES_GET, json!({"rkey": s("rkey")}))),
        ("delve_notes", "create") => {
            let mut p = json!({"text": s("text")});
            opt(&mut p, "title");
            opt(&mut p, "tags");
            Some((svc::NOTES_CREATE, p))
        }
        ("delve_notes", "update") => {
            let mut p = json!({"rkey": s("rkey"), "text": s("text")});
            opt(&mut p, "title");
            opt(&mut p, "tags");
            Some((svc::NOTES_UPDATE, p))
        }
        ("delve_notes", "delete") => Some((svc::NOTES_DELETE, json!({"rkey": s("rkey")}))),
        _ => None,
    }
}

/// A self-gated Delvetown tool. `session` is the calling session (bound by
/// `for_session`); the globally-registered singleton has None and is only
/// reachable from owner paths.
#[derive(Default)]
pub struct DelveTool {
    pub kind: ToolKind,
    pub session: Option<String>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum ToolKind {
    #[default]
    Groups,
    Notes,
}

impl ToolKind {
    fn name(self) -> &'static str {
        match self {
            ToolKind::Groups => "delve_groups",
            ToolKind::Notes => "delve_notes",
        }
    }
}

impl DelveTool {
    /// The per-action gate from the session's principal. None = allowed;
    /// Some(denial) is a tool result the model reads and adapts to.
    fn gate(&self, action: &str) -> Option<String> {
        let who = veles_core::acl::session_principal(self.session.as_deref()?)?;
        let Some(cap) = action_cap(action) else {
            if who.has(Cap::All) {
                return None;
            }
            return Some(format!(
                "error: access denied — {} action `{action}` has no declared capability, so it is owner-only and {} is not the owner.",
                self.kind.name(),
                who.label()
            ));
        };
        // The Town's OWN self-driven principal keeps its NOTES (the same
        // admission delve_tools.rs makes for the Town writes, T3-1): the
        // self holds exactly {Chat, Web} by design — the outer fence is
        // the SELF_TOOLS allowlist (delve_notes is on it, delve_groups is
        // not) and the plugin's write quota + pause gate bound the writes
        // (X3/F3) — so it does NOT carry CmdSession. Admit it for NOTES
        // only (list/get/create/update/delete); Groups stays refused here
        // even though the outer fence already keeps it off: belt and
        // braces. Mutuals and other User principals stay read-only, and
        // an unclassified action is still owner-only above.
        if self.kind == ToolKind::Notes && who.subject == veles_core::delve_self::SELF_SUBJECT {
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
            ToolKind::Groups => "Delvetown groups and the invite inbox. Actions: list (your groups), invites (group invites awaiting you), join (ask to join a group; confirms on admission), feed (read your posts in a group's feed), post (post or reply in a group). Needs the bot's Delvetown OAuth session with Spaces; if it is missing the tool says what the operator must do.",
            ToolKind::Notes => "The bot's private agent notes on Delvetown (its own space under its principal). Actions: list, get (by rkey), create, update (by rkey), delete (by rkey). Needs the bot's Delvetown OAuth session with Spaces and the notes space the principal creates.",
        }
    }

    fn schema(&self) -> Value {
        match self.kind {
            ToolKind::Groups => json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["list", "invites", "join", "feed", "post"]},
                    "group": {"type": "string", "description": "The group's DID (join/feed/post)"},
                    "invite": {"type": "string", "description": "An invite URI from your inbox (join, optional)"},
                    "message": {"type": "string", "description": "A message shown with a join request (optional)"},
                    "text": {"type": "string", "description": "Post text (post)"},
                    "reply": {"type": "object", "description": "Reply ref {root:{uri,cid}, parent:{uri,cid}} with at:space/ URIs (post, optional)"}
                },
                "required": ["action"]
            }),
            ToolKind::Notes => json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["list", "get", "create", "update", "delete"]},
                    "rkey": {"type": "string", "description": "The note's record key (get/update/delete)"},
                    "text": {"type": "string", "description": "Note text (create/update)"},
                    "title": {"type": "string", "description": "Note title (create/update, optional)"},
                    "tags": {"type": "array", "items": {"type": "string"}, "description": "Note tags (create/update, optional)"}
                },
                "required": ["action"]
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
        if let Some(denial) = self.gate(&action) {
            return denial;
        }
        let Some((service, params)) = service_for(self.kind.name(), &action, &args) else {
            return format!("{}: unknown action `{action}`", self.kind.name());
        };
        match veles_core::services::call(service, params).await {
            Ok(v) => serde_json::to_string_pretty(&v).unwrap_or_else(|_| v.to_string()),
            Err(e) => format!("{}: {e}", self.kind.name()),
        }
    }
}

/// Register both tools (the module's start). Self-gated: each action is
/// capability-checked from the session's principal inside `call`.
pub fn register() {
    veles_core::tools::register_global_tool(Arc::new(DelveTool {
        kind: ToolKind::Groups,
        session: None,
    }));
    veles_core::tools::register_global_tool(Arc::new(DelveTool {
        kind: ToolKind::Notes,
        session: None,
    }));
    veles_core::acl::declare_self_gated("delve_groups");
    veles_core::acl::declare_self_gated("delve_notes");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn action_caps_reads_writes_join() {
        assert_eq!(action_cap("list"), Some(Cap::Chat));
        assert_eq!(action_cap("invites"), Some(Cap::Chat));
        assert_eq!(action_cap("feed"), Some(Cap::Chat));
        assert_eq!(action_cap("get"), Some(Cap::Chat));
        assert_eq!(action_cap("post"), Some(Cap::CmdSession));
        assert_eq!(action_cap("create"), Some(Cap::CmdSession));
        assert_eq!(action_cap("update"), Some(Cap::CmdSession));
        assert_eq!(action_cap("delete"), Some(Cap::CmdSession));
        assert_eq!(action_cap("join"), Some(Cap::CmdAdmin));
        assert_eq!(action_cap("bogus"), None);
    }

    #[test]
    fn service_mapping_is_exact() {
        let args = json!({"group": "did:web:groups.delve.town", "text": "hi"});
        let (s, p) = service_for("delve_groups", "post", &args).unwrap();
        assert_eq!(s, "delve.groups.post");
        assert_eq!(p["group"], "did:web:groups.delve.town");
        assert_eq!(p["text"], "hi");
        let (s, _) = service_for("delve_notes", "delete", &json!({"rkey": "3kabc"})).unwrap();
        assert_eq!(s, "delve.notes.delete");
        assert!(service_for("delve_groups", "bogus", &json!({})).is_none());
        assert!(service_for("delve_notes", "join", &json!({})).is_none());
    }

    #[test]
    fn schemas_require_action() {
        for kind in [ToolKind::Groups, ToolKind::Notes] {
            let t = DelveTool {
                kind,
                session: None,
            };
            let schema = t.schema();
            assert_eq!(schema["required"][0], "action");
            assert!(schema["properties"]["action"]["enum"].as_array().is_some());
        }
    }

    /// Live bug 1 (rc4, the first real wake): a model that omits an
    /// OPTIONAL argument must never read as a type error. `get` returned
    /// Value::Null for an absent key, so a note create without title/tags
    /// forwarded `"tags": null` and the plugin wrote `"tags": null` into
    /// the record. The forward must OMIT an absent (or null) optional key
    /// — the plugin's own default then applies.
    #[test]
    fn an_absent_optional_argument_is_omitted_not_forwarded_as_null() {
        // notes create with only the required text.
        let (_, p) = service_for("delve_notes", "create", &json!({"text": "a note"})).unwrap();
        assert!(
            p.get("title").is_none(),
            "an absent title must be omitted, not null: {p}"
        );
        assert!(
            p.get("tags").is_none(),
            "an absent tags must be omitted, not null: {p}"
        );
        // notes update likewise.
        let (_, p) = service_for(
            "delve_notes",
            "update",
            &json!({"rkey": "3k", "text": "edited"}),
        )
        .unwrap();
        assert!(p.get("title").is_none() && p.get("tags").is_none(), "{p}");
        // groups join without invite/message.
        let (_, p) = service_for("delve_groups", "join", &json!({"group": "did:web:g"})).unwrap();
        assert!(
            p.get("invite").is_none() && p.get("message").is_none(),
            "{p}"
        );
        // groups post without reply.
        let (_, p) = service_for(
            "delve_groups",
            "post",
            &json!({"group": "did:web:g", "text": "hi"}),
        )
        .unwrap();
        assert!(p.get("reply").is_none(), "{p}");
        // An explicit null is the same as absent (a model may send one).
        let (_, p) = service_for(
            "delve_notes",
            "create",
            &json!({"text": "a note", "title": null, "tags": null}),
        )
        .unwrap();
        assert!(p.get("title").is_none() && p.get("tags").is_none(), "{p}");
        // A GIVEN optional argument still forwards, unchanged.
        let (_, p) = service_for(
            "delve_notes",
            "create",
            &json!({"text": "a note", "title": "T", "tags": ["x"]}),
        )
        .unwrap();
        assert_eq!(p["title"], "T");
        assert_eq!(p["tags"], json!(["x"]));
    }

    /// Live bug 2 (rc4, the first real wake): the self principal
    /// (`delve:self`, exactly {Chat, Web} by design — the outer fence is
    /// SELF_TOOLS and the plugin quota bounds the writes) was denied its
    /// OWN notes: this gate had no self admission (delve_tools.rs has one,
    /// T3-1). The self may keep its notes — list/get/create/update/delete
    /// — but NOT groups (join/post stay refused here even though the outer
    /// SELF_TOOLS fence already keeps delve_groups off: belt and braces).
    /// A mutual stays read-only; an unclassified action stays owner-only.
    #[test]
    fn the_self_may_keep_its_notes_but_not_groups() {
        use veles_core::acl::{Principal, Role};
        let mut self_p = Principal::known(veles_core::delve_self::SELF_SUBJECT, Role::User);
        self_p.caps = std::collections::BTreeSet::from([Cap::Chat, Cap::Web]);
        veles_core::acl::set_session_principal("a3-self-notes", self_p);
        let mut mutual = Principal::known("did:plc:mutual", Role::User);
        mutual.caps = std::collections::BTreeSet::from([Cap::Chat]);
        veles_core::acl::set_session_principal("a3-mutual-notes", mutual);

        let tool = |kind, session: &str| DelveTool {
            kind,
            session: Some(session.to_string()),
        };
        // The self: every notes action passes.
        for action in ["list", "get", "create", "update", "delete"] {
            assert!(
                tool(ToolKind::Notes, "a3-self-notes")
                    .gate(action)
                    .is_none(),
                "the self must pass notes `{action}`"
            );
        }
        // The self: groups stay refused (join AND post), belt and braces.
        assert!(tool(ToolKind::Groups, "a3-self-notes")
            .gate("join")
            .is_some());
        assert!(tool(ToolKind::Groups, "a3-self-notes")
            .gate("post")
            .is_some());
        // A mutual: notes reads pass, writes refused.
        assert!(tool(ToolKind::Notes, "a3-mutual-notes")
            .gate("list")
            .is_none());
        assert!(tool(ToolKind::Notes, "a3-mutual-notes")
            .gate("get")
            .is_none());
        for action in ["create", "update", "delete"] {
            assert!(
                tool(ToolKind::Notes, "a3-mutual-notes")
                    .gate(action)
                    .is_some(),
                "a mutual must not write notes (`{action}`)"
            );
        }
        // An unclassified action stays owner-only even for the self.
        assert!(tool(ToolKind::Notes, "a3-self-notes")
            .gate("bogus")
            .is_some());

        veles_core::acl::clear_session_principal("a3-self-notes");
        veles_core::acl::clear_session_principal("a3-mutual-notes");
    }

    // ── the tools call the plugin's services (stub registry) ──────────

    use std::sync::Mutex;
    static FLOW: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    fn stub_decl(name: &str) -> veles_core::services::ServiceDecl {
        veles_core::services::ServiceDecl {
            name: name.into(),
            description: String::new(),
            cap: Some(veles_core::services::SERVICE_CAP_ANY.into()),
        }
    }

    #[tokio::test]
    async fn groups_post_calls_the_plugin_service_with_the_params() {
        let _turn = FLOW.lock().await;
        let seen: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
        let s = seen.clone();
        veles_core::services::register(
            stub_decl("delve.groups.post"),
            veles_core::services::handler(move |p, _cx| {
                let s = s.clone();
                async move {
                    s.lock().unwrap().push(("delve.groups.post".into(), p));
                    Ok(json!({"uri": "at:space/g/feed/general/did:plc:bot/town.delve.feed.post/3k", "cid": "bafy"}))
                }
            }),
        )
        .unwrap();
        // Owner surface (no session): ungated.
        let tool = DelveTool {
            kind: ToolKind::Groups,
            session: None,
        };
        let out = tool
            .call(json!({"action": "post", "group": "did:web:groups.delve.town", "text": "hello group"}))
            .await;
        assert!(out.contains("at:space/"), "{out}");
        let seen = seen.lock().unwrap();
        assert_eq!(seen[0].0, "delve.groups.post");
        assert_eq!(seen[0].1["text"], "hello group");
        assert_eq!(seen[0].1["group"], "did:web:groups.delve.town");
        veles_core::services::withdraw("delve.groups.post");
    }

    #[tokio::test]
    async fn a_refusal_from_the_plugin_passes_through() {
        let _turn = FLOW.lock().await;
        veles_core::services::register(
            stub_decl("delve.notes.list"),
            veles_core::services::handler(|_p, _cx| async move {
                Err(
                    "no OAuth session is held; the operator must do the one browser consent first"
                        .to_string(),
                )
            }),
        )
        .unwrap();
        let tool = DelveTool {
            kind: ToolKind::Notes,
            session: None,
        };
        let out = tool.call(json!({"action": "list"})).await;
        assert!(out.contains("no OAuth session"), "{out}");
        veles_core::services::withdraw("delve.notes.list");
    }

    #[tokio::test]
    async fn unknown_action_says_so_without_a_service_call() {
        let tool = DelveTool {
            kind: ToolKind::Groups,
            session: None,
        };
        let out = tool.call(json!({"action": "bogus"})).await;
        assert!(out.contains("unknown action"), "{out}");
    }
}

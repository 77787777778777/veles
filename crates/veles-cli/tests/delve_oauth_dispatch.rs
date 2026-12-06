//! `/delve oauth` on every surface (T9, the missing operator door).
//!
//! THE GAP. The bot's one-time OAuth consent (PLAN-delve-town §4.7, C3)
//! unlocks Spaces. The services delve.oauth.client_metadata / .begin /
//! .finish / .status exist in the atproto plugin, but they are
//! Access::Internal — nothing an operator can run reaches them. The docs
//! said "from Tcl: veles::service_call …", which the gateway refuses.
//!
//! THE CONTRACT. `/delve oauth <status|metadata|begin|login|finish>` is the
//! builtin's, owner-only (Cap::All, like join/profile), forwarded to the
//! plugin's delve.oauth.* services on EVERY surface (the CLI scratch
//! session, /command on IRC/TUI, the desktop). `finish` reads the full
//! redirect address from a FILE (the invite pattern): the code never
//! lands in shell history or logs. `login` drives vlpds's authorize pages
//! headlessly as the bot. Nothing secret is echoed.
//!
//! RED on 2a3ebd57: the builtin has no oauth verb, so every surface
//! answers the usage line. Hermetic: a scratch VELES_HOME, stub
//! delve.oauth.* services in the real registry, the REAL atproto-cmd
//! module started in-process (its registrations purged on the way out).

use std::sync::{Arc, Mutex};

use veles_core::acl::{Principal, Role};
use veles_core::rustplugins::{ModuleContext, VelesPlugin};
use veles_core::services::{self, ServiceDecl, SERVICE_CAP_ANY};
use veles_frontends::commands::{dispatch, dispatch_async, CommandCtx, Surface};

/// The service registry and the plugin-command table are process-global;
/// the tests take turns (the FLOW pattern from delve_dispatch.rs).
static FLOW: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// A token-like value a stub error carries; it must NEVER be echoed.
const SECRET: &str = "SECRET-TOKEN-abc123";

#[derive(Default)]
struct Seen {
    calls: Vec<String>,
    /// The redirect_url delve.oauth.finish received (verbatim, trimmed).
    finish_url: Option<String>,
}

fn stub_decl(name: &str) -> ServiceDecl {
    ServiceDecl {
        name: name.into(),
        description: String::new(),
        cap: Some(SERVICE_CAP_ANY.into()),
    }
}

/// Register the four delve.oauth.* services as stubs that record their
/// call and answer a safe shape. `finish` records the redirect_url it
/// received. `begin`'s error carries a token-like value to prove the
/// command path does not echo secrets. Withdrawn on drop.
fn stub_services() -> (Arc<Mutex<Seen>>, Stubs) {
    let seen = Arc::new(Mutex::new(Seen::default()));
    let (s1, s2, s3, s4) = (seen.clone(), seen.clone(), seen.clone(), seen.clone());
    services::register(
        stub_decl("delve.oauth.status"),
        services::handler(move |_p, _cx| {
            let s = s1.clone();
            async move {
                s.lock().unwrap().calls.push("status".into());
                Ok(serde_json::json!({
                    "held": true, "mode": "confidential", "did": "did:plc:bot",
                    "accessExpiresAt": 1765000000u64
                }))
            }
        }),
    )
    .expect("oauth status stub");
    services::register(
        stub_decl("delve.oauth.client_metadata"),
        services::handler(move |_p, _cx| {
            let s = s2.clone();
            async move {
                s.lock().unwrap().calls.push("metadata".into());
                Ok(serde_json::json!({
                    "client_id": "https://veles.example/client-metadata.json",
                    "metadata": {"client_id": "https://veles.example/client-metadata.json",
                        "client_name": "veles"},
                    "kid": "kid-1", "generated": true
                }))
            }
        }),
    )
    .expect("oauth metadata stub");
    services::register(
        stub_decl("delve.oauth.begin"),
        services::handler(move |_p, _cx| {
            let s = s3.clone();
            async move {
                s.lock().unwrap().calls.push("begin".into());
                Ok(serde_json::json!({
                    "authorizeUrl": "https://pds.example/oauth/authorize?state=xyz",
                    "state": "xyz", "redirectUri": "https://veles.example/oauth/callback"
                }))
            }
        }),
    )
    .expect("oauth begin stub");
    services::register(
        stub_decl("delve.oauth.finish"),
        services::handler(move |p, _cx| {
            let s = s4.clone();
            async move {
                s.lock().unwrap().calls.push("finish".into());
                let url = p
                    .get("redirect_url")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                s.lock().unwrap().finish_url = Some(url);
                Ok(serde_json::json!({
                    "did": "did:plc:bot", "stored": true, "confidential": true
                }))
            }
        }),
    )
    .expect("oauth finish stub");
    let s5 = seen.clone();
    services::register(
        stub_decl("delve.oauth.login"),
        services::handler(move |_p, _cx| {
            let s = s5.clone();
            async move {
                s.lock().unwrap().calls.push("login".into());
                Ok(serde_json::json!({
                    "did": "did:plc:bot", "stored": true, "confidential": true,
                    "scope": "atproto transition:generic", "accessExpiresAt": 1765000000u64
                }))
            }
        }),
    )
    .expect("oauth login stub");
    (seen, Stubs)
}

struct Stubs;
impl Drop for Stubs {
    fn drop(&mut self) {
        services::withdraw("delve.oauth.status");
        services::withdraw("delve.oauth.client_metadata");
        services::withdraw("delve.oauth.begin");
        services::withdraw("delve.oauth.finish");
        services::withdraw("delve.oauth.login");
    }
}

async fn start_module(home: &std::path::Path) {
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let bus = veles_core::bus::GatewayBus {
        inbound: tx,
        outbound: Default::default(),
        last_chat: Default::default(),
        state_path: home.join("gateway-state.json"),
    };
    let cx = ModuleContext {
        plugin: "atproto-cmd".into(),
        instance: "atproto-cmd".into(),
        config: Default::default(),
        dirs: veles_runtime::veles_types::plugin::Dirs {
            state: home.join("state").to_string_lossy().into_owned(),
            cache: home.join("cache").to_string_lossy().into_owned(),
        },
        handle: tokio::runtime::Handle::current(),
        bus,
        store: None,
    };
    let m = veles_atproto_cmd::module::AtprotoCmdModule;
    let prev = veles_core::lifecycle::thread_owner();
    veles_core::lifecycle::set_thread_owner("module:atproto-cmd");
    let r = m.start(cx).await;
    veles_core::lifecycle::clear_thread_owner_for_test(prev);
    r.expect("the atproto-cmd module starts");
}

fn owner_ctx<'a>(
    agent: &'a veles_core::agent::Agent,
    owner: &'a Principal,
    surface: Surface,
) -> CommandCtx<'a> {
    CommandCtx {
        agent,
        surface,
        history: None,
        turn_live: false,
        principal: Some(owner),
    }
}

async fn gateway_path(agent: &veles_core::agent::Agent, owner: &Principal, rest: &str) -> String {
    if let Some(d) = veles_core::commands::direct_command("delve") {
        return veles_core::commands::run_direct(
            "delve",
            &d,
            veles_core::commands::DirectCall {
                args: rest.to_string(),
                principal: Some(owner.clone()),
                sender: None,
                session_id: agent.session_id.clone(),
            },
        )
        .await;
    }
    let mut ctx = owner_ctx(agent, owner, Surface::Gateway);
    dispatch(&mut ctx, "/delve", rest)
        .map(|h| h.text)
        .unwrap_or_else(|| "unknown command".into())
}

async fn desktop_path(agent: &veles_core::agent::Agent, owner: &Principal, rest: &str) -> String {
    let mut ctx = owner_ctx(agent, owner, Surface::Desktop);
    if let Some(h) = dispatch_async(&mut ctx, "/delve", rest).await {
        return h.text;
    }
    dispatch(&mut ctx, "/delve", rest)
        .map(|h| h.text)
        .unwrap_or_else(|| "unknown command".into())
}

fn tui_path(agent: &veles_core::agent::Agent, owner: &Principal, rest: &str) -> String {
    let mut ctx = owner_ctx(agent, owner, Surface::Tui);
    dispatch(&mut ctx, "/delve", rest)
        .map(|h| h.text)
        .unwrap_or_else(|| "unknown command".into())
}

/// Every oauth verb reaches its service on every surface; nothing secret
/// is echoed; finish passes the redirect address verbatim (trimmed).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delve_oauth_on_every_surface() {
    let _turn = FLOW.lock().await;
    let (home, _env) = veles_core::testenv::scratch_home();
    let _lock = veles_core::owner_alert::test_lock_async().await;
    let agent = veles_core::testenv::mock_agent("http://127.0.0.1:0/v1", "delve-oauth");
    let owner = Principal::known("irc:op", Role::Owner);
    let (seen, _stubs) = stub_services();
    start_module(home.path()).await;

    // A redirect-address file the finish verb reads (trimmed, never echoed).
    let redirect = home.path().join("redirect");
    let address = "https://veles.example/oauth/callback?code=CODE-123&state=xyz";
    std::fs::write(&redirect, format!("  {address}  \n")).unwrap();
    let finish_args = format!(
        "oauth finish --redirect-file {}",
        redirect.to_str().unwrap()
    );

    // ── status / metadata / begin / login: every surface ──
    for (verb, marker) in [
        ("oauth status", "confidential"),
        ("oauth metadata", "client-metadata.json"),
        ("oauth begin", "authorize"),
        ("oauth login", "headlessly"),
    ] {
        for (label, out) in [
            ("gateway", gateway_path(&agent, &owner, verb).await),
            ("desktop", desktop_path(&agent, &owner, verb).await),
            ("tui", tui_path(&agent, &owner, verb)),
        ] {
            assert!(
                out.contains(marker) && !out.contains("usage:"),
                "{label}: /delve {verb} must reach its service, got: {out}"
            );
            assert!(
                !out.contains(SECRET),
                "{label}: /delve {verb} must not echo a secret: {out}"
            );
        }
    }

    // ── finish: every surface, the redirect address verbatim + trimmed ──
    for (label, out) in [
        ("gateway", gateway_path(&agent, &owner, &finish_args).await),
        ("desktop", desktop_path(&agent, &owner, &finish_args).await),
        ("tui", tui_path(&agent, &owner, &finish_args)),
    ] {
        assert!(
            out.contains("did:plc:bot") && !out.contains("usage:"),
            "{label}: /delve oauth finish must reach delve.oauth.finish, got: {out}"
        );
        assert!(
            !out.contains("CODE-123") && !out.contains(SECRET),
            "{label}: the redirect code must not be echoed: {out}"
        );
    }
    {
        let s = seen.lock().unwrap();
        assert_eq!(
            s.calls.iter().filter(|c| *c == "status").count(),
            3,
            "delve.oauth.status reached on all three surfaces: {:?}",
            s.calls
        );
        assert_eq!(
            s.calls.iter().filter(|c| *c == "finish").count(),
            3,
            "delve.oauth.finish reached on all three surfaces: {:?}",
            s.calls
        );
        assert_eq!(
            s.finish_url.as_deref(),
            Some(address),
            "the redirect address reaches delve.oauth.finish verbatim, trimmed"
        );
    }

    veles_core::commands::purge_owner_commands(Some("module:atproto-cmd"));
    veles_core::bus::purge_owner_public_feeds(Some("module:atproto-cmd"));
}

/// A non-owner is refused (Cap::All), on every surface, before any call.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delve_oauth_is_owner_only() {
    let _turn = FLOW.lock().await;
    let (home, _env) = veles_core::testenv::scratch_home();
    let _lock = veles_core::owner_alert::test_lock_async().await;
    let agent = veles_core::testenv::mock_agent("http://127.0.0.1:0/v1", "delve-oauth-acl");
    let guest = Principal::known("irc:guest", Role::User);
    let (seen, _stubs) = stub_services();
    start_module(home.path()).await;

    for (label, out) in [
        (
            "gateway",
            gateway_path(&agent, &guest, "oauth status").await,
        ),
        (
            "desktop",
            desktop_path(&agent, &guest, "oauth status").await,
        ),
        ("tui", tui_path(&agent, &guest, "oauth status")),
    ] {
        assert!(
            out.contains("[acl]") && out.contains("denied"),
            "{label}: a non-owner is refused: {out}"
        );
    }
    assert!(
        seen.lock().unwrap().calls.is_empty(),
        "a refused caller reaches no service"
    );

    veles_core::commands::purge_owner_commands(Some("module:atproto-cmd"));
    veles_core::bus::purge_owner_public_feeds(Some("module:atproto-cmd"));
}

/// finish with a missing/unreadable file is a NAMED error, not a call with
/// an empty string; an empty file likewise.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delve_oauth_finish_missing_file_is_a_named_error() {
    let _turn = FLOW.lock().await;
    let (home, _env) = veles_core::testenv::scratch_home();
    let _lock = veles_core::owner_alert::test_lock_async().await;
    let agent = veles_core::testenv::mock_agent("http://127.0.0.1:0/v1", "delve-oauth-file");
    let owner = Principal::known("irc:op", Role::Owner);
    let (seen, _stubs) = stub_services();
    start_module(home.path()).await;

    let missing = home.path().join("does-not-exist");
    let out = tui_path(
        &agent,
        &owner,
        &format!("oauth finish --redirect-file {}", missing.to_str().unwrap()),
    );
    assert!(
        out.contains("cannot read") && out.contains("does-not-exist"),
        "a missing file is a named error: {out}"
    );
    let empty = home.path().join("empty");
    std::fs::write(&empty, "   \n").unwrap();
    let out = tui_path(
        &agent,
        &owner,
        &format!("oauth finish --redirect-file {}", empty.to_str().unwrap()),
    );
    assert!(
        out.contains("empty"),
        "an empty file is a named error: {out}"
    );
    // No flag at all: the usage line, no call.
    let out = tui_path(&agent, &owner, "oauth finish");
    assert!(
        out.contains("usage:"),
        "no file flag gives the usage: {out}"
    );
    assert!(
        seen.lock().unwrap().calls.is_empty(),
        "a bad file reaches no service: {:?}",
        seen.lock().unwrap().calls
    );

    veles_core::commands::purge_owner_commands(Some("module:atproto-cmd"));
    veles_core::bus::purge_owner_public_feeds(Some("module:atproto-cmd"));
}

/// A service error that carries a token-like value is not echoed verbatim.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delve_oauth_does_not_echo_a_secret_in_an_error() {
    let _turn = FLOW.lock().await;
    let (_home, _env) = veles_core::testenv::scratch_home();
    let _lock = veles_core::owner_alert::test_lock_async().await;
    let agent = veles_core::testenv::mock_agent("http://127.0.0.1:0/v1", "delve-oauth-secret");
    let owner = Principal::known("irc:op", Role::Owner);
    // A begin stub whose ERROR carries a token-like value.
    services::register(
        stub_decl("delve.oauth.begin"),
        services::handler(|_p, _cx| async move {
            Err(format!("the PDS refused the begin: access_token={SECRET}"))
        }),
    )
    .expect("begin error stub");
    let out = tui_path(&agent, &owner, "oauth begin");
    assert!(
        !out.contains(SECRET),
        "a secret in a service error must not be echoed: {out}"
    );
    services::withdraw("delve.oauth.begin");
}

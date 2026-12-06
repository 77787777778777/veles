//! ONE /delve on every surface (Integration 3, X1).
//!
//! THE DEFECT. `/delve` was registered twice: the builtin arm in the
//! shared dispatcher (commands.rs, model/pause/resume/status) AND the
//! atproto-cmd module's direct command (status/join/profile). Which one
//! answered depended on the surface:
//!   * the gateway checks `direct_command` first (gateway.rs, early
//!     return) → the PLUGIN won on IRC/Telegram/atproto/delve;
//!   * the desktop/CLI `/api/command` runs `dispatch_async` first, whose
//!     fallthrough consults `direct_command` → the PLUGIN won there too;
//!   * the TUI/REPL sync `dispatch` reaches the builtin arm before the
//!     direct fallback → the BUILTIN won there.
//!
//! So `/delve pause` worked on the TUI but answered "usage" on IRC, and
//! `/delve join` worked on IRC but answered "usage" on the TUI.
//!
//! THE CONTRACT. The builtin owns the name. It keeps model/pause/resume
//! and forwards join/profile and the standing part of status to the
//! plugin's `delve.*` services. Every verb reaches its handler on EVERY
//! surface, and `/delve status` gives the same report on both paths.
//!
//! This test starts the REAL module in-process (its registrations
//! applied, exactly as the gateway's module host does) and drives each
//! surface's ACTUAL dispatch path. It is RED on the current code: the
//! plugin command shadows the builtin on the gateway/desktop, and the
//! builtin does not forward join/profile on the TUI.
//!
//! Hermetic: a scratch VELES_HOME, stub `delve.*` services in the real
//! registry (no plugin process, no network). The module's command
//! registration is purged on the way out so the process-global table is
//! left as it was found.

use std::sync::{Arc, Mutex};

use veles_core::acl::{Principal, Role};
use veles_core::lockutil::LockOk;
use veles_core::rustplugins::{ModuleContext, VelesPlugin};
use veles_core::services::{self, ServiceDecl, SERVICE_CAP_ANY};
use veles_frontends::commands::{dispatch, dispatch_async, CommandCtx, Surface};

/// The service registry, the plugin-command table and the session
/// principals are process-global; cargo runs this binary's tests on
/// parallel threads at the gate's default count. The two tests here both
/// register stubs and start the module, so they take turns — the turn IS
/// held across every await (the FLOW pattern from delve_command.rs /
/// delve_tools.rs). No `--test-threads` cap: the red/green seen here is
/// what the gate sees.
static FLOW: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// What the stub services saw: each call's name, in order.
#[derive(Default)]
struct Seen {
    calls: Vec<String>,
}

fn stub_decl(name: &str) -> ServiceDecl {
    ServiceDecl {
        name: name.into(),
        description: String::new(),
        cap: Some(SERVICE_CAP_ANY.into()),
    }
}

/// Register delve.status/join/profile as stubs that record their call and
/// answer the shape the builtin forwards to. Withdrawn on drop.
fn stub_services() -> (Arc<Mutex<Seen>>, Stubs) {
    let seen = Arc::new(Mutex::new(Seen::default()));
    let (s1, s2, s3) = (seen.clone(), seen.clone(), seen.clone());
    services::register(
        stub_decl("delve.status"),
        services::handler(move |_p, _cx| {
            let s = s1.clone();
            async move {
                s.lock().unwrap().calls.push("status".into());
                Ok(serde_json::json!({
                    "rendered": "membership: active\nbot label: present",
                    "membership": {"status": "active", "participation": "aiSystem", "did": "did:plc:bot"},
                    "label_present": true,
                    "town_profile_present": true,
                    "town_description_present": true
                }))
            }
        }),
    )
    .expect("status stub");
    services::register(
        stub_decl("delve.join"),
        services::handler(move |p, _cx| {
            let s = s2.clone();
            async move {
                s.lock().unwrap().calls.push("join".into());
                // The invite code must arrive trimmed, and never echo back.
                let code = p.get("invite_code").and_then(|v| v.as_str()).unwrap_or("");
                assert_eq!(code, "INVITE-CODE", "the trimmed invite reaches delve.join");
                Ok(serde_json::json!({
                    "status": "active", "participation": "aiSystem", "did": "did:plc:bot"
                }))
            }
        }),
    )
    .expect("join stub");
    services::register(
        stub_decl("delve.profile"),
        services::handler(move |_p, _cx| {
            let s = s3.clone();
            async move {
                s.lock().unwrap().calls.push("profile".into());
                Ok(serde_json::json!({
                    "profile_uri": "at://did:plc:bot/town.delve.actor.profile/self",
                    "profile_cid": "cP",
                    "label_uri": "at://did:plc:bot/app.bsky.actor.profile/self",
                    "label_cid": "cL"
                }))
            }
        }),
    )
    .expect("profile stub");
    (seen, Stubs)
}

struct Stubs;
impl Drop for Stubs {
    fn drop(&mut self) {
        services::withdraw("delve.status");
        services::withdraw("delve.join");
        services::withdraw("delve.profile");
    }
}

/// Start the REAL atproto-cmd module in-process, under an owner tag so its
/// registrations can be purged afterwards (the module host does the same).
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
    // The owner tag must be set WHILE the start future is polled (the
    // registrations read the calling thread's owner), not merely while it
    // is constructed — the module host sets it on the instance runtime's
    // thread. Set it across the await, restore the previous tag after.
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

/// The gateway's path: `direct_command` is consulted FIRST (the early
/// return in gateway.rs); only if no plugin owns the name does the shared
/// dispatcher answer. This mirrors that order exactly.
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

/// The desktop/CLI path: `/api/command` runs `dispatch_async` first, then
/// the sync `dispatch`. This mirrors that order exactly.
async fn desktop_path(agent: &veles_core::agent::Agent, owner: &Principal, rest: &str) -> String {
    let mut ctx = owner_ctx(agent, owner, Surface::Desktop);
    if let Some(h) = dispatch_async(&mut ctx, "/delve", rest).await {
        return h.text;
    }
    dispatch(&mut ctx, "/delve", rest)
        .map(|h| h.text)
        .unwrap_or_else(|| "unknown command".into())
}

/// The TUI/REPL path: the sync `dispatch` only (builtin arm before the
/// direct fallback). The production readline loop is not inside a
/// runtime; the multi-thread tests exercise the wrapper's block_in_place
/// branch, the current-thread test below the scoped-thread branch.
fn tui_path(agent: &veles_core::agent::Agent, owner: &Principal, rest: &str) -> String {
    let mut ctx = owner_ctx(agent, owner, Surface::Tui);
    dispatch(&mut ctx, "/delve", rest)
        .map(|h| h.text)
        .unwrap_or_else(|| "unknown command".into())
}

/// Every verb reaches its handler on every surface, and status agrees.
/// Multi-thread flavor: the sync dispatcher's blocking arms drive a
/// fresh runtime via block_in_place, which needs a multi-thread ambient
/// runtime (the gateway's shape; a current-thread test runtime cannot).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_delve_on_every_surface() {
    let _turn = FLOW.lock().await;
    let (home, _env) = veles_core::testenv::scratch_home();
    let _lock = veles_core::owner_alert::test_lock_async().await;
    let agent = veles_core::testenv::mock_agent("http://127.0.0.1:0/v1", "delve-x1");
    let owner = Principal::known("irc:op", Role::Owner);
    let (seen, _stubs) = stub_services();
    start_module(home.path()).await;

    // An invite file the join verb reads (the code is trimmed, never echoed).
    let invite = home.path().join("invite");
    std::fs::write(&invite, "INVITE-CODE\n").unwrap();
    let join_args = format!("join --invite-file {}", invite.to_str().unwrap());

    // ── pause / resume / model: the builtin's own verbs, every surface ──
    for (label, out) in [
        (
            "gateway",
            gateway_path(&agent, &owner, "pause maintenance").await,
        ),
        (
            "desktop",
            desktop_path(&agent, &owner, "pause maintenance").await,
        ),
        ("tui", tui_path(&agent, &owner, "pause maintenance")),
    ] {
        assert!(
            out.contains("paused") && !out.contains("usage:"),
            "{label}: /delve pause must reach the builtin handler, got: {out}"
        );
    }
    assert!(
        veles_core::delve_wake::load(&agent.store.lock_ok(), "delve").paused,
        "the pause persisted"
    );
    for (label, out) in [
        ("gateway", gateway_path(&agent, &owner, "resume").await),
        ("desktop", desktop_path(&agent, &owner, "resume").await),
        ("tui", tui_path(&agent, &owner, "resume")),
    ] {
        assert!(
            out.contains("resumed") && !out.contains("usage:"),
            "{label}: /delve resume must reach the builtin handler, got: {out}"
        );
    }
    assert!(!veles_core::delve_wake::load(&agent.store.lock_ok(), "delve").paused);

    // ── join / profile: forwarded to the plugin's services, every surface ──
    for (label, out) in [
        ("gateway", gateway_path(&agent, &owner, &join_args).await),
        ("desktop", desktop_path(&agent, &owner, &join_args).await),
        ("tui", tui_path(&agent, &owner, &join_args)),
    ] {
        assert!(
            out.contains("joined") && !out.contains("usage:"),
            "{label}: /delve join must reach delve.join, got: {out}"
        );
    }
    for (label, out) in [
        ("gateway", gateway_path(&agent, &owner, "profile").await),
        ("desktop", desktop_path(&agent, &owner, "profile").await),
        ("tui", tui_path(&agent, &owner, "profile")),
    ] {
        assert!(
            out.contains("profile") && !out.contains("usage:"),
            "{label}: /delve profile must reach delve.profile, got: {out}"
        );
    }
    {
        let calls = seen.lock().unwrap().calls.clone();
        assert_eq!(
            calls.iter().filter(|c| *c == "join").count(),
            3,
            "delve.join reached on all three surfaces: {calls:?}"
        );
        assert_eq!(
            calls.iter().filter(|c| *c == "profile").count(),
            3,
            "delve.profile reached on all three surfaces: {calls:?}"
        );
    }

    // ── status: the SAME report on the plugin-first and builtin paths ──
    let gw = gateway_path(&agent, &owner, "status").await;
    let tui = tui_path(&agent, &owner, "status");
    assert!(
        gw.contains("membership") && gw.contains("autonomy"),
        "status carries the standing AND the autonomy state: {gw}"
    );
    assert_eq!(
        gw, tui,
        "/delve status must give the same report on both paths\n--- gateway ---\n{gw}\n--- tui ---\n{tui}"
    );

    // Leave the process-global command table as it was found.
    veles_core::commands::purge_owner_commands(Some("module:atproto-cmd"));
    veles_core::bus::purge_owner_public_feeds(Some("module:atproto-cmd"));
}

/// The sync spelling answers even when a CURRENT-THREAD runtime is
/// entered (supervisor review of 9def8b33): `delve_command` is pub, so a
/// test harness or an embedder may call it from inside any runtime.
/// `Runtime::new().block_on` refuses to start inside an entered runtime
/// ("Cannot start a runtime from within a runtime") — the old branch
/// panicked here. The fix drives the borrowed future on a scoped OS
/// thread OUTSIDE any runtime context. RED on the old code: this test
/// panics with exactly that message. The multi_thread tests above cover
/// the block_in_place branch; this one covers the current-thread branch.
#[tokio::test(flavor = "current_thread")]
async fn the_sync_delve_answers_inside_a_current_thread_runtime() {
    let _turn = FLOW.lock().await;
    let (_home, _env) = veles_core::testenv::scratch_home();
    let _lock = veles_core::owner_alert::test_lock_async().await;
    let agent = veles_core::testenv::mock_agent("http://127.0.0.1:0/v1", "delve-x1-ct");
    let owner = Principal::known("irc:op", Role::Owner);
    // No stub services: status's standing half names the absence, the
    // autonomy half is core's own. Both must come back, not a panic.
    let out = tui_path(&agent, &owner, "status");
    assert!(
        out.contains("autonomy"),
        "the sync status answers inside a current-thread runtime: {out}"
    );
    assert!(
        out.contains("unavailable"),
        "the standing half names the plugin absence: {out}"
    );
    // A builtin verb that writes core state works too (the shared
    // commit's push has its own current-thread-safe shape).
    let out = tui_path(&agent, &owner, "pause ct-check");
    assert!(out.contains("paused"), "pause answers: {out}");
    let out = tui_path(&agent, &owner, "resume");
    assert!(out.contains("resumed"), "resume answers: {out}");
}

/// F1 (B's core review), the COMMAND door: `/delve pause` through the
/// sync dispatcher leaves the shared store mutex FREE while the
/// write-gate push runs. The probe try_locks the SAME store the agent
/// uses. RED on the current code: delve_pause_write passes a temporary
/// guard as the commit's argument — held across the push.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_command_pause_leaves_the_store_lock_free_during_the_push() {
    let _turn = FLOW.lock().await;
    let (_home, _env) = veles_core::testenv::scratch_home();
    let _lock = veles_core::owner_alert::test_lock_async().await;
    let agent = veles_core::testenv::mock_agent("http://127.0.0.1:0/v1", "delve-f1-cmd");
    let owner = Principal::known("irc:op", Role::Owner);
    let free = Arc::new(Mutex::new(Vec::<bool>::new()));
    let (s, f) = (agent.store.clone(), free.clone());
    services::register(
        stub_decl("delve.write_gate"),
        services::handler(move |_p, _cx| {
            let (s, f) = (s.clone(), f.clone());
            async move {
                let was_free = s.try_lock_ok().is_some();
                f.lock().unwrap().push(was_free);
                Ok(serde_json::Value::Null)
            }
        }),
    )
    .expect("probe gate");
    let out = tui_path(&agent, &owner, "pause f1 probe");
    assert!(out.contains("paused"), "{out}");
    assert_eq!(
        free.lock().unwrap().as_slice(),
        &[true],
        "the command pause must leave the shared store lock free during the push"
    );
    services::withdraw("delve.write_gate");
}

/// F2 (A's review, supervisor m87186a17c0f645f4): `/delve status` prints
/// the write quota and the skipped-mention count from the SAME
/// delve.status answer that carries the standing. A stub with a quota
/// block + skipped_mentions=3 + a pause reason: every field shows. A
/// second stub with quota null: the absence is NAMED, not a fake zero.
/// RED on the current code: delve_status_full prints only `rendered`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delve_status_shows_the_write_quota_and_skipped_mentions() {
    let _turn = FLOW.lock().await;
    let (_home, _env) = veles_core::testenv::scratch_home();
    let _lock = veles_core::owner_alert::test_lock_async().await;
    let agent = veles_core::testenv::mock_agent("http://127.0.0.1:0/v1", "delve-f2-status");
    let owner = Principal::known("irc:op", Role::Owner);
    services::register(
        stub_decl("delve.status"),
        services::handler(|_p, _cx| async move {
            Ok(serde_json::json!({
                "rendered": "membership: active",
                "membership": {"status": "active", "participation": "aiSystem", "did": "did:plc:bot"},
                "quota": {
                    "writes_left_hour": 14,
                    "writes_left_day": 97,
                    "reactions_left_hour": 58,
                    "inbound_turns_left_hour": 17,
                    "resets_at": 1765000000u64
                },
                "paused": "budget-spent",
                "skipped_mentions": 3,
                "shed_mentions": 2
            }))
        }),
    )
    .expect("status stub");
    let out = tui_path(&agent, &owner, "status");
    assert!(
        out.contains("write quota: 14 left this hour, 97 left today"),
        "the write quota shows: {out}"
    );
    assert!(
        out.contains("reactions: 58 left this hour"),
        "the reaction bucket shows: {out}"
    );
    assert!(
        out.contains("resets 2025-12-06"),
        "the reset time shows: {out}"
    );
    assert!(
        out.contains("writes paused: budget-spent"),
        "the pause reason shows: {out}"
    );
    assert!(
        out.contains("mentions skipped while paused: 3"),
        "the skipped count shows: {out}"
    );
    assert!(
        out.contains("inbound turns: 17 left this hour"),
        "the inbound-cap allowance shows: {out}"
    );
    assert!(
        out.contains("mentions shed by the inbound cap this hour: 2"),
        "the shed count shows: {out}"
    );
    // The same report on the gateway path (one status, every surface).
    let gw = gateway_path(&agent, &owner, "status").await;
    assert_eq!(gw, out, "status agrees across surfaces");
    services::withdraw("delve.status");
    // A null quota block: the absence is NAMED.
    services::register(
        stub_decl("delve.status"),
        services::handler(|_p, _cx| async move {
            Ok(serde_json::json!({
                "rendered": "membership: active",
                "membership": {"status": "active", "participation": "aiSystem", "did": "did:plc:bot"},
                "quota": null
            }))
        }),
    )
    .expect("status stub 2");
    let out = tui_path(&agent, &owner, "status");
    assert!(
        out.contains("write quota: not reported yet"),
        "a null quota is a named absence: {out}"
    );
    assert!(
        !out.contains("mentions skipped"),
        "no pause, no count → no skipped line: {out}"
    );
    assert!(
        !out.contains("inbound turns:") && !out.contains("mentions shed"),
        "a null quota shows no inbound line, no shed count: {out}"
    );
    services::withdraw("delve.status");
}

/// When the plugin is NOT running, join/profile/status-standing say so
/// plainly (the builtin still answers model/pause/resume).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delve_verbs_say_so_when_the_plugin_is_down() {
    let _turn = FLOW.lock().await;
    let (home, _env) = veles_core::testenv::scratch_home();
    let _lock = veles_core::owner_alert::test_lock_async().await;
    let agent = veles_core::testenv::mock_agent("http://127.0.0.1:0/v1", "delve-x1-down");
    let owner = Principal::known("irc:op", Role::Owner);
    // No module started, no stub services: the plugin is down. A REAL
    // invite file, so the join reaches the service call (the file read
    // is the builtin's own work and succeeds even with the plugin down).
    let invite = home.path().join("invite");
    std::fs::write(&invite, "INVITE-CODE\n").unwrap();
    let join_args = format!("join --invite-file {}", invite.to_str().unwrap());
    for (label, out) in [
        ("gateway", gateway_path(&agent, &owner, &join_args).await),
        ("desktop", desktop_path(&agent, &owner, &join_args).await),
        ("tui", tui_path(&agent, &owner, &join_args)),
    ] {
        assert!(
            out.contains("plugin") || out.contains("not running") || out.contains("no plugin"),
            "{label}: join must say the plugin is down plainly, got: {out}"
        );
        assert!(
            !out.contains("INVITE-CODE"),
            "{label}: the invite never echoes: {out}"
        );
    }
    // A MISSING file is still refused before any service call.
    let out = tui_path(
        &agent,
        &owner,
        "join --invite-file /nonexistent/delve-x1-down",
    );
    assert!(
        out.contains("cannot read the invite file"),
        "a missing file is the file error, not the plugin error: {out}"
    );
    // The builtin's own verbs still work without the plugin.
    let out = tui_path(&agent, &owner, "pause");
    assert!(
        out.contains("paused"),
        "pause works without the plugin: {out}"
    );
    let _ = tui_path(&agent, &owner, "resume");
}

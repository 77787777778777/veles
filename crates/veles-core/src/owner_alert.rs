//! Owner alerts for the Town's autonomy (PLAN-delve-town.md §4.5/§4.6).
//!
//! A pause, a resume, a quota fallback switch and an unreadable quota each
//! tell the owner. Two channels, one entry: a process-local recent list
//! the desktop already polls (`/api/fleet/alerts` merges [`recent`], so
//! the existing 30 s toast shows them with no Tcl change — T8 owns the
//! catalogs), and a best-effort send to the owner's home chat. Unlike
//! fleet alerts this needs no `[notify]` flags: the Town's own state
//! changes are the owner's business by default.
//!
//! "Alert once" (the unreadable-quota case) is [`alert_once`]: a dedupe
//! key held in the process, so a condition that stays true across turns
//! does not re-send every turn.

use std::collections::{HashSet, VecDeque};
use std::sync::{Mutex, OnceLock};

use serde_json::{json, Value};

use crate::lockutil::LockOk;

/// How many recent alerts the desktop may scroll back through.
pub(crate) const KEEP: usize = 100;

fn recent_cell() -> &'static Mutex<VecDeque<Value>> {
    static R: OnceLock<Mutex<VecDeque<Value>>> = OnceLock::new();
    R.get_or_init(Default::default)
}

fn seen_cell() -> &'static Mutex<HashSet<String>> {
    static S: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    S.get_or_init(Default::default)
}

/// The recent alerts, newest first, in the shape `/api/fleet/alerts`
/// already serves (the desktop renders `text` and `at`).
pub fn recent() -> Vec<Value> {
    recent_cell().lock_ok().iter().rev().cloned().collect()
}

fn remember(entry: Value) {
    let mut r = recent_cell().lock_ok();
    if r.len() == KEEP {
        r.pop_front();
    }
    r.push_back(entry);
}

/// Record an owner alert and best-effort send it to the home chat.
///
/// `kind` is a short machine tag (`delve.pause`, `delve.resume`,
/// `delve.fallback`, `delve.quota-unreadable`); `text` is the sentence the
/// owner reads. Returns whether the home-chat send took it.
pub fn alert(kind: &str, text: &str) -> bool {
    let sent = send_home(text);
    remember(json!({
        "at": chrono::Utc::now().to_rfc3339(),
        "kind": kind,
        "text": text,
        "sent": sent,
    }));
    sent
}

/// Alert ONCE per dedupe key: the first call for a key records and sends;
/// later calls with the same key do nothing until [`forget`] clears it.
/// Returns whether THIS call raised the alert.
pub fn alert_once(key: &str, kind: &str, text: &str) -> bool {
    {
        let mut seen = seen_cell().lock_ok();
        if seen.contains(key) {
            return false;
        }
        seen.insert(key.to_string());
    }
    alert(kind, text);
    true
}

/// Clear a dedupe key so the condition may alert again (e.g. the quota
/// became readable, then unreadable a second time).
pub fn forget(key: &str) {
    seen_cell().lock_ok().remove(key);
}

/// Test seam: the recent list and dedupe set are PROCESS-global, so
/// every test that counts entries (here AND the agent fallback-wiring
/// tests) must hold this one lock or they race each other.
///
/// Exposed under `test-support` as well as `cfg(test)`: the frontends'
/// tests (commands, desktop_api) count alerts too and reach this seam
/// through the feature, not through core's own cfg(test).
#[cfg(any(test, feature = "test-support"))]
pub fn test_lock() -> tokio::sync::MutexGuard<'static, ()> {
    // Sync tests are plain #[test] threads (no async context), so
    // blocking_lock is the documented seam; it panics if ever called
    // from an async context — those tests use test_lock_async instead.
    test_mutex().blocking_lock()
}

/// The same lock for ASYNC tests: a std MutexGuard held across an await
/// is clippy's await_holding_lock (and can deadlock a single-threaded
/// runtime), so the tokio tests hold the tokio guard of the SAME mutex.
/// Sync and async tests still serialise against each other.
#[cfg(any(test, feature = "test-support"))]
pub async fn test_lock_async() -> tokio::sync::MutexGuard<'static, ()> {
    test_mutex().lock().await
}

#[cfg(any(test, feature = "test-support"))]
fn test_mutex() -> &'static tokio::sync::Mutex<()> {
    static L: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();
    L.get_or_init(|| tokio::sync::Mutex::new(()))
}

/// Best-effort home-chat send. No `[notify]` flags: the Town's state is
/// the owner's business. `false` when there is no bus or no home chat
/// (the desktop list still carries the alert).
fn send_home(text: &str) -> bool {
    let Some(bus) = crate::bus::global_bus() else {
        return false;
    };
    let Some(chat) = crate::home::chat("telegram") else {
        return false;
    };
    bus.send_outbound(
        "telegram",
        crate::bus::OutboundMessage::plain(&chat, text.to_string(), crate::bus::MessageKind::Reply),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    // The recent list and the dedupe set are PROCESS-global (one
    // gateway, one list). Tests that count entries must not race each
    // other — the same serialization the fleet-watch tests use.

    /// An alert lands in the recent list, newest first, with its text.
    #[test]
    fn an_alert_is_recorded_newest_first() {
        let _g = test_lock();
        let before = recent().len();
        alert("delve.test", "the Town paused: budget spent");
        let r = recent();
        // N2: the list caps at KEEP, so once full it does not grow.
        assert_eq!(r.len(), (before + 1).min(KEEP));
        assert_eq!(r[0]["text"], "the Town paused: budget spent");
        assert_eq!(r[0]["kind"], "delve.test");
        assert!(r[0]["at"].as_str().is_some());
    }

    /// alert_once raises the first time and stays silent after.
    #[test]
    fn alert_once_fires_only_the_first_time() {
        let _g = test_lock();
        let key = "delve.quota-unreadable:test-once";
        forget(key);
        assert!(alert_once(
            key,
            "delve.quota-unreadable",
            "quota unreadable"
        ));
        assert!(!alert_once(
            key,
            "delve.quota-unreadable",
            "quota unreadable"
        ));
        // Forgetting lets it fire again.
        forget(key);
        assert!(alert_once(
            key,
            "delve.quota-unreadable",
            "quota unreadable"
        ));
        forget(key);
    }

    /// Different keys are independent.
    #[test]
    fn alert_once_keys_are_independent() {
        let _g = test_lock();
        let a = "delve.test:indep-a";
        let b = "delve.test:indep-b";
        forget(a);
        forget(b);
        assert!(alert_once(a, "delve.test", "a"));
        assert!(alert_once(b, "delve.test", "b"));
        assert!(!alert_once(a, "delve.test", "a"));
        forget(a);
        forget(b);
    }
}

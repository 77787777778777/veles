//! The restricted self the Town's own wakes run as (PLAN-delve-town.md
//! §4.5, D8/D11, T5).
//!
//! Self-driven turns read untrusted posts, so they never run on the
//! owner path (`run_session_wakeup_job`'s no-principal full access).
//! They run as `delve:self`: an explicit TOOL ALLOWLIST checked at the
//! same funnel every other tool call passes (`acl::gate_denial`), plus
//! per-turn caps — tool rounds and wall time — that bound what one wake
//! can spend even inside the allowlist.
//!
//! The allowlist is EXACT (D11): Town reads, the write tools inside the
//! plugin's quota, the next-wake setter, stop-interacting, and read-only
//! web fetch. No shell, files, config, cron, sessions, delegation, or
//! memory writes. A tool not on the list is refused by name — including
//! tools registered later, which is the point of an allowlist over a
//! capability set.

use crate::acl::{Cap, Principal, Role};
use std::collections::BTreeSet;

/// The subject string, as `[limits.by_subject]` keys it and the store's
/// budget ledger names it.
pub const SELF_SUBJECT: &str = "delve:self";

/// The long-lived session the scheduler wakes.
pub const TOWN_SESSION: &str = "delve:town";

/// D11's allowlist, verbatim. `delve_query` is the Town read tool's name
/// in A's module (contract: services delve.query etc.); both spellings
/// of the read are listed so a rename on A's side is a config-visible
/// diff, not a silent grant. `delve_notes` is D11's "memory writes
/// inside its own Town notes" — C's T7 tool (list/create/delete of the
/// bot's OWN notes). `delve_groups` stays OFF the list: join, feed and
/// invites are not in D11's proposal, and the owner should see that
/// line here rather than discover it in a refusal.
pub const SELF_TOOLS: &[&str] = &[
    "delve_read",
    "delve_query",
    "delve_post",
    "delve_react",
    "delve_stop_interacting",
    "delve_next_wake",
    "delve_notes",
    "web_extract",
];

/// Default tool rounds one self-driven turn may run.
pub const DEFAULT_TURN_TOOL_ROUNDS: u32 = 40;

/// Default wall time one self-driven turn may take, seconds.
pub const DEFAULT_TURN_WALL_SECS: u64 = 600;

/// Is this principal the Town's own restricted self?
pub fn is_self(who: &Principal) -> bool {
    who.subject == SELF_SUBJECT
}

/// The principal a self-driven wake runs as. Role::User is the closest
/// standing rung (no admin caps), but the ALLOWLIST — not the role's
/// caps — is what admits tools; the caps here only carry what the
/// allowlisted tools' own gates ask for (Web for the fetch).
pub fn self_principal() -> Principal {
    let mut p = Principal::known(SELF_SUBJECT, Role::User);
    p.caps = BTreeSet::from([Cap::Chat, Cap::Web]);
    p.via = Some("delve autonomy (D8: never the owner path)".into());
    p
}

/// The allowlist refusal, or None when the tool is on the list. Checked
/// in `gate_denial` BEFORE capability classification: an allowlist is
/// not a capability — `terminal` held by a User-role principal is still
/// refused here.
pub fn allowlist_denial(target: &str) -> Option<String> {
    if SELF_TOOLS.contains(&target) {
        return None;
    }
    Some(format!(
        "[delve] '{target}' is not on the self-driven allowlist ({}). \
         A Town wake may read the Town, post/react inside the quota, set \
         its next wake, stop interacting, keep its own Town notes, and \
         fetch a web page read-only — nothing else.",
        SELF_TOOLS.join(", ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The allowlist is EXACTLY D11's list — the brief's most important
    /// test: red if terminal, cronjob, config, sessions or delegate_task
    /// appear.
    #[test]
    fn the_self_tool_list_is_exactly_the_allowlist() {
        let want: BTreeSet<&str> = [
            "delve_read",
            "delve_query",
            "delve_post",
            "delve_react",
            "delve_stop_interacting",
            "delve_next_wake",
            "delve_notes",
            "web_extract",
        ]
        .into_iter()
        .collect();
        let got: BTreeSet<&str> = SELF_TOOLS.iter().copied().collect();
        assert_eq!(got, want, "the allowlist drifted from D11");
        for forbidden in [
            "terminal",
            "cronjob",
            "config",
            "sessions",
            "delegate_task",
            "write_file",
            "patch",
            "memory",
            "execute_code",
            "shell",
            "tcl_eval",
            // D11's line: groups (join, feed, invites) are NOT proposed.
            "delve_groups",
        ] {
            assert!(
                allowlist_denial(forbidden).is_some(),
                "{forbidden} must be refused for delve:self"
            );
        }
        for allowed in SELF_TOOLS {
            assert!(allowlist_denial(allowed).is_none(), "{allowed} is allowed");
        }
    }

    /// The self principal is never the owner: no All, subject keyed for
    /// budgets, and recognized by is_self.
    #[test]
    fn the_self_principal_is_not_the_owner() {
        let p = self_principal();
        assert!(is_self(&p));
        assert!(!p.has(Cap::All));
        assert!(!p.has(Cap::Shell));
        assert!(!p.has(Cap::Cron));
        assert!(!p.has(Cap::Delegate));
        assert!(!p.has(Cap::FileWrite));
        assert_eq!(p.budget_key(), SELF_SUBJECT);
        assert!(!is_self(&Principal::owner()));
    }

    /// gate_denial refuses an off-list tool for delve:self even though
    /// the User role HOLDS the capability — the allowlist beats the
    /// role. And it admits an on-list tool the caps carry.
    #[test]
    fn the_allowlist_beats_the_roles_capabilities() {
        let cfg = crate::config::VelesConfig::default();
        let p = self_principal();
        // User role holds Shell — the allowlist must still refuse it.
        let mut shell_holder = p.clone();
        shell_holder.caps.insert(Cap::Shell);
        let d = crate::acl::gate_denial("terminal", &cfg, &shell_holder);
        assert!(d.is_some(), "terminal is refused even with the cap");
        assert!(d.unwrap().contains("allowlist"), "the refusal names why");
        // The on-list web fetch passes (Web cap present).
        assert!(crate::acl::gate_denial("web_extract", &cfg, &p).is_none());
        // An owner is NOT subject to the allowlist.
        assert!(crate::acl::gate_denial("terminal", &cfg, &Principal::owner()).is_none());
    }

    /// The per-turn caps: delve:self carries the D11 defaults even on an
    /// unconfigured gateway; a config override wins; other subjects keep
    /// the global guard (None).
    #[test]
    fn the_self_subject_carries_per_turn_caps() {
        let limits = crate::acl::LimitsSection::default();
        assert_eq!(
            limits.turn_tool_rounds_for_subject(SELF_SUBJECT, SELF_SUBJECT),
            Some(DEFAULT_TURN_TOOL_ROUNDS)
        );
        assert_eq!(
            limits.turn_wall_secs_for_subject(SELF_SUBJECT, SELF_SUBJECT),
            Some(DEFAULT_TURN_WALL_SECS)
        );
        assert_eq!(
            limits.turn_tool_rounds_for_subject("irc:op", "irc:op"),
            None
        );
        assert_eq!(limits.turn_wall_secs_for_subject("irc:op", "irc:op"), None);
        let mut named = crate::acl::LimitsSection::default();
        named.by_subject.insert(
            SELF_SUBJECT.into(),
            crate::acl::SubjectBudgets {
                turn_tool_rounds: Some(7),
                turn_wall_secs: Some(30),
                ..Default::default()
            },
        );
        assert_eq!(
            named.turn_tool_rounds_for_subject(SELF_SUBJECT, SELF_SUBJECT),
            Some(7),
            "the config override wins over the default"
        );
        assert_eq!(
            named.turn_wall_secs_for_subject(SELF_SUBJECT, SELF_SUBJECT),
            Some(30)
        );
    }

    /// A delve:self turn runs on ITS round cap, not the config guard:
    /// cap 2 with three tool rounds offered halts on the third with the
    /// subject's number named. Deleting the set_cap at the turn boundary
    /// turns this red (the config guard is 500).
    #[tokio::test]
    async fn a_self_turn_runs_on_its_own_round_cap() {
        let (_home, _env) = crate::testenv::scratch_home();
        let args = serde_json::json!({ "url": "https://example.invalid/x" });
        let round = |id: &str| {
            let envelope = serde_json::json!({
                "choices": [{"delta": {"role": "assistant", "tool_calls": [{
                    "index": 0, "id": id,
                    "function": {"name": "web_extract", "arguments": args.to_string()}
                }]}}]
            });
            format!(
                "data: {}\n\ndata: [DONE]\n\n",
                serde_json::to_string(&envelope).unwrap()
            )
        };
        let url =
            crate::providers::tests::sse_server_seq(vec![round("c1"), round("c2"), round("c3")])
                .await;
        let agent = crate::testenv::mock_agent_with(&url, "self-round-cap", |cfg| {
            cfg.acl.limits.by_subject.insert(
                SELF_SUBJECT.into(),
                crate::acl::SubjectBudgets {
                    turn_tool_rounds: Some(2),
                    ..Default::default()
                },
            );
        });
        agent.set_principal(self_principal());
        let mut history = Vec::new();
        let tr = agent
            .run_turn(&mut history, "look around", None, |_| {})
            .await
            .expect("turn");
        assert!(
            tr.reply
                .contains("iteration budget exhausted (2 tool rounds)"),
            "the halt names the SUBJECT's cap: {}",
            tr.reply
        );
    }

    /// A delve:self turn ends at its wall-time cap, at the round
    /// boundary, saying so. 1 s cap; the FIRST provider response is
    /// delayed past it, so the second round boundary is deterministically
    /// over the cap (a fast refusal could otherwise finish inside it).
    #[tokio::test]
    async fn a_self_turn_ends_at_its_wall_cap() {
        let (_home, _env) = crate::testenv::scratch_home();
        // One delayed tool round: the response lands after the 1 s cap.
        let url = delayed_tool_round_server(1300).await;
        let agent = crate::testenv::mock_agent_with(&url, "self-wall-cap", |cfg| {
            cfg.acl.limits.by_subject.insert(
                SELF_SUBJECT.into(),
                crate::acl::SubjectBudgets {
                    turn_wall_secs: Some(1),
                    ..Default::default()
                },
            );
        });
        agent.set_principal(self_principal());
        let mut history = Vec::new();
        let tr = agent
            .run_turn(&mut history, "look around", None, |_| {})
            .await
            .expect("turn");
        assert!(
            tr.reply.contains("wall-time cap reached"),
            "the turn ends at the wall cap: {}",
            tr.reply
        );
    }

    /// A local SSE server whose ONE response (a web_extract tool round)
    /// is written `delay_ms` AFTER the whole request has been read — port
    /// 0, no network beyond loopback. Uses the shared fixture's delayed
    /// twin (`providers::tests::sse_server_seq_delayed`): read the WHOLE
    /// request (Content-Length), wait, write, flush, half-close and drain.
    /// A naive single-read server drops the socket with ~36 KB of agent
    /// request still unread; the kernel sends RST instead of FIN and
    /// Windows discards the reply (the T9 Windows blocker). One
    /// implementation, not a copy.
    async fn delayed_tool_round_server(delay_ms: u64) -> String {
        let args = serde_json::json!({ "url": "https://example.invalid/x" });
        let envelope = serde_json::json!({
            "choices": [{"delta": {"role": "assistant", "tool_calls": [{
                "index": 0, "id": "w1",
                "function": {"name": "web_extract", "arguments": args.to_string()}
            }]}}]
        });
        let body = format!(
            "data: {}\n\ndata: [DONE]\n\n",
            serde_json::to_string(&envelope).unwrap()
        );
        crate::providers::tests::sse_server_seq_delayed(
            vec![body],
            std::time::Duration::from_millis(delay_ms),
        )
        .await
    }

    /// The subject's cap does not leak: after a delve:self turn, an
    /// owner turn on the SAME agent runs on the config guard again.
    #[tokio::test]
    async fn the_subjects_cap_does_not_leak_into_the_next_turn() {
        let (_home, _env) = crate::testenv::scratch_home();
        let answer = "data: {\"choices\":[{\"delta\":{\"content\":\"done\"}}]}\n\ndata: [DONE]\n\n"
            .to_string();
        let url = crate::providers::tests::sse_server_seq(vec![answer.clone(), answer]).await;
        let agent = crate::testenv::mock_agent_with(&url, "self-cap-leak", |cfg| {
            cfg.agent.guards.max_iterations = 9;
            cfg.acl.limits.by_subject.insert(
                SELF_SUBJECT.into(),
                crate::acl::SubjectBudgets {
                    turn_tool_rounds: Some(1),
                    ..Default::default()
                },
            );
        });
        agent.set_principal(self_principal());
        let mut history = Vec::new();
        let _ = agent
            .run_turn(&mut history, "one", None, |_| {})
            .await
            .expect("self turn");
        assert_eq!(agent.iteration_cap_for_test(), 1);
        // The owner's turn: the boundary restores the config guard.
        agent.replace_principal(None);
        let _ = agent
            .run_turn(&mut history, "two", None, |_| {})
            .await
            .expect("owner turn");
        assert_eq!(
            agent.iteration_cap_for_test(),
            9,
            "the subject's cap must not leak into the next turn"
        );
    }
}

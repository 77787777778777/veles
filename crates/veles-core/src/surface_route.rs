//! The model route a surface's sessions run on, and the owner's runtime
//! control over it (PLAN-delve-town.md §4.6, T6).
//!
//! `[surfaces.<platform>]` in config names the route; the owner may
//! override it at runtime with `/delve model …`, `/surface route …` or
//! `POST /api/surfaces/:platform/route`. A runtime row (store meta,
//! `surfaceroute:<platform>`) beats the config table; clearing it falls
//! back to config. The route is applied to a session by
//! `Agent::apply_surface_route`, which never overwrites a hand override.
//!
//! The quota-read fallbacks (`[[surfaces.<platform>.fallbacks]]`) are
//! evaluated against the provider plan's windows before each turn; see
//! [`When`] for the condition grammar and `fallback` for the decision.

use crate::config::{SurfaceRoute, VelesConfig};
use crate::store::Store;
use crate::tokenplan::{plan_for_provider, Plan, QuotaSnapshot};

/// Store-meta prefix for a runtime surface route (one row per platform).
pub const ROUTE_PREFIX: &str = "surfaceroute:";

/// The route in force for a platform and where its route fields came
/// from: `"runtime"` when the owner's row names a route, else `"config"`.
///
/// R4: the runtime row overrides ONLY provider/model/reasoning. The
/// config table's `fallbacks` and `autonomy` always carry through — an
/// owner's `/delve model` edit must not silently drop the quota fallback
/// or the autonomy knobs. One function so `effective`, `report` and the
/// desktop GET cannot drift about the precedence.
pub fn resolved(
    cfg: &VelesConfig,
    store: Option<&Store>,
    platform: &str,
) -> (Option<SurfaceRoute>, &'static str) {
    let config = cfg.surfaces.get(platform).cloned();
    let runtime = store
        .and_then(|st| st.meta_get(&format!("{ROUTE_PREFIX}{platform}")))
        .and_then(|raw| serde_json::from_str::<SurfaceRoute>(&raw).ok())
        .filter(names_a_route);
    match runtime {
        Some(r) => {
            let mut merged = config.unwrap_or_default();
            merged.provider = r.provider;
            merged.model = r.model;
            merged.reasoning = r.reasoning;
            (Some(merged), "runtime")
        }
        None => (config.filter(names_a_route), "config"),
    }
}

/// The route in force for a platform: the runtime row's route fields
/// overlaid on the config table (fallbacks + autonomy from config), else
/// the config table. `None` when neither names a route.
pub fn effective(cfg: &VelesConfig, store: Option<&Store>, platform: &str) -> Option<SurfaceRoute> {
    resolved(cfg, store, platform).0
}

/// Does this table name any route field? A table with only autonomy or
/// fallbacks is meaningful for T5/T6 but is not itself a session route.
pub fn names_a_route(r: &SurfaceRoute) -> bool {
    r.provider.as_deref().is_some_and(|s| !s.trim().is_empty())
        || r.model.as_deref().is_some_and(|s| !s.trim().is_empty())
        || r.reasoning.as_deref().is_some_and(|s| !s.trim().is_empty())
}

/// Persist a runtime route for a platform (owner act). `None` clears the
/// row, falling back to config.
pub fn set_runtime(
    store: &Store,
    platform: &str,
    route: Option<&SurfaceRoute>,
) -> anyhow::Result<()> {
    let key = format!("{ROUTE_PREFIX}{platform}");
    match route {
        Some(r) => store.meta_set(&key, &serde_json::to_string(r)?),
        None => store.meta_delete(&key).map(|_| ()),
    }
}

/// Validate and persist an owner's route edit — the ONE implementation
/// behind `/delve model`, `/surface route` and the POST, so the three
/// doors cannot disagree about what a valid route is.
///
/// A named provider must be configured (a route that cannot resolve is
/// a config error, not a setting). All three fields empty clears the
/// runtime row. Returns the route now in force for the platform.
pub fn set_route(
    cfg: &VelesConfig,
    store: &Store,
    platform: &str,
    provider: Option<&str>,
    model: Option<&str>,
    reasoning: Option<&str>,
) -> Result<SurfaceRoute, String> {
    let clean = |o: Option<&str>| {
        o.map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let (p, m, r) = (clean(provider), clean(model), clean(reasoning));
    if let Some(p) = &p {
        if cfg.provider(p).is_none() {
            let known: Vec<&str> = cfg
                .custom_providers
                .iter()
                .map(|x| x.name.as_str())
                .collect();
            return Err(format!(
                "provider '{p}' is not configured — known: {}",
                known.join(", ")
            ));
        }
    }
    let route = SurfaceRoute {
        provider: p,
        model: m,
        reasoning: r,
        ..Default::default()
    };
    let stored = names_a_route(&route).then_some(&route);
    set_runtime(store, platform, stored).map_err(|e| format!("{e:#}"))?;
    Ok(effective(cfg, Some(store), platform).unwrap_or(route))
}

/// One line reporting the route in force for a platform, and where it
/// came from (the owner's runtime row or the config table).
pub fn report(cfg: &VelesConfig, store: &Store, platform: &str) -> String {
    let (route, source) = resolved(cfg, Some(store), platform);
    match route {
        Some(r) => format!(
            "{platform}: {} / {}{} ({source})",
            r.provider.as_deref().unwrap_or("(default provider)"),
            r.model.as_deref().unwrap_or("(provider default)"),
            r.reasoning
                .as_deref()
                .map(|x| format!(", reasoning {x}"))
                .unwrap_or_default()
        ),
        None => format!("{platform}: no surface route — sessions start on [model] default"),
    }
}

/// A quota-window condition: `month >= 0.95`, `5-hour > 0.9`.
///
/// The window is one of the plan reader's labels (`month`, `weekly`,
/// `5-hour`); the op `>=` or `>`; the fraction a number in 0..=1. An
/// unparseable condition is a CONFIG ERROR (the load refuses it), never
/// a rule that quietly never fires.
#[derive(Debug, Clone, PartialEq)]
pub struct When {
    pub window: String,
    pub gte: bool,
    pub fraction: f64,
}

impl When {
    /// Parse a `when` string. `Err` carries a message naming the problem.
    ///
    /// Splits on the OPERATOR, not on whitespace, so `month >= 0.95` and
    /// `month>=0.95` are the same condition (spaces around the operator
    /// are optional).
    pub fn parse(s: &str) -> Result<When, String> {
        let s = s.trim();
        // ">=" before ">": the two-character operator must win, or
        // "month>=0.95" would parse as ">" with a fraction "=0.95".
        let (window, gte, frac) = if let Some((w, f)) = s.split_once(">=") {
            (w, true, f)
        } else if let Some((w, f)) = s.split_once('>') {
            (w, false, f)
        } else {
            return Err(format!("when {s:?}: expected `<window> >= <fraction>`"));
        };
        let window = window.trim().to_ascii_lowercase();
        if !matches!(window.as_str(), "month" | "weekly" | "5-hour") {
            return Err(format!(
                "when {s:?}: window {window:?} is not one of month, weekly, 5-hour"
            ));
        }
        let fraction: f64 = frac
            .trim()
            .parse()
            .map_err(|_| format!("when {s:?}: {frac:?} is not a number"))?;
        if !(0.0..=1.0).contains(&fraction) {
            return Err(format!("when {s:?}: fraction {fraction} is outside 0..1"));
        }
        Ok(When {
            window,
            gte,
            fraction,
        })
    }

    /// Does this condition hold for a window reading? `None` (the API did
    /// not report the window) never satisfies a condition — an absence is
    /// not a zero.
    pub fn holds(&self, used_fraction: Option<f64>) -> bool {
        match used_fraction {
            Some(f) => {
                if self.gte {
                    f >= self.fraction
                } else {
                    f > self.fraction
                }
            }
            None => false,
        }
    }
}

/// Validate every fallback condition in the config. Called at load; an
/// unparseable `when` fails the load by name (maintainer review: never
/// quietly never fire).
pub fn validate_fallbacks(cfg: &VelesConfig) -> Result<(), String> {
    for (platform, route) in &cfg.surfaces {
        for (i, fb) in route.fallbacks.iter().enumerate() {
            When::parse(&fb.when)
                .map_err(|e| format!("[surfaces.{platform}] fallback #{}: {e}", i + 1))?;
            if fb.provider.trim().is_empty() || fb.model.trim().is_empty() {
                return Err(format!(
                    "[surfaces.{platform}] fallback #{} names no provider/model",
                    i + 1
                ));
            }
        }
    }
    Ok(())
}

/// What the quota reading says a surface should do BEFORE its next turn
/// (PLAN-delve-town.md §4.6, D9).
///
/// The decision reads the provider plan's WINDOWS, never error text: a
/// burst 429 with the month below the threshold is a `Stay` (the caller
/// retries after 60 s), not a switch. An unreadable quota is a
/// `StayAlert` — stay on the route and tell the owner ONCE.
#[derive(Debug, Clone, PartialEq)]
pub enum FallbackDecision {
    /// Keep the current route; nothing to say.
    Stay,
    /// Keep the current route, but the quota could not be read — alert
    /// the owner once (the caller dedupes).
    StayAlert,
    /// Switch to this fallback route; tell the owner.
    Switch {
        provider: String,
        model: String,
        reasoning: Option<String>,
    },
}

/// Evaluate a surface route's fallbacks against a quota snapshot.
///
/// `snap` is the latest reading (`tokenplan::for_display`), or `None`
/// when nothing has ever arrived. The route's own provider decides which
/// plan's windows are read; a provider with no plan mapping (a local
/// mock) has no quota to be unreadable, so it stays silently.
pub fn fallback_decision(route: &SurfaceRoute, snap: Option<&QuotaSnapshot>) -> FallbackDecision {
    if route.fallbacks.is_empty() {
        return FallbackDecision::Stay;
    }
    let Some(provider) = route.provider.as_deref() else {
        return FallbackDecision::Stay;
    };
    let Some(plan) = plan_for_provider(provider) else {
        // No plan behind this provider — no quota to read or miss.
        return FallbackDecision::Stay;
    };
    let Some(snap) = snap else {
        return FallbackDecision::StayAlert;
    };
    if plan_is_unreadable(plan, snap) {
        return FallbackDecision::StayAlert;
    }
    for fb in &route.fallbacks {
        let Ok(when) = When::parse(&fb.when) else {
            // Load validation refuses these; a runtime row that somehow
            // carries one must not switch on a condition it cannot read.
            continue;
        };
        let fraction = window_fraction(plan, snap, &when.window);
        if when.holds(fraction) {
            return FallbackDecision::Switch {
                provider: fb.provider.clone(),
                model: fb.model.clone(),
                reasoning: fb.reasoning.clone(),
            };
        }
    }
    FallbackDecision::Stay
}

/// The quota reading to judge a surface by, or `None` when there is no
/// usable one (N3).
///
/// `for_display` returns the last reading whatever its age — right for a
/// paint path, wrong for a decision: a reading hours old (the poller
/// failing) is not the truth about the account now. A reading older than
/// `3 × poll_secs` is treated as unreadable, so the caller stays and
/// alerts once rather than switching (or refusing to switch) on stale
/// numbers. With the poll off (`poll_secs == 0`) there is no staleness
/// ceiling — the cache is filled on demand and its age is not a fault.
pub fn current_reading(cfg: &VelesConfig) -> Option<QuotaSnapshot> {
    let (snap, age) = crate::tokenplan::for_display(cfg)?;
    let poll = cfg.tokenplan.poll_secs;
    if poll > 0 && age > std::time::Duration::from_secs(poll.saturating_mul(3)) {
        return None;
    }
    Some(snap)
}

/// Did the plan's own read fail (as opposed to merely not report a
/// window)? An error string with no data is the expired-console-session
/// shape: unreadable, not zero.
fn plan_is_unreadable(plan: Plan, snap: &QuotaSnapshot) -> bool {
    match plan {
        Plan::Personal => snap.personal.is_none() && snap.personal_error.is_some(),
        Plan::Team => snap.team.is_none() && snap.team_error.is_some(),
        Plan::Zai => snap.zai.is_none() && snap.zai_error.is_some(),
        Plan::Kimi => snap.kimi.is_none() && snap.kimi_error.is_some(),
    }
}

/// The used fraction of one named window (`month`, `weekly`, `5-hour`)
/// for a plan. `None` when the plan did not report that window — an
/// absence, never a zero.
fn window_fraction(plan: Plan, snap: &QuotaSnapshot, window: &str) -> Option<f64> {
    let find = |ws: &[crate::tokenplan::Window]| {
        ws.iter()
            .find(|w| w.label == window)
            .and_then(|w| w.used_fraction)
    };
    match plan {
        Plan::Personal => snap.personal.as_ref().and_then(|p| find(&p.windows)),
        Plan::Kimi => snap.kimi.as_ref().and_then(|k| find(&k.windows)),
        // Team and z.ai pool by credits, not rolling windows; a window
        // condition on them has no reading to hold against.
        Plan::Team | Plan::Zai => None,
    }
}

/// What to do with a rate-limit (429) error on a surface that has
/// quota-read fallbacks (PLAN-delve-town.md §4.6, D9).
///
/// The quota-read fallback already ran before the turn; a 429 that still
/// arrives is a BURST (the month below the threshold), a spent 5-hour
/// window, or a month that crossed the threshold MID-TURN. A burst retries
/// after 60 s; a spent 5-hour window waits for its `resets_at`; a month
/// that now says Switch ends the turn so the next one starts on the
/// fallback. This reads the windows, never the error text.
#[derive(Debug, Clone, PartialEq)]
pub enum RateLimitAction {
    /// Retry the same route after this many seconds (no switch).
    RetryAfter(u64),
    /// The month crossed a fallback threshold during the turn: end it, so
    /// the next turn starts on the fallback route (no mid-turn re-route).
    Switch,
    /// Not a surface-fallback concern — the normal failover policy decides.
    NotOurs,
}

/// The burst cooldown the plan prescribes (seconds).
pub const BURST_RETRY_SECS: u64 = 60;

/// R3b: the most consecutive burst/wait retries on ONE route before the
/// turn ends. Ten 60 s cooldowns is about ten minutes — past that a route
/// that keeps 429ing is not coming back this turn, and looping until the
/// month resets (weeks) with no alert is the bug this caps.
pub const MAX_SURFACE_WAITS: u32 = 10;

/// Decide a 429 on a surface route.
///
/// `failed_provider` is the provider that ACTUALLY 429'd (the route in
/// force, `routes[idx]`), NOT the base route's provider — after a switch
/// to the Kimi fallback, a Kimi 429 must read Kimi's windows (R2). `now`
/// is passed in so the decision is pure and testable. A route with no
/// fallbacks, or a failed provider with no plan, is `NotOurs`.
pub fn rate_limit_action(
    route: &SurfaceRoute,
    failed_provider: &str,
    snap: Option<&QuotaSnapshot>,
    now: chrono::DateTime<chrono::Utc>,
) -> RateLimitAction {
    if route.fallbacks.is_empty() {
        return RateLimitAction::NotOurs;
    }
    let Some(plan) = plan_for_provider(failed_provider) else {
        return RateLimitAction::NotOurs;
    };
    if let Some(snap) = snap {
        // R3a: the month crossed a fallback threshold during the turn.
        // End the turn; the next one starts on the fallback. But only when
        // the decided fallback is a DIFFERENT provider from the one that
        // failed (R5): once the session is already ON the kimi fallback,
        // the base ali reading still says Switch, and returning Switch
        // here would end every kimi burst instead of retrying it. On the
        // fallback route the burst / 5-hour logic below applies to its
        // own plan.
        if let FallbackDecision::Switch { provider, .. } = fallback_decision(route, Some(snap)) {
            if provider != failed_provider {
                return RateLimitAction::Switch;
            }
        }
        // R1: wait for the 5-hour reset ONLY when that window is spent
        // (used_fraction >= 1.0). A rolling window always reports a future
        // reset; an UNSPENT one (0.43, resets in 3 h) is a burst, not a
        // five-hour wait. An unreported fraction is not spent.
        let spent = window_fraction(plan, snap, "5-hour").is_some_and(|f| f >= 1.0);
        if spent {
            if let Some(reset) = window_reset(plan, snap, "5-hour") {
                if reset > now {
                    let secs = (reset - now).num_seconds().max(1) as u64;
                    return RateLimitAction::RetryAfter(secs);
                }
            }
        }
    }
    // Otherwise a burst: retry after the cooldown, no switch.
    RateLimitAction::RetryAfter(BURST_RETRY_SECS)
}

/// The reset time of one named window for a plan, if reported.
fn window_reset(
    plan: Plan,
    snap: &QuotaSnapshot,
    window: &str,
) -> Option<chrono::DateTime<chrono::Utc>> {
    let find = |ws: &[crate::tokenplan::Window]| {
        ws.iter()
            .find(|w| w.label == window)
            .and_then(|w| w.resets_at)
    };
    match plan {
        Plan::Personal => snap.personal.as_ref().and_then(|p| find(&p.windows)),
        Plan::Kimi => snap.kimi.as_ref().and_then(|k| find(&k.windows)),
        Plan::Team | Plan::Zai => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::SurfaceFallback;

    fn cfg_with(platform: &str, route: SurfaceRoute) -> VelesConfig {
        let mut cfg = VelesConfig::default();
        cfg.surfaces.insert(platform.into(), route);
        cfg
    }

    fn route(provider: &str, model: &str) -> SurfaceRoute {
        SurfaceRoute {
            provider: Some(provider.into()),
            model: Some(model.into()),
            ..Default::default()
        }
    }

    /// The config table is the route when no runtime row exists.
    #[test]
    fn effective_reads_the_config_table() {
        let cfg = cfg_with("delve", route("p", "m"));
        let r = effective(&cfg, None, "delve").expect("route");
        assert_eq!(r.model.as_deref(), Some("m"));
        assert!(effective(&cfg, None, "irc").is_none());
    }

    /// A runtime row beats config; clearing it falls back to config.
    #[test]
    fn a_runtime_row_beats_config_and_clears_back_to_it() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("r.db")).unwrap();
        let cfg = cfg_with("delve", route("config-p", "config-m"));
        set_runtime(&store, "delve", Some(&route("runtime-p", "runtime-m"))).unwrap();
        let r = effective(&cfg, Some(&store), "delve").expect("route");
        assert_eq!(r.provider.as_deref(), Some("runtime-p"));
        assert_eq!(r.model.as_deref(), Some("runtime-m"));
        set_runtime(&store, "delve", None).unwrap();
        let r = effective(&cfg, Some(&store), "delve").expect("route");
        assert_eq!(r.model.as_deref(), Some("config-m"));
    }

    /// R4: an owner's route edit overrides ONLY provider/model/reasoning.
    /// The config table's fallbacks and autonomy carry through — a
    /// `/delve model` (or the POST) must not silently drop the quota
    /// fallback or the autonomy knobs.
    #[test]
    fn a_runtime_edit_keeps_the_config_fallbacks_and_autonomy() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("r4.db")).unwrap();
        let mut base = route("ali-token-plan-personal", "qwen4-max");
        base.fallbacks.push(SurfaceFallback {
            provider: "kimi-coding-plan".into(),
            model: "k3.1-pro".into(),
            reasoning: None,
            when: "month >= 0.95".into(),
        });
        base.autonomy = Some(crate::config::SurfaceAutonomy {
            enabled: true,
            provider: Some("ali-token-plan-personal".into()),
            model: Some("qwen4-max".into()),
            reasoning: Some("high".into()),
            ..Default::default()
        });
        let mut cfg = cfg_with("delve", base);
        // set_route validates the named provider against the config, so
        // both the base and the fallback target must be configured.
        cfg.custom_providers = vec![
            crate::config::ProviderEntry {
                name: "ali-token-plan-personal".into(),
                base_url: "http://127.0.0.1:0/v1".into(),
                api_mode: "chat_completions".into(),
                ..Default::default()
            },
            crate::config::ProviderEntry {
                name: "kimi-coding-plan".into(),
                base_url: "http://127.0.0.1:0/v1".into(),
                api_mode: "chat_completions".into(),
                ..Default::default()
            },
        ];
        // The owner edits the route through the same door the commands use.
        set_route(
            &cfg,
            &store,
            "delve",
            Some("kimi-coding-plan"),
            Some("k3.1-pro"),
            None,
        )
        .unwrap();
        let r = effective(&cfg, Some(&store), "delve").expect("route");
        assert_eq!(r.provider.as_deref(), Some("kimi-coding-plan"), "edit wins");
        assert_eq!(r.model.as_deref(), Some("k3.1-pro"));
        assert_eq!(
            r.fallbacks.len(),
            1,
            "the config fallback survives the edit"
        );
        assert_eq!(r.fallbacks[0].when, "month >= 0.95");
        assert!(
            r.autonomy.is_some(),
            "the config autonomy survives the edit"
        );
        // The fallback is still live: with the BASE route (ali) in force,
        // a spent ali month switches to kimi. (After the owner's edit the
        // route IS kimi, so the ali→kimi fallback no longer applies — the
        // point is that the edit did not DROP it from the table.)
        let mut base_route = r.clone();
        base_route.provider = Some("ali-token-plan-personal".into());
        base_route.model = Some("qwen4-max".into());
        assert!(matches!(
            fallback_decision(&base_route, Some(&snap_with_month(Some(0.96)))),
            FallbackDecision::Switch { .. }
        ));
    }

    /// R4: resolved() reports the source — runtime when the owner's row
    /// names a route, config otherwise — and is the one precedence both
    /// effective() and report() read.
    #[test]
    fn resolved_reports_the_source_of_the_route_fields() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("r4src.db")).unwrap();
        let cfg = cfg_with("delve", route("config-p", "config-m"));
        let (r, source) = resolved(&cfg, Some(&store), "delve");
        assert_eq!(source, "config");
        assert_eq!(r.unwrap().model.as_deref(), Some("config-m"));
        set_runtime(&store, "delve", Some(&route("runtime-p", "runtime-m"))).unwrap();
        let (r, source) = resolved(&cfg, Some(&store), "delve");
        assert_eq!(source, "runtime");
        assert_eq!(r.unwrap().model.as_deref(), Some("runtime-m"));
    }

    /// The condition grammar: window, op, fraction.
    #[test]
    fn when_parses_the_window_condition() {
        let w = When::parse("month >= 0.95").unwrap();
        assert_eq!(w.window, "month");
        assert!(w.gte);
        assert_eq!(w.fraction, 0.95);
        assert!(w.holds(Some(0.96)));
        assert!(w.holds(Some(0.95)));
        assert!(!w.holds(Some(0.94)));
        assert!(!w.holds(None), "an unreported window never satisfies");

        let gt = When::parse("5-hour > 0.9").unwrap();
        assert!(!gt.gte);
        assert!(gt.holds(Some(0.91)));
        assert!(!gt.holds(Some(0.9)));
    }

    /// Both spellings parse: with or without spaces around the operator
    /// (maintainer nit — split on the operator, not on whitespace).
    #[test]
    fn when_accepts_the_unspaced_spelling_too() {
        let w = When::parse("month>=0.95").unwrap();
        assert_eq!(w.window, "month");
        assert!(w.gte);
        assert_eq!(w.fraction, 0.95);
        let g = When::parse("5-hour>0.9").unwrap();
        assert!(!g.gte);
        assert_eq!(g.fraction, 0.9);
        // Mixed spacing is the same condition.
        assert_eq!(When::parse("month >=0.95").unwrap(), w);
        assert_eq!(When::parse("month>= 0.95").unwrap(), w);
    }

    /// An unparseable condition is an error, not a silent never-fire.
    #[test]
    fn a_bad_when_is_an_error() {
        assert!(When::parse("month").is_err());
        assert!(When::parse("month >= abc").is_err());
        assert!(When::parse("month >= 1.5").is_err());
        assert!(When::parse("fortnight >= 0.5").is_err());
        assert!(When::parse("month == 0.5").is_err());
    }

    /// The load validation refuses a bad fallback condition by name.
    #[test]
    fn validate_fallbacks_refuses_a_bad_when() {
        let mut r = route("p", "m");
        r.fallbacks.push(SurfaceFallback {
            provider: "q".into(),
            model: "n".into(),
            reasoning: None,
            when: "month >= nope".into(),
        });
        let cfg = cfg_with("delve", r);
        let e = validate_fallbacks(&cfg).unwrap_err();
        assert!(e.contains("delve") && e.contains("fallback"), "{e}");

        let mut ok = route("p", "m");
        ok.fallbacks.push(SurfaceFallback {
            provider: "q".into(),
            model: "n".into(),
            reasoning: None,
            when: "month >= 0.95".into(),
        });
        assert!(validate_fallbacks(&cfg_with("delve", ok)).is_ok());
    }

    // ── T6 quota-read fallback decision (PLAN-delve-town.md §4.6, D9) ──
    // RED first: `fallback_decision` does not exist yet.

    use crate::tokenplan::{PersonalQuota, QuotaSnapshot, Window};
    use chrono::{TimeZone, Utc};

    fn snap_with_month(fraction: Option<f64>) -> QuotaSnapshot {
        QuotaSnapshot {
            fetched_at: Utc.with_ymd_and_hms(2026, 12, 4, 12, 0, 0).unwrap(),
            team: None,
            team_error: None,
            personal: Some(PersonalQuota {
                windows: vec![Window {
                    label: "month".into(),
                    used_fraction: fraction,
                    resets_at: Some(Utc.with_ymd_and_hms(2027, 1, 1, 0, 0, 0).unwrap()),
                }],
                free_tier: vec![],
            }),
            personal_error: None,
            zai: None,
            zai_error: None,
            kimi: None,
            kimi_error: None,
        }
    }

    fn fb_route() -> SurfaceRoute {
        let mut r = route("ali-token-plan-personal", "qwen4-max");
        r.fallbacks.push(SurfaceFallback {
            provider: "kimi-coding-plan".into(),
            model: "k3.1-pro".into(),
            reasoning: None,
            when: "month >= 0.95".into(),
        });
        r
    }

    /// A month reading at/over the threshold switches to the fallback.
    #[test]
    fn fallback_switches_when_the_month_window_is_spent() {
        let r = fb_route();
        let d = fallback_decision(&r, Some(&snap_with_month(Some(0.96))));
        match d {
            FallbackDecision::Switch {
                provider, model, ..
            } => {
                assert_eq!(provider, "kimi-coding-plan");
                assert_eq!(model, "k3.1-pro");
            }
            other => panic!("expected a switch at 0.96, got {other:?}"),
        }
        // Exactly at the threshold (>=) also switches.
        assert!(matches!(
            fallback_decision(&r, Some(&snap_with_month(Some(0.95)))),
            FallbackDecision::Switch { .. }
        ));
    }

    /// A month BELOW the threshold stays — a burst 429 here must not
    /// switch (the decision reads the window, never the error text).
    #[test]
    fn fallback_stays_when_the_month_is_below_the_threshold() {
        let r = fb_route();
        assert!(matches!(
            fallback_decision(&r, Some(&snap_with_month(Some(0.80)))),
            FallbackDecision::Stay
        ));
    }

    /// An unreadable quota (no snapshot, or the plan errored) stays and
    /// asks for ONE owner alert — never a switch on an absence.
    #[test]
    fn fallback_stays_and_alerts_once_when_the_quota_is_unreadable() {
        let r = fb_route();
        assert!(matches!(
            fallback_decision(&r, None),
            FallbackDecision::StayAlert
        ));
        let mut err = snap_with_month(None);
        err.personal = None;
        err.personal_error = Some("console session expired".into());
        assert!(matches!(
            fallback_decision(&r, Some(&err)),
            FallbackDecision::StayAlert
        ));
    }

    /// A window the API did not report (fraction None) is an absence, not
    /// a zero: it neither switches nor cries unreadable when the plan
    /// itself read fine.
    #[test]
    fn fallback_treats_an_unreported_window_as_absence_not_zero() {
        let r = fb_route();
        // The plan read (personal present) but the month fraction is None.
        assert!(matches!(
            fallback_decision(&r, Some(&snap_with_month(None))),
            FallbackDecision::Stay
        ));
    }

    /// No fallbacks configured → always stay, whatever the reading.
    #[test]
    fn fallback_with_no_entries_stays() {
        let r = route("ali-token-plan-personal", "qwen4-max");
        assert!(matches!(
            fallback_decision(&r, Some(&snap_with_month(Some(0.99)))),
            FallbackDecision::Stay
        ));
    }

    /// The first matching entry wins when several are configured.
    #[test]
    fn fallback_picks_the_first_matching_entry() {
        let mut r = route("ali-token-plan-personal", "qwen4-max");
        r.fallbacks.push(SurfaceFallback {
            provider: "first".into(),
            model: "m1".into(),
            reasoning: None,
            when: "month >= 0.90".into(),
        });
        r.fallbacks.push(SurfaceFallback {
            provider: "second".into(),
            model: "m2".into(),
            reasoning: None,
            when: "month >= 0.95".into(),
        });
        match fallback_decision(&r, Some(&snap_with_month(Some(0.96)))) {
            FallbackDecision::Switch { provider, .. } => assert_eq!(provider, "first"),
            other => panic!("expected the first entry, got {other:?}"),
        }
    }

    /// A provider with no plan mapping (a local mock) has no quota to
    /// read: stay, and do not alert — there is nothing to be unreadable.
    #[test]
    fn fallback_stays_silently_for_a_provider_with_no_plan() {
        let mut r = route("mock", "mock-model");
        r.fallbacks.push(SurfaceFallback {
            provider: "kimi-coding-plan".into(),
            model: "k3.1-pro".into(),
            reasoning: None,
            when: "month >= 0.95".into(),
        });
        assert!(matches!(
            fallback_decision(&r, None),
            FallbackDecision::Stay
        ));
    }

    // ── T6 burst / 5-hour retry decision (D9): a 429 on a fallback
    // surface retries, never switches. RED first: rate_limit_action. ──

    fn now() -> chrono::DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 4, 12, 0, 0).unwrap()
    }

    /// A burst 429 (month below the threshold) retries after 60 s — no
    /// switch, whatever the error text says.
    #[test]
    fn a_burst_429_retries_after_sixty_seconds_without_switching() {
        let r = fb_route();
        let snap = snap_with_month(Some(0.0528));
        assert_eq!(
            rate_limit_action(&r, "ali-token-plan-personal", Some(&snap), now()),
            RateLimitAction::RetryAfter(60)
        );
    }

    /// A spent 5-hour window waits for its resets_at, not a blind 60 s.
    #[test]
    fn a_spent_five_hour_window_waits_for_its_reset() {
        let r = fb_route();
        let mut snap = snap_with_month(Some(0.5));
        snap.personal.as_mut().unwrap().windows.push(Window {
            label: "5-hour".into(),
            used_fraction: Some(1.0),
            resets_at: Some(now() + chrono::Duration::seconds(1800)),
        });
        assert_eq!(
            rate_limit_action(&r, "ali-token-plan-personal", Some(&snap), now()),
            RateLimitAction::RetryAfter(1800)
        );
    }

    /// R1: an UNSPENT 5-hour window (0.43, reset in 3 h) is a burst, not a
    /// five-hour wait. A rolling window always reports a future reset;
    /// waiting for it on every burst is the bug — the live Kimi reading
    /// (5-hour 0.43) would have made every Kimi burst wait up to 5 hours.
    #[test]
    fn an_unspent_five_hour_window_is_a_burst_not_a_long_wait() {
        let r = fb_route();
        let mut snap = snap_with_month(Some(0.5));
        snap.personal.as_mut().unwrap().windows.push(Window {
            label: "5-hour".into(),
            used_fraction: Some(0.43),
            resets_at: Some(now() + chrono::Duration::seconds(3 * 3600)),
        });
        assert_eq!(
            rate_limit_action(&r, "ali-token-plan-personal", Some(&snap), now()),
            RateLimitAction::RetryAfter(60),
            "an unspent window must not wait for its reset"
        );
    }

    /// R1: a 5-hour window the API did not report a fraction for is not
    /// spent — an absence is not a 1.0.
    #[test]
    fn an_unreported_five_hour_fraction_is_not_spent() {
        let r = fb_route();
        let mut snap = snap_with_month(Some(0.5));
        snap.personal.as_mut().unwrap().windows.push(Window {
            label: "5-hour".into(),
            used_fraction: None,
            resets_at: Some(now() + chrono::Duration::seconds(1800)),
        });
        assert_eq!(
            rate_limit_action(&r, "ali-token-plan-personal", Some(&snap), now()),
            RateLimitAction::RetryAfter(60)
        );
    }

    /// A 5-hour reset already in the past falls back to the burst cooldown.
    #[test]
    fn a_past_five_hour_reset_falls_back_to_the_burst_cooldown() {
        let r = fb_route();
        let mut snap = snap_with_month(Some(0.5));
        snap.personal.as_mut().unwrap().windows.push(Window {
            label: "5-hour".into(),
            used_fraction: Some(1.0),
            resets_at: Some(now() - chrono::Duration::seconds(10)),
        });
        assert_eq!(
            rate_limit_action(&r, "ali-token-plan-personal", Some(&snap), now()),
            RateLimitAction::RetryAfter(60)
        );
    }

    /// R2: the windows read are the FAILED provider's plan, not the base
    /// route's. A session switched to the Kimi fallback, Kimi's 5-hour
    /// spent with a reset in 30 min, waits 1800 s — reading Kimi's windows
    /// even though the base route is Ali.
    #[test]
    fn the_failed_providers_plan_is_read_not_the_base_routes() {
        let r = fb_route(); // base = ali-token-plan-personal
        let mut snap = snap_with_month(Some(0.5)); // Ali month unspent
        snap.kimi = Some(crate::tokenplan::KimiQuota {
            windows: vec![Window {
                label: "5-hour".into(),
                used_fraction: Some(1.0),
                resets_at: Some(now() + chrono::Duration::seconds(1800)),
            }],
        });
        assert_eq!(
            rate_limit_action(&r, "kimi-coding-plan", Some(&snap), now()),
            RateLimitAction::RetryAfter(1800),
            "a Kimi 429 reads Kimi's spent 5-hour window, not Ali's month"
        );
    }

    /// R3a: a month that crossed the fallback threshold MID-TURN ends the
    /// turn (Switch), so the next one starts on the fallback — not an
    /// endless 60 s retry until the month resets weeks later.
    #[test]
    fn a_month_spent_mid_turn_ends_the_turn_to_switch() {
        let r = fb_route();
        let snap = snap_with_month(Some(0.96));
        assert_eq!(
            rate_limit_action(&r, "ali-token-plan-personal", Some(&snap), now()),
            RateLimitAction::Switch
        );
    }

    /// R5: once the session is ON the kimi fallback (because ali's month
    /// is spent), a kimi BURST is retried, not ended. The base ali reading
    /// still says Switch, but the decided fallback (kimi) is the provider
    /// that failed — so there is nowhere to switch to, and the burst logic
    /// applies to kimi's own plan (5-hour 0.43 = unspent = 60 s).
    #[test]
    fn a_burst_on_the_fallback_route_is_retried_not_ended() {
        let r = fb_route(); // base ali, fallback kimi at month >= 0.95
        let mut snap = snap_with_month(Some(0.96)); // ali month spent
        snap.kimi = Some(crate::tokenplan::KimiQuota {
            windows: vec![Window {
                label: "5-hour".into(),
                used_fraction: Some(0.43),
                resets_at: Some(now() + chrono::Duration::seconds(3 * 3600)),
            }],
        });
        assert_eq!(
            rate_limit_action(&r, "kimi-coding-plan", Some(&snap), now()),
            RateLimitAction::RetryAfter(60),
            "a kimi burst on the kimi fallback is a 60 s retry, not a turn-end"
        );
    }

    /// A route with no fallbacks is not the surface-fallback's concern.
    #[test]
    fn a_route_without_fallbacks_is_not_ours() {
        let r = route("ali-token-plan-personal", "qwen4-max");
        assert_eq!(
            rate_limit_action(
                &r,
                "ali-token-plan-personal",
                Some(&snap_with_month(Some(0.5))),
                now()
            ),
            RateLimitAction::NotOurs
        );
    }

    /// A failed provider with no plan mapping (a local mock) is not the
    /// surface-fallback's concern either.
    #[test]
    fn a_failed_provider_with_no_plan_is_not_ours() {
        let r = fb_route();
        assert_eq!(
            rate_limit_action(&r, "mock", Some(&snap_with_month(Some(0.5))), now()),
            RateLimitAction::NotOurs
        );
    }

    // ── N3: a stale reading is unreadable, not the truth ──

    /// A reading older than 3 × poll_secs is dropped (None), so the
    /// caller stays and alerts once rather than deciding on stale numbers.
    #[test]
    fn a_reading_older_than_three_polls_is_unreadable() {
        // The tokenplan cache is process-global: the agent fallback tests
        // serialise on owner_alert::test_lock BEFORE the env lock, so a
        // cache test takes both in that order or it races their seeding.
        let _oa = crate::owner_alert::test_lock();
        let _g = crate::testenv::lock();
        let mut cfg = VelesConfig::default();
        cfg.tokenplan.poll_secs = 900;
        crate::tokenplan::invalidate();
        crate::tokenplan::seed_cache_aged_for_test(
            snap_with_month(Some(0.96)),
            std::time::Duration::from_secs(3 * 900 + 10),
        );
        assert!(
            current_reading(&cfg).is_none(),
            "a reading past 3 polls is not usable"
        );
        // Just inside the ceiling is still usable.
        crate::tokenplan::seed_cache_aged_for_test(
            snap_with_month(Some(0.96)),
            std::time::Duration::from_secs(3 * 900 - 10),
        );
        assert!(current_reading(&cfg).is_some(), "inside 3 polls is usable");
        crate::tokenplan::invalidate();
    }

    /// With the poll off there is no staleness ceiling — the cache is
    /// filled on demand and its age is not a fault.
    #[test]
    fn no_poll_means_no_staleness_ceiling() {
        // The tokenplan cache is process-global: the agent fallback tests
        // serialise on owner_alert::test_lock BEFORE the env lock, so a
        // cache test takes both in that order or it races their seeding.
        let _oa = crate::owner_alert::test_lock();
        let _g = crate::testenv::lock();
        let mut cfg = VelesConfig::default();
        cfg.tokenplan.poll_secs = 0;
        crate::tokenplan::invalidate();
        crate::tokenplan::seed_cache_aged_for_test(
            snap_with_month(Some(0.96)),
            std::time::Duration::from_secs(100_000),
        );
        assert!(
            current_reading(&cfg).is_some(),
            "poll off: age is not a fault"
        );
        crate::tokenplan::invalidate();
    }
}

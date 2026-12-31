//! delegate_task tool — subagents as one-shot `veles chat -q` children.
//!
//! hermes parity target: async_delegation.py. Design differences worth
//! noting (the "better design" pass):
//!   - **Subprocess, not in-process task.** Each child is a fresh
//!     `veles chat -q -Q` process: own session, own Tcl interp, own
//!     provider client. A wedged child cannot jam the parent's event
//!     loop; killing the parent orphans nothing shared.
//!   - **Recursion guard by construction.** Children inherit
//!     VELES_CHILD_DEPTH=1; the tool refuses when depth ≥ 1. hermes
//!     enforces nesting limits with config + prompt.
//!   - **Batches run truly parallel** (up to 3) and the tool returns ONE
//!     consolidated result — same contract as hermes delegate_task.
//!   - **Background mode (S3, USER-requested 2026-08-22)**: background
//!     = true returns immediately with a child id; when the child
//!     finishes, its summary is injected into the PARENT SESSION's next
//!     turn boundary as a [BACKGROUND CHILD COMPLETE] message (the
//!     steer path, generalized). Completion fires subagent_start,
//!     subagent_stop and background_child_complete when a hook bus is
//!     attached -- for years this line claimed a hook fired and none
//!     did (hooks.rs kept all three in RESERVED_HOOKS).
//!   - **Self-report caveat preserved in the description**: child
//!     summaries are claims, not verified facts (hermes carries the same
//!     warning in its tool description).

use crate::lockutil::LockOk;
use crate::providers::CancelToken;
use crate::tasks::TaskKind;
use async_trait::async_trait;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

// ── how long a child may run ─────────────────────────────────────────
//
// USER 2026-11-17: "this is a priority 0 idiocy, fix this as soon as
// possible". Every child used to be killed at a fixed 900 s, a constant
// copied from hermes in M4 (`ad7714f1`) that no argument, setting or
// line of the tool's description mentioned. A goonix session's children
// (whole plan phases: Guix builds, test daemons, a model that thinks for
// four minutes a call) were killed 18 times out of 20, each with no
// summary, the parent re-spawning them blind.
//
// A child now runs until it finishes, is cancelled, or meets a limit
// someone SET: the call's `time_limit_minutes`, or `[agent]
// subagent_time_limit_minutes`. Hangs are bounded where they happen:
// every tool call has its own timeout, every provider call its own.
// Before a set limit, the child is mailed to wrap up; at it, asked to
// stop (it cancels its turn and ends its background shells), killed if
// it has not exited after a grace, and the parent gets its last message.

/// A limit on one child's run, and when it is warned and how long it is
/// given to stop. Production values come from [`TimeLimit::new`]; tests
/// build small ones.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimeLimit {
    /// The child is asked to stop this long after it started.
    pub limit: Duration,
    /// The wrap-up mail goes this long after it started.
    pub warn_at: Duration,
    /// Between the stop request and the kill.
    pub grace: Duration,
}

/// Between a stop request (a cancel, or a set limit) and the kill.
pub const STOP_GRACE: Duration = Duration::from_secs(20);

impl TimeLimit {
    /// A limit of `limit`, warned a fifth of it before (at most five
    /// minutes before), with the standard grace.
    pub fn new(limit: Duration) -> Self {
        let before = (limit / 5).min(Duration::from_secs(300));
        Self {
            limit,
            warn_at: limit - before,
            grace: STOP_GRACE,
        }
    }

    /// The limit for one call: the call's own `time_limit_minutes`
    /// when it gave one (0 = none), else `[agent]
    /// subagent_time_limit_minutes` (unset or 0 = none). `None` is the
    /// default: no limit at all.
    pub fn resolve(call_minutes: Option<u64>, config_minutes: Option<u64>) -> Option<Self> {
        let minutes = match call_minutes {
            Some(m) => m,
            None => config_minutes.unwrap_or(0),
        };
        (minutes > 0).then(|| Self::new(Duration::from_secs(minutes.saturating_mul(60))))
    }

    /// [`Self::resolve`] against the loaded config.
    pub fn for_call(call_minutes: Option<u64>) -> Option<Self> {
        let config = crate::config::load()
            .ok()
            .and_then(|c| c.agent.subagent_time_limit_minutes);
        Self::resolve(call_minutes, config)
    }

    /// The limit in whole minutes, for the messages that name it.
    fn minutes(&self) -> u64 {
        self.limit.as_secs().div_ceil(60)
    }
}

/// The most parts one `tasks` batch takes (the split guidance in the
/// prompt, this tool's description and the `nodes` tool names it).
pub(crate) const MAX_BATCH: usize = 3;
const OUTPUT_CAP: usize = 8_000;

/// The route a child is handed, and the policy a config sets on it.
///
/// Precedence, highest first: an `agent` preset's own frontmatter (the
/// caller hands its model/provider/reasoning in as the explicit ones),
/// the call's `model`/`provider`/`reasoning`, `[agent] delegate_model` /
/// `delegate_provider` / `delegate_reasoning`, `[model] default`.
/// Unset keys change nothing for anybody: with no `delegate_*` keys the
/// triple that comes out is exactly the one that went in, and a call
/// that named nothing still spawns with no route flags at all.
///
/// The PAIR the allowlist judges is what the child really runs on, not
/// what the call named. The model spelling goes through
/// `agent::resolve_route` — `/model`'s own resolver, so
/// `model@provider`, an alias, `custom:<provider>`, `provider/model`
/// and a slashed model id mean here exactly what they mean there — and
/// the side the call left empty is filled from the config. That last
/// step is what makes the allowlist meaningful: a refusal computed only
/// from the call's own arguments is bypassed by naming nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct ChildRoute {
    /// The overrides the spawn puts on the child's argv (`-m`/`-p`/`-r`),
    /// if any. `None` = the child takes its own config default.
    model: Option<String>,
    provider: Option<String>,
    reasoning: Option<String>,
    /// The resolved pair: provider, then model, each `(unset)` when
    /// nothing names one.
    pair: (String, String),
}

impl ChildRoute {
    fn new(
        model: Option<&str>,
        provider: Option<&str>,
        reasoning: Option<&str>,
        cfg: &crate::config::VelesConfig,
    ) -> Self {
        let clean = |s: Option<&str>| {
            s.map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        };
        let (mut model, mut provider) = (clean(model), clean(provider));
        if model.is_none() {
            model = clean(cfg.agent.delegate_model.as_deref());
        }
        if provider.is_none() {
            provider = clean(cfg.agent.delegate_provider.as_deref());
        }
        // The provider a bare model name resolves against: the one this
        // call already named, else `[model] provider` — the provider
        // the child runs on when nothing re-points it.
        let active = provider.as_deref().or(cfg.model.provider.as_deref());
        let mut resolved_provider: Option<String> = None;
        let mut resolved_model: Option<String> = None;
        // When BOTH halves are named the pair is exactly those two
        // strings: the child gets `-m model -p provider`, and no model
        // list can re-point it. Resolving a bare model name against a
        // DIFFERENT provider that happens to list it would judge a
        // pair the child never runs on. A `model@provider` spelling in
        // the model slot still splits (the child's own CLI splits it).
        if model.is_some() && provider.is_some() {
            if let Some(m) = model.as_deref() {
                if let Some((m2, p2)) = m.split_once('@') {
                    resolved_model = Some(m2.to_string());
                    resolved_provider = Some(p2.to_string());
                } else if let Some((p2, m2)) = m.split_once('/') {
                    // `provider/model` in the model slot: the provider
                    // half of the spelling wins, as the child's own
                    // resolver would say.
                    if cfg.provider(p2).is_some() {
                        resolved_model = Some(m2.to_string());
                        resolved_provider = Some(p2.to_string());
                    }
                }
            }
            if resolved_model.is_none() {
                resolved_model = model.clone();
                resolved_provider = provider.clone();
            }
        } else {
            // Each tier is resolved against the provider the tiers
            // above it settled. An unresolvable spelling (an alias
            // whose provider is gone) is not a verdict: it falls
            // through to the next tier, which is what the child
            // itself would do with it.
            let resolve = |name: &str, resolved_provider: &mut Option<String>| {
                if let Ok(r) = crate::agent::resolve_route(cfg, name, active) {
                    if resolved_provider.is_none() {
                        *resolved_provider = r.provider.clone();
                    }
                    return r.model;
                }
                None
            };
            if let Some(m) = model.as_deref() {
                resolved_model = resolve(m, &mut resolved_provider);
            }
            if resolved_model.is_none() {
                if let Some(m) = clean(cfg.model.default.as_deref()) {
                    resolved_model = resolve(&m, &mut resolved_provider);
                }
            }
            if resolved_provider.is_none() {
                resolved_provider = active.map(str::to_string);
            }
        }
        let reasoning = clean(reasoning).or_else(|| clean(cfg.agent.delegate_reasoning.as_deref()));
        let bare = |s: Option<String>| {
            s.map(|p| p.strip_prefix("custom:").unwrap_or(&p).to_string())
                .unwrap_or_else(|| "(unset)".to_string())
        };
        Self {
            model,
            provider,
            reasoning,
            pair: (bare(resolved_provider), bare(resolved_model)),
        }
    }

    /// `None` = the child may run. `Some` = the refusal the tool
    /// returns BEFORE anything is spawned, naming the pair it resolved
    /// and every pair the list admits. An empty list admits everything
    /// (today's behaviour). A preset is checked by the same call: its
    /// frontmatter is a route like any other, and refusing it is the
    /// only honest answer — re-routing a named definition would make
    /// `/agents` a lie about what ran.
    fn refused(&self, allowed: &[String]) -> Option<String> {
        if allowed.is_empty() {
            return None;
        }
        let list: Vec<String> = allowed
            .iter()
            .map(|e| {
                let e = e.trim();
                e.strip_prefix("custom:").unwrap_or(e).to_string()
            })
            .collect();
        let pair = format!("{}/{}", self.pair.0, self.pair.1);
        if list.contains(&pair) {
            return None;
        }
        Some(format!(
            "error: delegate route '{pair}' is not allowed by [agent] delegate_allowed \
             (allowed: {}). Nothing was spawned. Name an allowed model/provider on the \
             call, or change the list.",
            list.join(", ")
        ))
    }
}

/// Why a child stopped without exiting on its own.
#[derive(Clone, Copy)]
enum Stop {
    Timeout,
    Cancelled,
}

pub struct DelegateTaskTool {
    /// Parent session id — background children inject their completion
    /// into this session's turn boundary (S3).
    pub session_id: String,
    /// Hook bus for subagent_start / subagent_stop /
    /// background_child_complete. Optional so tests and callers without
    /// a bus can still build the tool.
    pub hooks: Option<std::sync::Arc<crate::hooks::HookBus>>,
}

impl DelegateTaskTool {
    /// The bus to fire on: the explicit one if set, else the process
    /// bus published by `Agent::new`.
    fn bus(&self) -> Option<std::sync::Arc<crate::hooks::HookBus>> {
        self.hooks.clone().or_else(crate::hooks::default_bus)
    }

    /// B4: where does this child run? `None` = unset (this node, the
    /// historical default). Resolves against the LIVE registry; a
    /// resolution error is returned verbatim (honest errors, never a
    /// silent local fallback — a placement constraint that quietly ran
    /// the work elsewhere is the failure it existed to prevent).
    ///
    /// `needs` (the call's `needs` array, PLAN-phone-userland.md T2):
    /// programs the chosen node must advertise; empty constrains nothing.
    /// `workload` (306787.b) is how `gpu`/`any` weigh CPU against IO.
    ///
    /// A remote node is reachable for `gpu`/`any` only with an
    /// `[a2a_agents]` entry AND a standing passed auth probe
    /// (`routeprobe`; the caller refreshes them first). `tried`: node ids
    /// this child was already sent to and never reached ([`run_hops`]),
    /// never chosen again.
    fn resolve_backend(
        spec: Option<&crate::placement::BackendSpec>,
        needs: &[String],
        workload: crate::placement::Workload,
        tried: &[String],
    ) -> Result<Option<crate::placement::Placement>, String> {
        let Some(spec) = spec else { return Ok(None) };
        let home = crate::config::veles_home();
        let store = match crate::store::Store::open(&home.join("state.db")) {
            Ok(s) => s,
            Err(e) => return Err(format!("cannot open the registry: {e:#}")),
        };
        let stale = crate::config::load()
            .map(|c| c.cluster.stale_after_secs)
            .unwrap_or(600) as i64;
        let me = crate::node::NodeIdentity::load(&crate::config::config_dir())
            .ok()
            .flatten()
            .map(|i| i.id);
        let routable = |n: &crate::store::NodeRow| {
            !tried.contains(&n.id) && crate::routeprobe::route(n, me.as_deref()).routable()
        };
        crate::placement::resolve_workload(
            &store,
            spec,
            me.as_deref(),
            stale,
            &routable,
            needs,
            workload,
        )
        .map(Some)
        .map_err(|e| format!("{e:#}"))
    }

    /// B4: run one child on its placed node. No placement at all, or a
    /// placement on this node, is [`Placed::Here`] — the caller runs the
    /// normal local path, under the placement's claim when there is one;
    /// a REMOTE placement performs the cluster hop and returns the peer's
    /// verdict JSON.
    #[allow(clippy::too_many_arguments)]
    async fn run_remote_if_placed(
        &self,
        spec: Option<&crate::placement::BackendSpec>,
        needs: &[String],
        workload: crate::placement::Workload,
        goal: &str,
        ctx: &str,
        model: Option<&str>,
        provider: Option<&str>,
        reasoning: Option<&str>,
        raise: bool,
        limit: Option<TimeLimit>,
    ) -> Result<Placed, String> {
        let (placement, claim) =
            match place(spec.cloned(), needs.to_vec(), workload, Vec::new()).await? {
                Some(p) => p,
                // No placement ask: local path, nothing to do here.
                None => return Ok(Placed::Here(None, Detour::default())),
            };
        let me = crate::node::NodeIdentity::load(&crate::config::config_dir())
            .ok()
            .flatten()
            .map(|i| i.id);
        if crate::placement::is_local(&placement, me.as_deref()) {
            // Resolved here but landed local (a one-node pool, or
            // `any` picked us): the local caller path takes it, and its
            // child takes the claim over when it starts.
            return Ok(Placed::Here(Some(claim), Detour::default()));
        }
        // Asked before anything is sent. A ticket nobody signs places
        // nothing, and the claim dropped on the way out gives the node
        // its slot back.
        let ticket = if raise {
            Some(
                self.raise_ticket(goal, ctx, &placement.node.id, &placement.node.name, spec)
                    .await?,
            )
        } else {
            None
        };
        let ask = self.remote_ask(
            goal,
            ctx,
            model.map(str::to_string),
            provider.map(str::to_string),
            reasoning.map(str::to_string),
            ticket,
            limit,
        );
        // C3: a foreground delegate runs inside a turn, so the Stop
        // button (agent::cancel_turn on THIS session) is the watch.
        let watch = crate::remotetask::CancelWatch::turn(&self.session_id);
        Ok(
            match run_hops(
                spec,
                needs,
                workload,
                me.as_deref(),
                placement,
                claim,
                &ask,
                watch,
            )
            .await?
            {
                Hops::Ran(v) => Placed::Remote(v),
                Hops::Here { claim, detour } => Placed::Here(Some(claim), detour),
            },
        )
    }

    /// `raise`: the owner's ticket for this delegation to the placed
    /// node, or why there is none. The request names this node, that
    /// node, the goal and the context, and asks for the caller's own
    /// level; whoever is attached to the session and the headless
    /// signers are asked (`remotetool::ask_for_ticket`), and the owner
    /// reads the goal and context in full before signing. The peer
    /// checks the ticket itself (`remotetool::delegate_principal`):
    /// nothing this node says raises the child.
    async fn raise_ticket(
        &self,
        goal: &str,
        ctx: &str,
        node_id: &str,
        node_name: &str,
        spec: Option<&crate::placement::BackendSpec>,
    ) -> Result<String, String> {
        let caller = crate::acl::session_principal(&self.session_id);
        let grant = raise_grant(spec, caller.as_deref())?;
        let me = crate::node::NodeIdentity::load(&crate::config::config_dir())
            .ok()
            .flatten()
            .map(|i| i.id)
            .ok_or("this node has no node id yet (node.toml), so no ticket can name it")?;
        let node = if node_name.is_empty() {
            node_id.chars().take(8).collect::<String>()
        } else {
            node_name.to_string()
        };
        let request = crate::remotetool::delegation_request(&me, node_id, goal, ctx, grant)
            .map_err(|e| format!("{e:#}"))?;
        let why = format!(
            "the child would run there at the {} level, outside that node's sandbox",
            grant.as_str()
        );
        tracing::info!(
            "delegate: asking for a ticket to run a child on {node} as {}",
            grant.as_str()
        );
        crate::remotetool::ask_for_ticket(&self.session_id, "delegate_task", &node, &why, &request)
            .await
            .map_err(|why| {
                format!(
                    "no ticket for this delegation to {node}: {why}. Nothing was placed. \
                     Without 'raise' the part runs there at the User level, in that node's \
                     sandbox."
                )
            })
    }

    /// The ask a remote child is started from, carrying the CALLER's
    /// principal (serialized exactly as a local child's env gets it).
    /// Without it the peer ran the child as owner.
    #[allow(clippy::too_many_arguments)]
    fn remote_ask(
        &self,
        goal: &str,
        ctx: &str,
        model: Option<String>,
        provider: Option<String>,
        reasoning: Option<String>,
        ticket: Option<String>,
        limit: Option<TimeLimit>,
    ) -> crate::remotetask::RemoteTaskAsk {
        crate::remotetask::RemoteTaskAsk {
            from_node: crate::node::NodeIdentity::load(&crate::config::config_dir())
                .ok()
                .flatten()
                .map(|i| i.id)
                .unwrap_or_default(),
            goal: goal.to_string(),
            context: ctx.to_string(),
            model,
            provider,
            reasoning,
            principal: crate::acl::session_principal(&self.session_id)
                .and_then(|p| serde_json::to_string(&*p).ok()),
            // C3: the receiver registers its A2A task under THIS id
            // (WORKING, before the child starts) so the sender's
            // cancel watcher has a handle to aim tasks/cancel at.
            wire_task_id: Some(crate::a2a::new_task_id()),
            // The owner's ticket for exactly this delegation, when the
            // call asked for one (`raise`). A parameter and not a field
            // set afterwards, so no call site can leave it out by
            // accident: each one says what it carries.
            ticket,
            // The peer parents its child row to this session (ASK-2).
            parent_session: Some(self.session_id.clone()).filter(|s| !s.is_empty()),
            time_limit_secs: limit.map(|l| l.limit.as_secs()),
        }
    }
}

/// What `raise` may ask for: the level the child would run at on the
/// other node, which is the caller's own, never more. `None` is an owner
/// surface (a session with no principal).
///
/// A ticket names one node, so the backend has to name one: `any` and
/// `gpu` choose at placement time and may move on to another node. And a
/// caller at the user level has nothing to be raised to: a child placed
/// for them already runs at that level.
fn raise_grant(
    spec: Option<&crate::placement::BackendSpec>,
    caller: Option<&crate::acl::Principal>,
) -> Result<crate::acl::Role, String> {
    use crate::acl::Role;
    if !matches!(spec, Some(crate::placement::BackendSpec::Node(_))) {
        return Err(
            "'raise' needs a backend that names one node: the ticket is signed for a \
             delegation to that node and no other"
                .into(),
        );
    }
    let role = caller.map(|p| p.role).unwrap_or(Role::Owner);
    if role <= Role::User {
        return Err(format!(
            "'raise' asks for the caller's own level on the other node, and this session's \
             caller is at the {} level, where a placed child already runs",
            role.as_str()
        ));
    }
    Ok(role)
}

/// Why one remote hop gave no verdict.
struct HopFailed {
    /// The honest error, naming the node.
    why: String,
    /// The child never reached the node: the connection never opened,
    /// or the peer turned the call away at its gates, or rejected the
    /// task before starting a child. Only then may `any`/`gpu` send it
    /// to another node: a call that was taken may have run there.
    nothing_ran: bool,
}

/// The pseudo-session a child run for a PEER is parented to when the
/// placer named no session (an older sender).
pub const REMOTE_PARENT: &str = "a2a-remote";

/// The parent column of a child this node runs for a peer: the placing
/// node's session as `a2a-remote/<node>/<session>` (ASK-2). The row is
/// local to this node and its parent is not, so the column names both;
/// the placer's listing maps it back with [`placed_parent`] once this
/// store has replicated there. Anything that does not look like a node
/// id and a session id falls back to the bare pseudo-session.
pub fn remote_parent(origin: &str, parent: Option<&str>) -> String {
    let session_ok = |s: &str| {
        !s.is_empty()
            && s.len() <= 128
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':'))
    };
    match parent {
        Some(sid) if crate::storesync::valid_node_id(origin) && session_ok(sid) => {
            format!("{REMOTE_PARENT}/{origin}/{sid}")
        }
        _ => REMOTE_PARENT.to_string(),
    }
}

/// The placing session a [`remote_parent`] column names, else `None`.
pub fn placed_parent(column: &str) -> Option<&str> {
    placed_parent_parts(column).map(|(_node, sid)| sid)
}

/// The placing node and session a [`remote_parent`] column names, else
/// `None`. The column is written by the node that ran the child, so
/// both are that node's word.
pub fn placed_parent_parts(column: &str) -> Option<(&str, &str)> {
    let rest = column.strip_prefix(REMOTE_PARENT)?.strip_prefix('/')?;
    let (node, sid) = rest.split_once('/')?;
    (!sid.is_empty()).then_some((node, sid))
}

/// Mint the local session row of a child run for a peer: titled
/// `remote: <goal>`, parented by [`remote_parent`].
pub fn mint_remote_child_session(
    store: &crate::store::Store,
    goal: &str,
    origin: &str,
    parent: Option<&str>,
) -> Option<String> {
    let id = crate::store::new_session_id();
    let title = format!("remote: {}", goal.chars().take(40).collect::<String>());
    store
        .create_child_session(&id, &remote_parent(origin, parent), Some(&title))
        .ok()
        .map(|_| id)
}

/// One remote hop to a placed node: dial it through its `[a2a_agents]`
/// entry, send the ask, and return the peer's verdict marked with where
/// it ran. Errors are honest and name the node — never a local rerun
/// here; [`run_hops`] decides whether another node may take the child.
///
/// A dial that never reached the node is recorded in the route probe
/// cache (COMP-1, 0.2.2), as a probe that found the same would be: the
/// next `any`/`gpu` choice, the `nodes` tool and the automatic tool
/// homes pass the node over for `routeprobe::FAIL_TTL` instead of
/// trusting a pass from before a phone's idle exit or a token rotation
/// for up to five minutes.
async fn run_on_placed(
    p: &crate::placement::Placement,
    ask: &crate::remotetask::RemoteTaskAsk,
    watch: crate::remotetask::CancelWatch,
) -> Result<Value, HopFailed> {
    // The registry `endpoint` is information; the DIALING config is
    // [a2a_agents] (auth lives there and nowhere else).
    let Some((url, bearer)) = remote_target_for(&p.node) else {
        return Err(HopFailed {
            why: format!(
                "backend node '{}' ({}) has no [a2a_agents] entry — add one with its \
                 url + auth token to route work to it",
                p.node.name, p.node.id
            ),
            nothing_ran: false,
        });
    };
    // ASK-2: the session sent a child to this node, so the child's row
    // in this node's replica nests under it (desktop_api's listing reads
    // this; a row that names the session from any other node does not).
    // Before the dial, since the child may run for its full cap; off the
    // runtime, since the write may wait on a busy store. Best-effort: a
    // child is not refused because the record failed.
    if let Some(session) = ask.parent_session.clone() {
        let node = p.node.id.clone();
        let db = crate::config::veles_home().join("state.db");
        let recorded = crate::rt::spawn_blocking(move || {
            crate::store::Store::open(&db)?.session_placement_record(&session, &node)
        })
        .await;
        if let Ok(Err(e)) | Err(e) = recorded.map_err(anyhow::Error::from) {
            tracing::warn!(
                "delegate: could not record the placement on {}: {e:#}",
                p.node.name
            );
        }
    }
    let mut v = match crate::remotetask::run_on_peer(&url, bearer.as_deref(), ask, watch).await {
        Ok(v) => v,
        Err(e) => {
            let learned = crate::routeprobe::record_failure(&url, bearer.as_deref(), &e);
            return Err(HopFailed {
                why: format!("remote backend {}: {e:#}", p.node.name),
                nothing_ran: learned.is_some(),
            });
        }
    };
    v["backend"] = json!(format!("{} ({}) — {}", p.node.name, p.node.id, p.reason));
    Ok(v)
}

/// The nodes a pooled child was sent to and never reached, and where it
/// went instead: stamped on its verdict, so both hops are named
/// (COMP-1, 0.2.2).
#[derive(Default)]
struct Detour {
    /// One honest error per node passed over, in order.
    skipped: Vec<String>,
    /// Where it ran in the end, as a remote verdict's `backend` says it.
    landed: Option<String>,
}

impl Detour {
    fn stamp(&self, v: &mut Value) {
        if self.skipped.is_empty() {
            return;
        }
        v["skipped"] = json!(self.skipped);
        if let Some(l) = &self.landed {
            v["backend"] = json!(l);
        }
    }
}

/// Where a pooled child went after its first remote placement.
enum Hops {
    /// A peer answered: its verdict (any detour already stamped on it).
    Ran(Value),
    /// The next candidate was this node: run the child here under this
    /// claim, and stamp the detour on its verdict.
    Here {
        claim: crate::placement::Claim,
        detour: Detour,
    },
}

/// Run a child placed on a peer. When `any` or `gpu` chose the node and
/// the child never reached it (a phone that stopped, a token the peer no
/// longer takes, a peer that does not list this node in its task_peers),
/// it goes to the next candidate (the node is excluded and recorded as
/// a failed route), as often as there are candidates, and the verdict
/// names every node passed over (COMP-1, 0.2.2). Before, the child failed
/// with that error while another node sat free, and the next `any` call
/// chose the same node again. A NAMED node is a constraint: its failure
/// is the answer. Each hop holds its own claim, released when it ends.
#[allow(clippy::too_many_arguments)]
async fn run_hops(
    spec: Option<&crate::placement::BackendSpec>,
    needs: &[String],
    workload: crate::placement::Workload,
    me: Option<&str>,
    first: crate::placement::Placement,
    claim: crate::placement::Claim,
    ask: &crate::remotetask::RemoteTaskAsk,
    watch: crate::remotetask::CancelWatch,
) -> Result<Hops, String> {
    let pooled = matches!(
        spec,
        Some(crate::placement::BackendSpec::Any | crate::placement::BackendSpec::Gpu)
    );
    let mut detour = Detour::default();
    let mut tried: Vec<String> = Vec::new();
    let (mut p, mut claim) = (first, claim);
    loop {
        if crate::placement::is_local(&p, me) {
            detour.landed = Some(format!("{} ({}) — {}", p.node.name, p.node.id, p.reason));
            return Ok(Hops::Here { claim, detour });
        }
        let hop = run_on_placed(&p, ask, watch.clone()).await;
        release(claim).await;
        let failed = match hop {
            Ok(mut v) => {
                detour.stamp(&mut v);
                return Ok(Hops::Ran(v));
            }
            Err(f) => f,
        };
        if !(pooled && failed.nothing_ran) {
            detour.skipped.push(failed.why);
            return Err(detour.skipped.join("; then "));
        }
        detour.skipped.push(failed.why);
        tried.push(p.node.id.clone());
        match place(spec.cloned(), needs.to_vec(), workload, tried.clone()).await {
            Ok(Some((next, next_claim))) => {
                p = next;
                claim = next_claim;
            }
            Ok(None) => return Err(detour.skipped.join("; then ")),
            Err(e) => {
                detour.skipped.push(e);
                return Err(detour.skipped.join("; then "));
            }
        }
    }
}

/// A batch member's or a background child's whole run from a first
/// placement on a peer: its hops ([`run_hops`]), and when they fall
/// through to this node, its run here in a child session of its own,
/// under the hop's claim, as if it had been placed here. Returns the
/// verdict and, for a run here, that child session.
#[allow(clippy::too_many_arguments)]
async fn run_placed_child(
    spec: Option<crate::placement::BackendSpec>,
    needs: Vec<String>,
    workload: crate::placement::Workload,
    me: Option<String>,
    placement: crate::placement::Placement,
    claim: crate::placement::Claim,
    ask: crate::remotetask::RemoteTaskAsk,
    cancel: CancelToken,
    parent: String,
    child_id: u32,
) -> (Value, Option<String>) {
    let watch = crate::remotetask::CancelWatch::token(cancel.clone());
    let hops = run_hops(
        spec.as_ref(),
        &needs,
        workload,
        me.as_deref(),
        placement,
        claim,
        &ask,
        watch,
    )
    .await;
    let (claim, detour) = match hops {
        Ok(Hops::Ran(v)) => return (v, None),
        Err(e) => return (json!({"status": "error", "error": e}), None),
        Ok(Hops::Here { claim, detour }) => (claim, detour),
    };
    // The ask carries exactly what a local child is started from.
    crate::rt::spawn_blocking(move || {
        let cs = provision_child_session(&parent, &ask.goal, false);
        if let Some(cs) = &cs {
            crate::tasks::set_child_session(child_id, cs);
        }
        let mut v = run_child_routed(
            &ask.goal,
            &ask.context,
            ask.model.as_deref(),
            ask.provider.as_deref(),
            ask.reasoning.as_deref(),
            &parent,
            cs.as_deref(),
            Some(cancel),
            Some(&claim),
            ask.time_limit_secs
                .map(|s| TimeLimit::new(Duration::from_secs(s))),
        );
        drop(claim);
        detour.stamp(&mut v);
        (v, cs)
    })
    .await
    .unwrap_or_else(|e| {
        (
            json!({"status": "error", "error": format!("join failed: {e}")}),
            None,
        )
    })
}

/// What a foreground child's placement came to.
enum Placed {
    /// Run it here: nothing placed it (`None`), or the placement chose
    /// this node and holds this claim until the child takes it over; and
    /// the nodes it was sent to first and never reached, if any.
    Here(Option<crate::placement::Claim>, Detour),
    /// It ran on a peer: the peer's verdict.
    Remote(Value),
}

/// Resolve where a child runs and count it there (the claim), on the
/// blocking pool (COMP-7, 0.2.2). Resolving opens state.db (its schema
/// block), `gpu` and `any` prune the work table first, and a claim is an
/// INSERT. With the disk under the pressure placement exists to avoid,
/// each can wait seconds on SQLite's busy timeout, and that wait on a
/// runtime worker stalled every task sharing it (on a current-thread
/// runtime, all of them). `Ok(None)`: the call asked for no placement.
async fn place(
    spec: Option<crate::placement::BackendSpec>,
    needs: Vec<String>,
    workload: crate::placement::Workload,
    tried: Vec<String>,
) -> Result<Option<(crate::placement::Placement, crate::placement::Claim)>, String> {
    crate::rt::spawn_blocking(move || {
        let p = DelegateTaskTool::resolve_backend(spec.as_ref(), &needs, workload, &tried)?;
        Ok(p.map(|p| {
            let c = crate::placement::claim(&p.node.id);
            (p, c)
        }))
    })
    .await
    .map_err(|e| format!("placement task failed: {e}"))?
}

/// Release a claim on the blocking pool: its DELETE waits on the same
/// lock as [`place`].
async fn release(claim: crate::placement::Claim) {
    let _ = crate::rt::spawn_blocking(move || drop(claim)).await;
}

/// How deep in the subagent tree this process is. 0 = the operator's
/// own surface; 1 = a child, which may not spawn further children.
///
/// Public because the guard has TWO halves that must agree: the
/// tool's `call` refuses (unbypassable, whatever advertises it), and
/// `tools::builtin_registry` does not advertise it in the first place.
pub fn child_depth() -> u32 {
    child_env_depth()
}

fn child_env_depth() -> u32 {
    std::env::var("VELES_CHILD_DEPTH")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
}

// ── background children (S3) ─────────────────────────────────────────
//
// Completion events queue here, keyed by the PARENT session id. The
// turn loop (agent.rs) drains its session's events at every turn
// boundary — the same injection point as /steer, so a completed child
// wakes the conversation even mid-turn.

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct BackgroundEvent {
    pub child_id: u32,
    /// Which kind of task finished — picks the banner the model sees.
    pub kind: crate::tasks::TaskKind,
    pub goal: String,
    pub result: Value,
    /// For a Subagent: the child SESSION it ran in, so the injection can
    /// name where the full transcript lives ("read the rest in session
    /// X"). None for shells and monitors.
    pub child_session: Option<String>,
    #[serde(with = "serde_systemtime")]
    pub finished_at: std::time::SystemTime,
}

/// SystemTime ↔ epoch-seconds serde, for persisting background events
/// across a process restart (the gateway's idle exit on the phone, a
/// deploy bounce on the VPS).
mod serde_systemtime {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    pub fn serialize<S: Serializer>(t: &SystemTime, s: S) -> Result<S::Ok, S::Error> {
        let secs = t
            .duration_since(UNIX_EPOCH)
            .unwrap_or(Duration::ZERO)
            .as_secs();
        secs.serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<SystemTime, D::Error> {
        let secs = u64::deserialize(d)?;
        Ok(UNIX_EPOCH + Duration::from_secs(secs))
    }
}

static BACKGROUND_EVENTS: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<String, Vec<BackgroundEvent>>>,
> = std::sync::OnceLock::new();

/// One short process lock orders the two halves of a queue operation.
/// It is held only while the in-memory dock is changed and its matching
/// durable rows are drained; no provider call or user code runs here.
fn background_queue_lock() -> std::sync::MutexGuard<'static, ()> {
    static QUEUE: OnceLock<Mutex<()>> = OnceLock::new();
    QUEUE.get_or_init(|| Mutex::new(())).lock_ok()
}

fn background_events(
) -> &'static std::sync::Mutex<std::collections::HashMap<String, Vec<BackgroundEvent>>> {
    BACKGROUND_EVENTS.get_or_init(|| std::sync::Mutex::new(Default::default()))
}

// ── durable backing ────────────────────────────────────────────────
//
// The in-memory map above is the fast path; the store is the durable
// one. A background event parked in memory only is lost if the process
// exits between the child finishing and the next turn — the phone's
// idle exit hits this every night. Same set_store + fallback pattern
// as `dock_steer` in ask.rs: the store is optional, tests and headless
// one-shots use the in-memory dock alone.

static BG_STORE: OnceLock<std::sync::RwLock<Option<Arc<Mutex<crate::store::Store>>>>> =
    OnceLock::new();

pub fn set_bg_store(store: Arc<Mutex<crate::store::Store>>) {
    if let Ok(mut w) = BG_STORE
        .get_or_init(|| std::sync::RwLock::new(None))
        .write()
    {
        *w = Some(store);
    }
}

fn bg_store() -> Option<Arc<Mutex<crate::store::Store>>> {
    BG_STORE.get()?.read().ok()?.clone()
}

/// Serialize one event into its session_queue body. Kind tag
/// 'bgevent' keeps it apart from messages, steers and mail.
fn event_to_body(ev: &BackgroundEvent) -> Option<String> {
    serde_json::to_string(ev).ok()
}

fn event_from_body(body: &str) -> Option<BackgroundEvent> {
    serde_json::from_str(body).ok()
}

pub fn push_background_event(session_id: &str, ev: BackgroundEvent) {
    push_background_event_to(session_id, ev, bg_store());
}

fn push_background_event_to(
    session_id: &str,
    ev: BackgroundEvent,
    store: Option<Arc<Mutex<crate::store::Store>>>,
) {
    let _queue = background_queue_lock();
    // Durable first (the store), then the in-memory fast path.
    if let Some(store) = store {
        if let Some(body) = event_to_body(&ev) {
            let _ = store
                .lock_ok()
                .queue_push_kind(session_id, &body, "bgevent");
        }
    }
    background_events()
        .lock_ok()
        .entry(session_id.to_string())
        .or_default()
        .push(ev);
}

/// May this session start a wake turn? Non-destructive: the waker uses
/// this to decide whether a provider call would have anything to say,
/// and the turn itself drains for real (atomically) inside.
pub fn has_background_events(session_id: &str) -> bool {
    // In-memory fast path first.
    if background_events()
        .lock_ok()
        .get(session_id)
        .is_some_and(|v| !v.is_empty())
    {
        return true;
    }
    // Then the durable dock — a previous process may have left rows.
    if let Some(store) = bg_store() {
        return store
            .lock_ok()
            .queue_items(session_id)
            .map(|items| {
                items
                    .iter()
                    .any(|i| i.kind.as_deref() == Some("bgevent") && i.state == "pending")
            })
            .unwrap_or(false);
    }
    false
}

// ── the wake claim ──────────────────────────────────────────────────
//
// Two wake paths exist in one process (the gateway's, for chat-backed
// sessions; the desktop server's, for sessions it owns), and both
// subscribe to the same session bus — so one `shell-complete` could
// start TWO turns on one session. The claim is a process-wide
// one-at-a-time gate: the first waker to claim runs the turn; every
// other sees a held claim and stands down. The guard releases on drop,
// so a turn that panics cannot leave the session permanently unwakable.

static WAKE_CLAIMS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<String>>> =
    std::sync::OnceLock::new();

fn wake_claims() -> &'static std::sync::Mutex<std::collections::HashSet<String>> {
    WAKE_CLAIMS.get_or_init(|| std::sync::Mutex::new(Default::default()))
}

/// Try to claim this session's wake turn. `None` when another waker
/// (or a previous, still-running wake) already holds it.
pub fn try_claim_wake(session_id: &str) -> Option<WakeClaim> {
    let mut set = wake_claims().lock_ok();
    if set.insert(session_id.to_string()) {
        Some(WakeClaim {
            session_id: session_id.to_string(),
            retry_on_drop: false,
        })
    } else {
        None
    }
}

/// Held for the whole wake turn; dropping it is what frees the next
/// completion to wake the session again.
pub struct WakeClaim {
    session_id: String,
    retry_on_drop: bool,
}

impl WakeClaim {
    /// Arm only once the owner has passed liveness, injection-mute,
    /// lock and budget admission and is about to run the wake turn.
    /// Retrying a muted or budget-refused session would spin forever
    /// without ever draining its deliberately parked events.
    pub fn retry_pending_on_drop(&mut self) {
        self.retry_on_drop = true;
    }
}

impl Drop for WakeClaim {
    fn drop(&mut self) {
        let _ = wake_claims().lock_ok().remove(&self.session_id);
        // A completion during the wake's own final response found this
        // claim held and stood down. Retry only AFTER releasing it;
        // otherwise two shells finishing one wake apart strand the
        // second until the user's next message.
        if self.retry_on_drop && has_background_events(&self.session_id) {
            crate::session_tap::publish(
                &self.session_id,
                "background-wake-pending",
                serde_json::json!({ "session_id": self.session_id }),
            );
        }
    }
}

/// Take (drain) all pending completion events for a session.
/// Drop a finished background SHELL's queued completion — for when the
/// model already received the same output from a blocking
/// `shell{action:wait}`, so the turn boundary does not repeat it.
/// Returns whether one was queued.
pub fn discard_shell_completion(session_id: &str, shell_id: u32) -> bool {
    discard_shell_completion_from(session_id, shell_id, bg_store())
}

fn discard_shell_completion_from(
    session_id: &str,
    shell_id: u32,
    store: Option<Arc<Mutex<crate::store::Store>>>,
) -> bool {
    let _queue = background_queue_lock();
    let mut found = false;
    if let Some(store) = store {
        match store
            .lock_ok()
            .discard_bgevent(session_id, shell_id, "Shell")
        {
            Ok(durable) => found |= durable,
            Err(e) => tracing::warn!(
                "background events: discarding shell {shell_id}'s durable row failed: {e:#}"
            ),
        }
    }
    let mut all = background_events().lock_ok();
    let Some(v) = all.get_mut(session_id) else {
        // A durable recovery row can exist after the memory copy is
        // gone; `found` above is the answer in that case too.
        return found;
    };
    let before = v.len();
    v.retain(|e| !(e.kind == crate::tasks::TaskKind::Shell && e.child_id == shell_id));
    found |= v.len() != before;
    if v.is_empty() {
        all.remove(session_id);
    }
    found
}

/// Drain every queued background event for this session, oldest first.
///
/// A completion normally exists in BOTH docks: the durable row is its
/// crash-recovery copy and the in-memory row is its fast-path copy. They
/// are one event, not two. Reconcile their serialized bodies so a wake
/// cannot persist or bill for the same completion twice, while a row
/// left by an earlier process and a memory-only event (no store, or a
/// failed durable write) still get through.
pub fn take_background_events(session_id: &str) -> Vec<BackgroundEvent> {
    take_background_events_from(session_id, bg_store())
}

/// The store-explicit half, separated so the recovery tests do not have
/// to mutate the process-global dock used by other tests.
fn take_background_events_from(
    session_id: &str,
    store: Option<Arc<Mutex<crate::store::Store>>>,
) -> Vec<BackgroundEvent> {
    let _queue = background_queue_lock();
    take_background_events_locked(session_id, store)
}

fn take_background_events_locked(
    session_id: &str,
    store: Option<Arc<Mutex<crate::store::Store>>>,
) -> Vec<BackgroundEvent> {
    if let Some(store) = store {
        match store.lock_ok().take_bgevents(session_id) {
            Ok(rows) => {
                // Remove this process's fast-path copy BEFORE returning
                // anything. The queue lock keeps a new push from entering
                // between that removal and the matching below.
                let mut memory = background_events()
                    .lock_ok()
                    .remove(session_id)
                    .unwrap_or_default();
                let mut recovery = rows.clone();
                let mut out = Vec::new();
                for ev in memory.drain(..) {
                    let body = event_to_body(&ev);
                    if let Some(pos) = body
                        .as_ref()
                        .and_then(|b| recovery.iter().position(|row| row == b))
                    {
                        // A mirrored event is one delivery, not two.
                        // Preserve its live-queue position and remove
                        // only the matching durable recovery copy.
                        recovery.remove(pos);
                    }
                    // A memory-only event (no durable twin) is kept too.
                    out.push(ev);
                }
                out.extend(recovery.iter().filter_map(|body| event_from_body(body)));
                return out;
            }
            Err(e) => {
                // The in-memory dock is still authoritative for what this
                // process saw. Leave durable rows in place on a failed
                // read/delete rather than pretending they were consumed.
                tracing::warn!("background events: durable drain failed for {session_id}: {e:#}");
            }
        }
    }
    background_events()
        .lock_ok()
        .remove(session_id)
        .unwrap_or_default()
}

/// The binary running us is the binary children run as (dev build → dev
/// children, installed build → installed children). `VELES_BINARY`
/// overrides for tests / protocol labs pointing at a specific install.
fn veles_binary() -> anyhow::Result<PathBuf> {
    if let Ok(p) = std::env::var("VELES_BINARY") {
        if !p.is_empty() {
            return Ok(PathBuf::from(p));
        }
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        // Linux and Android retain the running image after its pathname is
        // replaced by a development rebuild. current_exe() includes
        // in that state; passing it to Command::spawn fails with ENOENT.
        // /proc/self/exe resolves the live image instead (Rust also uses
        // it for current_exe), and preserves dev-build → dev children.
        // The executable survives; sibling resources discovered from
        // current_exe() in the child still need a valid installed layout.
        Ok(PathBuf::from("/proc/self/exe"))
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    std::env::current_exe().map_err(|e| anyhow::anyhow!("cannot resolve own binary path: {e}"))
}

fn cap_output(s: &str) -> String {
    if s.chars().count() <= OUTPUT_CAP {
        s.to_string()
    } else {
        let cut: String = s.chars().take(OUTPUT_CAP).collect();
        format!(
            "{cut}\n… [truncated {} chars]",
            s.chars().count() - OUTPUT_CAP
        )
    }
}

/// Mint the child SESSION before the child process exists (USER
/// taxonomy, 2026-09-17: subagents are "child sessions within veles
/// … available to attach and review from the session list", and /btw
/// is "forked off the parent session").
///
/// The row is created here, in the PARENT's process, against the same
/// state.db the child will open: parent link, title, and — for a fork —
/// a copy of the parent's history. Then `run_child_routed` hands the id
/// to the child as `--resume <id>`, so the child boots INTO a session
/// that already exists and already knows where it came from, instead of
/// minting its own anonymous one the parent never hears the id of.
///
/// `fork_history` is the /btw half of the taxonomy: a btw child answers
/// a question ABOUT this conversation, so it inherits the transcript.
/// A `delegate_task` child does NOT — its contract is "children know
/// nothing of this conversation, pass everything needed via context" —
/// so it forks the LINK but not the rows.
///
/// Returns None if the store cannot be opened or the row cannot be
/// written: a spawn must not fail because the session list could not be
/// prettified, so the child falls back to minting its own session.
fn provision_child_session(parent: &str, goal: &str, fork_history: bool) -> Option<String> {
    let home = crate::config::veles_home();
    let store = crate::store::Store::open(&home.join("state.db")).ok()?;
    let child = crate::store::new_session_id();
    // The title is the goal, capped: it is what the session list shows,
    // and a 4kB prompt as a title is unreadable. "subagent:" marks it as
    // a child at a glance even before the parent column is rendered.
    let title: String = goal.chars().take(60).collect();
    let title = format!("subagent: {title}");
    store
        .create_child_session(&child, parent, Some(&title))
        .ok()?;
    if fork_history {
        // Best-effort: a child that boots with an empty fork still runs
        // and still reports; the fork is context, not a precondition.
        let _ = store.copy_history(parent, &child);
    }
    Some(child)
}

/// The gateway URL a child should relay its session events to.
///
/// Loopback and the configured desktop port: the gateway is a
/// single-box service and the child runs on that same box. Computed
/// rather than discovered — `default_port` resolves the same number
/// the gateway binds, so there is nothing to look up and nothing to go
/// stale.
///
/// An already-set `VELES_RELAY_TO` means an operator (or a test) chose
/// a target; honour it rather than overwrite it.
fn relay_target_for_children() -> Option<String> {
    if let Some(explicit) = crate::relay::target() {
        return Some(explicit);
    }
    let port = crate::config::desktop_port(&crate::config::live());
    Some(format!("http://127.0.0.1:{port}"))
}

/// B4: how to DIAL a placed node. The registry row's `endpoint` is
/// information; routing work needs auth, and auth lives in
/// `[a2a_agents]` — so a placement resolves to an agents entry or the
/// work does not move. Resolution order: exact id match, unique id
/// prefix, exact name. pub(crate): B6 migration dials a target node
/// the same way placement does.
pub(crate) fn remote_target_for(node: &crate::store::NodeRow) -> Option<(String, Option<String>)> {
    let cfg = crate::config::load().ok()?;
    agent_entry_for(&cfg, node).map(|(_, a)| (a.url.clone(), a.bearer()))
}

/// The `[a2a_agents]` entry a registry row is reached through, by name.
/// The agents table keys are NAMES; the registry carries ids. Endpoint
/// match first, across every entry (the operator's two tables agree on
/// the same URL), then name match (the common spelling: agent name ==
/// node name); among equals, the first name in order.
///
/// One lookup for everything that dials a node or reads its route
/// (COMP-11, 0.2.2). This loop used to try endpoint and name per entry,
/// in the HashMap's random order, while the automatic tool homes looked
/// endpoint-first across all entries: when one entry named the node and
/// another held its endpoint, a call could dial one and record its probe
/// failure under the other's key, and the demotion never saw it.
pub(crate) fn agent_entry_for<'a>(
    cfg: &'a crate::config::VelesConfig,
    node: &crate::store::NodeRow,
) -> Option<(&'a str, &'a crate::config::A2APeer)> {
    let mut entries: Vec<(&'a String, &'a crate::config::A2APeer)> =
        cfg.a2a_agents.iter().collect();
    entries.sort_by(|a, b| a.0.cmp(b.0));
    let by_endpoint = node.endpoint.as_deref().and_then(|ep| {
        entries
            .iter()
            .find(|(_, a)| a.url.trim_end_matches('/') == ep.trim_end_matches('/'))
    });
    by_endpoint
        .or_else(|| entries.iter().find(|(name, _)| **name == node.name))
        .map(|(name, a)| (name.as_str(), *a))
}

/// The route a session is pinned to, or an empty one.
///
/// `session_overrides` is where every surface's `/model` lands
/// (`Agent::persist_overrides`) and where every agent opening a session
/// reads it back (`Agent::new`), so it is the one cross-process answer
/// to "what is this session running on". No row, or an empty one, means
/// the session is itself on `[model] default` — and then the child
/// should be too, which is what an empty override says.
///
/// Best-effort: a store that will not open must not stop a `/btw`.
fn parent_route(parent: &str) -> crate::store::SessionOverride {
    let home = crate::config::veles_home();
    crate::store::Store::open(&home.join("state.db"))
        .ok()
        .and_then(|s| s.override_get(parent).ok().flatten())
        .unwrap_or_default()
}

/// A child session that never got a single message is debris, not
/// history.
///
/// The row is minted before the process exists so `/subagents` can
/// offer "attach" from the moment the task does — but a spawn that
/// never started has nothing to attach to, and on 2026-09-18 three
/// such rows were sitting in the user's session list, one per
/// `delegate_task` call that died in clap: titled, parent-linked, zero
/// messages, `created_at == updated_at`.
///
/// Reaped ONLY when empty. A child that ran and then failed keeps its
/// transcript — being able to read what a failed child did is the
/// whole reason the session is minted early. Best-effort throughout:
/// a store that will not open must not turn a failed spawn into a
/// worse failure.
fn reap_empty_child(child: Option<&str>) {
    let Some(cs) = child else { return };
    let home = crate::config::veles_home();
    let Ok(store) = crate::store::Store::open(&home.join("state.db")) else {
        return;
    };
    if store.session_message_count(cs).unwrap_or(1) == 0 {
        let _ = store.delete_session(cs);
    }
}

/// Run one child synchronously (called on a spawn_blocking thread — plain
/// blocking std::process, no nested runtime).
#[cfg(all(test, unix))]
fn run_child(goal: &str, context: &str, cancel: Option<CancelToken>) -> Value {
    run_child_routed(
        goal, context, None, None, None, "", None, cancel, None, None,
    )
}

/// Run a REMOTE peer's child locally (B4 placement): the a2a_server's
/// remote-task handler calls this on a blocking thread. It is the same
/// runner and the same child contract as a local delegate — one code
/// path — with one remote-specific difference: the child session is
/// minted HERE (titled `remote: <goal>`, parented to the pseudo
/// session `a2a-remote`) because the transcript belongs to the node
/// that ran it, and its id rides back as `remote_child_session` so
/// the sender's verdict names something real instead of a pointer
/// into a store it cannot read (until B5 replicates it).
#[allow(clippy::too_many_arguments)]
pub fn run_remote_child(
    goal: &str,
    context: &str,
    model: Option<&str>,
    provider: Option<&str>,
    reasoning: Option<&str>,
    // The CALLER's principal, serialized on the placing node. It used to
    // be dropped here and the child parented to the principal-free
    // pseudo-session `a2a-remote`, i.e. run as OWNER: a Trusted caller
    // (Trusted holds Delegate) got Cap::All on the other node, secrets
    // included. One that does not parse is refused, never widened.
    principal: Option<&str>,
    // C3: the receiver's live cancel token (flipped by tasks/cancel on
    // the wire id the sender minted). Threaded into the same kill loop
    // a LOCAL child's token rides, so a remote cancel kills the process
    // rather than merely relabeling a registry row. None = no cancel
    // handle (an ask from an older sender); the child then runs to its
    // own cap exactly as B4 shipped it.
    cancel: Option<CancelToken>,
    // 306787.b: the node that placed this child (`RemoteTaskAsk::
    // from_node`). The child counts here, under that origin, in this
    // node's heartbeat — which is how the placer's next ranking knows
    // the child already arrived and does not count it twice.
    origin: &str,
    // ASK-2: the placing session (`RemoteTaskAsk::parent_session`). The
    // child row is parented to it through `remote_parent`, so it nests
    // under that session on the placer once this store replicates.
    parent: Option<&str>,
    // The limit the placing node's call set (`RemoteTaskAsk::time_limit_secs`).
    limit: Option<TimeLimit>,
) -> Value {
    if let Some(p) = principal {
        if let Err(e) = serde_json::from_str::<crate::acl::Principal>(p) {
            return json!({
                "status": "error",
                "error": format!("refused: the caller's principal does not parse ({e})")
            });
        }
    }
    let home = crate::config::veles_home();
    let child_session = crate::store::Store::open(&home.join("state.db"))
        .ok()
        .and_then(|s| mint_remote_child_session(&s, goal, origin, parent));
    let mut v = run_child_as(
        goal,
        context,
        model,
        provider,
        reasoning,
        principal.map(str::to_string),
        child_session.as_deref(),
        cancel,
        crate::placement::ChildOf::Peer(origin),
        parent,
        limit,
    );
    if let Some(cs) = &child_session {
        v["remote_child_session"] = json!(cs);
    }
    v
}

/// The child's argv, as one function, because the parser lives in
/// another crate and could not see it.
///
/// `-q` IS `--query` and takes a VALUE. Any flag inserted between it and
/// the prompt makes clap refuse the whole command line before the child
/// boots — which is what `39c1ed3` (`-m`/`-p`/`-r`) and `c0c12c6`
/// (`--resume`, unconditional) each did, and what no test could catch:
/// every spawn test points `VELES_BINARY` at a shell script, so the argv
/// was asserted for CONTENT and never fed to a parser.
///
/// THE PROMPT GOES DIRECTLY AFTER `-q`. Everything else follows it.
/// `veles-cli`'s `argv_tests::argv_the_real_parser_accepts` runs
/// `Cli::try_parse_from` over exactly this, and
/// `tests/child_spawn_reaches_the_model.rs` runs the real binary over
/// it — so builder and parser check each other instead of a fake.
pub fn child_argv(
    prompt: &str,
    child_session: Option<&str>,
    model: Option<&str>,
    provider: Option<&str>,
    reasoning: Option<&str>,
) -> Vec<String> {
    let mut argv = vec!["chat".to_string(), "-q".to_string(), prompt.to_string()];
    if let Some(cs) = child_session {
        // Boot INTO the pre-minted session row: same id the parent's
        // listing and the session list show, so "attach and review" has
        // a real target from the moment the task exists.
        argv.push("--resume".into());
        argv.push(cs.to_string());
    }
    if let Some(m) = model {
        argv.push("-m".into());
        argv.push(m.to_string());
    }
    if let Some(p) = provider {
        argv.push("-p".into());
        argv.push(p.to_string());
    }
    if let Some(r) = reasoning {
        argv.push("-r".into());
        argv.push(r.to_string());
    }
    argv.push("-Q".into());
    argv
}

/// Run one child synchronously with optional routing overrides (S7
/// agent presets). Called on a spawn_blocking thread.
// Eight flat parameters, allowed like `Store::cron_update` rather than
// bundled: every caller spells all of them positionally and the three
// route overrides must stay independent (an alias may pin reasoning
// without pinning a model). NOTE: this allow landed with the Stage 5
// gate run, not with the Stage 3 commit that grew the 8th argument —
// the gate would have caught it, and did, the first time it ran after.
#[allow(clippy::too_many_arguments)]
fn run_child_routed(
    goal: &str,
    context: &str,
    model: Option<&str>,
    provider: Option<&str>,
    reasoning: Option<&str>,
    // The PARENT session id: whose principal the child inherits.
    parent_session: &str,
    // The child SESSION, pre-minted by `provision_child_session` (row +
    // parent link + title already in state.db). The child resumes INTO
    // it, so the session list shows a real titled child the user can
    // attach to. None falls back to the child minting its own.
    child_session: Option<&str>,
    // Flipped by `/subagents cancel` or the API; the poll loop below
    // turns it into a real kill.
    cancel: Option<CancelToken>,
    // The claim an `any`/`gpu` placement on this node holds for THIS
    // child (306787.b): its process takes the claim's row over, so the
    // child is counted once. None for a child nothing placed.
    claim: Option<&crate::placement::Claim>,
    // A limit someone set (`TimeLimit::for_call`); `None` = none.
    limit: Option<TimeLimit>,
) -> Value {
    // The child must answer to the SAME principal as the caller. A bare
    // `veles chat` IS the owner surface (that is what the CLI is: the
    // human's own half), so a delegate child spawned without this would
    // be an owner-equivalent subagent reachable from a trusted+ gate —
    // the exact hole the media and F1 gates cannot bind, because no
    // principal means no gate. Serialized here, re-bound in the chat
    // boot path (`acl::principal_from_env`). When the caller HAS no
    // principal (an owner CLI turn delegating), no var: same human,
    // same surface.
    let principal_env =
        crate::acl::session_principal(parent_session).and_then(|p| serde_json::to_string(&*p).ok());
    run_child_as(
        goal,
        context,
        model,
        provider,
        reasoning,
        principal_env,
        child_session,
        cancel,
        crate::placement::ChildOf::Here(claim),
        Some(parent_session),
        limit,
    )
}

/// [`run_child_routed`] with the principal already serialized: the
/// local path derives it from the parent session, a REMOTE child (B4)
/// takes the one that travelled with the ask — the caller's, from the
/// node that placed the work. `None` = the caller had no principal (an
/// owner surface).
///
/// `of` (306787.b): whose child this is for the work count, one of this
/// node's own sessions (with the placement's claim, if any) or a peer's
/// remote task. Every child is counted on this node while its process
/// runs (`placement::child_started`), whatever path started it.
#[allow(clippy::too_many_arguments)]
fn run_child_as(
    goal: &str,
    context: &str,
    model: Option<&str>,
    provider: Option<&str>,
    reasoning: Option<&str>,
    principal_env: Option<String>,
    child_session: Option<&str>,
    cancel: Option<CancelToken>,
    of: crate::placement::ChildOf<'_>,
    // The session the child works for, when it is one of this node's: the
    // wrap-up mail names it as its sender.
    parent: Option<&str>,
    // A limit someone set; `None` (the default) runs the child until it
    // ends or is cancelled.
    limit: Option<TimeLimit>,
) -> Value {
    let bin = match veles_binary() {
        Ok(b) => b,
        Err(e) => return json!({"status": "error", "error": e.to_string()}),
    };
    // Child prompt: context first (background), then the goal as the task.
    let mut prompt = String::new();
    if !context.is_empty() {
        prompt.push_str(&format!("BACKGROUND / CONTEXT:\n{context}\n\n"));
    }
    prompt.push_str(&format!("TASK:\n{goal}\n\n"));
    prompt.push_str(
        "You are a subagent: finish the task and end with a final summary. \
         You cannot spawn further subagents and cannot ask the user questions.",
    );

    let argv = child_argv(&prompt, child_session, model, provider, reasoning);

    let mut command = std::process::Command::new(&bin);
    command
        .args(&argv)
        .env("VELES_CHILD_DEPTH", "1")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    // A tree of its own: the kill after a stop's grace ends what it left in
    // its own group (all of it on Windows, where the job nests), and a
    // Ctrl-C at the parent's terminal reaches the parent, whose cancel
    // stops the child the graceful way below.
    crate::platform::own_group_std(&mut command);
    if let Some(pe) = &principal_env {
        command.env(crate::acl::PRINCIPAL_ENV, pe);
    }
    // Where to send the events this child's own bus will carry.
    //
    // `session_tap` is process-wide and this is a separate process, so
    // without this the child streams a full turn — deltas, reasoning,
    // tool rounds — to a bus with no subscribers, and a window
    // attached to the child sees the store replay and then nothing
    // (USER 2026-09-18). `crate::relay` reads this at the child's boot
    // and posts to the gateway, which republishes onto the bus the
    // windows are watching.
    //
    // Set on the CHILD only, never on the gateway: that asymmetry is
    // the entire no-loop guarantee.
    if let Some(url) = relay_target_for_children() {
        command.env(crate::relay::RELAY_ENV, url);
    }
    let mut child = match command.spawn() {
        Ok(c) => c,
        Err(e) => {
            reap_empty_child(child_session);
            return json!({"status": "error", "error": format!("spawn failed: {e}")});
        }
    };
    // Counted on this node from now until the child is reaped below; the
    // row is bounded by the CHILD's pid, so a gateway restart while it
    // runs keeps counting it (306787.b).
    let _counted = crate::placement::child_started(of, child.id());

    // Drain both pipes on helper threads so a chatty child can't deadlock
    // on a full pipe buffer while we wait.
    let out_t = Drain::start(child.stdout.take().expect("stdout piped"));
    let err_t = Drain::start(child.stderr.take().expect("stderr piped"));

    // Wait for the child to end on its own. A cancel, or a limit someone
    // set, ASKS it to stop (`lifecycle::request_stop`: SIGTERM where there
    // is one, which `chat -q` turns into a cancelled turn and its
    // background shells ended); the kill comes only after the grace.
    // There is no limit unless one was set (USER 2026-11-17, above).
    let tree = crate::platform::adopt(child.id());
    let started = std::time::Instant::now();
    let mut warned = false;
    let mut stopping: Option<(Stop, std::time::Instant)> = None;
    let grace = limit.map(|l| l.grace).unwrap_or(STOP_GRACE);
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => {
                // Windows: the job ends whatever the child left running
                // (its shells' jobs nest in it). On unix the group is the
                // child's own pid, reaped just now, so it is not signalled
                // after the fact; the child ends its own shells.
                #[cfg(windows)]
                if let Some(t) = &tree {
                    t.kill();
                }
                break match stopping {
                    Some((why, _)) => Err(why),
                    None => Ok(s),
                };
            }
            Ok(None) => {
                let now = std::time::Instant::now();
                match stopping {
                    Some((why, since)) => {
                        if now.duration_since(since) >= grace {
                            if let Some(t) = &tree {
                                t.kill();
                            }
                            let _ = child.kill();
                            let _ = child.wait();
                            break Err(why);
                        }
                    }
                    None => {
                        // Cancellation rides the same loop, so a cancel
                        // stops the process rather than relabelling a
                        // registry row (what a2a's tasks/cancel once did).
                        // TWO sources, the same two `CancelWatch` arms a
                        // PLACED child already watches: the registry
                        // token (`/subagents cancel`, tasks/cancel), and
                        // the PARENT TURN's Stop button. A foreground
                        // delegate runs inside a turn, so
                        // `agent::cancel_turn` on the parent is the only
                        // cancel a surface's Stop can deliver — and until
                        // this check it flipped a flag nothing here read,
                        // while the child ran on. The placed path has
                        // `CancelWatch::turn` (C3); the local path now
                        // polls the same predicate.
                        let why = if cancel.as_ref().is_some_and(|c| c.is_cancelled())
                            || parent.is_some_and(crate::agent::turn_cancelled)
                        {
                            Some(Stop::Cancelled)
                        } else if let Some(l) = limit {
                            let ran = now.duration_since(started);
                            if !warned && ran >= l.warn_at {
                                warned = true;
                                warn_of_limit(child_session, parent, principal_env.as_deref(), &l);
                            }
                            (ran >= l.limit).then_some(Stop::Timeout)
                        } else {
                            None
                        };
                        if let Some(why) = why {
                            if crate::lifecycle::request_stop(child.id()) {
                                stopping = Some((why, now));
                            } else {
                                // Nothing to ask (Windows, where a child has
                                // no socket): the job ends the whole tree.
                                if let Some(t) = &tree {
                                    t.kill();
                                }
                                let _ = child.kill();
                                let _ = child.wait();
                                break Err(why);
                            }
                        }
                    }
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(e) => return json!({"status": "error", "error": format!("wait failed: {e}")}),
        }
    };
    let stdout = String::from_utf8_lossy(&out_t.finish(PIPE_WAIT))
        .trim()
        .to_string();
    let stderr = String::from_utf8_lossy(&err_t.finish(PIPE_WAIT))
        .trim()
        .to_string();
    let stderr_tail: String = stderr
        .chars()
        .rev()
        .take(500)
        .collect::<String>()
        .chars()
        .rev()
        .collect();

    // Every verdict names the child session when there is one: the
    // tool description promises the full transcript is reviewable, and
    // the BLOCKING path's only channel to the model is this JSON. The
    // id lets the model (and through it the user) /resume or
    // session_search the child instead of trusting the summary alone.
    let session_field = child_session
        .map(|cs| json!(cs))
        .unwrap_or(serde_json::Value::Null);
    match status {
        Ok(s) if s.success() => json!({
            "status": "ok",
            "summary": cap_output(&stdout),
            "stderr_tail": cap_output(&stderr_tail),
            "child_session": session_field,
        }),
        Ok(s) => {
            // A child that exited non-zero having written nothing never
            // got as far as a turn. Its pre-minted session is debris —
            // but only if it is EMPTY; see `reap_empty_child`. NOT done
            // for Timeout or Cancelled below: those children ran.
            reap_empty_child(child_session);
            let stdout_tail: String = stdout
                .chars()
                .rev()
                .take(500)
                .collect::<String>()
                .chars()
                .rev()
                .collect();
            json!({
                "status": "error",
                "error": format!("child exited {:?}", s.code()),
                "stdout_tail": cap_output(&stdout_tail),
                "stderr_tail": cap_output(&stderr_tail),
                "child_session": session_field,
            })
        }
        Err(why) => {
            let mut v = match why {
                Stop::Timeout => json!({
                    "status": "error",
                    "error": format!(
                        "stopped at its time limit of {} min, which the call's \
                         time_limit_minutes or [agent] subagent_time_limit_minutes set; \
                         its last message is last_message, its whole transcript \
                         child_session",
                        limit.map(|l| l.minutes()).unwrap_or_default()
                    ),
                }),
                // Distinct from "error": the caller asked for this, and the
                // registry reports the task Cancelled rather than failed.
                Stop::Cancelled => json!({
                    "status": "cancelled",
                    "error": "cancelled by request",
                }),
            };
            v["stderr_tail"] = json!(cap_output(&stderr_tail));
            v["child_session"] = session_field;
            // A stopped child used to come back with nothing but the
            // word "timed out", and the parent spawned the same work again
            // blind. What it said last is in its transcript; the reply a
            // stopped `chat -q` still printed is the fallback.
            if let Some(m) = last_words(child_session, &stdout) {
                v["last_message"] = json!(cap_output(&m));
            }
            v
        }
    }
}

/// How long, once the child has exited, its output pipes are waited on.
const PIPE_WAIT: Duration = Duration::from_secs(5);

/// One of a child's output pipes, read on a helper thread (so a chatty
/// child cannot block on a full pipe while we wait) into a buffer the
/// waiter can take without the end of the pipe.
///
/// The pipe ends when every process holding it has closed it, not when
/// the child exits: anything the child left running with its stdout
/// keeps it open. Read to the end, the verdict waited for that process
/// too — 300 s in this file's stop tests, where the fake child's helper
/// `sleep 300` outlived it. [`Drain::finish`] waits a bounded time and
/// takes what came.
struct Drain {
    buf: Arc<Mutex<Vec<u8>>>,
    done: Arc<std::sync::atomic::AtomicBool>,
}

impl Drain {
    fn start(mut pipe: impl std::io::Read + Send + 'static) -> Self {
        let buf = Arc::new(Mutex::new(Vec::new()));
        let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (b, d) = (buf.clone(), done.clone());
        std::thread::spawn(move || {
            let mut chunk = [0u8; 8192];
            loop {
                match pipe.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => b.lock_ok().extend_from_slice(&chunk[..n]),
                }
            }
            d.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        Self { buf, done }
    }

    /// What was read, once the pipe ended or `wait` passed.
    fn finish(self, wait: Duration) -> Vec<u8> {
        let deadline = std::time::Instant::now() + wait;
        while !self.done.load(std::sync::atomic::Ordering::SeqCst)
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(20));
        }
        std::mem::take(&mut *self.buf.lock_ok())
    }
}

/// What a stopped child said last: its session's last assistant text,
/// else what it printed.
fn last_words(child_session: Option<&str>, stdout: &str) -> Option<String> {
    let stored = child_session.and_then(|cs| {
        let db = crate::config::veles_home().join("state.db");
        crate::store::Store::open(&db)
            .and_then(|s| s.last_assistant_text(cs))
            .map_err(|e| tracing::warn!("delegate: reading {cs}'s last message failed: {e:#}"))
            .ok()
            .flatten()
    });
    stored.or_else(|| Some(stdout.to_string()).filter(|s| !s.trim().is_empty()))
}

/// The wrap-up mail before a set limit, to the child's session: it
/// arrives at the child's next tool result (0.2.8's mid-turn mail). Sent
/// as from the parent session with the CHILD's own rights, so it covers
/// the child's turn and enters it. Best-effort: a child that does not
/// read it is still stopped at the limit.
fn warn_of_limit(
    child_session: Option<&str>,
    parent: Option<&str>,
    principal_env: Option<&str>,
    l: &TimeLimit,
) {
    let Some(cs) = child_session else { return };
    let principal = match principal_env.map(serde_json::from_str::<crate::acl::Principal>) {
        None => None,
        Some(Ok(p)) => Some(p),
        Some(Err(e)) => {
            tracing::warn!("delegate: no wrap-up mail to {cs}: its principal does not parse: {e}");
            return;
        }
    };
    let left = l.limit.saturating_sub(l.warn_at).as_secs().div_ceil(60);
    let text = format!(
        "Time limit: this subagent run is limited to {} min and about {left} min are left. \
         Start nothing new. Finish or stop what is in hand, then end your turn with your final \
         summary: what is done and verified, what is not, and where the work is (files, \
         branches, logs). At the limit you are stopped.",
        l.minutes()
    );
    let db = crate::config::veles_home().join("state.db");
    let store = match crate::store::Store::open(&db) {
        Ok(s) => Arc::new(Mutex::new(s)),
        Err(e) => {
            tracing::warn!("delegate: no wrap-up mail to {cs}: {e:#}");
            return;
        }
    };
    let from = crate::mail::Sender {
        session: parent.map(str::to_string).filter(|p| !p.is_empty()),
        title: Some("the delegating session".into()),
        principal,
    };
    if let Err(e) = crate::mail::send(&store, &from, cs, &text) {
        tracing::warn!("delegate: the wrap-up mail to {cs} failed: {e:#}");
    }
}

/// Spawn a tracked background child and return its task id.
///
/// Shared by the `delegate_task` tool's background mode and the `/btw`
/// slash command in every frontend, so the two cannot drift — the old
/// `/background` was a separate, worse implementation that resumed the
/// CALLER's session and discarded the output.
///
/// The child SESSION is minted BEFORE the child process (Stage 3, USER
/// taxonomy 2026-09-17): titled, parent-linked, listed in the session
/// list, and stamped onto the registry row so `/subagents` and
/// `/api/tasks` can offer "attach". `fork_history` copies the parent's
/// transcript into it — true for `/btw` (a question about THIS
/// conversation), false for `delegate_task` (the contract is context-via-
/// argument; children know nothing of the parent otherwise).
#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_background(
    goal: String,
    ctx: String,
    model: Option<String>,
    provider: Option<String>,
    reasoning: Option<String>,
    parent: String,
    fork_history: bool,
    hooks: Option<std::sync::Arc<crate::hooks::HookBus>>,
    // A `backend='any'` child placed on THIS node (SI-7): held until it
    // finishes, so the next placement sees it here.
    claim: Option<crate::placement::Claim>,
    // A limit someone set (`TimeLimit::for_call`); `None` = none.
    limit: Option<TimeLimit>,
) -> u32 {
    let (child_id, cancel) = crate::tasks::start(TaskKind::Subagent, &goal, &parent);
    // Mint + stamp SYNCHRONOUSLY, before returning the task id: the
    // caller's very next act is usually to tell the user "subagent N
    // started — /subagents to watch", and a listing that races the spawn
    // would show a subagent with no session. SQLite row insert is
    // microseconds; the fork copy is the only heavy part and it is still
    // far under a turn.
    let child_session = provision_child_session(&parent, &goal, fork_history);
    if let Some(cs) = &child_session {
        crate::tasks::set_child_session(child_id, cs);
    }
    let label = goal.clone();
    crate::bg::spawn(async move {
        if let Some(h) = &hooks {
            h.fire(
                "subagent_start",
                &crate::hooks::with_session(
                    &parent,
                    json!({"child_id": child_id, "goal": label, "child_session": child_session}),
                ),
            )
            .await;
        }
        let (g, c, p) = (goal.clone(), ctx, parent.clone());
        let cs_for_run = child_session.clone();
        let v = crate::rt::spawn_blocking(move || {
            run_child_routed(
                &g,
                &c,
                model.as_deref(),
                provider.as_deref(),
                reasoning.as_deref(),
                &p,
                cs_for_run.as_deref(),
                Some(cancel),
                claim.as_ref(),
                limit,
            )
        })
        .await
        .unwrap_or_else(|e| json!({"status": "error", "error": format!("join failed: {e}")}));
        let ok = v["status"].as_str() == Some("ok");
        crate::tasks::finish(child_id, ok);
        if let Some(h) = &hooks {
            h.fire(
                "subagent_stop",
                &crate::hooks::with_session(
                    &parent,
                    json!({"child_id": child_id, "goal": label, "ok": ok}),
                ),
            )
            .await;
            h.fire(
                "background_child_complete",
                &crate::hooks::with_session(
                    &parent,
                    json!({"child_id": child_id, "goal": label, "result": v}),
                ),
            )
            .await;
        }
        push_background_event(
            &parent,
            BackgroundEvent {
                child_id,
                kind: TaskKind::Subagent,
                goal,
                result: v,
                child_session: child_session.clone(),
                finished_at: std::time::SystemTime::now(),
            },
        );
        // The wake bell, same ORDER as the others (queue push first —
        // the wake loop reads `has_background_events` on receipt).
        crate::session_tap::publish(
            &parent,
            "child-complete",
            json!({
                "session_id": parent,
                "id": child_id,
                "goal": label,
                "ok": ok,
                "child_session": child_session,
            }),
        );
    });
    child_id
}

/// `/btw <prompt>` in the REPL, TUI and desktop: a one-off subagent
/// FORKED off this session — the child inherits the transcript (the
/// question is about this conversation), runs in its own titled child
/// session, and its answer returns here as a [BACKGROUND CHILD
/// COMPLETE] injection at the next turn boundary.
///
/// IT INHERITS THE ROUTE TOO, and that is the half that was missing.
/// USER 2026-09-18: *"/btw should inherit both session and
/// model/provider"* — a question about what you are doing, answered by
/// a different model than the one doing it, is a different answer. A
/// delegate is the opposite case and stays on the default; see the
/// tool description.
///
/// The route is read from the parent's `session_overrides` row rather
/// than from a live `Agent`, because /btw is called from four
/// frontends and only some of them hold one. An empty row means the
/// parent is itself on `[model] default`, and then so is the child.
pub fn spawn_background_child(goal: &str, parent_session: &str) -> u32 {
    let ov = parent_route(parent_session);
    spawn_background(
        goal.to_string(),
        String::new(),
        ov.model,
        ov.provider,
        ov.reasoning,
        parent_session.to_string(),
        true,
        crate::hooks::default_bus(),
        None,
        // No call to give one: `[agent] subagent_time_limit_minutes`, if set.
        TimeLimit::for_call(None),
    )
}

#[async_trait]
impl crate::tools::Tool for DelegateTaskTool {
    fn name(&self) -> &str {
        "delegate_task"
    }
    fn description(&self) -> &str {
        "Spawn subagents in isolated one-shot sessions (`veles chat -q` children). \
         Use 'goal' for one task or 'tasks' (at most 3) for a parallel batch. Children \
         know nothing of this conversation — pass everything needed via 'context'. \
         Each child runs in its OWN real session (titled, parent-linked, attachable \
         — /subagents and /api/tasks name it), transcript reviewable. \
         'agent': <name> runs a DEFINED subagent (./.veles/agents/*.md or \
         ~/.config/veles/agents/*.md): its body is the child's context \
         and its frontmatter routes the child. \
         Children CANNOT delegate further or ask questions; no time limit unless 'time_limit_minutes' \
         sets one. Child summaries are SELF-REPORTS: verify them. \
         Children run on the DEFAULT route (`/defaults model`, or `[agent] \
         delegate_model`/`delegate_provider`/`delegate_reasoning` when set), NOT on \
         this session's; `[agent] delegate_allowed` (a \"provider/model\" list) \
         refuses other routes. Pass 'model'/'provider'/'reasoning' to route one, \
         or 'agent' for a preset's routing. \
         SPLITTING heavy work is your call. A child on another node runs in its \
         sandbox at the User level ('raise': true with a node name asks the owner \
         for a ticket to run it on that node's host) and sees none of this \
         node's files: send only self-contained parts (fetches, a URL or git \
         remote it can clone, pure computation) as a 'tasks' batch with \
         backend='any' + 'workload' (more: background:true children); \
         local-file work stays here or on a named node with the same checkout."
        // Why the default route and not this session's: a delegate is not
        // a continuation of this conversation, and inheriting a
        // rate-limited route would take a parallel batch down with it.
        // (Moved out of the resident description in 0.2.2 to pay for the
        // split guidance's bytes: the core tier has a budget,
        // tools::tests::the_core_tier_is_under_the_declared_budget.)
    }
    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "goal": {"type": "string", "description": "Single-task goal"},
                "context": {"type": "string", "description": "Background the child needs"},
                "agent": {"type": "string", "description": "Name of a defined subagent (.veles/agents/<name>.md); its profile + routing apply"},
                "model": {"type": "string", "description": "Child's model (default: [agent] delegate_model, else [model] default; preset wins). Try deepseek-v4.1-flash-1214 or k3.1-pro"},
                "provider": {"type": "string", "description": "Child's provider (default: [agent] delegate_provider, else [model] provider)"},
                "reasoning": {"type": "string", "description": "Reasoning effort (default: [agent] delegate_reasoning; e.g. max)"},
                "backend": {"type": "string", "description": "WHERE the child runs (compute pool): 'local', a node name/id from /nodes, 'gpu' (any live GPU node), or 'any' (least-loaded, self included). Default: this node. Honest error if unreachable."},
                "workload": {"type": "string", "enum": ["cpu", "io"], "description": "any/gpu ranking: cpu- or io-heavy (io avoids busy disks); omit if mixed"},
                "needs": {"type": "array", "items": {"type": "string"}, "description": "Programs the child's node must have, e.g. [\"rg\"] (/nodes lists them). Alone: any node with them."},
                "raise": {"type": "boolean", "description": "With a node-name backend: ask the owner to sign a ticket so the child runs there with the caller's rights, on that node's host, not at the User level in its sandbox. The owner reads goal and context first."},
                "background": {"type": "boolean", "description": "Return immediately; the child's summary arrives as a [BACKGROUND CHILD COMPLETE] message when it finishes (use for long tasks you don't need to block on)"},
                "time_limit_minutes": {"type": "integer", "minimum": 0, "description": "Stop the child after this many minutes (default: no limit; 0 = none)"},
                "tasks": {
                    "type": "array",
                    "maxItems": MAX_BATCH,
                    "items": {
                        "type": "object",
                        "properties": {
                            "goal": {"type": "string"},
                            "context": {"type": "string"},
                            "backend": {"type": "string", "description": "Per-task WHERE (same spellings)"},
                            "workload": {"type": "string", "enum": ["cpu", "io"]}
                        },
                        "required": ["goal"]
                    }
                }
            }
        })
    }
    async fn call(&self, args: Value) -> String {
        if child_env_depth() >= 1 {
            return "error: subagents cannot spawn further subagents (VELES_CHILD_DEPTH guard)"
                .into();
        }
        // How long the child may run: no limit unless this call or
        // `[agent] subagent_time_limit_minutes` sets one (USER 2026-11-17).
        let limit = match &args["time_limit_minutes"] {
            Value::Null => TimeLimit::for_call(None),
            v => match v.as_u64() {
                Some(m) => TimeLimit::for_call(Some(m)),
                None => {
                    return format!(
                        "error: 'time_limit_minutes' is a whole number of minutes (0 = no \
                         limit), not {v}"
                    )
                }
            },
        };

        // ── B4 PLACEMENT ─────────────────────────────────────────────
        //
        // `backend` says WHERE the child runs. Parsed once here; every
        // mode (single, batch-per-task, background) resolves through
        // the same helper so the spellings cannot drift. A backend ask
        // inside a REMOTE child (depth ≥ 1, caught above) is already
        // refused — the wire variant of the same rule.
        //
        // Precedence: the call argument, then `[cluster]
        // delegate_backend` (the operator's default), then local.
        let backend_arg = match args["backend"].as_str().map(str::trim) {
            Some(s) if !s.is_empty() => s.to_string(),
            _ => crate::config::load()
                .ok()
                .and_then(|c| c.cluster.delegate_backend)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_default(),
        };
        let backend = match crate::placement::BackendSpec::parse(&backend_arg) {
            Ok(b) => b,
            Err(e) => return format!("error: {e:#}"),
        };
        // `needs` (PLAN-phone-userland.md T2): programs the node that
        // runs the child must advertise (`veles nodes` lists them). With
        // no `backend`, needs alone means `any` node that has them, this
        // one included.
        let needs: Vec<String> = match &args["needs"] {
            Value::Null => Vec::new(),
            Value::Array(items) if items.iter().all(Value::is_string) => items
                .iter()
                .filter_map(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect(),
            other => {
                return format!(
                    "error: 'needs' is a list of program names like [\"rg\", \"podman\"], \
                     not {other}"
                )
            }
        };
        let backend = match backend {
            None if !needs.is_empty() => Some(crate::placement::BackendSpec::Any),
            b => b,
        };
        // 306787.b: what the child mostly spends, for `gpu`/`any`
        // ranking. An unknown word is an error, like an unknown backend.
        let workload = match crate::placement::Workload::parse(
            args["workload"].as_str().unwrap_or_default(),
        ) {
            Ok(w) => w,
            Err(e) => return format!("error: {e:#}"),
        };
        // `raise` (PLAN-pool-round.md D2, the asking side): one
        // delegation to a NAMED node, run there with the caller's own
        // rights on a ticket the owner signs for exactly this goal and
        // context. Refused here, before anything is placed, when it
        // could not be asked for.
        let raise = args["raise"].as_bool().unwrap_or(false);
        if raise {
            if !args["tasks"].is_null() {
                return "error: 'raise' is for one delegation, not a 'tasks' batch: each raised \
                        part is one ticket the owner reads and signs"
                    .into();
            }
            let caller = crate::acl::session_principal(&self.session_id);
            if let Err(e) = raise_grant(backend.as_ref(), caller.as_deref()) {
                return format!("error: {e}");
            }
        }
        // `gpu`/`any` choose among nodes that answer: refresh the auth
        // probe of every live peer first (cached; only expired routes
        // are dialed, all at once, each within routeprobe's budget).
        // Deferred until after the route gate below: a refused child
        // must not dial anything, not even an auth probe.
        let pooled = |s: &str| {
            matches!(
                crate::placement::BackendSpec::parse(s),
                Ok(Some(
                    crate::placement::BackendSpec::Any | crate::placement::BackendSpec::Gpu
                ))
            )
        };
        let any_task_pooled = args["tasks"]
            .as_array()
            .is_some_and(|ts| ts.iter().any(|t| t["backend"].as_str().is_some_and(pooled)));
        let needs_probe = matches!(
            backend,
            Some(crate::placement::BackendSpec::Any | crate::placement::BackendSpec::Gpu)
        ) || any_task_pooled;
        if backend.is_some() && args["agent"].as_str().is_some_and(|a| !a.trim().is_empty()) {
            return "error: 'agent' presets run with the parent's placement — \
                    combine 'backend' with an explicit model/provider instead"
                .into();
        }

        // THE AGENT PRESET, RESOLVED ONCE, FOR EVERY MODE.
        //
        // `agent` and `tasks` are sibling top-level properties in this
        // tool's own schema, so `{agent: "reviewer", tasks: [...]}` is a
        // legal call — and the key meant three different things
        // depending on which branch read it. Single mode resolved it
        // and refused an unknown name. Background mode resolved it with
        // `.and_then(agents::find)`, where None is indistinguishable
        // from "no preset asked for", so a typo ran the default route in
        // silence. Batch mode never read the key at all and passed
        // None/None/None to every child: a whole parallel batch on the
        // default route with no profile body, and a typo'd name spawning
        // children instead of saying so.
        //
        // One resolution, one refusal, before anything is spawned.
        let preset = match args["agent"]
            .as_str()
            .map(str::trim)
            .filter(|n| !n.is_empty())
        {
            Some(name) => match crate::agents::find(name) {
                Some(a) => Some(a),
                None => {
                    return format!(
                        "error: no agent definition '{name}' — /agents lists the defined ones \
                         (./.veles/agents/*.md or {}/*.md)",
                        crate::config::config_dir().join("agents").display()
                    );
                }
            },
            None => None,
        };
        // THE EXPLICIT ROUTE, RESOLVED ONCE TOO, for the same reason.
        //
        // USER 2026-09-18: a delegate child runs on the default text
        // model from `/defaults` "unless explicitly overridden", and
        // until now the only way to override it was to define an
        // `agent:` preset — so a one-off "run this one on the big
        // model" meant writing a file. A preset still wins where both
        // are given: it is a named, reviewable definition whose
        // frontmatter IS its route, and silently overriding it from a
        // call argument would make `/agents` a lie about what ran.
        let explicit = |k: &str| {
            args[k]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        };
        let (ex_m, ex_p, ex_r) = (
            explicit("model"),
            explicit("provider"),
            explicit("reasoning"),
        );
        // THE CHILD'S ROUTE, RESOLVED AND ADMITTED ONCE, BEFORE ANY
        // SPAWN. Two jobs:
        //
        // 1. `[agent] delegate_model` / `delegate_provider` /
        //    `delegate_reasoning` fill the slots the call left empty
        //    (a preset's frontmatter still wins, because its values
        //    take the explicit slots below). With none of those keys
        //    set the triple is exactly the one the call carried, and
        //    the child boots with no route flags, as before.
        // 2. `[agent] delegate_allowed` refuses a child whose RESOLVED
        //    provider/model pair is off the list — here, before a
        //    session is minted, a task registered, a claim taken or a
        //    peer dialed, so a refused child leaves nothing behind in
        //    any mode (single, batch, background, placed).
        let cfg = crate::config::live();
        let (mut route_m, mut route_p, mut route_r) = (ex_m, ex_p, ex_r);
        if let Some(a) = &preset {
            if let Some(m) = &a.model {
                route_m = Some(m.clone());
            }
            if let Some(p) = &a.provider {
                route_p = Some(p.clone());
            }
            if let Some(r) = &a.reasoning {
                route_r = Some(r.clone());
            }
        }
        let route = ChildRoute::new(
            route_m.as_deref(),
            route_p.as_deref(),
            route_r.as_deref(),
            &cfg,
        );
        if let Some(refusal) = route.refused(&cfg.agent.delegate_allowed) {
            return refusal;
        }
        let (ex_m, ex_p, ex_r) = (route.model, route.provider, route.reasoning);
        // A preset's own route wins where both are given, so the
        // rendering below takes the admitted route rather than the
        // preset's raw frontmatter: same values, one source.
        let preset_route = preset
            .as_ref()
            .map(|_| (ex_m.clone(), ex_p.clone(), ex_r.clone()));
        // The pool auth probe, only once the route is admitted: a
        // refused child dialed nothing.
        if needs_probe {
            crate::routeprobe::refresh_pool().await;
        }
        // Background mode (S3): spawn detached, return the child id.
        if args["background"].as_bool().unwrap_or(false) {
            if args["tasks"].is_array() {
                return "error: background mode takes a single 'goal', not 'tasks'".into();
            }
            let goal = args["goal"].as_str().unwrap_or_default().trim().to_string();
            if goal.is_empty() {
                return "error: 'goal' is required".into();
            }
            let ctx = args["context"].as_str().unwrap_or_default().to_string();
            let parent = self.session_id.clone();
            let (goal, ctx, model, provider, reasoning) = match (&preset, &preset_route) {
                (Some(a), Some((m, pv, r))) => {
                    let (p, _, _, _) = crate::agents::render_child(a, &ctx, &goal);
                    (p, String::new(), m.clone(), pv.clone(), r.clone())
                }
                _ => (goal, ctx, ex_m.clone(), ex_p.clone(), ex_r.clone()),
            };
            // B4: a background placement runs the whole remote call
            // inside the detached task and delivers the peer's verdict
            // through the SAME background-event + wake path a local
            // background child uses — one arrival shape, local or
            // remote.
            let placed = match place(backend.clone(), needs.clone(), workload, Vec::new()).await {
                Ok(p) => p,
                Err(e) => return format!("error: {e}"),
            };
            let me = crate::node::NodeIdentity::load(&crate::config::config_dir())
                .ok()
                .flatten()
                .map(|i| i.id);
            let remote = placed
                .as_ref()
                .map(|(p, _)| !crate::placement::is_local(p, me.as_deref()))
                .unwrap_or(false);
            if remote {
                let Some((placement, claim)) = placed else {
                    unreachable!("remote implies Some")
                };
                // Asked before the task exists: a ticket nobody signs
                // leaves no child behind, and dropping the claim on
                // the way out gives the node its slot back.
                let ticket = if raise {
                    match self
                        .raise_ticket(
                            &goal,
                            &ctx,
                            &placement.node.id,
                            &placement.node.name,
                            backend.as_ref(),
                        )
                        .await
                    {
                        Ok(t) => Some(t),
                        Err(e) => return format!("error: {e}"),
                    }
                } else {
                    None
                };
                let (child_id, cancel) = crate::tasks::start(TaskKind::Subagent, &goal, &parent);
                // No local session for remote work: the transcript
                // lives in the peer's store under the peer's own
                // minted id, which the verdict returns as
                // `remote_child_session`. Minting an empty local row
                // would be the 2026-09-18 debris bug wearing a
                // cluster hat. (goal here is the RAW goal: preset +
                // backend are refused together, so no preset
                // rendering has happened on this path.)
                let ask = self.remote_ask(
                    &goal,
                    &ctx,
                    model.clone(),
                    provider.clone(),
                    reasoning.clone(),
                    ticket,
                    limit,
                );
                let goal2 = goal.clone();
                let bus = self.bus();
                let parent2 = parent.clone();
                let spec = backend.clone();
                let needs2 = needs.clone();
                crate::bg::spawn(async move {
                    // COMP-1: a node this child never reached passes it
                    // to the next candidate, this node included.
                    let (v, here_cs) = run_placed_child(
                        spec,
                        needs2,
                        workload,
                        me,
                        placement,
                        claim,
                        ask,
                        cancel,
                        parent2.clone(),
                        child_id,
                    )
                    .await;
                    let ok = v["status"].as_str() == Some("ok");
                    // The transcript handle for remote work is the
                    // PEER's child session id (from its verdict) —
                    // there is no local row — unless it ran here after
                    // all.
                    let remote_cs = here_cs
                        .or_else(|| v["remote_child_session"].as_str().map(|s| s.to_string()));
                    crate::tasks::finish(child_id, ok);
                    if let Some(h) = &bus {
                        h.fire(
                            "background_child_complete",
                            &crate::hooks::with_session(
                                &parent2,
                                json!({"child_id": child_id, "goal": goal2, "result": v}),
                            ),
                        )
                        .await;
                    }
                    push_background_event(
                        &parent2,
                        BackgroundEvent {
                            child_id,
                            kind: TaskKind::Subagent,
                            goal: goal2,
                            result: v,
                            child_session: remote_cs,
                            finished_at: std::time::SystemTime::now(),
                        },
                    );
                    crate::session_tap::publish(
                        &parent2,
                        "child-complete",
                        json!({
                            "session_id": parent2,
                            "id": child_id,
                            "ok": ok,
                        }),
                    );
                });
                return json!({
                    "status": "started",
                    "child_id": child_id,
                    "note": "running on a REMOTE backend in the background; its summary will \
                             arrive as [BACKGROUND CHILD COMPLETE] in this conversation when done"
                })
                .to_string();
            }
            let child_id = spawn_background(
                goal,
                ctx,
                model,
                provider,
                reasoning,
                parent,
                false,
                self.bus(),
                // Placed here by `any`/`gpu`: counted on this node while
                // it runs, or a run of background children all pile onto
                // the node whose heartbeat looked idlest (SI-7).
                placed.map(|(_, claim)| claim),
                limit,
            );
            return json!({
                "status": "started",
                "child_id": child_id,
                "note": "running in the background; its summary will arrive as [BACKGROUND CHILD COMPLETE] in this conversation when done"
            })
            .to_string();
        }
        // Batch mode.
        if let Some(arr) = args["tasks"].as_array() {
            if arr.is_empty() {
                return "error: empty tasks array".into();
            }
            if arr.len() > MAX_BATCH {
                return format!("error: at most {MAX_BATCH} parallel tasks");
            }
            // B4: every member's placement is resolved BEFORE any of
            // them starts. The resolver is side-effect free, so an honest
            // error for task 3 leaves tasks 1 and 2 unstarted instead of
            // running with nobody left to collect their verdicts.
            let me = crate::node::NodeIdentity::load(&crate::config::config_dir())
                .ok()
                .flatten()
                .map(|i| i.id);
            let mut planned = Vec::with_capacity(arr.len());
            // An error for one member releases the claims the members
            // before it took, off the runtime like the claims themselves.
            let refused: Option<String> = 'plan: {
                for t in arr {
                    let goal = t["goal"].as_str().unwrap_or_default().to_string();
                    let ctx = t["context"].as_str().unwrap_or_default().to_string();
                    if goal.trim().is_empty() {
                        break 'plan Some("error: every task needs a non-empty goal".into());
                    }
                    // A task may carry its own `backend`; an unset per-task
                    // spelling inherits the top-level one.
                    let task_backend_str = t["backend"]
                        .as_str()
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| backend_arg.clone());
                    let task_spec = match crate::placement::BackendSpec::parse(&task_backend_str) {
                        Ok(None) if !needs.is_empty() => Some(crate::placement::BackendSpec::Any),
                        Ok(s) => s,
                        Err(e) => break 'plan Some(format!("error: {e:#}")),
                    };
                    // A task may say its own workload; unset inherits.
                    let task_workload = match t["workload"].as_str() {
                        Some(w) => match crate::placement::Workload::parse(w) {
                            Ok(w) => w,
                            Err(e) => break 'plan Some(format!("error: {e:#}")),
                        },
                        None => workload,
                    };
                    // Counted on its node BEFORE the next member resolves
                    // (SI-7): a batch of `any` children spreads over the
                    // pool instead of piling onto one snapshot's idlest
                    // node. Held until the member finishes, local or not.
                    let (placement, claim) =
                        match place(task_spec.clone(), needs.clone(), task_workload, Vec::new())
                            .await
                        {
                            Ok(Some((p, c))) => (Some(p), Some(c)),
                            Ok(None) => (None, None),
                            Err(e) => break 'plan Some(format!("error: {e}")),
                        };
                    let placement =
                        placement.filter(|p| !crate::placement::is_local(p, me.as_deref()));
                    planned.push((goal, ctx, placement, claim, task_spec, task_workload));
                }
                None
            };
            if let Some(e) = refused {
                for (_, _, _, claim, _, _) in planned {
                    if let Some(c) = claim {
                        release(c).await;
                    }
                }
                return e;
            }
            // Each member is STARTED here — a blocking child on the
            // blocking pool, a remote hop as a task — and only then
            // awaited. B4 had wrapped the synchronous `run_child_routed`
            // in a bare `async` block and awaited the futures one by one:
            // the batch ran its children in SERIES, each holding a
            // runtime worker for up to 900 s.
            let mut handles: Vec<tokio::task::JoinHandle<Value>> = Vec::new();
            for (goal, ctx, placement, claim, task_spec, task_workload) in planned {
                let (child_id, cancel) =
                    crate::tasks::start(TaskKind::Subagent, &goal, &self.session_id);
                // Each LOCAL member is its own titled, parent-linked
                // session — same as a single delegate. No history fork:
                // the contract is context-via-argument. A remote member's
                // transcript lives in the peer's store under the peer's
                // id (B5 replicates it home); no local row means nothing
                // empty to dangle.
                let cs = if placement.is_some() {
                    None
                } else {
                    let cs = provision_child_session(&self.session_id, &goal, false);
                    if let Some(cs) = &cs {
                        crate::tasks::set_child_session(child_id, cs);
                    }
                    cs
                };
                // The DEFINITION was resolved once; the RENDERING is per
                // task, because render_child weaves this task's own goal
                // and context into the profile body.
                let (goal, ctx, model, provider, reasoning) = match (&preset, &preset_route) {
                    (Some(a), Some((m, pv, r))) => {
                        let (prompt, _, _, _) = crate::agents::render_child(a, &ctx, &goal);
                        (prompt, String::new(), m.clone(), pv.clone(), r.clone())
                    }
                    _ => (goal, ctx, ex_m.clone(), ex_p.clone(), ex_r.clone()),
                };
                match (placement, claim) {
                    (Some(p), Some(claim)) => {
                        // C3: the registry token now rides the wire call —
                        // `veles tasks cancel <id>` reaches the peer's
                        // child instead of dying at the boundary.
                        // A batch part is never raised (refused above).
                        let ask =
                            self.remote_ask(&goal, &ctx, model, provider, reasoning, None, limit);
                        let (parent, me, needs) =
                            (self.session_id.clone(), me.clone(), needs.clone());
                        handles.push(crate::rt::spawn(async move {
                            // COMP-1: a node this member never reached passes
                            // it to the next candidate, this node included.
                            let (v, _) = run_placed_child(
                                task_spec,
                                needs,
                                task_workload,
                                me,
                                p,
                                claim,
                                ask,
                                cancel,
                                parent,
                                child_id,
                            )
                            .await;
                            crate::tasks::finish(child_id, v["status"].as_str() == Some("ok"));
                            v
                        }));
                    }
                    (_, claim) => {
                        let parent = self.session_id.clone();
                        handles.push(crate::rt::spawn_blocking(move || {
                            // Held until the member ends; its child takes the
                            // claim's row over while it runs.
                            let v = run_child_routed(
                                &goal,
                                &ctx,
                                model.as_deref(),
                                provider.as_deref(),
                                reasoning.as_deref(),
                                &parent,
                                cs.as_deref(),
                                Some(cancel),
                                claim.as_ref(),
                                limit,
                            );
                            drop(claim);
                            crate::tasks::finish(child_id, v["status"].as_str() == Some("ok"));
                            v
                        }));
                    }
                }
            }
            let mut results = Vec::new();
            for h in handles {
                results.push(h.await.unwrap_or_else(
                    |e| json!({"status": "error", "error": format!("child task join failed: {e}")}),
                ));
            }
            return json!({"batch": true, "results": results}).to_string();
        }
        // Single mode.
        let goal = args["goal"].as_str().unwrap_or_default().trim();
        if goal.is_empty() {
            return "error: 'goal' (or 'tasks') is required".into();
        }
        let ctx = args["context"].as_str().unwrap_or_default().to_string();
        let goal = goal.to_string();
        // B4: resolve the placement BEFORE minting any session. The
        // resolver is side-effect free (registry + config + identity
        // reads), so an honest error below leaves no debris — the
        // 2026-09-18 lesson is structural here, not a reap after the
        // fact.
        //
        // The explicit route is post-preset here (preset + backend was
        // refused above), so ex_m/ex_p/ex_r IS the child's route.
        let (claim, detour) = match self
            .run_remote_if_placed(
                backend.as_ref(),
                &needs,
                workload,
                &goal,
                &ctx,
                ex_m.as_deref(),
                ex_p.as_deref(),
                ex_r.as_deref(),
                raise,
                limit,
            )
            .await
        {
            Ok(Placed::Here(claim, detour)) => (claim, detour),
            // A remote verdict carries the PEER's `remote_child_session`
            // as the transcript handle; the local store holds no row
            // for remote work (until B5 replicates transcripts, and
            // even then under the peer's id).
            Ok(Placed::Remote(v)) => return v.to_string(),
            Err(e) => return format!("error: {e}"),
        };
        // The child session, minted against the RAW goal — after preset
        // rendering, `goal` is the full child prompt (profile body
        // included) and its first 60 chars are a useless title. Link
        // only, no history fork: the delegate contract is
        // context-via-argument, unlike /btw. Minted HERE, after the
        // remote branch returns: only a child that will run on THIS
        // node gets a local session row.
        let child_session = provision_child_session(&self.session_id, &goal, false);
        // S7: the agent preset resolved at the top of this call —
        // "agent": "name" loads .veles/agents/<name>.md, prepends its
        // body to the child context and applies its
        // model/provider/reasoning routing.
        let (goal, ctx, model, provider, reasoning) = match (&preset, &preset_route) {
            (Some(a), Some((m, pv, r))) => {
                let (prompt, _, _, _) = crate::agents::render_child(a, &ctx, &goal);
                (prompt, String::new(), m.clone(), pv.clone(), r.clone())
            }
            _ => (goal, ctx, ex_m.clone(), ex_p.clone(), ex_r.clone()),
        };
        let (child_id, cancel) = crate::tasks::start(TaskKind::Subagent, &goal, &self.session_id);
        if let Some(cs) = &child_session {
            crate::tasks::set_child_session(child_id, cs);
        }
        if let Some(h) = &self.bus() {
            h.fire(
                "subagent_start",
                &crate::hooks::with_session(
                    &self.session_id,
                    json!({"child_id": child_id, "goal": goal, "child_session": child_session}),
                ),
            )
            .await;
        }
        let label = goal.clone();
        let parent = self.session_id.clone();
        let cs_for_run = child_session.clone();
        let v = crate::rt::spawn_blocking(move || {
            // Placed here by `any`/`gpu`/`local`: its process takes the
            // claim over when it starts, so it is counted once.
            let v = run_child_routed(
                &goal,
                &ctx,
                model.as_deref(),
                provider.as_deref(),
                reasoning.as_deref(),
                &parent,
                cs_for_run.as_deref(),
                Some(cancel),
                claim.as_ref(),
                limit,
            );
            drop(claim);
            let mut v = v;
            detour.stamp(&mut v);
            let ok = v["status"].as_str() == Some("ok");
            crate::tasks::finish(child_id, ok);
            v
        })
        .await
        .unwrap_or_else(|e| json!({"status": "error", "error": format!("join failed: {e}")}));
        if let Some(h) = &self.bus() {
            h.fire(
                "subagent_stop",
                &crate::hooks::with_session(
                    &self.session_id,
                    json!({"child_id": child_id, "goal": label, "ok": v["status"] == "ok"}),
                ),
            )
            .await;
        }
        v.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::Tool;

    /// Spawn a just-copied executable. std::fs::copy opens the copy for
    /// writing, and a child that a SIBLING test forks in that window
    /// inherits the fd until its own exec (O_CLOEXEC closes at exec, not
    /// at fork). Exec of the copy then fails with ETXTBSY, "Text file
    /// busy", for as long as that sibling takes to exec: the race
    /// lsp_check.rs already met on the gate (2026-10-14). Retry it.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn spawn_fresh_copy(cmd: &mut std::process::Command) -> std::process::Child {
        const ETXTBSY: i32 = 26;
        let mut tries = 0;
        loop {
            match cmd.spawn() {
                Ok(child) => return child,
                Err(e) if e.raw_os_error() == Some(ETXTBSY) && tries < 300 => {
                    tries += 1;
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(e) => panic!("spawn {cmd:?}: {e}"),
            }
        }
    }

    /// The ETXTBSY window, made deterministic: while anything holds the
    /// copy open for writing, exec refuses it; the spawn goes through
    /// once the holder lets go.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    fn a_fresh_copy_still_open_for_writing_is_spawned_once_released() {
        let dir = tempfile::tempdir().unwrap();
        let copy = dir.path().join("busy-veles-test");
        std::fs::copy(std::env::current_exe().unwrap(), &copy).unwrap();
        let holder = std::fs::OpenOptions::new().write(true).open(&copy).unwrap();
        let listing = |cmd: &mut std::process::Command| {
            cmd.env_remove("VELES_BINARY")
                .arg("--list")
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
        };
        let mut direct = std::process::Command::new(&copy);
        listing(&mut direct);
        let busy = direct.spawn().expect_err("exec of a file open for writing");
        assert_eq!(busy.raw_os_error(), Some(26), "{busy}");
        let release = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(150));
            drop(holder);
        });
        let mut retried = std::process::Command::new(&copy);
        listing(&mut retried);
        let mut child = spawn_fresh_copy(&mut retried);
        assert!(child.wait().unwrap().success());
        release.join().unwrap();
    }

    /// A development rebuild replaces target/debug/veles while the old
    /// gateway is still running it. The child's executable must still
    /// resolve to the LIVE process image, not the removed pathname.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    fn a_deleted_executable_path_does_not_prevent_spawning() {
        let dir = tempfile::tempdir().unwrap();
        let copy = dir.path().join("deleted-veles-test");
        std::fs::copy(std::env::current_exe().unwrap(), &copy).unwrap();
        let marker = dir.path().join("spawned");
        let mut child = spawn_fresh_copy(
            std::process::Command::new(&copy)
                // VELES_BINARY is process-global in the parallel suite; this
                // regression is specifically about the automatic live-image
                // fallback, so no sibling's override may enter the harness.
                .env_remove("VELES_BINARY")
                .env("VELES_DELETED_EXE_TEST_MARKER", &marker)
                .arg("--exact")
                .arg("delegate::tests::a_deleted_executable_path_does_not_prevent_spawning_child")
                .arg("--ignored")
                .arg("--nocapture")
                .arg("--test-threads=1"),
        );
        std::fs::remove_file(&copy).unwrap();
        assert_eq!(child.wait().unwrap().code(), Some(0));
        assert_eq!(std::fs::read_to_string(marker).unwrap(), "spawned");
    }

    /// A development rebuild atomically replaces target/debug/veles
    /// while the old gateway is still running it. The old process image
    /// remains executable through /proc even when its path is occupied
    /// by a different file, or has no name at all.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    fn a_replaced_executable_path_does_not_prevent_spawning() {
        let dir = tempfile::tempdir().unwrap();
        let copy = dir.path().join("replaced-veles-test");
        std::fs::copy(std::env::current_exe().unwrap(), &copy).unwrap();
        let marker = dir.path().join("spawned-replaced");
        let mut child = spawn_fresh_copy(
            std::process::Command::new(&copy)
                .env_remove("VELES_BINARY")
                .env("VELES_DELETED_EXE_TEST_MARKER", &marker)
                .arg("--exact")
                .arg("delegate::tests::a_deleted_executable_path_does_not_prevent_spawning_child")
                .arg("--ignored")
                .arg("--test-threads=1"),
        );
        let replacement = dir.path().join("replacement");
        std::fs::write(&replacement, b"a new build occupies this path").unwrap();
        std::fs::rename(replacement, &copy).unwrap();
        assert_eq!(child.wait().unwrap().code(), Some(0));
        assert_eq!(std::fs::read_to_string(marker).unwrap(), "spawned");
        assert_ne!(
            std::fs::read(&copy).unwrap(),
            std::fs::read("/proc/self/exe").unwrap()
        );
    }

    /// Subprocess helper for the deleted-path regression. Keep separate
    /// from the parent test so deleting the copied executable cannot
    /// affect the test runner's own image.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    #[ignore]
    fn a_deleted_executable_path_does_not_prevent_spawning_child() {
        let path = veles_binary().unwrap();
        assert_eq!(path, std::path::Path::new("/proc/self/exe"));
        let status = std::process::Command::new(path)
            .arg("--help")
            .status()
            .unwrap();
        assert!(status.success(), "spawning the live image must succeed");
        std::fs::write(
            std::env::var_os("VELES_DELETED_EXE_TEST_MARKER")
                .expect("the parent must request this isolated helper"),
            "spawned",
        )
        .unwrap();
    }

    fn completion(id: u32) -> BackgroundEvent {
        BackgroundEvent {
            child_id: id,
            kind: TaskKind::Monitor,
            goal: "exit 0".into(),
            result: json!({"summary": "condition met"}),
            child_session: None,
            finished_at: std::time::SystemTime::now(),
        }
    }

    /// One completion has two representations of the SAME queue entry:
    /// its durable crash-recovery row and its in-process fast-path copy.
    /// Draining both without reconciling them sends the banner twice to
    /// the model and persists it twice in the transcript. Observed on a
    /// real isolated gateway with a monitor waking an idle desktop turn.
    #[test]
    fn a_durable_completion_and_its_memory_copy_drain_exactly_once() {
        let sid = format!("bgevent-exactly-once-{}", uuid::Uuid::new_v4());
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Mutex::new(
            crate::store::Store::open(&dir.path().join("state.db")).unwrap(),
        ));
        store.lock_ok().create_session(&sid).unwrap();
        push_background_event_to(&sid, completion(41), Some(store.clone()));
        let drained = take_background_events_from(&sid, Some(store.clone()));
        assert_eq!(drained.len(), 1, "one completion must drain once");
        assert_eq!(drained[0].child_id, 41);
        assert!(take_background_events_from(&sid, Some(store.clone())).is_empty());
        assert!(store.lock_ok().queue_items(&sid).unwrap().is_empty());
        let _ = take_background_events(&sid);
    }

    /// A row from a process that has already exited has no memory copy.
    /// It still drains, once, when the next process takes its events.
    #[test]
    fn a_durable_completion_without_a_memory_copy_still_drains_once() {
        let sid = format!("bgevent-recovery-{}", uuid::Uuid::new_v4());
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Mutex::new(
            crate::store::Store::open(&dir.path().join("state.db")).unwrap(),
        ));
        store.lock_ok().create_session(&sid).unwrap();
        let body = event_to_body(&completion(42)).unwrap();
        store
            .lock_ok()
            .queue_push_kind(&sid, &body, "bgevent")
            .unwrap();
        let drained = take_background_events_from(&sid, Some(store.clone()));
        assert_eq!(drained.len(), 1, "the restart-recovery row must survive");
        assert_eq!(drained[0].child_id, 42);
        assert!(take_background_events_from(&sid, Some(store)).is_empty());
    }

    /// `shell wait` consumed the shell's output already. Its completion
    /// must disappear from BOTH docks; a monitor with the same numeric
    /// task id is unrelated work and must remain queued.
    #[test]
    fn discarding_a_shell_completion_clears_both_docks_only_for_that_kind() {
        let sid = format!("bgevent-discard-{}", uuid::Uuid::new_v4());
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Mutex::new(
            crate::store::Store::open(&dir.path().join("state.db")).unwrap(),
        ));
        store.lock_ok().create_session(&sid).unwrap();
        let mut shell = completion(50);
        shell.kind = TaskKind::Shell;
        shell.goal = "long build".into();
        push_background_event_to(&sid, shell, Some(store.clone()));
        push_background_event_to(&sid, completion(50), Some(store.clone()));
        assert!(discard_shell_completion_from(&sid, 50, Some(store.clone())));
        let rest = take_background_events_from(&sid, Some(store));
        assert_eq!(rest.len(), 1);
        assert_eq!(rest[0].kind, TaskKind::Monitor);
        assert_eq!(rest[0].child_id, 50);
    }

    #[test]
    fn background_events_roundtrip_and_drain() {
        // S3: a completion pushed for one session is taken (drained) by
        // that session only, in order; other sessions see nothing.
        push_background_event(
            "sess-a",
            BackgroundEvent {
                child_id: 1,
                kind: TaskKind::Subagent,
                goal: "check the build".into(),
                result: json!({"status": "ok", "summary": "build passed"}),
                child_session: None,
                finished_at: std::time::SystemTime::now(),
            },
        );
        push_background_event(
            "sess-a",
            BackgroundEvent {
                child_id: 2,
                kind: TaskKind::Subagent,
                goal: "lint".into(),
                result: json!({"status": "ok", "summary": "lint clean"}),
                child_session: None,
                finished_at: std::time::SystemTime::now(),
            },
        );
        push_background_event(
            "sess-b",
            BackgroundEvent {
                child_id: 3,
                kind: TaskKind::Subagent,
                goal: "other".into(),
                result: json!({"status": "error", "error": "boom"}),
                child_session: None,
                finished_at: std::time::SystemTime::now(),
            },
        );

        // A sees both, in FIFO order; B untouched.
        let a = take_background_events("sess-a");
        assert_eq!(a.len(), 2);
        assert_eq!(a[0].child_id, 1);
        assert_eq!(a[1].child_id, 2);
        // Draining is destructive: second take is empty.
        assert!(take_background_events("sess-a").is_empty());
        // B still has its event.
        let b = take_background_events("sess-b");
        assert_eq!(b.len(), 1);
        assert_eq!(b[0].child_id, 3);
        // A session with nothing gets an empty vec.
        assert!(take_background_events("sess-none").is_empty());
    }

    /// The idle-wake claim: two wake owners (gateway + desktop) both
    /// subscribe to the same session bus, so one completion event could
    /// start two turns on one session. The claim is the process-wide
    /// one-at-a-time gate — the first waker holds it for the whole
    /// turn, the second stands down — and dropping the claim frees the
    /// next completion to wake the session again (a wake turn that
    /// panics must not leave the session unwakable forever).
    #[test]
    fn the_wake_claim_admits_one_waker_and_releases_on_drop() {
        // Leave no claim behind from an earlier run: the map is
        // process-global and a forgotten guard would make this test's
        // first claim look like a second.
        let _ = wake_claims().lock_ok().remove("wake-claim-sess");
        let first = try_claim_wake("wake-claim-sess").expect("first waker claims");
        assert!(
            try_claim_wake("wake-claim-sess").is_none(),
            "a held claim must refuse the second waker"
        );
        drop(first);
        let again =
            try_claim_wake("wake-claim-sess").expect("a released claim must admit the next waker");
        drop(again);
    }

    #[test]
    fn a_released_wake_claim_rings_for_a_completion_that_arrived_during_the_wake() {
        let sid = format!("wake-claim-pending-{}", uuid::Uuid::new_v4());
        let _ = wake_claims().lock_ok().remove(&sid);
        let mut rx = crate::session_tap::subscribe();
        let claim = try_claim_wake(&sid).expect("first wake claims");
        let mut claim = claim;
        claim.retry_pending_on_drop();
        push_background_event(
            &sid,
            BackgroundEvent {
                child_id: 78,
                kind: TaskKind::Shell,
                goal: "finished during the first wake's final response".into(),
                result: json!({"summary": "second result"}),
                child_session: None,
                finished_at: std::time::SystemTime::now(),
            },
        );
        drop(claim);
        let mut found = false;
        while let Ok(ev) = rx.try_recv() {
            if ev.session_id == sid && ev.kind == "background-wake-pending" {
                found = true;
            }
        }
        assert!(found, "the second completion was stranded by the old claim");
        let retry = try_claim_wake(&sid).expect("the retry can claim afresh");
        drop(retry);
        let _ = take_background_events(&sid);
    }

    #[test]
    fn an_unadmitted_wake_claim_does_not_spin_on_parked_events() {
        let sid = format!("wake-claim-muted-{}", uuid::Uuid::new_v4());
        let _ = wake_claims().lock_ok().remove(&sid);
        let mut rx = crate::session_tap::subscribe();
        let claim = try_claim_wake(&sid).expect("claim before admission");
        push_background_event(
            &sid,
            BackgroundEvent {
                child_id: 79,
                kind: TaskKind::Shell,
                goal: "a deliberately muted completion".into(),
                result: json!({"summary": "wait for a real turn"}),
                child_session: None,
                finished_at: std::time::SystemTime::now(),
            },
        );
        drop(claim);
        while let Ok(ev) = rx.try_recv() {
            assert!(
                !(ev.session_id == sid && ev.kind == "background-wake-pending"),
                "an unadmitted wake started a retry loop: {ev:?}"
            );
        }
        let _ = take_background_events(&sid);
    }

    /// Stage 3, the heart of "children are real sessions": provisioning
    /// mints a titled, parent-linked child row BEFORE the child process
    /// exists, so the session list can show it and the user can attach.
    /// A `/btw` fork also copies the parent transcript (the question is
    /// about THIS conversation); a `delegate_task` child does NOT (the
    /// contract is context-via-argument). Both branches assert against
    /// the same scratch store the production path opens via
    /// `veles_home()`, pointed at a tempdir by the thread-scoped
    /// `DirOverride` guard.
    #[test]
    fn provisioning_makes_a_titled_forked_child_session() {
        let dir = tempfile::tempdir().unwrap();
        let _dirs = crate::config::set_dirs(Some(crate::config::DirOverride::forced(dir.path())));
        // Seed the parent with a transcript through the SAME store the
        // provisioner opens (veles_home()/state.db).
        let store = crate::store::Store::open(&crate::config::veles_home().join("state.db"))
            .expect("scratch store");
        store.create_session("parent-sess").unwrap();
        store
            .append_message(
                "parent-sess",
                &crate::providers::ChatMessage::user("earlier talk"),
            )
            .unwrap();
        store.set_title("parent-sess", "the parent").unwrap();
        drop(store);

        // FORK (the /btw path): parent link + title + copied history.
        let forked = provision_child_session("parent-sess", "what did we decide?", true)
            .expect("provisioned a child");
        let store = crate::store::Store::open(&crate::config::veles_home().join("state.db"))
            .expect("scratch store");
        assert_eq!(
            store.session_parent(&forked).unwrap().as_deref(),
            Some("parent-sess"),
            "the forked child records its parent"
        );
        let title = store.title(&forked).unwrap().unwrap_or_default();
        assert!(
            title.starts_with("subagent:"),
            "the child is titled for the session list: {title}"
        );
        let hist = store.load_history(&forked).unwrap();
        assert!(
            hist.iter().any(|m| m.content == "earlier talk"),
            "a fork inherits the parent transcript so the child can answer about it"
        );
        drop(store);

        // LINK ONLY (the delegate_task path): parent link + title, but
        // NO copied history — the child starts clean and is told
        // everything through its prompt.
        let linked = provision_child_session("parent-sess", "build the thing", false)
            .expect("provisioned a child");
        let store = crate::store::Store::open(&crate::config::veles_home().join("state.db"))
            .expect("scratch store");
        assert_eq!(
            store.session_parent(&linked).unwrap().as_deref(),
            Some("parent-sess"),
            "a delegate child is still linked to its parent"
        );
        let hist2 = store.load_history(&linked).unwrap();
        assert!(
            !hist2.iter().any(|m| m.content == "earlier talk"),
            "a delegate child does NOT inherit the transcript: context-via-argument"
        );
        drop(store);
    }

    #[test]
    fn the_wake_peek_is_nondestructive() {
        // The waker stands down silently when there is nothing to run
        // — but only AFTER admitting; a peek that eats the events
        // would starve the turn that actually gets to drain.
        assert!(!has_background_events("wake-peek-none"));
        push_background_event(
            "wake-peek-sess",
            BackgroundEvent {
                child_id: 7,
                kind: TaskKind::Shell,
                goal: "x".into(),
                result: json!({"summary": "x"}),
                child_session: None,
                finished_at: std::time::SystemTime::now(),
            },
        );
        assert!(has_background_events("wake-peek-sess"));
        // The peek did not consume: the events are still there.
        assert_eq!(take_background_events("wake-peek-sess").len(), 1);
    }

    /// `agent:` is a top-level property beside `tasks:` in this tool's
    /// own schema, so `delegate_task {agent: "x", tasks: [...]}` is a
    /// legal call. Single mode resolved the preset and REFUSED a name
    /// that does not exist; background mode was fixed to resolve it too
    /// (its comment records that it "used to call bare run_child,
    /// silently dropping the agent preset ... only single mode honoured
    /// them") but still turned an unknown name into a silent None.
    /// Batch mode was the third case and had neither: it never read
    /// `agent` at all and passed None/None/None to every child, so a
    /// whole parallel batch ran on the default route with no profile
    /// body — and a TYPO'd name spawned children instead of saying so.
    ///
    /// The refusal must arrive BEFORE anything is spawned, which is why
    /// this test needs no binary at all.
    ///
    /// scratch_home(), not lock(): it pins VELES_HOME and restores the
    /// cwd, so neither the real state.db nor the process's working
    /// directory is touched. Sync, so the env guard is never held
    /// across an await (clippy::await_holding_lock).
    #[test]
    fn a_batch_refuses_an_unknown_agent_like_every_other_mode() {
        let (_home, _env) = crate::testenv::scratch_home();
        let t = DelegateTaskTool {
            session_id: "batch-unknown-agent".into(),
            hooks: None,
        };
        let rt = tokio::runtime::Runtime::new().unwrap();
        let out = rt.block_on(t.call(json!({
            "agent": "no-such-reviewer",
            "tasks": [{"goal": "one"}, {"goal": "two"}]
        })));
        assert!(
            out.contains("no-such-reviewer") && out.contains("/agents"),
            "the batch must refuse by name and point at the listing, got: {out}"
        );
        assert!(
            !out.contains("\"batch\""),
            "and must not have run a batch at all: {out}"
        );
    }

    /// The other direction: a KNOWN preset must reach EVERY child of the
    /// batch — its profile body as context, its frontmatter as the
    /// child's route. Observed at the spawn: VELES_BINARY points at a
    /// script that records its own argv, so this asserts on what was
    /// really handed to the child processes rather than on an internal.
    #[cfg(unix)]
    #[test]
    fn a_batch_applies_the_agent_presets_profile_and_routing() {
        let (home, _env) = crate::testenv::scratch_home();
        // Under VELES_HOME/agents, not ./.veles/agents: agents::roots()
        // reads both, and the home one needs no chdir — which is the
        // process-global whose restore this suite has been bitten by.
        std::fs::create_dir_all(home.path().join("agents")).unwrap();
        std::fs::write(
            home.path().join("agents/reviewer.md"),
            "---\nname: reviewer\ndescription: Reviews\nmodel: preset-model-9\n---\n\nYOU ARE THE REVIEWER: check layering first.\n",
        )
        .unwrap();

        // A "veles" that records what it was asked to do and exits 0.
        let log = home.path().join("argv.log");
        let fake = home.path().join("fake-veles");
        std::fs::write(
            &fake,
            format!(
                "#!/bin/sh\nfor a in \"$@\"; do printf '%s\\n' \"$a\"; done >> {}\necho done\n",
                log.display()
            ),
        )
        .unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        std::env::set_var("VELES_BINARY", &fake);

        let t = DelegateTaskTool {
            session_id: "batch-preset".into(),
            hooks: None,
        };
        let rt = tokio::runtime::Runtime::new().unwrap();
        let out = rt.block_on(t.call(json!({
            "agent": "reviewer",
            "tasks": [{"goal": "review the parser"}, {"goal": "review the store"}]
        })));
        std::env::remove_var("VELES_BINARY");
        assert!(out.contains("\"batch\""), "the batch ran: {out}");

        let argv = std::fs::read_to_string(&log).unwrap_or_default();
        assert_eq!(
            argv.matches("YOU ARE THE REVIEWER").count(),
            2,
            "BOTH children carry the preset's profile body, not just the first: {argv}"
        );
        assert_eq!(
            argv.matches("preset-model-9").count(),
            2,
            "and both carry its routing: {argv}"
        );
        assert!(
            argv.contains("review the parser") && argv.contains("review the store"),
            "each child still gets its OWN goal: {argv}"
        );
    }

    /// A batch runs its children IN PARALLEL. B4 wrapped the blocking
    /// child runner in a bare `async` block and awaited the futures one
    /// by one, so three children ran in series — each also pinning a
    /// runtime worker for up to 900 s.
    ///
    /// Asserted as OVERLAP, not as a wall-clock total: each fake child
    /// records when it started and ended, and every start must come
    /// before the first end — true of a parallel batch however slow the
    /// machine, false of a serial one however fast. The first version
    /// required three 1 s children to finish within 2.5 s, and the loaded
    /// nix sandbox took 2.57 s for a batch that did run in parallel.
    #[cfg(unix)]
    #[test]
    fn a_batch_runs_its_children_in_parallel() {
        let (home, _env) = crate::testenv::scratch_home();
        let fake = home.path().join("fake-veles");
        let spans = home.path().join("spans");
        std::fs::write(
            &fake,
            format!(
                "#!/bin/sh\ns=$(date +%s%N)\nsleep 2\necho \"$s $(date +%s%N)\" >> '{}'\necho done\n",
                spans.display()
            ),
        )
        .unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        std::env::set_var("VELES_BINARY", &fake);
        let t = DelegateTaskTool {
            session_id: "batch-parallel".into(),
            hooks: None,
        };
        let rt = tokio::runtime::Runtime::new().unwrap();
        let out = rt.block_on(t.call(json!({
            "tasks": [{"goal": "one"}, {"goal": "two"}, {"goal": "three"}]
        })));
        std::env::remove_var("VELES_BINARY");
        assert_eq!(
            out.matches("\"status\":\"ok\"").count(),
            3,
            "all three ran: {out}"
        );
        let spans: Vec<(u128, u128)> = std::fs::read_to_string(&spans)
            .expect("each child records its span")
            .lines()
            .map(|l| {
                let (a, b) = l.split_once(' ').expect("start end");
                (a.parse().unwrap(), b.parse().unwrap())
            })
            .collect();
        assert_eq!(spans.len(), 3, "{spans:?}");
        let last_start = spans.iter().map(|s| s.0).max().unwrap();
        let first_end = spans.iter().map(|s| s.1).min().unwrap();
        assert!(
            last_start < first_end,
            "a child started after another had finished — they ran one after another: {spans:?}"
        );
    }

    /// `raise` is asked for one named node and for the caller's own
    /// level. Anything else is refused before a ticket is asked for.
    #[test]
    fn raise_names_one_node_and_asks_for_the_callers_own_level() {
        use crate::acl::{Principal, Role};
        use crate::placement::BackendSpec;
        let node = BackendSpec::Node("vps".into());
        let who = |role| Principal::known("irc:orla", role);
        // An owner surface (a session with no principal), then callers
        // by name.
        assert_eq!(raise_grant(Some(&node), None), Ok(Role::Owner));
        assert_eq!(
            raise_grant(Some(&node), Some(&who(Role::Owner))),
            Ok(Role::Owner)
        );
        assert_eq!(
            raise_grant(Some(&node), Some(&who(Role::Admin))),
            Ok(Role::Admin)
        );
        assert_eq!(
            raise_grant(Some(&node), Some(&who(Role::Trusted))),
            Ok(Role::Trusted)
        );
        // At the user level and below there is nothing to raise to.
        for role in [Role::User, Role::Guest] {
            let e = raise_grant(Some(&node), Some(&who(role))).unwrap_err();
            assert!(e.contains("already runs"), "{e}");
            assert!(e.contains(role.as_str()), "{e}");
        }
        // A ticket names one node.
        for spec in [
            None,
            Some(BackendSpec::Any),
            Some(BackendSpec::Gpu),
            Some(BackendSpec::Local),
        ] {
            let e = raise_grant(spec.as_ref(), None).unwrap_err();
            assert!(e.contains("names one node"), "{spec:?}: {e}");
        }
    }

    /// The call refuses a `raise` it could not ask for before it places
    /// or asks anything.
    #[tokio::test]
    async fn a_raise_that_cannot_be_asked_for_is_refused_at_the_call() {
        let (_home, _env) = crate::testenv::scratch_home();
        let t = DelegateTaskTool {
            session_id: format!("raise-refused-{}", std::process::id()),
            hooks: None,
        };
        let out = t.call(json!({"goal": "g", "raise": true})).await;
        assert!(
            out.starts_with("error:") && out.contains("names one node"),
            "{out}"
        );
        let out = t
            .call(json!({"goal": "g", "backend": "any", "raise": true}))
            .await;
        assert!(out.contains("names one node"), "{out}");
        let out = t
            .call(json!({"tasks": [{"goal": "g"}], "backend": "vps", "raise": true}))
            .await;
        assert!(out.contains("not a 'tasks' batch"), "{out}");
    }

    /// `raise`, the asking side: the request goes to whoever is attached
    /// to the session, names this node, the target, the goal, the
    /// context and the caller's level, and the ticket that comes back is
    /// one the TARGET's own check accepts for that delegation. A decline
    /// places nothing and says so.
    #[tokio::test]
    async fn a_raised_delegation_asks_the_session_and_carries_what_was_signed() {
        use crate::ticket::{SignerKey, TicketRequest};
        struct Signer(Arc<SignerKey>, bool, Arc<Mutex<Vec<TicketRequest>>>);
        #[async_trait::async_trait]
        impl crate::ask::Asker for Signer {
            async fn ask(&self, r: crate::ask::AskRequest) -> crate::ask::AskAnswer {
                assert_eq!(r.kind, crate::ask::AskKind::Ticket);
                let detail = r.detail.clone().unwrap_or_default();
                let req = TicketRequest::decode(&detail).expect("the detail ends in the request");
                assert!(
                    detail.contains("check the disk") && detail.contains("host only"),
                    "the signer reads the goal and the context: {detail}"
                );
                self.2.lock().unwrap().push(req.clone());
                if self.1 {
                    crate::ask::AskAnswer::text(&self.0.sign(&req).unwrap())
                } else {
                    crate::ask::AskAnswer::choice(crate::ask::CHOICE_TICKET_DECLINE)
                }
            }
        }
        let (_home, _env) = crate::testenv::scratch_home();
        std::fs::write(
            crate::config::config_dir().join("node.toml"),
            "id = \"placer0001\"\nname = \"placer\"\n",
        )
        .unwrap();
        let (key, _) = SignerKey::test_key(0);
        let key = Arc::new(key);
        let seen = Arc::new(Mutex::new(Vec::new()));
        let node = crate::placement::BackendSpec::Node("vps".into());
        let raise = |sess: &str, sign: bool| {
            let t = DelegateTaskTool {
                session_id: sess.to_string(),
                hooks: None,
            };
            // The registry holds the asker weakly (a surface owns its own):
            // this one has to live until the ask is answered.
            let asker: Arc<dyn crate::ask::Asker> =
                Arc::new(Signer(key.clone(), sign, seen.clone()));
            let id = crate::ask::attach_session_asker(sess, asker.clone());
            let node = node.clone();
            async move {
                let out = t
                    .raise_ticket(
                        "check the disk",
                        "host only",
                        "target0002",
                        "vps",
                        Some(&node),
                    )
                    .await;
                crate::ask::detach_session_asker(&t.session_id, id);
                drop(asker);
                out
            }
        };

        // An owner surface: signed.
        let sess = format!("raise-signed-{}", std::process::id());
        let ticket = raise(&sess, true).await.expect("a ticket");
        let req = seen.lock().unwrap().pop().expect("the session was asked");
        assert_eq!(req.origin, "placer0001");
        assert_eq!(req.target, "target0002");
        assert_eq!(req.tool, "delegate_task");
        assert_eq!(req.grant, "owner");
        assert_eq!(
            req.args,
            json!({"goal": "check the disk", "context": "host only"})
        );
        // The target's own check, with this signer trusted there.
        let mut cfg = crate::config::VelesConfig::default();
        cfg.cluster.ticket_signers.insert(
            "device".into(),
            crate::config::TicketSignerEntry {
                key: key.public_config(),
            },
        );
        let store = crate::store::Store::open(&_home.path().join("target.db")).unwrap();
        let placer = crate::remotetool::Caller {
            node: Some("placer0001"),
            name: "placer",
        };
        let now = chrono::Utc::now().timestamp();
        assert_eq!(
            crate::remotetool::delegate_principal(
                &store,
                &cfg,
                "target0002",
                &placer,
                None,
                Some(&ticket),
                "check the disk",
                "host only",
                now,
            )
            .unwrap(),
            None,
            "the target runs the child at the owner surface"
        );

        // Declined: no ticket, nothing placed, and the text says so.
        let sess = format!("raise-declined-{}", std::process::id());
        let e = raise(&sess, false).await.unwrap_err();
        assert!(e.contains("no ticket for this delegation to vps"), "{e}");
        assert!(e.contains("Nothing was placed"), "{e}");
        assert!(e.contains("it was declined in this session"), "{e}");
        assert!(!e.contains("nobody"), "somebody was asked: {e}");

        // The grant is the caller's own level: a trusted caller's
        // request asks for `trusted`.
        let sess = format!("raise-trusted-{}", std::process::id());
        crate::acl::set_session_principal(
            &sess,
            crate::acl::Principal::known("irc:milo", crate::acl::Role::Trusted),
        );
        raise(&sess, true).await.expect("a ticket");
        assert_eq!(seen.lock().unwrap().pop().expect("asked").grant, "trusted");

        // A caller at the user level is not asked at all.
        let sess = format!("raise-user-{}", std::process::id());
        crate::acl::set_session_principal(
            &sess,
            crate::acl::Principal::known("irc:ash", crate::acl::Role::User),
        );
        let before = seen.lock().unwrap().len();
        let e = raise(&sess, true).await.unwrap_err();
        assert!(e.contains("already runs"), "{e}");
        assert_eq!(seen.lock().unwrap().len(), before, "nobody was asked");
    }

    /// The ask a remote child starts from carries the CALLER's principal
    /// — the placing session's, serialized like a local child's env —
    /// and none for an owner session.
    #[test]
    fn a_remote_ask_carries_the_callers_principal() {
        let _g = crate::testenv::lock();
        let sess = format!("remote-ask-principal-{}", std::process::id());
        crate::acl::set_session_principal(
            &sess,
            crate::acl::Principal {
                id: Some("irc:someone".into()),
                subject: "user:someone".into(),
                role: crate::acl::Role::Trusted,
                caps: crate::acl::Role::Trusted.default_caps(),
                rule_context_limit: None,
                mask: None,
                via: Some("test".into()),
                ticket_role: None,
            },
        );
        let t = DelegateTaskTool {
            session_id: sess,
            hooks: None,
        };
        let ask = t.remote_ask("g", "", None, None, None, None, None);
        assert_eq!(ask.ticket, None, "no ticket unless the call carried one");
        assert_eq!(
            t.remote_ask(
                "g",
                "",
                None,
                None,
                None,
                Some("veles-ticket:2.x".into()),
                None
            )
            .ticket
            .as_deref(),
            Some("veles-ticket:2.x"),
            "a signed ticket travels with the ask"
        );
        // ASK-2: the placing session travels, so the peer can parent its
        // child row to it.
        assert_eq!(ask.parent_session.as_deref(), Some(t.session_id.as_str()));
        let carried = ask.principal.expect("a Trusted caller's principal travels");
        let back: crate::acl::Principal = serde_json::from_str(&carried).unwrap();
        assert_eq!(back.subject, "user:someone");
        assert_eq!(back.role, crate::acl::Role::Trusted);

        let owner = DelegateTaskTool {
            session_id: "remote-ask-owner-no-principal".into(),
            hooks: None,
        };
        assert!(owner
            .remote_ask("g", "", None, None, None, None, None)
            .principal
            .is_none());
    }

    /// ASK-2: a child run for a peer names its placing session in its
    /// parent column; the placer reads it back. Malformed or missing
    /// input keeps the old pseudo-session.
    #[test]
    fn a_remote_childs_parent_names_the_placing_session() {
        let col = remote_parent("495908ea-37cd", Some("20261110_120000_aaaa11"));
        assert_eq!(col, "a2a-remote/495908ea-37cd/20261110_120000_aaaa11");
        assert_eq!(placed_parent(&col), Some("20261110_120000_aaaa11"));
        assert_eq!(remote_parent("495908ea-37cd", None), REMOTE_PARENT);
        assert_eq!(remote_parent("bad/node", Some("s")), REMOTE_PARENT);
        assert_eq!(remote_parent("n1", Some("a/b")), REMOTE_PARENT);
        assert_eq!(placed_parent(REMOTE_PARENT), None);
        assert_eq!(placed_parent("20261110_120000_aaaa11"), None);
    }

    #[test]
    fn veles_binary_override() {
        let _g = crate::testenv::lock();
        std::env::set_var("VELES_BINARY", "/nonexistent/veles");
        assert_eq!(veles_binary().unwrap(), PathBuf::from("/nonexistent/veles"));
        std::env::remove_var("VELES_BINARY");
    }

    #[cfg(unix)]
    #[test]
    fn a_delegate_child_carries_the_callers_principal_not_the_owner_surface() {
        // The hole this pins: `veles chat` with no principal IS the
        // owner surface, so a delegate child used to inherit owner
        // rights from a trusted+ gate. The parent now serializes the
        // CALLER's principal into the child's environment (and the chat
        // boot path re-binds it). This runs the REAL spawn path against
        // a fake veles binary that echoes the env it was handed — if
        // the env line disappears, the child is an owner again and this
        // test is the one that says so.
        let _g = crate::testenv::lock();
        let dir = std::env::temp_dir().join(format!(
            "veles-delegate-principal-{}-{:x}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("veles");
        std::fs::write(
            &script,
            "#!/bin/sh\nprintf 'PRINCIPAL=[%s]\\n' \"$VELES_SESSION_PRINCIPAL\"\n",
        )
        .unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perm = std::fs::metadata(&script).unwrap().permissions();
            perm.set_mode(0o755);
            std::fs::set_permissions(&script, perm).unwrap();
        }
        std::env::set_var("VELES_BINARY", &script);

        let sess = format!("delegate-principal-{}", std::process::id());
        crate::acl::set_session_principal(
            &sess,
            crate::acl::Principal {
                id: Some("irc:someone".into()),
                subject: "user:someone".into(),
                role: crate::acl::Role::Trusted,
                caps: crate::acl::Role::Trusted.default_caps(),
                rule_context_limit: None,
                mask: Some("someone!u@h".into()),
                via: Some("test".into()),
                ticket_role: None,
            },
        );

        let v = run_child_routed(
            "echo the env",
            "",
            None,
            None,
            None,
            &sess,
            None,
            None,
            None,
            None,
        );
        let s = v.to_string();
        assert!(
            s.contains("PRINCIPAL=[{"),
            "child did not receive the principal env: {s}"
        );
        // The summary is embedded (and quote-escaped) inside the result
        // Value, so assert on the subject itself, not on the JSON shape.
        assert!(
            s.contains("user:someone"),
            "env did not carry the caller's subject: {s}"
        );

        // And the negative space: a parent with NO principal (an owner
        // CLI turn) sets no var — the child stays the owner's own
        // surface, which is correct because the caller was the owner.
        let v2 = run_child("echo again", "", None);
        let s2 = v2.to_string();
        assert!(
            s2.contains("PRINCIPAL=[]"),
            "a parent without a principal must not mint one: {s2}"
        );

        std::env::remove_var("VELES_BINARY");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A spawn that FAILS must not leave a titled subagent session
    /// behind.
    ///
    /// `provision_child_session` mints the row before the process
    /// exists, deliberately — /subagents has to be able to offer
    /// "attach" the moment the task exists. When the spawn then dies
    /// the row stays, and on 2026-09-18 three of them were sitting in
    /// the user's session list, one per delegate_task call that died in
    /// clap: titled `subagent: …`, parent-linked, zero messages,
    /// created_at == updated_at.
    ///
    /// The NEGATIVE half is the one that matters: a child that ran and
    /// then failed keeps its transcript. Reaping by "the spawn failed"
    /// rather than by "the session is empty" would delete real work.
    #[cfg(unix)]
    #[test]
    fn a_child_that_never_started_leaves_no_empty_session_behind() {
        // NO `testenv::lock()` here: `scratch_home` takes the same
        // non-reentrant mutex through `guard()`, so holding it first
        // deadlocks the test. The EnvGuard it returns IS the lock.
        let (home, _env) = crate::testenv::scratch_home();

        // A "veles" that exits 2 writing nothing — what a clap usage
        // error looks like from the parent's side.
        let fake = home.path().join("fake-veles");
        std::fs::write(&fake, "#!/bin/sh\nexit 2\n").unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        std::env::set_var("VELES_BINARY", &fake);

        let db = crate::config::veles_home().join("state.db");
        let store = crate::store::Store::open(&db).expect("scratch store");
        store.create_session("reap-parent").unwrap();
        drop(store);

        // (1) EMPTY child, failed spawn → the row goes.
        let empty = provision_child_session("reap-parent", "do a thing", false)
            .expect("provisioned a child");
        let v = run_child_routed(
            "do a thing",
            "",
            None,
            None,
            None,
            "reap-parent",
            Some(&empty),
            None,
            None,
            None,
        );
        assert_eq!(v["status"], "error", "the spawn failed: {v}");
        let store = crate::store::Store::open(&db).expect("scratch store");
        assert!(
            !store.session_exists(&empty).unwrap(),
            "an empty child session left behind by a failed spawn is debris"
        );

        // (2) A child that SPOKE and then failed keeps its transcript.
        let spoke = provision_child_session("reap-parent", "do another thing", false)
            .expect("provisioned a child");
        store
            .append_message(&spoke, &crate::providers::ChatMessage::user("it ran"))
            .unwrap();
        drop(store);
        let v = run_child_routed(
            "do another thing",
            "",
            None,
            None,
            None,
            "reap-parent",
            Some(&spoke),
            None,
            None,
            None,
        );
        assert_eq!(v["status"], "error", "this spawn failed too: {v}");
        let store = crate::store::Store::open(&db).expect("scratch store");
        assert!(
            store.session_exists(&spoke).unwrap(),
            "a child that ran and THEN failed keeps its session — the \
             transcript is the whole reason the session is minted early"
        );
        drop(store);

        std::env::remove_var("VELES_BINARY");
    }

    /// A delegate child takes the DEFAULT route; a /btw child takes the
    /// parent's. Both halves in one test, because a pin that only
    /// checks the negative is satisfied by a child that gets no route
    /// at all.
    ///
    /// USER 2026-09-18: "for delegates it should use the default text
    /// model from /defaults, unless explicitly overridden" … "/btw
    /// should inherit both session and model/provider". The motivation
    /// is concrete: deepseek's RPM limit blows up with more than about
    /// two concurrent sessions, so a batch of children inheriting a
    /// rate-limited parent is three dead children.
    ///
    /// Observed at the SPAWN — VELES_BINARY points at a script that
    /// records its own argv — so this asserts on what the child
    /// process was really handed.
    #[cfg(unix)]
    #[test]
    fn a_delegate_takes_the_default_route_and_btw_takes_the_parents() {
        // No testenv::lock(): scratch_home takes the same mutex.
        let (home, _env) = crate::testenv::scratch_home();
        let log = home.path().join("argv.log");
        let fake = home.path().join("fake-veles");
        std::fs::write(
            &fake,
            format!(
                "#!/bin/sh\nfor a in \"$@\"; do printf '%s\\n' \"$a\"; done >> {}\necho done\n",
                log.display()
            ),
        )
        .unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        std::env::set_var("VELES_BINARY", &fake);

        // A parent pinned OFF the default with /model.
        let db = crate::config::veles_home().join("state.db");
        let store = crate::store::Store::open(&db).expect("scratch store");
        store.create_session("route-parent").unwrap();
        store
            .override_replace(
                "route-parent",
                Some("parent-prov"),
                Some("parent-model-7"),
                Some("high"),
            )
            .unwrap();
        drop(store);

        // The route resolver reads exactly that row.
        let ov = parent_route("route-parent");
        assert_eq!(ov.model.as_deref(), Some("parent-model-7"));
        assert_eq!(ov.provider.as_deref(), Some("parent-prov"));
        assert_eq!(ov.reasoning.as_deref(), Some("high"));
        // …and a session with no row is not pinned to anything, which
        // is what "fall through to [model] default" has to look like.
        assert!(parent_route("no-such-session").model.is_none());

        // (1) DELEGATE: the parent's route must not reach the child.
        let t = DelegateTaskTool {
            session_id: "route-parent".into(),
            hooks: None,
        };
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _ = rt.block_on(t.call(json!({"goal": "audit the loader"})));
        let argv = std::fs::read_to_string(&log).unwrap_or_default();
        assert!(
            !argv.contains("parent-model-7") && !argv.contains("parent-prov"),
            "a delegate child inherited the parent's route: {argv}"
        );
        assert!(
            argv.contains("audit the loader"),
            "…and it did run, so the assertion above is about the route \
             and not about a child that never spawned: {argv}"
        );

        // (2) EXPLICIT override: "unless explicitly overridden".
        std::fs::write(&log, "").unwrap();
        let _ = rt.block_on(t.call(json!({
            "goal": "audit the store",
            "model": "asked-for-9",
            "provider": "asked-for-prov",
            "reasoning": "low",
        })));
        let argv = std::fs::read_to_string(&log).unwrap_or_default();
        assert!(
            argv.contains("asked-for-9") && argv.contains("asked-for-prov") && argv.contains("low"),
            "an explicit per-child route must reach the child: {argv}"
        );

        // (3) /btw: the parent's route, both halves of it.
        std::fs::write(&log, "").unwrap();
        let _ = spawn_background_child("what did we decide?", "route-parent");
        // The child is detached on the bg runtime; the fake exits at
        // once, so a bounded poll is enough and cannot wedge the gate.
        let mut argv = String::new();
        for _ in 0..200 {
            argv = std::fs::read_to_string(&log).unwrap_or_default();
            if argv.contains("-Q") {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(
            argv.contains("parent-model-7") && argv.contains("parent-prov"),
            "a /btw child must run on the session it forked off: {argv}"
        );

        std::env::remove_var("VELES_BINARY");
    }

    /// The description is the only thing the model reads before
    /// choosing a route, and it said the opposite of the code: "per-
    /// child model routing is not exposed here". It was not exposed,
    /// and the sentence stayed true by the tool being less useful than
    /// it should be; now it is exposed and the sentence would be a
    /// lie. A description that describes the opposite of the code is a
    /// defect, and the only thing that can hold it is a test.
    #[test]
    fn the_description_says_which_route_a_child_takes() {
        let d = DelegateTaskTool {
            session_id: "s".into(),
            hooks: None,
        };
        let text = crate::tools::Tool::description(&d);
        assert!(
            !text.contains("is not exposed here"),
            "the description still refuses a knob the schema now has: {text}"
        );
        assert!(
            text.contains("/defaults"),
            "it must name where a child's default route comes from: {text}"
        );
        let schema = crate::tools::Tool::schema(&d);
        for k in ["model", "provider", "reasoning"] {
            assert!(
                schema["properties"][k].is_object(),
                "the description promises '{k}' — the schema must offer it"
            );
        }
    }

    /// A child's events go to a bus inside the CHILD's process, which
    /// has no subscribers — so a window attached to a running child
    /// gets the store replay and then silence (USER 2026-09-18, "it
    /// stopped streaming and looked hung"). The child only learns
    /// where to send them from the environment the parent hands it.
    ///
    /// Asserted against the ENV the spawn really set, via a fake that
    /// records it — the same shape as the argv tests, and for the same
    /// reason: a builder pinned by reading itself proves nothing.
    #[cfg(unix)]
    #[test]
    fn a_spawned_child_is_told_where_to_relay_its_events() {
        // No testenv::lock(): scratch_home takes the same mutex.
        let (home, _env) = crate::testenv::scratch_home();
        let log = home.path().join("env.log");
        let fake = home.path().join("fake-veles");
        std::fs::write(
            &fake,
            format!(
                "#!/bin/sh\nprintf 'RELAY=%s\\n' \"$VELES_RELAY_TO\" >> {}\n\
                 printf 'DEPTH=%s\\n' \"$VELES_CHILD_DEPTH\" >> {}\necho done\n",
                log.display(),
                log.display()
            ),
        )
        .unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        std::env::set_var("VELES_BINARY", &fake);
        // Deliberately NOT set here. `Command` inherits this process's
        // environment, so a test that exports it would pass whether or
        // not the spawn set anything — which is exactly what the first
        // version of this test did, and it survived deleting the code
        // it was meant to pin. The parent has to COMPUTE the target.
        std::env::remove_var(crate::relay::RELAY_ENV);

        let _ = run_child_routed(
            "goal",
            "",
            None,
            None,
            None,
            "relay-parent",
            None,
            None,
            None,
            None,
        );

        std::env::remove_var("VELES_BINARY");
        let recorded = std::fs::read_to_string(&log).unwrap_or_default();
        let port = crate::config::desktop_port(&crate::config::live());
        assert!(
            recorded.contains(&format!("RELAY=http://127.0.0.1:{port}")),
            "the child must be told where to post its events, at the port \
             the gateway actually binds: {recorded:?}"
        );
        assert!(
            recorded.contains("DEPTH=1"),
            "…without disturbing the depth guard it already carried: {recorded:?}"
        );
    }

    // ── B4: the delegate_task `backend` argument ───────────────────

    /// The tool must be constructed against a live registry: scratch
    /// home, an identity, and a peer node row with NO heartbeat-fresh
    /// problems. Returns (home-tempdir, env-guard, tool) — the CALLER
    /// must hold the tempdir: `scratch_home`'s guard pins the
    /// directory OVERRIDE, and letting the TempDir drop here deletes
    /// the very tree the guard still points at (state.db and node.toml
    /// included), which made every resolve below read an empty
    /// registry. The registry node has no `[a2a_agents]` entry unless
    /// the test writes one, which is how the honest-error arms are
    /// reached.
    fn backend_tool(
        peer_name: &str,
        peer_id: &str,
    ) -> (
        tempfile::TempDir,
        crate::testenv::EnvGuard,
        DelegateTaskTool,
    ) {
        let (home, env) = crate::testenv::scratch_home();
        // This node's identity, so `local`/`any` can compare against it.
        std::fs::write(
            home.path().join("node.toml"),
            "id = \"self-0001\"\nname = \"laptop\"\n",
        )
        .unwrap();
        let store =
            crate::store::Store::open(&crate::config::veles_home().join("state.db")).unwrap();
        store
            .node_register(
                "self-0001",
                "laptop",
                "h",
                "0",
                "always-on",
                None,
                None,
                None,
                None,
            )
            .unwrap();
        store
            .node_register(
                peer_id,
                peer_name,
                "h",
                "0",
                "always-on",
                None,
                None,
                None,
                None,
            )
            .unwrap();
        // A fresh heartbeat so the peer is not stale.
        store.node_heartbeat(peer_id, Some(5)).unwrap();
        drop(store);
        let t = DelegateTaskTool {
            session_id: "backend-parent".into(),
            hooks: None,
        };
        (home, env, t)
    }

    /// A named backend that resolves to a live node with no dialing
    /// route ([a2a_agents] entry) is an HONEST ERROR, never a silent
    /// local run: asking for a node is a placement constraint, and
    /// quietly doing the work here is the failure the constraint
    /// exists to prevent.
    #[tokio::test]
    async fn a_named_backend_with_no_route_is_an_honest_error() {
        let (_home, _env, t) = backend_tool("vps", "peer-0002");
        let out = t
            .call(json!({"goal": "do the work", "backend": "vps"}))
            .await;
        assert!(
            out.contains("a2a_agents") && out.starts_with("error:"),
            "names the missing route and does not run locally: {out}"
        );
        // It did NOT fall through to a local spawn (no VELES_BINARY
        // set, so a local attempt would be a different error).
        assert!(!out.contains("ran locally"), "{out}");
    }

    /// `needs` reaches placement (PLAN-phone-userland.md T2): a named
    /// node that does not advertise a needed program is an error naming
    /// it, `needs` alone means `any` (and nobody here advertises
    /// anything, so it says so), and a malformed `needs` is refused —
    /// never a child spawned somewhere that cannot do the work.
    #[tokio::test]
    async fn delegate_needs_reach_placement() {
        let (_home, _env, t) = backend_tool("vps", "peer-0002");
        let out = t
            .call(json!({"goal": "g", "backend": "vps", "needs": ["podman"]}))
            .await;
        assert!(
            out.starts_with("error:") && out.contains("does not have podman"),
            "{out}"
        );
        let out = t.call(json!({"goal": "g", "needs": ["podman"]})).await;
        assert!(
            out.starts_with("error:") && out.contains("needs = [podman]"),
            "{out}"
        );
        let out = t.call(json!({"goal": "g", "needs": "podman"})).await;
        assert!(out.starts_with("error: 'needs'"), "{out}");
    }

    /// An unknown backend name is an error, not a default — a typo'd
    /// `vps2` must not quietly mean "any".
    #[tokio::test]
    async fn an_unknown_backend_is_an_error_not_a_default() {
        let (_home, _env, t) = backend_tool("vps", "peer-0002");
        let out = t
            .call(json!({"goal": "do the work", "backend": "vps2"}))
            .await;
        assert!(
            out.starts_with("error:") && out.contains("no such node"),
            "{out}"
        );
    }

    /// A preset and an explicit backend are mutually exclusive: a
    /// preset runs with the parent's placement by definition, so
    /// combining them is refused rather than one silently winning.
    #[tokio::test]
    async fn an_agent_preset_and_a_backend_are_refused_together() {
        let (_home, _env, t) = backend_tool("vps", "peer-0002");
        let out = t
            .call(json!({"goal": "g", "agent": "reviewer", "backend": "vps"}))
            .await;
        assert!(
            out.starts_with("error:") && out.contains("placement"),
            "{out}"
        );
    }

    /// The config default `[cluster] delegate_backend` applies when the
    /// call omits `backend` — the operator's placement policy, not the
    /// model's per-call choice. Same honest-error surface as an
    /// explicit ask, proving the default is really consulted.
    #[tokio::test]
    async fn a_config_default_backend_is_honoured_when_the_call_omits_it() {
        let (_home, _env, t) = backend_tool("vps", "peer-0002");
        std::fs::write(
            _home.path().join("config.toml"),
            "[cluster]\ndelegate_backend = \"vps\"\n",
        )
        .unwrap();
        let out = t.call(json!({"goal": "do the work"})).await;
        assert!(
            out.starts_with("error:") && out.contains("a2a_agents"),
            "the default backend resolves the same way an explicit one does: {out}"
        );
    }

    /// COMP-7 (0.2.2): resolving a placement and counting the child there
    /// run on the blocking pool. They open state.db and write the work
    /// table, so under disk pressure (here: another connection holding
    /// the database's write lock for 2 s) each waits on SQLite's busy
    /// timeout; on a current-thread runtime that wait used to stop every
    /// other task. A 100 ms timer started beside the call must fire on
    /// time while the call itself waits for the lock.
    #[tokio::test]
    async fn placement_does_not_block_the_runtime() {
        let (home, _env, t) = backend_tool("vps", "peer-0002");
        let dead = crate::routeprobe::tests::dead_url().await;
        std::fs::write(
            home.path().join("config.toml"),
            format!("[a2a_agents.vps]\nurl = \"{dead}\"\n"),
        )
        .unwrap();
        let db = crate::config::veles_home().join("state.db");
        let (locked, is_locked) = std::sync::mpsc::channel();
        let holder = std::thread::spawn(move || {
            let c = rusqlite::Connection::open(&db).unwrap();
            c.execute_batch("BEGIN EXCLUSIVE").unwrap();
            locked.send(()).unwrap();
            std::thread::sleep(Duration::from_secs(2));
            c.execute_batch("COMMIT").unwrap();
        });
        is_locked.recv().unwrap();
        let start = std::time::Instant::now();
        let timer = crate::rt::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            start.elapsed()
        });
        let out = t.call(json!({"goal": "g", "backend": "vps"})).await;
        let fired_after = timer.await.unwrap();
        holder.join().unwrap();
        assert!(
            out.starts_with("error:") && out.contains("vps"),
            "the dead node is an honest error: {out}"
        );
        assert!(
            fired_after < Duration::from_millis(1000),
            "the runtime was blocked: a 100 ms timer fired after {fired_after:?}"
        );
        assert_eq!(crate::placement::in_flight("peer-0002"), 0, "released");
    }

    /// SI-7: a `backend='any'` batch DIVIDES the work. Each member is
    /// counted on its node before the next resolves, so three children
    /// go vps (load 5), zerg (15 < 5+25), vps (30 < 15+25) — not three
    /// onto vps, which is what one shared heartbeat snapshot gave. The
    /// peers are fake A2A servers that pass the auth probe and refuse
    /// the task, so each verdict is an honest error that names where the
    /// member was sent; every claim is released when its member ends.
    #[tokio::test]
    async fn an_any_batch_spreads_its_children_over_the_pool() {
        let (home, _env, t) = backend_tool("vps", "peer-0002");
        let store =
            crate::store::Store::open(&crate::config::veles_home().join("state.db")).unwrap();
        store
            .node_register(
                "peer-0003",
                "zerg",
                "h",
                "0",
                "always-on",
                None,
                None,
                None,
                None,
            )
            .unwrap();
        store.node_heartbeat("peer-0003", Some(15)).unwrap();
        drop(store);
        let vps = crate::routeprobe::tests::fake_peer("vps", None).await;
        let zerg = crate::routeprobe::tests::fake_peer("zerg", None).await;
        std::fs::write(
            home.path().join("config.toml"),
            format!(
                "[a2a_agents.vps]\nurl = \"{vps}\"\n\
                 [a2a_agents.zerg]\nurl = \"{zerg}\"\n"
            ),
        )
        .unwrap();
        let out = t
            .call(json!({
                "backend": "any",
                "tasks": [{"goal": "one"}, {"goal": "two"}, {"goal": "three"}]
            }))
            .await;
        let v: Value = serde_json::from_str(&out).unwrap_or_else(|_| panic!("{out}"));
        let sent: Vec<String> = v["results"]
            .as_array()
            .unwrap_or_else(|| panic!("{out}"))
            .iter()
            .map(|r| r["error"].as_str().unwrap_or_default().to_string())
            .collect();
        assert_eq!(sent.len(), 3, "{out}");
        assert!(sent[0].starts_with("remote backend vps:"), "{sent:?}");
        assert!(sent[1].starts_with("remote backend zerg:"), "{sent:?}");
        assert!(sent[2].starts_with("remote backend vps:"), "{sent:?}");
        assert_eq!(crate::placement::in_flight("peer-0002"), 0);
        assert_eq!(crate::placement::in_flight("peer-0003"), 0);
        // ASK-2: each node a member was sent to is on record for the
        // session, which is what lets its replica rows nest under it.
        let store =
            crate::store::Store::open(&crate::config::veles_home().join("state.db")).unwrap();
        for node in ["peer-0002", "peer-0003"] {
            assert!(
                store.session_placed_on("backend-parent", node).unwrap(),
                "{node}"
            );
        }
        assert!(!store
            .session_placed_on("backend-parent", "self-0001")
            .unwrap());
    }

    /// SI-7, the background half: a `backend='any'` child that lands on
    /// THIS node counts here while it runs. Without that, a run of
    /// background delegates all piled onto whichever node's heartbeat
    /// looked idlest (here the laptop itself: load 10 < vps 20), which
    /// is the bottleneck the owner asked to avoid. The local child is a
    /// fake `veles` that sleeps until cancelled, so it is observably in
    /// flight; the next `any` child then goes to the vps (10+25 > 20).
    #[cfg(unix)]
    #[tokio::test]
    async fn a_background_any_child_placed_here_counts_while_it_runs() {
        let (home, _env) = crate::testenv::scratch_home();
        std::fs::write(
            home.path().join("node.toml"),
            "id = \"si7bg-self\"\nname = \"laptop\"\n",
        )
        .unwrap();
        let vps = crate::routeprobe::tests::fake_peer("vps", None).await;
        std::fs::write(
            home.path().join("config.toml"),
            format!("[a2a_agents.vps]\nurl = \"{vps}\"\n"),
        )
        .unwrap();
        let store =
            crate::store::Store::open(&crate::config::veles_home().join("state.db")).unwrap();
        for (id, name, load) in [("si7bg-self", "laptop", 10), ("si7bg-vps", "vps", 20)] {
            store
                .node_register(id, name, "h", "0", "always-on", None, None, None, None)
                .unwrap();
            store.node_heartbeat(id, Some(load)).unwrap();
        }
        drop(store);
        let script = home.path().join("veles");
        std::fs::write(&script, "#!/bin/sh\nexec sleep 30\n").unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perm = std::fs::metadata(&script).unwrap().permissions();
            perm.set_mode(0o755);
            std::fs::set_permissions(&script, perm).unwrap();
        }
        std::env::set_var("VELES_BINARY", &script);
        let t = DelegateTaskTool {
            session_id: "si7bg-parent".into(),
            hooks: None,
        };
        let out = t
            .call(json!({"goal": "one", "backend": "any", "background": true}))
            .await;
        let v: Value = serde_json::from_str(&out).unwrap_or_else(|_| panic!("{out}"));
        let local = v["child_id"].as_u64().unwrap_or_else(|| panic!("{out}")) as u32;
        assert!(
            !out.contains("REMOTE"),
            "the idlest node is this one: {out}"
        );
        assert_eq!(
            crate::placement::in_flight("si7bg-self"),
            1,
            "the running local child counts here"
        );
        let out = t
            .call(json!({"goal": "two", "backend": "any", "background": true}))
            .await;
        assert!(
            out.contains("REMOTE"),
            "the next child goes elsewhere, not onto the busy laptop: {out}"
        );
        assert!(crate::tasks::cancel(local));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while crate::placement::in_flight("si7bg-self") > 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "the claim is released when the child ends"
            );
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        std::env::remove_var("VELES_BINARY");
    }

    /// COMP-1 (0.2.2): the phone stopped (its idle exit) after its last
    /// probe or gossip passed, so its route still reads as a pass and its
    /// last report says idle. `any` chose it, and the child failed with
    /// "connection refused" while this node sat free; the next `any` call
    /// chose it again. Now a dial that never reached the node is recorded
    /// as a failed route and the child goes to the next candidate (here
    /// this node), with both hops named in the verdict; the next call
    /// skips the phone before dialing. A batch and a background child
    /// fall through the same way. `gpu`, with the phone its only GPU
    /// node, says both: the phone's failure and that no other node is
    /// left. A NAMED node stays a constraint: its failure is the answer.
    #[cfg(unix)]
    #[tokio::test]
    async fn an_any_child_skips_a_peer_that_stopped_after_its_probe_passed() {
        use crate::routeprobe::{cached, record, Probe};
        let (home, _env) = crate::testenv::scratch_home();
        std::fs::write(
            home.path().join("node.toml"),
            "id = \"hop-self\"\nname = \"laptop\"\n",
        )
        .unwrap();
        let phone = crate::routeprobe::tests::dead_url().await;
        std::fs::write(
            home.path().join("config.toml"),
            format!("[a2a_agents.phone]\nurl = \"{phone}\"\n"),
        )
        .unwrap();
        let store =
            crate::store::Store::open(&crate::config::veles_home().join("state.db")).unwrap();
        for (id, name, load, cores, gpu) in [
            ("hop-self", "laptop", 50, 4, None),
            ("hop-phone", "phone", 0, 8, Some(r#"{"name":"Adreno"}"#)),
        ] {
            store
                .node_register(id, name, "h", "0", "always-on", gpu, None, None, None)
                .unwrap();
            store
                .node_heartbeat_sample(
                    id,
                    &crate::store::HeartbeatSample {
                        load1: Some(load),
                        cores: Some(cores),
                        io: None,
                        work: None,
                    },
                )
                .unwrap();
        }
        drop(store);
        let script = home.path().join("veles");
        std::fs::write(&script, "#!/bin/sh\necho ran-here\n").unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perm = std::fs::metadata(&script).unwrap().permissions();
            perm.set_mode(0o755);
            std::fs::set_permissions(&script, perm).unwrap();
        }
        std::env::set_var("VELES_BINARY", &script);
        let t = DelegateTaskTool {
            session_id: "hop-parent".into(),
            hooks: None,
        };
        let failed = || matches!(cached(&phone, None), Some((Probe::Unreachable(_), _)));

        // The phone's last probe passed; it stopped since.
        record(&phone, None, Probe::Ok);
        let out = t.call(json!({"goal": "g", "backend": "any"})).await;
        let v: Value = serde_json::from_str(&out).unwrap_or_else(|_| panic!("{out}"));
        assert_eq!(v["status"], "ok", "it ran on this node instead: {out}");
        assert!(
            v["skipped"][0]
                .as_str()
                .is_some_and(|s| s.starts_with("remote backend phone:")),
            "the node passed over is named: {out}"
        );
        assert!(
            v["backend"].as_str().is_some_and(|b| b.contains("laptop")),
            "and where it ran: {out}"
        );
        assert!(failed(), "the failed dial stands as a failed route");
        // The next call: the phone is passed over before any dial.
        let out = t.call(json!({"goal": "g", "backend": "any"})).await;
        let v: Value = serde_json::from_str(&out).unwrap_or_else(|_| panic!("{out}"));
        assert_eq!(v["status"], "ok", "{out}");
        assert!(v.get("skipped").is_none(), "not dialed again: {out}");

        // A batch member falls through the same way.
        record(&phone, None, Probe::Ok);
        let out = t
            .call(json!({"backend": "any", "tasks": [{"goal": "one"}]}))
            .await;
        let v: Value = serde_json::from_str(&out).unwrap_or_else(|_| panic!("{out}"));
        assert_eq!(v["results"][0]["status"], "ok", "{out}");
        assert!(v["results"][0]["skipped"][0].is_string(), "{out}");
        assert!(failed());

        // So does a background child.
        record(&phone, None, Probe::Ok);
        let out = t
            .call(json!({"goal": "bg", "backend": "any", "background": true}))
            .await;
        assert!(out.contains("\"started\""), "{out}");
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        let done = loop {
            let evs = take_background_events("hop-parent");
            if let Some(e) = evs.into_iter().next() {
                break e;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the background child never completed"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        assert_eq!(done.result["status"], "ok", "{}", done.result);
        assert!(done.result["skipped"][0].is_string(), "{}", done.result);

        // gpu: the phone is the only GPU node, so nothing is left.
        record(&phone, None, Probe::Ok);
        let out = t.call(json!({"goal": "g", "backend": "gpu"})).await;
        assert!(
            out.starts_with("error: remote backend phone:") && out.contains("backend=gpu"),
            "both hops: {out}"
        );

        // Named: the constraint's failure is the answer, and it is
        // recorded too.
        record(&phone, None, Probe::Ok);
        let out = t.call(json!({"goal": "g", "backend": "phone"})).await;
        assert!(out.starts_with("error: remote backend phone:"), "{out}");
        assert!(!out.contains("; then "), "no second hop: {out}");
        assert!(failed());
        for id in ["hop-self", "hop-phone"] {
            assert_eq!(crate::placement::in_flight(id), 0, "{id} released");
        }
        std::env::remove_var("VELES_BINARY");
    }

    /// 306787.b: a peer's remote task is counted on THIS node, under the
    /// node that placed it, while its process runs. The placer reads that
    /// origin count off this node's heartbeat and subtracts it from its
    /// own claims, so the child is not counted twice there. The row ends
    /// with the child.
    #[cfg(unix)]
    #[test]
    fn a_remote_child_counts_here_under_its_origin() {
        let (home, _env) = crate::testenv::scratch_home();
        std::fs::write(
            home.path().join("node.toml"),
            "id = \"rc-self\"\nname = \"vps\"\n",
        )
        .unwrap();
        let db = crate::config::veles_home().join("state.db");
        let store = crate::store::Store::open(&db).unwrap();
        let script = home.path().join("veles");
        std::fs::write(&script, "#!/bin/sh\nsleep 2\necho remote-done\n").unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perm = std::fs::metadata(&script).unwrap().permissions();
            perm.set_mode(0o755);
            std::fs::set_permissions(&script, perm).unwrap();
        }
        std::env::set_var("VELES_BINARY", &script);
        let run = std::thread::spawn(|| {
            run_remote_child(
                "part",
                "",
                None,
                None,
                None,
                None,
                None,
                "rc-laptop",
                None,
                None,
            )
        });
        let report = || crate::placement::own_report(store.conn(), "rc-self").unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while report().running == 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "the remote child never counted here"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        let seen = report();
        assert_eq!(seen.running, 1);
        assert_eq!(seen.from.get("rc-laptop"), Some(&1), "{seen:?}");
        assert!(!seen.from.contains_key("rc-self"), "not ours: {seen:?}");
        let v = run.join().unwrap();
        assert_eq!(v["status"], "ok", "{v}");
        assert_eq!(report(), crate::placement::WorkReport::default());
        std::env::remove_var("VELES_BINARY");
    }

    /// 306787.b: the resident schema offers `workload` (top level and per
    /// task, the two values placement knows) and says the fan-out is the
    /// model's call, with the knobs that make a split spread.
    #[test]
    fn the_schema_offers_workload_and_says_splitting_is_the_models_call() {
        let t = DelegateTaskTool {
            session_id: "s".into(),
            hooks: None,
        };
        let s = t.schema();
        assert_eq!(s["properties"]["workload"]["enum"], json!(["cpu", "io"]));
        assert_eq!(
            s["properties"]["tasks"]["items"]["properties"]["workload"]["enum"],
            json!(["cpu", "io"])
        );
        let d = t.description();
        for words in [
            "SPLITTING heavy work is your call",
            "backend='any'",
            "'workload'",
        ] {
            assert!(d.contains(words), "missing {words:?}: {d}");
        }
        for w in ["cpu", "io"] {
            assert!(crate::placement::Workload::parse(w).is_ok(), "{w}");
        }
    }

    /// Where each member of an `any` batch went: the peer it was sent to
    /// (a fake peer's refusal names it) or "laptop" for one that ran
    /// here (the fake `veles` answers).
    #[cfg(unix)]
    fn landed(out: &str) -> Vec<String> {
        let v: Value = serde_json::from_str(out).unwrap_or_else(|_| panic!("{out}"));
        v["results"]
            .as_array()
            .unwrap_or_else(|| panic!("{out}"))
            .iter()
            .map(|r| {
                if r["status"] == "ok" {
                    return "laptop".to_string();
                }
                let e = r["error"].as_str().unwrap_or_default();
                e.strip_prefix("remote backend ")
                    .and_then(|t| t.split(':').next())
                    .unwrap_or(e)
                    .to_string()
            })
            .collect()
    }

    /// 306787.b, end to end over three fake peers and this node. The
    /// laptop (this node: 16 cores, load 50%, IO 2%), the vps (2 cores,
    /// load 10%, but its heartbeat reports a child ANOTHER node placed
    /// there), zerg (8 cores, load 20%, disk at 45% IO pressure) and the
    /// phone (idle, but its token was rotated — the live auth probe is
    /// refused). Per-core weights, cross-node visibility, IO avoidance
    /// and the probe all decide:
    ///
    /// - io work: zerg is avoided (high IO), the phone unreachable; the
    ///   laptop (50+2·2=54) and the vps (10+50 for the other node's
    ///   child = 60) share it: laptop, vps, laptop.
    /// - cpu work: zerg's idle 8 cores win despite the disk (2·20+45=85
    ///   against laptop 102 and vps 120): zerg, laptop, zerg.
    ///
    /// Without the vps's report its 10% would win the io batch outright;
    /// the laptop's own child counts a sixteenth of it (6 points), not
    /// the old fixed 25.
    #[cfg(unix)]
    #[tokio::test]
    async fn an_any_batch_weighs_cores_io_other_nodes_work_and_the_auth_probe() {
        let (home, _env) = crate::testenv::scratch_home();
        std::fs::write(
            home.path().join("node.toml"),
            "id = \"cw-self\"\nname = \"laptop\"\n",
        )
        .unwrap();
        let vps = crate::routeprobe::tests::fake_peer("vps", Some("t-vps")).await;
        let zerg = crate::routeprobe::tests::fake_peer("zerg", Some("t-zerg")).await;
        let phone = crate::routeprobe::tests::fake_peer("phone", Some("t-phone-new")).await;
        std::fs::write(
            home.path().join("config.toml"),
            format!(
                "[a2a_agents.vps]\nurl = \"{vps}\"\n[a2a_agents.vps.auth]\ntoken = \"t-vps\"\n\
                 [a2a_agents.zerg]\nurl = \"{zerg}\"\n[a2a_agents.zerg.auth]\ntoken = \"t-zerg\"\n\
                 [a2a_agents.phone]\nurl = \"{phone}\"\n\
                 [a2a_agents.phone.auth]\ntoken = \"t-phone-old\"\n"
            ),
        )
        .unwrap();
        let store =
            crate::store::Store::open(&crate::config::veles_home().join("state.db")).unwrap();
        let io = |s: u8| {
            Some(crate::node::IoPressure {
                some: Some(s),
                full: Some(0),
            })
        };
        for (id, name, load, cores, io_some, work) in [
            ("cw-self", "laptop", 50, 16, 2, None),
            (
                "cw-vps",
                "vps",
                10,
                2,
                0,
                Some(crate::placement::WorkReport {
                    running: 1,
                    queued: 0,
                    from: [("cw-elsewhere".to_string(), 1)].into(),
                }),
            ),
            ("cw-zerg", "zerg", 20, 8, 45, None),
            ("cw-phone", "phone", 0, 8, 0, None),
        ] {
            store
                .node_register(id, name, "h", "0", "always-on", None, None, None, None)
                .unwrap();
            store
                .node_heartbeat_sample(
                    id,
                    &crate::store::HeartbeatSample {
                        load1: Some(load),
                        cores: Some(cores),
                        io: io(io_some),
                        work,
                    },
                )
                .unwrap();
        }
        drop(store);
        let script = home.path().join("veles");
        std::fs::write(&script, "#!/bin/sh\necho local-done\n").unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perm = std::fs::metadata(&script).unwrap().permissions();
            perm.set_mode(0o755);
            std::fs::set_permissions(&script, perm).unwrap();
        }
        std::env::set_var("VELES_BINARY", &script);
        let t = DelegateTaskTool {
            session_id: "cw-parent".into(),
            hooks: None,
        };
        let batch = |workload: &str| {
            json!({
                "backend": "any",
                "workload": workload,
                "tasks": [{"goal": "part one"}, {"goal": "part two"}, {"goal": "part three"}]
            })
        };
        let io_out = t.call(batch("io")).await;
        assert_eq!(landed(&io_out), ["laptop", "vps", "laptop"], "{io_out}");
        let cpu_out = t.call(batch("cpu")).await;
        assert_eq!(landed(&cpu_out), ["zerg", "laptop", "zerg"], "{cpu_out}");
        // The refused phone never took a member, and says why.
        let phone_row = {
            let s =
                crate::store::Store::open(&crate::config::veles_home().join("state.db")).unwrap();
            s.node_get("cw-phone").unwrap().unwrap()
        };
        let route = crate::routeprobe::route(&phone_row, Some("cw-self"));
        assert!(!route.routable());
        assert!(route.describe().contains("401"), "{}", route.describe());
        // A per-task workload overrides the batch's, and a bad one is an
        // error before anything starts.
        let out = t
            .call(json!({
                "backend": "any", "workload": "cpu",
                "tasks": [{"goal": "a", "workload": "io"}]
            }))
            .await;
        assert_eq!(landed(&out), ["laptop"], "{out}");
        let out = t
            .call(json!({"backend": "any", "workload": "gpu", "goal": "g"}))
            .await;
        assert!(out.starts_with("error: workload 'gpu'"), "{out}");
        for id in ["cw-self", "cw-vps", "cw-zerg", "cw-phone"] {
            assert_eq!(crate::placement::in_flight(id), 0, "{id} released");
        }
        std::env::remove_var("VELES_BINARY");
    }

    // ── how long a child may run (USER 2026-11-17) ─────────────────────

    /// No limit unless one is set. The old code killed every child at a
    /// fixed 900 s that nothing could change; an explicit 0 on the call
    /// means none even where the config sets one.
    #[test]
    fn a_child_has_no_time_limit_unless_one_is_set() {
        assert_eq!(
            TimeLimit::resolve(None, None),
            None,
            "the default is no limit"
        );
        assert_eq!(
            TimeLimit::resolve(None, Some(0)),
            None,
            "0 in the config is none"
        );
        assert_eq!(
            TimeLimit::resolve(Some(0), Some(30)),
            None,
            "the call's 0 wins"
        );
        let from_config = TimeLimit::resolve(None, Some(30)).expect("the config's limit");
        assert_eq!(from_config.limit, Duration::from_secs(30 * 60));
        let from_call = TimeLimit::resolve(Some(10), Some(30)).expect("the call's limit");
        assert_eq!(
            from_call.limit,
            Duration::from_secs(10 * 60),
            "the call wins"
        );
        // Warned a fifth before, five minutes at most.
        assert_eq!(from_call.warn_at, Duration::from_secs(8 * 60));
        assert_eq!(from_config.warn_at, Duration::from_secs(25 * 60));
        assert_eq!(
            TimeLimit::new(Duration::from_secs(3600)).warn_at,
            Duration::from_secs(55 * 60)
        );
        assert_eq!(from_call.grace, STOP_GRACE);
    }

    /// The model is told: in the description that there is no limit by
    /// default, in the schema how to set one.
    #[test]
    fn the_description_and_schema_say_a_child_has_no_time_limit_by_default() {
        let t = DelegateTaskTool {
            session_id: "s".into(),
            hooks: None,
        };
        assert!(
            t.description()
                .contains("no time limit unless 'time_limit_minutes'"),
            "{}",
            t.description()
        );
        let p = &t.schema()["properties"]["time_limit_minutes"];
        assert_eq!(p["type"], "integer", "{p}");
        assert!(p["description"]
            .as_str()
            .unwrap()
            .contains("default: no limit"));
    }

    #[tokio::test]
    async fn a_time_limit_that_is_not_a_whole_number_is_refused() {
        let t = DelegateTaskTool {
            session_id: "limit-refused".into(),
            hooks: None,
        };
        let out = t
            .call(json!({"goal": "g", "time_limit_minutes": "soon"}))
            .await;
        assert!(out.contains("whole number of minutes"), "{out}");
    }

    /// A remote ask carries the limit, an ask from an older sender (no
    /// field) decodes as none, and the sender's transport waits for a
    /// child with no limit with no total deadline at all: the old one,
    /// 900 s + 120 s, cut every long remote child off.
    #[test]
    fn a_remote_ask_carries_the_limit_and_an_unlimited_one_has_no_deadline() {
        let t = DelegateTaskTool {
            session_id: "remote-limit".into(),
            hooks: None,
        };
        let ask = t.remote_ask("g", "", None, None, None, None, None);
        assert_eq!(ask.time_limit_secs, None);
        assert_eq!(crate::remotetask::transport_timeout(&ask), None);
        let limited = t.remote_ask(
            "g",
            "",
            None,
            None,
            None,
            None,
            TimeLimit::resolve(Some(10), None),
        );
        assert_eq!(limited.time_limit_secs, Some(600));
        assert_eq!(
            crate::remotetask::transport_timeout(&limited),
            Some(Duration::from_secs(720) + STOP_GRACE)
        );
        let mut old = serde_json::to_value(&ask).unwrap();
        old.as_object_mut().unwrap().remove("time_limit_secs");
        let back: crate::remotetask::RemoteTaskAsk = serde_json::from_value(old).unwrap();
        assert_eq!(back.time_limit_secs, None);
    }

    /// A fake `veles` for the stop tests: writes its pid and its
    /// helper's, then waits; `on_term` is the shell's TERM trap.
    #[cfg(unix)]
    fn stopping_child(dir: &std::path::Path, on_term: &str) -> std::path::PathBuf {
        let script = dir.join("fake-veles");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\ntrap '{on_term}' TERM\nsleep 300 &\necho $! > '{d}/helper.pid'\n\
                 while :; do sleep 0.1; done\n",
                d = dir.display()
            ),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        script
    }

    /// End the fake child's helper, which a graceful stop leaves running.
    #[cfg(unix)]
    fn end_helper(dir: &std::path::Path) {
        if let Some(pid) = std::fs::read_to_string(dir.join("helper.pid"))
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
        {
            crate::platform::kill(pid);
        }
    }

    /// At a set limit the child is warned by mail, then ASKED to stop
    /// (SIGTERM, which `chat -q` turns into a cancelled turn and its
    /// shells ended), and the parent gets what it said last. It used to
    /// be SIGKILLed with nothing back but "timed out".
    #[cfg(unix)]
    #[test]
    fn a_child_at_its_limit_is_warned_asked_to_stop_and_its_last_message_returned() {
        let (home, _env) = crate::testenv::scratch_home();
        let fake = stopping_child(
            home.path(),
            &format!("echo stopped > {}/stopped; exit 0", home.path().display()),
        );
        std::env::set_var("VELES_BINARY", &fake);
        let db = crate::config::veles_home().join("state.db");
        let store = crate::store::Store::open(&db).expect("scratch store");
        store.create_session("limit-parent").unwrap();
        drop(store);
        let cs = provision_child_session("limit-parent", "build it", false).expect("child");
        let store = crate::store::Store::open(&db).expect("scratch store");
        store
            .append_message(
                &cs,
                &crate::providers::ChatMessage::assistant(
                    "built the parser; the tests are left",
                    None,
                ),
            )
            .unwrap();
        drop(store);

        let limit = TimeLimit {
            limit: Duration::from_millis(1500),
            warn_at: Duration::from_millis(500),
            grace: Duration::from_secs(10),
        };
        let t0 = std::time::Instant::now();
        let v = run_child_routed(
            "build it",
            "",
            None,
            None,
            None,
            "limit-parent",
            Some(&cs),
            None,
            None,
            Some(limit),
        );
        // The fake child's helper `sleep 300` still holds its stdout: the
        // verdict must not wait for it (it did, 300 s, before `Drain`).
        let took = t0.elapsed();
        end_helper(home.path());
        assert!(took < Duration::from_secs(12), "took {took:?}");
        assert_eq!(v["status"], "error", "{v}");
        assert!(v["error"].as_str().unwrap().contains("time limit"), "{v}");
        assert_eq!(
            v["last_message"], "built the parser; the tests are left",
            "{v}"
        );
        assert_eq!(v["child_session"], cs.as_str());
        assert!(
            home.path().join("stopped").exists(),
            "the child was killed, not asked to stop: {v}"
        );
        let store = crate::store::Store::open(&db).expect("scratch store");
        let waiting = store.mail_waiting(&cs).unwrap();
        assert!(
            waiting.iter().any(|(_, body)| body.contains("Time limit")),
            "no wrap-up mail before the limit: {waiting:?}"
        );
        std::env::remove_var("VELES_BINARY");
    }

    /// A child that does not stop when asked is killed after the grace,
    /// with the processes in its own group.
    #[cfg(unix)]
    #[test]
    fn a_child_that_ignores_the_stop_is_killed_with_its_group_after_the_grace() {
        let (home, _env) = crate::testenv::scratch_home();
        let fake = stopping_child(home.path(), "");
        std::env::set_var("VELES_BINARY", &fake);
        let limit = TimeLimit {
            limit: Duration::from_millis(500),
            warn_at: Duration::from_millis(500),
            grace: Duration::from_millis(1000),
        };
        let t0 = std::time::Instant::now();
        let v = run_child_routed(
            "hang",
            "",
            None,
            None,
            None,
            "",
            None,
            None,
            None,
            Some(limit),
        );
        assert!(
            t0.elapsed() < Duration::from_secs(6),
            "took {:?}",
            t0.elapsed()
        );
        assert!(
            t0.elapsed() >= Duration::from_millis(1500),
            "no grace: {:?}",
            t0.elapsed()
        );
        assert_eq!(v["status"], "error", "{v}");
        let helper: u32 = std::fs::read_to_string(home.path().join("helper.pid"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let gone = (0..50).any(|_| {
            std::thread::sleep(Duration::from_millis(20));
            !crate::platform::pid_alive(helper)
        });
        assert!(gone, "the child's helper {helper} outlived it");
        std::env::remove_var("VELES_BINARY");
    }

    /// A cancel takes the same graceful road as a limit.
    #[cfg(unix)]
    #[test]
    fn a_cancelled_child_is_asked_to_stop_before_it_is_killed() {
        let (home, _env) = crate::testenv::scratch_home();
        let fake = stopping_child(
            home.path(),
            &format!("echo stopped > {}/stopped; exit 0", home.path().display()),
        );
        std::env::set_var("VELES_BINARY", &fake);
        let cancel = CancelToken::new();
        let c2 = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(400));
            c2.cancel();
        });
        let t0 = std::time::Instant::now();
        let v = run_child_routed(
            "x",
            "",
            None,
            None,
            None,
            "",
            None,
            Some(cancel),
            None,
            None,
        );
        let took = t0.elapsed();
        end_helper(home.path());
        assert!(took < Duration::from_secs(12), "took {took:?}");
        assert_eq!(v["status"], "cancelled", "{v}");
        assert!(
            home.path().join("stopped").exists(),
            "killed, not asked: {v}"
        );
        std::env::remove_var("VELES_BINARY");
    }

    // ── the delegate route and its allowlist ─────────────────────────
    //
    // Every rule is pinned where it acts: the RESOLUTION against the
    // argv a fake child really got, the ALLOWLIST as the tool's own
    // refusal, before anything spawns. The config is a scratch file, so
    // `config::live` must be told to look again (`invalidate_live`) —
    // two writes inside one stat tick are otherwise indistinguishable.

    /// A scratch home whose config names a default route and one custom
    /// provider for it. The model ids are the ones the operator routes
    /// delegates to; the off-list ones are what a refusal must name.
    #[cfg(unix)]
    fn route_home() -> (tempfile::TempDir, crate::testenv::EnvGuard) {
        let (home, env) = crate::testenv::scratch_home();
        std::fs::write(
            home.path().join("config.toml"),
            "[model]\nprovider = \"ali-token-plan-personal\"\ndefault = \"qwen3.8-flash\"\n\n\
             [[custom_providers]]\nname = \"ali-token-plan-personal\"\nbase_url = \"http://127.0.0.1:1/v1\"\n\
             models = [\"qwen3.8-flash\", \"deepseek-v4.1-flash-1214\"]\n\n\
             [[custom_providers]]\nname = \"kimi-coding-plan\"\nbase_url = \"http://127.0.0.1:1/v1\"\n\
             models = [\"k3.1-pro\"]\n",
        )
        .unwrap();
        crate::config::invalidate_live();
        (home, env)
    }

    /// A `veles` that records its argv, so the route a child was really
    /// handed is asserted rather than the resolver's own word.
    #[cfg(unix)]
    fn argv_recorder(home: &std::path::Path) -> std::path::PathBuf {
        let log = home.join("route-argv.log");
        let fake = home.join("fake-veles");
        std::fs::write(
            &fake,
            format!(
                "#!/bin/sh\nfor a in \"$@\"; do printf '%s\\n' \"$a\"; done >> {}\necho done\n",
                log.display()
            ),
        )
        .unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        std::env::set_var("VELES_BINARY", &fake);
        log
    }

    /// `[agent] delegate_model` / `delegate_provider` /
    /// `delegate_reasoning` fill the slots a call leaves empty, and the
    /// explicit call still wins over them.
    #[cfg(unix)]
    #[test]
    fn the_delegate_route_defaults_apply_and_an_explicit_route_still_wins() {
        let (home, _env) = route_home();
        std::fs::write(
            home.path().join("config.toml"),
            "[model]\nprovider = \"ali-token-plan-personal\"\ndefault = \"qwen3.8-flash\"\n\n\
             [agent]\ndelegate_model = \"deepseek-v4.1-flash-1214\"\n\
             delegate_provider = \"ali-token-plan-personal\"\ndelegate_reasoning = \"xhigh\"\n\n\
             [[custom_providers]]\nname = \"ali-token-plan-personal\"\nbase_url = \"http://127.0.0.1:1/v1\"\n\
             models = [\"qwen3.8-flash\", \"deepseek-v4.1-flash-1214\"]\n",
        )
        .unwrap();
        crate::config::invalidate_live();
        let log = argv_recorder(home.path());
        let t = DelegateTaskTool {
            session_id: "route-defaults".into(),
            hooks: None,
        };
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _ = rt.block_on(t.call(json!({"goal": "do the work"})));
        let argv = std::fs::read_to_string(&log).unwrap_or_default();
        assert!(
            argv.contains("deepseek-v4.1-flash-1214")
                && argv.contains("ali-token-plan-personal")
                && argv.contains("xhigh"),
            "the configured delegate route must reach the child's argv: {argv}"
        );
        assert!(
            !argv.contains("qwen3.8-flash"),
            "…and not the [model] default it replaces: {argv}"
        );

        // An explicit model wins over the configured delegate default;
        // the configured provider and reasoning still fill their slots.
        std::fs::write(&log, "").unwrap();
        let _ = rt.block_on(t.call(json!({
            "goal": "do the work",
            "model": "qwen3.8-flash",
            "reasoning": "low",
        })));
        let argv = std::fs::read_to_string(&log).unwrap_or_default();
        assert!(
            argv.contains("qwen3.8-flash") && argv.contains("low"),
            "the call's own route wins: {argv}"
        );
        assert!(
            !argv.contains("deepseek-v4.1-flash-1214") && !argv.contains("xhigh"),
            "…over the configured delegate route: {argv}"
        );
        std::env::remove_var("VELES_BINARY");
    }

    /// With NO `delegate_*` keys the child is handed exactly what the
    /// call carried: nothing at all when the call named nothing (the
    /// historical behaviour), the call's own route otherwise.
    #[cfg(unix)]
    #[test]
    fn without_delegate_keys_the_child_keeps_the_calls_own_route_or_none() {
        let (home, _env) = route_home();
        let log = argv_recorder(home.path());
        let t = DelegateTaskTool {
            session_id: "route-unset".into(),
            hooks: None,
        };
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _ = rt.block_on(t.call(json!({"goal": "do the work"})));
        let argv = std::fs::read_to_string(&log).unwrap_or_default();
        assert!(
            !argv.contains("\n-m\n") && !argv.contains("\n-p\n") && !argv.contains("\n-r\n"),
            "an unrouted call must spawn an unrouted child, flags included: {argv}"
        );
        std::fs::write(&log, "").unwrap();
        let _ = rt.block_on(t.call(json!({
            "goal": "do the work",
            "model": "asked-for-model",
            "provider": "asked-for-provider",
            "reasoning": "low",
        })));
        let argv = std::fs::read_to_string(&log).unwrap_or_default();
        assert!(
            argv.contains("asked-for-model")
                && argv.contains("asked-for-provider")
                && argv.contains("low"),
            "and an explicit route is passed through untouched: {argv}"
        );
        std::env::remove_var("VELES_BINARY");
    }

    /// The allowlist refuses an explicit off-list pair, and the refusal
    /// names BOTH the pair it resolved and every allowed pair — before
    /// any child is spawned, so no argv is recorded at all.
    #[cfg(unix)]
    #[test]
    fn the_allowlist_refuses_an_explicit_off_list_pair_and_names_both_sides() {
        let (home, _env) = route_home();
        std::fs::write(
            home.path().join("config.toml"),
            "[agent]\ndelegate_allowed = [\"ali-token-plan-personal/deepseek-v4.1-flash-1214\", \"kimi-coding-plan/k3.1-pro\"]\n",
        )
        .unwrap();
        crate::config::invalidate_live();
        let log = argv_recorder(home.path());
        let t = DelegateTaskTool {
            session_id: "allow-explicit".into(),
            hooks: None,
        };
        let rt = tokio::runtime::Runtime::new().unwrap();
        let out = rt.block_on(t.call(json!({
            "goal": "do the work",
            "model": "qwen4-max",
            "provider": "ali-token-plan-personal",
        })));
        assert!(
            out.contains("ali-token-plan-personal/qwen4-max"),
            "the refusal names the pair it got: {out}"
        );
        assert!(
            out.contains("ali-token-plan-personal/deepseek-v4.1-flash-1214")
                && out.contains("kimi-coding-plan/k3.1-pro"),
            "…and every pair that is allowed: {out}"
        );
        assert!(
            out.contains("delegate_allowed") && out.starts_with("error:"),
            "…naming the knob that refused it: {out}"
        );
        assert!(
            !log.exists(),
            "a refused child spawns nothing, so nothing may be recorded"
        );
        std::env::remove_var("VELES_BINARY");
    }

    /// The bypass that matters: a call that names NOTHING falls through
    /// to the configured default, and THAT pair is judged. An allowlist
    /// computed from the call's own arguments alone would wave this
    /// through.
    #[cfg(unix)]
    #[test]
    fn the_allowlist_judges_the_default_a_call_falls_through_to() {
        let (home, _env) = route_home();
        std::fs::write(
            home.path().join("config.toml"),
            "[model]\nprovider = \"ali-token-plan-personal\"\ndefault = \"qwen3.8-flash\"\n\n\
             [agent]\ndelegate_allowed = [\"kimi-coding-plan/k3.1-pro\"]\n\n\
             [[custom_providers]]\nname = \"ali-token-plan-personal\"\nbase_url = \"http://127.0.0.1:1/v1\"\n\
             models = [\"qwen3.8-flash\"]\n",
        )
        .unwrap();
        crate::config::invalidate_live();
        let log = argv_recorder(home.path());
        let t = DelegateTaskTool {
            session_id: "allow-default".into(),
            hooks: None,
        };
        let rt = tokio::runtime::Runtime::new().unwrap();
        let out = rt.block_on(t.call(json!({"goal": "do the work"})));
        assert!(
            out.contains("ali-token-plan-personal/qwen3.8-flash")
                && out.contains("kimi-coding-plan/k3.1-pro"),
            "omission must not bypass the list: {out}"
        );
        assert!(!log.exists(), "nothing spawned: {out}");
        std::env::remove_var("VELES_BINARY");
    }

    /// Only the model named: the provider half comes from the config,
    /// and the pair is judged whole. Here the model is allowed on
    /// another provider but NOT on the one the default resolves to.
    #[cfg(unix)]
    #[test]
    fn the_allowlist_resolves_the_provider_when_only_the_model_is_named() {
        let (home, _env) = route_home();
        std::fs::write(
            home.path().join("config.toml"),
            "[model]\nprovider = \"kimi-coding-plan\"\ndefault = \"k3.1-pro\"\n\n\
             [agent]\ndelegate_allowed = [\"ali-token-plan-personal/deepseek-v4.1-flash-1214\"]\n\n\
             [[custom_providers]]\nname = \"kimi-coding-plan\"\nbase_url = \"http://127.0.0.1:1/v1\"\n\
             models = [\"k3.1-pro\"]\n\n\
             [[custom_providers]]\nname = \"ali-token-plan-personal\"\nbase_url = \"http://127.0.0.1:1/v1\"\n\
             models = [\"deepseek-v4.1-flash-1214\"]\n",
        )
        .unwrap();
        crate::config::invalidate_live();
        let log = argv_recorder(home.path());
        let t = DelegateTaskTool {
            session_id: "allow-half".into(),
            hooks: None,
        };
        let rt = tokio::runtime::Runtime::new().unwrap();
        let out = rt.block_on(t.call(json!({
            "goal": "do the work",
            "model": "deepseek-v4.1-flash-1214",
        })));
        assert!(
            !out.starts_with("error:"),
            "the model resolves to the provider that lists it, which IS allowed: {out}"
        );
        // The child really got the resolved provider, not the active one.
        let argv = std::fs::read_to_string(&log).unwrap_or_default();
        assert!(
            argv.contains("deepseek-v4.1-flash-1214"),
            "and the model reached the child's argv: {argv}"
        );
        // The other half: a model the active provider does not list and
        // the allowlist does not name on the resolved provider.
        std::fs::write(
            home.path().join("config.toml"),
            "[model]\nprovider = \"kimi-coding-plan\"\ndefault = \"k3.1-pro\"\n\n\
             [agent]\ndelegate_allowed = [\"ali-token-plan-personal/deepseek-v4.1-flash-1214\"]\n\n\
             [[custom_providers]]\nname = \"kimi-coding-plan\"\nbase_url = \"http://127.0.0.1:1/v1\"\n\
             models = [\"k3.1-pro\"]\n",
        )
        .unwrap();
        crate::config::invalidate_live();
        let out = rt.block_on(t.call(json!({
            "goal": "do the work",
            "model": "k3.1-pro",
        })));
        assert!(
            out.starts_with("error:") && out.contains("kimi-coding-plan/k3.1-pro"),
            "the resolved pair, not the bare model name, is judged: {out}"
        );
        std::env::remove_var("VELES_BINARY");
    }

    /// A batch and a background child are refused by the same rule,
    /// before any member starts.
    #[cfg(unix)]
    #[test]
    fn the_allowlist_refuses_a_batch_and_a_background_child_before_any_spawn() {
        let (home, _env) = route_home();
        std::fs::write(
            home.path().join("config.toml"),
            "[agent]\ndelegate_allowed = [\"kimi-coding-plan/k3.1-pro\"]\n",
        )
        .unwrap();
        crate::config::invalidate_live();
        let log = argv_recorder(home.path());
        let t = DelegateTaskTool {
            session_id: "allow-modes".into(),
            hooks: None,
        };
        let rt = tokio::runtime::Runtime::new().unwrap();
        let out = rt.block_on(t.call(json!({
            "tasks": [{"goal": "one"}, {"goal": "two"}],
            "model": "qwen4-max",
            "provider": "ali-token-plan-personal",
        })));
        assert!(
            out.starts_with("error:") && out.contains("ali-token-plan-personal/qwen4-max"),
            "the batch is refused as one call, not member by member: {out}"
        );
        assert!(!out.contains("\"batch\""), "no batch ran: {out}");
        let out = rt.block_on(t.call(json!({
            "goal": "long work",
            "background": true,
            "model": "qwen4-max",
            "provider": "ali-token-plan-personal",
        })));
        assert!(
            out.starts_with("error:") && out.contains("ali-token-plan-personal/qwen4-max"),
            "the background form is refused the same way: {out}"
        );
        assert!(!out.contains("child_id"), "no child was started: {out}");
        assert!(!log.exists(), "nothing spawned in either mode");
        std::env::remove_var("VELES_BINARY");
    }

    /// A placed child is the same call: the gate runs before the
    //  backend is resolved, so an off-list pair is refused even when
    //  the named node is unreachable.
    #[tokio::test]
    async fn the_allowlist_refuses_a_placed_child_before_the_node_is_dialed() {
        let (_home, _env, t) = backend_tool("vps", "peer-0002");
        std::fs::write(
            _home.path().join("config.toml"),
            "[agent]\ndelegate_allowed = [\"kimi-coding-plan/k3.1-pro\"]\n",
        )
        .unwrap();
        crate::config::invalidate_live();
        let out = t
            .call(json!({
                "goal": "g",
                "backend": "vps",
                "model": "qwen4-max",
                "provider": "ali-token-plan-personal",
            }))
            .await;
        assert!(
            out.starts_with("error:") && out.contains("ali-token-plan-personal/qwen4-max"),
            "the placed form is refused by the route, not by the dial: {out}"
        );
    }

    /// An empty allowlist is no restriction at all: the same off-list
    /// pair the tests above refuse runs here.
    #[cfg(unix)]
    #[test]
    fn an_empty_allowlist_changes_nothing() {
        let (home, _env) = route_home();
        std::fs::write(
            home.path().join("config.toml"),
            "[agent]\ndelegate_allowed = []\n",
        )
        .unwrap();
        crate::config::invalidate_live();
        let log = argv_recorder(home.path());
        let t = DelegateTaskTool {
            session_id: "allow-empty".into(),
            hooks: None,
        };
        let rt = tokio::runtime::Runtime::new().unwrap();
        let out = rt.block_on(t.call(json!({
            "goal": "do the work",
            "model": "qwen4-max",
            "provider": "ali-token-plan-personal",
        })));
        assert!(!out.starts_with("error:"), "an empty list admits: {out}");
        let argv = std::fs::read_to_string(&log).unwrap_or_default();
        assert!(
            argv.contains("qwen4-max"),
            "…and the child really ran on it: {argv}"
        );
        std::env::remove_var("VELES_BINARY");
    }

    /// A preset's frontmatter is a route like any other: an off-list
    /// preset is refused by name, never silently re-routed onto an
    /// allowed pair (which would make /agents a lie about what ran).
    #[cfg(unix)]
    #[test]
    fn the_allowlist_refuses_an_off_list_agent_preset() {
        let (home, _env) = route_home();
        std::fs::create_dir_all(home.path().join("agents")).unwrap();
        std::fs::write(
            home.path().join("agents/reviewer.md"),
            "---\nname: reviewer\ndescription: Reviews\nmodel: qwen4-max\nprovider: ali-token-plan-personal\n---\n\nReview.\n",
        )
        .unwrap();
        std::fs::write(
            home.path().join("config.toml"),
            "[agent]\ndelegate_allowed = [\"kimi-coding-plan/k3.1-pro\"]\n",
        )
        .unwrap();
        crate::config::invalidate_live();
        let log = argv_recorder(home.path());
        let t = DelegateTaskTool {
            session_id: "allow-preset".into(),
            hooks: None,
        };
        let rt = tokio::runtime::Runtime::new().unwrap();
        let out = rt.block_on(t.call(json!({"goal": "review", "agent": "reviewer"})));
        assert!(
            out.starts_with("error:") && out.contains("ali-token-plan-personal/qwen4-max"),
            "the preset's own route is judged: {out}"
        );
        assert!(!log.exists(), "and never re-routed onto an allowed pair");
        std::env::remove_var("VELES_BINARY");
    }

    /// The description and the schema are the only text a model reads
    /// before choosing a route. The description names where the default
    /// comes from now and the allowlist; the schema names the two
    /// models the operator routes delegates to, and NEITHER names any
    /// other model.
    #[test]
    fn the_delegate_tool_text_names_only_the_two_delegate_models() {
        let d = DelegateTaskTool {
            session_id: "s".into(),
            hooks: None,
        };
        let text = crate::tools::Tool::description(&d).to_string();
        let schema = crate::tools::Tool::schema(&d).to_string();
        for m in ["deepseek-v4.1-flash-1214", "k3.1-pro"] {
            assert!(
                schema.contains(m),
                "the schema names the recommended route {m}: {schema}"
            );
        }
        for both in [&text, &schema] {
            for gone in [
                "qwen4-max",
                "qwen3.8",
                "deepseek-v4.1-flash-1017",
                "glm-",
                "kimi-k3",
            ] {
                assert!(
                    !both.contains(gone),
                    "the text must not recommend another model ({gone}): {both}"
                );
            }
        }
        assert!(
            text.contains("delegate_model") && text.contains("delegate_allowed"),
            "where the default comes from, and the allowlist, are named: {text}"
        );
    }

    /// A foreground delegate's Stop is the PARENT TURN's cancel, not a
    /// registry token: `agent::cancel_turn(parent)` is what every
    /// surface's Stop calls, and the local child's poll loop read only
    /// its own token. The placed path watches the turn through
    /// `CancelWatch::turn` (C3); the local path must observe the same
    /// flip, or Stop leaves the child running.
    #[cfg(unix)]
    #[test]
    fn a_parent_turn_cancel_stops_the_foreground_child() {
        let (home, _env) = crate::testenv::scratch_home();
        let fake = stopping_child(
            home.path(),
            &format!("echo stopped > {}/stopped; exit 0", home.path().display()),
        );
        std::env::set_var("VELES_BINARY", &fake);
        // A live turn for the parent session, cancelled after the child
        // has started — the same registry `cancel_turn` flips.
        let token = CancelToken::new();
        crate::agent::register_turn_for_test("stop-parent", token.clone());
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(400));
            assert!(crate::agent::cancel_turn("stop-parent"));
        });
        let t0 = std::time::Instant::now();
        let v = run_child_routed(
            "x",
            "",
            None,
            None,
            None,
            "stop-parent",
            None,
            // No registry token on purpose: the turn flip alone must do.
            None,
            None,
            // A backstop, so a build WITHOUT the turn check fails this
            // test on the status rather than hanging the suite: the
            // limit stops the child as a timeout, never as a cancel.
            Some(TimeLimit {
                limit: Duration::from_millis(3000),
                warn_at: Duration::from_millis(2500),
                grace: STOP_GRACE,
            }),
        );
        let took = t0.elapsed();
        end_helper(home.path());
        assert!(took < Duration::from_secs(12), "took {took:?}");
        assert_eq!(v["status"], "cancelled", "{v}");
        assert!(
            home.path().join("stopped").exists(),
            "the child was asked to stop, not left running: {v}"
        );
        crate::agent::clear_turn_for_test("stop-parent");
        std::env::remove_var("VELES_BINARY");
    }
}

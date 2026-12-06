//! The Town write limits (T4, PLAN-delve-town.md §4.4): the one place
//! every Town write passes. A write quota per account and network
//! (posts + replies + reposts + generic record writes, default 16/h and
//! 100/day; likes + follows their own bucket, default 60/h), a per-thread
//! reply cap (8/day) and a per-author interaction cap (12/day), a
//! stop-interacting list (30 days) and a pause switch — all persisted in
//! the plugin's state dir, all configurable under
//! `[platforms.atproto.delve.limits]`.
//!
//! A refused write carries `retry_after_secs` and a sentence the model can
//! pass on. Reads and the door keep working while paused or quota-spent;
//! only writes refuse.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;

/// The configurable limits (`[platforms.atproto.delve.limits]`). Defaults
/// are §4.4's; every number is overridable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LimitsConfig {
    /// Posts + replies + reposts + generic record writes, per hour.
    pub writes_per_hour: u32,
    /// …per day.
    pub writes_per_day: u32,
    /// Likes + follows, per hour (their own bucket).
    pub reactions_per_hour: u32,
    /// Replies to one thread, per day.
    pub per_thread_per_day: u32,
    /// Interactions with one author, per day.
    pub per_author_per_day: u32,
    /// How long a stop-interacting entry drops an author's mentions (days).
    pub stop_days: u32,
    /// D6 cost bound: Town-wide inbound mention-TURNS per rolling hour —
    /// everyone but the operator and co-operators, who are exempt (the
    /// per-sender ceilings are per DID and do not bound a flood from many
    /// fresh accounts). Claimed at the adapter door AFTER the stop/pause
    /// gates, so a turn those already dropped never counts. 0 is NOT
    /// unlimited: it closes the inbound door to third parties (fail
    /// closed); the operator/co-operators still get in. Default 20, a
    /// little above writes_per_hour — a turn cannot be answered past the
    /// write quota anyway.
    pub inbound_turns_per_hour: u32,
}

impl Default for LimitsConfig {
    fn default() -> Self {
        Self {
            writes_per_hour: 16,
            writes_per_day: 100,
            reactions_per_hour: 60,
            per_thread_per_day: 8,
            per_author_per_day: 12,
            stop_days: 30,
            inbound_turns_per_hour: 20,
        }
    }
}

/// Which bucket a write counts against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bucket {
    /// A post, reply, quote or repost: the write quota (hour + day), and
    /// the per-thread / per-author caps when it answers someone.
    Write,
    /// A like or follow: the reaction bucket (hour only).
    Reaction,
}

/// Why a write was refused, with when it can go and a sentence the model
/// can pass on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub retry_after_secs: u64,
    pub message: String,
}

/// The persisted state (one JSON file in the plugin's state dir).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct State {
    /// Write timestamps (unix secs), pruned to the last day on load.
    writes: Vec<u64>,
    /// Reaction timestamps, pruned to the last hour.
    reactions: Vec<u64>,
    /// thread root uri → reply timestamps (last day).
    per_thread: BTreeMap<String, Vec<u64>>,
    /// author DID → interaction timestamps (last day).
    per_author: BTreeMap<String, Vec<u64>>,
    /// author DID → (stopped-at unix secs, reason).
    stop: BTreeMap<String, (u64, String)>,
    /// Paused until the owner resumes; the reason is told to the model.
    paused: Option<String>,
    /// X2: Town mentions dropped while paused (no turn opened, no tokens).
    /// A report for delve.status and /delve status, NOT a replay queue —
    /// a resume clears it.
    skipped_mentions: u32,
    /// D6 cost bound: inbound mention-turn claim timestamps (unix secs),
    /// pruned to the last hour. Town-wide; the operator and co-operators never claim.
    inbound_turns: Vec<u64>,
    /// D6: Town mentions shed by the inbound cap (no turn opened, no
    /// like-ack). A rolling-hour report for delve.status, NOT a replay
    /// queue — the mention stays in the Town's notifications for the next
    /// autonomous wake. Pruned with the window.
    shed_mentions: Vec<u64>,
}

/// The Town limits store: persisted, mutex-guarded, one per plugin.
pub struct Limits {
    path: PathBuf,
    cfg: LimitsConfig,
    state: Mutex<State>,
}

const HOUR: u64 = 3600;
const DAY: u64 = 86_400;

/// D6: the shed-mention log is bounded — under a flood every shed pushes a
/// timestamp and rewrites the state file, so keep at most this many newest
/// and let the reported count saturate here. The file and the lock hold
/// stay small however big the flood is.
const SHED_BOUND: usize = 1000;

/// D6: does the Town-wide inbound cap apply to this relation? The cap
/// bounds THIRD parties (mutuals, followers, strangers); the operator and
/// co-operators are exempt — the owner talking to the bot on the Town is
/// never shed and never spends a slot. A pure decision, unit-tested.
fn inbound_cap_applies(relation: crate::identity::Relation) -> bool {
    !matches!(
        relation,
        crate::identity::Relation::Operator | crate::identity::Relation::CoOperator
    )
}

impl Limits {
    /// Load (or start fresh) the store at `path` with `cfg`.
    pub fn load(path: PathBuf, cfg: LimitsConfig) -> Self {
        let state = std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str::<State>(&s).ok())
            .unwrap_or_default();
        let me = Self {
            path,
            cfg,
            state: Mutex::new(state),
        };
        // Prune stale timestamps and expired stop entries on load.
        let now = now_secs();
        {
            let mut s = me.state.lock().unwrap();
            me.prune_locked(&mut s, now);
        }
        me
    }

    /// Drop timestamps that have aged out of their window and expired stop
    /// entries. Called UNDER the lock at the top of every read/write of the
    /// counters (check_and_reserve, record, quota) as well as on load, so a
    /// plugin that runs for days rolls its daily caps live — without this,
    /// `.len()` counted every write ever made and the daily quota became a
    /// lifetime one (R1). The vectors and the JSON file stay bounded.
    fn prune_locked(&self, s: &mut State, now: u64) {
        s.writes.retain(|t| now.saturating_sub(*t) < DAY);
        s.reactions.retain(|t| now.saturating_sub(*t) < HOUR);
        s.inbound_turns.retain(|t| now.saturating_sub(*t) < HOUR);
        s.shed_mentions.retain(|t| now.saturating_sub(*t) < HOUR);
        for v in s.per_thread.values_mut() {
            v.retain(|t| now.saturating_sub(*t) < DAY);
        }
        s.per_thread.retain(|_, v| !v.is_empty());
        for v in s.per_author.values_mut() {
            v.retain(|t| now.saturating_sub(*t) < DAY);
        }
        s.per_author.retain(|_, v| !v.is_empty());
        let stop_secs = u64::from(self.cfg.stop_days) * DAY;
        s.stop
            .retain(|_, (at, _)| now.saturating_sub(*at) < stop_secs);
    }

    fn save(&self, s: &State) {
        let tmp = self.path.with_extension("tmp");
        if let Ok(json) = serde_json::to_string(s) {
            if std::fs::write(&tmp, json).is_ok() {
                let _ = std::fs::rename(&tmp, &self.path);
            }
        }
    }

    /// Whether writes are paused, and the reason.
    pub fn paused(&self) -> Option<String> {
        self.state.lock().unwrap().paused.clone()
    }

    /// Pause (Some(reason)) or resume (None). Persisted. A resume also
    /// clears the skipped-mention count: the count is a report of THIS
    /// pause, not a queue — dropped mentions are never replayed.
    pub fn set_paused(&self, reason: Option<String>) {
        let mut s = self.state.lock().unwrap();
        if reason.is_none() {
            s.skipped_mentions = 0;
        }
        s.paused = reason;
        self.save(&s);
    }

    /// X2 mention-gate: may a Town mention open a turn? While paused, NO —
    /// a turn would burn tokens and defeat the budget auto-pause. The drop
    /// is COUNTED here (persisted; rides delve.status and /delve status)
    /// and the mention is not replayed on resume: the Town reads its
    /// notifications on its next wake. `now` is the caller's clock (the
    /// processor's), kept for symmetry with the other gate reads.
    pub fn town_turn_admitted(&self, _now: u64) -> bool {
        let mut s = self.state.lock().unwrap();
        if s.paused.is_some() {
            s.skipped_mentions = s.skipped_mentions.saturating_add(1);
            self.save(&s);
            return false;
        }
        true
    }

    /// How many Town mentions were dropped while paused (this pause's
    /// count; a resume clears it). For delve.status and /delve status.
    pub fn skipped_mentions(&self) -> u32 {
        self.state.lock().unwrap().skipped_mentions
    }

    /// D6 cost bound: may this Town mention open a turn, Town-wide? Claims
    /// one slot of the rolling-hour inbound allowance under ONE lock (the
    /// check-and-act race the write reserve closes, R2). `true` = admitted;
    /// `false` = the allowance is spent and the mention is SHED — counted
    /// (a rolling-hour report for delve.status), NOT liked, NOT replayed by
    /// the adapter; it stays in the Town's notifications for the next
    /// autonomous wake. 0 closes the door (fail closed, NOT unlimited).
    /// Called AFTER the stop/pause gates, so a turn those already dropped
    /// never claims a slot.
    ///
    /// The OPERATOR and CO-OPERATORS are EXEMPT: the cap bounds third
    /// parties, not the owner talking to the bot on the Town. Their mention
    /// is admitted without claiming a slot, without a shed, and without
    /// changing the allowance left — a many-DID flood must never shed the
    /// owner's own mention.
    pub fn claim_inbound_turn(&self, now: u64, relation: crate::identity::Relation) -> bool {
        // The exemption is a pure decision (inbound_cap_applies), unit-
        // tested; the operator/co-operator never touches the counters.
        if !inbound_cap_applies(relation) {
            return true;
        }
        let mut s = self.state.lock().unwrap();
        self.prune_locked(&mut s, now);
        let allowance = self.cfg.inbound_turns_per_hour;
        let used = s.inbound_turns.len() as u32;
        if allowance == 0 || used >= allowance {
            s.shed_mentions.push(now);
            // Bound the shed log: under a flood every shed pushes a
            // timestamp and rewrites the state file; keep at most
            // SHED_BOUND newest so the file and the lock hold stay small.
            // The reported count saturates at the bound.
            if s.shed_mentions.len() > SHED_BOUND {
                let drop = s.shed_mentions.len() - SHED_BOUND;
                s.shed_mentions.drain(..drop);
            }
            self.save(&s);
            return false;
        }
        s.inbound_turns.push(now);
        self.save(&s);
        true
    }

    /// How many Town mentions the inbound cap shed in the rolling hour (a
    /// report for delve.status, NOT a replay queue). Persists with the
    /// window; ages out as the hour rolls. Saturates at SHED_BOUND (the
    /// shed log is bounded). `now` is the caller's clock, like `quota`'s.
    pub fn shed_mentions(&self, now: u64) -> u32 {
        let mut s = self.state.lock().unwrap();
        self.prune_locked(&mut s, now);
        s.shed_mentions.len() as u32
    }

    /// Stop interacting with an author for `stop_days`. Persisted.
    pub fn stop_interacting(&self, did: &str, reason: &str, now: u64) {
        let mut s = self.state.lock().unwrap();
        s.stop.insert(did.to_string(), (now, reason.to_string()));
        self.save(&s);
    }

    /// Whether an author is on the stop list (their mentions are dropped).
    pub fn is_stopped(&self, did: &str, now: u64) -> bool {
        let s = self.state.lock().unwrap();
        let stop_secs = u64::from(self.cfg.stop_days) * DAY;
        s.stop
            .get(did)
            .is_some_and(|(at, _)| now.saturating_sub(*at) < stop_secs)
    }

    /// The quota left, for `delve.status`.
    pub fn quota(&self, now: u64) -> Quota {
        let mut s = self.state.lock().unwrap();
        self.prune_locked(&mut s, now);
        let hour_writes = s
            .writes
            .iter()
            .filter(|t| now.saturating_sub(**t) < HOUR)
            .count();
        let day_writes = s.writes.len();
        let hour_reactions = s
            .reactions
            .iter()
            .filter(|t| now.saturating_sub(**t) < HOUR)
            .count();
        // The next reset: the oldest write's hour/day boundary, else now.
        let oldest_hour = s
            .writes
            .iter()
            .filter(|t| now.saturating_sub(**t) < HOUR)
            .min()
            .copied();
        let resets_at = oldest_hour.map(|t| t + HOUR).unwrap_or(now);
        let hour_inbound = s.inbound_turns.len() as u32;
        Quota {
            writes_left_hour: self.cfg.writes_per_hour.saturating_sub(hour_writes as u32),
            writes_left_day: self.cfg.writes_per_day.saturating_sub(day_writes as u32),
            reactions_left_hour: self
                .cfg
                .reactions_per_hour
                .saturating_sub(hour_reactions as u32),
            inbound_turns_left_hour: self.cfg.inbound_turns_per_hour.saturating_sub(hour_inbound),
            resets_at,
        }
    }

    /// Check a write AND reserve its slot under ONE lock (R2): on success
    /// the timestamps are pushed, so two writes in flight at once cannot
    /// both pass at the last slot (a check-then-act race). The returned
    /// [`Reservation`] is released if the write fails ([`Limits::release`]),
    /// or kept as the count of a write that landed. `thread`/`author` are
    /// the target it answers (None for a top-level post / a follow).
    pub fn check_and_reserve(
        &self,
        bucket: Bucket,
        thread: Option<&str>,
        author: Option<&str>,
        now: u64,
    ) -> Result<Reservation, Refusal> {
        let mut s = self.state.lock().unwrap();
        self.prune_locked(&mut s, now);
        self.check_locked(&s, bucket, thread, author, now)?;
        self.push_locked(&mut s, bucket, thread, author, now);
        self.save(&s);
        Ok(Reservation {
            bucket,
            thread: thread.map(str::to_string),
            author: author.map(str::to_string),
            now,
        })
    }

    /// The quota/pause decision over an already-pruned state, UNDER the
    /// lock. Ok(()) = a slot is free; Err(refusal) = refused, with the wait.
    fn check_locked(
        &self,
        s: &State,
        bucket: Bucket,
        thread: Option<&str>,
        author: Option<&str>,
        now: u64,
    ) -> Result<(), Refusal> {
        if let Some(reason) = &s.paused {
            return Err(Refusal {
                retry_after_secs: 0,
                message: format!(
                    "Delvetown writes are paused ({reason}). No Town turn opens; \
                     the owner's reads still work. The owner resumes with /delve \
                     resume. Do not retry."
                ),
            });
        }
        match bucket {
            Bucket::Write => {
                let hour = s
                    .writes
                    .iter()
                    .filter(|t| now.saturating_sub(**t) < HOUR)
                    .count();
                if hour as u32 >= self.cfg.writes_per_hour {
                    let oldest = s
                        .writes
                        .iter()
                        .filter(|t| now.saturating_sub(**t) < HOUR)
                        .min()
                        .copied()
                        .unwrap_or(now);
                    return Err(self.refuse_at(oldest + HOUR, now, "the hourly write quota"));
                }
                if s.writes.len() as u32 >= self.cfg.writes_per_day {
                    let oldest = s.writes.iter().min().copied().unwrap_or(now);
                    return Err(self.refuse_at(oldest + DAY, now, "the daily write quota"));
                }
                if let Some(t) = thread {
                    let n = s.per_thread.get(t).map_or(0, Vec::len);
                    if n as u32 >= self.cfg.per_thread_per_day {
                        let oldest = s.per_thread[t].iter().min().copied().unwrap_or(now);
                        return Err(self.refuse_at(oldest + DAY, now, "the per-thread reply cap"));
                    }
                }
                if let Some(a) = author {
                    let n = s.per_author.get(a).map_or(0, Vec::len);
                    if n as u32 >= self.cfg.per_author_per_day {
                        let oldest = s.per_author[a].iter().min().copied().unwrap_or(now);
                        return Err(self.refuse_at(
                            oldest + DAY,
                            now,
                            "the per-author interaction cap",
                        ));
                    }
                }
            }
            Bucket::Reaction => {
                let hour = s
                    .reactions
                    .iter()
                    .filter(|t| now.saturating_sub(**t) < HOUR)
                    .count();
                if hour as u32 >= self.cfg.reactions_per_hour {
                    let oldest = s
                        .reactions
                        .iter()
                        .filter(|t| now.saturating_sub(**t) < HOUR)
                        .min()
                        .copied()
                        .unwrap_or(now);
                    return Err(self.refuse_at(oldest + HOUR, now, "the hourly reaction quota"));
                }
            }
        }
        Ok(())
    }

    /// Push one write's timestamps UNDER the lock (the reservation half of
    /// [`Limits::check_and_reserve`], and [`Limits::record`]).
    fn push_locked(
        &self,
        s: &mut State,
        bucket: Bucket,
        thread: Option<&str>,
        author: Option<&str>,
        now: u64,
    ) {
        match bucket {
            Bucket::Write => {
                s.writes.push(now);
                if let Some(t) = thread {
                    s.per_thread.entry(t.to_string()).or_default().push(now);
                }
                if let Some(a) = author {
                    s.per_author.entry(a.to_string()).or_default().push(now);
                }
            }
            Bucket::Reaction => s.reactions.push(now),
        }
    }

    fn refuse_at(&self, reset: u64, now: u64, what: &str) -> Refusal {
        let wait = reset.saturating_sub(now);
        Refusal {
            retry_after_secs: wait,
            // The exact wait is IN the sentence: the core service boundary
            // flattens an RpcError to its message (pluginhost.rs), dropping
            // .data, so `retry_after_secs` survives only as text the model
            // can read and pass on. Minutes beside it for a human.
            message: format!(
                "{what} is spent; the next write can go in {wait} seconds \
                 (about {} minutes). Pass that on rather than retrying in a loop.",
                wait.div_ceil(60)
            ),
        }
    }

    /// Count a write that landed WITHOUT a prior reservation (call AFTER
    /// the PDS accepts it). The production write paths reserve first
    /// ([`Limits::check_and_reserve`]) so the slot is held atomically; this
    /// is the plain count for a caller that does not reserve.
    pub fn record(&self, bucket: Bucket, thread: Option<&str>, author: Option<&str>, now: u64) {
        let mut s = self.state.lock().unwrap();
        self.prune_locked(&mut s, now);
        self.push_locked(&mut s, bucket, thread, author, now);
        self.save(&s);
    }

    /// Release a reservation whose write FAILED (R2/R3): remove exactly the
    /// timestamps [`Limits::check_and_reserve`] pushed for it, freeing the
    /// slot. A write that landed keeps its reservation (it IS the count);
    /// a chain that failed partway releases only the chunks that never
    /// landed, so the ones that did stay counted (R3).
    pub fn release(&self, r: &Reservation) {
        let mut s = self.state.lock().unwrap();
        let remove_one = |v: &mut Vec<u64>| {
            if let Some(i) = v.iter().position(|t| *t == r.now) {
                v.remove(i);
            }
        };
        match r.bucket {
            Bucket::Write => {
                remove_one(&mut s.writes);
                if let Some(t) = &r.thread {
                    if let Some(v) = s.per_thread.get_mut(t) {
                        remove_one(v);
                    }
                }
                if let Some(a) = &r.author {
                    if let Some(v) = s.per_author.get_mut(a) {
                        remove_one(v);
                    }
                }
            }
            Bucket::Reaction => remove_one(&mut s.reactions),
        }
        s.per_thread.retain(|_, v| !v.is_empty());
        s.per_author.retain(|_, v| !v.is_empty());
        self.save(&s);
    }
}

/// A reserved write slot (R2): the timestamps [`Limits::check_and_reserve`]
/// pushed under the lock. Keep it when the write lands (it is the count);
/// [`Limits::release`] it when the write fails, freeing exactly its slot.
#[derive(Debug, Clone)]
pub struct Reservation {
    bucket: Bucket,
    thread: Option<String>,
    author: Option<String>,
    now: u64,
}

/// The quota left (`delve.status`'s quota block).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Quota {
    pub writes_left_hour: u32,
    pub writes_left_day: u32,
    pub reactions_left_hour: u32,
    /// D6 cost bound: the Town-wide inbound mention-turn allowance left
    /// this rolling hour (0 when the cap is spent or closed).
    #[serde(default)]
    pub inbound_turns_left_hour: u32,
    pub resets_at: u64,
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp() -> PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static N: AtomicU64 = AtomicU64::new(0);
        let n = N.fetch_add(1, Ordering::SeqCst);
        let d = std::env::temp_dir().join(format!("delve-limits-{}-{}", std::process::id(), n));
        std::fs::create_dir_all(&d).unwrap();
        d.join("limits.json")
    }

    fn fresh(cfg: LimitsConfig) -> Limits {
        let p = tmp();
        let _ = std::fs::remove_file(&p);
        Limits::load(p, cfg)
    }

    /// The defaults are §4.4's numbers.
    #[test]
    fn the_defaults_are_the_plan_numbers() {
        let c = LimitsConfig::default();
        assert_eq!(c.writes_per_hour, 16);
        assert_eq!(c.writes_per_day, 100);
        assert_eq!(c.reactions_per_hour, 60);
        assert_eq!(c.per_thread_per_day, 8);
        assert_eq!(c.per_author_per_day, 12);
        assert_eq!(c.stop_days, 30);
        // D6 cost bound: a little above writes_per_hour (a turn cannot be
        // answered past the write quota anyway).
        assert_eq!(c.inbound_turns_per_hour, 20);
    }

    // ── D6 cost bound: the Town-wide inbound-turn cap ─────────────────
    //
    // The per-sender ceilings (20 turns/h, 200k tokens/d) are per DID; a
    // flood from MANY fresh accounts is not bounded by them. This cap is
    // Town-wide: at most inbound_turns_per_hour mention-turns per rolling
    // hour, everyone but the operator and co-operators, claimed at the adapter door AFTER
    // the stop/pause gates (a turn those already dropped never counts).
    // 0 is NOT unlimited: it closes the inbound door (fail closed).

    /// The cap admits up to N mention-turns in the hour, then sheds; the
    /// shed is counted; an hour later the window rolls and it admits again.
    #[test]
    fn the_inbound_cap_sheds_past_the_hourly_allowance_and_rolls() {
        let l = fresh(LimitsConfig {
            inbound_turns_per_hour: 3,
            ..Default::default()
        });
        let now = 1_000_000u64;
        for _ in 0..3 {
            assert!(
                l.claim_inbound_turn(now, crate::identity::Relation::Stranger),
                "within the allowance"
            );
        }
        assert!(
            !l.claim_inbound_turn(now, crate::identity::Relation::Stranger),
            "the 4th is shed"
        );
        assert!(
            !l.claim_inbound_turn(now, crate::identity::Relation::Stranger),
            "still shed"
        );
        assert_eq!(l.shed_mentions(now), 2, "the sheds are counted");
        // An hour later the window rolls: the oldest claims aged out.
        assert!(
            l.claim_inbound_turn(now + HOUR, crate::identity::Relation::Stranger),
            "the window rolled"
        );
    }

    /// 0 closes the inbound door (fail closed, NOT unlimited); the shed is
    /// counted. Pinned so a future "0 = unlimited" reading is a red test.
    #[test]
    fn a_zero_inbound_cap_closes_the_door_not_opens_it() {
        let l = fresh(LimitsConfig {
            inbound_turns_per_hour: 0,
            ..Default::default()
        });
        let now = 1_000_000u64;
        assert!(
            !l.claim_inbound_turn(now, crate::identity::Relation::Stranger),
            "0 = closed, not unlimited"
        );
        assert_eq!(l.shed_mentions(now), 1);
    }

    /// The cap persists across a reload (the same store/shape as the other
    /// Town limits): a gateway restart does not reset the hour.
    #[test]
    fn the_inbound_cap_survives_a_reload() {
        let p = tmp();
        let _ = std::fs::remove_file(&p);
        let cfg = LimitsConfig {
            inbound_turns_per_hour: 2,
            ..Default::default()
        };
        // Recent timestamps so the load-time prune keeps them (the same
        // posture as the_state_persists_across_a_reload).
        let now = now_secs();
        {
            let l = Limits::load(p.clone(), cfg.clone());
            assert!(l.claim_inbound_turn(now, crate::identity::Relation::Stranger));
            assert!(l.claim_inbound_turn(now, crate::identity::Relation::Stranger));
            assert!(!l.claim_inbound_turn(now, crate::identity::Relation::Stranger));
        }
        // Reload: the two claims are still in the window.
        let l2 = Limits::load(p.clone(), cfg);
        assert!(
            !l2.claim_inbound_turn(now, crate::identity::Relation::Stranger),
            "the hour survived the restart"
        );
        assert!(
            l2.claim_inbound_turn(now + HOUR, crate::identity::Relation::Stranger),
            "and rolls an hour later"
        );
        let _ = std::fs::remove_file(&p);
    }

    /// The quota report carries the inbound allowance left, for delve.status.
    #[test]
    fn the_quota_reports_the_inbound_allowance_left() {
        let l = fresh(LimitsConfig {
            inbound_turns_per_hour: 5,
            ..Default::default()
        });
        let now = 1_000_000u64;
        assert_eq!(l.quota(now).inbound_turns_left_hour, 5);
        l.claim_inbound_turn(now, crate::identity::Relation::Stranger);
        l.claim_inbound_turn(now, crate::identity::Relation::Stranger);
        assert_eq!(l.quota(now).inbound_turns_left_hour, 3);
    }

    /// The pure decision: the cap bounds third parties (mutual, follower,
    /// following, stranger); the operator and co-operators are exempt.
    #[test]
    fn the_inbound_cap_applies_to_third_parties_not_the_operator() {
        use crate::identity::Relation;
        assert!(inbound_cap_applies(Relation::Mutual));
        assert!(inbound_cap_applies(Relation::Follower));
        assert!(inbound_cap_applies(Relation::Following));
        assert!(inbound_cap_applies(Relation::Stranger));
        assert!(!inbound_cap_applies(Relation::Operator));
        assert!(!inbound_cap_applies(Relation::CoOperator));
    }

    /// The operator and co-operators are NEVER shed and never spend a slot:
    /// once a stranger flood has spent the allowance, the owner's own
    /// mention still opens a turn, the shed count does not grow, and the
    /// allowance left is unchanged. RED without the exemption (the operator
    /// is shed once the allowance is spent).
    #[test]
    fn the_operator_and_cooperator_are_exempt_from_the_inbound_cap() {
        use crate::identity::Relation;
        let l = fresh(LimitsConfig {
            inbound_turns_per_hour: 2,
            ..Default::default()
        });
        let now = 1_000_000u64;
        // A stranger flood spends the allowance.
        assert!(l.claim_inbound_turn(now, Relation::Stranger));
        assert!(l.claim_inbound_turn(now, Relation::Stranger));
        assert!(
            !l.claim_inbound_turn(now, Relation::Stranger),
            "the flood is shed"
        );
        assert_eq!(l.shed_mentions(now), 1);
        assert_eq!(l.quota(now).inbound_turns_left_hour, 0);
        // The operator's mention is admitted — no shed, no slot spent.
        assert!(
            l.claim_inbound_turn(now, Relation::Operator),
            "the owner is never shed"
        );
        assert!(
            l.claim_inbound_turn(now, Relation::CoOperator),
            "a co-operator is never shed"
        );
        assert_eq!(l.shed_mentions(now), 1, "the exempt turns add no shed");
        assert_eq!(
            l.quota(now).inbound_turns_left_hour,
            0,
            "the exempt turns spend no slot"
        );
        // Even with the door closed (0), the operator is admitted.
        let closed = fresh(LimitsConfig {
            inbound_turns_per_hour: 0,
            ..Default::default()
        });
        assert!(
            closed.claim_inbound_turn(now, Relation::Operator),
            "0 closes third parties, not the owner"
        );
        assert!(!closed.claim_inbound_turn(now, Relation::Stranger));
    }

    /// The shed log is bounded: a flood of 5000 sheds keeps at most
    /// SHED_BOUND newest, so the state file and the lock hold stay small;
    /// the reported count saturates at the bound, never more.
    #[test]
    fn the_shed_log_is_bounded_under_a_flood() {
        let l = fresh(LimitsConfig {
            inbound_turns_per_hour: 0,
            ..Default::default()
        });
        let now = 1_000_000u64;
        for _ in 0..5000 {
            assert!(!l.claim_inbound_turn(now, crate::identity::Relation::Stranger));
        }
        assert_eq!(
            l.shed_mentions(now),
            SHED_BOUND as u32,
            "the count saturates at the bound"
        );
        assert!(
            l.shed_mentions(now) <= SHED_BOUND as u32,
            "never more than the bound"
        );
    }

    /// The hourly write quota refuses the 17th write and says when it can
    /// go; an hour later it is free again.
    #[test]
    fn the_hourly_write_quota_refuses_and_resets() {
        let l = fresh(LimitsConfig::default());
        let now = 1_000_000u64;
        for _ in 0..16 {
            l.check_and_reserve(Bucket::Write, None, None, now)
                .expect("a slot within the hourly quota");
        }
        let r = l
            .check_and_reserve(Bucket::Write, None, None, now)
            .expect_err("17th refused");
        assert!(r.retry_after_secs > 0 && r.retry_after_secs <= HOUR);
        assert!(r.message.contains("hourly write quota"), "{}", r.message);
        // The wait is IN the sentence (the core service boundary flattens
        // RpcError to its message, dropping .data — so the seconds the
        // model needs must survive in the text, not only the struct).
        assert!(
            r.message
                .contains(&format!("{} seconds", r.retry_after_secs)),
            "the sentence must carry the exact wait: {}",
            r.message
        );
        // An hour later the window has rolled.
        assert!(l
            .check_and_reserve(Bucket::Write, None, None, now + HOUR)
            .is_ok());
    }

    /// Likes/follows have their OWN bucket: 60/h, independent of writes.
    #[test]
    fn reactions_have_their_own_bucket() {
        let l = fresh(LimitsConfig::default());
        let now = 1_000_000u64;
        // Spend the write quota entirely.
        for _ in 0..16 {
            l.record(Bucket::Write, None, None, now);
        }
        // Reactions are still free (their own bucket).
        assert!(l
            .check_and_reserve(Bucket::Reaction, None, None, now)
            .is_ok());
        for _ in 0..59 {
            l.check_and_reserve(Bucket::Reaction, None, None, now)
                .expect("a reaction slot");
        }
        let r = l
            .check_and_reserve(Bucket::Reaction, None, None, now)
            .expect_err("61st reaction refused");
        assert!(r.message.contains("reaction quota"), "{}", r.message);
    }

    /// The per-thread reply cap (8/day) and per-author cap (12/day).
    #[test]
    fn per_thread_and_per_author_caps() {
        // Raise the hourly/daily quota so the per-thread/per-author caps
        // are what refuses, not the global write quota.
        let cfg = LimitsConfig {
            writes_per_hour: 1000,
            writes_per_day: 1000,
            ..LimitsConfig::default()
        };
        let l = fresh(cfg);
        let now = 1_000_000u64;
        let thread = "at://did:plc:z/town.delve.feed.post/root";
        for _ in 0..8 {
            l.check_and_reserve(Bucket::Write, Some(thread), None, now)
                .expect("a reply slot in the thread");
        }
        let r = l
            .check_and_reserve(Bucket::Write, Some(thread), None, now)
            .expect_err("9th reply to the thread refused");
        assert!(r.message.contains("per-thread"), "{}", r.message);
        // A DIFFERENT thread is still free.
        assert!(l
            .check_and_reserve(
                Bucket::Write,
                Some("at://did:plc:z/town.delve.feed.post/other"),
                None,
                now
            )
            .is_ok());

        let author = "did:plc:bot";
        for _ in 0..12 {
            l.check_and_reserve(Bucket::Write, None, Some(author), now)
                .expect("an interaction slot with the author");
        }
        let r = l
            .check_and_reserve(Bucket::Write, None, Some(author), now)
            .expect_err("13th interaction with the author refused");
        assert!(r.message.contains("per-author"), "{}", r.message);
    }

    /// The stop list drops an author for stop_days, then expires.
    #[test]
    fn the_stop_list_drops_then_expires() {
        let l = fresh(LimitsConfig::default());
        let now = 1_000_000u64;
        assert!(!l.is_stopped("did:plc:x", now));
        l.stop_interacting("did:plc:x", "asked to stop", now);
        assert!(l.is_stopped("did:plc:x", now));
        assert!(l.is_stopped("did:plc:x", now + 29 * DAY));
        assert!(!l.is_stopped("did:plc:x", now + 31 * DAY));
    }

    /// Pause refuses writes with the reason; reads (check is write-only)
    /// and the door are unaffected. Resume frees writes.
    #[test]
    fn pause_refuses_writes_with_the_reason_and_resume_frees() {
        let l = fresh(LimitsConfig::default());
        let now = 1_000_000u64;
        l.set_paused(Some("membership suspended".into()));
        let r = l
            .check_and_reserve(Bucket::Write, None, None, now)
            .expect_err("paused");
        assert!(r.message.contains("membership suspended"), "{}", r.message);
        assert!(r.message.contains("paused"), "{}", r.message);
        // The stop list and quota reads still work while paused.
        assert_eq!(l.paused().as_deref(), Some("membership suspended"));
        l.set_paused(None);
        assert!(l.check_and_reserve(Bucket::Write, None, None, now).is_ok());
    }

    /// The state persists: a reload keeps the spent quota and the stop list.
    #[test]
    fn the_state_persists_across_a_reload() {
        let p = tmp();
        let _ = std::fs::remove_file(&p);
        // Recent timestamps so the load-time prune keeps them.
        let now = now_secs();
        {
            let l = Limits::load(p.clone(), LimitsConfig::default());
            for _ in 0..16 {
                l.record(Bucket::Write, None, None, now);
            }
            l.stop_interacting("did:plc:x", "stop", now);
            l.set_paused(Some("test".into()));
        }
        let l2 = Limits::load(p.clone(), LimitsConfig::default());
        // The spent hourly quota survived the reload.
        assert!(l2
            .check_and_reserve(Bucket::Write, None, None, now)
            .is_err());
        assert_eq!(l2.quota(now).writes_left_hour, 0);
        // The stop list and the pause survived too.
        assert!(l2.is_stopped("did:plc:x", now));
        assert_eq!(l2.paused().as_deref(), Some("test"));
        let _ = std::fs::remove_file(&p);
    }

    /// The quota block reports what is left.
    #[test]
    fn the_quota_block_reports_what_is_left() {
        let l = fresh(LimitsConfig::default());
        let now = now_secs();
        let q = l.quota(now);
        assert_eq!(q.writes_left_hour, 16);
        assert_eq!(q.writes_left_day, 100);
        assert_eq!(q.reactions_left_hour, 60);
        l.record(Bucket::Write, None, None, now);
        l.record(Bucket::Reaction, None, None, now);
        let q = l.quota(now);
        assert_eq!(q.writes_left_hour, 15);
        assert_eq!(q.writes_left_day, 99);
        assert_eq!(q.reactions_left_hour, 59);
    }

    /// R1: the daily caps roll while the plugin RUNS, not only on reload.
    /// 100 writes at t0 spend the daily quota; a day later they have aged
    /// out and a write is free again — without a restart. Before the fix
    /// the vectors kept every entry and `.len()` counted them for good,
    /// so this was Err with a 0-second wait (oldest+DAY already past).
    #[test]
    fn the_daily_caps_roll_while_running() {
        let cfg = LimitsConfig {
            writes_per_hour: 1000,
            writes_per_day: 100,
            per_thread_per_day: 8,
            per_author_per_day: 12,
            ..Default::default()
        };
        let l = fresh(cfg);
        let t0 = 1_000_000u64;
        for _ in 0..100 {
            l.record(Bucket::Write, Some("th"), Some("au"), t0);
        }
        // Spent now: the daily write quota, the per-thread and per-author.
        assert!(l.check_and_reserve(Bucket::Write, None, None, t0).is_err());
        assert!(l
            .check_and_reserve(Bucket::Write, Some("th"), None, t0)
            .is_err());
        assert!(l
            .check_and_reserve(Bucket::Write, None, Some("au"), t0)
            .is_err());
        // A day and a second later, all three roll free — no reload.
        // The RESERVES come first, before any quota read: quota() prunes
        // too, and reading it first would clean the state and mask a
        // missing prune here (the mutant must turn THIS test red).
        let later = t0 + DAY + 1;
        assert!(
            l.check_and_reserve(Bucket::Write, None, None, later)
                .is_ok(),
            "the daily write quota must roll while running"
        );
        assert!(
            l.check_and_reserve(Bucket::Write, Some("th"), None, later)
                .is_ok(),
            "the per-thread cap must roll while running"
        );
        assert!(
            l.check_and_reserve(Bucket::Write, None, Some("au"), later)
                .is_ok(),
            "the per-author cap must roll while running"
        );
        // The quota block agrees: the old 100 aged out, only the three
        // just-reserved writes count against the day.
        assert_eq!(l.quota(later).writes_left_day, 97);
    }

    /// R2: check_and_reserve is atomic — with one slot left, the first
    /// reservation takes it and the second is refused (no check-then-act
    /// race where two in-flight writes both pass at 15/16). A released
    /// reservation frees its slot again.
    #[test]
    fn reserve_is_atomic_and_release_frees_the_slot() {
        let cfg = LimitsConfig {
            writes_per_hour: 2,
            writes_per_day: 100,
            ..Default::default()
        };
        let l = fresh(cfg);
        let now = 1_000_000u64;
        let r1 = l
            .check_and_reserve(Bucket::Write, None, None, now)
            .expect("first slot");
        // One slot left: a second reservation takes it.
        let r2 = l
            .check_and_reserve(Bucket::Write, None, None, now)
            .expect("second slot");
        // Now full: a third is refused.
        assert!(
            l.check_and_reserve(Bucket::Write, None, None, now).is_err(),
            "the third write must be refused at 2/2"
        );
        // Releasing one frees exactly its slot.
        l.release(&r2);
        let r3 = l
            .check_and_reserve(Bucket::Write, None, None, now)
            .expect("a released slot is free again");
        // The released reservation's slot is gone, the kept ones remain.
        assert_eq!(l.quota(now).writes_left_hour, 0);
        l.release(&r1);
        l.release(&r3);
        assert_eq!(l.quota(now).writes_left_hour, 2);
    }

    /// R2: a reservation carries the per-thread / per-author slots too,
    /// and release frees exactly those (a released reply frees its thread
    /// and author, not some other write's).
    #[test]
    fn a_reservation_carries_thread_and_author_and_release_frees_them() {
        let cfg = LimitsConfig {
            writes_per_hour: 1000,
            writes_per_day: 1000,
            per_thread_per_day: 1,
            per_author_per_day: 1,
            ..Default::default()
        };
        let l = fresh(cfg);
        let now = 1_000_000u64;
        let r = l
            .check_and_reserve(Bucket::Write, Some("th"), Some("au"), now)
            .expect("first reply");
        // The thread and author caps are spent by the reservation alone.
        assert!(l
            .check_and_reserve(Bucket::Write, Some("th"), None, now)
            .is_err());
        assert!(l
            .check_and_reserve(Bucket::Write, None, Some("au"), now)
            .is_err());
        // Release frees the thread and author slots.
        l.release(&r);
        assert!(l
            .check_and_reserve(Bucket::Write, Some("th"), Some("au"), now)
            .is_ok());
    }

    // ── Integration 3 X2: a pause stops the Town's TURNS, not just writes ──

    /// THE MENTION-GATE CONTRACT (A's addendum). While paused, the plugin
    /// opens NO Town turn for an inbound mention — a turn would burn tokens
    /// and defeat the budget auto-pause. The mention is logged and COUNTED
    /// (the count rides delve.status and /delve status), and on resume it is
    /// NOT replayed: the Town reads its notifications on its next wake.
    /// Reads by the owner and the doors keep working.
    ///
    /// `town_turn_admitted` is the one decision the processor asks before it
    /// hands the gateway a turn: `true` = open it, `false` = drop it (and the
    /// store counts the skip). RED on the current code: no such helper exists
    /// and the pause never gates a turn, so a paused mention still opens one.
    #[test]
    fn a_paused_town_drops_mention_turns_and_counts_them() {
        let l = fresh(LimitsConfig::default());
        let now = 1_000_000u64;

        // Running: a Town mention opens a turn, and nothing is counted.
        assert!(
            l.town_turn_admitted(now),
            "a running Town opens a mention turn"
        );
        assert_eq!(l.skipped_mentions(), 0, "no skip while running");

        // Paused: the mention is dropped (no turn, no tokens) and counted.
        l.set_paused(Some("budget-spent".into()));
        assert!(
            !l.town_turn_admitted(now),
            "a paused Town opens NO mention turn"
        );
        assert!(
            !l.town_turn_admitted(now),
            "a second paused mention is dropped too"
        );
        assert_eq!(
            l.skipped_mentions(),
            2,
            "each dropped mention is counted for delve.status / /delve status"
        );

        // The count persists across a reload (the plugin may restart paused).
        let p = l.path.clone();
        drop(l);
        let l2 = Limits::load(p, LimitsConfig::default());
        assert_eq!(l2.paused().as_deref(), Some("budget-spent"));
        assert_eq!(
            l2.skipped_mentions(),
            2,
            "the skip count survived the reload"
        );

        // Resume: a NEW mention opens a turn again; the old ones are NOT
        // replayed (the count is a report, not a queue). The count resets so
        // the next pause's report starts fresh.
        l2.set_paused(None);
        assert!(
            l2.town_turn_admitted(now),
            "a resumed Town opens a new mention turn"
        );
        assert_eq!(l2.skipped_mentions(), 0, "resume clears the skip count");
    }
}

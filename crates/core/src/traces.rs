/* 
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. 
If a copy of the MPL was not distributed with this file, 
You can obtain one at https://mozilla.org/MPL/2.0/. 
*/
//! Why a decision came out the way it did.
//! 
//! This is not engine debugging - the `logging` feature already dumps raw scores, rescaled scores
//! and curves per consideration. What this answers is a different question: *why did this AI
//! pick that Action, and what did it reject*, in terms a human can read without a spreadsheet.
//! 
//! Two things follow from that.
//! 
//! **It is always focused on one AI.** A full trace of every candidate is a combinatorial bound -
//! SmartObjects x templates x contexts x AIs - so there is no useful all-on mode to offer. Focus
//! is mandatory, which also means the recording path costs every other AI a single comparison.
//! 
//! **It keeps runner-ups, not everything.** When a better candidate displaces the current best,
//! the displaced one is drawn into a small bounded set of slots. That is the only moment the
//! information exists anyway, and the set is capped so a decision costs a fixed amount to trace.
//! 
//! What the slots cannot see: candidates skipped by the priority ceiling and candidates cut short
//! by a zero-scoring consideration never get displaced, because they never became the best. The
//! first is covered by [`TraceCounters`], the second does get a slot of its own - a candidate that
//! was winning until one consideration refused it is usually the most informative line in a trace.

use bevy::prelude::*;

use crate::identifiers::ConsiderationIdentifier;
use crate::identifiers::ActionId;
use crate::types::{ActionContextRef, ActionScore, CraniumKvMap, CraniumList};

/// Runner-up slots a focused decision keeps by default.
pub const DEFAULT_RUNNER_UP_CAPACITY: usize = 3;

/// Whether a trace distinguishes the targets an Action was scored against.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TraceGranularity {
    /// Contexts collapsed into the template: one entry per Action, carrying how many targets it
    /// saw and how many were dropped. The readable default for a UI panel.
    #[default]
    Template,

    /// One entry per (Action, Context) pair. For working out *which target* was wrong.
    Context,
}

/// What a trace entry is about - this is where granularity lives.
#[derive(Debug, Clone)]
pub enum TraceSubject {
    /// An Action, with its targets collapsed.
    Template {
        /// Which Action.
        action: ActionId,
        /// How many targets it was evaluated against.
        contexts_scanned: u32,
        /// How many of those were dropped before scoring.
        contexts_dropped: u32,
    },

    /// One Action against one target.
    Context {
        /// Which Action.
        action: ActionId,
        /// What it was done to.
        context: ActionContextRef,
    },
}

impl TraceSubject {
    /// The Action this entry is about, regardless of granularity.
    pub fn action(&self) -> &ActionId {
        match self {
            Self::Template { action, .. } => action,
            Self::Context { action, .. } => action,
        }
    }
}

/// How far a candidate got.
#[derive(Debug, Clone)]
pub enum TraceOutcome {
    /// Scored, and holding a slot. Rank 0 is the winner.
    Ranked {
        /// Final score.
        score: ActionScore,
        /// 0 for the winner, then 1.. in order.
        rank: u8,
    },

    /// Scored, then displaced by something better.
    Displaced {
        /// What it scored.
        score: ActionScore,
        /// What beat it.
        by: ActionScore,
    },

    /// Cut short: a consideration returned zero or nothing.
    Cut {
        /// The consideration that refused it.
        consideration: ConsiderationIdentifier,
        /// What it had accumulated before the refusal.
        progress: ActionScore,
    },

    /// Never evaluated: the running best was already at or above this template priority.
    BelowCeiling {
        /// This template priority.
        priority: ActionScore,
        /// The score that already met it.
        ceiling: ActionScore,
    },
}

impl TraceOutcome {
    /// How informative this outcome is: lower sorts first.
    fn tier(&self) -> u8 {
        match self {
            Self::Ranked { .. } | Self::Displaced { .. } => 0,
            Self::Cut { .. } => 1,
            Self::BelowCeiling { .. } => 2,
        }
    }

    /// The comparable value within a tier.
    fn weight(&self) -> ActionScore {
        match self {
            Self::Ranked { score, .. } | Self::Displaced { score, .. } => *score,
            Self::Cut { progress, .. } => *progress,
            Self::BelowCeiling { .. } => 0.0,
        }
    }
}

/// One line of a trace.
#[derive(Debug, Clone)]
pub struct TraceEntry {
    /// What was being scored.
    pub subject: TraceSubject,
    /// How far it got.
    pub outcome: TraceOutcome,
}

/// Per-decision totals.
/// 
/// Carried alongside the slots because slots are bounded: a full drawer can never show that
/// forty more candidates were skipped at the priority ceiling, and that is usually the answer.
#[derive(Debug, Clone, Copy, Default)]
pub struct TraceCounters {
    /// Candidates the decision looked at.
    pub candidates_seen: u32,

    /// Candidates skipped because the running best already met their priority.
    pub below_ceiling: u32,

    /// Candidates cut short by a consideration.
    pub cut: u32,

    /// Candidates that reached a final score.
    pub scored: u32,

    /// Targets dropped before scoring.
    pub contexts_dropped: u32,
}

/// The bounded runner-up drawer for one focused decision.
/// 
/// Built for one traced decision and dropped with it. An untraced decision never
/// constructs one at all.
#[derive(Debug, Clone, Default)]
pub struct TraceSink {
    capacity: usize,
    slots: CraniumList<TraceEntry>,
    visits: CraniumKvMap<ActionId, ContextCounts>,
}

/// How many targets an Action was evaluated against, and how many were dropped.
#[derive(Debug, Clone, Copy, Default)]
struct ContextCounts {
    scanned: u32,
    dropped: u32,
}

impl TraceSink {
    /// A drawer holding at most `capacity` runner-ups.
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity,
            slots: CraniumList::new(),
            visits: CraniumKvMap::new(),
        }
    }

    /// How many runner-ups this drawer holds.
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// How many runner-ups are held right now.
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    /// The runner-ups, best first.
    pub fn slots(&self) -> &[TraceEntry] {
        self.slots.as_slice()
    }

    /// Takes the runner-ups out, leaving the drawer empty.
    pub fn take_slots(&mut self) -> CraniumList<TraceEntry> {
        self.slots.clone()
    }

    /// Empties the drawer, keeping its allocation.
    pub fn clear(&mut self) {
        self.slots.clear();
        self.visits.clear();
    }

    /// Notes that an Action was evaluated against one more target.
    pub fn note_scanned(&mut self, action: &ActionId) {
        self.visits.entry(action.clone()).or_default().scanned += 1;
    }

    /// Notes that a target was dropped before it could be scored.
    pub fn note_dropped(&mut self, action: &ActionId) {
        self.visits.entry(action.clone()).or_default().dropped += 1;
    }

    /// Builds a subject at the requested grain, using the visit counts for templates.
    pub fn subject(
        &self,
        action: &ActionId,
        context: &ActionContextRef,
        granularity: TraceGranularity,
    ) -> TraceSubject {
        match granularity {
            TraceGranularity::Context => TraceSubject::Context {
                action: action.clone(),
                context: context.clone(),
            },

            TraceGranularity::Template => {
                let counts = self.visits.get(action).copied().unwrap_or_default();

                TraceSubject::Template {
                    action: action.clone(),
                    // At least one: an entry only exists because it was evaluated.
                    contexts_scanned: counts.scanned.max(1),
                    contexts_dropped: counts.dropped,
                }
            }
        }
    }

    /// Draws a candidate in, if it ranks high enough to earn a slot.
    /// 
    /// Insertion is by outcome tier first, then by weight, which is what keeps a flood of
    /// ceiling skips from evicting a scored runner-up.
    pub fn consider(&mut self, entry: TraceEntry) {
        if self.capacity == 0 {
            return;
        }

        let index = self
            .slots
            .iter()
            .position(|existing| Self::is_worse(existing, &entry))
            .unwrap_or(self.slots.len())
        ;

        self.slots.insert(index, entry);
        self.slots.truncate(self.capacity);
    }

    fn is_worse(existing: &TraceEntry, new: &TraceEntry) -> bool {
        let existing_tier = existing.outcome.tier();
        let new_tier = new.outcome.tier();

        if existing_tier != new_tier {
            return existing_tier > new_tier;
        }

        existing.outcome.weight() < new.outcome.weight()
    }
}

/// Which AI is being interrogated, and at what grain.
/// 
/// The AI is mandatory by design: the fleet-wide version of this data is a combinatorial
/// bound, and a human reading a panel can only follow one breakdown at a time anyway.
#[derive(Resource, Debug, Clone, Default)]
pub struct TraceFocus {
    /// The only AI that records.
    pub ai: Option<Entity>,

    /// Actions to record. Empty means every Action the focused AI considers.
    pub templates: CraniumList<ActionId>,

    /// Reserved: Cranium does not carry SmartObject identity, so this cannot be consulted yet.
    pub smartobjects: CraniumList<Entity>,

    /// How finely targets are distinguished.
    pub granularity: TraceGranularity,

    /// Decisions left before focus expires. `u32::MAX` for until further notice.
    pub decisions_remaining: u32,
}

impl TraceFocus {
    /// Focuses on one AI for a fixed number of decisions.
    pub fn focused_on(ai: Entity, decisions: u32) -> Self {
        Self {
            ai: Some(ai),
            decisions_remaining: decisions,
            ..Default::default()
        }
    }

    /// Whether any AI is being traced right now.
    pub fn is_active(&self) -> bool {
        self.ai.is_some() && self.decisions_remaining > 0
    }

    /// Whether this AI and Action should be recorded.
    pub fn accepts(&self, ai: Entity, action: &ActionId) -> bool {
        if Some(ai) != self.ai || self.decisions_remaining == 0 {
            return false;
        }

        if self.templates.is_empty() {
            return true;
        }

        self.templates.iter().any(|wanted| wanted == action)
    }

    /// Spends one decision of the focus budget.
    pub fn spend_one(&mut self) {
        self.decisions_remaining = self.decisions_remaining.saturating_sub(1);
    }
}

/// What one focused decision did, ready to be read by a UI or a test.
#[derive(Debug, Clone)]
pub struct DecisionTrace {
    /// Correlates with the picked Action this decision produced.
    pub decision: u64,

    /// Which AI decided.
    pub ai: Entity,

    /// How to read the entries below.
    pub granularity: TraceGranularity,

    /// The Action that won, if one did.
    pub winner: Option<TraceEntry>,

    /// The runner-ups, best first.
    pub runner_ups: CraniumList<TraceEntry>,

    /// Totals behind the bounded slots.
    pub counters: TraceCounters,
}

/// Where traces are stashed for a UI or a test to read.
/// 
/// Interior mutability rather than `ResMut`: the decision engine walks its work in parallel
/// chunks, so it can only ever hold a shared reference to this.
/// 
/// One trace per AI, overwritten each decision. A panel shows the latest decision; the runner-up
/// slots inside that trace are what carry the recent history worth reading.
#[derive(Resource, Default)]
pub struct DecisionTraces {
    traces: crate::types::CraniumRwLock<CraniumKvMap<Entity, DecisionTrace>>,
    focus: crate::types::CraniumRwLock<TraceFocus>,
}

impl DecisionTraces {
    /// The most recent trace for an AI, if it has one.
    pub fn get(&self, ai: Entity) -> Option<DecisionTrace> {
        self.traces
            .read()
            .ok()
            .and_then(|guard| guard.get(&ai).cloned())
    }

    /// Stores a trace, replacing any earlier one for the same AI.
    pub fn store(&self, trace: DecisionTrace) {
        if let Ok(mut guard) = self.traces.write() {
            guard.insert(trace.ai, trace);
        }
    }

    /// Forgets the trace for an AI, e.g. when it stops being focused.
    pub fn forget(&self, ai: Entity) {
        if let Ok(mut guard) = self.traces.write() {
            guard.remove(&ai);
        }
    }

    /// How many AIs currently have a stored trace.
    pub fn len(&self) -> usize {
        self.traces.read().map(|guard| guard.len()).unwrap_or(0)
    }
}

/// Monotonic id, used to correlate a trace with the Action that was picked.
pub fn next_decision_id() -> u64 {
    use core::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(1);

    NEXT.fetch_add(1, Ordering::Relaxed)
}

impl DecisionTraces {
    /// Replaces the focus. `None` stops all recording.
    pub fn set_focus(&self, focus: TraceFocus) {
        if let Ok(mut guard) = self.focus.write() {
            *guard = focus;
        }
    }

    /// The current focus, if any.
    pub fn focus(&self) -> Option<TraceFocus> {
        self.focus.read().ok().map(|guard| guard.clone())
    }

    /// How finely the focused trace distinguishes targets.
    pub fn granularity(&self) -> TraceGranularity {
        self.focus
            .read()
            .map(|guard| guard.granularity)
            .unwrap_or_default()
    }

    /// Whether this AI is the one being traced.
    pub fn is_focused_on(&self, ai: Entity) -> bool {
        self.focus
            .read()
            .map(|guard| guard.is_active() && guard.ai == Some(ai))
            .unwrap_or(false)
    }
}

/// The in-progress trace for one focused decision.
/// 
/// Only built when the decision belongs to the traced AI, so an unfocused decision never
/// constructs a drawer or a counter block at all.
#[derive(Debug, Clone)]
pub struct ActiveTrace {
    /// How targets are distinguished in this trace.
    pub granularity: TraceGranularity,

    /// The runner-up drawer for this decision.
    pub sink: TraceSink,

    /// The per-decision totals behind the drawer.
    pub counters: TraceCounters,
}

impl ActiveTrace {
    /// A fresh trace for one decision, at the requested grain.
    pub fn new(granularity: TraceGranularity) -> Self {
        Self {
            granularity,
            sink: TraceSink::new(DEFAULT_RUNNER_UP_CAPACITY),
            counters: TraceCounters::default(),
        }
    }

    /// Folds the drawer and its totals into a finished trace for the winning candidate.
    pub fn finish(
        &mut self,
        decision: u64,
        ai: Entity,
        action: &ActionId,
        context: &ActionContextRef,
        score: ActionScore,
    ) -> DecisionTrace {
        let winner = TraceEntry {
            subject: self.sink.subject(action, context, self.granularity),
            outcome: TraceOutcome::Ranked { score, rank: 0 },
        };

        DecisionTrace {
            decision,
            ai,
            granularity: self.granularity,
            winner: Some(winner),
            runner_ups: self.sink.take_slots(),
            counters: self.counters,
        }
    }
}

/// Builds a subject at the requested grain.
pub fn subject_of(
    action: &ActionId,
    context: &ActionContextRef,
    granularity: TraceGranularity,
) -> TraceSubject {
    match granularity {
        TraceGranularity::Context => TraceSubject::Context {
            action: action.clone(),
            context: context.clone(),
        },

        // Contexts are not collapsed across the decision yet, so a template entry speaks for
        // the one target it was drawn from.
        TraceGranularity::Template => TraceSubject::Template {
            action: action.clone(),
            contexts_scanned: 1,
            contexts_dropped: 0,
        },
    }
}

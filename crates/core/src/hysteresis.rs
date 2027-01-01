/* 
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. 
If a copy of the MPL was not distributed with this file, 
You can obtain one at https://mozilla.org/MPL/2.0/. 
*/
//! Stock considerations for the two failure modes of a utility AI.
//! 
//! Thrashing: the AI flip-flops between two Actions that score nearly the same, so it never
//! finishes either. Perseveration: it keeps retrying something that just failed, because nothing
//! else scores better. One buffer answers both - [`ActionHistory`] on the AI - and both stock
//! considerations read it:
//! 
//! - [`incumbent_affinity`] attenuates every candidate that is *not* the Action currently running,
//!   which is a margin in favour of finishing what you started.
//! - [`recency_penalty`] takes a candidate to zero when that exact Action has just failed.
//! 
//! Both attenuate inside the scoring fold. Neither touches `priority`: priority is a static field
//! on a template shared by every AI using it, so a per-AI boost cannot be expressed that way, and
//! the multiplier would be applied after the intra-template context pruner anyway.
//! 
//! The history is ephemeral, and keeping it that way is up to the host: it is publicly
//! push-able, so the host that owns dispatch stays the single writer. Core neither attaches the
//! component nor records into it; a host that wants the buffer emptied on tier promotion or
//! after a load calls [`ActionHistory::clear`].

use bevy::prelude::*;

use crate::clock::CraniumClock;
use crate::considerations::{ConsiderationInputs, ConsiderationOutputs, ConsiderationParams};
use crate::identifiers::ActionId;
use crate::types::{ActionContextRef, ActionScore, CraniumList};

/// How many past Actions an [`ActionHistory`] keeps before the oldest is dropped.
/// 
/// Small on purpose: both stock considerations only ever ask about the incumbent and about very
/// recent failures, so a deeper buffer would cost memory to answer questions nobody asks.
pub const HISTORY_CAPACITY: usize = 8;

/// Ticks a failure keeps [`recency_penalty`] at zero when the Action does not say otherwise.
pub const DEFAULT_FAILURE_WINDOW_TICKS: u64 = 120;

/// How strongly [`incumbent_affinity`] favours the running Action when the Action does not say.
/// 
/// `0.1` means a rival must beat the incumbent by about eleven percent to take over.
pub const DEFAULT_INCUMBENT_MARGIN: ActionScore = 0.1;

/// How an Action left the history.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Reflect)]
pub enum Outcome {
    /// Still running; the incumbent.
    Running,
    /// Finished successfully.
    Succeeded,
    /// Gave up: stuck, timed out, or otherwise could not finish.
    Failed,
    /// Stopped by an external decision rather than a fault.
    Cancelled,
}

impl Outcome {
    /// Whether this outcome should stop the same Action being retried immediately.
    pub fn is_failure(&self) -> bool {
        matches!(self, Self::Failed)
    }

    /// Whether this Action just completed, so it should not immediately run again.
    pub fn is_completion(&self) -> bool {
        matches!(self, Self::Succeeded)
    }
}

/// One remembered Action: what ran, on what, when, and how it ended.
#[derive(Clone, Debug)]
pub struct HistoryEntry {
    /// Identity of the Action.
    pub action: ActionId,
    /// The Context it ran against - what the Action was done *to*.
    /// 
    /// Kept rather than hashed: a `ReflectMap` offers no guaranteed value hash, and a key-only
    /// digest would conflate two different targets of the same Action, which is precisely the
    /// case hysteresis has to distinguish.
    pub context: ActionContextRef,
    /// The tick it was recorded at.
    pub tick: u64,
    /// How it ended.
    pub outcome: Outcome,
}

/// A bounded, most-recent-first record of what this AI has been doing.
/// 
/// Hosts own the writer: push here from wherever Actions are actually dispatched and completed,
/// or let Cranium's own ActionTracker backend do it. Nothing in the decision loop writes it, so an
/// AI that never records simply has no hysteresis.
#[derive(Component, Debug, Default)]
pub struct ActionHistory {
    entries: CraniumList<HistoryEntry>,
}

impl ActionHistory {
    /// An empty history.
    pub fn new() -> Self {
        Self::default()
    }

    /// Records an Action, dropping the oldest entry when full.
    pub fn record(&mut self, entry: HistoryEntry) {
        self.entries.push(entry);

        while self.entries.len() > HISTORY_CAPACITY {
            self.entries.remove(0);
        }
    }

    /// Clears the history, e.g. on promotion or after a load.
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Closes out the Action currently running, in place.
    ///
    /// The counterpart to `record`: a host that knows an Action ended - finished its route,
    /// applied its turn, gave up - says so here rather than pushing a second entry for the same
    /// run. Nothing else can turn a `Running` entry into a `Succeeded` or `Failed` one, and
    /// [`recency_penalty`] reads exactly those two outcomes to stop an Action being retried the
    /// moment it is done, so without this the anti-perseveration half of the module cannot fire.
    ///
    /// Returns a copy of the entry that was concluded, or `None` when nothing was running.
    pub fn conclude(&mut self, outcome: Outcome) -> Option<HistoryEntry> {
        let entry = self
            .entries
            .iter_mut()
            .rev()
            .find(|entry| entry.outcome == Outcome::Running)?;

        entry.outcome = outcome;

        Some(entry.clone())
    }

    /// Closes out a specific Action, if it is the one running.
    ///
    /// [`conclude`](Self::conclude) assumes the caller knows that whatever is running has ended,
    /// which is true of a pick superseding it but not of a host reacting to one Action's own
    /// effect - a system that applies a turn runs every tick, and by then the AI may well have
    /// moved on to something else. This version says "that Action is done", and does nothing if
    /// that Action is not the incumbent.
    pub fn conclude_action(&mut self, action: &ActionId, outcome: Outcome) -> Option<HistoryEntry> {
        let entry = self
            .entries
            .iter_mut()
            .rev()
            .find(|entry| entry.outcome == Outcome::Running && entry.action == *action)?;

        entry.outcome = outcome;

        Some(entry.clone())
    }

    /// The entries, oldest first.
    pub fn entries(&self) -> &[HistoryEntry] {
        self.entries.as_slice()
    }

    /// How many Actions are remembered.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether nothing is remembered.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The Action currently running, if one is marked as such.
    pub fn incumbent(&self) -> Option<&HistoryEntry> {
        self.entries
            .iter()
            .rev()
            .find(|entry| entry.outcome == Outcome::Running)
    }

    /// The most recent entry matching this Action on this Context.
    pub fn most_recent(&self, action: &ActionId, context: &ActionContextRef) -> Option<&HistoryEntry> {
        self.entries
            .iter()
            .rev()
            .find(|entry| entry.action == *action && same_context(&entry.context, context))
    }

    /// The most recent entry for this Action, whatever it was aimed at.
    /// 
    /// The question [`cooldown`] asks: "how long ago did I last do this?" - as opposed to
    /// [`most_recent`](Self::most_recent)'s "how long ago did I last do this *to that*?".
    pub fn most_recent_any(&self, action: &ActionId) -> Option<&HistoryEntry> {
        self.entries.iter().rev().find(|entry| entry.action == *action)
    }
}

/// Whether two Contexts describe the same target.
/// 
/// Compares structurally, so an Action re-fetched on a later tick still matches its earlier run.
pub fn same_context(left: &ActionContextRef, right: &ActionContextRef) -> bool {
    if core::ptr::eq(left.as_ref(), right.as_ref()) {
        return true;
    }

    let left = &left.map;
    let right = &right.map;

    if left.len() != right.len() {
        return false;
    }

    left.iter_raw().all(|(marker_key, left_value)| {
        let key = marker_key.1.clone();

        right
            .iter_raw()
            .find(|(other_marker_key, _)| other_marker_key.0 == marker_key.0 && other_marker_key.1 == key)
            .and_then(|(_, right_value)| left_value.reflect_partial_eq(right_value))
            .unwrap_or(false)
    })
}

/// The parameter an Action uses to set its own incumbent margin.
pub const MARGIN_PARAM: &str = "margin";

/// The parameter an Action uses to set its own window, in ticks.
pub const WINDOW_PARAM: &str = "window";

/// The parameter an Action sets when it legitimately runs over and over.
pub const REPEATABLE_PARAM: &str = "repeatable";

/// The key [`incumbent_affinity`] is registered under.
pub const INCUMBENT_AFFINITY_KEY: &str = "cranium:incumbent_affinity";

/// The key [`recency_penalty`] is registered under.
pub const RECENCY_PENALTY_KEY: &str = "cranium:recency_penalty";

/// The key [`cooldown`] is registered under.
pub const COOLDOWN_KEY: &str = "cranium:cooldown";

/// The key [`commit_to_goal`] is registered under.
pub const COMMIT_TO_GOAL_KEY: &str = "cranium:commit_to_goal";

/// Ticks a pick keeps [`cooldown`] at zero when the Action does not say otherwise.
pub const DEFAULT_COOLDOWN_WINDOW_TICKS: u64 = DEFAULT_FAILURE_WINDOW_TICKS;

fn param_score(params: &ConsiderationParams, key: &str) -> Option<ActionScore> {
    params.get(key).and_then(|value| value.as_score())
}

/// Attenuates every candidate that is not the Action already running.
/// 
/// Returns `1.0` for the incumbent and `1.0 - margin` for everything else, so a rival has to
/// beat the incumbent by that margin to take over. An AI with no history scores neutrally.
/// 
/// Note that this never returns `None`: in Cranium a `None` Disqualifies the candidate, which
/// is the opposite of what a neutral no-opinion should do.
pub fn incumbent_affinity(
    inputs: ConsiderationInputs,
    histories: Query<&ActionHistory>,
) -> ConsiderationOutputs {
    let (ai, _pawn, context, action, params) = inputs.0;

    let Ok(history) = histories.get(ai) else {
        return Some(1.0);
    };

    let Some(incumbent) = history.incumbent() else {
        // Nothing is running, so there is no incumbent to defend.
        return Some(1.0);
    };

    let margin = param_score(&params, MARGIN_PARAM)
        .unwrap_or(DEFAULT_INCUMBENT_MARGIN)
        .clamp(0.0, 1.0);

    let is_incumbent =
        incumbent.action == action.id && same_context(&incumbent.context, &context);

    Some(if is_incumbent { 1.0 } else { 1.0 - margin })
}

/// Takes a candidate to zero when that exact Action has just failed or just finished.
/// 
/// Failure is the perseveration guard; completion is the same guard against repeating a chore
/// that is already done. An Action that legitimately repeats sets `repeatable` and opts out of
/// the completion half only - a failure is always worth backing off from.
pub fn recency_penalty(
    inputs: ConsiderationInputs,
    histories: Query<&ActionHistory>,
    clock: Res<CraniumClock>,
) -> ConsiderationOutputs {
    let (ai, _pawn, context, action, params) = inputs.0;

    let Ok(history) = histories.get(ai) else {
        return Some(1.0);
    };

    let Some(entry) = history.most_recent(&action.id, &context) else {
        return Some(1.0);
    };

    let window = param_score(&params, WINDOW_PARAM)
        .unwrap_or(DEFAULT_FAILURE_WINDOW_TICKS as ActionScore)
        .max(0.0) as u64;

    if clock.tick().saturating_sub(entry.tick) > window {
        return Some(1.0);
    }

    if entry.outcome.is_failure() {
        return Some(0.0);
    }

    let repeatable = params
        .get(REPEATABLE_PARAM)
        .and_then(|value| value.as_bool())
        .unwrap_or(false);

    if entry.outcome.is_completion() && !repeatable {
        return Some(0.0);
    }

    Some(1.0)
}

/// Takes a candidate to zero while this Action has been picked too recently, whatever at.
/// 
/// The Action-level sibling of [`recency_penalty`]. That one asks about a *target*: it forgives a
/// failure the moment the AI turns to something else. This one asks about the Action itself, and
/// exists for the Action that keeps being worth doing: clearing a corner, backing off, checking a
/// flank. Each corner is genuinely a different thing to do and none of them has failed, so no
/// per-target term can ever say "not again, not yet" - the AI does the same kind of thing to every
/// neighbour in turn and looks like it is stuck.
/// 
/// Window is `window` ticks from the *pick*, by default
/// [`DEFAULT_COOLDOWN_WINDOW_TICKS`]. It reads the newest entry for the Action in the history, so
/// the window is real time and not a count of entries - an AI that thinks twice as often gets the
/// same cooldown, not half of it. `repeatable` does nothing here: an Action that may repeat does
/// not want a cooldown in the first place.
pub fn cooldown(
    inputs: ConsiderationInputs,
    histories: Query<&ActionHistory>,
    clock: Res<CraniumClock>,
) -> ConsiderationOutputs {
    let (ai, _pawn, _context, action, params) = inputs.0;

    let Ok(history) = histories.get(ai) else {
        return Some(1.0);
    };

    let Some(entry) = history.most_recent_any(&action.id) else {
        return Some(1.0);
    };

    let window = param_score(&params, WINDOW_PARAM)
        .unwrap_or(DEFAULT_COOLDOWN_WINDOW_TICKS as ActionScore)
        .max(0.0) as u64;

    if clock.tick().saturating_sub(entry.tick) > window {
        return Some(1.0);
    }

    Some(0.0)
}

/// Scores the Context this Action is already running against, and nothing else.
/// 
/// `1.0` for the incumbent's own target, `0.0` for any other candidate of the same Action, `1.0`
/// for everything when this Action is not the incumbent. In other words: while an Action is under
/// way towards a target, that target is the one it is scoring.
/// 
/// The trap this closes is a gate that depends on where the AI *is* - a minimum distance, a line of
/// sight, "close enough to see it now". Such a gate changes legality as the AI moves, so the best
/// candidate flickers between two neighbours and the AI walks a two-cell beat forever. Deciding
/// once and committing until the Action ends is the fix, and it is the same fix for every such
/// gate - which is why it belongs here rather than in each host's consideration set.
/// 
/// Nothing here stops *another* Action from taking over: the score of a candidate only competes
/// with other candidates of the same Action, and the Action itself competes on its priority as
/// usual. A shot taken on the way still supersedes the walk.
pub fn commit_to_goal(
    inputs: ConsiderationInputs,
    histories: Query<&ActionHistory>,
) -> ConsiderationOutputs {
    let (ai, _pawn, context, action, _params) = inputs.0;

    let Ok(history) = histories.get(ai) else {
        return Some(1.0);
    };

    let Some(incumbent) = history.incumbent() else {
        return Some(1.0);
    };

    if incumbent.action != action.id {
        return Some(1.0);
    }

    Some(if same_context(&incumbent.context, &context) { 1.0 } else { 0.0 })
}

/// Registers the stock considerations.
///
/// The considerations read [`CraniumClock`], which `CraniumPlugin` installs and advances. This
/// plugin only makes sure the resource exists, so a host that drives Cranium time itself - or
/// swaps in its own clock plugin - is never fought by a second advance system.
pub struct HysteresisPlugin;

impl Plugin for HysteresisPlugin {
    fn build(&self, app: &mut App) {
        use crate::considerations::AcceptsConsiderationRegistrations;

        app.init_resource::<CraniumClock>()
            .register_consideration(incumbent_affinity, INCUMBENT_AFFINITY_KEY)
            .register_consideration(recency_penalty, RECENCY_PENALTY_KEY)
            .register_consideration(cooldown, COOLDOWN_KEY)
            .register_consideration(commit_to_goal, COMMIT_TO_GOAL_KEY);
    }
}

#[cfg(test)]
mod test {
    use super::*;

    fn entry(action: &str, outcome: Outcome) -> HistoryEntry {
        HistoryEntry {
            action: ActionId::from_string(String::from(action)),
            context: ActionContextRef::new(crate::context::Context {
                map: Default::default(),
            }),
            tick: 0,
            outcome,
        }
    }

    #[test]
    fn concluding_closes_out_the_running_entry() {
        let mut history = ActionHistory::new();

        history.record(entry("arena:turn", Outcome::Running));

        let concluded = history
            .conclude(Outcome::Succeeded)
            .expect("something was running");

        assert_eq!(concluded.outcome, Outcome::Succeeded);
        // No longer running, so there is no incumbent left to defend.
        assert!(history.incumbent().is_none());
    }

    #[test]
    fn concluding_an_empty_history_is_not_an_error() {
        let mut history = ActionHistory::new();

        assert!(history.conclude(Outcome::Failed).is_none());
    }

    #[test]
    fn conclude_action_ignores_an_action_that_is_not_running() {
        let mut history = ActionHistory::new();

        history.record(entry("arena:advance", Outcome::Running));
        history.record(entry("arena:turn", Outcome::Cancelled));

        // The Turn is not the incumbent any more, so asking to finish it changes nothing.
        assert!(history
            .conclude_action(
                &ActionId::from_string(String::from("arena:turn")),
                Outcome::Succeeded
            )
            .is_none());

        // The Advance still is, and is still running.
        assert_eq!(history.incumbent().unwrap().outcome, Outcome::Running);
    }

    #[test]
    fn the_newest_running_entry_is_the_one_concluded() {
        let mut history = ActionHistory::new();

        history.record(entry("arena:advance", Outcome::Running));
        history.record(entry("arena:turn", Outcome::Running));

        let concluded = history.conclude(Outcome::Cancelled).unwrap();

        assert_eq!(concluded.action, ActionId::from_string(String::from("arena:turn")));
        assert_eq!(
            history.incumbent().unwrap().action,
            ActionId::from_string(String::from("arena:advance"))
        );
    }
}

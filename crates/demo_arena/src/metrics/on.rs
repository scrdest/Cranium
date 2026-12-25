//! The real telemetry, compiled in by the `telemetry` feature.
//!
//! Split from the parent module so the flag swaps an implementation rather than editing call
//! sites: `combat` and `brain` talk to this API either way and never mention `cfg`.

use bevy::prelude::*;
use cranium_core::clock::CraniumClock;

use crate::agents::{Agent, Facing, Health, Position, Slot, Team};
use crate::grid::{Arena, Dir};

use super::{last_stand, Aim, Arc, APPROACH_TICKS, SLOTS};

/// One agent's recent cells, as a fixed ring.
///
/// A newtype because `[T; 64]` has no `Default` - arrays over thirty-two do not - and the round
/// tally resets itself to `..Default::default()`.
#[derive(Debug, Clone, Copy)]
struct History([Option<(i32, i32)>; APPROACH_TICKS]);

impl Default for History {
    fn default() -> Self {
        Self([None; APPROACH_TICKS])
    }
}

/// Everything one round is measured on.
///
/// A `Resource` rather than a component because a round is the unit: the numbers only mean
/// anything per round, and resetting them is what keeps a lucky early fight from hiding a bad
/// late one.
#[derive(Resource, Debug, Default)]
pub struct RoundMetrics {
    /// Which round these numbers belong to, so a log line can be matched to a map.
    round: u32,
    samples: u64,
    last_stand_samples: u64,
    agent_ticks: u64,
    /// Agent-ticks where the agent had no living team-mate. Excluded from every squad figure at
    /// the point of counting, not divided out afterwards.
    solo_ticks: u64,
    cover_ticks: u64,
    cover_ticks_with_squad: u64,
    mate_distance_sum: f64,
    mate_distance_count: u64,
    mate_pairs: u64,
    mate_in_cone: u64,
    /// Team-samples that had a squad (two or more alive) and whether one of them had taken the
    /// point. The role is claimed through an Action now, so "did anybody actually take it" is a
    /// thing that can silently fail.
    squads_led: u64,
    squads_unled: u64,
    /// Distance from each point man to its nearest squad-mate, summed over samples. The direct
    /// answer to "is the man on point a scout or a suicide": compare it with `spread`.
    point_distance_sum: f64,
    point_distance_count: u64,
    /// Samples in which nobody on either side had an enemy in view.
    ///
    /// The number that would have caught the corner stalemate: a round can have kills, shots and
    /// a winner and still be two squads sitting still for most of its length. High `quiet` next to
    /// a long `ticks` is the signature.
    quiet_samples: u64,
    /// Decisions taken off-cadence because the agent's picture of the fight changed. Counted
    /// because the halt-and-re-decide path is otherwise invisible: a round where this never fires
    /// is a round where every agent is simply on the 32-tick leash.
    early: u64,
    /// Round tick of the first enemy anyone learned about, and of the first shot.
    first_contact: Option<u64>,
    first_shot: Option<u64>,
    /// Ticks between an enemy entering the cone and the first shot taken at it, summed over
    /// acquisitions. Only the *first* shot of an engagement counts: counting every shot would
    /// measure the weapon's eight-tick cooldown and call it a decision.
    latency_sum: u64,
    latency_count: u32,
    /// Whether this acquisition's reaction has already been recorded, per slot.
    latency_used: [bool; SLOTS],
    /// Per-slot tick at which the agent first had an enemy in its cone, cleared when it loses
    /// that enemy. The latency figure is the age of this entry at the moment of firing.
    visible_since: [Option<u64>; SLOTS],
    /// Per-slot previous cell and facing, for the sweep rate.
    last_cell: [Option<(i32, i32)>; SLOTS],
    last_facing: [Option<Dir>; SLOTS],
    /// Ticks an agent spent standing still, and how many times it changed facing in them.
    standing_ticks: u64,
    facing_changes: u64,
    shots: u32,
    blind: u32,
    /// Deaths at knife range, with `kills` as the denominator.
    brawls: u32,
    /// Of those, the ones where the victim was the one who closed. The other half were walked
    /// onto, and no routing change can turn those into a different number.
    brawls_victim_closed: u32,
    /// Per-slot ring of where each agent has stood, one cell per tick, for `approach`.
    history: [History; SLOTS],
    rear: u32,
    hits: u32,
    kills: u32,
    kills_rear: u32,
    kills_unseen: u32,
    /// Kills by `[arc][blind]`: six buckets, because the pattern is the finding.
    kill_arc: [[u32; 2]; 3],
    /// Blind kills where the victim could have seen the shooter from some other heading.
    kills_look_fault: u32,
    damage: f32,
    range_sum: f32,
    picks: std::collections::BTreeMap<String, u32>,
}

impl RoundMetrics {
    /// Starts a fresh round. Called on every round boundary, never mid-round.
    pub fn start(&mut self, round: u32) {
        *self = RoundMetrics { round, ..Default::default() };
    }

    /// Share of samples where nobody could see anybody.
    fn quiet_fraction(&self) -> Option<f32> {
        (self.samples > 0).then(|| self.quiet_samples as f32 / self.samples as f32)
    }

    /// One agent stopped and re-decided because it learned something.
    pub fn early_decision(&mut self) {
        self.early += 1;
    }

    /// Which round is being measured, for the caller that starts the next one.
    pub fn round_number(&self) -> u32 {
        self.round
    }

    /// The first thing this round taught anybody about an enemy.
    pub fn contact(&mut self, tick: u64) {
        if self.first_contact.is_none() {
            self.first_contact = Some(tick);
        }
    }

    /// One shot left an agent's weapon, and how it was aimed.
    ///
    /// The latency is read here rather than in the sampling system because this is the only
    /// moment it is a *reaction* time: the gap between seeing and shooting, not between seeing and
    /// still seeing.
    pub fn shot(&mut self, tick: u64, slot: u8, range: i32, aim: &Aim) {
        self.shots += 1;
        self.range_sum += range as f32;

        if self.first_shot.is_none() {
            self.first_shot = Some(tick);
        }

        if aim.blind {
            self.blind += 1;
        }

        if aim.arc == Arc::Rear {
            self.rear += 1;
        }

        let slot = slot as usize;

        if slot < SLOTS {
            if let Some(since) = self.visible_since[slot] {
                if !self.latency_used[slot] {
                    self.latency_sum += tick.saturating_sub(since);
                    self.latency_count += 1;
                    self.latency_used[slot] = true;
                }
            }
        }
    }

    /// A shot landed, and whether it ended the target.
    pub fn hit(&mut self, damage: f32, killed: bool, aim: &Aim) {
        self.hits += 1;
        self.damage += damage;

        if !killed {
            return;
        }

        self.kills += 1;
        self.kill_arc[aim.arc.index()][usize::from(aim.blind)] += 1;

        if aim.arc == Arc::Rear {
            self.kills_rear += 1;
        } else if aim.blind {
            self.kills_unseen += 1;
        }

        if aim.blind && aim.look_fault {
            self.kills_look_fault += 1;
        }

        // Died at knife range: somebody had crossed the ground between the two squads. This is the
        // number that says whether the charging has stopped, and it counts every close death, not
        // just the ones this shot caused - a squad-mate dying beside you is the same lesson. The
        // split says whether it was the dead agent that crossed it.
        if aim.nearest_enemy <= crate::metrics::BRAWL_TILES {
            self.brawls += 1;

            if aim.closed_by_victim {
                self.brawls_victim_closed += 1;
            }
        }
    }

    /// Records where an agent stands this tick, for the approach comparison.
    pub fn record_position(&mut self, slot: u8, cell: (i32, i32), now: u64) {
        let slot = slot as usize;

        if slot < SLOTS {
            self.history[slot].0[(now as usize + 1) % APPROACH_TICKS] = Some(cell);
        }
    }

    /// Where a slot stood about [`APPROACH_TICKS`] ticks ago.
    ///
    /// The ring holds one cell per tick, written at `(now + 1) % N`: this tick's cell is the
    /// entry at the write cursor and the oldest one still present sits two ahead of `now`.
    fn position_then(&self, slot: u8, now: u64) -> Option<(i32, i32)> {
        let slot = slot as usize;

        if slot >= SLOTS || now < APPROACH_TICKS as u64 {
            return None;
        }

        self.history[slot].0[(now as usize + 2) % APPROACH_TICKS]
    }

    /// Which side closed the gap between victim and killer over the last second.
    ///
    /// Positive means the victim did the closing; negative means the killer did; zero means
    /// neither moved towards the other, or the round is too young to say. Each side's own
    /// movement is measured against where the other one was, so the two numbers are comparable:
    /// both are counted in the tiles they closed on the same starting gap.
    pub fn approach(
        &self,
        victim: u8,
        killer: u8,
        victim_now: (i32, i32),
        killer_now: (i32, i32),
        now: u64,
    ) -> i32 {
        let (Some(victim_then), Some(killer_then)) =
            (self.position_then(victim, now), self.position_then(killer, now))
        else {
            return 0;
        };

        let gap_then = tiles(victim_then, killer_then);

        let victim_closed = gap_then - tiles(victim_now, killer_then);
        let killer_closed = gap_then - tiles(victim_then, killer_now);

        victim_closed - killer_closed
    }

    /// One Action was picked, by name.
    pub fn pick(&mut self, name: &str) {
        *self.picks.entry(name.to_string()).or_insert(0) += 1;
    }

    fn cover_fraction(&self) -> Option<f32> {
        (self.agent_ticks > 0).then(|| self.cover_ticks as f32 / self.agent_ticks as f32)
    }

    fn partnered_ticks(&self) -> u64 {
        self.agent_ticks - self.solo_ticks
    }

    fn squad_cover_fraction(&self) -> Option<f32> {
        (self.partnered_ticks() > 0)
            .then(|| self.cover_ticks_with_squad as f32 / self.partnered_ticks() as f32)
    }

    /// Share of agent-ticks with no living team-mate: how much of the round was not a squad fight.
    fn solo_fraction(&self) -> Option<f32> {
        (self.agent_ticks > 0).then(|| self.solo_ticks as f32 / self.agent_ticks as f32)
    }

    /// Share of the round's samples taken after the last squad broke up.
    fn last_stand_fraction(&self) -> Option<f32> {
        (self.samples > 0).then(|| self.last_stand_samples as f32 / self.samples as f32)
    }

    fn mutual_cover(&self) -> Option<f32> {
        (self.mate_pairs > 0).then(|| self.mate_in_cone as f32 / self.mate_pairs as f32)
    }

    fn squad_spread(&self) -> Option<f32> {
        (self.mate_distance_count > 0)
            .then(|| (self.mate_distance_sum / self.mate_distance_count as f64) as f32)
    }

    /// Share of squad-samples where somebody was on point.
    fn led_fraction(&self) -> Option<f32> {
        let total = self.squads_led + self.squads_unled;

        (total > 0).then(|| self.squads_led as f32 / total as f32)
    }

    /// Mean distance from the point man to its nearest squad-mate.
    fn point_spread(&self) -> Option<f32> {
        (self.point_distance_count > 0).then(|| {
            (self.point_distance_sum / self.point_distance_count as f64) as f32
        })
    }

    fn mean_range(&self) -> Option<f32> {
        (self.shots > 0).then(|| self.range_sum / self.shots as f32)
    }

    /// Mean ticks between an enemy entering the cone and the shot taken at it.
    fn latency(&self) -> Option<f32> {
        (self.latency_count > 0)
            .then(|| self.latency_sum as f32 / self.latency_count as f32)
    }

    /// Facing changes per hundred standing ticks. Zero is a statue, one is a slow pan.
    fn sweep_per_hundred(&self) -> Option<f32> {
        (self.standing_ticks > 0)
            .then(|| 100. * self.facing_changes as f32 / self.standing_ticks as f32)
    }
}

/// Formats an optional fraction, so a metric with no samples reads as `n/a` rather than as a
/// confident `0.00`.
fn fraction(value: Option<f32>) -> String {
    match value {
        Some(value) => format!("{value:.2}"),
        None => "n/a".to_string(),
    }
}

/// Formats an optional tick.
fn tick(value: Option<u64>) -> String {
    match value {
        Some(value) => format!("t{value}"),
        None => "-".to_string(),
    }
}

/// Samples squad shape, mutual cover, sweep and firing solutions, once per fixed step.
///
/// Runs every tick rather than on a cadence: "mates in the cone" and "standing still" are
/// fractions of *time*, and sub-sampling them would make the numbers fractions of some other
/// thing. Six agents and thirty ordered pairs make this cheap enough to be honest about.
pub fn sample_formation(
    arena: Res<Arena>,
    clock: Res<CraniumClock>,
    epoch: Res<crate::RoundEpoch>,
    agents: Query<
        (&Position, &Facing, &Team, &Health, &Slot, Option<&crate::brain::PointMan>),
        With<Agent>,
    >,
    mut metrics: ResMut<RoundMetrics>,
) {
    let now = clock.tick().saturating_sub(epoch.0);

    let living: Vec<((i32, i32), Dir, u8, u8, bool)> = agents
        .iter()
        .filter(|(_, _, _, health, _, _)| health.is_alive())
        .map(|(position, facing, team, _, slot, point_man)| {
            (position.cell(), facing.0, team.0, slot.0, point_man.is_some())
        })
        .collect();

    if living.is_empty() {
        return;
    }

    metrics.samples += 1;

    // The 1v1 tail is counted, not averaged away: a round that spends most of its life as a duel
    // has almost no squad behaviour in it, and a reader needs to know how much of the number is
    // measuring anything.
    let mut alive_per_team = [0usize; 2];

    let mut lead_per_team = [false; 2];

    let mut saw_enemy = false;

    for (_, _, team, _, point_man) in living.iter() {
        alive_per_team[*team as usize % 2] += 1;

        if *point_man {
            lead_per_team[*team as usize % 2] = true;
        }
    }

    // A squad with nobody on point is a claim that never landed: either no agent picked the
    // Action, or the marker died with its wearer and nobody took over. The role is a decision now,
    // so it can fail quietly - which is exactly why it is counted.
    for team in 0..2 {
        if alive_per_team[team] < 2 {
            continue;
        }

        match lead_per_team[team] {
            true => metrics.squads_led += 1,
            false => metrics.squads_unled += 1,
        }
    }

    if last_stand(&alive_per_team) {
        metrics.last_stand_samples += 1;
    }

    for (index, (here, facing, team, slot_number, point_man)) in living.iter().enumerate() {
        let slot = *slot_number as usize;

        metrics.agent_ticks += 1;

        let covered = arena.cover_mask(*here) != 0;

        if covered {
            metrics.cover_ticks += 1;
        }

        let mut nearest: Option<i32> = None;
        let mut enemy_in_view = false;

        for (other_index, (there, _, other_team, _, _)) in living.iter().enumerate() {
            if index == other_index {
                continue;
            }

            if other_team != team {
                // A firing solution exists the moment an enemy is inside the cone with a clear
                // line - the same test the shooting code uses, so "could have shot" and "shot"
                // cannot disagree about what was visible.
                if !enemy_in_view && crate::vision::sees(&arena, *here, *facing, *there) {
                    enemy_in_view = true;
                }

                continue;
            }

            let distance = Arena::distance(*here, *there);
            nearest = Some(nearest.map_or(distance, |best: i32| best.min(distance)));

            metrics.mate_pairs += 1;

            if crate::vision::sees(&arena, *here, *facing, *there) {
                metrics.mate_in_cone += 1;
            }
        }

        // First contact, taken from vision rather than from the sense stream. The sense stream was
        // the obvious source and it was wrong: messages written at the end of one round are still
        // in the buffer when the next round's readers catch up, so every round after the first
        // reported contact on tick one. Vision has no buffer, and "someone had an enemy in their
        // cone" is exactly the moment this metric is about.
        if enemy_in_view {
            metrics.contact(now);
        }

        if slot < SLOTS {
            // Sweep: a facing change while the agent's feet have not moved. Standing ticks only,
            // because a walking agent's facing is its direction of travel, not a decision.
            if metrics.last_cell[slot] == Some(*here) {
                metrics.standing_ticks += 1;

                if metrics.last_facing[slot].is_some()
                    && metrics.last_facing[slot] != Some(*facing)
                {
                    metrics.facing_changes += 1;
                }
            }

            metrics.last_cell[slot] = Some(*here);
            metrics.last_facing[slot] = Some(*facing);
            metrics.record_position(slot as u8, *here, now);

            // Firing-solution clock: started when an enemy comes into the cone, dropped when it
            // leaves. `shot` reads it to get the delay between seeing and firing.
            match enemy_in_view {
                true => {
                    if metrics.visible_since[slot].is_none() {
                        metrics.visible_since[slot] = Some(now);
                        metrics.latency_used[slot] = false;
                    }
                }
                false => metrics.visible_since[slot] = None,
            }
        }

        // No mate means nothing to say about squad shape for this agent-tick, so it is left out of
        // every squad denominator rather than dragging it towards zero.
        match nearest {
            Some(distance) => {
                metrics.mate_distance_sum += distance as f64;
                metrics.mate_distance_count += 1;

                if *point_man {
                    metrics.point_distance_sum += distance as f64;
                    metrics.point_distance_count += 1;
                }

                if covered {
                    metrics.cover_ticks_with_squad += 1;
                }
            }
            None => metrics.solo_ticks += 1,
        }

        saw_enemy |= enemy_in_view;
    }

    // A sample in which no living agent had an enemy in its cone: the squads are not interacting,
    // whatever else the round is doing.
    if !saw_enemy {
        metrics.quiet_samples += 1;
    }
}

/// Prints the round's tally as one machine-readable line.
pub fn report_round(metrics: &RoundMetrics, winner: &str) -> String {
    // Every fraction is printed next to the counts it came from. A ratio over four shots is not a
    // result, and the reader should be able to see that at a glance instead of trusting a decimal.
    format!(
        "metrics round {} winner {} | ticks {} agents {} solo {} last-stand {} | contact {} shot {} \
         latency {} n{} sweep {} led {} early {} quiet {} | shots {} blind {}/{} rear {}/{} hits {}/{} kills {} \
         (rear {} unseen {}) dmg {:.0} range {} | kill-arc F {}/{} S {}/{} R {}/{} look-fault {}/{} brawl {}/{} closed {} | \
         mate-cone {} {} spread {} point-spread {} cover {} {} squad-cover {} | picks {}",
        metrics.round,
        winner,
        metrics.samples,
        metrics.agent_ticks,
        fraction(metrics.solo_fraction()),
        fraction(metrics.last_stand_fraction()),
        tick(metrics.first_contact),
        tick(metrics.first_shot),
        fraction(metrics.latency()),
        metrics.latency_count,
        fraction(metrics.sweep_per_hundred()),
        fraction(metrics.led_fraction()),
        metrics.early,
        fraction(metrics.quiet_fraction()),
        metrics.shots,
        metrics.blind,
        metrics.shots,
        metrics.rear,
        metrics.shots,
        metrics.hits,
        metrics.shots,
        metrics.kills,
        metrics.kills_rear,
        metrics.kills_unseen,
        metrics.damage,
        fraction(metrics.mean_range()),
        metrics.kill_arc[0][0],
        metrics.kill_arc[0][1],
        metrics.kill_arc[1][0],
        metrics.kill_arc[1][1],
        metrics.kill_arc[2][0],
        metrics.kill_arc[2][1],
        metrics.kills_look_fault,
        metrics.kills_unseen + metrics.kills_rear,
        // Knife-range deaths out of all deaths: the charge metric, printed with its denominator,
        // and the half of them where it was the dead agent that did the closing.
        metrics.brawls,
        metrics.kills,
        metrics.brawls_victim_closed,
        fraction(metrics.mutual_cover()),
        format!("{}/{}", metrics.mate_in_cone, metrics.mate_pairs),
        fraction(metrics.squad_spread()),
        fraction(metrics.point_spread()),
        fraction(metrics.cover_fraction()),
        format!("{}/{}", metrics.cover_ticks, metrics.agent_ticks),
        fraction(metrics.squad_cover_fraction()),
        metrics
            .picks
            .iter()
            .map(|(name, count)| format!("{name} x{count}"))
            .collect::<Vec<_>>()
            .join(" "),
    )
}

/// Tiles between two cells, counted the way a walk counts them: one per step, no diagonals.
fn tiles(a: (i32, i32), b: (i32, i32)) -> i32 {
    (a.0 - b.0).abs() + (a.1 - b.1).abs()
}

#[cfg(test)]
mod test {
    use super::*;

    /// A round's worth of a standing-still history: both agents at the same cells for a second.
    fn stand_still(victim: (i32, i32), killer: (i32, i32)) -> RoundMetrics {
        let mut metrics = RoundMetrics::default();

        for now in 0..=APPROACH_TICKS as u64 {
            metrics.record_position(0, victim, now);
            metrics.record_position(1, killer, now);
        }

        metrics
    }

    #[test]
    fn the_side_that_closed_the_gap_is_the_one_credited() {
        let now = APPROACH_TICKS as u64;
        let metrics = stand_still((5, 5), (13, 5));

        // The victim walked five tiles towards a killer that stood still.
        assert!(
            metrics.approach(0, 1, (10, 5), (13, 5), now) > 0,
            "the victim closed, so the approach should be positive"
        );

        // Now the killer does the walking instead.
        assert!(
            metrics.approach(0, 1, (5, 5), (8, 5), now) < 0,
            "the killer closed, so the approach should be negative"
        );

        // Nobody moved: nobody closed.
        assert_eq!(metrics.approach(0, 1, (5, 5), (13, 5), now), 0);
    }

    #[test]
    fn a_round_too_young_to_compare_credits_nobody() {
        let metrics = stand_still((5, 5), (13, 5));

        assert_eq!(metrics.approach(0, 1, (10, 5), (13, 5), 4), 0);
    }
}

/// How many ticks between interim reports, in round ticks.
///
/// Eight seconds at sixty-four ticks to the second. A round that never ends - two survivors in
/// opposite corners, neither willing to cross open ground - would otherwise produce no numbers at
/// all, which is exactly the round worth measuring.
const REPORT_PERIOD_TICKS: u64 = 512;

/// Prints an interim tally while the round is still running.
pub fn report_periodically(
    clock: Res<CraniumClock>,
    epoch: Res<crate::RoundEpoch>,
    metrics: Res<RoundMetrics>,
    mut last: Local<u64>,
) {
    let now = clock.tick().saturating_sub(epoch.0);

    if now.saturating_sub(*last) < REPORT_PERIOD_TICKS {
        return;
    }

    *last = now;

    let line = report_round(&metrics, "running");

    if !line.is_empty() {
        info!("{} | partial t{}", line, now);
    }
}

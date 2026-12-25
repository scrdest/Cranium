//! The no-op telemetry: what the demo compiles against with `--no-default-features`.
//!
//! Same API as [`super::on`], so `combat` and `brain` never mention the feature flag. Every call
//! is a no-op and the systems do nothing, which is the point: turning telemetry off must cost
//! nothing but the numbers.

// The telemetry-off shell. Every entry point exists so the schedule and the call sites are
// identical in both builds, and every one of them is dead by design - which is why this file, and
// not the module that defines the types, carries the allowance.
#![allow(dead_code)]

use bevy::prelude::*;

/// A placeholder for the round tally that is never written to.
#[derive(Resource, Debug, Default)]
pub struct RoundMetrics;

impl RoundMetrics {
    pub fn start(&mut self, _round: u32) {}

    pub fn contact(&mut self, _tick: u64) {}

    pub fn shot(&mut self, _tick: u64, _slot: u8, _range: i32, _aim: &crate::metrics::Aim) {}

    pub fn hit(&mut self, _damage: f32, _killed: bool, _aim: &crate::metrics::Aim) {}

    pub fn pick(&mut self, _name: &str) {}

    pub fn early_decision(&mut self) {}

    pub fn record_position(&mut self, _slot: u8, _cell: (i32, i32), _now: u64) {}

    pub fn approach(
        &self,
        _victim: u8,
        _killer: u8,
        _victim_now: (i32, i32),
        _killer_now: (i32, i32),
        _now: u64,
    ) -> i32 {
        0
    }

    pub fn round_number(&self) -> u32 {
        0
    }
}

/// Reporting is off, so there is no line to print. The round-over path checks for an empty string
/// rather than for the feature, which keeps the call site free of `cfg`.
pub fn report_round(_metrics: &RoundMetrics, _winner: &str) -> String {
    String::new()
}

/// Not registered with the feature off; present so a caller that forgot to gate still compiles
/// and does nothing.
pub fn sample_formation() {}

pub fn report_periodically() {}

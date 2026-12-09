/* 
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. 
If a copy of the MPL was not distributed with this file, 
You can obtain one at https://mozilla.org/MPL/2.0/. 
*/

//! What the validator catches in authored content, and what it stays quiet about.

use cranium_core::actions::ActionTemplate;
use cranium_core::actionset::ActionSet;
use cranium_core::considerations::ConsiderationData;
use cranium_core::identifiers::{
    ConsiderationIdentifier, ContextFetcherIdentifier, CurveIdentifier,
};
use cranium_core::types::CraniumList;
use cranium_core::validation::{
    did_you_mean, validate_action_set, validate_claims, ClaimKind, ClaimLedger,
    DiagnosticCode, Severity, ValidationContext,
};

/// A registry snapshot with nothing registered beyond what a test states.
struct Mock {
    fetchers: Vec<String>,
    considerations: Vec<String>,
    curves: Vec<String>,
}

impl Mock {
    fn new() -> Self {
        Self {
            fetchers: vec![String::from("test::FetchTargets")],
            considerations: vec![String::from("test::IsLoaded")],
            curves: vec![String::from("linear")],
        }
    }
}

impl ValidationContext for Mock {
    fn has_context_fetcher(&self, key: &ContextFetcherIdentifier) -> bool {
        self.fetchers.iter().any(|known| known == key.as_str())
    }

    fn has_consideration(&self, key: &ConsiderationIdentifier) -> bool {
        self.considerations.iter().any(|known| known == key.as_str())
    }

    fn has_curve(&self, key: &CurveIdentifier) -> bool {
        self.curves.iter().any(|known| known == key.as_str())
    }

    fn context_fetcher_keys(&self) -> Vec<String> {
        self.fetchers.clone()
    }

    fn consideration_keys(&self) -> Vec<String> {
        self.considerations.clone()
    }

    fn curve_keys(&self) -> Vec<String> {
        self.curves.clone()
    }
}

fn consideration(consideration: &str, curve: &str, min: f32, max: f32) -> ConsiderationData {
    ConsiderationData {
        consideration_name: String::from(consideration).into(),
        curve_name: String::from(curve).into(),
        min: min,
        max: max,
        params: Default::default(),
    }
}

fn template(id: &str, fetcher: &str, considerations: CraniumList<ConsiderationData>) -> ActionTemplate {
    ActionTemplate::new(
        String::from("Burn Mill"),
        String::from(fetcher),
        considerations,
        1.0,
        String::from("BurnHandler"),
        None,
        None,
    )
    .with_id(id)
}

#[test]
fn did_you_mean_finds_a_typo_and_stays_quiet_otherwise() {
    let known = vec![String::from("cranium:linear"), String::from("cranium:ease_in")];

    assert_eq!(
        did_you_mean("cranium:linearr", &known),
        Some(String::from("cranium:linear"))
    );

    assert_eq!(did_you_mean("something:else", &known), None);
}

#[test]
fn an_unknown_curve_is_an_error_with_a_suggestion() {
    let set = ActionSet::new_raw(
        "ruin",
        vec![template(
            "ruin:burn_mill",
            "test::FetchTargets",
            vec![consideration("test::IsLoaded", "linearr", 0.0, 1.0)],
        )],
    );

    let report = validate_action_set(&set, &Mock::new());

    assert!(!report.is_ok());

    let finding = report
        .diagnostics
        .iter()
        .find(|entry| entry.code == DiagnosticCode::UnknownCurve)
        .expect("the unknown curve is reported");

    assert_eq!(finding.severity, Severity::Error);
    assert_eq!(finding.suggestion.as_deref(), Some("linear"));
    assert_eq!(finding.action_set, "ruin");
}

#[test]
fn an_unknown_context_fetcher_is_an_error() {
    let set = ActionSet::new_raw(
        "ruin",
        vec![template("ruin:burn_mill", "test::FetchDoors", CraniumList::new())],
    );

    let report = validate_action_set(&set, &Mock::new());

    assert_eq!(report.errors(), 1);
    assert_eq!(report.diagnostics[0].code, DiagnosticCode::UnknownContextFetcher);
}

#[test]
fn a_duplicate_action_id_is_an_error() {
    let set = ActionSet::new_raw(
        "ruin",
        vec![
            template("ruin:burn_mill", "test::FetchTargets", CraniumList::new()),
            template("ruin:burn_mill", "test::FetchTargets", CraniumList::new()),
        ],
    );

    let report = validate_action_set(&set, &Mock::new());

    assert_eq!(report.errors(), 1);
    assert_eq!(report.diagnostics[0].code, DiagnosticCode::DuplicateActionId);
}

#[test]
fn an_inverted_span_warns_without_failing() {
    let set = ActionSet::new_raw(
        "ruin",
        vec![template(
            "ruin:burn_mill",
            "test::FetchTargets",
            vec![consideration("test::IsLoaded", "linear", 1.0, 0.0)],
        )],
    );

    let report = validate_action_set(&set, &Mock::new());

    // The engine flips these itself, so this is advice, not a failure.
    assert!(report.is_ok());
    assert_eq!(report.warnings(), 1);
    assert_eq!(report.diagnostics[0].code, DiagnosticCode::InvertedMinMax);
}

#[test]
fn a_zero_span_warns_because_the_engine_would_ignore_it() {
    let set = ActionSet::new_raw(
        "ruin",
        vec![template(
            "ruin:burn_mill",
            "test::FetchTargets",
            vec![consideration("test::IsLoaded", "linear", 0.5, 0.5)],
        )],
    );

    let report = validate_action_set(&set, &Mock::new());

    assert_eq!(report.warnings(), 1);
    assert_eq!(report.diagnostics[0].code, DiagnosticCode::ZeroSpan);
}

#[test]
fn a_contested_action_id_is_reported_against_its_owner() {
    let mut ledger = ClaimLedger::new();

    assert_eq!(ledger.claim("ruin", ClaimKind::ActionId, "ruin:burn_mill"), None);

    let second = validate_claims(
        &ActionSet::new_raw(
            "other",
            vec![template("ruin:burn_mill", "test::FetchTargets", CraniumList::new())],
        ),
        &ledger,
    );

    assert_eq!(second.errors(), 1);
    assert_eq!(second.diagnostics[0].code, DiagnosticCode::ContestedKey);
    assert!(second.diagnostics[0].message.contains("ruin"));
}

#[test]
fn an_owner_does_not_contest_its_own_keys() {
    let mut ledger = ClaimLedger::new();

    ledger.claim("ruin", ClaimKind::ActionId, "ruin:burn_mill");

    let own = validate_claims(
        &ActionSet::new_raw(
            "ruin",
            vec![template("ruin:burn_mill", "test::FetchTargets", CraniumList::new())],
        ),
        &ledger,
    );

    assert_eq!(own.errors(), 0);
}

#[test]
fn releasing_an_owner_frees_its_keys() {
    let mut ledger = ClaimLedger::new();

    ledger.claim("ruin", ClaimKind::ActionId, "ruin:burn_mill");
    assert_eq!(ledger.claimed_count(), 1);

    ledger.release("ruin");

    assert_eq!(ledger.claimed_count(), 0);
    assert_eq!(ledger.owner_of(ClaimKind::ActionId, "ruin:burn_mill"), None);
}

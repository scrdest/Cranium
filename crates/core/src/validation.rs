/* 
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. 
If a copy of the MPL was not distributed with this file, 
You can obtain one at https://mozilla.org/MPL/2.0/. 
*/
//! Checking authored content before anything tries to run it.
//! 
//! The ActionSet loader can only reject a file it cannot parse. Everything worth knowing about a
//! pack is cross-referential - this curve key, that consideration key, two packs claiming the same
//! name - and none of it is visible from inside an [`AssetLoader`], which runs off-thread with no
//! World and no registries. So validation lives here: a pure pass over authored content plus a
//! snapshot of what the app can currently resolve.
//! 
//! Nothing in this module touches Bevy assets or resources. A host that is not running Bevy at all
//! can validate its own content through the same entry point, which is the point: the rules should
//! not be reachable only through the engine.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::actionset::ActionSet;
use crate::identifiers::{ActionId, ConsiderationIdentifier, ContextFetcherIdentifier, CurveIdentifier};
use crate::types::ActionScore;

/// How badly a finding matters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    /// Worth knowing; the content still works.
    Info,

    /// Almost certainly a mistake, but the engine can carry on.
    Warning,

    /// The content cannot be trusted to run as authored.
    Error,
}

/// Stable machine-readable finding code.
/// 
/// These are the strings a CI check or a mod screen matches on, so they are part of the public
/// contract and do not change casually.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiagnosticCode {
    /// An ActionSet declares the same Action id twice.
    DuplicateActionId,

    /// An Action cites a ContextFetcher nothing has registered.
    UnknownContextFetcher,

    /// An Action cites a Consideration nothing has registered.
    UnknownConsideration,

    /// A Consideration cites a Curve nothing has registered.
    UnknownCurve,

    /// A Consideration has `min` above `max`.
    InvertedMinMax,

    /// A Consideration has a zero span, so it is silently ignored at runtime.
    ZeroSpan,

    /// An Action id is already owned by another ActionSet.
    ContestedKey,
}

impl DiagnosticCode {
    /// The stable string form.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::DuplicateActionId => "E-DUPLICATE-ACTION-ID",
            Self::UnknownContextFetcher => "E-UNKNOWN-CONTEXT-FETCHER",
            Self::UnknownConsideration => "E-UNKNOWN-CONSIDERATION",
            Self::UnknownCurve => "E-UNKNOWN-CURVE",
            Self::InvertedMinMax => "W-INVERTED-MIN-MAX",
            Self::ZeroSpan => "W-ZERO-SPAN",
            Self::ContestedKey => "E-CONTESTED-KEY",
        }
    }
}

/// One finding, with enough context to point at the offending line.
#[derive(Debug, Clone)]
pub struct Diagnostic {
    /// How badly it matters.
    pub severity: Severity,

    /// Which rule fired.
    pub code: DiagnosticCode,

    /// The ActionSet the finding came from.
    pub action_set: String,

    /// The Action it concerns, if it is Action-scoped.
    pub action: Option<ActionId>,

    /// Human-readable explanation.
    pub message: String,

    /// The key the author probably meant, when there is an obvious candidate.
    pub suggestion: Option<String>,
}

/// What the app can currently resolve, as the validator sees it.
/// 
/// Deliberately a trait rather than a snapshot struct: the Bevy side answers from its registries,
/// a different host answers from wherever it keeps them, and neither has to build an intermediate
/// copy just to be inspected.
pub trait ValidationContext {
    /// Whether this ContextFetcher key resolves.
    fn has_context_fetcher(&self, key: &ContextFetcherIdentifier) -> bool;

    /// Whether this Consideration key resolves.
    fn has_consideration(&self, key: &ConsiderationIdentifier) -> bool;

    /// Whether this Curve key resolves.
    fn has_curve(&self, key: &CurveIdentifier) -> bool;

    /// Known ContextFetcher keys, for suggestions.
    fn context_fetcher_keys(&self) -> Vec<String>;

    /// Known Consideration keys, for suggestions.
    fn consideration_keys(&self) -> Vec<String>;

    /// Known Curve keys, for suggestions.
    fn curve_keys(&self) -> Vec<String>;
}

/// Everything one ActionSet produced.
#[derive(Debug, Clone, Default)]
pub struct ValidationReport {
    /// The ActionSet that was checked.
    pub action_set: String,

    /// Findings, in the order they were discovered.
    pub diagnostics: Vec<Diagnostic>,
}

impl ValidationReport {
    /// An empty report for an ActionSet.
    pub fn new<IS: Into<String>>(action_set: IS) -> Self {
        Self {
            action_set: action_set.into(),
            diagnostics: Vec::new(),
        }
    }

    /// How many findings would stop this content being trusted.
    pub fn errors(&self) -> usize {
        self.diagnostics
            .iter()
            .filter(|entry| entry.severity == Severity::Error)
            .count()
    }

    /// How many findings are advice rather than failures.
    pub fn warnings(&self) -> usize {
        self.diagnostics
            .iter()
            .filter(|entry| entry.severity == Severity::Warning)
            .count()
    }

    /// Whether the content can be trusted to run as authored.
    pub fn is_ok(&self) -> bool {
        self.errors() == 0
    }

    /// The findings for one Action, if any.
    pub fn for_action(&self, action: &ActionId) -> Vec<&Diagnostic> {
        self.diagnostics
            .iter()
            .filter(|entry| entry.action.as_ref() == Some(action))
            .collect()
    }

    fn push(
        &mut self,
        severity: Severity,
        code: DiagnosticCode,
        action: Option<&ActionId>,
        message: String,
        suggestion: Option<String>,
    ) {
        self.diagnostics.push(Diagnostic {
            severity: severity,
            code: code,
            action_set: self.action_set.clone(),
            action: action.cloned(),
            message: message,
            suggestion: suggestion,
        });
    }
}

/// How far a typo may be before suggesting a key stops being helpful.
fn suggestion_threshold(candidate: &str) -> usize {
    let length = candidate.chars().count();

    if length <= 3 {
        return 1;
    }

    (length / 3).max(2)
}

/// Edit distance, so a typo can be met with the key it was meant to be.
fn distance(left: &str, right: &str) -> usize {
    let left: Vec<char> = left.chars().collect();
    let right: Vec<char> = right.chars().collect();

    let mut previous: Vec<usize> = (0..=right.len()).collect();
    let mut current: Vec<usize> = vec![0; right.len() + 1];

    for (index, left_char) in left.iter().enumerate() {
        current[0] = index + 1;

        for (other, right_char) in right.iter().enumerate() {
            let substitution = previous[other] + usize::from(left_char != right_char);
            let deletion = previous[other + 1] + 1;
            let insertion = current[other] + 1;

            current[other + 1] = substitution.min(deletion).min(insertion);
        }

        core::mem::swap(&mut previous, &mut current);
    }

    previous[right.len()]
}

/// The closest known key, if one is close enough to be worth suggesting.
pub fn did_you_mean<KS: AsRef<str>>(candidate: &str, known: &[KS]) -> Option<String> {
    let limit = suggestion_threshold(candidate);

    known
        .iter()
        .map(|key| (distance(candidate, key.as_ref()), key.as_ref()))
        .filter(|(gap, _key)| *gap <= limit)
        .min_by_key(|(gap, _key)| *gap)
        .map(|(_gap, key)| String::from(key))
}

/// Checks one ActionSet against what the app can resolve.
/// 
/// Only intrinsic checks live here: everything answerable by looking at this ActionSet and the
/// registry snapshot. Cross-asset questions - who wins a contested key, and who was displaced - are
/// decided by the claim ledger, which is the thing that actually adjudicates them.
pub fn validate_action_set(set: &ActionSet, context: &dyn ValidationContext) -> ValidationReport {
    let mut report = ValidationReport::new(set.name.clone());

    let fetcher_keys = context.context_fetcher_keys();
    let consideration_keys = context.consideration_keys();
    let curve_keys = context.curve_keys();

    let mut seen: Vec<ActionId> = Vec::with_capacity(set.actions.len());

    for action in set.actions.iter() {
        if seen.contains(&action.id) {
            report.push(
                Severity::Error,
                DiagnosticCode::DuplicateActionId,
                Some(&action.id),
                format!(
                    "Action id {} is declared more than once in this ActionSet",
                    action.id.as_str()
                ),
                Option::None,
            );
        } 
        else {
            seen.push(action.id.clone());
        }

        if !context.has_context_fetcher(&action.context_fetcher_name) {
            let key = action.context_fetcher_name.as_str();

            report.push(
                Severity::Error,
                DiagnosticCode::UnknownContextFetcher,
                Some(&action.id),
                format!(
                    "Action {} cites ContextFetcher {}, which nothing has registered",
                    action.id.as_str(),
                    key
                ),
                did_you_mean(key, &fetcher_keys),
            );
        }

        for consideration in action.considerations.iter() {
            let consideration_key = consideration.consideration_name.as_str();

            if !context.has_consideration(&consideration.consideration_name) {
                report.push(
                    Severity::Error,
                    DiagnosticCode::UnknownConsideration,
                    Some(&action.id),
                    format!(
                        "Action {} cites Consideration {}, which nothing has registered",
                        action.id.as_str(),
                        consideration_key
                    ),
                    did_you_mean(consideration_key, &consideration_keys),
                );
            }

            let curve_key = consideration.curve_name.as_str();

            if !context.has_curve(&consideration.curve_name) {
                report.push(
                    Severity::Error,
                    DiagnosticCode::UnknownCurve,
                    Some(&action.id),
                    format!(
                        "Consideration {} on Action {} cites Curve {}, which nothing has registered",
                        consideration_key,
                        action.id.as_str(),
                        curve_key
                    ),
                    did_you_mean(curve_key, &curve_keys),
                );
            }

            check_span(&mut report, &action.id, consideration_key, consideration.min, consideration.max);
        }
    }

    report
}

fn check_span(
    report: &mut ValidationReport,
    action: &ActionId,
    consideration: &str,
    min: ActionScore,
    max: ActionScore,
) {
    if min > max {
        report.push(
            Severity::Warning,
            DiagnosticCode::InvertedMinMax,
            Some(action),
            format!(
                "Consideration {} has min {} above max {}, so the engine will flip them",
                consideration, min, max
            ),
            Option::None,
        );

        return;
    }

    if (max - min) == 0.0 {
        report.push(
            Severity::Warning,
            DiagnosticCode::ZeroSpan,
            Some(action),
            format!(
                "Consideration {} has a zero span (min == max == {}), so it is ignored at runtime",
                consideration, min
            ),
            Option::None,
        );
    }
}

/// The kinds of key authored content can claim.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ClaimKind {
    /// An Action id, which is global across every loaded ActionSet.
    ActionId,
}

impl ClaimKind {
    /// Stable label used in messages and codes.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::ActionId => "action id",
        }
    }
}

/// Which content owns which key.
/// 
/// Loading order decides nothing here: a key has one owner, and the second pack to ask for it is
/// told it lost. That is the difference between a collision being *reported* and a collision being
/// *silently decided* by whichever asset happened to load second.
#[derive(Debug, Clone, Default)]
pub struct ClaimLedger {
    owners: BTreeMap<(ClaimKind, String), String>,
    by_owner: BTreeMap<String, Vec<(ClaimKind, String)>>,
}

impl ClaimLedger {
    /// An empty ledger.
    pub fn new() -> Self {
        Self::default()
    }

    /// Claims a key for an owner, returning whoever already held it if it was taken.
    pub fn claim(&mut self, owner: &str, kind: ClaimKind, key: &str) -> Option<String> {
        let entry = (kind, String::from(key));

        if let Some(existing) = self.owners.get(&entry) {
            if existing.as_str() != owner {
                return Some(existing.clone());
            }

            return Option::None;
        }

        self.owners.insert(entry.clone(), String::from(owner));
        self.by_owner
            .entry(String::from(owner))
            .or_default()
            .push(entry);

        Option::None
    }

    /// Drops every claim an owner holds, so its new version can re-claim from scratch.
    pub fn release(&mut self, owner: &str) {
        let Some(held) = self.by_owner.remove(owner) else {
            return;
        };

        for entry in held {
            self.owners.remove(&entry);
        }
    }

    /// Who owns a key, if anyone.
    pub fn owner_of(&self, kind: ClaimKind, key: &str) -> Option<&str> {
        self.owners
            .get(&(kind, String::from(key)))
            .map(|owner| owner.as_str())
    }

    /// How many keys are claimed in total.
    pub fn claimed_count(&self) -> usize {
        self.owners.len()
    }
}

/// Reports every key this ActionSet claims that another ActionSet already owns.
pub fn validate_claims(set: &ActionSet, ledger: &ClaimLedger) -> ValidationReport {
    let mut report = ValidationReport::new(set.name.clone());

    for action in set.actions.iter() {
        let key = action.id.as_str();

        if let Some(owner) = ledger.owner_of(ClaimKind::ActionId, key) {
            if owner != set.name.as_str() {
                report.push(
                    Severity::Error,
                    DiagnosticCode::ContestedKey,
                    Some(&action.id),
                    format!(
                        "Action id {} is already claimed by ActionSet {}",
                        key, owner
                    ),
                    Option::None,
                );
            }
        }
    }

    report
}

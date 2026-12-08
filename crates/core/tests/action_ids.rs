/* 
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. 
If a copy of the MPL was not distributed with this file, 
You can obtain one at https://mozilla.org/MPL/2.0/. 
*/

//! Behaviour of authored Action identifiers and the tiers inferred from their shape.

use cranium_core::actions::ActionTemplate;
use cranium_core::identifiers::{ActionId, IdentifierError, KeyTier, PackId, DEFAULT_PACK_PRIORITY};

fn template(name: &str) -> ActionTemplate {
    ActionTemplate::new(name, "GetAdjacentThings", Vec::new(), 1.0, "TestHandler", None, None)
}

#[test]
fn ids_split_into_pack_and_name() {
    let id = ActionId::parse("ruin:burn_mill").unwrap();

    assert_eq!(id.pack(), Some("ruin"));
    assert_eq!(id.name(), "burn_mill");
    assert_eq!(
        id.tier(),
        KeyTier::Pack {
            id: PackId::from_string("ruin".into()),
            priority: DEFAULT_PACK_PRIORITY,
        }
    );

    let plain = ActionId::parse("burn_mill").unwrap();

    assert_eq!(plain.pack(), None);
    assert_eq!(plain.tier(), KeyTier::Unscoped);
}

#[test]
fn malformed_ids_are_rejected() {
    assert_eq!(ActionId::parse(""), Err(IdentifierError::Empty));
    assert_eq!(ActionId::parse(":x"), Err(IdentifierError::EmptyPack));
    assert_eq!(ActionId::parse("x:"), Err(IdentifierError::EmptyName));
    assert_eq!(ActionId::parse("a:b:c"), Err(IdentifierError::TooManySeparators));
    assert!(ActionId::parse("a b").is_err());
    assert!(ActionId::parse(&"a".repeat(200)).is_err());
}

#[test]
fn legacy_names_slug_into_unscoped_ids() {
    assert_eq!(ActionId::from_name("Chop Wood").as_str(), "chop_wood");
    assert_eq!(ActionId::from_name("Open Door!").as_str(), "open_door");
    assert_eq!(ActionId::from_name("").as_str(), "unnamed");
}

#[test]
fn tiers_rank_builtin_over_pack_over_unscoped() {
    let low = KeyTier::of("ruin:x").unwrap().with_priority(1);
    let high = KeyTier::of("ruin:x").unwrap().with_priority(200);

    assert!(KeyTier::Unscoped.precedence() < low.precedence());
    assert!(low.precedence() < high.precedence());
    assert!(high.precedence() < KeyTier::Builtin.precedence());
    assert_eq!(KeyTier::Builtin.with_priority(200), KeyTier::Builtin);
}

#[test]
fn templates_derive_and_accept_ids() {
    let derived = template("Chop Wood");

    assert_eq!(derived.id.as_str(), "chop_wood");

    let authored = template("Chop Wood").with_id("ruin:burn_mill");

    assert_eq!(authored.id.pack(), Some("ruin"));

    let mut missing = template("Chop Wood");
    missing.id = ActionId::default();
    missing.ensure_id();

    assert_eq!(missing.id.as_str(), "chop_wood");

    let mut kept = template("Chop Wood").with_id("ruin:burn_mill");
    kept.ensure_id();

    assert_eq!(kept.id.as_str(), "ruin:burn_mill");
}

#[test]
fn collisions_resolve_by_tier_and_never_by_arrival() {
    use cranium_core::identifiers::CollisionOutcome;

    let unscoped = KeyTier::Unscoped;
    let weak = KeyTier::of("weaker:x").unwrap();
    let strong = KeyTier::of("strong:x").unwrap().with_priority(200);

    // A vacant key needs no negotiation.
    assert_eq!(
        KeyTier::resolve(None, &unscoped),
        CollisionOutcome::Vacant
    );

    // Any Pack outranks unscoped content, in both directions.
    assert_eq!(
        KeyTier::resolve(Some(&unscoped), &weak),
        CollisionOutcome::Replaced
    );
    assert_eq!(
        KeyTier::resolve(Some(&weak), &unscoped),
        CollisionOutcome::Rejected
    );

    // Priority decides between Packs.
    assert_eq!(
        KeyTier::resolve(Some(&weak), &strong),
        CollisionOutcome::Replaced
    );
    assert_eq!(
        KeyTier::resolve(Some(&strong), &weak),
        CollisionOutcome::Rejected
    );

    // A builtin neither yields nor is displaced.
    assert_eq!(
        KeyTier::resolve(Some(&KeyTier::Builtin), &strong),
        CollisionOutcome::Rejected
    );
    assert_eq!(
        KeyTier::resolve(Some(&strong), &KeyTier::Builtin),
        CollisionOutcome::Replaced
    );
}

#[test]
fn equal_priority_packs_break_lexically_not_by_arrival() {
    use cranium_core::identifiers::CollisionOutcome;

    let alpha = KeyTier::of("alpha:x").unwrap();
    let beta = KeyTier::of("beta:x").unwrap();

    // "alpha" wins whichever order the two arrive in.
    assert_eq!(
        KeyTier::resolve(Some(&beta), &alpha),
        CollisionOutcome::Replaced
    );
    assert_eq!(
        KeyTier::resolve(Some(&alpha), &beta),
        CollisionOutcome::Rejected
    );

    // The same Pack re-registering is an edit, not a conflict.
    assert_eq!(
        KeyTier::resolve(Some(&alpha), &alpha),
        CollisionOutcome::Replaced
    );
}

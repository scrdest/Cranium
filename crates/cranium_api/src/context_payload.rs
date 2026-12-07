/* 
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. 
If a copy of the MPL was not distributed with this file, 
You can obtain one at https://mozilla.org/MPL/2.0/. 
*/
//! Turning a [`Context`] into an FFI-safe payload.
//! 
//! This is *mechanism*, which is why it lives here and not in `cranium-ffi`: producing a payload 
//! needs three things only the AI Server has — the marker registry, the app's type registry, and the
//! host-ID registry the app declared through `ApiChannelsPlugin::<I>`.
//! 
//! Being generic over `I` is the point, not an accident. A context can hold `Entity` slots, and an
//! `Entity` means nothing to a non-Rust host: it has to be translated into the host's *own*
//! identifier. That translation is not something to abstract behind a callback — `I` is declared 
//! once, at app setup, and the very same registry that fills `host_agent_id` has to fill a context's
//! target ids, or one message could carry two different identifiers for the same thing. Taking
//! `&EntityToHostIdRegistry<I>` keeps that link visible in the signature and checkable by the 
//! compiler.
//! 
//! Two behaviours worth knowing before changing anything:
//! 
//! 1. **Entity slots are resolved to host ids, and the transform is one-way.** Such an entry's
//!    `type_path` is `"string"`, not the runtime type path; it cannot be rehydrated into an `Entity`.
//!    With no inbound path in scope that costs nothing, and it stops a Bevy handle from ever leaking
//!    into a host that could not use it.
//! 2. **`Multi` is the default; `Single` is opt-in.** Only an ActionSet that explicitly declares its 
//!    context single-valued gets the collapse, and only if that declaration still holds at encode 
//!    time. A violated declaration falls back to `Multi` and sets `single_assertion_violated`, which 
//!    the caller logs — a worse-shaped payload still beats a decision that never arrives.
//! 
//! See `cranium_ffi::context::encode_payload` for the format layer.

use alloc::string::{String, ToString};
use alloc::vec::Vec;

use cranium_core::bevy::ecs::entity::Entity;
use cranium_core::bevy::reflect::{PartialReflect, TypeRegistry};
use cranium_core::reflectmap::ReflectMapMarkerRegistry;
use cranium_core::types::Context;

use cranium_ffi::context::{
    BodyRef, ContextFormat, EncodeError, EntryRef, EntryValue, HostIdRender,
};
use cranium_ffi::HostIdType;

use crate::channels::EntityToHostIdRegistry;

/// Everything [`encode_context`] needs that is not data.
#[derive(Debug, Clone, Copy)]
pub struct ContextEncodeSettings {
    pub format: ContextFormat,
    /// Set only when the ActionSet declared this Action's context single-valued.
    pub single_valued: bool,
    /// Payloads larger than this are truncated down (multi only). Guards against one pathological 
    /// slot — a huge `Vec`, say — stalling the output channel.
    pub max_bytes: usize,
}

impl Default for ContextEncodeSettings {
    fn default() -> Self {
        Self {
            format: ContextFormat::DEFAULT,
            single_valued: false,
            max_bytes: 64 * 1024,
        }
    }
}

/// The result of encoding one `Context`.
#[derive(Debug, Clone)]
pub struct EncodedContext {
    pub bytes: Vec<u8>,
    /// Entries omitted: unregistered marker, unserializable type, unmapped entity, or truncation.
    pub dropped: u32,
    /// True if entries were shed to respect `max_bytes`.
    pub truncated: bool,
    /// True if the ActionSet claimed `single_valued` but the context did not comply, so `Multi` was 
    /// emitted instead. Logged by the caller, never fatal.
    pub single_assertion_violated: bool,
}

/// One slot, owned by the encoder so the payload can be rebuilt while truncating.
struct OwnedEntry<'a> {
    marker: &'static str,
    key: String,
    /// Owned because `PartialReflect::reflect_type_path` is tied to the borrowed value rather than 
    /// returning a `'static` path.
    type_path: String,
    value: EntryValue<'a>,
}

impl<'a> OwnedEntry<'a> {
    fn as_ref(&self) -> EntryRef<'_> {
        EntryRef {
            marker: self.marker,
            key: self.key.as_str(),
            type_path: self.type_path.as_str(),
            value: match &self.value {
                EntryValue::Reflect(value) => EntryValue::Reflect(*value),
                EntryValue::Text(text) => EntryValue::Text(text.clone()),
            },
        }
    }
}

/// Encodes a `Context` into a self-describing byte payload.
/// 
/// `host_ids` is the app's entity-to-host-id registry, for the host-ID type the app declared through
/// `ApiChannelsPlugin::<I>`. Slots holding an `Entity` whose id is not in that registry are omitted 
/// and counted in `dropped`: an id the host cannot resolve is worse than a missing slot, because it 
/// silently means nothing on the other side.
pub fn encode_context<I: HostIdType + HostIdRender>(
    context: &Context,
    markers: &ReflectMapMarkerRegistry,
    registry: &TypeRegistry,
    settings: &ContextEncodeSettings,
    host_ids: &EntityToHostIdRegistry<I>,
) -> Result<EncodedContext, EncodeError> {
    let mut entries: Vec<OwnedEntry<'_>> = Vec::new();
    let mut dropped: u32 = 0;

    for ((marker_key, key), value) in context.map.iter_raw() {
        // The map's keys are typepaths or NAMEs depending on a build feature, so probe both; 
        // `MarkerInfo` carries both directions, so either lookup yields the same record.
        let Some(info) = markers
            .get_by_typepath(marker_key)
            .or_else(|| markers.get_by_name(marker_key))
        else {
            dropped += 1;
            continue;
        };

        // Entity slots become the host's own identifier. Deliberately one-way.
        if info.value_type_id == core::any::TypeId::of::<Entity>() {
            match value
                .downcast_ref::<Entity>()
                .and_then(|entity| host_ids.0.get(entity).map(HostIdRender::render))
            {
                Some(host_id) => entries.push(OwnedEntry {
                    marker: info.name,
                    key: key.to_string(),
                    type_path: "string".to_string(),
                    value: EntryValue::Text(host_id),
                }),
                None => dropped += 1,
            }

            continue;
        }

        entries.push(OwnedEntry {
            marker: info.name,
            key: key.to_string(),
            type_path: value.reflect_type_path().to_string(),
            value: EntryValue::Reflect(value.as_partial_reflect()),
        });
    }

    // Deterministic projection, for the same reasons as `capture_map`: identical maps must produce 
    // identical bytes, so logs diff cleanly and truncation is reproducible.
    entries.sort_by(|a, b| {
        a.marker
            .cmp(b.marker)
            .then_with(|| a.key.cmp(&b.key))
            .then_with(|| a.type_path.cmp(&b.type_path))
    });

    // Single is only allowed when the declaration holds and nothing has already gone missing.
    let mut single_assertion_violated = false;
    let single_text = if settings.single_valued {
        if dropped == 0 && entries.len() == 1 {
            match &entries[0].value {
                EntryValue::Text(text) => Some(text.clone()),
                EntryValue::Reflect(value) => render_single(*value),
            }
        } else {
            None
        }
    } else {
        None
    };

    if settings.single_valued && single_text.is_none() {
        single_assertion_violated = true;
    }

    // Encode, shedding trailing entries if the payload would blow the budget.
    let mut truncated = false;
    let bytes = loop {
        let refs: Vec<EntryRef<'_>> = entries.iter().map(OwnedEntry::as_ref).collect();

        let body = match &single_text {
            Some(text) => BodyRef::Single(text.clone()),
            None => BodyRef::Multi(refs.as_slice()),
        };

        let encoded = cranium_ffi::context::encode_payload(
            settings.format,
            dropped,
            truncated,
            body,
            registry,
        )?;

        if encoded.len() <= settings.max_bytes {
            break encoded;
        }

        if single_text.is_some() {
            // Never truncate a single value: it is one datum, and half a string is worse than an 
            // oversize one.
            break encoded;
        }

        if entries.is_empty() {
            break encoded;
        }

        entries.pop();
        dropped += 1;
        truncated = true;
    };

    Ok(EncodedContext {
        bytes,
        dropped,
        truncated,
        single_assertion_violated,
    })
}

/// Renders a single value as text, if it has a faithful text form.
/// 
/// Returns `None` for anything structured: a struct or a `Vec` has no meaningful string 
/// representation, and stringifying it would either lose information or force double-encoding, so 
/// those contexts stay `Multi` where the full type metadata is available.
fn render_single(value: &dyn PartialReflect) -> Option<String> {
    let concrete = value.try_as_reflect()?;

    if let Some(v) = concrete.downcast_ref::<String>() {
        return Some(v.clone());
    }
    if let Some(v) = concrete.downcast_ref::<&'static str>() {
        return Some((*v).to_string());
    }
    if let Some(v) = concrete.downcast_ref::<bool>() {
        return Some(v.to_string());
    }

    macro_rules! numeric {
        ($($t:ty),* $(,)?) => { $(
            if let Some(v) = concrete.downcast_ref::<$t>() {
                return Some(v.to_string());
            }
        )* };
    }
    numeric!(i8, i16, i32, i64, i128, u8, u16, u32, u64, u128, f32, f64);

    None
}

#[cfg(test)]
mod test {
    use super::*;

    use cranium_core::bevy::ecs::world::World;
    use cranium_core::reflectmap::{EntityMarker, ReflectMapTypeMarker, U32Marker};
    use cranium_ffi::NativeHostIdType;

    /// The same shapes and registries a real `ApiChannelsPlugin::<NativeHostIdType>` app has.
    fn setup() -> (
        TypeRegistry,
        ReflectMapMarkerRegistry,
        EntityToHostIdRegistry<NativeHostIdType>,
    ) {
        let mut registry = TypeRegistry::default();
        registry.register::<u32>();
        registry.register::<Entity>();

        let mut markers = ReflectMapMarkerRegistry::default();
        markers.register::<U32Marker>();
        markers.register::<EntityMarker>();

        (
            registry,
            markers,
            EntityToHostIdRegistry::<NativeHostIdType>::default(),
        )
    }

    fn settings(format: ContextFormat, single_valued: bool) -> ContextEncodeSettings {
        ContextEncodeSettings {
            format,
            single_valued,
            max_bytes: 64 * 1024,
        }
    }

    fn json(bytes: &[u8]) -> serde_json::Value {
        serde_json::from_slice(bytes).expect("payload is valid JSON")
    }

    fn entity() -> Entity {
        World::new().spawn(()).id()
    }

    /// `Context` deliberately has no `Default`, so build the empty one explicitly.
    fn empty_context() -> Context {
        Context {
            map: Default::default(),
        }
    }

    #[test]
    fn the_payload_schema_is_stable() {
        // Locks the wire shape a host decodes against. A failure here is not a nuisance - it means a
        // consumer's decoder will break, and that the change warrants a `CONTEXT_PAYLOAD_VERSION`
        // bump. Compared structurally rather than as raw text so key order is not the thing under
        // test, but a missing, extra or renamed field still fails.
        let (registry, markers, host_ids) = setup();
        let mut context = empty_context();
        context.map.insert::<U32Marker>("count".into(), 7u32);

        let encoded = encode_context(
            &context,
            &markers,
            &registry,
            &settings(ContextFormat::Json, false),
            &host_ids,
        )
        .expect("encodes");

        assert_eq!(
            json(&encoded.bytes),
            serde_json::json!({
                "version": cranium_ffi::CONTEXT_PAYLOAD_VERSION,
                "format": 0,
                "dropped": 0,
                "truncated": false,
                "body": [{
                    "marker": U32Marker::NAME,
                    "key": "count",
                    "type_path": "u32",
                    "value": 7,
                }],
            })
        );
    }

    #[test]
    fn a_scalar_slot_encodes_as_a_keyed_entry() {
        let (registry, markers, host_ids) = setup();
        let mut context = empty_context();
        context.map.insert::<U32Marker>("count".into(), 7u32);

        let encoded = encode_context(
            &context,
            &markers,
            &registry,
            &settings(ContextFormat::Json, false),
            &host_ids,
        )
        .expect("encodes");

        let payload = json(&encoded.bytes);

        assert_eq!(payload["version"], cranium_ffi::CONTEXT_PAYLOAD_VERSION);
        assert_eq!(payload["format"], ContextFormat::Json.tag());
        assert_eq!(payload["dropped"], 0);
        assert_eq!(payload["truncated"], false);

        let entry = &payload["body"][0];
        assert_eq!(entry["marker"], U32Marker::NAME);
        assert_eq!(entry["key"], "count");
        assert_eq!(entry["type_path"], "u32");
        assert_eq!(entry["value"], 7);
    }

    #[test]
    fn an_entity_slot_arrives_as_the_host_id_from_the_declared_registry() {
        let (registry, markers, mut host_ids) = setup();

        let target = entity();
        host_ids.0.insert(target, NativeHostIdType::U64(22));

        let mut context = empty_context();
        context.map.insert::<EntityMarker>("target".into(), target);

        let encoded = encode_context(
            &context,
            &markers,
            &registry,
            &settings(ContextFormat::Json, false),
            &host_ids,
        )
        .expect("encodes");

        let entry = &json(&encoded.bytes)["body"][0];

        // `22`, not `U64(22)`: the host gets its own identifier back, unwrapped.
        assert_eq!(entry["value"], "22");
        assert_eq!(entry["type_path"], "string", "resolution is a one-way transform");
        assert_eq!(entry["marker"], EntityMarker::NAME);
        assert_eq!(encoded.dropped, 0);
    }

    #[test]
    fn an_unmapped_entity_is_dropped_rather_than_leaked() {
        let (registry, markers, host_ids) = setup();
        let mut context = empty_context();
        context.map.insert::<EntityMarker>("target".into(), entity());

        let encoded = encode_context(
            &context,
            &markers,
            &registry,
            &settings(ContextFormat::Json, false),
            &host_ids,
        )
        .expect("encodes");

        assert_eq!(encoded.dropped, 1, "an unknown entity is omitted and counted");
        assert_eq!(
            json(&encoded.bytes)["body"].as_array().map(|a| a.len()),
            Some(0)
        );
    }

    #[test]
    fn an_opted_in_single_context_collapses_to_a_bare_string() {
        let (registry, markers, host_ids) = setup();
        let mut context = empty_context();
        context.map.insert::<U32Marker>("count".into(), 7u32);

        let encoded = encode_context(
            &context,
            &markers,
            &registry,
            &settings(ContextFormat::Json, true),
            &host_ids,
        )
        .expect("encodes");

        assert_eq!(json(&encoded.bytes)["body"], "7");
        assert!(!encoded.single_assertion_violated);
    }

    #[test]
    fn a_violated_single_declaration_falls_back_to_the_map() {
        let (registry, markers, mut host_ids) = setup();

        // Both slots must survive the gathering stage, or this would test dropping rather than the 
        // failed collapse.
        let target = entity();
        host_ids.0.insert(target, NativeHostIdType::U64(22));

        let mut context = empty_context();
        context.map.insert::<U32Marker>("count".into(), 7u32);
        context.map.insert::<EntityMarker>("target".into(), target);

        let encoded = encode_context(
            &context,
            &markers,
            &registry,
            &settings(ContextFormat::Json, true),
            &host_ids,
        )
        .expect("encodes");

        assert!(encoded.single_assertion_violated, "the caller should log this");
        assert_eq!(
            json(&encoded.bytes)["body"].as_array().map(|a| a.len()),
            Some(2)
        );
    }

    #[test]
    fn encoding_is_deterministic() {
        let (registry, markers, mut host_ids) = setup();

        let target = entity();
        host_ids.0.insert(target, NativeHostIdType::U64(22));

        let mut context = empty_context();
        context.map.insert::<U32Marker>("count".into(), 7u32);
        context.map.insert::<EntityMarker>("target".into(), target);

        let settings = settings(ContextFormat::Json, false);
        let encode = |context: &Context| {
            encode_context(context, &markers, &registry, &settings, &host_ids)
                .expect("encodes")
                .bytes
        };

        assert_eq!(encode(&context), encode(&context));
    }

    #[test]
    fn an_oversize_payload_sheds_entries_and_says_so() {
        let (registry, markers, host_ids) = setup();
        let mut context = empty_context();
        context.map.insert::<U32Marker>("count".into(), 7u32);
        context.map.insert::<U32Marker>("other".into(), 9u32);

        let encoded = encode_context(
            &context,
            &markers,
            &registry,
            &ContextEncodeSettings {
                format: ContextFormat::Json,
                single_valued: false,
                max_bytes: 1,
            },
            &host_ids,
        )
        .expect("encodes");

        assert!(encoded.truncated);

        let payload = json(&encoded.bytes);
        let body = payload["body"].as_array().expect("a multi body");
        assert!(body.len() < 2, "entries were shed");
        assert_eq!(
            payload["dropped"],
            encoded.dropped,
            "the header and the result agree on how many slots went missing"
        );
    }
}

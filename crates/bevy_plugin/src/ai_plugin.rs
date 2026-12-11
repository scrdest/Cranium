/* 
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. 
If a copy of the MPL was not distributed with this file, 
You can obtain one at https://mozilla.org/MPL/2.0/. 
*/

#[cfg(feature = "logging")]
use cranium_core::bevy;
use cranium_core::bevy::prelude::*;
use cranium_core::actions;
use cranium_core::action_runtime;
use cranium_core::action_state;
use cranium_core::considerations;
use cranium_core::context_fetchers;
use cranium_core::decision_loop;
use cranium_core::events;
use cranium_core::schedule;
use cranium_core::smart_object;

#[cfg(feature = "include_actionset_loader")]
use cranium_actionset_loader::ActionSetAssetPlugin;

/// Which `ActionSet` format backend `CraniumPlugin` registers on your behalf.
/// 
/// `CraniumPlugin` is not the place to pick a serialization format, but `include_actionset_loader`
/// has to register *some* loader. So it resolves to the first enabled format in a fixed order of
/// preference - RON, then YAML, JSON, TOML, MessagePack, CBOR, Postcard. Enable one of the passthrough
/// features to choose.
/// 
/// If you want several formats registered at once, or a backend of your own, register
/// `ActionSetAssetPlugin::<YourBackend>::default()` yourself and leave this feature off.
#[cfg(all(feature = "include_actionset_loader", feature = "ron_support"))]
type ActionsetBackend = cranium_actionset_loader::ron_support::RonActionSetLoader;
#[cfg(all(feature = "include_actionset_loader", not(any(feature = "ron_support")), feature = "yaml_support"))]
type ActionsetBackend = cranium_actionset_loader::yaml_support::YamlActionSetLoader;
#[cfg(all(feature = "include_actionset_loader", not(any(feature = "ron_support", feature = "yaml_support")), feature = "json_support"))]
type ActionsetBackend = cranium_actionset_loader::json_support::JsonActionSetLoader;
#[cfg(all(feature = "include_actionset_loader", not(any(feature = "ron_support", feature = "yaml_support", feature = "json_support")), feature = "toml_support"))]
type ActionsetBackend = cranium_actionset_loader::toml_support::TomlActionSetLoader;
#[cfg(all(feature = "include_actionset_loader", not(any(feature = "ron_support", feature = "yaml_support", feature = "json_support", feature = "toml_support")), feature = "msgpack_support"))]
type ActionsetBackend = cranium_actionset_loader::msgpack_support::MsgpackActionSetLoader;
#[cfg(all(feature = "include_actionset_loader", not(any(feature = "ron_support", feature = "yaml_support", feature = "json_support", feature = "toml_support", feature = "msgpack_support")), feature = "std", not(feature = "nostd_support"), feature = "cbor_support"))]
type ActionsetBackend = cranium_actionset_loader::cbor_support::CborActionSetLoader;
#[cfg(all(feature = "include_actionset_loader", not(any(feature = "ron_support", feature = "yaml_support", feature = "json_support", feature = "toml_support", feature = "msgpack_support", feature = "cbor_support")), feature = "postcard_support"))]
type ActionsetBackend = cranium_actionset_loader::postcard_support::PostcardActionSetLoader;
#[cfg(all(feature = "include_actionset_loader", not(any(feature = "ron_support", feature = "yaml_support", feature = "json_support", feature = "toml_support", feature = "msgpack_support", feature = "cbor_support", feature = "postcard_support"))))]
compile_error!(
    "cranium-bevy-plugin: `include_actionset_loader` needs a format to register. Enable one of \
     ron_support / yaml_support / json_support / toml_support / msgpack_support / cbor_support / \
     postcard_support, or register ActionSetAssetPlugin yourself and turn this feature off."
);

#[cfg(feature = "ai_server")]
use cranium_core::bevy::remote::RemotePlugin;

pub enum CraniumPluginError {
    // NoDispatchBackends(Option<&'static str>),
    MutuallyExclusiveConfigOptions(Option<&'static str>)
}

#[derive(Default, Debug)]
pub struct CraniumPluginBuilder {
    include_actionset_loader: bool,
    include_ai_server: bool,
    include_simple_observer_dispatch: bool,
    include_simple_message_dispatch: bool,
    include_actiontracker_dispatch: bool,
}

impl CraniumPluginBuilder {
    pub fn build(&self) -> Result<CraniumPlugin, CraniumPluginError> {
        // tally up enabled dispatch backends so we can alert if > 1
        let dispatch_methods_used = [
            self.include_simple_observer_dispatch,
            self.include_simple_message_dispatch,
            self.include_actiontracker_dispatch,
        ]
        .into_iter()
        .filter(|p| *p)
        .count()
        ;

        if dispatch_methods_used < 1 {
            // `bevy::log` only exists when the `logging` feature is on, which is why this is gated.
            // Losing the warning is the price of a build with no logger to warn through.
            #[cfg(feature = "logging")]
            bevy::log::warn!(
                "No dispatch backends enabled for CraniumPlugin! 
                This is fine if you are using your own CUSTOM dispatch, but if not, 
                this means Cranium will NEVER actually invoke your callbacks, so it's 
                probably just wasting your CPU cycles for nothing."
            )
        }

        if dispatch_methods_used > 1 {
            return Err(CraniumPluginError::MutuallyExclusiveConfigOptions(Some(
                "Multiple dispatch backends enabled simultaneously! 
                Using multiple at the same time is currently unsupported as it would result 
                in double-triggering each Action. Please pick one and disable the others."
            )))
        }

        Ok(CraniumPlugin { 
            include_actionset_loader: self.include_actionset_loader, 
            include_ai_server: self.include_ai_server,
            include_simple_observer_dispatch: self.include_simple_observer_dispatch,
            include_simple_message_dispatch: self.include_simple_message_dispatch,
            include_actiontracker_dispatch: self.include_actiontracker_dispatch,
        })
    }

    pub fn set_include_actionset_loader(&mut self, val: bool) -> &mut Self {
        self.include_actionset_loader = val;
        self
    }

    pub fn set_include_ai_server(&mut self, val: bool) -> &mut Self {
        self.include_ai_server = val;
        self
    }

    pub fn set_include_simple_observer_dispatch(&mut self, val: bool) -> &mut Self {
        self.include_simple_observer_dispatch = val;
        self
    }

    pub fn set_include_simple_message_dispatch(&mut self, val: bool) -> &mut Self {
        self.include_simple_message_dispatch = val;
        self
    }

    pub fn set_include_actiontracker_dispatch(&mut self, val: bool) -> &mut Self {
        self.include_actiontracker_dispatch = val;
        self
    }
}

pub struct CraniumPlugin {
    /// Whether to add an assetloader for ActionSets. 
    /// The include_actionset_loader feature is required for this to work; defaults to True if it is enabled
    /// (otherwise, why did you bother adding the extra feature?)
    include_actionset_loader: bool,
    
    /// Whether to add an AI Server for running Cranium as a DLL. 
    /// The ai_server feature is required for this to work; defaults to True if it is enabled
    /// (otherwise, why did you bother adding the extra feature?)
    include_ai_server: bool,

    /// Whether to use the simplistic user-code dispatch based on Observers. 
    /// 
    /// This is a pretty limited method - it does not track the Action execution at all - but 
    /// you may find it handy if your game already has its own machinery for tracking Action 
    /// execution, and all you want out of Cranium is to shut up and run a simple callback.
    /// 
    /// Note that this and other `include_*_dispatch` options are currently mutually exclusive; 
    /// the paths ultimately emit the SAME dispatch Messages, so if you enabled both, you'd 
    /// be double-booking your callbacks on the first tick.
    include_simple_observer_dispatch: bool,

    /// Whether to use the simplistic user-code dispatch based on Messages. 
    /// 
    /// This is a pretty limited method - it does not track the Action execution at all - but 
    /// you may find it handy if your game already has its own machinery for tracking Action 
    /// execution, and all you want out of Cranium is to shut up and run a simple callback.
    /// 
    /// Note that this and other `include_*_dispatch` options are currently mutually exclusive; 
    /// the paths ultimately emit the SAME dispatch Messages, so if you enabled both, you'd 
    /// be double-booking your callbacks on the first tick.
    include_simple_message_dispatch: bool,

    /// Whether to use the full ActionTracker-based state machine for executing Actions.
    /// 
    /// This is a more complex and more powerful backend for running your AI Actions, 
    /// most notably capable of expressing stuff that can happen over multiple ticks,
    /// but it comes at the cost of more processing overhead, and it may clash or 
    /// duplicate your preexisting solution for tracking Action execution.
    /// 
    /// *This is currently the default backend.*
    /// 
    /// Note that this and `include_simple_observer_dispatch` are currently mutually exclusive; 
    /// the two paths ultimately emit the SAME dispatch Messages, so if you enabled both, you'd 
    /// be double-booking your callbacks on the first tick.
    include_actiontracker_dispatch: bool,
}

impl CraniumPlugin {
    pub fn builder() -> CraniumPluginBuilder {
        CraniumPluginBuilder::default()
    }

    /// Creates a new CraniumPluginBuilder with config copied from the current plugin, 
    /// so that you can tweak the values and produce a new instance of this plugin (or just clone it).
    pub fn copy_to_builder(&self) -> CraniumPluginBuilder {
        CraniumPluginBuilder { 
            include_actionset_loader: self.include_actionset_loader, 
            include_ai_server: self.include_ai_server,
            include_simple_observer_dispatch: self.include_simple_observer_dispatch,
            include_simple_message_dispatch: self.include_simple_message_dispatch,
            include_actiontracker_dispatch: self.include_actiontracker_dispatch,
        }
    }
}

impl Default for CraniumPlugin {
    fn default() -> Self {
        let include_actionset_loader = cfg!(feature = "include_actionset_loader");
        let include_ai_server= cfg!(feature = "ai_server");
        let include_simple_observer_dispatch = false;
        let include_simple_message_dispatch = false;
        let include_actiontracker_dispatch = true;

        Self {
            include_actionset_loader,
            include_ai_server,
            include_simple_observer_dispatch, 
            include_simple_message_dispatch, 
            include_actiontracker_dispatch,
        }
    }
}

impl TryFrom<CraniumPluginBuilder> for CraniumPlugin {
    type Error = CraniumPluginError;

    fn try_from(value: CraniumPluginBuilder) -> Result<Self, Self::Error> {
        value.build()
    }
}

impl Plugin for CraniumPlugin {
    fn build(&self, app: &mut App) {
        // Present only when tracing is compiled in: no resource means the decision loop has
        // nothing to write to and skips the whole path.
        #[cfg(feature = "traces")]
        app.init_resource::<cranium_core::traces::DecisionTraces>();

        // ActionSets are validated where they arrive, and only committed when they pass.
        #[cfg(feature = "include_actionset_loader")]
        app.init_resource::<cranium_core::validation_assets::ValidationReports>()
            .init_resource::<cranium_core::manifest::ActionSetManifest>()
            .add_message::<cranium_core::manifest::ActionSetManifestChanged>()
            .add_systems(
                Update,
                cranium_core::validation_assets::validate_loaded_action_sets,
            );

        #[cfg(feature = "include_actionset_loader")]
        if self.include_actionset_loader {
            app
            .add_plugins((
                ActionSetAssetPlugin::<ActionsetBackend>::default(), 
            ));
        }

        #[cfg(feature = "ai_server")]
        if self.include_ai_server {
            app
            .add_plugins((
                RemotePlugin::default(), 
            ));
        }

        // The stock considerations arrive registered, but with no history to read: a host that
        // wants them feeds `ActionHistory` itself (see `hysteresis.rs`).
        #[cfg(feature = "hysteresis")]
        app.add_plugins(cranium_core::hysteresis::HysteresisPlugin);

        // Cranium time is core, so it is installed once here: memories and hysteresis only
        // assume it exists, and a host that drives its own clock can leave this out.
        app.add_plugins(cranium_core::clock::CraniumClockPlugin);
        
        // Identity is core too: every entity gets a `CraniumId` and both bijections are kept
        // current, so anything that means "the same agent across a save" can say so without
        // holding an `Entity` handle.
        app.add_plugins(cranium_core::ids::CraniumIdPlugin);

        // Memory is core functionality rather than an optional backend: the sweep pass is
        // cheap, and an app that registers no slot types pays nothing for it.
        app.add_plugins(cranium_core::memories::MemoryPlugin);

        app
        .add_plugins((
            actions::ActionHandlerPlugin,
            action_state::ActionStateUpdatesPlugin,
            context_fetchers::ContextFetcherPlugin, 
            considerations::ConsiderationPlugin,
            schedule::CraniumScheduleStagesPlugin,
        ))

        .init_resource::<action_runtime::UserDefaultActionTrackerSpawnConfig>()
        .init_resource::<smart_object::ActionSetStore>()
        .init_resource::<decision_loop::DecisionEngineConfig>()
        .init_resource::<events::AiDecisionRequestsBuffer>()
        .init_resource::<events::LastAiDecisionRequested>()

        .add_message::<events::AiActionPickedMessage>()
        .add_message::<events::AiDecisionRequestedMessage>()
        .add_message::<events::AiActionDispatchToUserCode>()
        .add_observer(events::bridge_decision_request_event)
        
        .add_systems(
            FixedUpdate, 
            (
                events::drain_decision_requests_into_buffer,
                events::select_decision_batch,
            )
            .chain()
            .in_set(schedule::CraniumSet::Request)
        )

        .add_systems(
            FixedUpdate, 
            (
                decision_loop::decision_engine,
            )
            .in_set(schedule::CraniumSet::Process)
            .run_if(events::has_pending_decision_work)
        )

        .add_systems(
            FixedUpdate, 
            (
                events::maintain_decision_requests_buffer
            )
            .in_set(schedule::CraniumSet::Maintain)
            .run_if(events::has_pending_decision_work)
        )
        ;

        if self.include_actiontracker_dispatch {
            app
            .add_systems(
                FixedUpdate, 
                (
                    decision_loop::handle_dispatch_to_user_actions,
                )
                .in_set(schedule::CraniumSet::Dispatch)
            )
            .add_systems(
                FixedUpdate, 
                (
                    action_runtime::actiontracker_done_cleanup_system,
                )
                .in_set(schedule::CraniumSet::Maintain)
            )
            .add_observer(action_runtime::create_tracker_for_picked_action)
            .add_observer(action_runtime::actiontracker_triggered_spawner)
            .add_observer(action_runtime::actiontracker_triggered_despawner)
            ;
        }

        if self.include_simple_observer_dispatch {
            app
            .add_systems(
                FixedUpdate, 
                (
                    decision_loop::handle_dispatch_to_user_actions,
                )
                .chain()
                .in_set(schedule::CraniumSet::Dispatch)
            )
            .add_observer(decision_loop::trigger_dispatch_to_user_actions_eventbased)
            ;
        }

        if self.include_simple_message_dispatch {
            app
            .add_systems(
                FixedUpdate, 
                (
                    decision_loop::trigger_dispatch_to_user_actions_messagebased,
                    decision_loop::handle_dispatch_to_user_actions,
                )
                .chain()
                .in_set(schedule::CraniumSet::Dispatch)
            )
            ;
        }
    }
}

#[cfg(test)]
mod builder_test {
    use super::*;

    /// A builder with exactly the given dispatch backends turned on.
    fn with_backends(observer: bool, message: bool, tracker: bool) -> CraniumPluginBuilder {
        let mut builder = CraniumPluginBuilder::default();

        builder.set_include_simple_observer_dispatch(observer);
        builder.set_include_simple_message_dispatch(message);
        builder.set_include_actiontracker_dispatch(tracker);

        builder
    }

    #[test]
    fn a_single_dispatch_backend_is_accepted() {
        assert!(with_backends(false, false, true).build().is_ok());
        assert!(with_backends(true, false, false).build().is_ok());
        assert!(with_backends(false, true, false).build().is_ok());
    }

    #[test]
    fn more_than_one_dispatch_backend_is_refused() {
        // Every pair, because the check is a count rather than a specific combination - and the
        // failure mode it prevents (double-booking every callback) is not something a user would
        // notice until their Actions started running twice.
        for (observer, message, tracker) in [(true, true, false), (true, false, true), (false, true, true)] {
            assert!(
                matches!(
                    with_backends(observer, message, tracker).build(),
                    Err(CraniumPluginError::MutuallyExclusiveConfigOptions(_))
                ),
                "expected a refusal for observer={observer}, message={message}, tracker={tracker}"
            );
        }
    }

    #[test]
    fn no_dispatch_backend_is_accepted() {
        // Deliberately allowed, not an error: a host with its own dispatch pipeline needs none of
        // ours. The plugin warns instead, because the other explanation is that you simply forgot.
        assert!(with_backends(false, false, false).build().is_ok());
    }
}

//! A streaming worker exclusively processes the instance. Native setup and
//! final release stay on the application executor that owns platform timers.
use super::{AudioEffect, PluginTransport, Vst3Instance, Vst3OwnedAuthoredPlan};
use std::ops::{Deref, DerefMut};
use std::path::Path;

#[cfg(any(target_os = "macos", test))]
use crate::application_main::ApplicationMainExecutor;

pub struct PreparedVst3Instance {
    instance: Option<Box<Vst3Instance>>,
    #[cfg(any(target_os = "macos", test))]
    owner: Option<ApplicationMainExecutor>,
    #[cfg(target_os = "macos")]
    close_editor: bool,
}

impl PreparedVst3Instance {
    /// Resolve files and state bytes before calling this. The preparation
    /// closure restores control state only. Run any latency probe afterwards
    /// on the calling worker, outside the main-thread control turn.
    pub fn load(
        bundle: &Path,
        name: &str,
        sample_rate: u32,
        max_frames: u32,
        prepare: impl FnOnce(&mut Vst3Instance) -> Result<(), String> + Send + 'static,
    ) -> Result<Self, String> {
        let bundle = bundle.to_owned();
        let name = name.to_owned();
        Self::load_for_worker(move || {
            let mut instance = Vst3Instance::load_class(&bundle, &name, sample_rate, max_frames)?;
            prepare(&mut instance)?;
            Ok(instance)
        })
    }

    /// Restore an inspection instance under the native editor owner.
    pub fn load_for_inspection(
        bundle: &Path,
        name: &str,
        sample_rate: u32,
        max_frames: u32,
        prepare: impl FnOnce(&mut Vst3Instance) -> Result<(), String> + Send + 'static,
    ) -> Result<Self, String> {
        #[cfg(target_os = "macos")]
        {
            let bundle = bundle.to_owned();
            let name = name.to_owned();
            let owner = crate::application_main::registered_ui_executor()
                .map_err(|error| error.to_string())?;
            Self::prepare_on(&owner, move || {
                crate::application_main::check_ui_authority().map_err(|error| error.to_string())?;
                let mut instance =
                    Vst3Instance::load_class(&bundle, &name, sample_rate, max_frames)?;
                prepare(&mut instance)?;
                Ok(instance)
            })
        }
        #[cfg(not(target_os = "macos"))]
        Self::load(bundle, name, sample_rate, max_frames, prepare)
    }

    /// Retire the insert editor on the same owner as its component.
    #[cfg(target_os = "macos")]
    pub fn close_editor_on_retirement(&mut self) {
        self.close_editor = true;
    }

    /// Materialized state and ordered authored values are admitted before the
    /// streaming worker receives ownership of the instance.
    pub fn load_authored(plan: Vst3OwnedAuthoredPlan, preset_name: String) -> Result<Self, String> {
        let Vst3OwnedAuthoredPlan {
            path,
            class_name,
            sample_rate,
            max_frames,
            component_state,
            parameters,
            budget,
        } = plan;
        #[cfg(any(test, feature = "test-support"))]
        let fixture = if parameters.is_empty() {
            super::test_support::fake_instance_for_id(&path.to_string_lossy(), max_frames)
        } else {
            super::test_support::fake_parameter_instance_for_id(&path.to_string_lossy(), max_frames)
        };
        let initialize = move |instance: &mut Vst3Instance| {
            if let Some(state) = component_state {
                instance.set_state_bytes(&state)?;
            }
            super::owned_lifecycle::apply_streaming_authored_initialization(
                instance, parameters, budget,
            )
            .map_err(|error| error.to_string())?;
            instance.bind_preset_edits(&preset_name);
            Ok(())
        };
        #[cfg(any(test, feature = "test-support"))]
        if let Some(mut instance) = fixture {
            initialize(&mut instance)?;
            return Ok(Self::local(instance));
        }
        Self::load(
            &path,
            class_name
                .as_deref()
                .ok_or("VST3 request has no resolved class")?,
            sample_rate,
            max_frames,
            initialize,
        )
    }

    fn load_for_worker(
        load: impl FnOnce() -> Result<Vst3Instance, String> + Send + 'static,
    ) -> Result<Self, String> {
        // The renderer sets this scope on the render, lane and block workers.
        // Shared graph construction also serves offline and standalone callers.
        #[cfg(target_os = "macos")]
        if crate::vst2_bridge::bridge_mode() == Some(crate::vst2_bridge::BridgeMode::Streaming) {
            let owner = crate::application_main::registered_ui_executor()
                .map_err(|error| error.to_string())?;
            return Self::prepare_on(&owner, move || {
                crate::application_main::check_ui_authority().map_err(|error| error.to_string())?;
                load()
            });
        }
        load().map(Self::local)
    }

    #[cfg(any(target_os = "macos", test))]
    fn prepare_on(
        owner: &ApplicationMainExecutor,
        load: impl FnOnce() -> Result<Vst3Instance, String> + Send + 'static,
    ) -> Result<Self, String> {
        let retirement = owner.clone();
        owner
            .dispatch_control(move || {
                // Wrap before handing ownership to the channel, including when
                // the waiting worker abandons its result during a replacement.
                Ok(Self {
                    instance: Some(Box::new(load()?)),
                    owner: Some(retirement),
                    #[cfg(target_os = "macos")]
                    close_editor: false,
                })
            })?
            .wait()
    }

    fn local(instance: Vst3Instance) -> Self {
        Self {
            instance: Some(Box::new(instance)),
            #[cfg(any(target_os = "macos", test))]
            owner: None,
            #[cfg(target_os = "macos")]
            close_editor: false,
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn from_fixture(instance: Vst3Instance) -> Self {
        Self::local(instance)
    }
}

impl Deref for PreparedVst3Instance {
    type Target = Vst3Instance;

    fn deref(&self) -> &Self::Target {
        self.instance.as_deref().expect("live prepared instance")
    }
}

impl DerefMut for PreparedVst3Instance {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.instance
            .as_deref_mut()
            .expect("live prepared instance")
    }
}

impl AsMut<Vst3Instance> for PreparedVst3Instance {
    fn as_mut(&mut self) -> &mut Vst3Instance {
        self.deref_mut()
    }
}

#[cfg(any(target_os = "macos", test))]
impl Drop for PreparedVst3Instance {
    fn drop(&mut self) {
        let Some(owner) = &self.owner else {
            return;
        };
        let Some(instance) = self.instance.take() else {
            return;
        };
        #[cfg(target_os = "macos")]
        let close_editor = self.close_editor;
        let task = Box::new(move || {
            #[cfg(target_os = "macos")]
            if close_editor {
                let result = instance
                    .try_gui_handle()
                    .and_then(|gui| gui.map_or(Ok(()), |gui| gui.close()));
                if let Err(error) = result {
                    log::error!("VST3 editor retirement failed: {error}");
                }
            }
            drop(instance);
        });
        if let Err((error, task)) = owner.defer_retirement(task) {
            // Never fall back to foreign teardown on a worker. Queue exhaustion
            // closes further control admission and retains this ownership.
            std::mem::forget(task);
            log::error!("VST3 retirement refused: {error}");
        }
    }
}

impl AudioEffect for PreparedVst3Instance {
    fn process(&mut self, buffer: &mut [f32], sample_rate: u32) {
        self.deref_mut().process(buffer, sample_rate);
    }

    fn process_with_transport(
        &mut self,
        buffer: &mut [f32],
        sample_rate: u32,
        transport: Option<PluginTransport>,
    ) {
        self.deref_mut()
            .process_with_transport(buffer, sample_rate, transport);
    }

    fn process_with_sidechain(
        &mut self,
        buffer: &mut [f32],
        sidechain: &[f32],
        sample_rate: u32,
        transport: Option<PluginTransport>,
    ) {
        self.deref_mut()
            .process_with_sidechain(buffer, sidechain, sample_rate, transport);
    }

    fn supports_sidechain(&self) -> bool {
        self.deref().supports_sidechain()
    }

    fn sidechain_input_labels(&self) -> Vec<String> {
        self.deref().sidechain_input_labels()
    }

    fn set_param(&mut self, name: &str, value: f64) {
        self.deref_mut().set_param(name, value);
    }

    fn queue_param_at(&mut self, name: &str, value: f64, sample_offset: u32) -> bool {
        self.deref_mut().queue_param_at(name, value, sample_offset)
    }

    fn supports_param_offsets(&self) -> bool {
        self.deref().supports_param_offsets()
    }

    fn max_block_frames(&self) -> u32 {
        self.deref().max_block_frames()
    }

    fn get_param(&self, name: &str) -> Option<f64> {
        self.deref().get_param(name)
    }

    fn reset(&mut self) {
        AudioEffect::reset(self.deref_mut());
    }

    fn processing_failed(&self) -> bool {
        self.deref().processing_failed()
    }

    fn take_processing_failure(&self) -> oc_audio::ProcessingFailureReport {
        self.deref().take_processing_failure()
    }

    fn latency_samples(&self) -> u32 {
        self.deref().latency_samples()
    }

    fn tail_samples(&self) -> u32 {
        AudioEffect::tail_samples(self.deref())
    }

    fn plugin_tail_samples(&self) -> Option<u32> {
        AudioEffect::plugin_tail_samples(self.deref())
    }

    fn name(&self) -> &str {
        AudioEffect::name(self.deref())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vst3_instance::native_fixture::NativeFixture;
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn streaming_applies_authored_values_on_its_constructor_thread() {
        use crate::preset_parameters::ParameterWriteDomain;
        use crate::vst3_instance::{
            Vst3AuthoredInput, Vst3ProcessingBudget, test_support::FAKE_ONE_BUS_ID,
        };
        let plan = Vst3OwnedAuthoredPlan {
            path: FAKE_ONE_BUS_ID.into(),
            class_name: None,
            sample_rate: 48_000,
            max_frames: 512,
            component_state: None,
            parameters: vec![Vst3AuthoredInput {
                name: "Gain".into(),
                native_value: Some(0.25),
                domain: ParameterWriteDomain::Normalized,
                external_claim: false,
            }],
            budget: Vst3ProcessingBudget::default(),
        };
        let prepared = PreparedVst3Instance::load_authored(plan, "Keys".into()).unwrap();
        assert_eq!(prepared.get_param("Gain"), Some(0.25));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn only_streaming_loads_move_from_the_worker_to_registered_main() {
        use crate::vst2_bridge::{BridgeMode, BridgeScope};
        let owner = ApplicationMainExecutor::ensure_test_executor().unwrap();
        assert!(!owner.is_current());
        for (scope, expected) in [
            (None, "worker"),
            (Some(BridgeMode::Offline), "worker"),
            (Some(BridgeMode::Streaming), "main"),
        ] {
            let _scope = scope.map(BridgeScope::enter);
            let executor = owner.clone();
            // A refused in-memory load records the execution role without
            // touching a bundle or creating a native UI object.
            let result = PreparedVst3Instance::load_for_worker(move || {
                Err(if executor.is_current() {
                    "main"
                } else {
                    "worker"
                }
                .to_owned())
            });
            assert_eq!(result.err().as_deref(), Some(expected));
        }
    }

    #[test]
    fn preparation_runs_on_the_executor_and_refusal_stays_on_it() {
        let (tx, rx) = mpsc::channel();
        let owner = ApplicationMainExecutor::fixture_current(move |task| {
            tx.send(task).map_err(|_| "lost owner".to_string())
        });
        let setup_thread = std::thread::current().id();
        let worker = std::thread::spawn(move || {
            PreparedVst3Instance::prepare_on(&owner, move || {
                assert_eq!(std::thread::current().id(), setup_thread);
                Err("refused restore".to_string())
            })
        });
        let task = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        task();
        assert_eq!(
            worker.join().unwrap().err().as_deref(),
            Some("refused restore")
        );
    }

    #[test]
    fn effect_processes_on_worker_and_retires_only_on_setup_thread_even_at_shutdown() {
        const PROCESS: u32 = 1;
        const RELEASE: u32 = 11;
        const COMPONENT_TERMINATE: u32 = 28;
        ApplicationMainExecutor::with_fixture_current(|owner| {
            let mut fixture = NativeFixture::new(true);
            fixture.configure_parameters_for_test(21);
            let instance = fixture.take_instance_for_preparation().unwrap();
            let mut prepared =
                PreparedVst3Instance::prepare_on(&owner, move || Ok(instance)).unwrap();
            owner.begin_shutdown().unwrap();
            std::thread::spawn(move || {
                let mut impulse = [1.0, -1.0];
                prepared.process(&mut impulse, 48_000);
                assert_eq!(impulse, [0.0, 0.0]);
                let mut tail = [0.0; 2];
                prepared.process(&mut tail, 48_000);
                assert_eq!(tail, [0.25, -0.25]);
                drop(prepared);
            })
            .join()
            .unwrap();
            assert_eq!(fixture.calls(PROCESS), 2);
            assert!(!fixture.last_call_on_ui_for_test(PROCESS));
            assert_eq!(fixture.calls(COMPONENT_TERMINATE), 0);
            assert_eq!(fixture.calls(RELEASE), 0);

            owner.poll().unwrap();
            assert_eq!(fixture.calls(COMPONENT_TERMINATE), 1);
            assert!(fixture.last_call_on_ui_for_test(COMPONENT_TERMINATE));
            let releases = fixture.calls(RELEASE);
            assert!(releases > 0);
            assert!(fixture.last_call_on_ui_for_test(RELEASE));
            owner.poll().unwrap();
            assert_eq!(fixture.calls(RELEASE), releases);
        });
    }
}

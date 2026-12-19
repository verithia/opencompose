//! Opportunistic OpenSynth calibration for the stopped or paused desktop.

use std::collections::VecDeque;
use std::mem::size_of;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use oc_dsl::ast::{Effect, EffectType, ParamValue, PresetDef, Project, Track};
use oc_engine::loudness::{TRIM_PARAM, pending_native_trim_key, trim_db};

use crate::live_synth::CALIBRATION_WORKER;

const MAX_JOBS: usize = 8;
const MAX_BYTES: usize = 64 * 1024;
const MAX_CANDIDATES: usize = 64;
const OPEN_PRESETS: usize = 128;

#[derive(Default)]
pub(crate) struct Batch {
    jobs: VecDeque<PresetDef>,
    keys: Vec<[u8; 16]>,
    bytes: usize,
    inspected: usize,
    replace: bool,
}

impl Batch {
    pub(crate) fn invalidate(&mut self) {
        self.replace = true;
    }

    pub(crate) fn consider(&mut self, track: &Track, preset: &PresetDef) {
        self.invalidate();
        if self.is_full() {
            return;
        }
        self.inspected += 1;
        if preset.state.is_some()
            || preset.create_from.is_some()
            || track.engine_params.as_ref().is_some_and(|params| {
                params.len() > MAX_BYTES / size_of::<(String, ParamValue)>()
                    || params.iter().any(|(key, _)| key == TRIM_PARAM)
            })
        {
            return;
        }
        let Some(bytes) = preset_bytes(preset, MAX_BYTES - self.bytes) else {
            return;
        };
        let Some(key) = pending_native_trim_key(preset) else {
            return;
        };
        if self.keys.contains(&key) {
            return;
        }
        self.bytes += bytes;
        self.keys.push(key);
        self.jobs.push_back(preset.clone());
    }

    fn is_full(&self) -> bool {
        self.jobs.len() == MAX_JOBS || self.inspected == MAX_CANDIDATES
    }

    pub(super) fn opened(project: &Project) -> Self {
        let mut batch = Self::default();
        if project.presets.len() > OPEN_PRESETS {
            return batch;
        }
        for track in project.tracks.iter().take(MAX_CANDIDATES) {
            if batch.is_full() {
                break;
            }
            if let Some(name) = track.preset.as_deref()
                && let Some(preset) = project.presets.iter().find(|preset| preset.name == name)
                && preset.extends.is_none()
            {
                batch.consider(track, preset);
            }
        }
        batch
    }
}

fn preset_bytes(preset: &PresetDef, limit: usize) -> Option<usize> {
    let fields = [
        Some(preset.name.as_str()),
        preset.source.as_deref(),
        preset.plugin.as_deref(),
        preset.patch.as_deref(),
        preset.file.as_deref(),
        preset.extends.as_deref(),
        preset.state.as_deref(),
    ];
    let mut remaining = limit.checked_sub(size_of::<PresetDef>())?;
    for field in fields.into_iter().flatten() {
        remaining = remaining.checked_sub(field.len())?;
    }
    remaining = remaining.checked_sub(preset.effects.len().checked_mul(size_of::<Effect>())?)?;
    remaining = parameter_budget(&preset.params, remaining)?;
    for effect in &preset.effects {
        for field in [&effect.label, &effect.sidechain_source]
            .into_iter()
            .flatten()
        {
            remaining = remaining.checked_sub(field.len())?;
        }
        if let EffectType::Plugin(id) = &effect.effect_type {
            remaining = remaining.checked_sub(id.len())?;
        }
        remaining = parameter_budget(&effect.params, remaining)?;
    }
    Some(limit - remaining)
}

fn parameter_budget(params: &[(String, ParamValue)], mut remaining: usize) -> Option<usize> {
    remaining = remaining.checked_sub(
        params
            .len()
            .checked_mul(size_of::<(String, ParamValue)>())?,
    )?;
    for (key, value) in params {
        remaining = remaining.checked_sub(key.len())?;
        match value {
            ParamValue::String(text) => remaining = remaining.checked_sub(text.len())?,
            ParamValue::Array(values) => {
                remaining = remaining.checked_sub(values.len().checked_mul(size_of::<f64>())?)?;
            }
            _ => {}
        }
    }
    Some(remaining)
}

#[derive(Default)]
pub(super) struct Worker {
    runtime: Option<tauri::async_runtime::RuntimeHandle>,
    queue: Arc<Mutex<Queue>>,
}

#[derive(Default)]
struct Queue {
    pending: VecDeque<PresetDef>,
    running: bool,
}

impl Worker {
    pub(super) fn enable(&mut self, runtime: tauri::async_runtime::RuntimeHandle) {
        self.runtime = Some(runtime);
    }

    pub(super) fn enabled(&self) -> bool {
        self.runtime.is_some()
    }

    pub(super) fn submit(&self, batch: Batch) {
        let Some(runtime) = self.runtime.as_ref().filter(|_| batch.replace) else {
            return;
        };
        let mut queue = self.queue.lock().unwrap_or_else(|error| error.into_inner());
        // The latest relevant edit supersedes queued work. A claimed probe
        // can finish and populate the content-keyed cache.
        queue.pending = batch.jobs;
        if queue.running || queue.pending.is_empty() {
            return;
        }
        queue.running = true;
        let queue = Arc::clone(&self.queue);
        runtime.spawn(run(queue));
    }

    pub(super) fn retire(&self) {
        if !self.enabled() {
            return;
        }
        self.queue
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .pending
            .clear();
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.retire();
    }
}

async fn run(queue: Arc<Mutex<Queue>>) {
    loop {
        {
            let mut queue = queue.lock().unwrap_or_else(|error| error.into_inner());
            if queue.pending.is_empty() {
                queue.running = false;
                return;
            }
        }
        // Keyboard requests waiting on the semaphore get its next slot.
        let Ok(permit) = CALIBRATION_WORKER.try_acquire() else {
            tokio::time::sleep(Duration::from_millis(25)).await;
            continue;
        };
        let queue = Arc::clone(&queue);
        let _ = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let preset = queue
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .pending
                .pop_front();
            if let Some(preset) = preset
                && pending_native_trim_key(&preset).is_some()
            {
                trim_db(&preset);
            }
        })
        .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCORE: &str = r#"@project "Idle trim"
@preset base
  source: builtin
  plugin: "builtin.open_synth"
  params: {output.gain: 0.019534}
@preset child
  extends: base
  params: {output.gain: 0.021839}
@preset hosted
  source: clap
  plugin: "test.plugin"
@track "Native" | preset: base, instrument: synth/lead_saw
  @phrase note [1:1 - 2:1]
    C4 q
@track "Inherited" | preset: child, instrument: synth/lead_saw
  @phrase note [1:1 - 2:1]
    C4 q
@track "Hosted" | preset: hosted, instrument: synth/lead_saw
  @phrase note [1:1 - 2:1]
    C4 q
"#;

    #[test]
    fn mixed_open_queues_only_flat_native_presets() {
        let project = oc_dsl::parse(SCORE).unwrap();
        let batch = Batch::opened(&project);
        assert_eq!(batch.jobs.len(), 1);
        assert_eq!(batch.jobs[0], project.presets[0]);
    }

    #[test]
    fn batch_deduplicates_and_bounds_jobs_and_clone_bytes() {
        let project = oc_dsl::parse(SCORE).unwrap();
        let track = &project.tracks[0];
        let mut preset = project.presets[0].clone();
        let mut batch = Batch::default();

        batch.consider(track, &preset);
        preset.name = "same sound".into();
        batch.consider(track, &preset);
        assert_eq!(batch.jobs.len(), 1);

        preset.params.push((
            "lfo.shape_x".into(),
            ParamValue::Array(vec![0.5; MAX_BYTES / size_of::<f64>()]),
        ));
        batch.consider(track, &preset);
        assert_eq!(batch.jobs.len(), 1);
        preset.params.pop();

        for index in 1..=MAX_JOBS {
            preset.params[0].1 = ParamValue::Number(index as f64 / 17.0);
            batch.consider(track, &preset);
        }
        assert_eq!(batch.jobs.len(), MAX_JOBS);
        assert!(batch.bytes <= MAX_BYTES);
    }

    #[test]
    fn duplicate_candidates_spend_the_same_inspection_budget() {
        let project = oc_dsl::parse(SCORE).unwrap();
        let mut batch = Batch::default();
        for _ in 0..MAX_CANDIDATES {
            batch.consider(&project.tracks[0], &project.presets[0]);
        }
        let mut next = project.presets[0].clone();
        next.params[0].1 = ParamValue::Number(0.040512);
        batch.consider(&project.tracks[0], &next);
        assert_eq!(batch.inspected, MAX_CANDIDATES);
        assert!(batch.jobs.len() <= 1);
    }

    #[test]
    fn batch_skips_asset_hosted_and_pinned_candidates() {
        let project = oc_dsl::parse(SCORE).unwrap();
        let mut track = project.tracks[0].clone();
        let mut preset = project.presets[0].clone();
        let mut batch = Batch::default();
        batch.consider(&track, &project.presets[2]);

        preset.state = Some("patch.state".into());
        batch.consider(&track, &preset);
        preset.state = None;
        preset.params.push((
            "wavetable.file".into(),
            ParamValue::String("waves.wav".into()),
        ));
        batch.consider(&track, &preset);
        preset.params.pop();
        track.engine_params = Some(vec![(TRIM_PARAM.into(), ParamValue::Number(0.0))]);
        batch.consider(&track, &preset);

        assert!(batch.jobs.is_empty());
    }

    #[test]
    fn idle_worker_replaces_and_retires_pending_batches() {
        let project = oc_dsl::parse(SCORE).unwrap();
        let mut stale = project.presets[0].clone();
        stale.params[0].1 = ParamValue::Number(0.0373947);
        let mut latest = stale.clone();
        latest.params[0].1 = ParamValue::Number(0.039586);
        let make_batch = |preset| {
            let mut batch = Batch::default();
            batch.consider(&project.tracks[0], preset);
            batch
        };
        let mut worker = Worker::default();
        worker.submit(make_batch(&stale));
        assert!(worker.queue.lock().unwrap().pending.is_empty());

        worker.enable(tauri::async_runtime::handle());
        let queue = Arc::clone(&worker.queue);
        // Model a busy worker so submission leaves jobs waiting for a claim.
        queue.lock().unwrap().running = true;
        worker.submit(make_batch(&stale));
        worker.submit(Batch::default());
        assert_eq!(queue.lock().unwrap().pending[0], stale);
        worker.submit(make_batch(&latest));
        assert_eq!(queue.lock().unwrap().pending.len(), 1);
        assert_eq!(queue.lock().unwrap().pending[0], latest);
        let mut invalidated = Batch::default();
        invalidated.invalidate();
        worker.submit(invalidated);
        assert!(queue.lock().unwrap().pending.is_empty());
        worker.submit(make_batch(&latest));
        worker.retire();
        assert!(queue.lock().unwrap().pending.is_empty());
        worker.submit(make_batch(&latest));
        drop(worker);
        assert!(queue.lock().unwrap().pending.is_empty());
    }
}

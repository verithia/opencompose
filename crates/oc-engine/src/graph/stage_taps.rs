//! Offline observations at a real processor boundary, before fader or fan-out.

use oc_dsl::ast::Project;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum StageTap {
    /// A physical track's output before fader, pan and routing.
    TrackPreFader(usize),
    /// Bus input or the output of the first `effects` authored insert slots.
    Bus { name: String, effects: usize },
}

impl StageTap {
    pub(crate) fn validate(&self, project: &Project) -> Result<(), String> {
        let supported = match self {
            Self::TrackPreFader(index) => project.tracks.get(*index).is_some(),
            Self::Bus { name, effects } => project
                .buses
                .iter()
                .any(|bus| bus.name == *name && *effects <= bus.effects.len()),
        };
        supported
            .then_some(())
            .ok_or_else(|| "The graph has no such source or insert stage".into())
    }
}

/// An offline-only destination sized to the requested window. The graph may
/// process a longer prefix for device history and PDC.
#[derive(Clone)]
pub struct StageCapture {
    pub(crate) tap: StageTap,
    pub(crate) trim_frames: u32,
    start_frame: u64,
    covered_frames: usize,
    output_frames: usize,
    pub(crate) samples: Vec<f32>,
}

impl StageCapture {
    pub(crate) fn new(
        tap: StageTap,
        trim_frames: u32,
        start_frame: u64,
        covered_frames: usize,
        output_frames: usize,
    ) -> Self {
        Self {
            tap,
            trim_frames,
            start_frame,
            covered_frames,
            output_frames,
            samples: Vec::new(),
        }
    }

    pub(crate) fn record(&mut self, input: &[f32]) {
        let covered = self.covered_frames * 2;
        if let Some(input) = usize::try_from(self.start_frame)
            .ok()
            .and_then(|start| start.checked_mul(2))
            .and_then(|start| input.get(start..))
            .and_then(|input| input.get(..covered))
        {
            self.samples.resize(self.output_frames * 2, 0.0);
            self.samples[..covered].copy_from_slice(input);
        }
    }
}

//! Portable OpenSynth patch documents with embedded state and sibling sample files.
//! Use the checked import and export methods at trust boundaries.
use std::path::{Component, Path, PathBuf};

use super::SynthPatch;
use oc_audio::bounded_file::{BoundedRegularFile, FileStamp, ReadError};
use serde::{Deserialize, Serialize};

const MAX_BYTES: usize = 32 * 1024 * 1024;
/// The byte limit for each field of patch metadata.
pub const MAX_METADATA_BYTES: usize = 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
/// Portable patch document with metadata and sample paths.
pub struct PatchDocument {
    pub version: u32,
    pub name: String,
    pub author: String,
    pub category: String,
    pub use_policy: String,
    /// Full state, never overrides against mutable defaults. Wavetable samples are embedded.
    pub patch: SynthPatch,
}

/// The actual portable state read by the importer, when it is self-contained.
pub struct LoadedPatchState {
    pub requested: PathBuf,
    pub canonical: PathBuf,
    pub stamp: FileStamp,
}

fn check_portable_sample_name(path: &Path) -> Result<(), String> {
    let valid = path
        .to_str()
        .is_some_and(|name| !name.contains(['/', '\\', ':', '\0']))
        && matches!(path.components().next(), Some(Component::Normal(_)));
    if !valid {
        return Err(format!(
            "Portable patch samples must be sibling filenames: {}",
            path.display()
        ));
    }
    Ok(())
}

impl PatchDocument {
    /// Compile a self-contained numeric voice into editable OCP physical parameters.
    pub fn to_ocp_params(&self) -> Result<Vec<(String, oc_dsl::ast::ParamValue)>, String> {
        self.validate()?;
        self.patch.numeric_params(true)
    }
}

impl SynthPatch {
    /// Compile the state that can be represented by numeric OCP controls alone.
    pub fn to_ocp_params(&self) -> Result<Vec<(String, oc_dsl::ast::ParamValue)>, String> {
        self.validate_state()?;
        self.numeric_params(true)
    }

    /// Numeric export for a project preset that keeps its source file.
    /// The loader restores asset-backed state before applying these controls.
    pub fn to_project_params(&self) -> Result<Vec<(String, oc_dsl::ast::ParamValue)>, String> {
        self.validate_state()?;
        self.numeric_params(false)
    }

    /// Check in-memory voice settings independently of a document or asset layout.
    pub fn validate_state(&self) -> Result<(), String> {
        if let Some(settings) = self.arpeggiator {
            settings.validate().map_err(str::to_string)?;
        }
        validate_signal_patch(self)
    }

    fn numeric_params(
        &self,
        require_packaging: bool,
    ) -> Result<Vec<(String, oc_dsl::ast::ParamValue)>, String> {
        let p = self;
        if require_packaging {
            if p.arpeggiator.is_some() {
                return Err(
                    "arpeggiator requires a native state document, not numeric export".into(),
                );
            }
            if [
                &p.custom_wavetable,
                &p.oscillator_b_wavetable,
                &p.oscillator_c_wavetable,
            ]
            .into_iter()
            .any(Option::is_some)
            {
                return Err(
                    "custom wavetable requires project asset packaging before OCP compilation"
                        .into(),
                );
            }
            if p.sampler.is_some()
                || p.noise_sample.is_some()
                || p.granular.iter().any(Option::is_some)
                || p.spectral.iter().any(Option::is_some)
            {
                return Err(
                    "sample sources require a native state document, not numeric export".into(),
                );
            }
            if p.fx_mod_routes
                .iter()
                .any(|route| route.auxiliary.is_some())
            {
                return Err("FX auxiliary modulation requires a native state document".into());
            }
            if p.fx_mod_routes
                .iter()
                .any(|route| route.input_curve.is_some())
            {
                return Err("FX modulation input curves require a native state document".into());
            }
            if p.note_ratio_pitch.iter().any(Option::is_some) {
                return Err("note-source ratio pitch requires a native state document".into());
            }
            if p.lfo_rate_states.iter().any(Option::is_some) {
                return Err("LFO rate state requires a native state document".into());
            }
            if p.lfo_path_y.iter().any(Option::is_some) {
                return Err("LFO path Y requires a native state document".into());
            }
            if p.mod_routes
                .iter()
                .any(|route| route.input_curves.iter().any(Option::is_some))
            {
                return Err("modulation input curves require a native state document".into());
            }
            if p.master_full_scale != 1.0 || p.wide_filter_headroom.contains(&true) {
                return Err("source gain settings require a native state document".into());
            }
            if p.squared_sustain_controls {
                return Err("squared sustain controls require a native state document".into());
            }
            if p.envelope_stage_curves.iter().any(Option::is_some) {
                return Err("independent envelope stages require a native state document".into());
            }
            if p.source_filter_routes.is_some() || p.voice_fx_routing.is_some() {
                return Err("per-source signal routes require a native state document".into());
            }
            if p.fx.iter().any(|effect| {
                effect.filter_slope.is_some()
                    || effect.filter_peak_response.is_some()
                    || effect.filter_cutoff != super::fx::RackFilterCutoff::Native
            }) {
                return Err(
                    "FX filter slopes and cutoff sweeps require a native state document".into(),
                );
            }
            if p.fx.iter().any(|effect| effect.impulse.is_some()) {
                return Err("convolution impulses require a native state document".into());
            }
        }
        let mut values = Vec::new();
        macro_rules! push { ($($key:literal => $field:ident),+ $(,)?) => { $(
            values.push(($key.to_string(), oc_dsl::ast::ParamValue::Number(p.$field as f64)));
        )+ }; }
        push!(
            "osc.a.level" => oscillator_a_level,
            "osc.a.pulse_width" => oscillator_a_pulse_width, "osc.a.wavetable_position" => oscillator_a_wavetable_position,
            "osc.a.warp_amount" => oscillator_a_warp_amount,
            "osc.a.warp_var" => oscillator_a_warp_var,
            "osc.a.warp2_amount" => oscillator_a_warp2_amount,
            "osc.a.warp2_var" => oscillator_a_warp2_var,
            "osc.a.pan" => oscillator_a_pan, "osc.a.semitones" => oscillator_a_semitones,
            "osc.b.level" => oscillator_b_level,
            "osc.b.semitones" => oscillator_b_semitones, "osc.b.pulse_width" => oscillator_b_pulse_width,
            "osc.b.wavetable_position" => oscillator_b_wavetable_position,
            "osc.b.warp_amount" => oscillator_b_warp_amount,
            "osc.b.warp_var" => oscillator_b_warp_var,
            "osc.b.warp2_amount" => oscillator_b_warp2_amount,
            "osc.b.warp2_var" => oscillator_b_warp2_var,
            "osc.b.pan" => oscillator_b_pan,
            "osc.a.unison" => unison_voices,
            "osc.a.detune" => detune_cents,
            "osc.a.width" => stereo_width,
            "osc.b.unison" => oscillator_b_unison, "osc.b.detune" => oscillator_b_detune_cents,
            "osc.b.width" => oscillator_b_stereo_width,
            "osc.c.level" => oscillator_c_level,
            "osc.c.semitones" => oscillator_c_semitones,
            "osc.c.pulse_width" => oscillator_c_pulse_width,
            "osc.c.wavetable_position" => oscillator_c_wavetable_position,
            "osc.c.warp_amount" => oscillator_c_warp_amount,
            "osc.c.warp_var" => oscillator_c_warp_var,
            "osc.c.warp2_amount" => oscillator_c_warp2_amount,
            "osc.c.warp2_var" => oscillator_c_warp2_var,
            "osc.c.pan" => oscillator_c_pan,
            "osc.c.unison" => oscillator_c_unison, "osc.c.detune" => oscillator_c_detune_cents,
            "osc.c.width" => oscillator_c_stereo_width,
            "ring.level" => ring_mod_level,
            "sub.level" => sub_level, "sub.semitones" => sub_semitones,
            "noise.level" => noise_level, "noise.pan" => noise_pan, "noise.color" => noise_color, "output.gain" => gain, "voice.amp" => voice_amp,
            "velocity.to_amp" => velocity_to_amp,
            "amp.attack" => attack, "amp.hold" => amp_hold, "amp.decay" => decay, "amp.sustain" => sustain,
            "amp.release" => release, "amp.damping" => amp_damping,
            "unison.detune" => detune_cents,
            "unison.voices" => unison_voices, "unison.width" => stereo_width,
            "filter.cutoff" => filter_cutoff, "filter.resonance" => filter_resonance,
            "filter.drive" => filter_drive, "filter.variation" => filter_variation,
            "filter.level_out" => filter_output_level,
            "filter.wet" => filter_wet,
            "filter2.cutoff" => filter2_cutoff, "filter2.resonance" => filter2_resonance,
            "filter2.drive" => filter2_drive, "filter2.variation" => filter2_variation,
            "filter2.level_out" => filter2_output_level,
            "filter2.wet" => filter2_wet,
            "filter.keytrack" => filter_keytrack,
            "filter.keytrack.origin" => filter_keytrack_origin,
            "filter.env.amount" => filter_envelope_amount,
            "filter_env.attack" => filter_attack, "filter_env.hold" => filter_hold, "filter_env.decay" => filter_decay,
            "filter_env.sustain" => filter_sustain, "filter_env.release" => filter_release,
            "env3.attack" => env3_attack, "env3.hold" => env3_hold, "env3.decay" => env3_decay,
            "env3.sustain" => env3_sustain, "env3.release" => env3_release,
            "env4.attack" => env4_attack, "env4.hold" => env4_hold, "env4.decay" => env4_decay,
            "env4.sustain" => env4_sustain, "env4.release" => env4_release,
            "lfo.rate" => lfo_rate,
            "lfo.pitch" => lfo_pitch_cents,
            "lfo.division" => lfo_division, "step.rate" => step_rate,
            "step.division" => step_division, "step.smoothing" => step_smoothing,
            "voice.polyphony" => polyphony, "voice.glide" => glide_time,
            "quality.oversampling" => oscillator_quality, "osc.start_phase" => oscillator_start_phase,
            "sub.initial_phase" => sub_initial_phase,
            "sub.fine_cents" => sub_fine_cents, "sub.pan" => sub_pan,
            "osc.random_phase" => oscillator_random_phase, "tuning.reference_hz" => tuning_reference_hz,
            "tuning.transpose" => tuning_transpose, "tuning.fine" => tuning_fine_cents
        );
        for (name, value) in [
            ("osc.a.waveform", p.oscillator_a_waveform as u8),
            ("osc.a.warp_mode", p.oscillator_a_warp_mode as u8),
            ("osc.a.warp2_mode", p.oscillator_a_warp2_mode as u8),
            ("osc.b.waveform", p.oscillator_b_waveform as u8),
            ("osc.b.warp_mode", p.oscillator_b_warp_mode as u8),
            ("osc.b.warp2_mode", p.oscillator_b_warp2_mode as u8),
            ("osc.c.waveform", p.oscillator_c_waveform as u8),
            ("sub.waveform", p.sub_waveform as u8),
            ("osc.c.warp_mode", p.oscillator_c_warp_mode as u8),
            ("osc.c.warp2_mode", p.oscillator_c_warp2_mode as u8),
            ("filter.mode", p.filter_mode as u8),
            ("filter.model", p.filter_model as u8),
            ("filter2.mode", p.filter2_mode as u8),
            ("filter2.model", p.filter2_model as u8),
            ("filter.routing", p.filter_routing as u8),
        ] {
            values.push((name.into(), oc_dsl::ast::ParamValue::Number(value as f64)));
        }
        for (name, value) in [
            ("lfo.retrigger", p.lfo_retrigger),
            ("lfo.sync", p.lfo_sync),
            ("step.sync", p.step_sync),
            ("voice.mono", p.monophonic),
            ("voice.legato", p.legato),
            ("sub.contiguous_phase", p.sub_contiguous_phase),
            ("filter2.enabled", p.filter2_enabled),
        ] {
            values.push((
                name.into(),
                oc_dsl::ast::ParamValue::Number(u8::from(value) as f64),
            ));
        }
        for (i, value) in p.extra_macros.iter().enumerate() {
            values.push((
                format!("macro.{}", i + 5),
                oc_dsl::ast::ParamValue::Number(*value),
            ));
        }
        for (prefix, array) in [("macro", &p.macros[..]), ("step", &p.step_values[..])] {
            for (i, value) in array.iter().enumerate() {
                values.push((
                    format!("{prefix}.{}", i + 1),
                    oc_dsl::ast::ParamValue::Number(*value),
                ));
            }
        }
        push_lfo_shape(
            &mut values,
            "lfo",
            p.lfo_shape_type,
            &p.lfo_shape,
            p.lfo_phase,
            p.lfo_rate_x10,
            p.lfo_sync_div,
            p.lfo_smooth,
            p.lfo_rise,
            p.lfo_delay,
        );
        for (oscillator, track) in ["a", "b", "c"].into_iter().zip(p.oscillator_pitch_track) {
            values.push((
                format!("osc.{oscillator}.pitch_track"),
                oc_dsl::ast::ParamValue::Number(f64::from(u8::from(track))),
            ));
        }
        if let Some(keytrack) = p.filter2_keytrack {
            values.push((
                "filter2.keytrack".into(),
                oc_dsl::ast::ParamValue::Number(keytrack),
            ));
        }
        if let Some(zones) = p.oscillator_velocity_zones {
            for (oscillator, zone) in ["a", "b", "c"].into_iter().zip(zones) {
                for (bound, value) in [("min", zone.min), ("max", zone.max)] {
                    values.push((
                        format!("osc.{oscillator}.velocity_{bound}"),
                        oc_dsl::ast::ParamValue::Number(f64::from(value)),
                    ));
                }
            }
        }
        if let Some(zones) = p.oscillator_key_zones {
            for (prefix, zone) in ["osc.a", "osc.b", "osc.c", "noise", "sub"]
                .into_iter()
                .zip(zones)
            {
                for (bound, value) in [("min", zone.min), ("max", zone.max)] {
                    values.push((
                        format!("{prefix}.key_{bound}"),
                        oc_dsl::ast::ParamValue::Number(f64::from(value)),
                    ));
                }
            }
        }
        for (index, lfo) in p.extra_lfos.iter().enumerate() {
            let prefix = format!("lfo{}", index + 2);
            values.push((
                format!("{prefix}.rate"),
                oc_dsl::ast::ParamValue::Number(lfo.rate),
            ));
            values.push((
                format!("{prefix}.division"),
                oc_dsl::ast::ParamValue::Number(lfo.division as f64),
            ));
            for (field, value) in [("sync", lfo.sync), ("retrigger", lfo.retrigger)] {
                values.push((
                    format!("{prefix}.{field}"),
                    oc_dsl::ast::ParamValue::Number(u8::from(value) as f64),
                ));
            }
            push_lfo_shape(
                &mut values,
                &prefix,
                lfo.shape_type,
                &lfo.shape,
                lfo.phase,
                lfo.rate_x10,
                lfo.sync_div,
                lfo.smooth,
                lfo.rise,
                lfo.delay,
            );
        }
        // Always export the complete 64-slot matrix so consumers can address
        // every slot even when a patch only materialized the legacy 16.
        for index in 0..super::MAX_MOD_ROUTES {
            let route = p.mod_routes.get(index).copied().unwrap_or_default();
            let destination = super::mod_destination_value(route.destination);
            let source_backed = route.destination.is_source_backed();
            if destination.is_none() && (route.amount != 0.0 || source_backed) {
                if require_packaging {
                    return Err(format!(
                        "mod route {} destination has no numeric id",
                        index + 1
                    ));
                }
                if !source_backed {
                    // The source file rebuilds this route.
                    continue;
                }
            }
            for (field, value) in [
                ("source", f64::from(super::mod_source_value(route.source))),
                ("destination", destination.unwrap_or_default() as f64),
                ("amount", route.amount),
                ("bipolar", f64::from(u8::from(route.bipolar))),
                (
                    "aux",
                    route.auxiliary.map_or(0.0, |source| {
                        f64::from(super::mod_source_value(source)) + 1.0
                    }),
                ),
                ("aux_invert", f64::from(u8::from(route.auxiliary_inverted))),
                ("curve", route.curve),
                ("slew_up", route.slew_up),
                ("slew_down", route.slew_down),
                ("pitch_range", route.pitch_range),
            ] {
                // Source-backed destinations stay in their numbered rows.
                // Retain the edited controls without inventing a numeric destination.
                if field == "destination" && source_backed {
                    continue;
                }
                values.push((
                    format!("mod.{}.{field}", index + 1),
                    oc_dsl::ast::ParamValue::Number(value),
                ));
            }
        }
        // The FX rack is part of the portable state. Export it as the same
        // `fx.N.*` keys the project preset ABI uses so a document round-trip
        // through numeric OCP parameters keeps the chain.
        for (i, fx) in p.fx.iter().enumerate() {
            let prefix = format!("fx.{}", i + 1);
            values.push((
                format!("{prefix}.type"),
                oc_dsl::ast::ParamValue::Number(fx.fx_type.index() as f64),
            ));
            values.push((
                format!("{prefix}.enabled"),
                oc_dsl::ast::ParamValue::Number(u8::from(fx.enabled) as f64),
            ));
            for (name, value) in &fx.params {
                values.push((
                    format!("{prefix}.{name}"),
                    oc_dsl::ast::ParamValue::Number(*value),
                ));
            }
        }
        // FX-parameter modulation is part of the portable state too. `fxmod.N`
        // is 1-based like `mod.N`; `fx_index` stays zero-based into the rack.
        for (index, route) in p.fx_mod_routes.iter().enumerate() {
            let prefix = format!("fxmod.{}", index + 1);
            for (field, value) in [
                ("source", route.source as u8 as f64),
                ("fx_index", route.fx_index as f64),
                ("parameter", route.parameter as u8 as f64),
                ("amount", route.amount),
                ("bipolar", u8::from(route.bipolar) as f64),
            ] {
                values.push((
                    format!("{prefix}.{field}"),
                    oc_dsl::ast::ParamValue::Number(value),
                ));
            }
        }
        // Source-backed projects restore independent stages from the source.
        // Applying a shared control would replace those curves.
        for ((name, amount), stages) in [
            ("amp.curve", p.amp_curve),
            ("filter_env.curve", p.filter_curve),
            ("env3.curve", p.env3_curve),
            ("env4.curve", p.env4_curve),
        ]
        .into_iter()
        .zip(p.envelope_stage_curves)
        {
            if stages.is_none() {
                values.push((name.to_string(), oc_dsl::ast::ParamValue::Number(amount)));
            }
        }
        Ok(values)
    }
}

impl PatchDocument {
    /// Portable documents store their sample files beside the document.
    pub const PORTABLE_VERSION: u32 = 2;

    /// Sample paths referenced by the patch.
    pub fn sample_paths(&self) -> impl Iterator<Item = &Path> {
        let patch = &self.patch;
        patch
            .sampler
            .iter()
            .flat_map(|sampler| sampler.regions.iter().map(|region| &region.sample))
            .chain(
                patch
                    .granular
                    .iter()
                    .flatten()
                    .map(|source| &source.sample)
                    .chain(patch.spectral.iter().flatten().map(|source| &source.sample))
                    // Unassigned oscillator sources have no file to package.
                    .filter(|path| !path.as_os_str().is_empty()),
            )
            .chain(patch.noise_sample.iter().map(|settings| &settings.sample))
            .map(PathBuf::as_path)
    }

    /// Mutable sample paths for relocation.
    pub fn sample_paths_mut(&mut self) -> impl Iterator<Item = &mut PathBuf> {
        let patch = &mut self.patch;
        patch
            .sampler
            .iter_mut()
            .flat_map(|sampler| sampler.regions.iter_mut().map(|region| &mut region.sample))
            .chain(
                patch
                    .granular
                    .iter_mut()
                    .flatten()
                    .map(|source| &mut source.sample)
                    .filter(|path| !path.as_os_str().is_empty()),
            )
            .chain(
                patch
                    .spectral
                    .iter_mut()
                    .flatten()
                    .map(|source| &mut source.sample)
                    .filter(|path| !path.as_os_str().is_empty()),
            )
            .chain(
                patch
                    .noise_sample
                    .iter_mut()
                    .map(|settings| &mut settings.sample),
            )
    }

    /// Read a portable patch file and resolve its samples beside that file.
    pub fn read_at(document_path: &Path) -> Result<SynthPatch, String> {
        Self::read_at_impl(document_path, None)
    }

    /// Return file identity only when the bytes come from a stable handle and
    /// the document requires no separate sample reads.
    pub fn read_at_with_evidence(
        document_path: &Path,
        observed: &mut Option<LoadedPatchState>,
    ) -> Result<SynthPatch, String> {
        Self::read_at_impl(document_path, Some(observed))
    }

    fn read_at_impl(
        document_path: &Path,
        observed: Option<&mut Option<LoadedPatchState>>,
    ) -> Result<SynthPatch, String> {
        let read_error = |error: String| {
            format!(
                "could not read patch '{}': {error}",
                document_path.display()
            )
        };
        let input = BoundedRegularFile::open(document_path, MAX_BYTES).map_err(read_error)?;
        let possible_state = observed.as_ref().and_then(|_| {
            Some((
                document_path.canonicalize().ok()?,
                FileStamp::read(input.handle()).ok()?,
            ))
        });
        let (bytes, file) = input.read_with_handle().map_err(|error| {
            let (ReadError::Io(_, message) | ReadError::Invalid(message)) = error;
            read_error(message)
        })?;
        let document = Self::decode_json(&bytes)?;
        let observed_state = possible_state
            .filter(|(_, stamp)| {
                FileStamp::read(&file).ok().as_ref() == Some(stamp)
                    && document.sample_paths().next().is_none()
            })
            .map(|(canonical, stamp)| LoadedPatchState {
                requested: document_path.to_owned(),
                canonical,
                stamp,
            });
        let patch = document.into_patch_at(document_path)?;
        if let Some(observed) = observed {
            *observed = observed_state;
        }
        Ok(patch)
    }

    /// Validate the document and resolve file-relative sample names into runtime paths.
    pub fn into_patch_at(mut self, document_path: &Path) -> Result<SynthPatch, String> {
        self.validate()?;
        let absolute = std::path::absolute(document_path).map_err(|error| {
            format!(
                "could not resolve patch '{}': {error}",
                document_path.display()
            )
        })?;
        let parent = absolute.parent().ok_or("Patch document has no directory")?;
        for sample in self.sample_paths_mut() {
            let path = parent.join(&*sample);
            if !std::fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.is_file()) {
                return Err(format!(
                    "Portable patch sample is missing or invalid: {}",
                    path.display()
                ));
            }
            *sample = path;
        }
        Ok(self.patch)
    }

    /// Parse a document within the size limit and sort LFO breakpoints.
    pub fn from_json(bytes: &[u8]) -> Result<Self, String> {
        let document = Self::decode_json(bytes)?;
        document.validate()?;
        Ok(document)
    }

    fn decode_json(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() > MAX_BYTES {
            return Err("preset exceeds 32 MiB".into());
        }
        let mut document: Self = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
        document.patch.normalize_shapes();
        Ok(document)
    }

    /// Validate and serialize the document within the size limit.
    pub fn to_json(&self) -> Result<Vec<u8>, String> {
        self.validate()?;
        let bytes = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        if bytes.len() > MAX_BYTES {
            return Err("preset exceeds 32 MiB".into());
        }
        Ok(bytes)
    }

    /// Check arpeggiator settings, version and patch invariants.
    pub fn validate(&self) -> Result<(), String> {
        if self.version != Self::PORTABLE_VERSION {
            return Err("unsupported OpenSynth document version".into());
        }
        for path in self.sample_paths() {
            check_portable_sample_name(path)?;
        }
        for text in [&self.name, &self.author, &self.category, &self.use_policy] {
            if text.trim().is_empty() || text.len() > MAX_METADATA_BYTES {
                return Err("invalid preset metadata".into());
            }
        }
        self.patch.validate_state()
    }
}

// Borrow the patch so metadata-only checks never clone embedded wave tables.
pub(super) fn validate_signal_patch(p: &SynthPatch) -> Result<(), String> {
    if let Some(config) = p.mpe {
        config.validate().map_err(|error| error.to_string())?;
    }
    for source in p.granular.iter().flatten() {
        source.validate()?;
    }
    for source in p.spectral.iter().flatten() {
        if !source.gain.is_finite() || !(0.0..=16.0).contains(&source.gain) {
            return Err("invalid spectral gain: expected finite 0..=16".into());
        }
    }

    macro_rules! range {
            ($lo:expr, $hi:expr; $($field:ident),+ ) => { $(
                if !p.$field.is_finite() || !(($lo)..=($hi)).contains(&p.$field) {
                    return Err(format!("out-of-range {}", stringify!($field)));
                }
            )+ };
        }
    if let Some(routing) = &p.voice_fx_routing {
        if routing
            .sources
            .iter()
            .chain(&routing.filters)
            .any(|route| route.sends.iter().any(|gain| !(0.0..=1.0).contains(gain)))
        {
            return Err("invalid voice effects send gain".into());
        }
        if routing
            .filters
            .iter()
            .all(|route| route.output == super::VoiceOutput::OtherFilter)
        {
            return Err("cyclic voice filter routing".into());
        }
    }
    range!(0.0, 1.0; oscillator_a_level, oscillator_b_level, oscillator_c_level,
            oscillator_a_wavetable_position, oscillator_b_wavetable_position,
            oscillator_c_wavetable_position, oscillator_a_warp_amount,
            oscillator_b_warp_amount, oscillator_c_warp_amount,
            oscillator_a_warp_var, oscillator_b_warp_var, oscillator_c_warp_var,
            oscillator_a_warp2_amount, oscillator_b_warp2_amount, oscillator_c_warp2_amount,
            oscillator_a_warp2_var, oscillator_b_warp2_var, oscillator_c_warp2_var,
            ring_mod_level, sub_level, noise_level, gain, voice_amp,
            sustain, stereo_width, filter_resonance, filter_drive, filter2_resonance,
            filter2_drive, filter_variation, filter2_variation, filter_wet, filter2_wet, filter_keytrack, filter_sustain, step_smoothing,
            oscillator_start_phase, oscillator_random_phase, amp_damping);
    range!(0.05, 0.95; oscillator_a_pulse_width, oscillator_b_pulse_width,
            oscillator_c_pulse_width);
    range!(-24.0, 24.0; tuning_transpose);
    range!(0.0, 10.0; attack, amp_hold, filter_attack, filter_hold);
    range!(0.0, 32.0; decay, filter_decay, env3_decay, env4_decay);
    range!(0.0, 20.0; release, filter_release);
    range!(-1.0, 1.0; amp_curve, filter_curve);
    range!(0.0, 10.0; env3_attack, env3_hold, env4_attack, env4_hold);
    range!(0.0, 20.0; env3_release, env4_release);
    range!(0.0, 1.0; env3_sustain, env4_sustain);
    range!(-1.0, 1.0; env3_curve, env4_curve);
    if let Some(keytrack) = p.filter2_keytrack
        && (!keytrack.is_finite() || !(0.0..=1.0).contains(&keytrack))
    {
        return Err("out-of-range filter2_keytrack".into());
    }
    if let Some(zones) = p.oscillator_key_zones
        && zones.iter().any(|zone| zone.min > 127 || zone.max > 127)
    {
        return Err("out-of-range oscillator key zone".into());
    }
    let curve_range = super::BIPOLAR_MODULATION;
    for stages in p.envelope_stage_curves.iter().flatten() {
        if [stages.attack, stages.decay, stages.release]
            .into_iter()
            .any(|amount| !(curve_range.min..=curve_range.max).contains(&amount))
        {
            return Err("out-of-range independent envelope curve".into());
        }
    }
    range!(0.0, 100.0; detune_cents);
    range!(8.0, 22050.0; filter_cutoff, filter2_cutoff);
    range!(-8.0, 8.0; filter_envelope_amount);
    range!(0.0, 100.0; lfo_rate);
    range!(0.01, 30.0; step_rate);
    range!(0.0, 200.0; lfo_pitch_cents);
    range!(0.0, 360.0; lfo_phase);
    range!(0.0, 1.0; lfo_smooth);
    range!(0.0, 5.0; lfo_rise, lfo_delay);
    range!(-1.0, 1.0; lfo_bend);
    range!(0.0, 4.0; glide_time);
    range!(-48.0, 48.0; oscillator_a_semitones, oscillator_b_semitones, oscillator_c_semitones, sub_semitones);
    range!(1.0, 2.0; master_full_scale);
    range!(0.0, 127.0; filter_keytrack_origin);
    range!(400.0, 480.0; tuning_reference_hz);
    range!(-1.0, 1.0; noise_pan);
    range!(0.0, 1.0; noise_color);
    range!(-100.0, 100.0; tuning_fine_cents);
    if !(1..=7).contains(&p.unison_voices)
        || !(1..=32).contains(&p.polyphony)
        || p.oscillator_quality > 2
        || p.lfo_division > 5
        || p.lfo_sync_div
            .is_some_and(|index| index >= super::LFO_SYNC_DIVISIONS.len())
        || p.step_division > 5
    {
        return Err("invalid discrete control".into());
    }
    if p.lfo_rate_states
        .iter()
        .flatten()
        .any(|state| !state.is_valid())
    {
        return Err("invalid LFO sync grid position".into());
    }
    for (values, lo) in [(&p.macros[..], 0.0), (&p.step_values[..], -1.0)] {
        if values
            .iter()
            .any(|v| !v.is_finite() || !(lo..=1.0).contains(v))
        {
            return Err("invalid macro/step value".into());
        }
    }
    if p.extra_lfos.iter().any(|lfo| {
        !lfo.rate.is_finite()
            || !(0.0..=100.0).contains(&lfo.rate)
            || lfo.division > 5
            || lfo
                .sync_div
                .is_some_and(|index| index >= super::LFO_SYNC_DIVISIONS.len())
            || !(0.0..=360.0).contains(&lfo.phase)
            || !(0.0..=1.0).contains(&lfo.smooth)
            || !(0.0..=5.0).contains(&lfo.rise)
            || !(0.0..=5.0).contains(&lfo.delay)
            || !(-1.0..=1.0).contains(&lfo.bend)
    }) {
        return Err("invalid extra LFO settings".into());
    }
    if p.lfo_point_assignments
        .iter()
        .enumerate()
        .any(|(bus, assignment)| {
            assignment.is_some() && p.lfo_point_assignment(bus as u8).is_none()
        })
    {
        return Err("invalid LFO point assignment".into());
    }
    if p.mod_routes.iter().any(|route| {
        matches!(route.destination, super::ModDestination::LfoPointBus(bus)
            if p.lfo_point_assignment(bus).is_none())
    }) {
        return Err("LFO point route needs an assigned bus".into());
    }
    if p.note_ratio_pitch
        .iter()
        .flatten()
        .any(|state| !state.is_valid())
    {
        return Err("invalid note-source ratio pitch".into());
    }
    if p.mod_routes.iter().any(|route| {
        matches!(
            route.destination,
            super::ModDestination::OscillatorHzOffset(slot)
                if p.note_ratio_pitch.get(slot as usize).is_none_or(Option::is_none)
        )
    }) {
        return Err("oscillator Hz offset route needs note-source ratio pitch".into());
    }
    if p.voice_fx_routing.is_none()
        && p.mod_routes
            .iter()
            .any(|route| matches!(route.destination, super::ModDestination::VoiceSend(_)))
    {
        return Err("voice send route needs voice effects routing".into());
    }
    if let Some(settings) = &p.noise_sample {
        settings.validate().map_err(str::to_owned)?;
    }
    if p.mod_routes.len() > super::MAX_MOD_ROUTES {
        return Err("invalid modulation matrix size".into());
    }
    if p.mod_routes.iter().any(|r| {
        !r.amount.is_finite()
            || r.amount.abs() > 1.0
            || !r.curve_in.is_finite()
            || r.curve_in.abs() > 1.0
            || !r.aux_curve.is_finite()
            || r.aux_curve.abs() > 1.0
            || !r.curve_out.is_finite()
            || r.curve_out.abs() > 1.0
            || !r.pitch_step_semitones.is_finite()
            || !(0.0..=96.0).contains(&r.pitch_step_semitones)
    }) {
        return Err("invalid modulation depth".into());
    }
    if p.fx.len() > super::fx::MAX_SYNTH_FX {
        return Err("too many synth effects".into());
    }
    if p.fx.iter().any(|fx| {
        fx.params
            .iter()
            .any(|(name, value)| name.trim().is_empty() || !value.is_finite())
    }) {
        return Err("invalid synth effect parameter".into());
    }
    if p.fx_mod_routes.len() > super::MAX_FX_MOD_ROUTES {
        return Err("invalid FX modulation matrix size".into());
    }
    if p.fx_mod_routes.iter().any(|route| {
        !route.amount.is_finite()
            || route.amount.abs() > 1.0
            || route.fx_index >= super::fx::MAX_SYNTH_FX
            || !route.curve_in.is_finite()
            || route.curve_in.abs() > 1.0
            || !route.aux_curve.is_finite()
            || route.aux_curve.abs() > 1.0
            || !route.curve_out.is_finite()
            || route.curve_out.abs() > 1.0
            || !route.slew_up.is_finite()
            || !(0.0..=super::MAX_ROUTE_SLEW_SECONDS).contains(&route.slew_up)
            || !route.slew_down.is_finite()
            || !(0.0..=super::MAX_ROUTE_SLEW_SECONDS).contains(&route.slew_down)
    }) {
        return Err("invalid FX modulation route".into());
    }
    for table in [
        &p.custom_wavetable,
        &p.oscillator_b_wavetable,
        &p.oscillator_c_wavetable,
    ]
    .into_iter()
    .flatten()
    {
        if table.samples.len() > super::MAX_CUSTOM_WAVETABLE_SAMPLES
            || table.frame_size < 32
            || table.frame_count == 0
            || table.frame_count > 256
            || table.frame_size.checked_mul(table.frame_count) != Some(table.samples.len())
            || table
                .samples
                .iter()
                .any(|v| !v.is_finite() || v.abs() > 1.0)
            || !table.samples.iter().any(|v| v.abs() > f64::EPSILON)
        {
            return Err("invalid embedded wavetable".into());
        }
    }
    Ok(())
}

/// Export a shape as the same array params the DSL preset importer reads.
// Export helper mirrors the patch's LFO field layout.
#[allow(clippy::too_many_arguments)]
fn push_lfo_shape(
    values: &mut Vec<(String, oc_dsl::ast::ParamValue)>,
    prefix: &str,
    shape_type: super::LfoShapeType,
    shape: &super::LfoShape,
    phase: f64,
    rate_x10: bool,
    sync_div: Option<usize>,
    smooth: f64,
    rise: f64,
    delay: f64,
) {
    use oc_dsl::ast::ParamValue;
    let points = shape.points.clamp(2, super::LFO_SHAPE_POINTS);
    values.push((
        format!("{prefix}.shape"),
        ParamValue::Number(shape_type as u8 as f64),
    ));
    values.push((
        format!("{prefix}.shape.points"),
        ParamValue::Number(points as f64),
    ));
    for (field, array) in [
        ("x", &shape.x[..points]),
        ("y", &shape.y[..points]),
        ("curve", &shape.curve[..points]),
    ] {
        values.push((
            format!("{prefix}.shape.{field}"),
            ParamValue::Array(array.iter().map(|value| *value as f64).collect()),
        ));
    }
    for (field, value) in [
        ("phase", phase),
        ("smooth", smooth),
        ("rise", rise),
        ("delay", delay),
    ] {
        values.push((format!("{prefix}.{field}"), ParamValue::Number(value)));
    }
    values.push((
        format!("{prefix}.rate_x10"),
        ParamValue::Number(u8::from(rate_x10) as f64),
    ));
    if let Some(index) = sync_div {
        values.push((
            format!("{prefix}.sync_div"),
            ParamValue::Number(index as f64),
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn document() -> PatchDocument {
        PatchDocument {
            version: PatchDocument::PORTABLE_VERSION,
            name: "test".into(),
            author: "OpenCompose".into(),
            category: "test".into(),
            use_policy: "synthetic diagnostic".into(),
            patch: SynthPatch::default(),
        }
    }

    #[test]
    fn native_mpe_document_rejects_invalid_layouts_at_admission() {
        use crate::synth::{MpeConfig, MpeMemberRange};

        let range = |first, last| Some(MpeMemberRange::new(first, last));
        let cases = [
            (range(2, 16), range(1, 15), "MPE lower and upper zones"),
            (range(2, 9), range(7, 15), "MPE lower and upper zones"),
            (range(1, 16), None, "MPE lower member channels"),
            (None, range(1, 16), "MPE upper member channels"),
        ];
        for (lower, upper, diagnostic) in cases {
            let mut document = document();
            document.patch.mpe = Some(MpeConfig {
                lower,
                upper,
                bend_range: None,
            });
            assert!(document.to_json().unwrap_err().contains(diagnostic));
            let raw = serde_json::to_vec(&document).unwrap();
            assert!(
                PatchDocument::from_json(&raw)
                    .unwrap_err()
                    .contains(diagnostic)
            );
        }
        let mut document = document();
        document.patch.mpe = Some(MpeConfig {
            upper: range(15, 1),
            ..MpeConfig::default()
        });
        let valid = document.to_json().unwrap();
        assert_eq!(
            PatchDocument::from_json(&valid).unwrap().patch.mpe,
            document.patch.mpe
        );
    }

    #[test]
    fn granular_domain_errors_refuse_the_complete_document() {
        let mut document = PatchDocument {
            version: PatchDocument::PORTABLE_VERSION,
            name: "Grain fixture".into(),
            author: "Test".into(),
            category: "Granular".into(),
            use_policy: "Generated test".into(),
            patch: SynthPatch::default(),
        };
        let source = super::super::granular::GranularPatch {
            channel_mode: Default::default(),
            pitch_mode: Default::default(),
            read_mode: Default::default(),
            loop_grains: false,
            envelope: None,
            sample: PathBuf::from("missing.wav"),
            root_note: 60.0,
            density: 20.0,
            grain_length: 0.1,
            position: 0.0,
            loop_start: 0.0,
            loop_end: 0.0,
            ping_pong: false,
            scan_rate: 0.0,
            window: super::super::granular::GrainWindow::Hann,
            window_param: 0.5,
            window_skew: 0.0,
            random_offset: 0.0,
            random_length: 0.0,
            random_pitch: 0.0,
            random_direction: 0.0,
            random_pan: 0.0,
            random_gain: 0.0,
            reverse: false,
            pitch_track: true,
            gain: 1.0,
            seed: 1,
        };
        document.patch.granular[0] = Some(source);
        assert!(document.validate().is_ok());
        let before = document.to_json().unwrap();
        let mut invalid = document.clone();
        invalid.patch.granular[0].as_mut().unwrap().density = -1.0;
        assert!(invalid.to_json().is_err());
        // Deserialization checks the same admission boundary as direct export.
        let text = String::from_utf8(before.clone())
            .unwrap()
            .replace("\"density\": 20.0", "\"density\": -1.0");
        assert!(PatchDocument::from_json(text.as_bytes()).is_err());
        assert_eq!(document.to_json().unwrap(), before);
    }

    #[test]
    fn default_patch_numeric_export_matches_concrete_schema_defaults() {
        let params = SynthPatch::default().to_project_params().unwrap();
        let mut checked = std::collections::HashSet::new();
        for (key, value) in &params {
            let Some(value) = value.as_f64() else {
                continue;
            };
            let expected = oc_device_schema::synth::find_param(key)
                .map(|spec| spec.default)
                .or_else(|| {
                    oc_device_schema::synth::find_family_field(key).map(|(_, field)| field.default)
                });
            let Some(expected) = expected else {
                continue;
            };
            assert_eq!(value, expected, "default of {key}");
            checked.insert(key.as_str());
        }
        for key in [
            "osc.a.level",
            "osc.b.level",
            "osc.c.level",
            "osc.a.waveform",
            "osc.b.waveform",
            "osc.c.waveform",
            "env3.attack",
            "env4.release",
            "lfo.rate",
            "lfo2.rate",
            "lfo10.rate",
            "macro.8",
            "step.16",
        ] {
            assert!(
                checked.contains(key),
                "missing default parity coverage for {key}"
            );
        }
    }

    #[test]
    fn mod_destinations_keep_their_project_ids() {
        let mut d = document();
        for (index, destination) in [
            super::super::ModDestination::WarpAmountA,
            super::super::ModDestination::WavetablePositionB,
            super::super::ModDestination::SourceBendC,
        ]
        .into_iter()
        .enumerate()
        {
            d.patch.mod_routes[index].destination = destination;
            d.patch.mod_routes[index].amount = 0.5;
        }
        let params = d.to_ocp_params().unwrap();
        let mut restored = SynthPatch::default();
        restored.apply_params(Some(&params));
        assert_eq!(
            restored.mod_routes[0].destination,
            super::super::ModDestination::WarpAmountA
        );
        assert_eq!(
            restored.mod_routes[1].destination,
            super::super::ModDestination::WavetablePositionB
        );
        assert_eq!(
            restored.mod_routes[2].destination,
            super::super::ModDestination::SourceBendC
        );
    }

    #[test]
    fn numeric_export_roundtrips_modulation_route_controls() {
        use crate::synth::{ModDestination, ModRoute, ModSource};
        let mut d = document();
        d.patch.mod_routes[0] = ModRoute {
            source: ModSource::NoteRandom2,
            destination: ModDestination::Pitch,
            amount: -0.3,
            bipolar: true,
            auxiliary: Some(ModSource::Constant),
            auxiliary_inverted: true,
            curve: 0.4,
            slew_up: 0.017,
            slew_down: 0.033,
            pitch_range: 7.0,
            ..ModRoute::default()
        };
        let params = d.to_ocp_params().unwrap();
        let mut restored = SynthPatch::default();
        restored.try_apply_params(&params).unwrap();
        assert_eq!(
            serde_json::to_value(d.patch.mod_routes[0]).unwrap(),
            serde_json::to_value(restored.mod_routes[0]).unwrap(),
        );
    }

    #[test]
    fn native_document_retains_state_that_numeric_export_cannot_represent() {
        use crate::synth::{
            LfoShape, ModInputCurve, SourceFilterRoute, SynthFx, SynthFxType, VoiceFxRouting,
            VoiceOutput,
        };
        use std::sync::Arc;

        let mut path = SynthPatch::default();
        path.lfo_path_y[0] = Some(Arc::new(LfoShape::saw()));
        let mut flex = SynthPatch::default();
        flex.mod_routes[0].input_curves[0] = ModInputCurve::from_points(&[[0.0, 1.0], [1.0, 0.0]]);
        let routing = SynthPatch {
            source_filter_routes: Some([SourceFilterRoute::default(); 5]),
            ..SynthPatch::default()
        };
        let mut sends = VoiceFxRouting::default();
        sends.sources[0].sends = [0.0, 0.3];
        sends.filters[0].output = VoiceOutput::Direct;
        let sends = SynthPatch {
            voice_fx_routing: Some(sends),
            ..SynthPatch::default()
        };
        let mut conv = SynthFx::new(SynthFxType::Conv);
        conv.impulse = Some(Arc::new(
            oc_synth_fx::ConvolutionImpulse::new(48_000, vec![0.5, 0.0], vec![0.0, 0.25]).unwrap(),
        ));
        let impulse = SynthPatch {
            fx: vec![conv],
            ..SynthPatch::default()
        };
        for (patch, message) in [
            (path, "LFO path Y"),
            (flex, "modulation input curves"),
            (routing, "per-source signal routes"),
            (sends, "per-source signal routes"),
            (impulse, "convolution impulses"),
        ] {
            let d = PatchDocument {
                patch,
                ..document()
            };
            assert!(d.to_ocp_params().unwrap_err().contains(message));
            assert!(d.patch.to_ocp_params().unwrap_err().contains(message));
            assert!(d.patch.to_project_params().is_ok());
            let before = d.to_json().unwrap();
            assert_eq!(
                PatchDocument::from_json(&before)
                    .unwrap()
                    .to_json()
                    .unwrap(),
                before
            );
        }
    }

    #[test]
    fn project_export_accepts_state_the_source_file_rebuilds() {
        let mut patch = SynthPatch {
            custom_wavetable: Some(super::super::CustomWavetable {
                samples: std::sync::Arc::new((0..64).map(|n| (n as f64 * 0.098).sin()).collect()),
                frame_count: 1,
                frame_size: 64,
                readout: super::super::WavetableReadout::Standard,
                mips: Default::default(),
            }),
            oscillator_a_waveform: super::super::Waveform::Wavetable,
            sampler: Some(crate::sampler::SamplerPatch {
                regions: vec![
                    serde_json::from_value(serde_json::json!({
                        "sample": std::env::temp_dir().join("externally-resolved.wav")
                    }))
                    .unwrap(),
                ],
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(patch.to_ocp_params().is_err());
        let params = patch.to_project_params().expect("project export");
        assert!(params.iter().any(|(key, value)| key == "osc.a.waveform"
            && *value == oc_dsl::ast::ParamValue::Number(4.0)));
        patch.custom_wavetable = None;
        assert!(
            patch
                .to_ocp_params()
                .unwrap_err()
                .contains("sample sources")
        );
        patch.gain = f64::NAN;
        assert!(patch.to_project_params().unwrap_err().contains("gain"));
    }

    #[test]
    fn portable_state_preserves_samples_with_embedded_table() {
        let mut d = document();
        d.patch.custom_wavetable = Some(super::super::CustomWavetable {
            samples: std::sync::Arc::new((0..64).map(|n| (n as f64 * 0.098).sin()).collect()),
            frame_count: 1,
            frame_size: 64,
            readout: super::super::WavetableReadout::Standard,
            mips: Default::default(),
        });
        d.patch.oscillator_a_waveform = super::super::Waveform::Wavetable;
        let restored = PatchDocument::from_json(&d.to_json().unwrap()).unwrap();
        assert_eq!(d.to_json().unwrap(), restored.to_json().unwrap());
        let mut a = super::super::OpenSynth::new(d.patch);
        let mut b = super::super::OpenSynth::new(restored.patch);
        a.note_on(0, 60, 100);
        b.note_on(0, 60, 100);
        for _ in 0..4800 {
            assert_eq!(a.next_stereo(48000), b.next_stereo(48000));
        }
    }
    #[test]
    fn rejects_invalid_and_incomplete_state() {
        let mut d = document();
        d.patch.gain = f64::NAN;
        assert!(d.to_json().is_err());
        let mut v = serde_json::to_value(document()).unwrap();
        v["patch"]["polyphony"] = serde_json::json!(0);
        assert!(PatchDocument::from_json(&serde_json::to_vec(&v).unwrap()).is_err());
        v["patch"]["polyphony"] = serde_json::json!(16);
        v["patch"].as_object_mut().unwrap().remove("gain");
        assert!(PatchDocument::from_json(&serde_json::to_vec(&v).unwrap()).is_err());
    }

    #[test]
    fn independent_envelope_stages_round_trip_in_native_state_and_source_backed_projects() {
        let mut doc = document();
        let curves = super::super::EnvelopeStageCurves {
            attack: 0.0,
            decay: 0.5,
            release: -0.25,
        };
        doc.patch.envelope_stage_curves[1] = Some(curves);
        let decoded = PatchDocument::from_json(&doc.to_json().unwrap()).unwrap();
        assert_eq!(decoded.patch.envelope_stage_curves[1], Some(curves));
        assert!(decoded.to_ocp_params().is_err());
        let params = decoded.patch.to_project_params().unwrap();
        assert!(params.iter().all(|(name, _)| name != "filter_env.curve"));
        assert!(params.iter().any(|(name, _)| name == "amp.curve"));
        let mut reloaded = doc.patch.clone();
        reloaded.try_apply_params(&params).unwrap();
        assert_eq!(reloaded.envelope_stage_curves[1], Some(curves));

        for invalid in [f64::NAN, f64::INFINITY, -1.01] {
            doc.patch.envelope_stage_curves[1].as_mut().unwrap().decay = invalid;
            assert!(doc.to_json().is_err());
        }
    }

    #[test]
    fn runtime_gain_cannot_be_injected_into_a_saved_voice() {
        let mut doc = document();
        doc.patch.loudness_gain = 0.25;
        let bytes = doc.to_json().unwrap();
        let clean = PatchDocument::from_json(&bytes).unwrap();
        assert_eq!(clean.patch.loudness_gain, 1.0);
        let mut wire: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert!(wire["patch"].get("loudness_gain").is_none());
        wire["patch"]["loudness_gain"] = serde_json::json!(3.0);
        assert!(PatchDocument::from_json(&serde_json::to_vec(&wire).unwrap()).is_err());
    }

    #[test]
    fn patch_storage_refuses_nonportable_versions() {
        for version in [1, PatchDocument::PORTABLE_VERSION + 1] {
            let mut document = document();
            document.version = version;
            assert!(
                document
                    .to_json()
                    .unwrap_err()
                    .contains("unsupported OpenSynth document version")
            );
            let raw = serde_json::to_vec(&document).unwrap();
            assert!(
                PatchDocument::from_json(&raw)
                    .unwrap_err()
                    .contains("unsupported OpenSynth document version")
            );
            assert!(
                document
                    .into_patch_at(Path::new("state.json"))
                    .unwrap_err()
                    .contains("unsupported OpenSynth document version")
            );
        }
    }

    #[test]
    fn portable_sample_paths_cannot_escape_the_document_folder() {
        use crate::sampler::SamplerPatch;
        let mut d = document();
        d.patch.sampler = Some(SamplerPatch {
            regions: vec![serde_json::from_value(serde_json::json!({"sample":"kit.wav"})).unwrap()],
            ..Default::default()
        });
        assert!(d.to_json().is_ok());
        for invalid in [
            "",
            "../outside.wav",
            "/tmp/outside.wav",
            "folder\\outside.wav",
            "C:outside.wav",
            "bad\0.wav",
        ] {
            *d.sample_paths_mut().next().unwrap() = invalid.into();
            assert!(d.to_json().is_err(), "{invalid}");
            let raw = serde_json::to_vec(&d).unwrap();
            assert!(PatchDocument::from_json(&raw).is_err(), "{invalid}");
        }
    }

    #[test]
    fn portable_sample_resolution_follows_the_document_and_refuses_missing_files() {
        let dir = oc_test_support::temp_dir("opensynth-patch", "sibling-samples");
        let source = dir.join("original");
        let moved = dir.join("relocated");
        std::fs::create_dir(&source).unwrap();
        let mut d = document();
        d.patch.sampler = Some(crate::sampler::SamplerPatch {
            regions: vec![serde_json::from_value(serde_json::json!({"sample":"kit.wav"})).unwrap()],
            ..Default::default()
        });
        std::fs::write(source.join("state.json"), d.to_json().unwrap()).unwrap();
        let error = PatchDocument::read_at(&source.join("state.json")).unwrap_err();
        assert!(
            error.contains("Portable patch sample is missing or invalid"),
            "{error}"
        );
        std::fs::write(source.join("kit.wav"), []).unwrap();
        std::fs::rename(&source, &moved).unwrap();
        let patch = PatchDocument::read_at(&moved.join("state.json")).unwrap();
        assert_eq!(
            patch.sampler.unwrap().regions[0].sample,
            std::path::absolute(moved.join("kit.wav")).unwrap()
        );
        #[cfg(unix)]
        {
            std::fs::rename(moved.join("kit.wav"), dir.join("outside.wav")).unwrap();
            std::os::unix::fs::symlink(dir.join("outside.wav"), moved.join("kit.wav")).unwrap();
            assert!(PatchDocument::read_at(&moved.join("state.json")).is_err());
        }
    }

    #[test]
    fn rejects_unknown_fields_and_malformed_wavetable() {
        let mut v = serde_json::to_value(document()).unwrap();
        v["unexpected"] = serde_json::json!(true);
        assert!(PatchDocument::from_json(&serde_json::to_vec(&v).unwrap()).is_err());
        v.as_object_mut().unwrap().remove("unexpected");
        for (path, field) in [
            ("/patch", "lfo_waveform"),
            ("/patch/extra_lfos/0", "waveform"),
        ] {
            let settings = v.pointer_mut(path).unwrap().as_object_mut().unwrap();
            settings.insert(field.into(), serde_json::json!("Sine"));
            let error = PatchDocument::from_json(&serde_json::to_vec(&v).unwrap()).unwrap_err();
            assert!(
                error.contains(&format!("unknown field `{field}`")),
                "{error}"
            );
            v.pointer_mut(path)
                .unwrap()
                .as_object_mut()
                .unwrap()
                .remove(field);
        }
        v["patch"]["custom_wavetable"] = serde_json::json!({
            "frame_size":64,"frame_count":2,"samples":vec![0.5; 64]
        });
        assert!(PatchDocument::from_json(&serde_json::to_vec(&v).unwrap()).is_err());
    }

    #[test]
    fn partial_shape_overrides_see_the_same_inactive_values_after_capture() {
        use oc_dsl::ast::ParamValue;
        use std::sync::Arc;

        let mut d = document();
        Arc::make_mut(&mut d.patch.lfo_shape).y[3] = 0.75;
        Arc::make_mut(&mut d.patch.extra_lfos[0].shape).curve[3] = 0.125;
        let mut restored = PatchDocument::from_json(&d.to_json().unwrap()).unwrap();
        let xs = ParamValue::Array(vec![0.0, 0.25, 0.75, 1.0]);
        let overrides = vec![
            ("lfo.shape.x".into(), xs.clone()),
            ("lfo2.shape.x".into(), xs),
        ];
        restored.patch.apply_params(Some(&overrides));
        d.patch.apply_params(Some(&overrides));
        assert_eq!(restored.patch.lfo_shape.points, 4);
        assert_eq!(restored.patch.lfo_shape, d.patch.lfo_shape);
        assert_eq!(
            restored.patch.extra_lfos[0].shape,
            d.patch.extra_lfos[0].shape
        );
    }

    #[test]
    fn json_load_sorts_lfo_breakpoints_with_their_values() {
        use super::super::LfoShape;
        use std::sync::Arc;

        let mut d = document();
        let expected =
            LfoShape::from_points(&[0.0, 0.25, 1.0], &[0.0, 1.0, 0.5], &[0.5, 0.75, 0.25]);
        let mut unsorted = expected;
        unsorted.x.swap(1, 2);
        unsorted.y.swap(1, 2);
        unsorted.curve.swap(1, 2);
        d.patch.lfo_shape = Arc::new(unsorted);
        d.patch.extra_lfos[0].shape = Arc::new(unsorted);

        let restored = PatchDocument::from_json(&d.to_json().unwrap()).unwrap();
        assert_eq!(*restored.patch.lfo_shape, expected);
        assert_eq!(*restored.patch.extra_lfos[0].shape, expected);
        assert_eq!(*restored.patch.extra_lfos[1].shape, LfoShape::triangle());
    }

    #[test]
    fn ocp_params_preserve_complete_voice_state() {
        let mut d = document();
        d.patch.oscillator_a_waveform = super::super::Waveform::Wavetable;
        d.patch.filter_mode = super::super::FilterMode::Notch;
        d.patch.filter_model = super::super::FilterModel::Ladder;
        d.patch.oscillator_c_waveform = super::super::Waveform::Triangle;
        d.patch.oscillator_c_level = 0.42;
        d.patch.oscillator_c_semitones = -12.0;
        d.patch.oscillator_c_pulse_width = 0.31;
        d.patch.oscillator_c_wavetable_position = 0.55;
        d.patch.oscillator_a_warp_mode = super::super::WarpMode::AsymPos;
        d.patch.oscillator_a_warp_amount = 0.37;
        d.patch.oscillator_b_warp_mode = super::super::WarpMode::RmOsc;
        d.patch.oscillator_b_warp_amount = 0.9;
        d.patch.oscillator_c_warp_mode = super::super::WarpMode::Pwm;
        d.patch.oscillator_c_warp_amount = 0.12;
        d.patch.filter2_enabled = true;
        d.patch.filter2_cutoff = 1_100.0;
        d.patch.filter2_resonance = 0.55;
        d.patch.filter2_drive = 0.35;
        d.patch.filter2_mode = super::super::FilterMode::HighPass;
        d.patch.filter2_model = super::super::FilterModel::DirtyLadder;
        d.patch.filter_routing = super::super::FilterRouting::Parallel;
        d.patch.mod_routes[15].source = super::super::ModSource::Step;
        d.patch.mod_routes[15].amount = -0.6;
        d.patch.step_values[15] = 0.75;
        d.patch.fx = vec![
            super::super::SynthFx::new(super::super::SynthFxType::Drive),
            super::super::SynthFx::new(super::super::SynthFxType::Delay),
        ];
        d.patch.fx[1].enabled = false;
        d.patch.fx[1].set_param("time", 0.4);
        let mut restored = SynthPatch::default();
        restored.apply_params(Some(&d.to_ocp_params().unwrap()));
        // Export pads the matrix to all 64 slots; normalize the expectation.
        let mut expected = d.patch.clone();
        expected.mod_routes.resize(
            super::super::MAX_MOD_ROUTES,
            super::super::ModRoute::default(),
        );
        assert_eq!(
            serde_json::to_value(expected).unwrap(),
            serde_json::to_value(restored).unwrap()
        );
    }

    #[test]
    fn warp_params_round_trip_through_ocp_params() {
        let mut d = document();
        d.patch.oscillator_a_warp_mode = super::super::WarpMode::Sync;
        d.patch.oscillator_a_warp_amount = 0.42;
        let params = d.to_ocp_params().unwrap();
        assert!(params.iter().any(|(name, value)| name == "osc.a.warp_mode"
            && *value == oc_dsl::ast::ParamValue::Number(1.0)));
        assert!(
            params
                .iter()
                .any(|(name, value)| name == "osc.a.warp_amount"
                    && *value == oc_dsl::ast::ParamValue::Number(0.42))
        );
        let mut restored = SynthPatch::default();
        restored.apply_params(Some(&params));
        assert_eq!(
            restored.oscillator_a_warp_mode,
            super::super::WarpMode::Sync
        );
        assert_eq!(restored.oscillator_a_warp_amount, 0.42);
    }

    #[test]
    fn per_oscillator_pan_and_cross_warp_modes_round_trip() {
        let mut d = document();
        d.patch.oscillator_a_pan = -0.5;
        d.patch.oscillator_b_pan = 1.0;
        d.patch.oscillator_c_warp_mode = super::super::WarpMode::AmOsc;
        d.patch.oscillator_c_warp_amount = 0.75;
        let params = d.to_ocp_params().unwrap();
        let mut restored = SynthPatch::default();
        restored.apply_params(Some(&params));
        assert_eq!(restored.oscillator_a_pan, -0.5);
        assert_eq!(restored.oscillator_b_pan, 1.0);
        assert_eq!(restored.oscillator_c_pan, 0.0);
        assert_eq!(
            restored.oscillator_c_warp_mode,
            super::super::WarpMode::AmOsc
        );
        assert_eq!(restored.oscillator_c_warp_amount, 0.75);
    }

    #[test]
    fn exports_filter_models_through_ocp_params() {
        let mut d = document();
        d.patch.filter_model = super::super::FilterModel::Ladder;
        d.patch.filter2_enabled = true;
        d.patch.filter2_model = super::super::FilterModel::DirtyLadder;
        let params = d.to_ocp_params().unwrap();
        assert!(params.iter().any(|(name, value)| name == "filter.model"
            && *value == oc_dsl::ast::ParamValue::Number(1.0)));
        assert!(params.iter().any(|(name, value)| name == "filter2.model"
            && *value == oc_dsl::ast::ParamValue::Number(2.0)));
        let mut restored = SynthPatch::default();
        restored.apply_params(Some(&params));
        assert_eq!(restored.filter_model, super::super::FilterModel::Ladder);
        assert_eq!(
            restored.filter2_model,
            super::super::FilterModel::DirtyLadder
        );
    }

    #[test]
    fn comb_filter_controls_and_routes_round_trip_through_ocp() {
        use super::super::{FilterModel, ModDestination};

        let mut d = document();
        assert!(d.patch.set_param("filter.model", 20.0));
        assert!(d.patch.set_param("filter2.model", 21.0));
        assert!(d.patch.set_param("filter.variation", 0.3));
        assert!(d.patch.set_param("filter2.variation", 0.8));
        assert!(d.patch.set_param("mod.1.destination", 90.0));
        assert!(d.patch.set_param("mod.2.destination", 91.0));
        let params = d.to_ocp_params().unwrap();
        let mut restored = SynthPatch::default();
        restored.apply_params(Some(&params));
        assert_eq!(restored.filter_model, FilterModel::DampedCombPositive);
        assert_eq!(restored.filter2_model, FilterModel::DampedCombNegative);
        assert_eq!(restored.filter_variation, 0.3);
        assert_eq!(restored.filter2_variation, 0.8);
        assert_eq!(
            restored.mod_routes[0].destination,
            ModDestination::FilterVariation
        );
        assert_eq!(
            restored.mod_routes[1].destination,
            ModDestination::Filter2Variation
        );
    }

    #[test]
    fn wavetable_pitch_tracking_options_round_trip_through_ocp() {
        let mut d = document();
        assert!(d.patch.set_param("osc.a.pitch_track", 0.0));
        assert!(d.patch.set_param("osc.c.pitch_track", 0.0));
        let params = d.to_ocp_params().unwrap();
        let mut restored = SynthPatch::default();
        restored.apply_params(Some(&params));
        assert_eq!(restored.oscillator_pitch_track, [false, true, false]);
        let mut legacy = serde_json::to_value(&d.patch).unwrap();
        legacy
            .as_object_mut()
            .unwrap()
            .remove("oscillator_pitch_track");
        let restored: SynthPatch = serde_json::from_value(legacy).unwrap();
        assert_eq!(restored.oscillator_pitch_track, [true; 3]);
    }

    #[test]
    fn oscillator_velocity_zones_round_trip_through_ocp_parameters() {
        let mut d = document();
        assert!(d.patch.set_param("osc.a.velocity_max", 7.0));
        assert!(d.patch.set_param("osc.b.velocity_min", 8.0));
        let params = d.to_ocp_params().unwrap();
        let mut restored = SynthPatch::default();
        restored.apply_params(Some(&params));
        let zones = restored.oscillator_velocity_zones.unwrap();
        assert_eq!((zones[0].min, zones[0].max), (0, 7));
        assert_eq!((zones[1].min, zones[1].max), (8, 127));
        assert_eq!((zones[2].min, zones[2].max), (0, 127));
    }

    #[test]
    fn filter_output_levels_and_routes_round_trip_through_ocp_parameters() {
        use super::super::{ModDestination, ModRoute, ModSource};

        let mut d = document();
        d.patch.filter_output_level = 0.625;
        d.patch.filter2_output_level = 1.5;
        d.patch.mod_routes.clear();
        for destination in [
            ModDestination::FilterOutputLevel,
            ModDestination::Filter2OutputLevel,
        ] {
            d.patch.mod_routes.push(ModRoute {
                source: ModSource::Macro1,
                destination,
                amount: 0.5,
                ..ModRoute::default()
            });
        }
        let params = d.to_ocp_params().unwrap();
        let mut restored = SynthPatch::default();
        restored.apply_params(Some(&params));
        assert_eq!(restored.filter_output_level, 0.625);
        assert_eq!(restored.filter2_output_level, 1.5);
        for (actual, expected) in restored.mod_routes.iter().zip(&d.patch.mod_routes) {
            assert_eq!(actual.source, expected.source);
            assert_eq!(actual.destination, expected.destination);
            assert_eq!(actual.amount, expected.amount);
        }

        let mut published_fields = serde_json::to_value(&d.patch).unwrap();
        let object = published_fields.as_object_mut().unwrap();
        object.remove("filter_output_level");
        object.remove("filter2_output_level");
        let restored: SynthPatch = serde_json::from_value(published_fields).unwrap();
        assert_eq!(restored.filter_output_level, 1.0);
        assert_eq!(restored.filter2_output_level, 1.0);
    }

    #[test]
    fn exports_env3_env4_lfo2_through_10_and_all_64_routes() {
        let mut d = document();
        d.patch.env3_attack = 0.21;
        d.patch.env4_sustain = 0.33;
        d.patch.extra_lfos[8].rate = 7.5;
        d.patch.extra_lfos[8].shape_type = super::super::LfoShapeType::Curve;
        d.patch.extra_lfos[8].shape = std::sync::Arc::new(super::super::LfoShape::square());
        d.patch.mod_routes.resize(
            super::super::MAX_MOD_ROUTES,
            super::super::ModRoute::default(),
        );
        d.patch.mod_routes[63] = super::super::ModRoute {
            source: super::super::ModSource::Env3,
            destination: super::super::ModDestination::Filter2Drive,
            amount: 0.625,
            ..super::super::ModRoute::default()
        };
        let params = d.to_ocp_params().unwrap();
        let names: Vec<&str> = params.iter().map(|(name, _)| name.as_str()).collect();
        for expected in [
            "env3.attack",
            "env4.sustain",
            "lfo2.rate",
            "lfo10.shape",
            "lfo10.shape.x",
            "lfo10.division",
            "mod.1.amount",
            "mod.64.source",
            "mod.64.destination",
            "mod.64.amount",
        ] {
            assert!(names.contains(&expected), "missing exported {expected}");
        }
        let mut restored = SynthPatch::default();
        restored.apply_params(Some(&params));
        assert_eq!(restored.mod_routes.len(), 64);
        assert_eq!(restored.mod_routes[63].amount, 0.625);
        assert_eq!(
            restored.mod_routes[63].destination,
            super::super::ModDestination::Filter2Drive
        );
        assert_eq!(restored.env3_attack, 0.21);
        assert_eq!(restored.extra_lfos[8], d.patch.extra_lfos[8]);
        assert_eq!(
            serde_json::to_value(&d.patch).unwrap(),
            serde_json::to_value(&restored).unwrap()
        );
        let mut validated = document();
        validated.patch = restored;
        assert!(validated.validate().is_ok());
    }

    #[test]
    fn rejects_out_of_range_env_lfo_and_oversized_matrix() {
        let mut d = document();
        d.patch.env3_attack = 11.0;
        assert!(d.to_json().is_err());
        d = document();
        d.patch.extra_lfos[0].rate = -0.01;
        assert!(d.to_json().is_err());
        d = document();
        d.patch.extra_lfos[0].division = 6;
        assert!(d.to_json().is_err());
        d = document();
        d.patch.mod_routes = vec![super::super::ModRoute::default(); 65];
        assert!(d.to_json().is_err());
        d = document();
        d.patch.mod_routes.clear();
        assert!(d.to_json().is_ok());
    }

    #[test]
    fn document_validates_and_exports_fx_rack() {
        let mut d = document();
        d.patch.fx = vec![
            super::super::SynthFx::new(super::super::SynthFxType::Compressor),
            super::super::SynthFx::new(super::super::SynthFxType::Reverb),
        ];
        // `to_ocp_params` always exports the complete matrix, so match its
        // materialized route count before comparing the whole patch.
        d.patch.mod_routes.resize(
            super::super::MAX_MOD_ROUTES,
            super::super::ModRoute::default(),
        );
        assert!(d.validate().is_ok());
        let params = d.to_ocp_params().unwrap();
        for key in ["fx.1.type", "fx.1.enabled", "fx.1.threshold", "fx.2.size"] {
            assert!(params.iter().any(|(name, _)| name == key), "missing {key}");
        }
        let mut restored = SynthPatch::default();
        restored.apply_params(Some(&params));
        assert_eq!(
            serde_json::to_value(&d.patch).unwrap(),
            serde_json::to_value(restored).unwrap()
        );

        let mut too_many = document();
        too_many.patch.fx = (0..super::super::fx::MAX_SYNTH_FX + 1)
            .map(|_| super::super::SynthFx::new(super::super::SynthFxType::Drive))
            .collect();
        assert!(too_many.validate().is_err());

        let mut non_finite = document();
        let mut fx = super::super::SynthFx::new(super::super::SynthFxType::Drive);
        fx.params.push(("drive".into(), f64::NAN));
        non_finite.patch.fx = vec![fx];
        assert!(non_finite.validate().is_err());
    }

    #[test]
    fn document_validates_and_exports_fx_modulation_routes() {
        let mut d = document();
        d.patch.fx = vec![super::super::SynthFx::new(
            super::super::SynthFxType::Distortion,
        )];
        d.patch.fx_mod_routes = vec![super::super::FxModRoute {
            input_curve: None,
            auxiliary: None,
            source: super::super::ModSource::Macro2,
            fx_index: 0,
            parameter: super::super::FxParam::Wet,
            amount: 0.75,
            bipolar: true,
            ..Default::default()
        }];
        d.patch.mod_routes.resize(
            super::super::MAX_MOD_ROUTES,
            super::super::ModRoute::default(),
        );
        assert!(d.validate().is_ok());
        let params = d.to_ocp_params().unwrap();
        for key in [
            "fxmod.1.source",
            "fxmod.1.fx_index",
            "fxmod.1.parameter",
            "fxmod.1.amount",
            "fxmod.1.bipolar",
        ] {
            assert!(params.iter().any(|(name, _)| name == key), "missing {key}");
        }
        let mut restored = SynthPatch::default();
        restored.apply_params(Some(&params));
        assert_eq!(restored.fx_mod_routes.len(), 1);
        assert_eq!(
            restored.fx_mod_routes[0].source,
            super::super::ModSource::Macro2
        );
        assert_eq!(
            restored.fx_mod_routes[0].parameter,
            super::super::FxParam::Wet
        );
        assert!(restored.fx_mod_routes[0].bipolar);
        assert!((restored.fx_mod_routes[0].amount - 0.75).abs() < 1e-9);
        assert_eq!(
            serde_json::to_value(&d.patch).unwrap(),
            serde_json::to_value(&restored).unwrap()
        );

        d.patch.fx_mod_routes[0].input_curve =
            super::super::ModInputCurve::from_points(&[[0.0, 1.0], [1.0, 0.0]]);
        assert!(d.to_ocp_params().is_err());
        let encoded = serde_json::to_value(&d).unwrap();
        let decoded: PatchDocument = serde_json::from_value(encoded.clone()).unwrap();
        assert!(decoded.validate().is_ok());
        assert_eq!(serde_json::to_value(decoded).unwrap(), encoded);

        let mut too_many = document();
        too_many.patch.fx_mod_routes =
            vec![super::super::FxModRoute::default(); super::super::MAX_FX_MOD_ROUTES + 1];
        assert!(too_many.validate().is_err());

        let mut bad_slot = document();
        bad_slot.patch.fx_mod_routes = vec![super::super::FxModRoute {
            fx_index: super::super::fx::MAX_SYNTH_FX,
            amount: 0.5,
            ..Default::default()
        }];
        assert!(bad_slot.validate().is_err());

        let mut bad_amount = document();
        bad_amount.patch.fx_mod_routes = vec![super::super::FxModRoute {
            amount: 1.5,
            ..Default::default()
        }];
        assert!(bad_amount.validate().is_err());
    }
}

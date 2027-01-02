//! Foreign wavetable-synth preset reader and best-effort OpenSynth mapper.
//!
//! Container format (little-endian):
//! ```text
//! 0   9   "XferJson\0"
//! 9   4   metadata JSON length
//! 13  4   metadata flags
//! 17  N   metadata JSON
//! 17+N 4  uncompressed CBOR length
//! 21+N 4  payload flags
//! 25+N .. Zstandard-compressed CBOR
//! ```
//!
//! The full state tree is large (three oscillator families, sample, granular
//! and spectral modes, 64 modulation slots, and FX racks). OpenSynth has a
//! smaller engine, so this mapper transfers the audible core (three wavetable
//! oscillators with warp, sub and noise, two voice filters, four envelopes,
//! ten LFOs, macros, and the 64-slot modulation matrix) and leaves unsupported
//! features in the file.
//!
//! The importer reports modulation sources and destinations that lack a
//! supported OpenSynth control.

use std::path::{Path, PathBuf};

#[path = "foreign_preset_diagnostics.rs"]
mod diagnostics;
#[path = "foreign_preset_limits.rs"]
mod limits;

pub use diagnostics::{
    ImportActivity, ImportContext, ImportDiagnostics, ImportScope, ImportWarning, ImportWarningKind,
};

use md5::{Digest, Md5};
use oc_dsp::compander::SINE_CREST_DB;
use serde_json::{Value, json};

use oc_synth_core::sampler::{
    AmpEnvelope, LoopMode, OscillatorSlot, SampleRegion, SamplerPatch, VelocityCurve,
    patch_from_sfz_file, patch_from_sfz_text, resolve_sample_path,
};
use oc_synth_core::synth::NoiseSample;
use oc_synth_core::synth::filter_id::{mode as filter_mode, model as filter_model};
use oc_synth_core::synth::granular::{GrainWindow, GranularPatch};
use oc_synth_core::synth::spectral::{SpectralPatch, SpectralWarp};
use oc_synth_core::synth::{
    CustomWavetable, EnvelopeStageCurves, FilterMode, FilterModel, FilterRouting, FxAuxiliary,
    FxModRoute, FxParam, LFO_POINT_BUSES, LfoPointAssignment, LfoPointAxis, LfoRateState,
    LfoSettings, LfoShape, LfoShapeType, LfoSyncGrid, MacroRouteError, MacroRouteGraph,
    ModDestination, ModRoute, ModSource, NoteRatioPitch, SourceFilterRoute, SourceFilterTarget,
    SubShape, SynthFx, SynthFxType, SynthPatch, VoiceFxRoute, VoiceFxRouting, VoiceOutput,
    VoiceSendTarget, WarpMode, Waveform, mod_source_is_bipolar, modulation_auxiliary_depth,
};
use oc_synth_fx::{MAX_SYNTH_FX, RackFilterCutoff, RackFilterSlope};

/// Container marker that identifies a foreign preset file.
pub const MAGIC: &[u8] = b"XferJson\0";
const MAX_PRESET_BYTES: usize = limits::MAX_INPUT;
/// The preset format exposes exactly 64 modulation matrix slots.
const MOD_SLOT_COUNT: usize = 64;
const FIXED_MOD_SOURCE: i64 = 38;
// Module IDs reserve one hundred positions per rack. This also bounds each
// splitter's scan and the aggregate rack traversal to ten thousand steps.
const MAX_RACK_ITEMS: usize = 100;

/// A decoded foreign preset: its metadata header and CBOR state tree.
#[derive(Debug, Clone)]
pub struct ForeignPreset {
    /// `metadata` object from the container header.
    pub metadata: Value,
    /// Decoded CBOR state tree.
    pub data: Value,
    cbor: ciborium::value::Value,
}

/// The metadata summary reported to the importer.
#[derive(Debug, Clone, serde::Serialize)]
pub struct PresetMetadata {
    pub name: String,
    pub author: String,
    pub description: String,
    pub tags: Vec<String>,
    pub product_version: String,
}

impl ForeignPreset {
    /// Read and decode a preset from disk, bounded by the maximum input size.
    pub fn load(path: &Path) -> Result<Self, String> {
        let file = std::fs::File::open(path)
            .map_err(|error| format!("could not read preset '{}': {error}", path.display()))?;
        let bytes = limits::read_limited(file, MAX_PRESET_BYTES)?;
        Self::parse(&bytes)
    }

    /// Decode a preset container; the first bytes must carry the magic marker.
    pub fn parse(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() > MAX_PRESET_BYTES {
            return Err("Preset exceeds 64 MiB".into());
        }
        if bytes.len() < MAGIC.len() + 8 || &bytes[..MAGIC.len()] != MAGIC {
            return Err("not a supported preset (missing XferJson header)".into());
        }
        let mut offset = MAGIC.len();
        let metadata_len = usize::try_from(read_u32(bytes, &mut offset)?)
            .map_err(|_| "preset metadata length overflow")?;
        if metadata_len > limits::MAX_METADATA {
            return Err("preset metadata exceeds 1 MiB".into());
        }
        let _metadata_flags = read_u32(bytes, &mut offset)?;
        if metadata_len > bytes.len().saturating_sub(offset) {
            return Err("Preset metadata is truncated".into());
        }
        let metadata: Value = serde_json::from_slice(&bytes[offset..offset + metadata_len])
            .map_err(|error| format!("invalid preset metadata JSON: {error}"))?;
        offset += metadata_len;

        let cbor_len = usize::try_from(read_u32(bytes, &mut offset)?)
            .map_err(|_| "preset payload length overflow")?;
        if cbor_len > limits::MAX_EXPANDED {
            return Err("preset expanded payload exceeds 32 MiB".into());
        }
        let _payload_flags = read_u32(bytes, &mut offset)?;
        if offset >= bytes.len() {
            return Err("Preset has no CBOR payload".into());
        }
        let mut decoder = zstd::stream::read::Decoder::new(&bytes[offset..])
            .map_err(|error| format!("could not decompress preset payload: {error}"))?;
        decoder
            .window_log_max(25)
            .map_err(|error| format!("invalid preset compression window: {error}"))?;
        let cbor = limits::read_limited(decoder, cbor_len)?;
        if cbor.len() != cbor_len {
            return Err(format!(
                "Preset payload length mismatch: header {cbor_len}, decoded {}",
                cbor.len()
            ));
        }
        limits::validate_cbor(&cbor)?;
        let value = ciborium::de::from_reader_with_recursion_limit::<ciborium::value::Value, _>(
            &cbor[..],
            limits::MAX_DEPTH + 1,
        )
        .map_err(|error| format!("invalid preset CBOR: {error}"))?;
        Ok(Self {
            metadata,
            data: cbor_to_json(&value),
            cbor: value,
        })
    }

    /// Copy the header fields into the flat metadata summary.
    pub fn metadata_summary(&self) -> PresetMetadata {
        let text = |key: &str| {
            self.metadata
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        let tags = self
            .metadata
            .get("tags")
            .and_then(Value::as_array)
            .map(|values| {
                values
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        PresetMetadata {
            name: text("presetName"),
            author: text("presetAuthor"),
            description: text("presetDescription"),
            tags,
            product_version: text("productVersion"),
        }
    }

    /// Build a VST3 component-state blob from this preset.
    ///
    /// Presets are merged processor/editor states; `IComponent::setState`
    /// dispatches on the CBOR root `component` key and requires `"processor"`.
    pub fn to_vst3_state(&self) -> Result<Vec<u8>, String> {
        let map = self.cbor.as_map().ok_or("Preset root is not a CBOR map")?;
        struct ProcessorState<'a>(&'a [(ciborium::value::Value, ciborium::value::Value)]);
        impl serde::Serialize for ProcessorState<'_> {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                use serde::ser::SerializeMap;
                let mut map = serializer.serialize_map(None)?;
                for (key, value) in self.0 {
                    if key.as_text() != Some("component") {
                        map.serialize_entry(key, value)?;
                    }
                }
                map.serialize_entry("component", "processor")?;
                map.end()
            }
        }
        let mut cbor = limits::BoundedWriter {
            bytes: Vec::new(),
            limit: limits::MAX_EXPANDED,
        };
        ciborium::ser::into_writer(&ProcessorState(map), &mut cbor)
            .map_err(|error| format!("could not encode preset state: {error}"))?;
        limits::validate_cbor(&cbor.bytes)?;
        let mut payload = limits::BoundedWriter {
            bytes: Vec::new(),
            limit: MAX_PRESET_BYTES,
        };
        zstd::stream::copy_encode(&cbor.bytes[..], &mut payload, 3)
            .map_err(|error| format!("could not compress preset state: {error}"))?;
        let cbor = cbor.bytes;
        let payload = payload.bytes;
        let hash = Md5::digest(&payload)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        let product_version = self
            .metadata
            .get("productVersion")
            .and_then(Value::as_str)
            .unwrap_or("2.0.19");
        let metadata = json!({
            "component": "processor",
            "hash": hash,
            "product": "Serum2",
            "productVersion": product_version,
            "url": "https://xferrecords.com/",
            "vendor": "Xfer Records",
            "version": 7.0,
        });
        let mut metadata_bytes = limits::BoundedWriter {
            bytes: Vec::new(),
            limit: limits::MAX_METADATA,
        };
        serde_json::to_writer(&mut metadata_bytes, &metadata)
            .map_err(|error| format!("could not encode preset metadata: {error}"))?;
        let metadata = metadata_bytes.bytes;
        let output_len = MAGIC
            .len()
            .checked_add(16)
            .and_then(|n| n.checked_add(metadata.len()))
            .and_then(|n| n.checked_add(payload.len()))
            .filter(|n| *n <= MAX_PRESET_BYTES)
            .ok_or("preset output exceeds 64 MiB")?;
        let metadata_len = u32::try_from(metadata.len()).map_err(|_| "metadata length overflow")?;
        let cbor_len = u32::try_from(cbor.len()).map_err(|_| "payload length overflow")?;
        let mut output = Vec::with_capacity(output_len);
        output.extend_from_slice(MAGIC);
        output.extend_from_slice(&metadata_len.to_le_bytes());
        output.extend_from_slice(&0u32.to_le_bytes());
        output.extend_from_slice(&metadata);
        output.extend_from_slice(&cbor_len.to_le_bytes());
        output.extend_from_slice(&2u32.to_le_bytes());
        output.extend_from_slice(&payload);
        Ok(output)
    }

    /// Best-effort transfer into the OpenSynth patch model.
    ///
    /// `content_root` is the preset's `Tables` directory or the library root
    /// directory that contains `Tables`, `Samples` and `Multisamples`. Without
    /// it, oscillators fall back to OpenSynth's built-in wavetables.
    pub fn to_synth_patch(&self, content_root: Option<&Path>) -> SynthPatch {
        let mut diagnostics = ImportDiagnostics::default();
        let patch = self.to_synth_patch_diagnosed(content_root, &mut diagnostics);
        diagnostics.log();
        patch
    }

    /// Import the source assets required for project playback.
    pub(crate) fn to_playable_synth_patch(
        &self,
        content_root: Option<&Path>,
    ) -> Result<SynthPatch, String> {
        let mut diagnostics = ImportDiagnostics::default();
        let patch = self.to_synth_patch_diagnosed(content_root, &mut diagnostics);
        for (required, error) in diagnostics
            .required_assets
            .into_iter()
            .zip(&diagnostics.asset_failures)
        {
            if required && let Some(error) = error {
                return Err(error.clone());
            }
        }
        diagnostics.log();
        Ok(patch)
    }

    /// Stable per-preset seed so a granular source renders identically on every
    /// import. FNV-1a keeps it independent of the process hash seed.
    fn source_seed(&self) -> u64 {
        let name = self
            .metadata
            .get("presetName")
            .or_else(|| self.metadata.get("name"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        for byte in name.as_bytes() {
            hash ^= *byte as u64;
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        hash | 1
    }

    /// Map the preset and collect one warning per unmapped module, parameter
    /// or route class instead of dropping it silently.
    pub fn to_synth_patch_diagnosed(
        &self,
        content_root: Option<&Path>,
        diagnostics: &mut ImportDiagnostics,
    ) -> SynthPatch {
        let mut patch = SynthPatch::default();
        let data = &self.data;
        let source_seed = self.source_seed();
        let lfo_paths: [_; 10] = std::array::from_fn(|index| {
            data.get(format!("LFO{index}")).and_then(geometric_lfo_path)
        });
        let available_path_outputs = lfo_paths.each_ref().map(Option::is_some);
        let voice_modulations: Vec<_> = (0..MOD_SLOT_COUNT)
            .filter_map(|index| data.get(format!("ModSlot{index}")))
            .filter_map(VoiceModulation::from_row)
            .collect();

        // ---- oscillators -------------------------------------------------
        let mut sample_patch: Option<SamplerPatch> = None;
        let mut mapped_samples = [false; 3];
        let wants_sample = |index, kind, oscillator, level| {
            level > 0.0
                || (enabled(oscillator, index == 0)
                    && voice_modulations.iter().any(|route| {
                        route.targets_sample_level(index, kind)
                            && route.can_raise_level(&available_path_outputs)
                    }))
        };
        let osc_a = data.get("Oscillator0");
        let mode_a = osc_mode(osc_a, 0);
        let osc_b = data.get("Oscillator1");
        let mode_b = osc_mode(osc_b, 1);

        diagnostics.asset_slot = 0;
        let a_level = osc_level(osc_a, 0.5625);
        let mut a_sample = false;
        if let Some((kind, mode)) = mode_a {
            match kind {
                "WTOsc" | "Oscillator" => {
                    patch.oscillator_a_waveform = Waveform::Wavetable;
                    patch.oscillator_pitch_track[0] = flag(osc_a, "kParamPitchTrack", true);
                    patch.oscillator_a_wavetable_position =
                        table_position(mode).unwrap_or(patch.oscillator_a_wavetable_position);
                    patch.oscillator_start_phase =
                        degrees(plain_num(Some(mode), "kParamInitialPhase").unwrap_or(0.0));
                    patch.oscillator_a_warp_mode = warp_mode(mode);
                    patch.oscillator_a_warp_amount = warp_amount(mode, "");
                    patch.oscillator_a_warp_var = warp_var(mode, "");
                    patch.oscillator_a_warp2_mode = warp_mode2(mode);
                    patch.oscillator_a_warp2_amount = warp_amount(mode, "2");
                    patch.oscillator_a_warp2_var = warp_var(mode, "2");
                    report_cross_oscillator_warp(
                        [patch.oscillator_a_warp_mode, patch.oscillator_a_warp2_mode],
                        enabled(osc_a, true),
                        diagnostics,
                    );
                }
                "SampleOsc" | "MultiSampleOsc" => {
                    a_sample = true;
                    patch.oscillator_a_warp_mode = warp_mode(mode);
                    patch.oscillator_a_warp_amount = warp_amount(mode, "");
                    patch.oscillator_a_warp_var = warp_var(mode, "");
                    patch.oscillator_a_warp2_mode = warp_mode2(mode);
                    patch.oscillator_a_warp2_amount = warp_amount(mode, "2");
                    patch.oscillator_a_warp2_var = warp_var(mode, "2");
                    if wants_sample(0, kind, osc_a, a_level) {
                        mapped_samples[0] = add_sample_layer(
                            &mut sample_patch,
                            kind,
                            mode,
                            osc_a,
                            OscillatorSlot::A,
                            "oscillator A",
                            content_root,
                            diagnostics,
                        );
                    }
                }
                "GranularOsc" => {
                    if let Some(settings) = granular_patch(
                        kind,
                        mode,
                        osc_a,
                        content_root,
                        "oscillator A",
                        source_seed,
                        diagnostics,
                    ) {
                        patch.granular[0] = Some(settings);
                        patch.oscillator_a_waveform = Waveform::Granular;
                    } else {
                        a_sample = true;
                    }
                }
                "SpectralOsc" => {
                    if let Some(settings) = spectral_patch(
                        kind,
                        mode,
                        osc_a,
                        content_root,
                        "oscillator A",
                        source_seed,
                        diagnostics,
                    ) {
                        patch.spectral[0] = Some(settings);
                        patch.oscillator_a_waveform = Waveform::Spectral;
                    } else {
                        a_sample = true;
                    }
                }
                other => {
                    a_sample = true;
                    log_unsupported_oscillator(other, 0, a_level, diagnostics);
                }
            }
        }
        patch.oscillator_a_level = if a_sample && !mapped_samples[0] {
            0.0
        } else {
            a_level
        };
        patch.oscillator_a_pan = oscillator_pan(osc_a);
        patch.oscillator_a_pulse_width = 0.5;
        // A's octave/pitch/fine are independent of B/C. The engine keeps a
        // separate semitone offset so A can sit two octaves down (Sweet Bass)
        // without dragging the other oscillators with it.
        patch.oscillator_a_semitones = oscillator_semitones(osc_a);

        diagnostics.asset_slot = 1;
        let b_level = osc_level_enabled(osc_b, false, 0.5625);
        let mut b_sample = false;
        if let Some((kind, mode)) = mode_b {
            match kind {
                "WTOsc" | "Oscillator" => {
                    patch.oscillator_b_waveform = Waveform::Wavetable;
                    patch.oscillator_pitch_track[1] = flag(osc_b, "kParamPitchTrack", true);
                    patch.oscillator_b_wavetable_position =
                        table_position(mode).unwrap_or(patch.oscillator_b_wavetable_position);
                    patch.oscillator_b_warp_mode = warp_mode(mode);
                    patch.oscillator_b_warp_amount = warp_amount(mode, "");
                    patch.oscillator_b_warp_var = warp_var(mode, "");
                    patch.oscillator_b_warp2_mode = warp_mode2(mode);
                    patch.oscillator_b_warp2_amount = warp_amount(mode, "2");
                    patch.oscillator_b_warp2_var = warp_var(mode, "2");
                    report_cross_oscillator_warp(
                        [patch.oscillator_b_warp_mode, patch.oscillator_b_warp2_mode],
                        enabled(osc_b, false),
                        diagnostics,
                    );
                }
                "SampleOsc" | "MultiSampleOsc" => {
                    b_sample = true;
                    patch.oscillator_b_warp_mode = warp_mode(mode);
                    patch.oscillator_b_warp_amount = warp_amount(mode, "");
                    patch.oscillator_b_warp_var = warp_var(mode, "");
                    patch.oscillator_b_warp2_mode = warp_mode2(mode);
                    patch.oscillator_b_warp2_amount = warp_amount(mode, "2");
                    patch.oscillator_b_warp2_var = warp_var(mode, "2");
                    if wants_sample(1, kind, osc_b, b_level) {
                        mapped_samples[1] = add_sample_layer(
                            &mut sample_patch,
                            kind,
                            mode,
                            osc_b,
                            OscillatorSlot::B,
                            "oscillator B",
                            content_root,
                            diagnostics,
                        );
                    }
                }
                "GranularOsc" => {
                    if let Some(settings) = granular_patch(
                        kind,
                        mode,
                        osc_b,
                        content_root,
                        "oscillator B",
                        source_seed,
                        diagnostics,
                    ) {
                        patch.granular[1] = Some(settings);
                        patch.oscillator_b_waveform = Waveform::Granular;
                    } else {
                        b_sample = true;
                    }
                }
                "SpectralOsc" => {
                    if let Some(settings) = spectral_patch(
                        kind,
                        mode,
                        osc_b,
                        content_root,
                        "oscillator B",
                        source_seed,
                        diagnostics,
                    ) {
                        patch.spectral[1] = Some(settings);
                        patch.oscillator_b_waveform = Waveform::Spectral;
                    } else {
                        b_sample = true;
                    }
                }
                other => {
                    b_sample = true;
                    log_unsupported_oscillator(other, 1, b_level, diagnostics);
                }
            }
        } else {
            patch.oscillator_b_waveform = Waveform::Square;
        }
        patch.oscillator_b_level = if b_sample && !mapped_samples[1] {
            0.0
        } else {
            b_level
        };
        patch.oscillator_b_pan = oscillator_pan(osc_b);
        patch.oscillator_b_semitones = oscillator_tune_cents(osc_b).clamp(-4800.0, 4800.0) / 100.0;

        // ---- oscillator C ------------------------------------------------
        // the preset's third wavetable oscillator is `Oscillator2`; the sample and
        // noise slots are `Oscillator3`/`Oscillator4` below. C is disabled by
        // default, so an absent `kParamEnable` must not resurrect it at full
        // level.
        let osc_c = data.get("Oscillator2");
        let mode_c = osc_mode(osc_c, 2);
        for (oscillator, module) in [("a", osc_a), ("b", osc_b), ("c", osc_c)] {
            for (bound, key) in [
                ("min", "kParamVelocityZoneMin"),
                ("max", "kParamVelocityZoneMax"),
            ] {
                if let Some(value) = plain_num(module, key) {
                    patch.set_param(&format!("osc.{oscillator}.velocity_{bound}"), value);
                }
            }
        }
        diagnostics.asset_slot = 2;
        let c_level = osc_level_enabled(osc_c, false, 0.5625);
        let mut c_sample = false;
        if let Some((kind, mode)) = mode_c {
            match kind {
                "WTOsc" | "Oscillator" => {
                    patch.oscillator_c_waveform = Waveform::Wavetable;
                    patch.oscillator_pitch_track[2] = flag(osc_c, "kParamPitchTrack", true);
                    patch.oscillator_c_wavetable_position =
                        table_position(mode).unwrap_or(patch.oscillator_c_wavetable_position);
                    patch.oscillator_c_warp_mode = warp_mode(mode);
                    patch.oscillator_c_warp_amount = warp_amount(mode, "");
                    patch.oscillator_c_warp_var = warp_var(mode, "");
                    patch.oscillator_c_warp2_mode = warp_mode2(mode);
                    patch.oscillator_c_warp2_amount = warp_amount(mode, "2");
                    patch.oscillator_c_warp2_var = warp_var(mode, "2");
                    report_cross_oscillator_warp(
                        [patch.oscillator_c_warp_mode, patch.oscillator_c_warp2_mode],
                        enabled(osc_c, false),
                        diagnostics,
                    );
                }
                "SampleOsc" | "MultiSampleOsc" => {
                    c_sample = true;
                    patch.oscillator_c_warp_mode = warp_mode(mode);
                    patch.oscillator_c_warp_amount = warp_amount(mode, "");
                    patch.oscillator_c_warp_var = warp_var(mode, "");
                    patch.oscillator_c_warp2_mode = warp_mode2(mode);
                    patch.oscillator_c_warp2_amount = warp_amount(mode, "2");
                    patch.oscillator_c_warp2_var = warp_var(mode, "2");
                    if wants_sample(2, kind, osc_c, c_level) {
                        mapped_samples[2] = add_sample_layer(
                            &mut sample_patch,
                            kind,
                            mode,
                            osc_c,
                            OscillatorSlot::C,
                            "oscillator C",
                            content_root,
                            diagnostics,
                        );
                    }
                }
                "GranularOsc" => {
                    if let Some(settings) = granular_patch(
                        kind,
                        mode,
                        osc_c,
                        content_root,
                        "oscillator C",
                        source_seed,
                        diagnostics,
                    ) {
                        patch.granular[2] = Some(settings);
                        patch.oscillator_c_waveform = Waveform::Granular;
                    } else {
                        c_sample = true;
                    }
                }
                "SpectralOsc" => {
                    if let Some(settings) = spectral_patch(
                        kind,
                        mode,
                        osc_c,
                        content_root,
                        "oscillator C",
                        source_seed,
                        diagnostics,
                    ) {
                        patch.spectral[2] = Some(settings);
                        patch.oscillator_c_waveform = Waveform::Spectral;
                    } else {
                        c_sample = true;
                    }
                }
                other => {
                    c_sample = true;
                    log_unsupported_oscillator(other, 2, c_level, diagnostics);
                }
            }
        }
        patch.oscillator_c_level = if c_sample && !mapped_samples[2] {
            0.0
        } else {
            c_level
        };
        patch.oscillator_c_pan = oscillator_pan(osc_c);
        patch.oscillator_c_pulse_width = 0.5;
        patch.oscillator_c_semitones = oscillator_tune_cents(osc_c).clamp(-4800.0, 4800.0) / 100.0;
        // Wavetable oscillators default to 180 deg initial phase in the preset.
        // The engine already staggers every unison voice, so the preset's 100 %
        // random phase is satisfied by that stagger instead of another offset.
        let phase_mode = osc_mode(data.get("Oscillator0"), 0).map(|(_, mode)| mode);
        patch.oscillator_start_phase =
            plain_num(phase_mode, "kParamInitialPhase").unwrap_or(180.0) / 360.0;

        // Sub and noise share the same slot list as the preset. The sub's octave
        // knob is absolute (0 plays at the note); the engine legacy default is
        // one octave down, so always transfer it when the module is present.
        let sub = data.get("Oscillator4");
        if enabled(sub, false) {
            let volume = plain_num(sub, "kParamVolume").unwrap_or(0.5625);
            patch.sub_level = volume.clamp(0.0, 1.0);
        }
        if sub.is_some() {
            // Sub coarse pitch offsets stack directly onto the octave setting in semitones.
            patch.sub_semitones = (plain_num(sub, "kParamOctave").unwrap_or(0.0) * 12.0
                + plain_num(sub, "kParamCoarsePit").unwrap_or(0.0))
            .clamp(-48.0, 48.0);
            // Fine is in cents; kParamPitch is inert for the sub.
            patch.sub_fine_cents = plain_num(sub, "kParamFine")
                .unwrap_or(0.0)
                .clamp(-100.0, 100.0);
            patch.sub_waveform = sub_waveform(sub);
            patch.sub_pan = oscillator_pan(sub);
            let mode = sub.and_then(|module| module.get("SubOsc4"));
            // kParamInitialPhase is in degrees; the engine stores a phase fraction.
            patch.sub_initial_phase =
                (plain_num(mode, "kParamInitialPhase").unwrap_or(0.0) / 360.0).clamp(0.0, 1.0);
            patch.sub_contiguous_phase = flag(mode, "kParamContiguousPhase", false);
        }
        let noise = data.get("Oscillator3");
        patch.noise_pan = oscillator_pan(noise);
        if let Some(noise_mode) = noise.and_then(|module| module.get("NoiseOsc3"))
            && let Some(color) = plain_num(Some(noise_mode), "kParamColor")
        {
            patch.noise_color = percent_or_normalized(color);
        }
        if enabled(noise, false) {
            let volume = plain_num(noise, "kParamVolume").unwrap_or(0.0625);
            patch.noise_level = volume.clamp(0.0, 1.0);
        }
        // Per-oscillator key zones gate out-of-range layers across all 5 sources
        // (A, B, C, noise, sub) when any slot restricts its MIDI note window.
        for (prefix, module) in [
            ("osc.a", osc_a),
            ("osc.b", osc_b),
            ("osc.c", osc_c),
            ("noise", noise),
            ("sub", sub),
        ] {
            if let Some(min) = plain_num(module, "kParamKeyZoneMin")
                && min > 0.0
            {
                patch.set_param(&format!("{prefix}.key_min"), min);
            }
            if let Some(max) = plain_num(module, "kParamKeyZoneMax")
                && max < 127.0
            {
                patch.set_param(&format!("{prefix}.key_max"), max);
            }
        }
        // `kParamViaEnv1 = 0` lets individual sources (commonly acoustic multi-samples)
        // bypass the main amplitude envelope and follow their own envelope or note gate.
        for slot in 0..5 {
            let routing_slot = data.get(format!("RoutingSlot{slot}"));
            if !flag(routing_slot, "kParamViaEnv1", true) {
                patch.amp_env_bypass[slot] = true;
            }
        }

        // Unison and detune come from oscillator A; the preset keeps them per
        // oscillator, OpenSynth has one global unison stack.
        let unison = plain_num(osc_a, "kParamUnison")
            .unwrap_or(1.0)
            .round()
            .clamp(1.0, 16.0) as usize;
        patch.unison_voices = unison;
        // The preset readout is 1x; the engine's default is a 2x box average.
        patch.oscillator_quality = 0;
        let detune = plain_num(osc_a, "kParamDetune").unwrap_or(0.0);
        patch.detune_cents = preset_detune_cents(detune);
        // `kParamUnisonStereo` is the per-oscillator stereo spread. Oscillator
        // A's spread feeds the legacy global field; B/C have their own.
        patch.stereo_width = osc_width(osc_a);
        patch.oscillator_b_unison = osc_unison(osc_b);
        patch.oscillator_b_detune_cents = osc_detune(osc_b);
        patch.oscillator_b_stereo_width = osc_width(osc_b);
        patch.oscillator_c_unison = osc_unison(osc_c);
        patch.oscillator_c_detune_cents = osc_detune(osc_c);
        patch.oscillator_c_stereo_width = osc_width(osc_c);

        // ---- filter ------------------------------------------------------
        // the preset stores `kParamEnable` only for an engaged filter, so a missing key
        // is a bypass; the stale cutoff and resonance beside it must not apply.
        let filter = data.get("VoiceFilter0");
        if enabled(filter, false) && !filter_type_bypassed(filter) {
            let frequency = plain_num(filter, "kParamFreq").unwrap_or(0.5);
            patch.filter_cutoff = cutoff_hz(frequency);
            let resonance = plain_num(filter, "kParamReso").unwrap_or(VOICE_RESONANCE_DEFAULT);
            patch.filter_resonance = normalize_percent(resonance);
            let drive = plain_num(filter, "kParamDrive").unwrap_or(0.0);
            patch.filter_drive = normalize_percent(drive);
            patch.filter_output_level = voice_filter_output_level(filter, diagnostics);
            patch.filter_wet = plain_num(filter, "kParamWet")
                .map(|wet| (wet / 100.0).clamp(0.0, 1.0))
                .unwrap_or(1.0);
            let filter_type = plain_str(filter, "kParamType").unwrap_or(VOICE_FILTER_DEFAULT);
            patch.filter_mode = filter_mode(filter_type);
            patch.filter_model = filter_model(filter_type);
            patch.wide_filter_headroom[0] = direct_filter_response(filter_type);
            if patch.filter_model.has_variation() {
                patch.filter_variation = imported_filter_variation(
                    filter_type,
                    patch.filter_model,
                    plain_num(filter, "kParamVar"),
                );
            }
            report_voice_filter_approximation(filter_type, diagnostics);
            // the preset's keytrack control is a 0/1 flag (every factory preset
            // writes exactly 1.0), and its origin is C1; the engine's legacy
            // origin is C4, so the origin is transferred explicitly.
            patch.filter_keytrack = plain_num(filter, "kParamKeyTrack")
                .unwrap_or(0.0)
                .clamp(0.0, 1.0);
            patch.filter_keytrack_origin = 32.0;
        } else {
            // A missing or disabled VoiceFilter must not fall through to the
            // engine's default 12 kHz low-pass: that silently smooths every edge.
            patch.filter_wet = 0.0;
        }

        // ---- filter 2 ----------------------------------------------------
        // `VoiceFilter1` is the preset's second voice filter. It is disabled by
        // default (`plainParams` is frequently the literal "default"), so only
        // transfer its controls when explicitly enabled; otherwise the inert
        // engine defaults are left in place.
        let filter2 = data.get("VoiceFilter1");
        patch.filter2_enabled = enabled(filter2, false) && !filter_type_bypassed(filter2);
        if patch.filter2_enabled {
            let frequency = plain_num(filter2, "kParamFreq").unwrap_or(0.5);
            patch.filter2_cutoff = cutoff_hz(frequency);
            let resonance = plain_num(filter2, "kParamReso").unwrap_or(VOICE_RESONANCE_DEFAULT);
            patch.filter2_resonance = normalize_percent(resonance);
            let drive = plain_num(filter2, "kParamDrive").unwrap_or(0.0);
            patch.filter2_drive = normalize_percent(drive);
            patch.filter2_output_level = voice_filter_output_level(filter2, diagnostics);
            patch.filter2_wet = plain_num(filter2, "kParamWet")
                .map(|wet| (wet / 100.0).clamp(0.0, 1.0))
                .unwrap_or(1.0);
            let filter_type = plain_str(filter2, "kParamType").unwrap_or(VOICE_FILTER_DEFAULT);
            patch.filter2_mode = filter_mode(filter_type);
            patch.filter2_model = filter_model(filter_type);
            patch.wide_filter_headroom[1] = direct_filter_response(filter_type);
            if patch.filter2_model.has_variation() {
                patch.filter2_variation = imported_filter_variation(
                    filter_type,
                    patch.filter2_model,
                    plain_num(filter2, "kParamVar"),
                );
            }
            patch.filter2_keytrack = Some(
                plain_num(filter2, "kParamKeyTrack")
                    .unwrap_or(0.0)
                    .clamp(0.0, 1.0),
            );
            patch.filter_keytrack_origin = 32.0;
            report_voice_filter_approximation(filter_type, diagnostics);
        }

        // ---- filter routing ----------------------------------------------
        patch.filter_routing = detect_filter_routing(data);

        // ---- envelopes ---------------------------------------------------
        let [amp, filter, env3, env4] = std::array::from_fn(|index| envelope(data, index));
        patch.attack = amp.attack;
        patch.amp_hold = amp.hold;
        patch.decay = amp.decay;
        // Amplitude and filter sustain signals are the square of the controls.
        patch.squared_sustain_controls = true;
        patch.sustain = amp.sustain * amp.sustain;
        patch.release = amp.release;
        patch.amp_curve = amp.curves.decay;

        patch.filter_attack = filter.attack;
        patch.filter_hold = filter.hold;
        patch.filter_decay = filter.decay;
        patch.filter_sustain = filter.sustain * filter.sustain;
        patch.filter_release = filter.release;
        patch.filter_curve = filter.curves.attack;

        patch.env3_attack = env3.attack;
        patch.env3_hold = env3.hold;
        patch.env3_decay = env3.decay;
        patch.env3_sustain = env3.sustain;
        patch.env3_release = env3.release;
        patch.env3_curve = env3.curves.attack;

        patch.env4_attack = env4.attack;
        patch.env4_hold = env4.hold;
        patch.env4_decay = env4.decay;
        patch.env4_sustain = env4.sustain;
        patch.env4_release = env4.release;
        patch.env4_curve = env4.curves.attack;

        patch.envelope_stage_curves = [amp, filter, env3, env4].map(|envelope| {
            let curves = envelope.curves;
            (curves.attack != curves.decay || curves.attack != curves.release).then_some(curves)
        });

        // ---- LFO 1 --------------------------------------------------------
        // LFO0 keeps the original flat `lfo_*` fields; LFO1..LFO9 are stored in
        // `extra_lfos[0..8]` (LFO2..LFO10 in the preset numbering).
        let lfo0 = data.get("LFO0");
        patch.lfo_rate = lfo_rate(lfo0);
        patch.lfo_sync = lfo_sync(lfo0);
        patch.lfo_rate_x10 = flag(lfo0, "kParamRate10x", false);
        patch.lfo_retrigger = lfo_retrigger(lfo0);
        patch.lfo_division = lfo_division(lfo0);
        patch.lfo_sync_div = lfo_sync_div(lfo0);
        patch.lfo_phase = lfo_phase(lfo0);
        patch.lfo_smooth = lfo_smooth(lfo0);
        patch.lfo_rise = lfo_seconds(lfo0, "kParamRise");
        patch.lfo_delay = lfo_seconds(lfo0, "kParamDelay");
        let (shape_type, shape) = lfo_shape_diagnosed(lfo0, lfo_paths[0].as_ref(), diagnostics);
        patch.lfo_shape_type = shape_type;
        patch.lfo_shape = std::sync::Arc::new(shape);

        for (offset, settings) in patch.extra_lfos.iter_mut().enumerate() {
            let module = data.get(format!("LFO{}", offset + 1));
            let (shape_type, shape) =
                lfo_shape_diagnosed(module, lfo_paths[offset + 1].as_ref(), diagnostics);
            *settings = LfoSettings {
                rate: lfo_rate(module),
                shape_type,
                shape: std::sync::Arc::new(shape),
                sync: lfo_sync(module),
                sync_div: lfo_sync_div(module),
                retrigger: lfo_retrigger(module),
                division: lfo_division(module),
                phase: lfo_phase(module),
                smooth: lfo_smooth(module),
                rise: lfo_seconds(module, "kParamRise"),
                delay: lfo_seconds(module, "kParamDelay"),
                rate_x10: flag(module, "kParamRate10x", false),
                ..LfoSettings::default()
            };
        }

        patch.lfo_path_y = lfo_paths.map(|path| path.map(|[_, y]| std::sync::Arc::new(y)));
        let point_assignments = lfo_point_assignments(data, &patch);

        // ---- macros / voice / global -------------------------------------
        for index in 0..8 {
            if let Some(module) = data.get(format!("Macro{index}")) {
                let value =
                    (plain_num(Some(module), "kParamValue").unwrap_or(0.0) / 100.0).clamp(0.0, 1.0);
                if index < 4 {
                    patch.macros[index] = value;
                } else {
                    patch.extra_macros[index - 4] = value;
                }
            }
        }
        let global = data.get("Global0");
        // Seed the preset's saved mod-wheel position (0..100%) as the initial
        // CC1 value so performance-tuned patches open at their intended timbre
        // until live or automated MIDI CC1 overrides it.
        patch.initial_mod_wheel =
            normalize_percent(plain_num(global, "kParamModWheel").unwrap_or(0.0));
        patch.monophonic = flag(global, "kParamMonoToggle", false);
        // Portamento time is stored in seconds, like the envelope times.
        patch.glide_time = plain_num(global, "kParamPortamentoTime")
            .unwrap_or(0.0)
            .clamp(0.0, 4.0);
        // Keep the full fader travel. Clipping the converted amplitude at unity
        // makes every position above unity sound identical, even on quiet inputs.
        let master = plain_num(global, "kParamMasterVolume").unwrap_or(MASTER_CONTROL_DEFAULT);
        patch.master_full_scale = MASTER_VOLUME_DEFAULT / MASTER_CONTROL_DEFAULT;
        patch.gain = master.clamp(0.0, 1.0);
        if master != patch.gain {
            diagnostics.record(
                "master-level:Global.kParamMasterVolume",
                "Master level exceeds the output fader range and was clamped.",
                ImportContext {
                    kind: ImportWarningKind::Approximation,
                    scope: ImportScope::Preset,
                    activity: ImportActivity::Active,
                },
            );
        }
        // A zero initial voice level can still be raised by a matrix source.
        patch.voice_amp = plain_num(global, "kParamVoiceAmp")
            .unwrap_or(0.5)
            .clamp(0.0, 1.0);
        // the preset has no implicit velocity gain; `Velo -> Amp` is a matrix route.
        patch.velocity_to_amp = 0.0;
        patch.polyphony = plain_num(global, "kParamPolyCount")
            .unwrap_or(16.0)
            .round()
            .clamp(1.0, 32.0) as usize;
        if patch.monophonic {
            patch.legato = true;
        }

        for (slot, oscillator) in [osc_a, osc_b, osc_c].into_iter().enumerate() {
            if plain_str(oscillator, "kParamPitchMode") != Some("Ratio") {
                continue;
            }
            let context = ImportContext {
                kind: ImportWarningKind::Unsupported,
                scope: ImportScope::Oscillator,
                activity: oscillator_activity(oscillator, slot == 0),
            };
            if !osc_mode(oscillator, slot)
                .is_some_and(|(kind, _)| matches!(kind, "Oscillator" | "WTOsc"))
            {
                diagnostics.record(
                    "oscillator-pitch-ratio:source-engine",
                    "Note-source ratio pitch is available for wavetable oscillators.",
                    context,
                );
                continue;
            }
            // An omitted source selects the played note. Other selections can
            // take their pitch from another oscillator or a fixed frequency.
            if plain_num(oscillator, "kParamPitchSource").is_some_and(|source| source != 4.0) {
                diagnostics.record(
                    "oscillator-pitch-ratio:source",
                    "Oscillator ratio pitch requires the note as its pitch source; the selected dependency is unavailable.",
                    context,
                );
                continue;
            }
            let bounds = |key: &str, default, min, max| {
                let raw = oscillator
                    .and_then(|module| module.get("plainParams"))
                    .and_then(|params| params.get(key));
                match raw {
                    None => Some(default),
                    Some(raw) => raw.as_f64().filter(|value| (min..=max).contains(value)),
                }
            };
            let depth = NoteRatioPitch::MAX_HZ_OFFSET;
            let pitch = bounds("kParamPitchRatio", 1.0, -1.0, 64.0)
                .zip(bounds("kParamHzOffset", 0.0, -depth, depth))
                .and_then(|(control, offset)| {
                    let ratio = if control < 1.0 {
                        (control - 1.0).exp2()
                    } else {
                        control
                    };
                    NoteRatioPitch::new(ratio, offset)
                });
            if pitch.is_none() {
                diagnostics.record(
                    "oscillator-pitch-ratio:range",
                    "The saved ratio or Hz offset is outside the supported range; the oscillator uses its standard pitch controls.",
                    context,
                );
            }
            patch.note_ratio_pitch[slot] = pitch;
        }

        // ---- modulation matrix (all 64 slots) ----------------------------
        // `SynthPatch::default` pre-fills 64 inert routes so old documents keep
        // their slot count; replace them with only the routes this preset
        // actually populates. the preset's `kParamAmount` is a percentage, so it is
        // always divided by 100 here (values such as 0.2 mean 0.2%, not 20%).
        patch.mod_routes.clear();
        patch.mod_routes.reserve(MOD_SLOT_COUNT);
        let native_oscillators = [!a_sample, !b_sample, !c_sample];
        let oscillators = [osc_a, osc_b, osc_c, noise, sub];
        let oscillator_modes = [mode_a, mode_b, mode_c].map(|mode| mode.map(|(kind, _)| kind));
        let oscillator_levels = [a_level, b_level, c_level];
        let mut reported_silent_samples = [false; 3];
        // Resolve demand before testing emitted routes: a failed sample never
        // acquires a route, even when a macro would have raised it from zero.
        let layers = [
            (mode_a, osc_a, a_level),
            (mode_b, osc_b, b_level),
            (mode_c, osc_c, c_level),
        ];
        let layer_assets: [bool; 3] = std::array::from_fn(|index| {
            let (mode, osc, level) = layers[index];
            wants_sample(index, mode.map_or("WTOsc", |m| m.0), osc, level)
        });

        diagnostics.required_assets[..3].copy_from_slice(&layer_assets);

        let mut macro_graph = MacroRouteGraph::default();
        for route in voice_modulations {
            let VoiceModulation {
                destination_module,
                destination_param,
                source_id,
                amount,
                bipolar,
                inverted_auxiliary,
                ..
            } = route;
            let destination_instance = route.destination_instance.unwrap_or(0);
            // An off source and an enabled source at zero both have a zero
            // base level. Only the enabled source can be opened by its fader.
            if destination_param == "kParamVolume"
                && is_oscillator_route_module(destination_module)
                && let Ok(slot) = usize::try_from(destination_instance)
                && let Some(&oscillator) = oscillators.get(slot)
                && !enabled(oscillator, slot == 0)
            {
                continue;
            }
            let oscillator_slot = usize::try_from(destination_instance).ok().filter(|&index| {
                index < oscillator_modes.len() && is_oscillator_route_module(destination_module)
            });
            let source_mode = oscillator_slot.and_then(|index| oscillator_modes[index]);
            let family_matches = source_mode.is_none_or(|kind| {
                destination_module == "Oscillator" || kind == destination_module
            });
            let activity = if family_matches {
                voice_route_activity(data, destination_module, destination_instance)
            } else {
                ImportActivity::Inactive
            };
            let mut context = ImportContext {
                kind: ImportWarningKind::Unsupported,
                activity,
                scope: ImportScope::VoiceRoute,
            };
            if let Some(index) = oscillator_slot
                && source_mode.is_some_and(is_sample_mode)
                && activity == ImportActivity::Active
                && oscillator_levels[index] == 0.0
                && !mapped_samples[index]
                && !reported_silent_samples[index]
            {
                reported_silent_samples[index] = true;
                let label = ["oscillator A", "oscillator B", "oscillator C"][index];
                diagnostics.record(
                    format!("sample:{label}:zero-level-modulation"),
                    format!(
                        "{label} starts at zero level and has no playable imported sample layer; this oscillator is silent."
                    ),
                    ImportContext { scope: ImportScope::Oscillator, ..context },
                );
            }
            // `source[1]` is the preset's auxiliary scaling source (for example
            // LFO 5 x Macro 6). It is kept as a live source rather than folded
            // into the amount, so a macro can open and close the route after
            // import.
            let auxiliary = match route.auxiliary(&available_path_outputs) {
                Ok(source) => source,
                Err(id) => {
                    diagnostics.record(
                        format!("mod-aux-source:{id}"),
                        modulation_source_unavailable(
                            "Modulation auxiliary source",
                            route.auxiliary_source.and_then(number_as_i64),
                        ),
                        context,
                    );
                    continue;
                }
            };
            let Some(source) = import_mod_source(source_id, &available_path_outputs) else {
                diagnostics.record(
                    format!("mod-source:{source_id}"),
                    modulation_source_unavailable("Modulation source", Some(source_id)),
                    context,
                );
                continue;
            };
            let lfo_point_route =
                (destination_module, destination_param) == ("LFOPointModBus", "kParamValue");
            let lfo_point_bus = lfo_point_route
                .then_some(route.destination_instance)
                .flatten()
                .and_then(|bus| usize::try_from(bus).ok())
                .filter(|&bus| point_assignments.get(bus).is_some_and(Option::is_some));
            if lfo_point_route && lfo_point_bus.is_none() {
                diagnostics.record(
                    "mod-lfo-point:assignment",
                    "An LFO point route needs a valid point and axis assignment.",
                    context,
                );
                continue;
            }
            if lfo_point_route
                && (!source.can_modulate_lfo_rate()
                    || auxiliary.is_some_and(|source| !source.can_modulate_lfo_rate()))
            {
                diagnostics.record(
                    "mod-lfo-point:source-scope",
                    "An LFO point route needs global modulation sources.",
                    context,
                );
                continue;
            }
            let lfo_rate_route = matches!(
                (destination_module, destination_param),
                ("LFO", "kParamRate")
            );
            let lfo_rate_slot = lfo_rate_route
                .then_some(route.destination_instance)
                .flatten()
                .and_then(|slot| usize::try_from(slot).ok())
                .filter(|&slot| ModDestination::lfo_rate(slot).is_some());
            let lfo_control_route = matches!(
                (destination_module, destination_param),
                ("LFO", "kParamPhase" | "kParamSmooth" | "kParamDelay")
            );
            if lfo_control_route
                && (!source.can_modulate_lfo_rate()
                    || auxiliary.is_some_and(|source| !source.can_modulate_lfo_rate()))
            {
                diagnostics.record(
                    "mod-lfo-control:source-scope",
                    "Global LFO phase/smooth/delay routes need global modulation sources; the per-voice route is omitted.",
                    context,
                );
                continue;
            }
            let macro_value_route =
                (destination_module, destination_param) == ("Macro", "kParamValue");
            let needs_instance = lfo_rate_route
                || lfo_control_route
                || macro_value_route
                || destination_module == "RoutingSlot";
            let oscillator_control =
                oscillator_route_control(destination_module, destination_param);
            let wavetable_control =
                destination_module == "Oscillator" && destination_param == "kParamTablePos";
            let sample_warp_control =
                matches!(
                    destination_module,
                    "Oscillator" | "SampleOsc" | "MultiSampleOsc"
                ) && matches!(destination_param, "kParamWarp" | "kParamWarp2");
            let warp_only_wt = destination_module == "Oscillator"
                && matches!(destination_param, "kParamWarp" | "kParamWarp2");
            let sample_level = oscillator_slot.filter(|&index| {
                mapped_samples[index]
                    && source_mode.is_some_and(|kind| route.targets_sample_level(index, kind))
            });
            if matches!(destination_module, "Oscillator" | "WTOsc")
                && destination_param == "kParamPitchRatio"
            {
                diagnostics.record(
                    format!("mod-dest:{destination_module}.kParamPitchRatio"),
                    "Live ratio shaping requires the source oscillator's ratio control law; the saved note ratio is retained where supported.",
                    context,
                );
                continue;
            }
            let hz_slot = oscillator_slot.filter(|&slot| {
                family_matches
                    && matches!(destination_module, "Oscillator" | "WTOsc")
                    && destination_param == "kParamHzOffset"
                    && patch.note_ratio_pitch[slot].is_some()
            });
            let destination = if let Some(bus) = lfo_point_bus {
                Some(ModDestination::LfoPointBus(bus as u8))
            } else if let Some(slot) = hz_slot {
                Some(ModDestination::OscillatorHzOffset(slot as u8))
            } else if let Some(index) = sample_level {
                oscillator_level_destination(index as i64)
            } else {
                route
                    .destination_instance
                    .or_else(|| (!needs_instance).then_some(destination_instance))
                    .and_then(|instance| {
                        mod_destination(destination_module, instance, destination_param)
                    })
                    .filter(|destination| match destination {
                        ModDestination::FilterVariation => patch.filter_model.has_variation(),
                        ModDestination::Filter2Variation => patch.filter2_model.has_variation(),
                        _ => true,
                    })
                    .filter(|_| {
                        family_matches
                            && oscillator_slot.is_none_or(|index| {
                                (native_oscillators[index] && !is_sample_mode(destination_module))
                                    || (mapped_samples[index]
                                        && (oscillator_control.is_some_and(
                                            OscillatorRouteControl::supports_sample_layer,
                                        ) || sample_warp_control))
                            })
                            && (!wavetable_control
                                || source_mode.is_none_or(|kind| kind == "WTOsc"))
                            && (!warp_only_wt
                                || source_mode.is_none_or(|kind| {
                                    matches!(kind, "WTOsc" | "SampleOsc" | "MultiSampleOsc")
                                }))
                            && (!matches!(oscillator_control, Some(OscillatorRouteControl::Detune))
                                || source_mode == Some("WTOsc"))
                    })
            };
            let Some(destination) = destination else {
                diagnostics.record(
                    format!("mod-dest:{destination_module}.{destination_param}"),
                    format!(
                        "Modulation destination '{destination_module}.{destination_param}' has no equivalent control; the route is omitted."
                    ),
                    context,
                );
                continue;
            };
            let auxiliary_inverted = auxiliary.is_some() && inverted_auxiliary;
            let amount = if matches!(oscillator_control, Some(OscillatorRouteControl::Detune)) {
                let two_sided = bipolar
                    || mod_source_is_bipolar(source)
                    || auxiliary.is_some_and(mod_source_is_bipolar);
                let Some(depth) = oscillator_slot
                    .and_then(|index| detune_route_amount(oscillators[index], amount, two_sided))
                else {
                    diagnostics.record(
                        format!("mod-depth-unsupported:{destination_module}.{destination_param}"),
                        "The stored unison detune has no usable modulation range in OpenSynth; the route is omitted.",
                        context,
                    );
                    continue;
                };
                depth
            } else {
                amount.clamp(-1.0, 1.0)
            };
            let input_curves = std::array::from_fn(|index| {
                let control = ["kParamMainCurveData", "kParamAuxCurveData"][index];
                if (index == 1 && auxiliary.is_none()) || !flag(Some(route.row), control, false) {
                    return None;
                }
                let curve = route
                    .row
                    .get("flex")
                    .and_then(|curves| curves.get(index))
                    .and_then(mod_input_curve);
                let (kind, class, message) = if curve.is_some() {
                    (
                        ImportWarningKind::Approximation,
                        "mod-input-curve-segments",
                        "Modulation input uses the stored points with the native envelope bend law.",
                    )
                } else {
                    (
                        ImportWarningKind::Unsupported,
                        "mod-input-curve-unavailable",
                        "Modulation input curve exceeds the supported size or is malformed; the route uses an unshaped input.",
                    )
                };
                diagnostics.record(class, message, ImportContext { kind, ..context });
                curve
            });
            let curve_in = plain_num(Some(route.row), "kParamCurveIn")
                .map(|value| (value / 100.0).clamp(-1.0, 1.0))
                .unwrap_or(0.0);
            let aux_curve = if auxiliary.is_some() {
                plain_num(Some(route.row), "kParamAuxCurve")
                    .map(|value| (value / 100.0).clamp(-1.0, 1.0))
                    .unwrap_or(0.0)
            } else {
                0.0
            };
            let curve_out = plain_num(Some(route.row), "kParamCurveOut")
                .map(|value| (value / 100.0).clamp(-1.0, 1.0))
                .unwrap_or(0.0);
            let slew_up = plain_num(Some(route.row), "kParamSmoothRise")
                .map(mod_route_slew_seconds)
                .unwrap_or(0.0);
            let slew_down = plain_num(Some(route.row), "kParamSmoothFall")
                .map(mod_route_slew_seconds)
                .unwrap_or(0.0);
            let pitch_range = oscillator_control
                .and_then(OscillatorRouteControl::semitone_range)
                .unwrap_or_else(|| ModRoute::default().pitch_range);
            let pitch_step_semitones =
                if matches!(oscillator_control, Some(OscillatorRouteControl::Octave)) {
                    12.0
                } else {
                    0.0
                };
            let amount = match destination {
                ModDestination::FilterVariation => {
                    let f1_id = data
                        .get("VoiceFilter0")
                        .and_then(|m| plain_str(Some(m), "kParamType"))
                        .unwrap_or("");
                    amount * two_way_morph_variation_scale(f1_id)
                }
                ModDestination::Filter2Variation => {
                    let f2_id = data
                        .get("VoiceFilter1")
                        .and_then(|m| plain_str(Some(m), "kParamType"))
                        .unwrap_or("");
                    amount * two_way_morph_variation_scale(f2_id)
                }
                _ => amount,
            };
            let route = ModRoute {
                source,
                destination,
                // Center a unipolar input without doubling the fader sweep; the
                // engine's bipolar coordinate spans [-1, 1] while authored travel
                // is half-span on each side.
                amount: if bipolar
                    && !mod_source_is_bipolar(source)
                    && (macro_value_route
                        || input_curves[0].is_some()
                        || matches!(
                            destination,
                            ModDestination::OscillatorALevel
                                | ModDestination::OscillatorMix
                                | ModDestination::OscillatorCLevel
                                | ModDestination::NoiseLevel
                                | ModDestination::SubLevel
                                | ModDestination::FilterOutputLevel
                                | ModDestination::Filter2OutputLevel
                        )) {
                    amount * 0.5
                } else {
                    amount
                },
                bipolar,
                auxiliary,
                auxiliary_inverted,
                input_curves,
                curve_in,
                aux_curve,
                curve_out,
                slew_up,
                slew_down,
                pitch_range,
                pitch_step_semitones,
                ..ModRoute::default()
            };
            if macro_value_route && let Err(error) = macro_graph.try_add(route) {
                let (class, message) = match error {
                    MacroRouteError::PerVoiceSource => (
                        "mod-macro-value:source-scope",
                        "A shared macro needs global modulation sources; the per-voice route is omitted.",
                    ),
                    MacroRouteError::Cycle => (
                        "mod-macro-value:cycle",
                        "The macro route would form a feedback cycle; the other macro routes are retained.",
                    ),
                };
                diagnostics.record(class, message, context);
                continue;
            }
            if let Some(bus) = lfo_point_bus {
                patch.lfo_point_assignments[bus] = point_assignments[bus];
            }
            if let Some(slot) = lfo_rate_slot {
                let module = data.get(format!("LFO{slot}"));
                let rate_state = if lfo_sync(module) {
                    LfoRateState::SyncGrid(lfo_sync_grid(module))
                } else {
                    LfoRateState::NormalizedFree
                };
                patch.lfo_rate_states[slot] = Some(rate_state);
            }
            if let Some(message) = oscillator_control
                .map(OscillatorRouteControl::approximation)
                .or_else(|| {
                    matches!(
                        destination,
                        ModDestination::FilterOutputLevel | ModDestination::Filter2OutputLevel
                    )
                    .then_some("Filter output modulation uses the full squared wet-level fader range at full depth.")
                })
                .or_else(|| {
                    envelope_route_approximation(destination_module, destination_param)
                })
                .or_else(|| macro_value_route.then_some(
                    "Macro modulation adds the signed normalized depth to the shared macro value."
                ))
            {
                context.kind = ImportWarningKind::Approximation;
                diagnostics.record(
                    format!("mod-depth:{destination_module}.{destination_param}"),
                    message,
                    context,
                );
            }
            patch.mod_routes.push(route);
        }
        // Deliberately not mapped yet: additional per-route `kParamCurveIn/Out`,
        // slew (`kParamSmoothRise/Fall`), and `kParamDelayOffset`. The preset
        // file retains these controls when the patch uses neutral defaults.

        if enabled(noise, false)
            && let Some(oscillator) = noise
            && let Some(mode) = oscillator.get("NoiseOsc3")
            && let Some(raw) = mode
                .get("relativePathToNoiseSample")
                .and_then(Value::as_str)
            && !raw.trim().is_empty()
        {
            const NOISE_ASSET_SLOT: usize = 3;
            diagnostics.asset_slot = NOISE_ASSET_SLOT;
            let noise_routed = patch
                .mod_routes
                .iter()
                .any(|route| route.destination == ModDestination::NoiseLevel);
            diagnostics.required_assets[NOISE_ASSET_SLOT] =
                patch.noise_level != 0.0 || noise_routed;
            let context = ImportContext {
                kind: ImportWarningKind::MissingDependency,
                activity: if diagnostics.required_assets[NOISE_ASSET_SLOT] {
                    ImportActivity::Active
                } else {
                    ImportActivity::Inactive
                },
                scope: ImportScope::Oscillator,
            };
            if let Some(sample) = noise_sample_path(raw, content_root) {
                patch.noise_sample = Some(noise_sample_settings(sample, oscillator, mode));
                if plain_num(Some(mode), "kParamColor").is_some_and(|color| color != 0.5)
                    || plain_num(Some(mode), "kParamRandomPhase")
                        .is_some_and(|amount| amount != 0.0)
                {
                    diagnostics.record(
                        "noise-sample:playback-controls",
                        "Noise sample color and random start use approximate playback mappings.",
                        ImportContext {
                            kind: ImportWarningKind::Approximation,
                            ..context
                        },
                    );
                }
            } else {
                diagnostics.asset_failure(
                    "noise-sample:media",
                    format!("Noise sample '{raw}' is missing or outside the content folder; the noise source is silent."),
                    context,
                );
                patch.noise_level = 0.0;
                patch
                    .mod_routes
                    .retain(|route| route.destination != ModDestination::NoiseLevel);
            }
        }

        // ---- FX racks ----------------------------------------------------
        // Reserve a bus even when its base fader is at zero if a retained
        // voice route can supply a signal.
        let mut modulated_sends = [false; 2];
        for route in &patch.mod_routes {
            if let ModDestination::VoiceSend(target) = route.destination
                && route.amount != 0.0
            {
                modulated_sends[target.bus_index()] = true;
            }
        }
        patch.voice_fx_routing = import_voice_fx_routing(data, modulated_sends, diagnostics);
        patch.source_filter_routes = source_filter_routes(data, patch.voice_fx_routing.is_some());
        let imported_fx = import_fx(
            data,
            patch.voice_fx_routing.as_ref(),
            modulated_sends,
            content_root,
            diagnostics,
        );
        patch.fx_mod_routes =
            import_fx_mod_routes(data, &imported_fx, &available_path_outputs, diagnostics);
        patch.fx = imported_fx.modules;
        for route in &patch.fx_mod_routes {
            if let Some(module) = patch.fx.get_mut(route.fx_index)
                && matches!(
                    (module.fx_type, route.parameter),
                    (SynthFxType::Filter, FxParam::Cutoff)
                        | (
                            SynthFxType::Eq3,
                            FxParam::Freq1 | FxParam::Freq2 | FxParam::Gain1 | FxParam::Gain2
                        )
                )
            {
                module.filter_cutoff = RackFilterCutoff::FullRange;
            }
        }

        // ---- optional wavetable assets -----------------------------------
        // A keeps the legacy `custom_wavetable` slot; B and C get their own
        // tables. Sharing a path with A leaves the field empty, which makes the
        // engine fall back to A's table without duplicating samples.
        patch.sampler = sample_patch;

        let a_relative = wavetable_relative(mode_a);
        let b_relative = wavetable_relative(mode_b);
        let c_relative = wavetable_relative(mode_c);
        for route in &patch.mod_routes {
            match route.destination {
                ModDestination::OscillatorALevel => diagnostics.required_assets[0] = true,
                ModDestination::OscillatorMix => diagnostics.required_assets[1] = true,
                ModDestination::OscillatorCLevel => diagnostics.required_assets[2] = true,
                _ => {}
            }
        }
        // B and C use A's table when they have no separate table.
        diagnostics.required_assets[0] |= a_relative.is_some()
            && ((diagnostics.required_assets[1] && b_relative == a_relative)
                || (diagnostics.required_assets[2] && c_relative == a_relative));
        diagnostics.asset_slot = 0;
        patch.custom_wavetable = load_wavetable(
            content_root,
            mode_a,
            "oscillator A",
            oscillator_activity(osc_a, true),
            diagnostics,
        );
        diagnostics.asset_slot = 1;
        if b_relative != a_relative {
            patch.oscillator_b_wavetable = load_wavetable(
                content_root,
                mode_b,
                "oscillator B",
                oscillator_activity(osc_b, false),
                diagnostics,
            );
        }
        diagnostics.asset_slot = 2;
        if c_relative != a_relative {
            patch.oscillator_c_wavetable = load_wavetable(
                content_root,
                mode_c,
                "oscillator C",
                oscillator_activity(osc_c, false),
                diagnostics,
            );
        }

        patch
    }
}

fn read_u32(bytes: &[u8], offset: &mut usize) -> Result<u32, String> {
    let end = offset
        .checked_add(4)
        .ok_or_else(|| "Preset offset overflow".to_string())?;
    let slice = bytes
        .get(*offset..end)
        .ok_or_else(|| "Preset is truncated".to_string())?;
    *offset = end;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

#[cfg(test)]
fn json_to_cbor(value: Value) -> ciborium::value::Value {
    use ciborium::value::Value as C;
    match value {
        Value::Null => C::Null,
        Value::Bool(value) => C::Bool(value),
        Value::Number(value) => {
            if let Some(value) = value.as_i64() {
                C::Integer(value.into())
            } else if let Some(value) = value.as_u64() {
                C::Integer(value.into())
            } else {
                C::Float(value.as_f64().unwrap_or(0.0))
            }
        }
        Value::String(value) => C::Text(value),
        Value::Array(values) => C::Array(values.into_iter().map(json_to_cbor).collect()),
        Value::Object(object) => C::Map(
            object
                .into_iter()
                .map(|(key, value)| (C::Text(key), json_to_cbor(value)))
                .collect(),
        ),
    }
}

fn cbor_to_json(value: &ciborium::value::Value) -> Value {
    use ciborium::value::Value as C;
    match value {
        C::Null => Value::Null,
        C::Bool(value) => Value::Bool(*value),
        C::Integer(value) => {
            let number = i128::from(*value);
            if number >= i64::MIN as i128 && number <= i64::MAX as i128 {
                json!(number as i64)
            } else {
                json!(number.to_string())
            }
        }
        C::Float(value) => json!(value),
        C::Text(value) => json!(value),
        C::Bytes(value) => Value::Array(value.iter().map(|byte| json!(byte)).collect()),
        C::Array(values) => Value::Array(values.iter().map(cbor_to_json).collect()),
        C::Map(entries) => {
            let mut object = serde_json::Map::new();
            for (key, value) in entries {
                let key = match key {
                    C::Text(text) => text.clone(),
                    other => format!("{other:?}"),
                };
                object.insert(key, cbor_to_json(value));
            }
            Value::Object(object)
        }
        C::Tag(_, value) => cbor_to_json(value),
        _ => Value::Null,
    }
}

fn plain_num(module: Option<&Value>, key: &str) -> Option<f64> {
    module
        .and_then(|module| module.get("plainParams"))
        .and_then(|params| params.get(key))
        .and_then(Value::as_f64)
}

/// CBOR integers become JSON integers, but a hand-written or reserialized tree
/// may store IDs as floats; accept both.
fn number_as_i64(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_f64().map(|number| number.round() as i64))
}

fn plain_str<'a>(module: Option<&'a Value>, key: &str) -> Option<&'a str> {
    module
        .and_then(|module| module.get("plainParams"))
        .and_then(|params| params.get(key))
        .and_then(Value::as_str)
}

fn flag(module: Option<&Value>, key: &str, fallback: bool) -> bool {
    plain_num(module, key)
        .map(|value| value >= 0.5)
        .unwrap_or(fallback)
}

fn enabled(module: Option<&Value>, fallback: bool) -> bool {
    flag(module, "kParamEnable", fallback)
}

fn osc_mode<'a>(oscillator: Option<&'a Value>, index: usize) -> Option<(&'static str, &'a Value)> {
    static EMPTY_MODE: Value = Value::Null;
    const KINDS: [&str; 7] = [
        "WTOsc",
        "SampleOsc",
        "MultiSampleOsc",
        "GranularOsc",
        "SpectralOsc",
        "NoiseOsc",
        "SubOsc",
    ];
    let oscillator = oscillator?;
    // the preset keeps an inactive mode object for every oscillator family
    // (`plainParams: "default"`). The active family is recorded in the
    // oscillator's top-level `kParamType`; when that key is absent, score the
    // individual mode objects instead of assuming WTOsc comes first.
    let declared = plain_str(Some(oscillator), "kParamType").and_then(|kind| {
        let kind = match kind {
            "kOsc_Wavetable" => "WTOsc",
            "kOsc_Sample" => "SampleOsc",
            "kOsc_MultiSample" => "MultiSampleOsc",
            "kOsc_Granular" => "GranularOsc",
            "kOsc_Spectral" => "SpectralOsc",
            "kOsc_Noise" => "NoiseOsc",
            "kOsc_Sub" => "SubOsc",
            _ => return None,
        };
        KINDS.iter().copied().find(|candidate| *candidate == kind)
    });
    if let Some(declared) = declared {
        let key = format!("{declared}{index}");
        // Missing sample state leaves this slot unresolved. A populated but
        // inactive wavetable module cannot stand in for a declared sample.
        if is_sample_mode(declared) {
            return Some((declared, oscillator.get(&key).unwrap_or(&EMPTY_MODE)));
        }
        if let Some(module) = oscillator.get(&key)
            && mode_score(module) > 0
        {
            return Some((declared, module));
        }
    }
    let mut best: Option<(&'static str, &'a Value, u8)> = None;
    for kind in KINDS {
        let key = format!("{kind}{index}");
        let Some(module) = oscillator.get(&key) else {
            continue;
        };
        let score = mode_score(module);
        let replace = match best {
            None => true,
            Some((_, _, best_score)) => score > best_score,
        };
        if replace {
            best = Some((kind, module, score));
        }
    }
    // Preserve the old "first present mode" behavior when every object is
    // marked default; the caller maps it at zero level anyway.
    let (kind, module, _) = best?;
    Some((kind, module))
}

fn is_sample_mode(module: &str) -> bool {
    matches!(module, "SampleOsc" | "MultiSampleOsc")
}

fn mode_score(mode: &Value) -> u8 {
    let Some(object) = mode.as_object() else {
        return 0;
    };
    let has_content = object.iter().any(|(key, value)| {
        key != "plainParams" && !value.is_null() && value.as_str() != Some("default")
    });
    if has_content {
        return 3;
    }
    match object.get("plainParams") {
        Some(Value::Object(params)) if !params.is_empty() => 2,
        Some(Value::Object(_)) => 1,
        Some(Value::String(text)) if text != "default" => 2,
        Some(Value::Null) | None => 1,
        _ => 0,
    }
}

fn osc_level(module: Option<&Value>, fallback: f64) -> f64 {
    osc_level_enabled(module, true, fallback)
}

/// Level for an oscillator whose enable flag has its own the preset default. Slot 0
/// defaults to enabled; every other slot defaults to disabled.
fn osc_level_enabled(module: Option<&Value>, enabled_by_default: bool, fallback: f64) -> f64 {
    if !enabled(module, enabled_by_default) {
        return 0.0;
    }
    plain_num(module, "kParamVolume")
        .unwrap_or(fallback)
        .clamp(0.0, 1.0)
}

/// Octave, semitone, coarse pitch, and fine tuning are independent additive
/// offsets in equal temperament; summing them preserves stacked transpositions.
fn oscillator_tune_cents(module: Option<&Value>) -> f64 {
    let octave = plain_num(module, "kParamOctave").unwrap_or(0.0);
    let pitch = plain_num(module, "kParamPitch").unwrap_or(0.0);
    let coarse = plain_num(module, "kParamCoarsePit")
        .or_else(|| plain_num(module, "kParamCoarse"))
        .unwrap_or(0.0);
    let fine = plain_num(module, "kParamFine").unwrap_or(0.0);
    octave * 1200.0 + (pitch + coarse) * 100.0 + fine
}

/// Append a the preset sample/multisample slot to the patch's sampler layer.
/// Returns whether the slot was mapped. A slot that cannot be mapped is left
/// silent by the caller; it is never replaced by a default wavetable.
#[allow(clippy::too_many_arguments)]
fn add_sample_layer(
    target: &mut Option<SamplerPatch>,
    kind: &str,
    mode: &Value,
    oscillator: Option<&Value>,
    slot: OscillatorSlot,
    label: &str,
    content_root: Option<&Path>,
    diagnostics: &mut ImportDiagnostics,
) -> bool {
    let Some(mut layer) =
        sample_layer_patch(kind, mode, oscillator, content_root, label, diagnostics)
    else {
        return false;
    };
    // Keep the decoded channels. Summing them here destroys stereo images
    // and can cancel a region entirely when its channels have opposite signs.
    // the preset's `amp_veltrack` is an exponent, not linear SFZ tracking.
    layer.velocity_curve = VelocityCurve::Preset;
    let missing_dependency = ImportContext {
        kind: ImportWarningKind::MissingDependency,
        activity: ImportActivity::Active,
        scope: ImportScope::Oscillator,
    };
    for missing in &layer.missing_samples {
        diagnostics.asset_failure(
            format!("sample:{label}:missing-media"),
            format!(
                "{label} could not find '{}'; the corresponding zone is silent.",
                missing.sample
            ),
            missing_dependency,
        );
    }
    if layer.regions.is_empty() {
        if layer.missing_samples.is_empty() {
            diagnostics.asset_failure(
                format!("sample:{label}:regions"),
                format!("{label} has no playable sample zones; the oscillator is silent."),
                ImportContext {
                    kind: ImportWarningKind::Unsupported,
                    ..missing_dependency
                },
            );
        }
        return false;
    }
    let tune = oscillator_tune_cents(oscillator);
    let unison = osc_unison(oscillator);
    let unison_detune = osc_detune(oscillator);
    let unison_width = osc_width(oscillator);
    // The tagged mixer applies the oscillator level to this fixed sample gain.
    let gain = if kind == "MultiSampleOsc" {
        MULTISAMPLE_LEVEL_GAIN
    } else {
        SAMPLE_OSCILLATOR_LEVEL_GAIN
    };
    for region in &mut layer.regions {
        region.oscillator_slot = Some(slot);
        region.gain *= gain;
        region.tune_cents += tune;
        region.unison = unison.max(1) as u32;
        region.unison_detune_cents = unison_detune;
        region.unison_width = unison_width;
    }
    for diagnostic in &layer.diagnostics {
        diagnostics.warn(
            sample_diagnostic_class(label, diagnostic),
            diagnostic.clone(),
        );
    }
    let target = target.get_or_insert_with(SamplerPatch::default);
    target.mono |= layer.mono;
    target.velocity_curve = layer.velocity_curve;
    if target.sfz.is_none() {
        target.sfz = layer.sfz.take();
    }
    target.regions.extend(layer.regions);
    target.missing_samples.extend(layer.missing_samples);
    target.diagnostics.extend(layer.diagnostics);
    true
}

/// Group SFZ diagnostics by opcode ("unsupported opcode 'x'") or by source, so
/// a preset scan counts opcode classes rather than line numbers.
fn sample_diagnostic_class(label: &str, diagnostic: &str) -> String {
    if let Some(rest) = diagnostic.split_once("unsupported opcode '") {
        let opcode = rest.1.split('\'').next().unwrap_or("unknown");
        return format!("sample-sfz-opcode:{opcode}");
    }
    format!("sample:{label}:sfz")
}

/// An empty legacy field must not mask the file reference on newer modules.
fn sample_reference(mode: &Value) -> Option<&str> {
    ["samplePath", "samplePathRelative"]
        .into_iter()
        .find_map(|key| {
            mode.get(key)?
                .as_str()
                .filter(|path| !path.trim().is_empty())
        })
}

/// Resolve the file-backed source shared by the granular and spectral modes.
/// Returns the sample path, root note, base trim start (seconds), and total duration (seconds).
fn source_asset(
    kind: &str,
    mode: &Value,
    content_root: Option<&Path>,
    label: &str,
    diagnostics: &mut ImportDiagnostics,
) -> Option<(PathBuf, f64, f64, f64)> {
    let raw = sample_reference(mode);
    let Some(raw) = raw else {
        if mode.get("embedded_audio").is_some() {
            diagnostics.missing_source(
                format!("oscillator:{kind}"),
                format!(
                    "{label} {kind} uses embedded_audio; only file-backed sources are supported"
                ),
            );
        } else {
            // An empty unassigned slot has no file reference to load; silence
            // just this oscillator with an advisory warning instead of failing the preset.
            diagnostics.record(
                format!("oscillator:{kind}"),
                format!("{label} {kind} has no assigned sample; the oscillator is silent."),
                ImportContext {
                    kind: ImportWarningKind::Approximation,
                    activity: ImportActivity::Inactive,
                    scope: ImportScope::Oscillator,
                },
            );
        }
        return None;
    };
    let roots = sample_search_roots(content_root, None);
    let Some(sample) = resolve_sample_path(raw, &roots).filter(|path| path.is_file()) else {
        diagnostics.asset_failure(
            format!("oscillator:{kind}"),
            format!("{label} could not find '{raw}' under the preset content folder; the oscillator is silent."),
            ImportContext {
                kind: ImportWarningKind::MissingDependency,
                activity: ImportActivity::Unknown,
                scope: ImportScope::Oscillator,
            },
        );
        return None;
    };
    let root_note = mode.get("baseNote").and_then(number_as_i64).unwrap_or(60) as f64;
    let rate = mode
        .get("sampleRate")
        .and_then(number_as_i64)
        .unwrap_or(44_100)
        .max(1) as f64;
    let trim_head = mode
        .get("trimHead")
        .and_then(number_as_i64)
        .unwrap_or(0)
        .max(0) as f64
        / rate;
    let duration = mode
        .get("numFrames")
        .and_then(number_as_i64)
        .filter(|&frames| frames > 0)
        .map(|frames| frames as f64 / rate)
        .unwrap_or(1.0);
    Some((sample, root_note, trim_head, duration))
}

/// Resolve playhead position, loop window, scan speed (source durations/sec),
/// and pitch tracking shared by `GranularOsc` and `SpectralOsc`.
fn source_playhead_settings(
    mode: &Value,
    oscillator: Option<&Value>,
    trim_head: f64,
    duration: f64,
) -> (f64, f64, f64, bool, f64, bool) {
    let params = Some(mode);
    let start_pct = plain_num(params, "kParamStart")
        .or_else(|| plain_num(params, "kParamPosition"))
        .or_else(|| plain_num(oscillator, "kParamStart"))
        .or_else(|| plain_num(oscillator, "kParamPosition"))
        .unwrap_or(0.0)
        .clamp(0.0, 100.0)
        / 100.0;
    let position = (trim_head + start_pct * (duration - trim_head).max(0.0))
        .clamp(0.0, oc_device_schema::granular::POSITION.max);
    let loop_mode =
        plain_str(params, "kParamLoopMode").or_else(|| plain_str(oscillator, "kParamLoopMode"));
    let (loop_start, loop_end, ping_pong) = match loop_mode {
        Some("kForward") | Some("kPingPong") => {
            let ls = plain_num(params, "kParamLoopStart")
                .or_else(|| plain_num(oscillator, "kParamLoopStart"))
                .unwrap_or(0.0)
                .clamp(0.0, 100.0)
                / 100.0;
            let le = plain_num(params, "kParamLoopEnd")
                .or_else(|| plain_num(oscillator, "kParamLoopEnd"))
                .unwrap_or(100.0)
                .clamp(0.0, 100.0)
                / 100.0;
            let span = (duration - trim_head).max(0.0);
            (
                (trim_head + ls * span).clamp(0.0, oc_device_schema::granular::POSITION.max),
                (trim_head + le * span).clamp(0.0, oc_device_schema::granular::POSITION.max),
                loop_mode == Some("kPingPong"),
            )
        }
        _ => (0.0, 0.0, false),
    };
    let manual = flag(
        params,
        "kParamManualPositionMode",
        flag(oscillator, "kParamManualPositionMode", false),
    );
    // `kParamScanRate` is a percentage of real-time speed (100% = 1.0x real time);
    // divide by source duration to convert into source durations per second.
    let scan_rate = if manual || duration <= 1e-4 {
        0.0
    } else {
        let pct = plain_num(params, "kParamScanRate")
            .or_else(|| plain_num(oscillator, "kParamScanRate"))
            .unwrap_or(100.0);
        ((pct / 100.0) / duration).clamp(
            oc_device_schema::granular::SCAN_RATE.min,
            oc_device_schema::granular::SCAN_RATE.max,
        )
    };
    let pitch_track = flag(
        oscillator,
        "kParamPitchTrack",
        flag(params, "kParamPitchTrack", true),
    );
    (
        position,
        loop_start,
        loop_end,
        ping_pong,
        scan_rate,
        pitch_track,
    )
}

/// Source gain calibration: combine the sample-oscillator level factor (+6.02 dB
/// Per-source dB trim stored in `mode.gain` (Granular and Spectral oscillators
/// already render at unity reference level without `SAMPLE_OSCILLATOR_LEVEL_GAIN`).
fn source_calibration_gain(mode: &Value) -> f64 {
    let db = mode
        .get("gain")
        .and_then(Value::as_f64)
        .filter(|value| value.is_finite())
        .unwrap_or(0.0)
        .clamp(-48.0, 18.0);
    10.0_f64.powf(db / 20.0).clamp(0.0, 16.0)
}

fn grain_window(name: Option<&str>) -> GrainWindow {
    match name {
        Some("kWindowExpDec") => GrainWindow::ExpDec,
        Some("kWindowTriangle") => GrainWindow::Triangle,
        Some("kWindowBlackmanHarris") => GrainWindow::BlackmanHarris,
        Some("kWindowGaussian") => GrainWindow::Gaussian,
        Some("kWindowTukey") => GrainWindow::Tukey,
        _ => GrainWindow::Hann,
    }
}

fn percent_param(params: Option<&Value>, key: &str) -> f64 {
    (plain_num(params, key).unwrap_or(0.0) / 100.0).clamp(0.0, 1.0)
}

fn granular_patch(
    kind: &str,
    mode: &Value,
    oscillator: Option<&Value>,
    content_root: Option<&Path>,
    label: &str,
    seed: u64,
    diagnostics: &mut ImportDiagnostics,
) -> Option<GranularPatch> {
    let (sample, root_note, trim_head, duration) =
        source_asset(kind, mode, content_root, label, diagnostics)?;
    let params = Some(mode);
    let (position, loop_start, loop_end, ping_pong, scan_rate, pitch_track) =
        source_playhead_settings(mode, oscillator, trim_head, duration);
    let gain = source_calibration_gain(mode);
    let present = |key: &str| {
        mode.get("plainParams")
            .and_then(|params| params.get(key))
            .is_some()
    };
    if present("kParamWarpMenu")
        || present("kParamWarpMenu2")
        || present("kParamRandomWarp")
        || present("kParamRandomWarp2")
    {
        diagnostics.warn(
            "granular:warp",
            format!("{label} GranularOsc grain warp has no engine equivalent"),
        );
    }
    if present("kParamDensityMode")
        && plain_str(params, "kParamDensityMode") != Some("kDensityFree")
    {
        diagnostics.warn(
            "granular:density-mode",
            format!("{label} GranularOsc tempo-synced density renders as free grains/second"),
        );
    }
    if present("kParamLengthMode") {
        diagnostics.warn(
            "granular:length-mode",
            format!("{label} GranularOsc grain-length mode renders as a fixed length"),
        );
    }
    if present("kParamUnisonTrigPattern") {
        diagnostics.warn(
            "granular:unison-trigger",
            format!("{label} GranularOsc unison trigger pattern is not modelled"),
        );
    }
    if present("kParamRandomWindowSkew") || present("kParamRandomWindowAmount") {
        diagnostics.warn(
            "granular:random-window",
            format!("{label} GranularOsc per-grain window randomisation is not modelled"),
        );
    }
    if present("kParamYAxisAssignment") {
        diagnostics.warn(
            "granular:y-axis",
            format!("{label} GranularOsc Y-axis assignment is UI state only"),
        );
    }
    if mode.get("edgeFadeMs").is_some() {
        diagnostics.warn(
            "granular:edge-fade",
            format!("{label} GranularOsc edge fade is applied by the grain window"),
        );
    }
    // Defaults when the preset leaves the control at its factory value.
    let density = plain_num(params, "kParamDensity")
        .unwrap_or(oc_device_schema::granular::DENSITY.default)
        .clamp(
            oc_device_schema::granular::DENSITY.min,
            oc_device_schema::granular::DENSITY.max,
        );
    let grain_length = plain_num(params, "kParamGrainLength")
        .unwrap_or(oc_device_schema::granular::LENGTH.default)
        .clamp(
            oc_device_schema::granular::LENGTH.min,
            oc_device_schema::granular::LENGTH.max,
        );
    Some(GranularPatch {
        channel_mode: Default::default(),
        pitch_mode: Default::default(),
        read_mode: Default::default(),
        loop_grains: false,
        envelope: None,
        sample,
        root_note,
        density,
        grain_length,
        position,
        loop_start,
        loop_end,
        ping_pong,
        scan_rate,
        window: grain_window(plain_str(params, "kParamWindowShape")),
        window_param: plain_num(params, "kParamWindowParam")
            .map(|value| (value / 100.0).clamp(0.0, 1.0))
            .unwrap_or(0.5),
        window_skew: (plain_num(params, "kParamWindowSkew").unwrap_or(0.0) / 100.0)
            .clamp(-1.0, 1.0),
        random_offset: percent_param(params, "kParamRandomOffset"),
        random_length: percent_param(params, "kParamRandomGrainLength"),
        random_pitch: plain_num(params, "kParamRandomPitch")
            .unwrap_or(oc_device_schema::granular::RANDOM_PITCH.default)
            .clamp(
                oc_device_schema::granular::RANDOM_PITCH.min,
                oc_device_schema::granular::RANDOM_PITCH.max,
            ),
        random_direction: percent_param(params, "kParamRandomDir"),
        random_pan: percent_param(params, "kParamRandomPan"),
        random_gain: percent_param(params, "kParamRandomGain"),
        reverse: false,
        pitch_track,
        gain,
        seed,
    })
}

fn spectral_warp(name: &str) -> Option<SpectralWarp> {
    Some(match name {
        "kSpectralComb" => SpectralWarp::Comb,
        "kGate" => SpectralWarp::Gate,
        "kSmear" => SpectralWarp::Smear,
        "kSpread" => SpectralWarp::Spread,
        "kDetune" => SpectralWarp::Detune,
        // Both names scale the frequency axis, so both use the pitch warp.
        "kSpectralPitchShift" | "kSpectralShift" => SpectralWarp::PitchShift,
        "kAddharmonics" => SpectralWarp::AddHarmonics,
        "kAddsubharmonics" => SpectralWarp::AddSubharmonics,
        "kShepardFilter" | "kShepardNarrow" => SpectralWarp::Shepard,
        "kPeakOctaveUp" | "kPeakOctaveDown" | "kPeakHarmUp" | "kPeakHarmDown" => {
            SpectralWarp::PeakShift
        }
        "kMirror" => SpectralWarp::Mirror,
        "kSpectralPhaseTwist" => SpectralWarp::PhaseTwist,
        "kFilterLPF" => SpectralWarp::FilterLpf,
        "kFilterHPF" => SpectralWarp::FilterHpf,
        "kSelfPD" => SpectralWarp::SelfPd,
        _ => return None,
    })
}

fn spectral_patch(
    kind: &str,
    mode: &Value,
    oscillator: Option<&Value>,
    content_root: Option<&Path>,
    label: &str,
    seed: u64,
    diagnostics: &mut ImportDiagnostics,
) -> Option<SpectralPatch> {
    let (sample, root_note, trim_head, duration) =
        source_asset(kind, mode, content_root, label, diagnostics)?;
    let params = Some(mode);
    let (position, loop_start, loop_end, ping_pong, scan_rate, pitch_track) =
        source_playhead_settings(mode, oscillator, trim_head, duration);
    let gain = source_calibration_gain(mode);
    let mut warp_slot = |menu: &str, amount: &str, var: &str| -> (SpectralWarp, f64, f64) {
        let name = plain_str(params, menu);
        let Some(name) = name else {
            return (SpectralWarp::Off, 0.0, 0.0);
        };
        match spectral_warp(name) {
            Some(warp) => {
                let amount = plain_num(params, amount).unwrap_or(0.0).clamp(0.0, 1.0);
                let var = plain_num(params, var).map(normalize_percent).unwrap_or(0.0);
                (warp, amount, var)
            }
            None => {
                diagnostics.warn(
                    format!("spectral:warp:{name}"),
                    format!("{label} SpectralOsc warp '{name}' has no spectral-engine mapping"),
                );
                (SpectralWarp::Off, 0.0, 0.0)
            }
        }
    };
    let (warp, morph, warp_var) = warp_slot("kParamWarpMenu", "kParamWarp", "kParamWarpVar");
    let (warp2, morph2, warp2_var) = warp_slot("kParamWarpMenu2", "kParamWarp2", "kParamWarpVar2");
    let flex_curve = mode
        .get("flex")
        .filter(|flex| flex.as_object().is_some_and(|obj| !obj.is_empty()))
        .and_then(|flex| {
            let curve = mod_input_curve(flex);
            if curve.is_none() {
                diagnostics.warn(
                    "spectral:flex",
                    format!("{label} SpectralOsc custom spectral filter curve is not modelled"),
                );
            }
            curve
        });
    // Spectral filter mix blends dry and wet spectral filter EQ / shift bins.
    // An omitted mix defaults to 0.0 (unshifted dry pass-through); `baseDetune`
    // tunes the source's root note independently of `filter_mix`.
    let filter_mix = plain_num(params, "kParamSpecFltWetDry")
        .unwrap_or(0.0)
        .clamp(0.0, 100.0)
        / 100.0;
    let base_detune_semitones = plain_num(Some(mode), "baseDetune").unwrap_or(0.0) / 100.0;
    let bend = plain_num(params, "kParamSpecFltShift").unwrap_or(0.0);
    Some(SpectralPatch {
        sample,
        root_note: (root_note - base_detune_semitones).clamp(0.0, 127.0),
        position,
        loop_start,
        loop_end,
        ping_pong,
        scan_rate,
        pitch_track,
        warp,
        morph,
        warp_var,
        warp2,
        morph2,
        warp2_var,
        bend: bend.clamp(-48.0, 48.0),
        filter_mix,
        phase_lock: if flag(params, "kParamPhaseLock", false) {
            1.0
        } else {
            0.0
        },
        transients: flag(params, "kParamTransients", false),
        low_hz: plain_num(params, "kParamFreqLo")
            .unwrap_or(20.0)
            .clamp(0.0, 24_000.0),
        high_hz: plain_num(params, "kParamFreqHi")
            .unwrap_or(20_000.0)
            .clamp(0.0, 24_000.0),
        band_smooth: flag(params, "kParamLoHiIsSmooth", false),
        flex_curve,
        gain,
        seed,
    })
}

fn apply_multisample_overrides(patch: &mut SamplerPatch, mode: &Value) {
    let params = Some(mode);
    let env_override = flag(params, "kParamEnvOverride", false);
    let vel_override = flag(params, "kParamVelTrackOverride", false);
    let attack = plain_num(params, "kParamEnvAttack").map(|v| v.clamp(0.0, 10.0));
    let decay = plain_num(params, "kParamEnvDecay").map(|v| v.clamp(0.0, 32.0));
    let sustain = plain_num(params, "kParamEnvSustain").map(|v| v.clamp(0.0, 1.0));
    let release = plain_num(params, "kParamEnvRelease").map(|v| v.clamp(0.0, 20.0));
    let vel_track = plain_num(params, "kParamVelTrack").map(|v| v.clamp(0.0, 100.0));
    for region in &mut patch.regions {
        if env_override {
            if let Some(a) = attack {
                region.ampeg.attack = a;
            }
            if let Some(d) = decay {
                region.ampeg.decay = d;
            }
            if let Some(s) = sustain {
                region.ampeg.sustain = s;
            }
            if let Some(r) = release {
                region.ampeg.release = r;
            }
        }
        if vel_override && let Some(v) = vel_track {
            region.amp_veltrack = v;
        }
    }
}

fn sample_layer_patch(
    kind: &str,
    mode: &Value,
    oscillator: Option<&Value>,
    content_root: Option<&Path>,
    label: &str,
    diagnostics: &mut ImportDiagnostics,
) -> Option<SamplerPatch> {
    let missing_dependency = ImportContext {
        kind: ImportWarningKind::MissingDependency,
        activity: ImportActivity::Active,
        scope: ImportScope::Oscillator,
    };
    match kind {
        "MultiSampleOsc" => {
            let relative = mode
                .get("sfzPathRelative")
                .and_then(Value::as_str)
                .filter(|path| !path.trim().is_empty());
            let roots = sample_search_roots(content_root, relative);
            if let Some(text) = mode.get("embedded_sfz").and_then(Value::as_str) {
                let mut patch = patch_from_sfz_text(text, &roots);
                apply_multisample_overrides(&mut patch, mode);
                return Some(patch);
            }
            let Some(relative) = relative else {
                diagnostics.asset_failure(
                    format!("sample:{label}:path"),
                    format!("{label} has no multisample map; the oscillator is silent."),
                    missing_dependency,
                );
                return None;
            };
            let relative = relative.replace('\\', "/");
            for root in &roots {
                let path = root.join(&relative);
                if path.is_file() {
                    return match patch_from_sfz_file(&path, &roots) {
                        Ok(mut patch) => {
                            apply_multisample_overrides(&mut patch, mode);
                            Some(patch)
                        }
                        Err(error) => {
                            diagnostics.asset_failure(
                                format!("sample:{label}:sfz"),
                                format!("{label} could not read the multisample map: {error}"),
                                ImportContext {
                                    kind: ImportWarningKind::Unsupported,
                                    ..missing_dependency
                                },
                            );
                            None
                        }
                    };
                }
            }
            diagnostics.asset_failure(
                format!("sample:{label}:path"),
                format!(
                    "{label} could not find the multisample map '{relative}'; the oscillator is silent."
                ),
                missing_dependency,
            );
            None
        }
        "SampleOsc" => {
            if let Some(text) = mode.get("embedded_sfz").and_then(Value::as_str) {
                let roots = sample_search_roots(content_root, None);
                return Some(patch_from_sfz_text(text, &roots));
            }
            // the preset stores file-backed sample slots as `samplePathRelative`
            // (relative to the preset root); the older `samplePath` is still
            // accepted when it appears.
            let raw = sample_reference(mode);
            let Some(raw) = raw else {
                if mode.get("embedded_audio").is_some() {
                    diagnostics.asset_failure(
                        format!("sample:{label}:embedded-audio"),
                        format!("{label} uses embedded audio; the oscillator requires a separate sample file."),
                        ImportContext { kind: ImportWarningKind::Unsupported, ..missing_dependency },
                    );
                } else {
                    diagnostics.record(
                        format!("sample:{label}:path"),
                        format!("{label} has no assigned sample; the oscillator is silent."),
                        ImportContext {
                            kind: ImportWarningKind::Approximation,
                            activity: ImportActivity::Inactive,
                            scope: ImportScope::Oscillator,
                        },
                    );
                }
                return None;
            };
            let roots = sample_search_roots(content_root, None);
            let Some(sample) = resolve_sample_path(raw, &roots).filter(|path| path.is_file())
            else {
                diagnostics.asset_failure(
                    format!("sample:{label}:path"),
                    format!("{label} could not find sample '{raw}'; the oscillator is silent."),
                    missing_dependency,
                );
                return None;
            };
            let root_note = mode.get("baseNote").and_then(number_as_i64).unwrap_or(60) as f64;
            let params = Some(mode);
            let num_frames = mode
                .get("numFrames")
                .and_then(number_as_i64)
                .unwrap_or(0)
                .max(0) as u64;
            let trim_head = mode
                .get("trimHead")
                .and_then(number_as_i64)
                .unwrap_or(0)
                .max(0) as u64;
            let trim_tail = mode
                .get("trimTail")
                .and_then(number_as_i64)
                .unwrap_or(0)
                .max(0) as u64;
            let loop_mode = match plain_str(params, "kParamLoopMode")
                .or_else(|| plain_str(oscillator, "kParamLoopMode"))
            {
                Some("kForward") => LoopMode::LoopContinuous,
                Some("kPingPong") => LoopMode::LoopPingPong,
                Some("kTailed") => LoopMode::LoopSustain,
                _ => LoopMode::NoLoop,
            };
            let (offset, end, loop_start, loop_end) = if num_frames > 0 {
                let eff_end = num_frames.saturating_sub(trim_tail);
                let span = eff_end.saturating_sub(trim_head) as f64;
                let start_pct = plain_num(params, "kParamStart")
                    .or_else(|| plain_num(oscillator, "kParamStart"))
                    .unwrap_or(0.0)
                    .clamp(0.0, 100.0)
                    / 100.0;
                let end_pct = plain_num(params, "kParamEnd")
                    .or_else(|| plain_num(oscillator, "kParamEnd"))
                    .unwrap_or(100.0)
                    .clamp(0.0, 100.0)
                    / 100.0;
                let offset_frame = trim_head + (start_pct * span).round() as u64;
                let end_frame = trim_head + (end_pct * span).round() as u64;
                let (loop_start, loop_end) = if loop_mode != LoopMode::NoLoop {
                    let ls_pct = plain_num(params, "kParamLoopStart")
                        .or_else(|| plain_num(oscillator, "kParamLoopStart"))
                        .unwrap_or(0.0)
                        .clamp(0.0, 100.0)
                        / 100.0;
                    let le_pct = plain_num(params, "kParamLoopEnd")
                        .or_else(|| plain_num(oscillator, "kParamLoopEnd"))
                        .unwrap_or(100.0)
                        .clamp(0.0, 100.0)
                        / 100.0;
                    let ls = trim_head + (ls_pct * span).round() as u64;
                    let le = trim_head + (le_pct * span).round() as u64;
                    if le > ls {
                        (Some(ls), Some(le))
                    } else {
                        (None, None)
                    }
                } else {
                    (None, None)
                };
                (
                    (offset_frame > 0).then_some(offset_frame),
                    (end_frame < num_frames && end_frame > offset_frame).then_some(end_frame),
                    loop_start,
                    loop_end,
                )
            } else {
                ((trim_head > 0).then_some(trim_head), None, None, None)
            };
            let pitch_track = flag(
                oscillator,
                "kParamPitchTrack",
                flag(params, "kParamPitchTrack", true),
            );
            Some(SamplerPatch {
                regions: vec![SampleRegion {
                    sample,
                    oscillator_slot: None,
                    lokey: 0,
                    hikey: 127,
                    lovel: 0,
                    hivel: 127,
                    pitch_keycenter: root_note,
                    loop_start,
                    loop_end,
                    loop_crossfade: 0.0,
                    loop_mode,
                    offset,
                    end,
                    tune_cents: 0.0,
                    gain: 1.0,
                    amp_veltrack: 100.0,
                    amp_keytrack: 0.0,
                    amp_keycenter: 60.0,
                    pan: 0.0,
                    seq_position: None,
                    seq_length: None,
                    group: None,
                    off_by: None,
                    unison: 1,
                    unison_detune_cents: 0.0,
                    unison_width: 0.0,
                    pitch_track,
                    ampeg: AmpEnvelope::default(),
                }],
                sfz: None,
                ..SamplerPatch::default()
            })
        }
        _ => None,
    }
}

fn log_unsupported_oscillator(
    kind: &str,
    slot: usize,
    level: f64,
    diagnostics: &mut ImportDiagnostics,
) {
    diagnostics.warn(
        format!("oscillator:{kind}"),
        format!("{kind}{slot} has no sampler mapping; oscillator level set to 0 (was {level:.3})"),
    );
}

fn noise_sample_path(raw: &str, content_root: Option<&Path>) -> Option<PathBuf> {
    use std::path::Component;

    let normalized = raw.trim().replace('\\', "/");
    let relative = normalized.strip_prefix('/').unwrap_or(&normalized);
    let path = Path::new(relative);
    if relative.is_empty()
        || relative.contains(':')
        || !path
            .components()
            .all(|part| matches!(part, Component::Normal(_) | Component::ParentDir))
    {
        return None;
    }
    let content = content_root?.canonicalize().ok()?;
    let library = if content
        .file_name()
        .is_some_and(|name| matches!(name.to_str(), Some("Tables" | "Samples" | "Multisamples")))
    {
        content.parent()?
    } else {
        &content
    };

    let media_roots = ["Samples", "Multisamples", "Noises"].map(|name| {
        let root = library.join(name);
        // Library directory names are authority boundaries, not aliases for
        // unrelated content. The member path is checked again after resolution.
        root.canonicalize()
            .ok()
            .filter(|resolved| resolved == &root)
    });
    for root in [
        library.join("Samples/Factory Non-Tonal/Noises"),
        library.join("Noises"),
    ] {
        let Ok(mut candidate) = root.canonicalize() else {
            continue;
        };
        if !media_roots
            .iter()
            .flatten()
            .any(|media| candidate.starts_with(media))
        {
            continue;
        }
        for part in path.components() {
            match part {
                Component::Normal(name) => candidate.push(name),
                Component::ParentDir if candidate != library => {
                    candidate.pop();
                }
                Component::ParentDir => return None,
                _ => return None,
            }
        }
        if !media_roots
            .iter()
            .flatten()
            .any(|media| candidate.starts_with(media))
        {
            continue;
        }
        if let Ok(file) = candidate.canonicalize()
            && media_roots
                .iter()
                .flatten()
                .any(|media| file.starts_with(media))
            && file.is_file()
        {
            return Some(file);
        }
    }
    None
}

fn noise_sample_settings(sample: PathBuf, oscillator: &Value, mode: &Value) -> NoiseSample {
    let color = plain_num(Some(mode), "kParamColor")
        .unwrap_or(0.5)
        .clamp(0.0, 1.0);
    let key = |name, default| {
        plain_num(Some(oscillator), name)
            .unwrap_or(default)
            .round()
            .clamp(0.0, 127.0) as u8
    };
    let start = |name| (plain_num(Some(mode), name).unwrap_or(0.0) / 100.0).clamp(0.0, 1.0);
    let fine = plain_num(Some(mode), "kParamFine")
        .or_else(|| plain_num(Some(oscillator), "kParamFine"))
        .unwrap_or(0.0)
        .clamp(-1.0, 1.0);
    let offset = color - 0.5;
    let octaves = offset * if offset < 0.0 { 32.0 } else { 8.0 };
    NoiseSample {
        sample,
        one_shot: flag(Some(mode), "kParamOneShot", false),
        track_pitch: flag(Some(oscillator), "kParamPitchTrack", false),
        root_note: 72,
        tune_cents: (octaves * 1200.0 + fine * 100.0).clamp(-19_200.0, 19_200.0),
        start: start("kParamInitialPhase"),
        random_start: start("kParamRandomPhase"),
        lowest_note: key("kParamKeyZoneMin", 0.0),
        highest_note: key("kParamKeyZoneMax", 127.0),
    }
}

/// Candidate roots for the preset sample files. Embedded SFZ paths are relative to
/// the directory of the corresponding sidecar SFZ, so the parent of
/// `sfzPathRelative` is included before generic content roots.
fn sample_search_roots(content_root: Option<&Path>, sfz_relative: Option<&str>) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    let Some(content_root) = content_root else {
        return roots;
    };
    let sfz_parent = sfz_relative
        .map(|relative| relative.replace('\\', "/"))
        .and_then(|relative| {
            Path::new(&relative)
                .parent()
                .map(std::path::Path::to_path_buf)
        });
    let mut current = Some(content_root.to_path_buf());
    for _ in 0..6 {
        let Some(path) = current else { break };
        push_unique(&mut roots, path.clone());
        push_unique(&mut roots, path.join("Multisamples"));
        push_unique(&mut roots, path.join("Multisamples").join("Factory"));
        push_unique(&mut roots, path.join("Factory"));
        // File-backed sample oscillators store paths relative to `Samples`.
        push_unique(&mut roots, path.join("Samples"));
        push_unique(&mut roots, path.join("Samples").join("Factory"));
        if let Some(parent) = &sfz_parent {
            push_unique(&mut roots, path.join(parent));
            push_unique(&mut roots, path.join("Multisamples").join(parent));
        }
        current = path.parent().map(Path::to_path_buf);
    }
    roots
}

fn push_unique(roots: &mut Vec<PathBuf>, path: PathBuf) {
    if !roots.contains(&path) {
        roots.push(path);
    }
}

/// Find the preset content root from a preset path. Used when a project omits
/// `serum_root` but the preset sits inside a normal installation.
pub fn infer_content_root(preset: &Path) -> Option<PathBuf> {
    for ancestor in preset.ancestors().take(8) {
        if ancestor.join("Tables").is_dir() || ancestor.join("Multisamples").is_dir() {
            return Some(ancestor.to_path_buf());
        }
        if ancestor
            .file_name()
            .is_some_and(|name| name == "Tables" || name == "Multisamples")
        {
            return ancestor.parent().map(Path::to_path_buf);
        }
    }
    None
}

fn osc_unison(module: Option<&Value>) -> usize {
    plain_num(module, "kParamUnison")
        .unwrap_or(1.0)
        .round()
        .clamp(1.0, 16.0) as usize
}

fn osc_detune(module: Option<&Value>) -> f64 {
    preset_detune_cents(plain_num(module, "kParamDetune").unwrap_or(0.0))
}

/// Half-span of a unison stack from the preset's stored detune. A stored value
/// is the square of the control: 0.16 renders the same pair as the 0.4 control,
/// and the stored law puts that control at plus/minus `200 * knob^2.5` cents
/// (0.04 -> +/-3.58, 0.16 -> +/-20.2, 0.25 -> +/-35.4, 0.5 -> +/-84.1), so the
/// stored value maps to `200 * value^1.25` cents either side. The same cents at
/// C4 and C6 make it a frequency ratio. Legacy values above 1.0 are cents.
fn preset_detune_cents(value: f64) -> f64 {
    if value <= 1.0 {
        value.clamp(0.0, 1.0).powf(1.25) * 200.0
    } else {
        value.clamp(0.0, 100.0)
    }
}

fn detune_route_amount(oscillator: Option<&Value>, amount: f64, bipolar: bool) -> Option<f64> {
    let stored = plain_num(oscillator, "kParamDetune").unwrap_or(0.0);
    let native = oc_device_schema::synth::UNISON_DETUNE_HALF_SPAN;
    // Legacy values store cents directly. Their modulation coordinate is unknown.
    if !(0.0..=1.0).contains(&stored) {
        return None;
    }
    let amount = amount.clamp(-1.0, 1.0);
    let span =
        |value: f64| preset_detune_cents(value.clamp(0.0, 1.0)).clamp(native.min, native.max);
    let first = span(stored + amount);
    let delta = if bipolar {
        (first - span(stored - amount)) * 0.5
    } else {
        first - span(stored)
    };
    (delta != 0.0).then_some(delta / (native.max - native.min))
}

/// the preset's per-oscillator unison stereo knob is `kParamUnisonStereo` and
/// defaults to 100; `kParamDetuneWid` is a detune-curve control it ignores.
fn osc_width(module: Option<&Value>) -> f64 {
    (plain_num(module, "kParamUnisonStereo").unwrap_or(100.0) / 100.0).clamp(0.0, 1.0)
}

fn table_position(module: &Value) -> Option<f64> {
    let raw = plain_num(Some(module), "kParamTablePos")?;
    Some(((raw - 1.0) / 255.0).clamp(0.0, 1.0))
}

/// the preset pans each oscillator in `-50..=50`; the engine uses `-1.0..=1.0`.
fn oscillator_pan(module: Option<&Value>) -> f64 {
    (plain_num(module, "kParamPan").unwrap_or(0.0) / 50.0).clamp(-1.0, 1.0)
}

/// The 70 imported warp enum names, in enum order. Entries 33..69
/// are class 0 in the format: selectable but inert (66..69 are a flat gain),
/// so they are imported with their real identity rather than collapsed.
const WARP_MODE_NAMES: [(&str, WarpMode); 70] = [
    ("kNoWarp", WarpMode::Off),
    ("kSync", WarpMode::Sync),
    ("kBendPos", WarpMode::BendPos),
    ("kBendNeg", WarpMode::BendNeg),
    ("kBendPosNeg", WarpMode::BendPosNeg),
    ("kPWM", WarpMode::Pwm),
    ("kASYMPos", WarpMode::AsymPos),
    ("kASYMNeg", WarpMode::AsymNeg),
    ("kASYMPosNeg", WarpMode::AsymPosNeg),
    ("kFlip", WarpMode::Flip),
    ("kDLM", WarpMode::Dlm),
    ("kRemap_1", WarpMode::Remap1),
    ("kRemap_2", WarpMode::Remap2),
    ("kRemap_3", WarpMode::Remap3),
    ("kRemap_4", WarpMode::Remap4),
    ("kQuantize", WarpMode::Quantize),
    ("kEvenOdd", WarpMode::EvenOdd),
    ("kFilterLPF", WarpMode::FilterLpf),
    ("kFilterHPF", WarpMode::FilterHpf),
    ("kDistTube", WarpMode::DistTube),
    ("kDistSoftClip", WarpMode::DistSoftClip),
    ("kDistHardClip", WarpMode::DistHardClip),
    ("kDistDiode1", WarpMode::DistDiode1),
    ("kDistDiode2", WarpMode::DistDiode2),
    ("kDistLinFold", WarpMode::DistLinFold),
    ("kDistSinFold", WarpMode::DistSinFold),
    ("kDistZeroSquare", WarpMode::DistZeroSquare),
    ("kDistAsym", WarpMode::DistAsym),
    ("kDistRectify", WarpMode::DistRectify),
    ("kDistSineShaper", WarpMode::DistSineShaper),
    ("kDistStompBox", WarpMode::DistStompBox),
    ("kDistTapeSat", WarpMode::DistTapeSat),
    ("kDistSoftSat", WarpMode::DistSoftSat),
    ("kFM_OSC", WarpMode::FmOsc),
    ("kFM_OSC2", WarpMode::FmOsc2),
    ("kFM_NOISE", WarpMode::FmNoise),
    ("kFM_SUB", WarpMode::FmSub),
    ("kFM_FILT1", WarpMode::FmFilt1),
    ("kFM_FILT2", WarpMode::FmFilt2),
    ("kFMX_OSC", WarpMode::FmxOsc),
    ("kFMX_OSC2", WarpMode::FmxOsc2),
    ("kFMX_NOISE", WarpMode::FmxNoise),
    ("kFMX_SUB", WarpMode::FmxSub),
    ("kFMX_FILT1", WarpMode::FmxFilt1),
    ("kFMX_FILT2", WarpMode::FmxFilt2),
    ("kFMP_OSC", WarpMode::FmpOsc),
    ("kFMP_OSC2", WarpMode::FmpOsc2),
    ("kFMP_NOISE", WarpMode::FmpNoise),
    ("kFMP_SUB", WarpMode::FmpSub),
    ("kFMP_FILT1", WarpMode::FmpFilt1),
    ("kFMP_FILT2", WarpMode::FmpFilt2),
    ("kPD_OSC", WarpMode::PdOsc),
    ("kPD_OSC2", WarpMode::PdOsc2),
    ("kPD_NOISE", WarpMode::PdNoise),
    ("kPD_SUB", WarpMode::PdSub),
    ("kPD_FILT1", WarpMode::PdFilt1),
    ("kPD_FILT2", WarpMode::PdFilt2),
    ("kSelfPD", WarpMode::SelfPd),
    ("kAM_OSC", WarpMode::AmOsc),
    ("kAM_OSC2", WarpMode::AmOsc2),
    ("kAM_NOISE", WarpMode::AmNoise),
    ("kAM_SUB", WarpMode::AmSub),
    ("kAM_FILT1", WarpMode::AmFilt1),
    ("kAM_FILT2", WarpMode::AmFilt2),
    ("kRM_OSC", WarpMode::RmOsc),
    ("kRM_OSC2", WarpMode::RmOsc2),
    ("kRM_NOISE", WarpMode::RmNoise),
    ("kRM_SUB", WarpMode::RmSub),
    ("kRM_FILT1", WarpMode::RmFilt1),
    ("kRM_FILT2", WarpMode::RmFilt2),
];

/// Map the preset's `kParamWarpMenu` name to the engine mode. The menu is
/// serialised by name, so the whole enum is mapped (including the inert
/// families); unknown names fall back to `Off`.
fn report_cross_oscillator_warp(
    modes: [WarpMode; 2],
    enabled: bool,
    diagnostics: &mut ImportDiagnostics,
) {
    for mode in modes {
        if mode.is_cross_oscillator() {
            diagnostics.record(
                "oscillator:cross-warp",
                "Cross-oscillator FM, FMX, FMP, PD, AM and RM use a bounded previous-frame oscillator signal.",
                ImportContext {
                    kind: ImportWarningKind::Approximation,
                    scope: ImportScope::Oscillator,
                    activity: effect_activity(enabled),
                },
            );
        }
    }
}

fn warp_mode(module: &Value) -> WarpMode {
    plain_str(Some(module), "kParamWarpMenu")
        .and_then(|name| {
            WARP_MODE_NAMES
                .iter()
                .find(|(known, _)| *known == name)
                .map(|(_, mode)| *mode)
        })
        .unwrap_or(WarpMode::Off)
}

fn warp_amount(module: &Value, suffix: &str) -> f64 {
    plain_num(Some(module), &format!("kParamWarp{suffix}"))
        .map(|value| value.clamp(0.0, 1.0))
        .unwrap_or(0.0)
}

fn warp_var(module: &Value, suffix: &str) -> f64 {
    plain_num(Some(module), &format!("kParamWarpVar{suffix}"))
        .map(|value| value.clamp(0.0, 1.0))
        .unwrap_or(0.0)
}

fn warp_mode2(module: &Value) -> WarpMode {
    plain_str(Some(module), "kParamWarpMenu2")
        .and_then(|name| {
            WARP_MODE_NAMES
                .iter()
                .find(|(known, _)| *known == name)
                .map(|(_, mode)| *mode)
        })
        .unwrap_or(WarpMode::Off)
}

/// Map the preset's sub-oscillator shape IDs. The shape lives under
/// `Oscillator4.SubOsc4.plainParams`, not on the slot itself.
fn sub_waveform(module: Option<&Value>) -> SubShape {
    let shape = module
        .and_then(|module| module.get("SubOsc4"))
        .and_then(|mode| mode.get("plainParams"))
        .and_then(|params| params.get("kParamShape"))
        .and_then(Value::as_str);
    match shape {
        Some("kRoundRect") => SubShape::RoundRect,
        Some("kTriangle") => SubShape::Triangle,
        Some("kSaw") => SubShape::Saw,
        Some("kSquare") => SubShape::Square,
        Some("kPulse") => SubShape::Pulse,
        _ => SubShape::Sine,
    }
}

fn degrees(value: f64) -> f64 {
    (value / 360.0).clamp(0.0, 1.0)
}

/// Octave, semitone, coarse pitch, and fine tuning are independent additive
/// offsets in equal temperament; summing them preserves stacked transpositions.
fn oscillator_semitones(module: Option<&Value>) -> f64 {
    let octave = plain_num(module, "kParamOctave").unwrap_or(0.0);
    let pitch = plain_num(module, "kParamPitch").unwrap_or(0.0);
    let coarse = plain_num(module, "kParamCoarsePit")
        .or_else(|| plain_num(module, "kParamCoarse"))
        .unwrap_or(0.0);
    let fine = plain_num(module, "kParamFine").unwrap_or(0.0);
    (octave * 12.0 + pitch + coarse + fine / 100.0).clamp(-48.0, 48.0)
}

/// Quadratic taper mapping percent smoothing (`0..=100`) onto the engine's
/// bounded one-pole modulation slew range (`0..=MOD_ROUTE_SLEW.max`).
fn mod_route_slew_seconds(percent: f64) -> f64 {
    let fraction = (percent / 100.0).clamp(0.0, 1.0);
    fraction * fraction * oc_device_schema::synth::MOD_ROUTE_SLEW.max
}

/// the preset's `Main Vol` controller default: 50 % on the UI, -9 dB of gain.
/// the preset's sample-oscillator Level is 0 dB at 0.5, so it is 2x the wavetable Level.
const SAMPLE_OSCILLATOR_LEVEL_GAIN: f64 = 2.0;
// A multisample uses an additional 3.01 dB of gain per channel. Apply
// it before the source fader, independently of channel correlation.
const MULTISAMPLE_LEVEL_GAIN: f64 = SAMPLE_OSCILLATOR_LEVEL_GAIN * std::f64::consts::SQRT_2;
// Default-valued fields are absent from an enabled voice filter.
const VOICE_FILTER_DEFAULT: &str = "MgL12";
const VOICE_RESONANCE_DEFAULT: f64 = 10.0;
const MASTER_CONTROL_DEFAULT: f64 = 0.25;
const MASTER_VOLUME_DEFAULT: f64 = 0.354_813_389_233_575_47;

fn cutoff_hz(normalized: f64) -> f64 {
    // MIDI note 0 (8.1758 Hz) at x=0, 22050 Hz at x=1. The minimum is
    // deliberately below the engine's old 20 Hz floor: a low-pitched preset
    // such as Sweet Bass stores x=0 and relies on modulation to open the
    // filter, and clamping the base to 20 Hz shifts every modulated cutoff up
    // by ~1.3 octaves.
    let min_hz = 8.175_798_915_643_707;
    (min_hz * 2f64.powf(11.4 * normalized.clamp(0.0, 1.0))).clamp(min_hz, 22_050.0)
}

/// the preset stores `kParamReso`/`kParamDrive` on a 0..100 scale, so 0.5 means
/// 0.5% (0.005), not 50%. Always divide by 100; do not guess from magnitude.
fn normalize_percent(value: f64) -> f64 {
    (value / 100.0).clamp(0.0, 1.0)
}

/// `Bypass` is a real filter type (registry id −1), not a response family.
fn filter_type_bypassed(module: Option<&Value>) -> bool {
    plain_str(module, "kParamType").is_some_and(|id| id.eq_ignore_ascii_case("Bypass"))
}

/// Map the serial/parallel dual-filter topology of the preset.
///
/// `RoutingSlot0..4` are the five sound sources (A, B, C, noise, sub) and
/// `RoutingSlot5..6` are the Filter 1 and Filter 2 outputs. Routing Filter 1
/// (`RoutingSlot5`) to `kRoutingDestFilter` forms a forward cascade (`F1 -> F2`),
/// whereas routing Filter 2 (`RoutingSlot6`) to `kRoutingDestFilter` forms a
/// reverse cascade (`F2 -> F1`). Absent output slots default to Main, so an
/// enabled Filter 2 with neither filter feeding the other runs in parallel.
///
/// `kParamFilterBalance` is deliberately not used as topology evidence: it is
/// a per-source blend between the two filters (stored default `-100` =
/// Filter 1 only) and means the same thing inside either topology.
fn detect_filter_routing(data: &Value) -> FilterRouting {
    let f1_to_f2 = matches!(
        plain_str(data.get("RoutingSlot5"), "kParamRoutingDest"),
        Some("kRoutingDestFilter")
    );
    let f2_to_f1 = matches!(
        plain_str(data.get("RoutingSlot6"), "kParamRoutingDest"),
        Some("kRoutingDestFilter")
    );
    if f1_to_f2 {
        return FilterRouting::Serial;
    }
    if f2_to_f1 {
        return FilterRouting::SerialReverse;
    }
    if enabled(data.get("VoiceFilter1"), false) {
        FilterRouting::Parallel
    } else {
        FilterRouting::Serial
    }
}

/// Per-source filter routing in the preset. Slots 0–4 select the sources
/// A, B, C, noise and sub. The default destination for A is filter 1; the
/// other sources join the dry path unless routed to the filters explicitly.
/// The filter balance ranges from −100 (filter 1) to +100 (filter 2).
/// Main, Direct and None bypass both filters.
fn source_filter_routes(data: &Value, required: bool) -> Option<[SourceFilterRoute; 5]> {
    let has_source_slots = (0..5).any(|index| data.get(format!("RoutingSlot{index}")).is_some());
    if !has_source_slots && !required {
        return None;
    }
    let mut routes = [SourceFilterRoute {
        target: SourceFilterTarget::Bypass,
        ..SourceFilterRoute::default()
    }; 5];
    for (index, route) in routes.iter_mut().enumerate() {
        let module = data.get(format!("RoutingSlot{index}"));
        let destination = plain_str(module, "kParamRoutingDest");
        let uses_filter = match destination {
            Some(destination) => destination == "kRoutingDestFilter",
            None => index == 0,
        };
        if !uses_filter {
            continue;
        }
        let balance = plain_num(module, "kParamFilterBalance").unwrap_or(-100.0);
        let share = ((balance + 100.0) / 200.0).clamp(0.0, 1.0);
        route.target = if share <= 0.0 {
            SourceFilterTarget::Filter1
        } else if share >= 1.0 {
            SourceFilterTarget::Filter2
        } else {
            SourceFilterTarget::Both
        };
        route.balance = share;
    }
    Some(routes)
}

struct ImportedEnvelope {
    attack: f64,
    hold: f64,
    decay: f64,
    sustain: f64,
    release: f64,
    curves: EnvelopeStageCurves,
}

fn envelope(data: &Value, index: usize) -> ImportedEnvelope {
    let module = data.get(format!("Env{index}"));
    let curve = |key| ((plain_num(module, key).unwrap_or(50.0) - 50.0) / 50.0).clamp(-1.0, 1.0);
    ImportedEnvelope {
        attack: plain_num(module, "kParamAttack")
            .unwrap_or(if index == 0 { 0.001 } else { 0.0005 })
            .clamp(0.0, 10.0),
        hold: plain_num(module, "kParamHold")
            .unwrap_or(0.0)
            .clamp(0.0, 10.0),
        decay: plain_num(module, "kParamDecay")
            .unwrap_or(1.0)
            .clamp(0.0, 32.0),
        sustain: plain_num(module, "kParamSustain")
            .unwrap_or(1.0)
            .clamp(0.0, 1.0),
        release: plain_num(module, "kParamRelease")
            .unwrap_or(0.015)
            .clamp(0.0, 20.0),
        curves: EnvelopeStageCurves {
            attack: curve("kParamCurve1"),
            decay: curve("kParamCurve2"),
            release: curve("kParamCurve3"),
        },
    }
}

/// The preset stores the free rate in real Hz (1:1); `kParamRate10x` is the
/// x10 switch, and synced rates select one of the 43 division steps.
fn lfo_rate(module: Option<&Value>) -> f64 {
    plain_num(module, "kParamRate")
        .unwrap_or(6.25)
        .clamp(0.0, 100.0)
}

/// `kParamBeatSync` defaults to on when the key is absent.
fn lfo_sync(module: Option<&Value>) -> bool {
    flag(module, "kParamBeatSync", true)
}

/// `kParamMode` is `Free`, `Trigger`, `Envelope`, or `OneShot`. The engine has
/// a single retrigger flag, so every non-Free mode retriggers.
fn lfo_retrigger(module: Option<&Value>) -> bool {
    plain_str(module, "kParamMode")
        .map(|mode| mode != "Free")
        .unwrap_or(true)
}

/// Retired six-step selector, kept so exported patches keep a readable field.
fn lfo_division(module: Option<&Value>) -> usize {
    let beats = lfo_division_beats(module);
    let mut best = 2;
    let mut best_distance = f64::INFINITY;
    for (index, candidate) in [0.25, 0.5, 1.0, 2.0, 4.0, 8.0].iter().enumerate() {
        let distance = (*candidate - beats).abs();
        if distance < best_distance {
            best_distance = distance;
            best = index;
        }
    }
    best
}

/// Index into the engine's 43-step ladder; picks the nearest step.
fn lfo_sync_div(module: Option<&Value>) -> Option<usize> {
    let beats = lfo_division_beats(module);
    let mut best = 21;
    let mut best_distance = f64::INFINITY;
    for (index, candidate) in oc_synth_core::synth::LFO_SYNC_DIVISIONS.iter().enumerate() {
        let distance = (*candidate - beats).abs();
        if distance < best_distance {
            best_distance = distance;
            best = index;
        }
    }
    Some(best)
}

fn lfo_division_beats(module: Option<&Value>) -> f64 {
    lfo_sync_grid(module).beats(0.0)
}

fn lfo_sync_grid(module: Option<&Value>) -> LfoSyncGrid {
    let position = (lfo_rate(module) / 100.0).powf(0.25);
    LfoSyncGrid::new(
        position,
        flag(module, "kParamDotted", false),
        flag(module, "kParamTriplets", false),
    )
    .expect("preset rate has a finite normalized value")
}

fn lfo_phase(module: Option<&Value>) -> f64 {
    plain_num(module, "kParamPhase")
        .unwrap_or(0.0)
        .rem_euclid(360.0)
}

fn lfo_smooth(module: Option<&Value>) -> f64 {
    let amount = (plain_num(module, "kParamSmooth").unwrap_or(0.0) / 100.0).clamp(0.0, 1.0);
    if plain_str(module, "kParamType") != Some("Path") || amount == 0.0 || amount == 1.0 {
        return amount;
    }
    // Approximate both path coordinates with one pole. Measured time constants
    // at 50, 65, 75 and 85 percent are about 6, 16, 35 and 96 ms respectively.
    // OpenSynth uses a quadratic control and caps the time at half a second.
    let seconds = 0.006 * (amount / (1.0 - amount)).powf(1.6);
    (seconds / oc_synth_core::synth::MAX_LFO_SMOOTH_SECONDS)
        .min(1.0)
        .sqrt()
}

fn lfo_seconds(module: Option<&Value>, key: &str) -> f64 {
    plain_num(module, key).unwrap_or(0.0).clamp(0.0, 5.0)
}

/// Map the preset's generator to a shape. `yVals` are drawn downward, so the
/// engine value is `1 - y`; `numPoints` counts segments.
fn lfo_shape_diagnosed(
    module: Option<&Value>,
    geometry: Option<&[LfoShape; 2]>,
    diagnostics: &mut ImportDiagnostics,
) -> (LfoShapeType, LfoShape) {
    if let Some([x, _]) = geometry {
        diagnostics.record(
            "lfo-path-geometry",
            "LFO path uses evenly timed spline segments; stored path bends may differ.",
            ImportContext {
                kind: ImportWarningKind::Approximation,
                activity: ImportActivity::Unknown,
                scope: ImportScope::Preset,
            },
        );
        return (LfoShapeType::Path, *x);
    }
    if let Some(module) = module {
        for key in ["pathData", "curveData"] {
            if let Some(data) = module.get(key)
                && data.as_object().is_some_and(|object| !object.is_empty())
                && shape_from_data(data).is_none()
            {
                diagnostics.warn(
                    "invalid-lfo-shape",
                    "Malformed LFO shape uses the default triangle.",
                );
            }
        }
    }
    lfo_shape(module)
}

fn lfo_shape(module: Option<&Value>) -> (LfoShapeType, LfoShape) {
    let Some(module) = module else {
        return (LfoShapeType::Curve, LfoShape::triangle());
    };
    let kind = plain_str(Some(module), "kParamType").unwrap_or("Curve");
    match kind {
        "Path" => match module.get("pathData").and_then(shape_from_data) {
            Some(shape) => (LfoShapeType::Path, shape),
            None => (LfoShapeType::Path, LfoShape::triangle()),
        },
        "Lorenz" => (LfoShapeType::ChaosA, LfoShape::triangle()),
        "Rossler" => (LfoShapeType::ChaosB, LfoShape::triangle()),
        "RandomSH" | "RandomS&H" | "Random" => (LfoShapeType::RandomHold, LfoShape::triangle()),
        "Sine" => (LfoShapeType::Curve, LfoShape::sine()),
        "Triangle" => (LfoShapeType::Curve, LfoShape::triangle()),
        "Saw" | "Sawtooth" | "Ramp" => (LfoShapeType::Curve, LfoShape::saw()),
        "Square" | "Pulse" => (LfoShapeType::Curve, LfoShape::square()),
        _ => match module.get("curveData").and_then(shape_from_data) {
            Some(shape) => (LfoShapeType::Curve, shape),
            None => (LfoShapeType::Curve, LfoShape::triangle()),
        },
    }
}

/// Geometric paths store the coordinates of successive vertices. The first
/// coordinate is a value, so point order must survive even when X reverses.
fn geometric_lfo_path(module: &Value) -> Option<[LfoShape; 2]> {
    if plain_str(Some(module), "kParamType") != Some("Path") {
        return None;
    }
    let data = module.get("pathData")?;
    let open = data.get("isOpen")?.as_bool()?;
    let x = data.get("xVals")?.as_array()?;
    let y = data.get("yVals")?.as_array()?;
    let points = x.len().min(y.len());
    if !(2..=oc_synth_core::synth::LFO_SHAPE_POINTS).contains(&points) {
        return None;
    }
    let intervals = if open { points - 1 } else { points };
    let mut shapes = [LfoShape::triangle(); 2];
    for (coordinate, values) in shapes.iter_mut().zip([x, y]) {
        coordinate.points = points;
        for (index, value) in values.iter().take(points).enumerate() {
            coordinate.x[index] = index as f32 / intervals as f32;
            coordinate.y[index] = value.as_f64()?.clamp(0.0, 1.0) as f32;
        }
    }
    Some(shapes)
}

fn lfo_point_assignments(
    data: &Value,
    patch: &SynthPatch,
) -> [Option<LfoPointAssignment>; LFO_POINT_BUSES] {
    let mut assignments = [None; LFO_POINT_BUSES];
    let mut seen = 0u16;
    let Some(rows) = data.get("lfoPointModAssignments").and_then(Value::as_array) else {
        return assignments;
    };
    for row in rows.iter().take(LFO_POINT_BUSES) {
        let Some(bus) = row
            .get("busID")
            .and_then(number_as_i64)
            .and_then(|bus| usize::try_from(bus).ok())
            .filter(|&bus| bus < LFO_POINT_BUSES)
        else {
            continue;
        };
        // Ambiguous bus IDs disable the affected route.
        if seen & (1 << bus) != 0 {
            assignments[bus] = None;
            continue;
        }
        seen |= 1 << bus;
        assignments[bus] = lfo_point_assignment(row, data, patch);
    }
    assignments
}

fn lfo_point_assignment(
    row: &Value,
    data: &Value,
    patch: &SynthPatch,
) -> Option<LfoPointAssignment> {
    let lane = usize::try_from(row.get("lfoID").and_then(number_as_i64)?).ok()?;
    let point = u16::try_from(row.get("pointID").and_then(number_as_i64)?).ok()?;
    let kind = row.get("lfoType").and_then(number_as_i64)?;
    let axis = row.get("target").and_then(number_as_i64)?;
    let (shape_type, shape) = if lane == 0 {
        (patch.lfo_shape_type, &patch.lfo_shape)
    } else {
        let lfo = patch.extra_lfos.get(lane - 1)?;
        (lfo.shape_type, &lfo.shape)
    };
    if usize::from(point) >= shape.points {
        return None;
    }
    let axis = match (kind, shape_type, axis) {
        (1, LfoShapeType::Path, 0 | 1) if patch.lfo_path_y[lane].is_some() => {
            if axis == 0 {
                LfoPointAxis::X
            } else {
                LfoPointAxis::Y
            }
        }
        (0, LfoShapeType::Curve, 0..=2) => {
            let module = data.get(format!("LFO{lane}"))?;
            let raw = module.get("curveData")?;
            let xs = raw.get("xVals")?.as_array()?;
            // Only keep identities that survive normalization in place.
            if xs.len() < shape.points
                || !xs[..shape.points]
                    .iter()
                    .zip(&shape.x)
                    .all(|(raw, &value)| {
                        raw.as_f64()
                            .is_some_and(|x| x.clamp(0.0, 1.0) as f32 == value)
                    })
            {
                return None;
            }
            match axis {
                0 => LfoPointAxis::Time,
                1 => LfoPointAxis::Y,
                _ => LfoPointAxis::Bend,
            }
        }
        _ => return None,
    };
    Some(LfoPointAssignment {
        lane: lane as u8,
        point,
        axis,
    })
}

fn shape_from_data(data: &Value) -> Option<LfoShape> {
    let xs = data.get("xVals")?.as_array()?;
    let ys = data.get("yVals")?.as_array()?;
    let curves = data.get("curveVals").and_then(Value::as_array);
    let available = xs.len().min(ys.len()).min(480);
    if available < 2 {
        return None;
    }
    let segments = match data.get("numPoints").and_then(Value::as_f64) {
        Some(value) if value.is_finite() && value >= 1.0 && value < available as f64 => {
            value.floor() as usize
        }
        Some(_) => return None,
        None => available - 1,
    };
    let points = segments.checked_add(1)?;
    let x: Vec<f64> = xs[..points]
        .iter()
        .map(Value::as_f64)
        .collect::<Option<_>>()?;
    let y: Vec<f64> = ys[..points]
        .iter()
        .map(|value| value.as_f64().map(|value| 1.0 - value))
        .collect::<Option<_>>()?;
    let curve: Vec<f64> = curves
        .map(|values| {
            values[..points.min(values.len())]
                .iter()
                .filter_map(Value::as_f64)
                .collect()
        })
        .unwrap_or_default();
    if x.len() < 2 || y.len() < x.len() {
        return None;
    }
    // The default triangle is stored with 0.49999997 bends; keep it canonical
    // so it stays numerically identical to the engine default.
    let near = |a: f64, b: f64| (a - b).abs() < 1e-6;
    if x.len() == 3
        && near(x[0], 0.0)
        && near(x[1], 0.5)
        && near(x[2], 1.0)
        && near(y[0], 0.0)
        && near(y[1], 1.0)
        && near(y[2], 0.0)
        && (curve.is_empty() || curve.iter().all(|bend| near(*bend, 0.5)))
    {
        return Some(LfoShape::triangle());
    }
    Some(LfoShape::from_points(&x, &y, &curve))
}

fn mod_source(id: i64) -> Option<ModSource> {
    match id {
        1 => Some(ModSource::ModWheel),
        // 2 is Env 1, the amplitude envelope.
        2 => Some(ModSource::AmpEnvelope),
        3 => Some(ModSource::FilterEnvelope), // Env 2, the filter envelope
        4 => Some(ModSource::Env3),
        5 => Some(ModSource::Env4),
        6 => Some(ModSource::Lfo), // LFO 1
        7 => Some(ModSource::Lfo2),
        8 => Some(ModSource::Lfo3),
        9 => Some(ModSource::Lfo4),
        10 => Some(ModSource::Lfo5),
        11 => Some(ModSource::Lfo6),
        12 => Some(ModSource::Lfo7),
        13 => Some(ModSource::Lfo8),
        14 => Some(ModSource::Lfo9),
        15 => Some(ModSource::Lfo10),
        16 => Some(ModSource::Velocity),
        17 => Some(ModSource::NoteNumber),
        // Channel and polyphonic aftertouch collapse into one engine source.
        18 | 19 => Some(ModSource::Aftertouch),
        21 => Some(ModSource::NoteRandom1),
        22 => Some(ModSource::NoteRandom2),
        23 => Some(ModSource::Alternate1),
        24 => Some(ModSource::Alternate2),
        25 => Some(ModSource::Macro1),
        26 => Some(ModSource::Macro2),
        27 => Some(ModSource::Macro3),
        28 => Some(ModSource::Macro4),
        29 => Some(ModSource::Macro5),
        30 => Some(ModSource::Macro6),
        31 => Some(ModSource::Macro7),
        32 => Some(ModSource::Macro8),
        FIXED_MOD_SOURCE => Some(ModSource::Constant),
        _ => None,
    }
}

/// The secondary output is usable only when its lane has an imported path.
fn import_mod_source(id: i64, paths: &[bool; 10]) -> Option<ModSource> {
    const PATH_SOURCES: [ModSource; 10] = [
        ModSource::LfoY,
        ModSource::Lfo2Y,
        ModSource::Lfo3Y,
        ModSource::Lfo4Y,
        ModSource::Lfo5Y,
        ModSource::Lfo6Y,
        ModSource::Lfo7Y,
        ModSource::Lfo8Y,
        ModSource::Lfo9Y,
        ModSource::Lfo10Y,
    ];
    if let Some(lane) = path_source_lane(id) {
        return paths[lane].then_some(PATH_SOURCES[lane]);
    }
    mod_source(id)
}

fn path_source_lane(id: i64) -> Option<usize> {
    (39..=48).contains(&id).then(|| (id - 39) as usize)
}

fn modulation_source_unavailable(label: &str, id: Option<i64>) -> String {
    if let Some(id) = id
        && let Some(lane) = path_source_lane(id)
    {
        let number = lane + 1;
        return format!(
            "{label} {id} requires a geometric path on LFO {number}; the route is omitted."
        );
    }
    let id = id.map_or_else(|| "unknown".to_owned(), |id| id.to_string());
    format!("{label} {id} is unavailable; the route is omitted.")
}

fn mod_input_curve(data: &Value) -> Option<oc_synth_core::synth::ModInputCurve> {
    use oc_synth_core::synth::{MOD_INPUT_CURVE_POINTS, ModInputCurve};
    let x = data.get("xVals")?.as_array()?;
    let y = data.get("yVals")?.as_array()?;
    let points = number_as_i64(data.get("numPoints")?)?.checked_add(1)?;
    let points = usize::try_from(points).ok()?;
    if !(2..=MOD_INPUT_CURVE_POINTS).contains(&points) || points > x.len().min(y.len()) {
        return None;
    }
    let mut coordinates = [[0.0; 2]; MOD_INPUT_CURVE_POINTS];
    let mut prev_x = 0.0_f32;
    for (i, (coordinate, (xv, yv))) in coordinates[..points]
        .iter_mut()
        .zip(x.iter().zip(y))
        .enumerate()
    {
        let xf = xv.as_f64()?;
        let yf = yv.as_f64()?;
        if !xf.is_finite() || !yf.is_finite() {
            return None;
        }
        let mut x_clamped = xf.clamp(0.0, 1.0) as f32;
        if i > 0 && x_clamped < prev_x {
            // Clamp sub-microsecond floating-point jitter without accepting wildly unordered points.
            if prev_x - x_clamped <= 1e-4 {
                x_clamped = prev_x;
            } else {
                return None;
            }
        }
        prev_x = x_clamped;
        *coordinate = [x_clamped, (1.0 - yf).clamp(0.0, 1.0) as f32];
    }
    let curve = ModInputCurve::from_points(&coordinates[..points])?;
    let Some(values) = data.get("curveVals").and_then(Value::as_array) else {
        return Some(curve);
    };
    let mut bends = [0.5; MOD_INPUT_CURVE_POINTS - 1];
    for (bend, value) in bends.iter_mut().zip(values) {
        let v = value.as_f64()?;
        if !v.is_finite() {
            return None;
        }
        *bend = v.clamp(0.0, 1.0);
    }
    curve.with_bends(&bends[..points - 1])
}

fn modulation_amount(module: &Value) -> Option<f64> {
    let amount = plain_num(Some(module), "kParamAmount")? / 100.0;
    let output = plain_num(Some(module), "kParamOut")
        .unwrap_or(100.0)
        .clamp(0.0, 100.0);
    let amount = amount * output / 100.0;
    (amount != 0.0 && !flag(Some(module), "kParamBypass", false)).then_some(amount)
}

#[derive(Clone, Copy)]
struct VoiceModulation<'a> {
    destination_module: &'a str,
    destination_param: &'a str,
    destination_instance: Option<i64>,
    source_id: i64,
    auxiliary_source: Option<&'a Value>,
    row: &'a Value,
    amount: f64,
    bipolar: bool,
    inverted_auxiliary: bool,
}

impl<'a> VoiceModulation<'a> {
    fn from_row(row: &'a Value) -> Option<Self> {
        let destination_module = row
            .get("destModuleTypeString")
            .and_then(Value::as_str)
            .unwrap_or("");
        if destination_module.starts_with("FX") {
            return None;
        }
        let amount = modulation_amount(row)?;
        let sources = row.get("source")?.as_array()?;
        let source_id = sources.first().and_then(number_as_i64)?;
        if source_id == 0 {
            return None;
        }
        Some(Self {
            destination_module,
            destination_param: row
                .get("destModuleParamName")
                .and_then(Value::as_str)
                .unwrap_or(""),
            destination_instance: row.get("destModuleID").and_then(number_as_i64),
            source_id,
            auxiliary_source: sources.get(1),
            row,
            amount,
            bipolar: flag(Some(row), "kParamBipolar", false),
            inverted_auxiliary: flag(Some(row), "kParamAuxInverted", false),
        })
    }

    fn auxiliary(self, paths: &[bool; 10]) -> Result<Option<ModSource>, String> {
        let Some(value) = self.auxiliary_source.filter(|value| !value.is_null()) else {
            return Ok(None);
        };
        let id = number_as_i64(value).ok_or_else(|| "invalid".to_owned())?;
        match id {
            0 => Ok(None),
            _ => import_mod_source(id, paths)
                .map(Some)
                .ok_or_else(|| id.to_string()),
        }
    }

    fn targets_sample_level(self, index: usize, kind: &str) -> bool {
        self.destination_instance == Some(index as i64)
            && self.destination_param == "kParamVolume"
            && (self.destination_module == "Oscillator" || self.destination_module == kind)
    }

    fn can_raise_level(self, paths: &[bool; 10]) -> bool {
        let (Some(source), Ok(auxiliary)) = (
            import_mod_source(self.source_id, paths),
            self.auxiliary(paths),
        ) else {
            return false;
        };
        if auxiliary == Some(ModSource::Constant)
            && static_auxiliary_depth(self.row, ModSource::Constant, 1.0) == 0.0
        {
            return false;
        }
        self.bipolar
            || mod_source_is_bipolar(source)
            || auxiliary.is_some_and(mod_source_is_bipolar)
            || self.amount > 0.0
    }
}

fn oscillator_activity(oscillator: Option<&Value>, enabled_by_default: bool) -> ImportActivity {
    match oscillator {
        Some(oscillator) if !enabled(Some(oscillator), enabled_by_default) => {
            ImportActivity::Inactive
        }
        Some(_) => ImportActivity::Active,
        None => ImportActivity::Unknown,
    }
}

fn is_oscillator_route_module(module: &str) -> bool {
    matches!(
        module,
        "WTOsc"
            | "Oscillator"
            | "GranularOsc"
            | "SpectralOsc"
            | "SampleOsc"
            | "MultiSampleOsc"
            | "NoiseOsc"
            | "SubOsc"
    )
}

fn voice_route_activity(data: &Value, module: &str, index: i64) -> ImportActivity {
    match module {
        module if is_oscillator_route_module(module) && (0..=4).contains(&index) => {
            oscillator_activity(data.get(format!("Oscillator{index}")), index == 0)
        }
        "VoiceFilter" if (0..=1).contains(&index) => {
            let filter = data.get(format!("VoiceFilter{index}"));
            if enabled(filter, false) && !filter_type_bypassed(filter) {
                ImportActivity::Active
            } else {
                ImportActivity::Inactive
            }
        }
        "Global" | "Env" | "Envelope" if index == 0 => ImportActivity::Active,
        _ => ImportActivity::Unknown,
    }
}

#[derive(Clone, Copy)]
enum OscillatorRouteControl {
    Pitch,
    CoarsePitch,
    Octave,
    FineTune,
    MasterTune,
    Pan,
    Detune,
}

impl OscillatorRouteControl {
    fn destination(self, index: i64) -> Option<ModDestination> {
        let index = usize::try_from(index).ok()?;
        match self {
            Self::MasterTune => (index == 0).then_some(ModDestination::Pitch),
            Self::Octave if index == 4 => Some(ModDestination::SubPitch),
            Self::FineTune if index == 4 => Some(ModDestination::SubFineTune),
            Self::Pitch | Self::CoarsePitch | Self::Octave => {
                ModDestination::oscillator_pitch(index)
            }
            Self::FineTune => ModDestination::oscillator_fine_tune(index),
            Self::Pan if index == 3 => Some(ModDestination::NoisePan),
            Self::Pan if index == 4 => Some(ModDestination::SubPan),
            Self::Pan => ModDestination::oscillator_pan(index),
            Self::Detune => ModDestination::oscillator_detune(index),
        }
    }

    fn supports_sample_layer(self) -> bool {
        matches!(
            self,
            Self::Pitch | Self::CoarsePitch | Self::Octave | Self::FineTune | Self::Pan
        )
    }

    fn semitone_range(self) -> Option<f64> {
        match self {
            Self::Pitch => Some(12.0),
            // Coarse pitch modulation spans +/-64 semitones (half the 128-note
            // MIDI pitch space) at full depth.
            Self::CoarsePitch => Some(64.0),
            Self::MasterTune => Some(24.0),
            Self::Octave => Some(48.0),
            _ => None,
        }
    }

    fn approximation(self) -> &'static str {
        match self {
            Self::Pitch => {
                "Oscillator pitch modulation uses one octave at full depth on that oscillator."
            }
            Self::CoarsePitch => {
                "Coarse pitch modulation uses a continuous 64-semitone range at full depth."
            }
            Self::Octave => "Octave modulation uses a continuous four-octave range at full depth.",
            Self::MasterTune => {
                "Master tuning modulation uses a continuous 24-semitone range at full depth."
            }
            Self::FineTune => {
                "Oscillator fine tuning uses 100 cents at full depth on that oscillator."
            }
            Self::Pan => "Oscillator panning uses full-scale balance on that oscillator.",
            Self::Detune => {
                "Unison detune modulation uses a linear cents offset based on the stored detune curve."
            }
        }
    }
}

fn oscillator_route_control(module: &str, parameter: &str) -> Option<OscillatorRouteControl> {
    use OscillatorRouteControl::*;
    match (module, parameter) {
        ("Global", "kParamMasterTuning") => Some(MasterTune),
        ("SubOsc", "kParamOctave") => Some(Octave),
        ("SubOsc", "kParamFine") => Some(FineTune),
        ("NoiseOsc" | "SubOsc", "kParamPan") => Some(Pan),
        (
            "WTOsc" | "Oscillator" | "GranularOsc" | "SpectralOsc" | "SampleOsc" | "MultiSampleOsc",
            parameter,
        ) => match parameter {
            "kParamPitch" => Some(Pitch),
            "kParamCoarsePit" | "kParamCoarse" => Some(CoarsePitch),
            "kParamOctave" => Some(Octave),
            "kParamFine" => Some(FineTune),
            "kParamPan" => Some(Pan),
            "kParamDetune" if matches!(module, "WTOsc" | "Oscillator") => Some(Detune),
            _ => None,
        },
        _ => None,
    }
}

fn envelope_route_approximation(module: &str, parameter: &str) -> Option<&'static str> {
    if !matches!(module, "Env" | "Envelope") {
        return None;
    }
    match parameter {
        "kParamAttack" | "kParamDecay" | "kParamRelease" => {
            Some("Envelope time modulation follows the OpenSynth control curve.")
        }
        _ => None,
    }
}

fn oscillator_level_destination(instance: i64) -> Option<ModDestination> {
    match instance {
        0 => Some(ModDestination::OscillatorALevel),
        1 => Some(ModDestination::OscillatorMix),
        2 => Some(ModDestination::OscillatorCLevel),
        _ => None,
    }
}

fn mod_destination(module: &str, instance: i64, parameter: &str) -> Option<ModDestination> {
    if let Some(control) = oscillator_route_control(module, parameter) {
        if (module == "SubOsc" && instance != 4)
            || (module == "NoiseOsc" && instance != 3)
            || (matches!(control, OscillatorRouteControl::Pan)
                && instance >= 3
                && !matches!(module, "Oscillator" | "NoiseOsc" | "SubOsc"))
        {
            return None;
        }
        return control.destination(instance);
    }
    match module {
        "GranularOsc" => match parameter {
            "kParamDensity" => match instance {
                0 => Some(ModDestination::SourceDensityA),
                1 => Some(ModDestination::SourceDensityB),
                2 => Some(ModDestination::SourceDensityC),
                _ => None,
            },
            "kParamVolume" => oscillator_level_destination(instance),
            _ => None,
        },
        "SpectralOsc" => match parameter {
            "kParamWarp" => match instance {
                0 => Some(ModDestination::SourceMorphA),
                1 => Some(ModDestination::SourceMorphB),
                2 => Some(ModDestination::SourceMorphC),
                _ => None,
            },
            "kParamWarp2" => match instance {
                0 => Some(ModDestination::Warp2AmountA),
                1 => Some(ModDestination::Warp2AmountB),
                2 => Some(ModDestination::Warp2AmountC),
                _ => None,
            },
            "kParamSpecFltShift" => match instance {
                0 => Some(ModDestination::SourceBendA),
                1 => Some(ModDestination::SourceBendB),
                2 => Some(ModDestination::SourceBendC),
                _ => None,
            },
            "kParamVolume" => oscillator_level_destination(instance),
            _ => None,
        },
        "NoiseOsc" if instance == 3 => match parameter {
            "kParamVolume" => Some(ModDestination::NoiseLevel),
            "kParamColor" => Some(ModDestination::NoiseColor),
            _ => None,
        },
        "SubOsc" if instance == 4 && parameter == "kParamVolume" => Some(ModDestination::SubLevel),
        "SampleOsc" | "MultiSampleOsc" => match parameter {
            "kParamWarp" => Some(match instance {
                0 => ModDestination::WarpAmountA,
                1 => ModDestination::WarpAmountB,
                2 => ModDestination::WarpAmountC,
                _ => return None,
            }),
            "kParamWarp2" => Some(match instance {
                0 => ModDestination::Warp2AmountA,
                1 => ModDestination::Warp2AmountB,
                2 => ModDestination::Warp2AmountC,
                _ => return None,
            }),
            _ => None,
        },
        "WTOsc" | "Oscillator" => match parameter {
            // the preset's destination instance is 0 = A, 1 = B, 2 = C, 3 = noise,
            // 4 = sub. B keeps the legacy `OscillatorMix` destination so old
            // patches stay compatible.
            "kParamTablePos" => match instance {
                2 => Some(ModDestination::WavetablePositionC),
                1 => Some(ModDestination::WavetablePositionB),
                0 => Some(ModDestination::WavetablePositionA),
                _ => None,
            },
            "kParamColor" if instance == 3 => Some(ModDestination::NoiseColor),
            "kParamVolume" => match instance {
                3 => Some(ModDestination::NoiseLevel),
                4 => Some(ModDestination::SubLevel),
                _ => oscillator_level_destination(instance),
            },
            // Warp amount is a 0..1 control; the engine exposes it for A/B/C.
            "kParamWarp" => Some(match instance {
                0 => ModDestination::WarpAmountA,
                1 => ModDestination::WarpAmountB,
                2 => ModDestination::WarpAmountC,
                _ => return None,
            }),
            "kParamWarp2" => Some(match instance {
                0 => ModDestination::Warp2AmountA,
                1 => ModDestination::Warp2AmountB,
                2 => ModDestination::Warp2AmountC,
                _ => return None,
            }),
            _ => None,
        },
        "RoutingSlot" => {
            let bus = match parameter {
                "kParamFXBus1Level" => 0,
                "kParamFXBus2Level" => 1,
                _ => return None,
            };
            VoiceSendTarget::from_indices(usize::try_from(instance).ok()?, bus)
                .map(ModDestination::VoiceSend)
        }
        "VoiceFilter" => match (instance, parameter) {
            (0, "kParamVar") => Some(ModDestination::FilterVariation),
            (1, "kParamVar") => Some(ModDestination::Filter2Variation),
            (0, "kParamLevelOut") => Some(ModDestination::FilterOutputLevel),
            (1, "kParamLevelOut") => Some(ModDestination::Filter2OutputLevel),
            (1, "kParamWet") => Some(ModDestination::Filter2Wet),
            (0, "kParamWet") => Some(ModDestination::FilterWet),
            (1, "kParamFreq") => Some(ModDestination::Filter2Cutoff),
            (1, "kParamReso") => Some(ModDestination::Filter2Resonance),
            (1, "kParamDrive") => Some(ModDestination::Filter2Drive),
            (0, "kParamFreq") => Some(ModDestination::FilterCutoff),
            (0, "kParamReso") => Some(ModDestination::Resonance),
            (0, "kParamDrive") => Some(ModDestination::FilterDrive),
            _ => None,
        },
        "LFO" => {
            let slot = usize::try_from(instance).ok()?;
            match parameter {
                "kParamRate" => ModDestination::lfo_rate(slot),
                "kParamPhase" => ModDestination::lfo_phase(slot),
                "kParamSmooth" => ModDestination::lfo_smooth(slot),
                "kParamDelay" => ModDestination::lfo_delay(slot),
                _ => None,
            }
        }
        "Macro" if parameter == "kParamValue" => {
            ModDestination::macro_value(usize::try_from(instance).ok()?)
        }
        "Global" => match parameter {
            "kParamVoiceAmp" => Some(ModDestination::VoiceAmp),
            _ => None,
        },
        "Env" | "Envelope" => {
            let index = usize::try_from(instance).ok()?;
            match parameter {
                "kParamAttack" => ModDestination::envelope_attack(index),
                "kParamDecay" => ModDestination::envelope_decay(index),
                "kParamRelease" => ModDestination::envelope_release(index),
                "kParamSustain" => ModDestination::envelope_sustain(index),
                _ => None,
            }
        }
        _ => None,
    }
}

fn wavetable_relative<'a>(mode: Option<(&'a str, &'a Value)>) -> Option<&'a str> {
    let (kind, mode) = mode?;
    if kind != "WTOsc" {
        return None;
    }
    // `relativePathToWT` sits beside `plainParams` on the mode object, not
    // inside it (unlike the `kParam*` controls).
    mode.get("relativePathToWT")
        .and_then(Value::as_str)
        .filter(|path| !path.trim().is_empty())
}

fn load_wavetable(
    root: Option<&Path>,
    mode: Option<(&str, &Value)>,
    label: &str,
    activity: ImportActivity,
    diagnostics: &mut ImportDiagnostics,
) -> Option<CustomWavetable> {
    let relative = wavetable_relative(mode)?;
    let mut context = ImportContext {
        kind: ImportWarningKind::MissingDependency,
        activity,
        scope: ImportScope::Oscillator,
    };
    let Some(path) = root.and_then(|root| resolve_wavetable_asset(root, relative)) else {
        diagnostics.asset_failure(
            format!("wavetable:{label}"),
            format!("{label} could not find wavetable '{relative}'."),
            context,
        );
        return None;
    };
    match path
        .to_str()
        .ok_or_else(|| "resource path is not UTF-8".to_owned())
        .and_then(CustomWavetable::load_imported)
    {
        Ok(table) => Some(table),
        Err(error) => {
            context.kind = ImportWarningKind::Unsupported;
            diagnostics.asset_failure(
                format!("wavetable:{label}"),
                format!("{label} could not load wavetable '{relative}': {error}"),
                context,
            );
            None
        }
    }
}

/// Resolve a wavetable relative to either the `Tables` directory itself or its
/// parent library root (matching [`infer_content_root`]). Rejects `..` escapes.
fn resolve_wavetable_asset(root: &Path, relative: &str) -> Option<PathBuf> {
    let relative = relative.replace('\\', "/");
    let relative = relative.trim_start_matches('/');
    if relative.is_empty() {
        return None;
    }
    let path = Path::new(relative);
    if path.is_absolute() {
        return path.is_file().then(|| path.to_path_buf());
    }
    if !path
        .components()
        .all(|part| matches!(part, std::path::Component::Normal(_)))
    {
        return None;
    }
    let mut candidates = Vec::with_capacity(3);
    candidates.push(root.join(path));
    candidates.push(root.join("Tables").join(path));
    if root
        .file_name()
        .is_some_and(|name| matches!(name.to_str(), Some("Samples" | "Multisamples")))
        && let Some(parent) = root.parent()
    {
        candidates.push(parent.join("Tables").join(path));
    }
    candidates.into_iter().find(|candidate| candidate.is_file())
}

/// Imported FX rack plus the preset module-ID lookup needed by ModSlots.
struct ImportedFx {
    modules: Vec<SynthFx>,
    /// the preset `destModuleID` (`rack * 100 + position`) -> (class, imported index).
    /// The lookup is a Vec sized for the three racks and is built only on the
    /// load path; the audio thread only sees the flat `modules` chain.
    by_id: Vec<Option<(SynthFxType, usize)>>,
}

impl ImportedFx {
    fn insert(&mut self, id: usize, fx_type: SynthFxType, index: usize) {
        if self.by_id.len() <= id {
            self.by_id.resize(id + 1, None);
        }
        self.by_id[id] = Some((fx_type, index));
    }

    fn get(&self, id: i64) -> Option<(SynthFxType, usize)> {
        usize::try_from(id)
            .ok()
            .and_then(|id| self.by_id.get(id).copied().flatten())
    }
}

/// Collect one rack's modules in import order; `preset_id` is `rack * 100 +
/// position`, the id ModSlots address.
fn collect_rack_modules(
    data: &Value,
    rack: usize,
    diagnostics: &mut ImportDiagnostics,
) -> Vec<(usize, SynthFx)> {
    let Some(items) = data
        .get(format!("FXRack{rack}"))
        .and_then(|rack| rack.get("FX"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    if items.len() > MAX_RACK_ITEMS {
        diagnostics.warn(
            "fx-rack-item-budget",
            "FX rack exceeds 100 modules and was not imported.",
        );
        return Vec::new();
    }
    let mut modules = Vec::new();
    for (position, item) in items.iter().enumerate() {
        let preset_id = rack * 100 + position;
        let Some((module_name, module)) = preset_fx_module(item) else {
            continue;
        };
        let mut fx_type = preset_fx_type(module_name, item.get("type").and_then(Value::as_f64));
        if fx_type == Some(SynthFxType::Compressor)
            && plain_num(Some(module), "kParamMultiband")
                .map(|value| value >= 0.5)
                .unwrap_or(false)
        {
            fx_type = Some(SynthFxType::Multiband);
        }
        let enabled = flag(Some(module), "kParamEnable", true)
            && !(fx_type == Some(SynthFxType::Filter) && filter_type_bypassed(Some(module)));
        let context = ImportContext {
            kind: ImportWarningKind::Unsupported,
            activity: effect_activity(enabled),
            scope: ImportScope::Effect,
        };
        let Some(fx_type) = fx_type else {
            diagnostics.record(
                format!("fx-module:{module_name}"),
                format!(
                    "FX module '{module_name}' has no OpenSynth FX equivalent; skipped level-neutrally"
                ),
                context,
            );
            continue;
        };
        let filter_slope = (fx_type == SynthFxType::Filter)
            .then(|| imported_rack_filter_slope(module))
            .flatten();
        let is_formant_filter = fx_type == SynthFxType::Filter
            && plain_str(Some(module), "kParamType")
                .or_else(|| plain_str(Some(module), "kParamMode"))
                .is_some_and(|id| id.to_ascii_lowercase().starts_with("formant"));
        let mut fx = SynthFx {
            fx_type,
            enabled,
            params: preset_fx_params(fx_type, module, filter_slope, diagnostics, context),
            impulse: None,
            filter_cutoff: if is_formant_filter {
                RackFilterCutoff::FullRange
            } else {
                RackFilterCutoff::Native
            },
            filter_slope,
        };
        // Splitter counts address the preset modules; skipped children shift the
        // branches, so rewrite the counts in imported units.
        if let Some(counts) = splitter_imported_counts(module_name, module, items, position) {
            for (name, value) in counts {
                fx.set_param(name, value);
            }
        } else if matches!(module_name, "FXSplit" | "FXSplit3" | "FXSplitMS") {
            diagnostics.warn(
                "invalid-fx-split-count",
                "Malformed FX splitter child count was skipped.",
            );
            continue;
        }
        modules.push((preset_id, fx));
    }
    modules
}

fn configure_impulse(
    fx: &mut SynthFx,
    module: &Value,
    content_root: Option<&Path>,
    diagnostics: &mut ImportDiagnostics,
    context: ImportContext,
) {
    let embedded = module.get("embeddedIR").filter(|value| !value.is_null());
    let relative = module
        .get("relativePathToIR")
        .and_then(Value::as_str)
        .filter(|path| !path.trim().is_empty());
    let impulse = if let Some(embedded) = embedded {
        read_embedded_impulse(embedded, module.get("sampleRate"))
            .map(|impulse| (impulse, false))
            .map_err(str::to_owned)
    } else if let Some(relative) = relative {
        resolve_impulse(relative, content_root)
            .ok_or_else(|| format!("Impulse file '{relative}' is unavailable."))
            .and_then(|path| oc_synth_core::sampler::decode_convolution_impulse(&path))
            .map(|decoded| (decoded.impulse, decoded.truncated))
    } else {
        return;
    };
    match impulse {
        Ok((impulse, truncated)) => {
            let scale = plain_num(Some(module), "kParamSize").unwrap_or(100.0) / 100.0;
            fx.impulse = Some(std::sync::Arc::new(impulse.with_duration_scale(scale)));
            if plain_num(Some(module), "kParamPredelay").is_none()
                && plain_num(Some(module), "kParamPreDelay").is_none()
            {
                fx.set_param("predelay", 0.0);
            }
            if plain_num(Some(module), "kParamDamping").is_none()
                && plain_num(Some(module), "kParamDamp").is_none()
            {
                fx.set_param("damp", 0.0);
            }
            if plain_num(Some(module), "kParamWidth").is_none() {
                fx.set_param("width", 1.0);
            }
            diagnostics.record(
                if truncated {
                    "fx-convolution-impulse-truncated"
                } else {
                    "fx-convolution-impulse"
                },
                if truncated {
                    "The supplied impulse exceeds the convolution budget; OpenSynth uses its initial segment."
                } else {
                    "Convolution uses the supplied impulse and applies its imported duration scale within the playback budget."
                },
                ImportContext { kind: ImportWarningKind::Approximation, ..context },
            );
        }
        Err(error) => {
            fx.enabled = false;
            diagnostics.record(
                "fx-convolution-impulse-unavailable",
                format!("Convolution is bypassed. {error}"),
                ImportContext {
                    kind: ImportWarningKind::MissingDependency,
                    ..context
                },
            );
        }
    }
}

fn read_embedded_impulse(
    data: &Value,
    rate: Option<&Value>,
) -> Result<oc_synth_fx::ConvolutionImpulse, &'static str> {
    use oc_synth_fx::ConvolutionImpulse;
    const INVALID: &str =
        "Embedded convolution impulse is malformed or exceeds the supported size.";
    let data = data
        .as_array()
        .filter(|channels| (1..=2).contains(&channels.len()))
        .ok_or(INVALID)?;
    let rate = rate
        .and_then(number_as_i64)
        .and_then(|rate| u32::try_from(rate).ok())
        .ok_or(INVALID)?;
    let read = |value: &Value| -> Result<Vec<f32>, &'static str> {
        let values = value
            .as_array()
            .filter(|values| (1..=ConvolutionImpulse::MAX_FRAMES).contains(&values.len()))
            .ok_or(INVALID)?;
        values
            .iter()
            .map(|value| value.as_f64().map(|value| value as f32).ok_or(INVALID))
            .collect()
    };
    let left = read(&data[0])?;
    let right = data.get(1).map(read).transpose()?.unwrap_or_default();
    ConvolutionImpulse::new(rate, left, right)
}

fn resolve_impulse(relative: &str, content_root: Option<&Path>) -> Option<PathBuf> {
    let root = content_root?;
    let relative = relative.trim().replace('\\', "/");
    let relative = Path::new(&relative);
    if relative.components().any(|part| {
        !matches!(
            part,
            std::path::Component::Normal(_) | std::path::Component::CurDir
        )
    }) {
        return None;
    }
    [
        root.join("Impulses"),
        root.parent().unwrap_or(root).join("Impulses"),
        root.to_path_buf(),
    ]
    .into_iter()
    .filter_map(|root| root.canonicalize().ok())
    .find_map(|root| {
        let candidate = root.join(relative).canonicalize().ok()?;
        (candidate.starts_with(root) && candidate.is_file()).then_some(candidate)
    })
}

fn import_voice_fx_routing(
    data: &Value,
    modulated_sends: [bool; 2],
    diagnostics: &mut ImportDiagnostics,
) -> Option<VoiceFxRouting> {
    let mut needs_routing = modulated_sends.into_iter().any(|bus| bus);
    let mut slot = |index: usize| {
        let module = data.get(format!("RoutingSlot{index}"));
        let sends = ["kParamFXBus1Level", "kParamFXBus2Level"]
            .map(|key| normalize_percent(plain_num(module, key).unwrap_or(0.0)).powi(3));
        let output = match plain_str(module, "kParamRoutingDest") {
            Some("kRoutingDestNone") => VoiceOutput::Silent,
            Some("kRoutingDestDirect") => VoiceOutput::Direct,
            Some("kRoutingDestFilter") if index >= 5 => VoiceOutput::OtherFilter,
            _ => VoiceOutput::Rack,
        };
        needs_routing |=
            sends != [0.0; 2] || matches!(output, VoiceOutput::Silent | VoiceOutput::Direct);
        VoiceFxRoute { sends, output }
    };
    let mut routing = VoiceFxRouting {
        sources: std::array::from_fn(&mut slot),
        filters: std::array::from_fn(|index| slot(5 + index)),
    };
    if routing
        .filters
        .iter()
        .all(|route| route.output == VoiceOutput::OtherFilter)
    {
        diagnostics.warn(
            "filter-cycle",
            "Cyclic voice filter routing uses a serial chain.",
        );
        routing.filters[1].output = VoiceOutput::Rack;
    }
    needs_routing.then_some(routing)
}

/// Build the imported rack tree. Per-voice sends enter separate parallel
/// branches; the main chain runs after the branch sum.
fn import_fx(
    data: &Value,
    routing: Option<&VoiceFxRouting>,
    modulated_sends: [bool; 2],
    content_root: Option<&Path>,
    diagnostics: &mut ImportDiagnostics,
) -> ImportedFx {
    let mut imported = ImportedFx {
        modules: Vec::new(),
        by_id: Vec::new(),
    };
    let sends = routing.map_or([false; 2], |routing| {
        std::array::from_fn(|bus| {
            modulated_sends[bus]
                || routing
                    .sources
                    .iter()
                    .chain(&routing.filters)
                    .any(|route| route.sends[bus] > 0.0)
        })
    });
    let has_sends = sends.into_iter().any(|bus| bus);
    let main_budget = MAX_SYNTH_FX - usize::from(has_sends);
    let mut main = collect_rack_modules(data, 0, diagnostics);
    if main.len() > main_budget {
        diagnostics.warn(
            "fx-module-budget",
            format!(
                "Preset has {} FX modules; OpenSynth keeps the first {main_budget}",
                main.len()
            ),
        );
        main.truncate(main_budget);
    }
    let mut buses: [Vec<(usize, SynthFx)>; 2] = [Vec::new(), Vec::new()];
    for rack in 1..=2 {
        if !sends[rack - 1] {
            continue;
        }
        buses[rack - 1] = collect_rack_modules(data, rack, diagnostics);
    }
    let bus_total: usize = buses.iter().map(Vec::len).sum();
    if bus_total > 0 {
        let budget = MAX_SYNTH_FX.saturating_sub(1 + main.len());
        if bus_total > budget {
            diagnostics.warn(
                "fx-bus-budget",
                format!(
                    "Preset has {bus_total} bus FX modules; OpenSynth keeps {budget} after the main chain"
                ),
            );
            let keep = buses[0].len().min(budget);
            buses[0].truncate(keep);
            buses[1].truncate(budget - keep);
        }
    }
    // An empty bus still passes the send through its return fader.
    if !has_sends {
        push_modules(&mut imported, main, data, content_root, diagnostics);
        return imported;
    }
    // Branch 1 is the dry path; branches 2 and 3 are the two bus sends.
    let mut parallel = SynthFx::new(SynthFxType::ParallelRack);
    parallel.set_param("count2", buses[0].len() as f64);
    parallel.set_param("count3", buses[1].len() as f64);
    parallel.set_param("gain2", f64::from(sends[0]));
    parallel.set_param("gain3", f64::from(sends[1]));
    let global = data.get("Global0");
    for (parameter, key) in [
        ("return2", "kParamFXBus1Vol"),
        ("return3", "kParamFXBus2Vol"),
    ] {
        parallel.set_param(
            parameter,
            2.0 * plain_num(global, key).unwrap_or(0.5).clamp(0.0, 1.0),
        );
    }
    imported.modules.push(parallel);
    let [bus1, bus2] = buses;
    push_modules(&mut imported, bus1, data, content_root, diagnostics);
    push_modules(&mut imported, bus2, data, content_root, diagnostics);
    push_modules(&mut imported, main, data, content_root, diagnostics);
    imported
}

fn push_modules(
    imported: &mut ImportedFx,
    modules: Vec<(usize, SynthFx)>,
    data: &Value,
    content_root: Option<&Path>,
    diagnostics: &mut ImportDiagnostics,
) {
    for (id, mut fx) in modules {
        if fx.fx_type == SynthFxType::Conv
            && let Some((_, module)) = data
                .get(format!("FXRack{}", id / 100))
                .and_then(|rack| rack.get("FX"))
                .and_then(|items| items.get(id % 100))
                .and_then(preset_fx_module)
        {
            let context = ImportContext {
                kind: ImportWarningKind::Unsupported,
                activity: effect_activity(fx.enabled),
                scope: ImportScope::Effect,
            };
            configure_impulse(&mut fx, module, content_root, diagnostics, context);
        }
        let index = imported.modules.len();
        imported.insert(id, fx.fx_type, index);
        imported.modules.push(fx);
    }
}

/// Count the children this importer keeps. An unsupported child would otherwise
/// make a branch consume the next branch's modules; nested splitters count once.
fn splitter_imported_counts(
    module_name: &str,
    module: &Value,
    items: &[Value],
    position: usize,
) -> Option<Vec<(&'static str, f64)>> {
    let (keys, names): ([&str; 3], [&'static str; 3]) = match module_name {
        "FXSplit" => (
            ["kParamModuleCount1", "kParamModuleCount2", ""],
            ["count1", "count2", ""],
        ),
        "FXSplit3" => (
            [
                "kParamModuleCount1",
                "kParamModuleCount2",
                "kParamModuleCount3",
            ],
            ["count1", "count2", "count3"],
        ),
        "FXSplitMS" => (
            ["kParamModuleCount1", "kParamModuleCount2", ""],
            ["count1", "count2", ""],
        ),
        _ => return None,
    };
    let mut cursor = position.checked_add(1)?;
    if items.len() > MAX_RACK_ITEMS {
        return None;
    }
    let mut counts = Vec::new();
    for (key, name) in keys.iter().zip(names.iter()) {
        if key.is_empty() {
            continue;
        }
        let raw = plain_num(Some(module), key).unwrap_or(0.0).round();
        let remaining = items.len().saturating_sub(cursor);
        if !raw.is_finite() || raw < 0.0 || raw > remaining as f64 {
            return None;
        }
        let count = raw as usize;
        let mut imported = 0;
        for _ in 0..count {
            if let Some((child_name, _)) = items.get(cursor).and_then(preset_fx_module)
                && preset_fx_type(
                    child_name,
                    items[cursor].get("type").and_then(Value::as_f64),
                )
                .is_some()
            {
                imported += 1;
            }
            cursor += 1;
        }
        counts.push((*name, imported as f64));
    }
    Some(counts)
}

fn preset_fx_module(item: &Value) -> Option<(&str, &Value)> {
    item.as_object()?
        .iter()
        .find(|(key, value)| key.starts_with("FX") && value.is_object())
        .map(|(key, value)| (key.as_str(), value))
}

/// Map preset FX destinations to controls supported by the prepared rack.
/// Other destinations are diagnosed and remain in the source preset.
fn fx_mod_param(fx_type: SynthFxType, parameter: &str) -> Option<FxParam> {
    let param = match (fx_type, parameter) {
        (_, "kParamWet") => FxParam::Wet,
        (SynthFxType::Reverb, "kParamSize") => FxParam::ReverbSize,
        (SynthFxType::Reverb, "kParamDamp") => FxParam::Damp,
        (SynthFxType::Reverb, "kParamPreDelay" | "kParamDelay") => FxParam::Predelay,
        (SynthFxType::Reverb, "kParamFreqB") => FxParam::Freq1,
        (SynthFxType::Reverb, "kParamFreqC") => FxParam::Freq2,
        (SynthFxType::Reverb, "kParamLow") => FxParam::ReverbLow,
        (SynthFxType::Reverb, "kParamHigh") => FxParam::ReverbHigh,
        (
            SynthFxType::Delay
            | SynthFxType::Reverb
            | SynthFxType::Flanger
            | SynthFxType::Phaser
            | SynthFxType::Chorus,
            "kParamFeedback",
        ) => FxParam::Feedback,
        (SynthFxType::Flanger | SynthFxType::Phaser | SynthFxType::Chorus, "kParamDepth") => {
            FxParam::Depth
        }
        (SynthFxType::Phaser, "kParamFreq") => FxParam::Cutoff,
        (SynthFxType::Phaser, "kParamDepth2") => FxParam::Depth2,
        (SynthFxType::Chorus, "kParamFilt") => FxParam::Lpf,
        (SynthFxType::Eq3, "kParamGain1") => FxParam::Gain1,
        (SynthFxType::Eq3, "kParamGain2") => FxParam::Gain2,
        (SynthFxType::Eq3, "kParamFreq1") => FxParam::Freq1,
        (SynthFxType::Eq3, "kParamFreq2") => FxParam::Freq2,
        (SynthFxType::Distortion | SynthFxType::Drive | SynthFxType::Filter, "kParamDrive") => {
            FxParam::Drive
        }
        (SynthFxType::Distortion | SynthFxType::Drive, "kParamLevel") => FxParam::Level,
        (SynthFxType::Distortion | SynthFxType::Delay, "kParamBW") => FxParam::Bandwidth,
        (SynthFxType::Distortion, "kParamFilterShape" | "kParamLPHP") => FxParam::FilterShape,
        (SynthFxType::Distortion | SynthFxType::Delay, "kParamFreq") => FxParam::Tone,
        (SynthFxType::Filter, "kParamFreq") => FxParam::Cutoff,
        (SynthFxType::Filter, "kParamReso") => FxParam::Resonance,
        (SynthFxType::Filter, "kParamVar") => FxParam::Variation,
        (SynthFxType::Chorus | SynthFxType::Phaser | SynthFxType::Flanger, "kParamRate") => {
            FxParam::Rate
        }
        (SynthFxType::HyperD, "kParamRate") => FxParam::Rate,
        (SynthFxType::HyperD, "kParamDetune") => FxParam::Depth,
        (SynthFxType::HyperD, "kParamSize" | "kParamDimESize") => FxParam::DimSize,
        (SynthFxType::HyperD, "kParamWet2" | "kParamDimMix" | "kParamDimEWet") => FxParam::DimWet,
        (SynthFxType::HyperD, "kParamSpread") => FxParam::Spread,
        (SynthFxType::Bode, "kParamShift") => FxParam::Shift,
        (SynthFxType::Bode, "kParamFeedback") => FxParam::Feedback,
        (SynthFxType::Bode, "kParamOutputMix") => FxParam::OutputMix,
        (SynthFxType::Bode, "kParamOutputWidth") => FxParam::OutputWidth,
        (SynthFxType::Bode, "kParamDelayTime") => FxParam::DelayTime,
        (SynthFxType::Bode, "kParamRange") => FxParam::Range,
        (SynthFxType::Bode, "kParamBlur") => FxParam::Blur,
        (SynthFxType::Utils, "kParamWidth") => FxParam::Width,
        (SynthFxType::Utils, "kParamHPF") => FxParam::Hpf,
        (SynthFxType::Utils, "kParamLPF") => FxParam::Lpf,
        (SynthFxType::Utils, "kParamBalance") => FxParam::Balance,
        (SynthFxType::Eq3, "kParamReso1") => FxParam::Reso1,
        (SynthFxType::Eq3, "kParamReso2") => FxParam::Reso2,
        (SynthFxType::Delay | SynthFxType::Flanger | SynthFxType::Chorus, "kParamTimeL") => {
            FxParam::Time
        }
        (SynthFxType::Compressor, "kParamThreshold" | "kParamThresh") => {
            FxParam::CompressorThreshold
        }
        (SynthFxType::Compressor | SynthFxType::Multiband, "kParamMakeup") => FxParam::Makeup,
        (SynthFxType::Multiband, "kParamGain0") => FxParam::Band1Makeup,
        (SynthFxType::Multiband, "kParamGain1") => FxParam::Band2Makeup,
        (SynthFxType::Multiband, "kParamGain2") => FxParam::Band3Makeup,
        (SynthFxType::Multiband, "kParamThresh") => FxParam::MultibandThreshold,
        (SynthFxType::Split | SynthFxType::Split3, "kParamFreq") => FxParam::SplitFreq,
        (
            SynthFxType::Split
            | SynthFxType::Split3
            | SynthFxType::SplitMs
            | SynthFxType::ParallelRack,
            "kParamGain1",
        ) => FxParam::BranchGain1,
        (
            SynthFxType::Split
            | SynthFxType::Split3
            | SynthFxType::SplitMs
            | SynthFxType::ParallelRack,
            "kParamGain2",
        ) => FxParam::BranchGain2,
        (SynthFxType::Split3 | SynthFxType::ParallelRack, "kParamGain3") => FxParam::BranchGain3,
        (_, "kParamLevelOut") => FxParam::LevelOut,
        _ => return None,
    };
    param.supports_fx_type(fx_type).then_some(param)
}

/// Translate the preset ModSlots whose `destModuleTypeString` starts with `FX` into
/// real patch routes. The lookup goes through [`ImportedFx::by_id`], so skipped
/// modules and rack offsets cannot mis-address the flattened chain.
fn import_fx_mod_routes(
    data: &Value,
    imported: &ImportedFx,
    paths: &[bool; 10],
    diagnostics: &mut ImportDiagnostics,
) -> Vec<FxModRoute> {
    let mut routes = Vec::new();
    for slot in 0..MOD_SLOT_COUNT {
        let Some(module) = data.get(format!("ModSlot{slot}")) else {
            continue;
        };
        let Some(destination_module) = module.get("destModuleTypeString").and_then(Value::as_str)
        else {
            continue;
        };
        if !destination_module.starts_with("FX") {
            continue;
        }
        let Some(amount) = modulation_amount(module) else {
            continue;
        };
        let source_values = module.get("source").and_then(Value::as_array);
        let source_id = source_values
            .and_then(|values| values.first())
            .and_then(number_as_i64);
        if source_id == Some(0) {
            continue;
        }
        let mut context = ImportContext {
            kind: ImportWarningKind::Unsupported,
            activity: ImportActivity::Unknown,
            scope: ImportScope::EffectRoute,
        };
        let destination_param = module.get("destModuleParamName").and_then(Value::as_str);
        let destination_id = module.get("destModuleID").and_then(number_as_i64);
        let (Some(destination_param), Some(destination_id)) = (destination_param, destination_id)
        else {
            diagnostics.record(
                format!("fx-route-target-missing:{destination_module}"),
                format!(
                    "An FX route to '{destination_module}' is missing its module ID or parameter."
                ),
                context,
            );
            continue;
        };
        let Some((fx_type, fx_index)) = imported.get(destination_id) else {
            diagnostics.record(
                format!("fx-route-target-unavailable:{destination_module}"),
                format!("The FX route's '{destination_module}' module is unavailable in the imported rack; the route is omitted."),
                context,
            );
            continue;
        };
        // The preset names both compressor modes FXComp. All other routes must
        // agree with the identified module's class.
        let expected_type = preset_fx_type(destination_module, None);
        if expected_type != Some(fx_type)
            && !matches!(
                (expected_type, fx_type),
                (Some(SynthFxType::Compressor), SynthFxType::Multiband)
            )
        {
            diagnostics.record(
                format!("fx-route-module-mismatch:{destination_module}"),
                format!("The FX route's module ID refers to a different effect than '{destination_module}'; the route is omitted."),
                context,
            );
            continue;
        }
        context.activity = effect_activity(imported.modules[fx_index].enabled);
        let Some(mut parameter) = fx_mod_param(fx_type, destination_param) else {
            diagnostics.record(
                format!("fx-route:{destination_module}.{destination_param}"),
                format!(
                    "FX route destination '{destination_module}.{destination_param}' has no engine parameter; the route is omitted."
                ),
                context,
            );
            continue;
        };
        if fx_type == SynthFxType::Delay
            && parameter == FxParam::Time
            && imported.modules[fx_index]
                .param("quarters")
                .is_some_and(|quarters| quarters > 0.0)
        {
            // Tempo-synced delays modulate their active `quarters` slot.
            parameter = FxParam::Quarters;
        }
        let Some(source) = source_id.and_then(|id| import_mod_source(id, paths)) else {
            let id = source_id.map_or_else(|| "missing".to_owned(), |id| id.to_string());
            diagnostics.record(
                format!("fx-route-source:{id}"),
                modulation_source_unavailable("FX modulation source", source_id),
                context,
            );
            continue;
        };
        let auxiliary = source_values.and_then(|values| values.get(1));
        let auxiliary_id = auxiliary.and_then(number_as_i64);
        let (auxiliary, scale) = match auxiliary_id {
            None if auxiliary.is_none_or(Value::is_null) => (None, 1.0),
            Some(0) => (None, 1.0),
            Some(FIXED_MOD_SOURCE) => (
                None,
                static_auxiliary_depth(module, ModSource::Constant, 1.0),
            ),
            id => {
                let Some(source) = id.and_then(|id| import_mod_source(id, paths)) else {
                    let id = id.map_or_else(|| "invalid".to_owned(), |id| id.to_string());
                    diagnostics.record(
                        format!("fx-route-aux-source:{id}"),
                        format!("FX auxiliary source '{id}' cannot be represented; the route is omitted."),
                        context,
                    );
                    continue;
                };
                let curve = auxiliary_input_curve(module);
                if curve.is_none() && flag(Some(module), "kParamAuxCurveData", false) {
                    diagnostics.record(
                        "fx-route-aux-curve",
                        "The FX auxiliary transfer curve is malformed or too large; the route uses an unshaped input.",
                        ImportContext { kind: ImportWarningKind::Approximation, ..context },
                    );
                }
                let auxiliary = FxAuxiliary {
                    source,
                    inverted: flag(Some(module), "kParamAuxInverted", false),
                    curve,
                };
                (Some(auxiliary), 1.0)
            }
        };
        let amount = (amount * scale).clamp(-1.0, 1.0);
        if amount == 0.0 {
            continue;
        }
        let input_curve = if flag(Some(module), "kParamMainCurveData", false) {
            let curve = module
                .get("flex")
                .and_then(|curves| curves.get(0))
                .and_then(mod_input_curve);
            let (kind, class, message) = if curve.is_some() {
                (
                    ImportWarningKind::Approximation,
                    "fx-route-input-curve-segments",
                    "FX modulation input uses the stored points with the native envelope bend law.",
                )
            } else {
                (
                    ImportWarningKind::Unsupported,
                    "fx-route-input-curve-unavailable",
                    "The FX input curve is malformed or too large; the route uses an unshaped input.",
                )
            };
            diagnostics.record(class, message, ImportContext { kind, ..context });
            curve
        } else {
            None
        };
        let bipolar = flag(Some(module), "kParamBipolar", false);
        // Center a unipolar input without doubling the fader sweep. The
        // engine's bipolar coordinate has twice the centered input's span.
        let amount = if bipolar
            && !mod_source_is_bipolar(source)
            && matches!(
                parameter,
                FxParam::LevelOut
                    | FxParam::Gain1
                    | FxParam::Gain2
                    | FxParam::Band1Makeup
                    | FxParam::Band2Makeup
                    | FxParam::Band3Makeup
                    | FxParam::MultibandThreshold
            ) {
            amount * 0.5
        } else {
            amount
        };
        let curve_in = plain_num(Some(module), "kParamCurveIn")
            .map(|value| (value / 100.0).clamp(-1.0, 1.0))
            .unwrap_or(0.0);
        let aux_curve = if auxiliary.is_some() {
            plain_num(Some(module), "kParamAuxCurve")
                .map(|value| (value / 100.0).clamp(-1.0, 1.0))
                .unwrap_or(0.0)
        } else {
            0.0
        };
        let curve_out = plain_num(Some(module), "kParamCurveOut")
            .map(|value| (value / 100.0).clamp(-1.0, 1.0))
            .unwrap_or(0.0);
        let slew_up = plain_num(Some(module), "kParamSmoothRise")
            .map(mod_route_slew_seconds)
            .unwrap_or(0.0);
        let slew_down = plain_num(Some(module), "kParamSmoothFall")
            .map(mod_route_slew_seconds)
            .unwrap_or(0.0);
        if parameter == FxParam::MultibandThreshold
            && [
                "band1_ratio_below",
                "band2_ratio_below",
                "band3_ratio_below",
            ]
            .into_iter()
            .any(|key| {
                imported.modules[fx_index]
                    .param(key)
                    .is_some_and(|ratio| ratio > 1.0)
            })
        {
            diagnostics.record(
                "fx-threshold-route:multiband:upward",
                "Global threshold modulation moves the down-compression knees. Upward compression uses the individual band thresholds.",
                ImportContext { kind: ImportWarningKind::Approximation, ..context },
            );
        }
        routes.push(FxModRoute {
            input_curve,
            auxiliary,
            source,
            fx_index,
            parameter,
            amount,
            bipolar,
            curve_in,
            aux_curve,
            curve_out,
            slew_up,
            slew_down,
        });
    }
    routes
}

/// the preset's serialized FX `type` enum, in preset order. Ids 9 (HyperD) and 11
/// (Conv) use the engine's own widener and convolver; see `docs/fx-hyperd-conv.md`.
const PRESET_FX_TYPES: [SynthFxType; 16] = [
    SynthFxType::Distortion, // 0
    SynthFxType::Flanger,    // 1
    SynthFxType::Phaser,     // 2
    SynthFxType::Chorus,     // 3
    SynthFxType::Delay,      // 4
    SynthFxType::Compressor, // 5
    SynthFxType::Reverb,     // 6
    SynthFxType::Eq3,        // 7
    SynthFxType::Filter,     // 8
    SynthFxType::HyperD,     // 9 HyperD
    SynthFxType::Bode,       // 10
    SynthFxType::Conv,       // 11 Conv
    SynthFxType::Utils,      // 12
    SynthFxType::Split,      // 13
    SynthFxType::Split3,     // 14
    SynthFxType::SplitMs,    // 15
];

/// the preset serializes the FX class both as a `FX*` key and a numeric `type`.
/// Module names are authoritative; the numeric table is a fallback.
fn preset_fx_type(module_name: &str, type_index: Option<f64>) -> Option<SynthFxType> {
    let named = match module_name {
        "FXDistortion" => Some(SynthFxType::Distortion),
        "FXComp" => Some(SynthFxType::Compressor),
        "FXEQ" => Some(SynthFxType::Eq3),
        "FXDelay" => Some(SynthFxType::Delay),
        "FXReverb" => Some(SynthFxType::Reverb),
        "FXChorus" => Some(SynthFxType::Chorus),
        "FXFlanger" => Some(SynthFxType::Flanger),
        "FXPhaser" => Some(SynthFxType::Phaser),
        "FXFilter" => Some(SynthFxType::Filter),
        "FXUtils" => Some(SynthFxType::Utils),
        "FXSplit" => Some(SynthFxType::Split),
        "FXSplit3" => Some(SynthFxType::Split3),
        "FXSplitMS" => Some(SynthFxType::SplitMs),
        "FXBode" => Some(SynthFxType::Bode),
        "FXHyperD" => Some(SynthFxType::HyperD),
        "FXConv" => Some(SynthFxType::Conv),
        _ => None,
    };
    let inferred = type_index.and_then(preset_fx_type_from_index);
    if let (Some(named), Some(inferred)) = (named, inferred)
        && named != inferred
    {
        log::warn!(
            "Preset FX module '{module_name}' disagrees with its numeric type; using the module name"
        );
    }
    named.or(inferred)
}

fn preset_fx_type_from_index(index: f64) -> Option<SynthFxType> {
    let index = index.round();
    if !(0.0..PRESET_FX_TYPES.len() as f64).contains(&index) {
        return None;
    }
    PRESET_FX_TYPES.get(index as usize).copied()
}

/// the preset FXEQ band type: 0 = shelf, 1 = bell, 2 = cut. Band 1 is the low band
/// (low shelf / low cut) and band 2 the high band (high shelf / high cut).
fn eq_band_type(value: Option<f64>) -> Option<f64> {
    value.map(|value| value.round().clamp(0.0, 2.0))
}

// Resolve the stored control into straight note lengths at the current tempo.
fn import_delay_quarters(time: f64) -> f64 {
    match time {
        time if time < 0.00125 => 1.0 / 256.0,
        time if time < 0.0025 => 1.0 / 64.0,
        time if time < 0.00625 => 1.0 / 32.0,
        time if time < 0.015625 => 1.0 / 16.0,
        time if time < 0.032 => 1.0 / 8.0,
        time if time < 0.062 => 1.0 / 4.0,
        time if time < 0.109 => 1.0 / 2.0,
        time if time < 0.18 => 1.0,
        time if time < 0.279 => 2.0,
        _ => oc_device_schema::delay::MAX_QUARTERS,
    }
}

fn preset_fx_params(
    fx_type: SynthFxType,
    module: &Value,
    filter_slope: Option<RackFilterSlope>,
    diagnostics: &mut ImportDiagnostics,
    context: ImportContext,
) -> Vec<(String, f64)> {
    let mut fx = SynthFx::new(fx_type);
    let mut set = |name: &str, value: Option<f64>| {
        if let Some(value) = value.filter(|value| value.is_finite()) {
            fx.set_param(name, value);
        }
    };
    // Every the preset key read by the mapping is recorded, so the parameter scan
    // below can report the ones this module class cannot represent.
    let consumed = std::cell::RefCell::new(std::collections::HashSet::new());
    let number = |key: &str| {
        consumed.borrow_mut().insert(key.to_string());
        plain_num(Some(module), key)
    };
    match fx_type {
        SynthFxType::Drive => {
            set("drive", number("kParamDrive").map(|value| value / 100.0));
            set("tone", number("kParamFreq").map(frequency_to_tone));
            // `level` is the native wet trim; the preset has no such knob, so the
            // imported module keeps it neutral and uses `level_out` instead.
            set("level", Some(1.0));
            set("mix", number("kParamWet").map(|value| value / 100.0));
        }
        SynthFxType::Distortion => {
            let raw_freq = number("kParamFreq");
            set("drive", number("kParamDrive").map(|value| value / 100.0));
            set("tone", raw_freq.map(frequency_to_tone));
            set("level", Some(1.0));
            set("mix", number("kParamWet").map(|value| value / 100.0));
            // Bandwidth / focus (`kParamBW`); 0 keeps the one-pole tone / flat SVF.
            set("bw", number("kParamBW").map(|value| value.clamp(0.0, 8.0)));
            // 2..16 shaper stages. The mode is not mapped: the stored value is
            // a family name with no established correspondence to our palette.
            set(
                "stages",
                number("kParamNumStages").map(|value| value.round().clamp(2.0, 16.0)),
            );
            // `kParamPrePost` uses 0 (or omitted) = Off, 1 = Pre, 2 = Post,
            // whereas native `filter_pos` uses 0 = Post, 1 = Pre, 2 = Off.
            let filter_pos = number("kParamPrePost")
                .map(|v| match v.round() as i32 {
                    1 => 1.0,
                    2 => 0.0,
                    _ => 2.0,
                })
                .or_else(|| {
                    plain_str(Some(module), "kParamFilterPos").and_then(|label| {
                        match label.trim().to_ascii_lowercase().as_str() {
                            "post" | "0" => Some(0.0),
                            "pre" | "1" => Some(1.0),
                            "off" | "none" | "2" => Some(2.0),
                            _ => None,
                        }
                    })
                })
                .or_else(|| number("kParamFilterPos").map(|v| v.round().clamp(0.0, 2.0)))
                .unwrap_or(2.0);
            set("filter_pos", Some(filter_pos));
            // `kParamLPHP` runs 0 = LP, 50 = BP, 100 = HP, matching native
            // `filter_shape` (0 = LP, 0.5 = BP, 1 = HP). When the filter is
            // active (`Pre`/`Post`) and `kParamFreq` is omitted, default cutoff
            // to the bottom of the tone range so HP-biased shapes stay open.
            let filter_shape = number("kParamLPHP")
                .or_else(|| number("kParamFilterShape"))
                .map(percent_or_normalized);
            set("filter_shape", filter_shape);
            if filter_pos != 2.0 && raw_freq.is_none() && filter_shape.is_some_and(|s| s > 0.5) {
                set("tone", Some(0.0));
            }
        }
        SynthFxType::Compressor => {
            // The preset has no lookahead output limiter. Native rack modules
            // keep the limiter enabled by default.
            set("limiter", Some(0.0));
            set("import_gain_range", Some(1.0));
            // Crossovers default to the stored 120 Hz / 2.5 kHz pair; a
            // module that stores its own pair overrides them.
            set(
                "crossover_low",
                number("kParamXoverLow").map(|value| value.clamp(20.0, 20_000.0)),
            );
            set(
                "crossover_high",
                number("kParamXoverHi").map(|value| value.clamp(20.0, 20_000.0)),
            );
            // The normalized taper is peak-referenced. The RMS equivalent
            // is lower by a sine crest factor. When neither threshold key is
            // stored, default to the 0.5 normalized midpoint (-7.57 dB RMS).
            set(
                "threshold",
                Some(number("kParamThreshold").unwrap_or_else(|| {
                    let raw = number("kParamThresh").unwrap_or(0.5);
                    let threshold = preset_compressor_threshold(raw);
                    if raw < 0.0 {
                        threshold
                    } else {
                        (threshold - SINE_CREST_DB).max(oc_dsp::compander::SYNTH_MIN_THRESHOLD_DB)
                    }
                })),
            );
            set(
                "ratio",
                number("kParamRatio").map(|value| value.clamp(1.0, 1_000.0)),
            );
            set(
                "attack",
                number("kParamAttack").map(|value| value.clamp(0.1, 500.0)),
            );
            set(
                "release",
                number("kParamRelease").map(|value| value.clamp(5.0, 2_000.0)),
            );
            set(
                "ratio_below",
                number("kParamRatioBelow").map(preset_multiband_ratio_below),
            );
            // the preset stores the make-up as a linear amplitude; the device takes dB.
            set(
                "makeup",
                number("kParamMakeup").map(preset_compressor_makeup),
            );
            set(
                "mix",
                number("kParamWet").map(|value| (value / 100.0).clamp(0.0, 1.0)),
            );
            for (index, band) in [0, 1, 2].into_iter().enumerate() {
                set(
                    &format!("band{}_gain", index + 1),
                    number(&format!("kParamGain{band}")).map(|value| value.clamp(-24.0, 24.0)),
                );
            }
        }
        SynthFxType::Eq3 => {
            // Gains are dB, frequencies are Hz and `kParamReso` is a 0..100 Q
            // control; all three already match the engine's units.
            set(
                "low",
                number("kParamGain1").map(|value| value.clamp(-24.0, 24.0)),
            );
            set(
                "high",
                number("kParamGain2").map(|value| value.clamp(-24.0, 24.0)),
            );
            set(
                "low_freq",
                number("kParamFreq1").map(|value| value.clamp(20.0, 20_000.0)),
            );
            set(
                "high_freq",
                number("kParamFreq2").map(|value| value.clamp(20.0, 20_000.0)),
            );
            set("type1", eq_band_type(number("kParamType1")));
            set("type2", eq_band_type(number("kParamType2")));
            set(
                "reso1",
                number("kParamReso1").map(|value| value.clamp(0.0, 100.0)),
            );
            set(
                "reso2",
                number("kParamReso2").map(|value| value.clamp(0.0, 100.0)),
            );
        }
        SynthFxType::Delay => {
            let synced = number("kParamBeatSync").is_none_or(|value| value >= 0.5);
            for (time_key, offset_key, seconds_key, quarters_key, scale_key) in [
                (
                    "kParamTimeL",
                    "kParamOffsetL",
                    "time",
                    "quarters",
                    "time_scale",
                ),
                (
                    "kParamTimeR",
                    "kParamOffsetR",
                    "time_right",
                    "quarters_right",
                    "time_scale_right",
                ),
            ] {
                let time = number(time_key).unwrap_or(0.075);
                let scale = 2.0 * number(offset_key).unwrap_or(1.0).clamp(0.5, 1.5);
                set(scale_key, Some(scale));
                if synced {
                    set(quarters_key, Some(import_delay_quarters(time)));
                } else {
                    let seconds = (time * 0.5).clamp(oc_synth_fx::MIN_DELAY_SECONDS, 0.25);
                    set(seconds_key, Some(seconds));
                }
            }
            match number("kParamMode").unwrap_or(0.0) {
                0.0 => {}
                1.0 => set("ping_pong", Some(1.0)),
                _ => diagnostics.record(
                    "fx-delay-routing",
                    "This delay routing mode uses independent stereo echoes.",
                    ImportContext {
                        kind: ImportWarningKind::Approximation,
                        ..context
                    },
                ),
            }
            let (code, message) = if synced {
                (
                    "fx-delay-time-sync",
                    "Delay times use approximate straight divisions at project tempo. Each tap is limited to 1 ms–1.2 s.",
                )
            } else {
                (
                    "fx-delay-time-free",
                    "Delay times use an approximate conversion to seconds. Each tap is limited to 1 ms–1.2 s.",
                )
            };
            diagnostics.record(
                code,
                message,
                ImportContext {
                    kind: ImportWarningKind::Approximation,
                    ..context
                },
            );
            set(
                "feedback",
                number("kParamFeedback").map(|value| value / 100.0),
            );
            set("tone", number("kParamFreq").map(frequency_to_tone));
            set("bw", number("kParamBW").map(|value| value.clamp(0.0, 8.0)));
            set("link", number("kParamLink").map(flag_value));
            set("mix", number("kParamWet").map(|value| value / 100.0));
        }
        SynthFxType::Reverb => {
            let has_size = number("kParamSize");
            let raw_feedback = number("kParamFeedback");
            // `kParamSize` owns the decay; older presets without it fall back
            // to the feedback control. When both exist, `kParamFeedback` trims RT60.
            set(
                "size",
                has_size
                    .or(raw_feedback)
                    .map(|value| (value / 100.0).clamp(0.0, 1.0)),
            );
            if has_size.is_some() {
                set("feedback", raw_feedback.map(percent_or_normalized));
            }
            set(
                "damp",
                number("kParamDamp")
                    .map(percent_or_normalized)
                    .or_else(|| number("kParamFreq").map(percent_or_normalized))
                    .map(|value| value.clamp(0.0, 1.0)),
            );
            let predelay_sync = number("kParamPreDelayBeatSync")
                .or_else(|| number("kParamBeatSync"))
                .is_some_and(|v| v >= 0.5);
            if let Some(predelay) = number("kParamPreDelay") {
                if predelay_sync {
                    set(
                        "predelay_quarters",
                        Some(import_delay_quarters(predelay).clamp(0.0, 1.0)),
                    );
                } else {
                    set("predelay", Some(seconds(predelay).clamp(0.0, 0.2)));
                }
            }
            set(
                "low_freq",
                number("kParamFreqB").map(|v| {
                    if v <= 100.0 {
                        (20.0 * (2_000.0 / 20.0_f64).powf(percent_or_normalized(v)))
                            .clamp(20.0, 2_000.0)
                    } else {
                        v.clamp(20.0, 2_000.0)
                    }
                }),
            );
            set(
                "high_freq",
                number("kParamFreqC").map(|v| {
                    if v <= 100.0 {
                        (1_000.0 * (20_000.0 / 1_000.0_f64).powf(percent_or_normalized(v)))
                            .clamp(1_000.0, 20_000.0)
                    } else {
                        v.clamp(1_000.0, 20_000.0)
                    }
                }),
            );
            let vintage_scales = [
                number("kParamVintageScale"),
                number("kParamVintageScaleA"),
                number("kParamVintageScaleB"),
                number("kParamVintageScaleC"),
            ];
            let vintage_vals: Vec<f64> = vintage_scales
                .into_iter()
                .flatten()
                .map(percent_or_normalized)
                .collect();
            if !vintage_vals.is_empty() {
                let avg = vintage_vals.iter().sum::<f64>() / vintage_vals.len() as f64;
                set("vintage", Some(avg.clamp(0.0, 1.0)));
            }
            set(
                "width",
                number("kParamWidth").map(|value| (value / 100.0).clamp(0.0, 1.0)),
            );
            set(
                "mix",
                number("kParamWet").map(|value| (value / 100.0).clamp(0.0, 1.0)),
            );
            if let Some(kind) = plain_str(Some(module), "kParamType") {
                let lower = kind.trim().to_ascii_lowercase();
                let mapped = match lower.strip_prefix('k').unwrap_or(&lower) {
                    "hall" => Some(0.0),
                    "plate" => Some(1.0),
                    "vintage" => Some(2.0),
                    _ => None,
                };
                if let Some(mode) = mapped {
                    set("mode", Some(mode));
                }
                diagnostics.record(
                    "fx-param:reverb:kParamType",
                    "The reverb uses the OpenSynth FDN mode mapped from the selected type.",
                    ImportContext {
                        kind: ImportWarningKind::Approximation,
                        ..context
                    },
                );
            }
        }
        SynthFxType::Chorus => {
            // the preset's rate is Hz and depth/feedback/wet are 0..100 percentages.
            set("rate", number("kParamRate"));
            set("depth", number("kParamDepth").map(percent_or_normalized));
            set(
                "feedback",
                number("kParamFeedback").map(percent_or_normalized),
            );
            set("mix", number("kParamWet").map(|value| value / 100.0));
            // Two voice delay times: presets store milliseconds, 0 means the
            // engine's default tap spacing.
            set("delay", number("kParamDelay").filter(|value| *value > 0.0));
            set(
                "delay2",
                number("kParamDelay2").filter(|value| *value > 0.0),
            );
            set(
                "lpf",
                number("kParamFilt").map(|v| {
                    if v <= 100.0 {
                        (20.0 * (20_000.0 / 20.0_f64).powf(percent_or_normalized(v)))
                            .clamp(20.0, 20_000.0)
                    } else {
                        v.clamp(20.0, 20_000.0)
                    }
                }),
            );
        }
        SynthFxType::Phaser => {
            set("rate", number("kParamRate"));
            set("depth", number("kParamDepth").map(percent_or_normalized));
            set(
                "feedback",
                number("kParamFeedback")
                    .map(|v| signed_percent_or_normalized(v).clamp(-0.95, 0.95)),
            );
            set("mix", number("kParamWet").map(|value| value / 100.0));
            set("cutoff", number("kParamFreq").map(fx_cutoff));
            set(
                "poles",
                number("kParamNumPoles")
                    .or_else(|| number("kParamPoles"))
                    .map(|v| v.round().clamp(2.0, 12.0)),
            );
            set("depth2", number("kParamDepth2").map(percent_or_normalized));
        }
        SynthFxType::Flanger => {
            // the preset stores rate in Hz and depth/feedback/wet as percentages;
            // `signed_percent_or_normalized` preserves negative feedback.
            set("rate", number("kParamRate"));
            set("depth", number("kParamDepth").map(percent_or_normalized));
            set(
                "feedback",
                number("kParamFeedback")
                    .map(|v| signed_percent_or_normalized(v).clamp(-0.95, 0.95)),
            );
            set("mix", number("kParamWet").map(|value| value / 100.0));
        }
        SynthFxType::Filter => {
            let filter_id = plain_str(Some(module), "kParamType")
                .or_else(|| plain_str(Some(module), "kParamMode"));
            let raw_var = number("kParamVar");
            set("cutoff", number("kParamFreq").map(fx_cutoff));
            set(
                "resonance",
                Some(normalize_percent(number("kParamReso").unwrap_or_default())),
            );
            set("drive", number("kParamDrive").map(normalize_percent));
            if let Some(id) = filter_id {
                let (mode, var_default, description) = imported_rack_filter_mode(id);
                set("mode", Some(mode));
                if filter_slope.is_some() || mode >= 5.0 {
                    let var = imported_rack_filter_variation(id, raw_var, var_default);
                    set("variation", Some(var));
                } else if let Some(var) = raw_var {
                    set("variation", Some(normalize_percent(var)));
                }
                if !matches!(
                    id.to_ascii_uppercase().as_str(),
                    "L12" | "H12" | "B12" | "N12" | "BYPASS"
                ) {
                    diagnostics.record(
                        format!("fx-filter-model:{id}"),
                        format!("FX Filter type '{id}' uses {description}."),
                        ImportContext {
                            kind: ImportWarningKind::Approximation,
                            ..context
                        },
                    );
                }
            } else if filter_slope.is_some() || raw_var.is_some() {
                set("variation", Some(normalize_percent(raw_var.unwrap_or(0.0))));
            }
            set("mix", number("kParamWet").map(|value| value / 100.0));
        }
        SynthFxType::Utils => {
            // Utils HPF is 24 dB/oct and tuned 1.3..400 Hz; the LPF is a
            // 2-pole 50 Hz..20 kHz control. Width 100 is neutral.
            set(
                "hpf",
                number("kParamHPF").map(|value| value.clamp(1.0, 400.0)),
            );
            set(
                "lpf",
                number("kParamLPF").map(|value| value.clamp(50.0, 20_000.0)),
            );
            set("lf_mono", number("kParamLFMono").map(flag_value));
            set(
                "lf_xover",
                number("kParamLFXover").map(|value| value.clamp(20.0, 400.0)),
            );
            set(
                "width",
                number("kParamWidth").map(|value| value.clamp(0.0, 800.0)),
            );
            set(
                "balance",
                number("kParamBalance").map(|value| value.clamp(-100.0, 100.0)),
            );
            set("polarity_l", number("kParamPolarityL").map(flag_value));
            set("polarity_r", number("kParamPolarityR").map(flag_value));
            // Utils is fully wet when `kParamWet` is absent.
            set("mix", number("kParamWet").map(|value| value / 100.0));
        }
        SynthFxType::Split => {
            set(
                "freq",
                number("kParamFreq").map(|value| value.clamp(20.0, 20_000.0)),
            );
            set("count1", number("kParamModuleCount1"));
            set("count2", number("kParamModuleCount2"));
            set("bypass1", number("kParamBypass1").map(flag_value));
            set("bypass2", number("kParamBypass2").map(flag_value));
        }
        SynthFxType::Split3 => {
            set(
                "freq",
                number("kParamFreq").map(|value| value.clamp(20.0, 20_000.0)),
            );
            set(
                "freq2",
                number("kParamFreq2").map(|value| value.clamp(20.0, 20_000.0)),
            );
            set("count1", number("kParamModuleCount1"));
            set("count2", number("kParamModuleCount2"));
            set("count3", number("kParamModuleCount3"));
            set("bypass1", number("kParamBypass1").map(flag_value));
            set("bypass2", number("kParamBypass2").map(flag_value));
            set("bypass3", number("kParamBypass3").map(flag_value));
        }
        SynthFxType::SplitMs => {
            set("count1", number("kParamModuleCount1"));
            set("count2", number("kParamModuleCount2"));
            set("bypass1", number("kParamBypass1").map(flag_value));
            set("bypass2", number("kParamBypass2").map(flag_value));
        }
        SynthFxType::Bode => {
            // `kParamShift` is a -100..100 percentage of `kParamRange` (Hz).
            set(
                "shift",
                number("kParamShift").map(|value| value.clamp(-100.0, 100.0)),
            );
            set(
                "range",
                number("kParamRange").map(|value| value.clamp(0.1, 5_000.0)),
            );
            set(
                "feedback",
                number("kParamFeedback").map(|value| value.clamp(0.0, 95.0) / 100.0),
            );
            set(
                "delay",
                number("kParamDelayTime").map(|value| value.clamp(0.0, 1.2)),
            );
            set(
                "output_mix",
                number("kParamOutputMix").map(|value| value.clamp(-100.0, 100.0)),
            );
            set(
                "output_width",
                number("kParamOutputWidth").map(|value| value.clamp(0.0, 100.0)),
            );
            set("mono_input", number("kParamMonoInput").map(flag_value));
            set("mix", number("kParamWet").map(|value| value / 100.0));
            // SwapAB exchanges the A (down) and B (up) sidebands.
            set("swap_ab", number("kParamSwapAB").map(flag_value));
            set("blur", number("kParamBlur").map(percent_or_normalized));
        }
        // the preset's FXComp turns into a three-band compander when
        // `kParamMultiband` is set. Thresholds, ratios, per-band gains and the
        // global make-up use the laws documented in docs/fx-laws.md section 3.
        SynthFxType::Multiband => {
            set("band_count", Some(1.0));
            // 4th-order Linkwitz-Riley (24 dB/oct) suppresses adjacent-band
            // stopband leakage by 4x relative to LR2 while keeping exact
            // all-pass unity band summation.
            set("slope", Some(2.0));
            set("import_gain_range", Some(1.0));
            // Each band's thresholds apply to its own crossover output.
            set("detector_link", Some(0.0));
            set(
                "crossover_1",
                number("kParamXoverLow").map(|value| value.clamp(20.0, 20_000.0)),
            );
            set(
                "crossover_2",
                number("kParamXoverHi").map(|value| value.clamp(20.0, 20_000.0)),
            );
            set(
                "mix",
                number("kParamWet").map(|value| (value / 100.0).clamp(0.0, 1.0)),
            );
            let attack = number("kParamAttack").map(|value| value.clamp(0.1, 500.0));
            let release = number("kParamRelease").map(|value| value.clamp(10.0, 2_000.0));
            let ratio = number("kParamRatio").map(|value| value.clamp(1.0, 1_000.0));
            let ratio_below = number("kParamRatioBelow").map(preset_multiband_ratio_below);
            let global_threshold = number("kParamThresh");
            let threshold_fader = global_threshold.filter(|value| *value >= 0.0).map_or(
                oc_synth_fx::MULTIBAND_THRESHOLD_MIDPOINT,
                percent_or_normalized,
            );
            set("global_threshold", Some(threshold_fader));
            set(
                "makeup",
                number("kParamMakeup").map(preset_compressor_makeup),
            );
            for band in 1..=3 {
                let index = band - 1;
                // The device's zero range disables dynamics; the module has no
                // such clamp, so imported bands get the full +-60 dB window.
                set(&format!("band{band}_range"), Some(60.0));
                set(&format!("band{band}_knee"), Some(0.0));
                let threshold = number(&format!("kParamThreshUD{index}"))
                    .map(preset_multiband_threshold)
                    .unwrap_or(MULTIBAND_DEFAULT_THRESHOLD_DB);
                let deadband = number(&format!("kParamDeadband{index}"))
                    .filter(|value| value.is_finite() && *value >= 0.0)
                    .unwrap_or(MULTIBAND_DEADBAND_DB);
                set(&format!("band{band}_threshold"), Some(threshold));
                set(
                    &format!("band{band}_threshold_below"),
                    Some(threshold - deadband),
                );
                let band_ratio = number(&format!("kParamRatio{index}"))
                    .map(|value| {
                        // Ratios below 1.0 encode compression slope `s = 1 - 1/R`.
                        if value > 0.0 && value < 1.0 {
                            (1.0 / (1.0 - value).max(1e-3)).clamp(1.0, 1_000.0)
                        } else {
                            value.clamp(1.0, 1_000.0)
                        }
                    })
                    .or(ratio)
                    .unwrap_or(MULTIBAND_DEFAULT_RATIO);
                set(&format!("band{band}_ratio"), Some(band_ratio));
                let band_ratio_below = number(&format!("kParamRatioBelow{index}"))
                    .map(preset_multiband_ratio_below)
                    .or(ratio_below)
                    .unwrap_or(1.0);
                set(&format!("band{band}_ratio_below"), Some(band_ratio_below));
                set(
                    &format!("band{band}_makeup"),
                    number(&format!("kParamGain{index}")).map(|value| value.clamp(-24.0, 24.0)),
                );
                set(&format!("band{band}_attack"), attack);
                set(&format!("band{band}_release"), release);
            }
            if global_threshold.is_some_and(|value| value < 0.0) {
                diagnostics.record(
                    "fx-threshold:multiband:negative",
                    "Negative global multiband threshold is unsupported. The bands use their individual thresholds.",
                    context,
                );
            }
        }
        // A parallel rack is our routing node; it has no preset controls.
        SynthFxType::ParallelRack => {}
        SynthFxType::HyperD => {
            set(
                "rate",
                number("kParamRate").map(|value| value.clamp(0.01, 5.0)),
            );
            set("depth", number("kParamDetune").map(percent_or_normalized));
            set("mix", number("kParamWet").map(|value| value / 100.0));
            set(
                "dim_size",
                number("kParamDimESize")
                    .or_else(|| number("kParamSize"))
                    .map(percent_or_normalized),
            );
            let dim_wet = number("kParamWet2")
                .or_else(|| number("kParamDimMix"))
                .or_else(|| number("kParamDimEWet"))
                .map(percent_or_normalized);
            set("dim_wet", dim_wet);
            set(
                "unison",
                number("kParamUnison").map(|v| v.round().clamp(1.0, 7.0)),
            );
        }
        // Size selects a generated room when no impulse is supplied.
        SynthFxType::Conv => {
            // An omitted trim uses the source insert's wet-path headroom.
            let input_trim_db = number("kParamIpTrim").unwrap_or(-18.0).clamp(-120.0, 24.0);
            set("input_gain", Some(10.0_f64.powf(input_trim_db / 20.0)));
            set(
                "size",
                number("kParamSize").map(|value| (value / 100.0).clamp(0.0, 1.0)),
            );
            set(
                "damp",
                number("kParamDamping")
                    .or_else(|| number("kParamDamp"))
                    .map(percent_or_normalized),
            );
            set(
                "predelay",
                number("kParamPredelay")
                    .or_else(|| number("kParamPreDelay"))
                    .map(seconds),
            );
            set("width", number("kParamWidth").map(|value| value / 100.0));
            set("tone", number("kParamTone").map(|value| value / 100.0));
            set("mix", number("kParamWet").map(|value| value / 100.0));
            // `kParamDecay` is stored in seconds (0..40 s); invert `ConvState`'s
            // exponential decay time constant (`0.015 * (2.0 / 0.015)^decay`),
            // leaving values >= 2 s at 1.0 (untrimmed impulse).
            set(
                "decay",
                number("kParamDecay").map(|secs| {
                    if secs >= 2.0 {
                        1.0
                    } else {
                        ((secs.max(0.015) / 0.015).ln() / (2.0_f64 / 0.015).ln()).clamp(0.0, 1.0)
                    }
                }),
            );
        }
    }
    // Every the preset FX module exposes the same post-mix output trim; an omitted
    // key means the controller default 0.5, which is unity under the law.
    set(
        "level_out",
        Some(preset_level_out(number("kParamLevelOut"))),
    );
    // the preset's controller default for delay feedback is 40%, not "no repeats".
    // Keeping the engine's 35% handbook default would still be wrong, and 0%
    // changes a preset that simply omitted the key.
    if fx_type == SynthFxType::Delay && number("kParamFeedback").is_none() {
        fx.set_param("feedback", 0.4);
    }
    // Preserve every remaining numeric the preset control (for example
    // `kParamMode`, `kParamBeatSync`, multiband compressor gains) so re-import
    // analysis can still see it. Names that collide with a native parameter
    // were already transferred above.
    if let Some(params) = module.get("plainParams").and_then(Value::as_object) {
        for (key, value) in params {
            let Some(value) = value.as_f64() else {
                continue;
            };
            if let Some(entry) = fx.params.iter_mut().find(|(name, _)| name == key) {
                entry.1 = value;
                continue;
            }
            if !consumed.borrow().contains(key) && !structural_fx_param(key) {
                diagnostics.record(
                    format!("fx-param:{}:{key}", fx_type.label()),
                    format!(
                        "Preset FX parameter '{key}' on {} has no engine counterpart; kept in the raw parameter list",
                        fx_type.label()
                    ),
                    context,
                );
            }
            fx.params.push((key.clone(), value));
        }
    }
    fx.params
}

fn effect_activity(enabled: bool) -> ImportActivity {
    if enabled {
        ImportActivity::Active
    } else {
        ImportActivity::Inactive
    }
}

/// Rack-structure controls the importer reads outside the parameter palette.
fn structural_fx_param(key: &str) -> bool {
    key == "kParamEnable"
        || key == "kParamMultiband"
        || key.starts_with("kParamModuleCount")
        || key.starts_with("kParamBypass")
}

/// the preset's `kParamLevelOut` output trim is `4 * LO^2`: 0.5 (the controller
/// default) is unity and 1.0 is +12 dB. Missing keys keep unity.
fn preset_level_out(value: Option<f64>) -> f64 {
    let level = preset_output_fader(value);
    level * level
}

fn voice_filter_output_level(filter: Option<&Value>, diagnostics: &mut ImportDiagnostics) -> f64 {
    let value = plain_num(filter, "kParamLevelOut");
    if value.is_some_and(|level| level != 0.5) {
        diagnostics.record(
            "filter-level:VoiceFilter.kParamLevelOut",
            "Voice filter output uses a squared wet-level fader inferred from the preset output trim.",
            ImportContext {
                kind: ImportWarningKind::Approximation,
                scope: ImportScope::Preset,
                activity: ImportActivity::Active,
            },
        );
    }
    preset_output_fader(value)
}

fn preset_output_fader(value: Option<f64>) -> f64 {
    oc_device_schema::synth::OUTPUT_FADER.max * value.unwrap_or(0.5).clamp(0.0, 1.0)
}

fn auxiliary_input_curve(row: &Value) -> Option<oc_synth_core::synth::ModInputCurve> {
    flag(Some(row), "kParamAuxCurveData", false)
        .then(|| row.get("flex")?.get(1).and_then(mod_input_curve))
        .flatten()
}

fn static_auxiliary_depth(row: &Value, source: ModSource, value: f64) -> f64 {
    modulation_auxiliary_depth(
        source,
        value,
        auxiliary_input_curve(row).as_ref(),
        flag(Some(row), "kParamAuxInverted", false),
    )
}

fn frequency_to_tone(value: f64) -> f64 {
    if value <= 1.0 {
        return value.clamp(0.0, 1.0);
    }
    ((value / 250.0).ln() / (18_000.0_f64 / 250.0).ln()).clamp(0.0, 1.0)
}

/// Remap static two-way SVF morph variation onto the shared three-way morph
/// axis (`A -> B -> C` at `0 -> 0.5 -> 1`) so two-way endpoints match exactly.
fn remap_two_way_morph_variation(id: &str, v: f64) -> f64 {
    match id.to_ascii_uppercase().as_str() {
        "LB12" | "LN12" | "LP12" | "BP12" => 0.5 * v,
        "HB12" | "HN12" => 1.0 - 0.5 * v,
        "PN12" => 0.5 + 0.5 * v,
        _ => v,
    }
}

fn two_way_morph_variation_scale(id: &str) -> f64 {
    match id.to_ascii_uppercase().as_str() {
        "LB12" | "LN12" | "LP12" | "BP12" | "PN12" => 0.5,
        "HB12" | "HN12" => -0.5,
        _ => 1.0,
    }
}

fn imported_filter_variation(id: &str, model: FilterModel, raw: Option<f64>) -> f64 {
    let upper = id.to_ascii_uppercase();
    let default_pct = if matches!(
        model,
        FilterModel::DampedCombPositive
            | FilterModel::DampedCombNegative
            | FilterModel::HighpassCombPositive
            | FilterModel::HighpassCombNegative
            | FilterModel::LowpassCombPositive
            | FilterModel::LowpassCombNegative
    ) || upper.starts_with("FORMANT")
        || upper == "HP12"
    {
        50.0
    } else {
        0.0
    };
    let normalized = normalize_percent(raw.unwrap_or(default_pct));
    remap_two_way_morph_variation(id, normalized)
}

fn imported_rack_filter_variation(id: &str, raw: Option<f64>, default_pct: f64) -> f64 {
    let upper = id.to_ascii_uppercase();
    if upper.starts_with("PHASE") {
        // Negative-polarity phasers select phase inversion via variation >= 0.5.
        return if upper.ends_with('N') { 1.0 } else { 0.0 };
    }
    let normalized = normalize_percent(raw.unwrap_or(default_pct));
    remap_two_way_morph_variation(id, normalized)
}

fn imported_rack_filter_mode(id: &str) -> (f64, f64, &'static str) {
    let upper = id.to_ascii_uppercase();
    if upper.starts_with("FORMANT") {
        return (
            5.0,
            50.0,
            "the OpenSynth three-formant vocal-tract resonator",
        );
    }
    if matches!(upper.as_str(), "ALLPASSES" | "REVERB1" | "DIFFUSER") {
        return (14.0, 0.0, "the OpenSynth unity-magnitude all-pass filter");
    }
    if upper.starts_with("PHASE") {
        return (15.0, 0.0, "the OpenSynth normalized lattice phaser");
    }
    if matches!(upper.as_str(), "COMBP" | "FLANGEP") {
        return (16.0, 50.0, "the OpenSynth positive feedback comb filter");
    }
    if matches!(upper.as_str(), "COMBN" | "FLANGEN") {
        return (17.0, 50.0, "the OpenSynth negative feedback comb filter");
    }
    if upper.contains("COMB") || upper.starts_with("FLANGE") {
        return if upper.ends_with('N') {
            (19.0, 50.0, "the OpenSynth damped negative comb filter")
        } else {
            (18.0, 50.0, "the OpenSynth damped positive comb filter")
        };
    }
    match filter_mode(id) {
        FilterMode::LowPass => (0.0, 0.0, "the OpenSynth state-variable filter"),
        FilterMode::HighPass => (1.0, 0.0, "the OpenSynth state-variable filter"),
        FilterMode::BandPass => (2.0, 0.0, "the OpenSynth state-variable filter"),
        FilterMode::Notch => (3.0, 0.0, "the OpenSynth state-variable filter"),
        FilterMode::Peak => (4.0, 0.0, "the OpenSynth state-variable filter"),
        FilterMode::Formant => (
            5.0,
            50.0,
            "the OpenSynth three-formant vocal-tract resonator",
        ),
        FilterMode::MorphLpHp => (6.0, 0.0, "the OpenSynth LP-HP morph filter"),
        FilterMode::MorphLpBpHp => (7.0, 0.0, "the OpenSynth LP-BP-HP morph filter"),
        FilterMode::MorphLpNotchHp => (8.0, 0.0, "the OpenSynth LP-Notch-HP morph filter"),
        FilterMode::MorphLpPeakHp => (9.0, 0.0, "the OpenSynth LP-Peak-HP morph filter"),
        FilterMode::MorphBpPeakNotch => (10.0, 0.0, "the OpenSynth BP-Peak-Notch morph filter"),
        FilterMode::HighPassPeak => (11.0, 50.0, "the OpenSynth dual-band high-pass peak filter"),
        FilterMode::DjMixer => (12.0, 0.0, "the OpenSynth bipolar DJ crossover filter"),
        FilterMode::BandReject => (
            13.0,
            0.0,
            "the OpenSynth four-pole spread band-reject filter",
        ),
    }
}

fn imported_rack_filter_slope(module: &Value) -> Option<RackFilterSlope> {
    let id = plain_str(Some(module), "kParamType")
        .or_else(|| plain_str(Some(module), "kParamMode"))
        // The rack's omitted type is a single pole.
        .unwrap_or("MgL6");
    match id.to_ascii_uppercase().as_str() {
        "L6" | "H6" | "MGL6" | "LH6" => Some(RackFilterSlope::Db6),
        "L12" | "H12" | "P12" | "MGL12" | "LH12" | "LB12" | "LP12" | "LN12" | "HB12" | "HN12"
        | "BP12" | "BN12" | "PN12" | "LBH12" | "LPH12" | "LNH12" | "BPN12" => {
            Some(RackFilterSlope::Db12)
        }
        "L18" | "H18" | "MGL18" => Some(RackFilterSlope::Db18),
        "L24" | "H24" | "P24" | "MGL24" | "LBH24" | "LPH24" | "LNH24" | "BPN24" => {
            Some(RackFilterSlope::Db24)
        }
        _ => None,
    }
}

/// the preset filter frequency is normalized 0..1 in the preset container; accept a
/// direct Hz value too so reserialized trees still import.
fn fx_cutoff(value: f64) -> f64 {
    if value <= 1.0 {
        cutoff_hz(value)
    } else {
        value.clamp(20.0, 20_000.0)
    }
}

// A morph falling back to its first response does not share that
// response's resonance loss. Keep the gain law local to its own slot.
fn direct_filter_response(id: &str) -> bool {
    matches!(
        id.to_ascii_uppercase().as_str(),
        "P12"
            | "P24"
            | "L6"
            | "L12"
            | "L18"
            | "L24"
            | "H6"
            | "H12"
            | "H18"
            | "H24"
            | "B12"
            | "B18"
            | "B24"
            | "N12"
            | "N18"
            | "N24"
            | "MGL6"
            | "MGL12"
            | "MGL18"
            | "MGL24"
            | "LADDERMG"
            | "LADDERACID"
            | "LADDEREMS"
            | "DIRTYMG"
    )
}

fn report_voice_filter_approximation(id: &str, diagnostics: &mut ImportDiagnostics) {
    if filter_model(id) == FilterModel::AllPass {
        diagnostics.record(
            format!("voice-filter-model:{id}"),
            format!("Voice Filter type '{id}' uses an approximate resonant TPT all-pass cascade."),
            ImportContext {
                kind: ImportWarningKind::Approximation,
                scope: ImportScope::Preset,
                activity: ImportActivity::Active,
            },
        );
        return;
    }
    if filter_mode(id) == FilterMode::Peak {
        diagnostics.record(
            format!("voice-filter-model:{id}"),
            format!("Voice Filter type '{id}' uses a peak response with fixed passband gain. The variation control is unavailable."),
            ImportContext {
                kind: ImportWarningKind::Approximation,
                scope: ImportScope::Preset,
                activity: ImportActivity::Active,
            },
        );
        return;
    }
    if direct_filter_response(id) {
        return;
    }
    diagnostics.record(
        format!("voice-filter-model:{id}"),
        format!("Voice Filter type '{id}' uses an approximate OpenSynth filter model."),
        ImportContext {
            kind: ImportWarningKind::Approximation,
            scope: ImportScope::Preset,
            activity: ImportActivity::Active,
        },
    );
}

/// Reverb damping is serialized as a normalized 0..1 control in some presets
/// and as a 0..100 percentage in others. Accept both without guessing from
/// the key name alone.
fn flag_value(value: f64) -> f64 {
    if value >= 0.5 { 1.0 } else { 0.0 }
}

fn percent_or_normalized(value: f64) -> f64 {
    if value <= 1.0 {
        value.clamp(0.0, 1.0)
    } else {
        (value / 100.0).clamp(0.0, 1.0)
    }
}

fn signed_percent_or_normalized(value: f64) -> f64 {
    if value.abs() <= 1.0 {
        value.clamp(-1.0, 1.0)
    } else {
        (value / 100.0).clamp(-1.0, 1.0)
    }
}

/// the preset's compressor threshold is a normalized 0..1 control; the engine's
/// compact compressor takes dB at the module input. Negative values are treated
/// as already-dB so older reserialized trees keep importing.
fn preset_compressor_threshold(value: f64) -> f64 {
    let floor = oc_dsp::compander::SYNTH_MIN_THRESHOLD_DB;
    if value < 0.0 {
        return value.clamp(floor, oc_synth_fx::COMPRESSOR_KNEE_OFFSET_DB);
    }
    let amount = if value <= 1.0 { value } else { value / 100.0 };
    let amount = amount.clamp(0.0, 1.0);
    // Stored taper: 60*log10(1-a) + 13.50 dB, where 13.50 is the module's
    // detector offset; see docs/fx-laws.md section 3. The extended synth floor
    // (-120 dBFS) avoids clipping high-depth single-band thresholds.
    let knee = 60.0 * (1.0 - amount).log10() + oc_synth_fx::COMPRESSOR_KNEE_OFFSET_DB;
    knee.clamp(floor, oc_synth_fx::COMPRESSOR_KNEE_OFFSET_DB)
}

/// the preset stores the compressor make-up as a linear amplitude, not dB.
fn preset_compressor_makeup(value: f64) -> f64 {
    if value <= 0.0 {
        return 0.0;
    }
    20.0 * value.log10()
}

/// Multiband threshold knobs (0..200) to module-input dB; linear fit of five
/// probed knees (0/50/100/150/200) is `0.240*value - 37.9`.
fn preset_multiband_threshold(value: f64) -> f64 {
    0.240 * value.clamp(0.0, 200.0) - 38.4
}

/// Stored deadband between the down and up thresholds, in dB.
const MULTIBAND_DEADBAND_DB: f64 = 13.0;

/// Stored down ratio when the module stores no ratio control.
const MULTIBAND_DEFAULT_RATIO: f64 = 3.17;

/// Default band threshold when the module stores no `ThreshUD` for it.
const MULTIBAND_DEFAULT_THRESHOLD_DB: f64 = -15.0;

/// `RatioBelow` (0..1) to the stored upward slope `0.78*value`, then to a
/// ratio; 0 is neutral.
fn preset_multiband_ratio_below(value: f64) -> f64 {
    let slope = 0.78 * value.clamp(0.0, 1.0);
    if slope <= 0.0 {
        1.0
    } else {
        1.0 / (1.0 - slope)
    }
}

fn seconds(value: f64) -> f64 {
    if value > 1.0 { value / 1000.0 } else { value }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn malformed_container(payload: &[u8], declared: u32) -> Vec<u8> {
        let compressed = zstd::stream::encode_all(payload, 1).unwrap();
        let mut bytes = MAGIC.to_vec();
        bytes.extend_from_slice(&2u32.to_le_bytes());
        bytes.extend_from_slice(&0u32.to_le_bytes());
        bytes.extend_from_slice(b"{}");
        bytes.extend_from_slice(&declared.to_le_bytes());
        bytes.extend_from_slice(&0u32.to_le_bytes());
        bytes.extend_from_slice(&compressed);
        bytes
    }

    #[test]
    fn malformed_preset_rejects_expansion_and_declared_budget_overflow() {
        let bytes = malformed_container(&vec![0; 4096], 1);
        assert!(
            ForeignPreset::parse(&bytes)
                .unwrap_err()
                .contains("exceeds")
        );
        let bytes = malformed_container(&[0xa0], u32::MAX);
        assert!(ForeignPreset::parse(&bytes).unwrap_err().contains("32 MiB"));
        let mut nested = vec![0x81; limits::MAX_DEPTH + 2];
        nested.push(0xf6);
        let bytes = malformed_container(&nested, nested.len() as u32);
        assert!(ForeignPreset::parse(&bytes).unwrap_err().contains("depth"));
        let mut bytes = MAGIC.to_vec();
        bytes.extend_from_slice(&((limits::MAX_METADATA + 1) as u32).to_le_bytes());
        bytes.extend_from_slice(&0u32.to_le_bytes());
        assert!(ForeignPreset::parse(&bytes).unwrap_err().contains("1 MiB"));
    }

    #[test]
    fn malformed_lfo_dimensions_and_segment_overflow_use_diagnosed_fallback() {
        for data in [
            json!({"xVals": [], "yVals": []}),
            json!({"xVals": [0], "yVals": [0]}),
            json!({"xVals": [0,1], "yVals": [0,1], "numPoints": 1e300}),
            json!({"xVals": [0,1], "yVals": [0,1], "numPoints": -1}),
            json!({"xVals": [0,"bad"], "yVals": [0,1]}),
        ] {
            assert!(shape_from_data(&data).is_none());
            let module = json!({"curveData": data});
            let mut diagnostics = ImportDiagnostics::default();
            lfo_shape_diagnosed(Some(&module), None, &mut diagnostics);
            assert!(!diagnostics.is_empty());
        }
        assert!(
            shape_from_data(&json!({"xVals": [0,1], "yVals": [0,1], "numPoints": 1})).is_some()
        );
    }

    #[test]
    fn bounded_processor_state_roundtrips_without_cloning_the_tree() {
        let preset = synthetic_preset(json!({"component": "editor", "settings": [1,2,3]}));
        let bytes = preset.to_vst3_state().unwrap();
        let parsed = ForeignPreset::parse(&bytes).unwrap();
        assert_eq!(parsed.data["component"], "processor");
        assert_eq!(parsed.data["settings"], json!([1, 2, 3]));
        assert_eq!(preset.data["component"], "editor");
    }

    #[test]
    fn oversized_fx_rack_is_refused_with_diagnostics() {
        let data = json!({"FXRack0": {"FX": vec![json!({}); MAX_RACK_ITEMS + 1]}});
        let mut diagnostics = ImportDiagnostics::default();
        assert!(collect_rack_modules(&data, 0, &mut diagnostics).is_empty());
        assert_eq!(diagnostics.warnings()[0].class, "fx-rack-item-budget");
        let module = json!({});
        assert!(splitter_imported_counts("FXSplit", &module, &[], usize::MAX).is_none());
    }

    #[test]
    fn malformed_splitter_counts_do_not_drive_file_sized_loops() {
        for count in [1e300, -1.0, 2.0] {
            let module = json!({"plainParams": {"kParamModuleCount1": count}});
            assert!(splitter_imported_counts("FXSplit", &module, &[json!({})], 0).is_none());
        }
        let module = json!({"plainParams": {"kParamModuleCount1": 0}});
        assert!(splitter_imported_counts("FXSplit", &module, &[json!({})], 0).is_some());
    }

    #[test]
    fn routing_slots_map_to_per_source_filter_targets() {
        let data = serde_json::json!({
            "RoutingSlot0": {
                "plainParams": {
                    "kParamRoutingDest": "kRoutingDestFilter",
                    "kParamFilterBalance": -100.0
                }
            },
            "RoutingSlot1": {
                "plainParams": {
                    "kParamRoutingDest": "kRoutingDestFilter",
                    "kParamFilterBalance": 0.0
                }
            },
            "RoutingSlot2": {
                "plainParams": {
                    "kParamRoutingDest": "kRoutingDestFilter",
                    "kParamFilterBalance": 100.0
                }
            },
            "RoutingSlot3": {
                "plainParams": { "kParamRoutingDest": "kRoutingDestDirect" }
            },
            "RoutingSlot4": {
                "plainParams": { "kParamRoutingDest": "kRoutingDestMaster" }
            }
        });
        let patch = synthetic_preset(data).to_synth_patch(None);
        let routes = patch.source_filter_routes.expect("routing slots present");
        assert_eq!(routes[0].target, SourceFilterTarget::Filter1);
        assert_eq!(routes[0].balance, 0.0);
        assert_eq!(routes[1].target, SourceFilterTarget::Both);
        assert!((routes[1].balance - 0.5).abs() < 1e-12);
        assert_eq!(routes[2].target, SourceFilterTarget::Filter2);
        assert!((routes[2].balance - 1.0).abs() < 1e-12);
        assert_eq!(routes[3].target, SourceFilterTarget::Bypass);
        assert_eq!(routes[4].target, SourceFilterTarget::Bypass);
    }

    #[test]
    fn default_routing_slots_only_feed_oscillator_a_into_the_filter() {
        let data = serde_json::json!({
            "RoutingSlot0": { "plainParams": { "kParamViaEnv1": 0.0 } },
            "RoutingSlot1": { "plainParams": "default" },
            "RoutingSlot2": { "plainParams": { "kParamRoutingDest": "kRoutingDestFilter" } },
        });
        let patch = synthetic_preset(data).to_synth_patch(None);
        let routes = patch.source_filter_routes.expect("routing slots present");
        assert_eq!(
            routes.map(|route| route.target),
            [
                SourceFilterTarget::Filter1,
                SourceFilterTarget::Bypass,
                SourceFilterTarget::Filter1,
                SourceFilterTarget::Bypass,
                SourceFilterTarget::Bypass,
            ],
        );
    }

    #[test]
    fn a_default_oscillator_b_route_bypasses_a_muted_filter() {
        use oc_synth_core::synth::OpenSynth;

        let mut data = serde_json::json!({
            "Oscillator0": { "plainParams": { "kParamVolume": 0.0 } },
            "Oscillator1": {
                "plainParams": { "kParamEnable": 1.0, "kParamVolume": 0.35 },
                "WTOsc1": { "plainParams": "default" },
            },
            "VoiceFilter0": { "plainParams": { "kParamEnable": 1.0, "kParamLevelOut": 0.0 } },
            "RoutingSlot1": { "plainParams": "default" },
        });
        let render_peak = |data| {
            let patch = synthetic_preset(data).to_synth_patch(None);
            let mut synth = OpenSynth::new(patch);
            synth.note_on(0, 60, 96);
            (0..2048)
                .flat_map(|_| synth.next_stereo(48_000))
                .fold(0.0_f32, |peak, sample| peak.max(sample.abs()))
        };
        assert!(render_peak(data.clone()) > 0.01);
        data["RoutingSlot1"]["plainParams"] = serde_json::json!({
            "kParamRoutingDest": "kRoutingDestFilter",
        });
        assert_eq!(render_peak(data), 0.0);
    }

    #[test]
    fn presets_without_source_routing_keep_the_legacy_path() {
        let data = serde_json::json!({
            "VoiceFilter0": { "plainParams": { "kParamFreq": 0.4 } },
            "RoutingSlot5": {
                "plainParams": { "kParamRoutingDest": "kRoutingDestFilter" }
            }
        });
        let patch = synthetic_preset(data).to_synth_patch(None);
        assert!(patch.source_filter_routes.is_none());
    }

    fn synthetic_preset(data: Value) -> ForeignPreset {
        ForeignPreset {
            metadata: serde_json::json!({}),
            data: data.clone(),
            cbor: json_to_cbor(data),
        }
    }

    #[test]
    fn maps_enabled_oscillator_c_and_second_filter() {
        let data = serde_json::json!({
            "Oscillator2": {
                "WTOsc2": {
                    "plainParams": { "kParamTablePos": 128.0 }
                },
                "plainParams": {
                    "kParamEnable": 1.0,
                    "kParamVolume": 0.25,
                    "kParamOctave": -1.0,
                    "kParamCoarsePit": 7.0
                }
            },
            "VoiceFilter1": {
                "plainParams": {
                    "kParamEnable": 1.0,
                    "kParamFreq": 0.5,
                    "kParamReso": 50.0,
                    "kParamDrive": 50.0,
                    "kParamType": "H12"
                }
            },
            "RoutingSlot5": {
                "plainParams": { "kParamRoutingDest": "kRoutingDestMaster" }
            }
        });
        let patch = synthetic_preset(data).to_synth_patch(None);
        assert_eq!(patch.oscillator_c_waveform, Waveform::Wavetable);
        assert!((patch.oscillator_c_level - 0.25).abs() < 1e-9);
        assert!((patch.oscillator_c_semitones - (-5.0)).abs() < 1e-9);
        assert!((patch.oscillator_c_wavetable_position - 127.0 / 255.0).abs() < 1e-9);
        assert!(patch.filter2_enabled);
        assert!((patch.filter2_cutoff - cutoff_hz(0.5)).abs() < 1e-6);
        assert!((patch.filter2_resonance - 0.5).abs() < 1e-9);
        assert!((patch.filter2_drive - 0.5).abs() < 1e-9);
        assert_eq!(patch.filter2_mode, FilterMode::HighPass);
        assert_eq!(patch.filter_routing, FilterRouting::Parallel);
    }

    #[test]
    fn serial_routing_when_filter_one_feeds_filter_two() {
        let data = serde_json::json!({
            "VoiceFilter1": {
                "plainParams": { "kParamEnable": 1.0 }
            },
            "RoutingSlot5": {
                "plainParams": { "kParamRoutingDest": "kRoutingDestFilter" }
            }
        });
        let patch = synthetic_preset(data).to_synth_patch(None);
        assert!(patch.filter2_enabled);
        assert_eq!(patch.filter_routing, FilterRouting::Serial);
    }

    #[test]
    fn reverse_serial_routing_when_filter_two_feeds_filter_one() {
        let data = serde_json::json!({
            "VoiceFilter1": {
                "plainParams": { "kParamEnable": 1.0 }
            },
            "RoutingSlot6": {
                "plainParams": { "kParamRoutingDest": "kRoutingDestFilter" }
            }
        });
        let patch = synthetic_preset(data).to_synth_patch(None);
        assert!(patch.filter2_enabled);
        assert_eq!(patch.filter_routing, FilterRouting::SerialReverse);
    }

    #[test]
    fn imports_initial_mod_wheel_and_fx_formant_variation_route() {
        let data = serde_json::json!({
            "Global0": {
                "plainParams": { "kParamModWheel": 34.375 }
            },
            "FXRack0": {
                "FX": [{
                    "type": 8,
                    "FXFilter": {
                        "plainParams": {
                            "kParamType": "FormantONE",
                            "kParamFreq": 0.5,
                            "kParamReso": 25.0,
                            "kParamVar": 20.0,
                            "kParamWet": 100.0
                        }
                    }
                }]
            },
            "ModSlot0": {
                "destModuleTypeString": "FXFilter",
                "destModuleID": 0,
                "destModuleParamName": "kParamVar",
                "source": [1, 0],
                "plainParams": { "kParamAmount": 50.0 }
            }
        });
        let patch = synthetic_preset(data).to_synth_patch(None);
        assert!((patch.initial_mod_wheel - 0.34375).abs() < 1e-9);
        assert_eq!(patch.fx.len(), 1);
        assert_eq!(patch.fx[0].filter_cutoff, RackFilterCutoff::FullRange);
        assert_eq!(patch.fx[0].param("mode"), Some(5.0));
        assert!((patch.fx[0].param("variation").unwrap() - 0.2).abs() < 1e-9);
        assert_eq!(patch.fx_mod_routes.len(), 1);
        assert_eq!(patch.fx_mod_routes[0].source, ModSource::ModWheel);
        assert_eq!(patch.fx_mod_routes[0].parameter, FxParam::Variation);
        assert!((patch.fx_mod_routes[0].amount - 0.5).abs() < 1e-9);
    }

    #[test]
    fn rack_filter_preserves_order_and_omitted_resonance_across_patch_reload() {
        let omitted = synthetic_preset(
            json!({"FXRack0":{"FX":[{"FXFilter":{"plainParams":{"kParamFreq":0.43}}}]}}),
        )
        .to_synth_patch(None);
        assert_eq!(omitted.fx[0].filter_slope, Some(RackFilterSlope::Db6));
        assert_eq!(omitted.fx[0].param("variation"), Some(0.0));
        for (name, slope) in [
            ("H6", RackFilterSlope::Db6),
            ("L12", RackFilterSlope::Db12),
            ("L18", RackFilterSlope::Db18),
            ("H24", RackFilterSlope::Db24),
            ("P12", RackFilterSlope::Db12),
            ("P24", RackFilterSlope::Db24),
            ("MgL6", RackFilterSlope::Db6),
            ("MgL12", RackFilterSlope::Db12),
            ("MgL18", RackFilterSlope::Db18),
            ("MgL24", RackFilterSlope::Db24),
        ] {
            let patch = synthetic_preset(
                json!({"FXRack0":{"FX":[{"FXFilter":{"plainParams":{"kParamType":name,"kParamVar":25.0}}}]}}),
            )
            .to_synth_patch(None);
            let restored: SynthPatch =
                serde_json::from_value(serde_json::to_value(&patch).unwrap()).unwrap();
            assert_eq!(restored.fx[0].filter_slope, Some(slope));
            assert_eq!(restored.fx[0].param("variation"), Some(0.25));
            assert!(
                restored.fx[0]
                    .params
                    .contains(&("resonance".to_string(), 0.0))
            );
        }
    }

    #[test]
    fn filter_id_prefixes_map_to_modes() {
        assert_eq!(filter_mode("H6"), FilterMode::HighPass);
        assert_eq!(filter_mode("H12"), FilterMode::HighPass);
        assert_eq!(filter_mode("H24"), FilterMode::HighPass);
        assert_eq!(filter_mode("B12"), FilterMode::BandPass);
        assert_eq!(filter_mode("B24"), FilterMode::BandPass);
        assert_eq!(filter_mode("BP12"), FilterMode::MorphBpPeakNotch);
        assert_eq!(filter_mode("N12"), FilterMode::Notch);
        assert_eq!(filter_mode("N24"), FilterMode::Notch);
        assert_eq!(filter_mode("L12"), FilterMode::LowPass);
        assert_eq!(filter_mode("LBH12"), FilterMode::MorphLpBpHp);
        assert_eq!(filter_mode("LNH24"), FilterMode::MorphLpNotchHp);
        assert_eq!(filter_mode("HP12"), FilterMode::HighPassPeak);
        assert_eq!(filter_mode("DJMixer"), FilterMode::DjMixer);
        // `HEQ12` is a high-shelf EQ band, not a highpass.
        assert_eq!(filter_mode("HEQ12"), FilterMode::LowPass);
        assert_eq!(filter_mode("BEQ12"), FilterMode::LowPass);
        // Stored `LEQ6` as a ~6 dB/oct low-shelf cut, i.e. high-pass shaped.
        assert_eq!(filter_mode("LEQ6"), FilterMode::HighPass);
        assert_eq!(filter_mode("LEQ12"), FilterMode::HighPass);
        assert_eq!(filter_mode("BandReject"), FilterMode::BandReject);
        // `Bypass` starts with B but is not a band-pass; the importer disables
        // the filter for it.
        assert_eq!(filter_mode("Bypass"), FilterMode::LowPass);
        assert_eq!(filter_mode("Comb+"), FilterMode::LowPass);
        assert_eq!(filter_mode("Phase"), FilterMode::LowPass);
        assert_eq!(filter_mode("Formant"), FilterMode::Formant);
        assert_eq!(filter_mode("FormantONE"), FilterMode::Formant);
    }

    #[test]
    fn filter_ids_route_by_algorithm_class() {
        // Moog class: the four ladder taps, and nothing else.
        for (id, model) in [
            ("MgL6", FilterModel::Moog6),
            ("MgL12", FilterModel::Moog12),
            ("MgL18", FilterModel::Moog18),
            ("MgL24", FilterModel::Moog24),
        ] {
            assert_eq!(filter_model(id), model, "{id}");
        }
        // Ladder class: exactly the three named ladders plus the dirty loop.
        for id in ["LadderMg", "LadderAcid", "LadderEMS"] {
            assert_eq!(filter_model(id), FilterModel::Ladder, "{id}");
        }
        assert_eq!(filter_model("DirtyMg"), FilterModel::DirtyLadder);

        // One state-variable class. 14 plain ids + 13 pair morphs + 8 triple
        // morphs; the suffix picks the 12/18/24 dB slope of that one class.
        let svf: [(&str, FilterModel); 35] = [
            ("L6", FilterModel::Svf1),
            ("L12", FilterModel::Svf),
            ("L18", FilterModel::Svf3),
            ("L24", FilterModel::Svf4),
            ("H6", FilterModel::Svf1),
            ("H12", FilterModel::Svf),
            ("H18", FilterModel::Svf3),
            ("H24", FilterModel::Svf4),
            ("B12", FilterModel::Svf),
            ("B24", FilterModel::Svf4),
            ("P12", FilterModel::Svf),
            ("P24", FilterModel::Svf4),
            ("N12", FilterModel::Svf),
            ("N24", FilterModel::Svf4),
            ("LH6", FilterModel::Svf1),
            ("LH12", FilterModel::Svf),
            ("LB12", FilterModel::Svf),
            ("LP12", FilterModel::Svf),
            ("LN12", FilterModel::Svf),
            ("HB12", FilterModel::Svf),
            ("HP12", FilterModel::Svf),
            ("HN12", FilterModel::Svf),
            ("BP12", FilterModel::Svf),
            ("BN12", FilterModel::Svf),
            ("PP12", FilterModel::Svf),
            ("PN12", FilterModel::Svf),
            ("NN12", FilterModel::Svf),
            ("LBH12", FilterModel::Svf),
            ("LBH24", FilterModel::Svf4),
            ("LPH12", FilterModel::Svf),
            ("LPH24", FilterModel::Svf4),
            ("LNH12", FilterModel::Svf),
            ("LNH24", FilterModel::Svf4),
            ("BPN12", FilterModel::Svf),
            ("BPN24", FilterModel::Svf4),
        ];
        assert_eq!(svf.len(), 35);
        for (id, model) in svf {
            assert_eq!(filter_model(id), model, "{id}");
        }
        for (id, model, abi_id) in [
            ("Phase24P", FilterModel::Phase24P, 12),
            ("phase24n", FilterModel::Phase24N, 13),
            ("PHASE36P", FilterModel::Phase36P, 14),
            ("Phase36N", FilterModel::Phase36N, 15),
            ("Phase48P", FilterModel::Phase48P, 16),
            ("Phase48N", FilterModel::Phase48N, 17),
        ] {
            assert_eq!(filter_model(id), model, "{id}");
            assert_eq!(model as u8, abi_id);
        }
        // Dedicated single-sided combs, flanges, and nonlinear SVFs route to their own models.
        assert_eq!(filter_model("CombH6P"), FilterModel::HighpassCombPositive);
        assert_eq!(filter_model("CombH6N"), FilterModel::HighpassCombNegative);
        assert_eq!(filter_model("CombL6P"), FilterModel::LowpassCombPositive);
        assert_eq!(filter_model("CombL6N"), FilterModel::LowpassCombNegative);
        assert_eq!(filter_model("FlangeP"), FilterModel::CombPositive);
        assert_eq!(filter_model("FlangeHL6N"), FilterModel::DampedCombNegative);
        assert_eq!(filter_model("Scream"), FilterModel::Scream);
        assert_eq!(filter_model("Wsp"), FilterModel::Wasp);
        assert_eq!(filter_model("Reverb1"), FilterModel::AllPass);
        // Families the engine approximates still use the SVF, never a ladder.
        for id in [
            "Comb+",
            "Phase",
            "Phase12P",
            "Phase24P+L12",
            "Formant",
            "FormantONE",
            "HEQ12",
            "BEQ12",
            "ZDF_A",
            "Bypass",
        ] {
            assert!(
                matches!(
                    filter_model(id),
                    FilterModel::Svf | FilterModel::Svf1 | FilterModel::Svf3 | FilterModel::Svf4
                ),
                "{id} routed to {:?}",
                filter_model(id)
            );
        }
        // The enum discriminants are the serialized ABI.
        assert_eq!(FilterModel::Svf as u8, 0);
        assert_eq!(FilterModel::Ladder as u8, 1);
        assert_eq!(FilterModel::DirtyLadder as u8, 2);
        assert_eq!(FilterModel::Ladder3 as u8, 3);
        assert_eq!(FilterModel::Ladder1 as u8, 4);
        assert_eq!(FilterModel::Svf1 as u8, 5);
        assert_eq!(FilterModel::Svf3 as u8, 6);
        assert_eq!(FilterModel::Svf4 as u8, 7);
        assert_eq!(FilterModel::Moog6 as u8, 8);
        assert_eq!(FilterModel::Moog12 as u8, 9);
        assert_eq!(FilterModel::Moog18 as u8, 10);
        assert_eq!(FilterModel::Moog24 as u8, 11);
    }

    #[test]
    fn preset_filter_types_select_models_for_both_filters() {
        let data = serde_json::json!({
            "VoiceFilter0": {
                "plainParams": { "kParamEnable": 1.0, "kParamType": "MgL24" }
            },
            "VoiceFilter1": {
                "plainParams": { "kParamEnable": 1.0, "kParamType": "DirtyMg" }
            }
        });
        let patch = synthetic_preset(data).to_synth_patch(None);
        assert_eq!(patch.filter_model, FilterModel::Moog24);
        assert_eq!(patch.filter_mode, FilterMode::LowPass);
        assert!(patch.filter2_enabled);
        assert_eq!(patch.filter2_model, FilterModel::DirtyLadder);
        assert_eq!(patch.filter2_mode, FilterMode::LowPass);
    }

    #[test]
    fn imported_phase_filter_models_report_approximation_for_both_voice_filters() {
        let preset = synthetic_preset(serde_json::json!({
            "VoiceFilter0": {
                "plainParams": { "kParamEnable": 1.0, "kParamType": "Phase24P" }
            },
            "VoiceFilter1": {
                "plainParams": { "kParamEnable": 1.0, "kParamType": "Phase48N" }
            }
        }));
        let mut diagnostics = ImportDiagnostics::default();
        let patch = preset.to_synth_patch_diagnosed(None, &mut diagnostics);
        assert_eq!(patch.filter_model, FilterModel::Phase24P);
        assert!(patch.filter2_enabled);
        assert_eq!(patch.filter2_model, FilterModel::Phase48N);
        for class in ["voice-filter-model:Phase24P", "voice-filter-model:Phase48N"] {
            assert!(diagnostics.warnings().iter().any(|warning| {
                warning.class == class
                    && warning.context.kind == ImportWarningKind::Approximation
                    && warning.context.activity == ImportActivity::Active
            }));
        }
    }

    #[test]
    fn pad_lfo5_x_macro6_is_a_live_auxiliary_route() {
        // `PD - Analog Soft Cotton` ModSlot 19: LFO 5 x Macro 6 -> Filter 1
        // cutoff. Macro 6 is 0 in the factory preset, so the route must be
        // silent, but the gate has to stay live so raising Macro 6 works.
        let data = serde_json::json!({
            "Macro5": { "plainParams": { "kParamValue": 0.0 } },
            "ModSlot19": {
                "source": [10, 30],
                "destModuleTypeString": "VoiceFilter",
                "destModuleID": 0,
                "destModuleParamName": "kParamFreq",
                "plainParams": { "kParamAmount": 60.2443665266037 }
            }
        });
        let patch = synthetic_preset(data).to_synth_patch(None);
        assert_eq!(patch.mod_routes.len(), 1);
        let route = &patch.mod_routes[0];
        assert_eq!(route.source, ModSource::Lfo5);
        // Source IDs are 1-based: 30 is Macro 6 (`Macro5` in the JSON).
        assert_eq!(route.auxiliary, Some(ModSource::Macro6));
        assert!(!route.bipolar);
        assert!(!route.auxiliary_inverted);
        assert!((route.amount - 0.602443665266037).abs() < 1e-12);
        assert_eq!(patch.extra_macros[1], 0.0);
    }

    #[test]
    fn amp_envelope_source_id_maps_to_amp_envelope() {
        // the preset source 2 is Env 1. `PL - Sublime Spark` routes it to Filter 1
        // cutoff at +72.87%; dropping it made the imported patch nearly silent.
        let data = serde_json::json!({
            "ModSlot0": {
                "source": [2, 0],
                "destModuleTypeString": "VoiceFilter",
                "destModuleID": 0,
                "destModuleParamName": "kParamFreq",
                "plainParams": { "kParamAmount": 72.87 }
            }
        });
        let patch = synthetic_preset(data).to_synth_patch(None);
        assert_eq!(patch.mod_routes.len(), 1);
        assert_eq!(patch.mod_routes[0].source, ModSource::AmpEnvelope);
        assert!((patch.mod_routes[0].amount - 0.7287).abs() < 1e-12);
    }

    #[test]
    fn filter_envelope_signal_is_the_squared_sustain_control() {
        // The imported filter envelope follows the square of the stored
        // control, like the amplitude envelope. The static cutoff of the demo
        // bass reads 6.56/6.91/7.49/8.93/10.92 octaves at 0/25/50/75/100 %
        // sustain; a linear control reads 1.1 octaves high at 50 %.
        let data = serde_json::json!({
            "Env1": { "plainParams": { "kParamSustain": 0.5 } }
        });
        let patch = synthetic_preset(data).to_synth_patch(None);
        assert!((patch.filter_sustain - 0.25).abs() < 1e-12);
    }

    #[test]
    fn envelope_import_preserves_each_stage_shape() {
        let data = serde_json::json!({
            "Env0": { "plainParams": { "kParamCurve2": 75.0, "kParamCurve3": 25.0 } },
            "Env1": { "plainParams": { "kParamCurve1": 25.0, "kParamCurve2": 75.0 } },
            "Env2": { "plainParams": { "kParamCurve3": 150.0 } },
            "Env3": { "plainParams": { "kParamCurve1": 25.0, "kParamCurve2": 25.0, "kParamCurve3": 25.0 } }
        });
        let patch = synthetic_preset(data).to_synth_patch(None);
        assert_eq!(patch.amp_curve, 0.5);
        assert_eq!(patch.filter_curve, -0.5);
        assert_eq!(patch.env4_curve, -0.5);
        assert_eq!(
            patch.envelope_stage_curves,
            [
                Some(EnvelopeStageCurves {
                    attack: 0.0,
                    decay: 0.5,
                    release: -0.5
                }),
                Some(EnvelopeStageCurves {
                    attack: -0.5,
                    decay: 0.5,
                    release: 0.0
                }),
                Some(EnvelopeStageCurves {
                    attack: 0.0,
                    decay: 0.0,
                    release: 1.0
                }),
                None,
            ]
        );
    }

    #[test]
    fn nonzero_auxiliary_macro_is_not_folded_into_the_amount() {
        let data = serde_json::json!({
            "Macro5": { "plainParams": { "kParamValue": 50.0 } },
            "ModSlot19": {
                "source": [10, 30],
                "destModuleTypeString": "VoiceFilter",
                "destModuleID": 0,
                "destModuleParamName": "kParamFreq",
                "plainParams": { "kParamAmount": 60.2443665266037 }
            }
        });
        let patch = synthetic_preset(data).to_synth_patch(None);
        let route = &patch.mod_routes[0];
        // The imported depth is the row amount; Macro 6 scales it per sample.
        assert!((route.amount - 0.602443665266037).abs() < 1e-12);
        assert_eq!(route.auxiliary, Some(ModSource::Macro6));
        assert_eq!(patch.extra_macros[1], 0.5);
    }

    #[test]
    fn mod_slot_polarity_aux_inversion_bypass_and_zero_amount() {
        let data = serde_json::json!({
            "ModSlot0": {
                "source": [25, 30],
                "destModuleTypeString": "VoiceFilter",
                "destModuleID": 0,
                "destModuleParamName": "kParamFreq",
                "plainParams": {
                    "kParamAmount": -61.40352487564087,
                    "kParamBipolar": 1.0,
                    "kParamAuxInverted": 1.0
                }
            },
            "ModSlot1": {
                "source": [7, 0],
                "destModuleTypeString": "VoiceFilter",
                "destModuleID": 0,
                "destModuleParamName": "kParamFreq",
                "plainParams": { "kParamAmount": 50.0, "kParamBypass": 1.0 }
            },
            "ModSlot2": {
                "source": [7, 0],
                "destModuleTypeString": "VoiceFilter",
                "destModuleID": 0,
                "destModuleParamName": "kParamFreq",
                "plainParams": { "kParamAmount": 0.0 }
            }
        });
        let patch = synthetic_preset(data).to_synth_patch(None);
        // The bypassed and zero-amount rows contribute nothing.
        assert_eq!(patch.mod_routes.len(), 1);
        let route = &patch.mod_routes[0];
        assert_eq!(route.source, ModSource::Macro1);
        assert_eq!(route.auxiliary, Some(ModSource::Macro6));
        assert!(route.bipolar);
        assert!(route.auxiliary_inverted);
        assert!((route.amount + 0.6140352487564087).abs() < 1e-12);
    }

    #[test]
    fn preset_detune_matches_stored_curve() {
        // Each pair is (stored value, half-span cents) from the stored mapping
        // `200 * sqrt(stored)^2.5` law; 0.16 is the point checked against the
        // plug-in's own 0.4 control.
        for (raw, cents) in [
            (0.04, 3.578),
            (0.16, 20.239),
            (0.25, 35.355),
            (0.5, 84.090),
            (1.0, 200.0),
        ] {
            let mapped = preset_detune_cents(raw);
            assert!(
                (mapped - cents).abs() < 0.2,
                "detune {raw} -> {mapped}, expected {cents}"
            );
        }
        // Legacy values above 1.0 were already cents.
        assert!((preset_detune_cents(20.0) - 20.0).abs() < 1e-9);
    }

    #[test]
    fn imports_wavetable_unison_detune_as_per_slot_cents_depth() {
        let oscillator = |slot, stored| {
            json!({
                (format!("WTOsc{slot}")): { "plainParams": {} },
                "plainParams": { "kParamEnable": 1.0, "kParamDetune": stored, "kParamUnison": 4 },
            })
        };
        let route = |module, slot, amount, bipolar| {
            json!({
                "source": [25, 0],
                "destModuleTypeString": module,
                "destModuleID": slot,
                "destModuleParamName": "kParamDetune",
                "plainParams": { "kParamAmount": amount, "kParamBipolar": bipolar },
            })
        };
        let mut data = json!({
            "Oscillator0": oscillator(0, 0.16),
            "Oscillator1": oscillator(1, 0.25),
            "Oscillator2": oscillator(2, 0.25),
            "ModSlot0": route("Oscillator", 0, 9.0, 0.0),
            "ModSlot1": route("WTOsc", 1, -9.0, 1.0),
            "ModSlot2": route("Oscillator", 2, 75.0, 0.0),
            "ModSlot3": route("GranularOsc", 0, 40.0, 0.0),
            "ModSlot4": route("SampleOsc", 2, 40.0, 0.0),
        });
        data["ModSlot0"]["source"][1] = json!(26);
        data["ModSlot0"]["plainParams"]["kParamAuxInverted"] = json!(1.0);
        let mut diagnostics = ImportDiagnostics::default();
        let patch = synthetic_preset(data).to_synth_patch_diagnosed(None, &mut diagnostics);
        assert_eq!(patch.mod_routes.len(), 3);
        let expected = [
            (
                ModDestination::OscillatorADetune,
                (preset_detune_cents(0.25) - preset_detune_cents(0.16)) / 100.0,
                false,
            ),
            (
                ModDestination::OscillatorBDetune,
                (preset_detune_cents(0.16) - preset_detune_cents(0.34)) / 200.0,
                true,
            ),
            (
                ModDestination::OscillatorCDetune,
                (100.0 - preset_detune_cents(0.25)) / 100.0,
                false,
            ),
        ];
        for (route, (destination, depth, bipolar)) in patch.mod_routes.iter().zip(expected) {
            assert_eq!(route.destination, destination);
            assert!((route.amount - depth).abs() < 1e-12);
            assert_eq!(route.bipolar, bipolar);
        }
        assert_eq!(patch.detune_cents, preset_detune_cents(0.16));
        assert_eq!(patch.oscillator_b_detune_cents, preset_detune_cents(0.25));
        assert_eq!(patch.oscillator_c_detune_cents, preset_detune_cents(0.25));
        let approximated = diagnostics
            .warnings()
            .iter()
            .filter(|warning| {
                warning.context.kind == ImportWarningKind::Approximation
                    && warning.class.ends_with(".kParamDetune")
            })
            .map(|warning| warning.count)
            .sum::<usize>();
        assert_eq!(approximated, 3);
    }

    #[test]
    fn omits_detune_routes_without_a_calibrated_native_span() {
        for (stored, amount) in [(18.0, 0.4), (0.9, -0.3), (0.0, -0.4)] {
            assert_eq!(
                detune_route_amount(
                    Some(&json!({ "plainParams": { "kParamDetune": stored } })),
                    amount,
                    false,
                ),
                None,
            );
        }
    }

    #[test]
    fn fx_macro_routes_are_real_routes_not_folded_parameters() {
        let data = serde_json::json!({
            "Macro1": { "plainParams": { "kParamValue": 20.0 } },
            "ModSlot0": {
                "source": [26, 0],
                "destModuleTypeString": "FXDistortion",
                "destModuleID": 0,
                "destModuleParamName": "kParamWet",
                "plainParams": { "kParamAmount": 100.0 }
            },
            "FXRack0": {
                "FX": [{
                    "FXDistortion": {
                        "plainParams": { "kParamDrive": 50.0, "kParamWet": 0.0 }
                    },
                    "type": 0
                }]
            }
        });
        let patch = synthetic_preset(data).to_synth_patch(None);
        let distortion = patch
            .fx
            .iter()
            .find(|fx| fx.fx_type == SynthFxType::Distortion)
            .expect("distortion must import");
        // The importer keeps the macro value out of the base mix.
        assert_eq!(distortion.param("mix"), Some(0.0));
        assert_eq!(patch.fx_mod_routes.len(), 1);
        let route = patch.fx_mod_routes[0];
        assert_eq!(route.source, ModSource::Macro2);
        assert_eq!(route.fx_index, 0);
        assert_eq!(route.parameter, FxParam::Wet);
        assert!((route.amount - 1.0).abs() < 1e-9);
        assert!(!route.bipolar);
    }

    #[test]
    fn fx_import_reports_dropped_routes_and_preserves_known_auxiliary_depth() {
        let route = |module, id: Value, sources, amount, bypass| {
            json!({
                "source": sources,
                "destModuleTypeString": module,
                "destModuleID": id,
                "destModuleParamName": "kParamWet",
                "plainParams": { "kParamAmount": amount, "kParamBypass": bypass },
            })
        };
        let data = json!({
            "Macro0": { "plainParams": { "kParamValue": 25.0 } },
            "FXRack0": { "FX": [
                { "FXDelay": { "plainParams": {} } },
                { "FXComp": { "plainParams": { "kParamMultiband": 1.0 } } },
            ] },
            "ModSlot0": route("FXDelay", json!(0), [26, 38], 50.0, 0.0),
            "ModSlot1": route("FXDelay", json!(0), [26, 25], 40.0, 0.0),
            "ModSlot2": route("FXDelay", json!(0), [26, 53], 50.0, 0.0),
            "ModSlot3": route("FXDelay", json!(0), [52, 0], 50.0, 0.0),
            "ModSlot4": route("FXDelay", json!(0), [52, 0], 50.0, 1.0),
            "ModSlot5": route("FXDelay", json!(0), [52, 0], 0.0, 0.0),
            "ModSlot6": route("FXDelay", Value::Null, [26, 0], 50.0, 0.0),
            "ModSlot7": route("FXDelay", json!(3), [26, 0], 50.0, 0.0),
            "ModSlot8": route("FXChorus", json!(0), [26, 0], 50.0, 0.0),
            "ModSlot9": route("FXDelay", json!(0), [38, 0], 50.0, 0.0),
            "ModSlot10": route("FXComp", json!(1), [26, 38], 25.0, 0.0),
        });
        let mut diagnostics = ImportDiagnostics::default();
        let patch = synthetic_preset(data).to_synth_patch_diagnosed(None, &mut diagnostics);
        let amounts: Vec<_> = patch
            .fx_mod_routes
            .iter()
            .map(|route| route.amount)
            .collect();
        assert_eq!(amounts, [0.5, 0.4, 0.5, 0.25]);
        assert_eq!(
            patch.fx_mod_routes[1].auxiliary.unwrap().source,
            ModSource::Macro1
        );
        assert_eq!(patch.fx_mod_routes[2].source, ModSource::Constant);
        assert_eq!(patch.fx_mod_routes[3].fx_index, 1);
        assert_eq!(patch.fx[1].fx_type, SynthFxType::Multiband);
        for (class, kind, activity) in [
            (
                "fx-route-aux-source:53",
                ImportWarningKind::Unsupported,
                ImportActivity::Active,
            ),
            (
                "fx-route-source:52",
                ImportWarningKind::Unsupported,
                ImportActivity::Active,
            ),
            (
                "fx-route-target-missing:FXDelay",
                ImportWarningKind::Unsupported,
                ImportActivity::Unknown,
            ),
            (
                "fx-route-target-unavailable:FXDelay",
                ImportWarningKind::Unsupported,
                ImportActivity::Unknown,
            ),
            (
                "fx-route-module-mismatch:FXChorus",
                ImportWarningKind::Unsupported,
                ImportActivity::Unknown,
            ),
        ] {
            let finding = diagnostics
                .warnings()
                .iter()
                .find(|warning| warning.class == class);
            let finding = finding.unwrap_or_else(|| panic!("missing finding {class}"));
            assert_eq!(finding.count, 1, "{class}");
            assert_eq!(
                finding.context,
                ImportContext {
                    kind,
                    activity,
                    scope: ImportScope::EffectRoute
                }
            );
        }
    }

    #[test]
    fn path_smoothing_preserves_the_response_time_and_endpoints() {
        for (percent, expected_ms) in [
            (0, 0.0),
            (50, 6.0),
            (65, 16.0),
            (75, 35.0),
            (85, 96.0),
            (100, 500.0),
        ] {
            let path = json!({"plainParams":{"kParamType":"Path", "kParamSmooth": percent}});
            let ms = lfo_smooth(Some(&path)).powi(2)
                * oc_synth_core::synth::MAX_LFO_SMOOTH_SECONDS
                * 1000.0;
            assert!((ms - expected_ms).abs() < 1.0, "{percent}%: {ms} ms");
        }
        let curve = json!({"plainParams":{"kParamType":"Curve", "kParamSmooth": 75}});
        assert_eq!(lfo_smooth(Some(&curve)), 0.75);
    }

    #[test]
    fn source_backed_project_overrides_keep_non_numeric_patch_state() {
        use oc_dsl::ast::ParamValue;

        let preset = synthetic_preset(json!({
            "component": "processor",
            "Oscillator0": { "plainParams": {} },
            "RoutingSlot0": { "plainParams": { "kParamRoutingDest": "kRoutingDestDirect" } },
            "LFO0": {
                "plainParams": { "kParamType": "Path" },
                "pathData": {
                    "numPoints": 3, "isOpen": false,
                    "xVals": [0.0, 0.8, 0.3], "yVals": [0.6, 0.0, 0.9]
                }
            },
            "ModSlot0": {
                "source": [39, 6], "destModuleTypeString": "Oscillator",
                "destModuleID": 0, "destModuleParamName": "kParamVolume",
                "plainParams": {
                    "kParamAmount": 50.0, "kParamBipolar": 1.0, "kParamMainCurveData": 1.0
                },
                "flex": [{ "numPoints": 1, "xVals": [0.0, 1.0], "yVals": [0.0, 1.0] }]
            },
            "LFO1": { "plainParams": { "kParamRate": 6.25, "kParamBeatSync": 1.0 } },
            "ModSlot1": {
                "source": [25, 0], "destModuleTypeString": "LFO",
                "destModuleID": 0, "destModuleParamName": "kParamRate",
                "plainParams": { "kParamAmount": 25.0 }
            },
            "ModSlot2": {
                "source": [25, 0], "destModuleTypeString": "LFO",
                "destModuleID": 1, "destModuleParamName": "kParamRate",
                "plainParams": { "kParamAmount": 25.0 }
            },
            "FXRack0": { "FX": [{ "FXConv": {
                "embeddedIR": [[0.5, 0.0], [0.0, 0.25]], "sampleRate": 48_000
            } }] },
        }));
        let root = oc_test_support::temp_dir("opencompose-synth-import", "source-backed-overrides");
        let file = "fixture.SerumPreset";
        std::fs::write(root.join(file), preset.to_vst3_state().unwrap()).unwrap();
        let patch = preset.to_synth_patch(Some(&root));
        let mut params = patch.to_project_params().unwrap();
        params.push(("serum_file".into(), ParamValue::String(file.into())));
        let amplitude = params
            .iter_mut()
            .find(|(key, _)| key == "osc.a.level")
            .unwrap();
        amplitude.1 = ParamValue::Number(0.3);

        let restored = crate::load_project_patch(&params, Some(&root)).unwrap();
        assert_eq!(restored.oscillator_a_level, 0.3);
        assert!(patch.lfo_path_y[0].is_some());
        assert!(patch.mod_routes[0].input_curves[0].is_some());
        assert!(patch.source_filter_routes.is_some());
        assert!(patch.fx[0].impulse.is_some());
        assert_eq!(restored.lfo_path_y, patch.lfo_path_y);
        assert!(patch.lfo_rate_states[..2].iter().all(Option::is_some));
        assert_eq!(restored.lfo_rate_states, patch.lfo_rate_states);
        let state = serde_json::to_vec(&restored).unwrap();
        let restored_state: SynthPatch = serde_json::from_slice(&state).unwrap();
        assert_eq!(restored_state.lfo_rate_states, patch.lfo_rate_states);
        for (slot, key) in ["lfo.sync_div", "lfo2.sync_div"].into_iter().enumerate() {
            let mut edited = params.clone();
            edited.iter_mut().find(|(name, _)| name == key).unwrap().1 = ParamValue::Number(0.0);
            let edited_patch = crate::load_project_patch(&edited, Some(&root)).unwrap();
            assert!(edited_patch.lfo_rate_states[slot].is_none());
            assert!(edited_patch.lfo_rate_states[1 - slot].is_some());
        }
        assert_eq!(
            serde_json::to_value(restored.mod_routes[0]).unwrap(),
            serde_json::to_value(patch.mod_routes[0]).unwrap(),
        );
        assert_eq!(restored.source_filter_routes, patch.source_filter_routes);
        assert_eq!(restored.fx[0].impulse, patch.fx[0].impulse);

        let render = |patch| {
            let mut synth =
                oc_synth_core::synth::OpenSynth::try_new_with_tempo(patch, 120.0).unwrap();
            synth.note_on(0, 60, 96);
            (0..1024)
                .map(|_| synth.next_stereo(48_000))
                .collect::<Vec<_>>()
        };
        let reopened = render(restored);
        let mut expected = patch;
        expected.oscillator_a_level = 0.3;
        assert!(reopened.iter().flatten().any(|sample| sample.abs() > 1e-4));
        assert_eq!(reopened, render(expected));

        let effect_type = params
            .iter_mut()
            .find(|(key, _)| key == "fx.1.type")
            .unwrap();
        effect_type.1 = ParamValue::Number(SynthFxType::Delay.index() as f64);
        let replaced = crate::load_project_patch(&params, Some(&root)).unwrap();
        assert_eq!(replaced.fx[0].fx_type, SynthFxType::Delay);
        assert!(replaced.fx[0].impulse.is_none());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn convolution_import_reads_ir_assets_and_bypasses_a_missing_reference() {
        let root = oc_test_support::temp_dir("opencompose-synth-import", "impulse-media");
        let directory = root.join("Impulses");
        std::fs::create_dir(&directory).unwrap();
        write_test_wav(&directory.join("mono.wav"), |_| 0.5);
        let patch_data = |impulse| {
            json!({
                "FXRack0": { "FX": [{ "FXConv": impulse }] },
            })
        };
        let file =
            |path| json!({ "relativePathToIR": path, "plainParams": { "kParamIpTrim": -6.0 } });
        let patch = synthetic_preset(patch_data(file("mono.wav"))).to_synth_patch(Some(&root));
        assert!(patch.fx[0].enabled);
        assert!(patch.fx[0].impulse.is_some());
        let gain = patch.fx[0].param("input_gain").unwrap();
        assert!((gain - 10.0_f64.powf(-0.3)).abs() < 1e-9);
        assert_eq!(patch.fx[0].param("predelay"), Some(0.0));
        let embedded = json!({
            "embeddedIR": [[1.0, 0.0], [0.0, 0.5]], "sampleRate": 48000,
            "relativePathToIR": "unavailable.wav",
            "plainParams": { "kParamSize": 200.0, "kParamTone": -75.0 },
        });
        let patch = synthetic_preset(patch_data(embedded)).to_synth_patch(Some(&root));
        assert!(patch.fx[0].enabled);
        let impulse = patch.fx[0].impulse.as_ref().unwrap();
        assert_eq!(
            serde_json::to_value(impulse).unwrap()["duration_scale"],
            2.0
        );
        assert_eq!(patch.fx[0].param("tone"), Some(-0.75));
        let gain = patch.fx[0].param("input_gain").unwrap();
        assert!((gain - 10.0_f64.powf(-0.9)).abs() < 1e-9);
        let zero_trim = json!({
            "relativePathToIR": "mono.wav",
            "plainParams": { "kParamIpTrim": 0.0 },
        });
        let patch = synthetic_preset(patch_data(zero_trim)).to_synth_patch(Some(&root));
        assert_eq!(patch.fx[0].param("input_gain"), Some(1.0));
        assert_eq!(
            SynthFx::new(SynthFxType::Conv).param("input_gain"),
            Some(1.0)
        );

        let mut diagnostics = ImportDiagnostics::default();
        let patch = synthetic_preset(patch_data(file("unavailable.wav")))
            .to_synth_patch_diagnosed(Some(&root), &mut diagnostics);
        assert!(!patch.fx[0].enabled);
        assert!(diagnostics.warnings().iter().any(|warning| {
            warning.class == "fx-convolution-impulse-unavailable"
                && warning.context.kind == ImportWarningKind::MissingDependency
        }));
        let mut long = hound::WavWriter::create(
            directory.join("long.wav"),
            hound::WavSpec {
                channels: 1,
                sample_rate: 48_000,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )
        .unwrap();
        for index in 0..=oc_synth_fx::ConvolutionImpulse::MAX_FRAMES {
            long.write_sample(if index == 0 { 16384i16 } else { 0 })
                .unwrap();
        }
        long.finalize().unwrap();
        let mut diagnostics = ImportDiagnostics::default();
        let patch = synthetic_preset(patch_data(file("long.wav")))
            .to_synth_patch_diagnosed(Some(&root), &mut diagnostics);
        assert!(patch.fx[0].enabled && patch.fx[0].impulse.is_some());
        assert!(diagnostics.warnings().iter().any(|warning| {
            warning.class == "fx-convolution-impulse-truncated"
                && warning.context.kind == ImportWarningKind::Approximation
        }));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn imported_fx_auxiliary_retains_live_wheel_curve_through_source_reopen() {
        use oc_dsl::ast::ParamValue;
        let data = json!({
            "FXRack0": {"FX": [{"type": 6, "FXEQ": {"plainParams": {"kParamFreq2": 70.0, "kParamType2": 2}}}]},
            "ModSlot0": {
                "source": [30, 1], "destModuleTypeString": "FXEQ",
                "destModuleID": 0, "destModuleParamName": "kParamFreq2",
                "plainParams": {
                    "kParamAmount": 80.0, "kParamAuxInverted": 1.0, "kParamAuxCurveData": 1.0
                },
                "flex": [
                    {},
                    {"numPoints": 2, "xVals": [0.0, 0.5, 1.0], "yVals": [1.0, 0.75, 0.0]}
                ]
            }
        });
        let source = synthetic_preset(data);
        let mut diagnostics = ImportDiagnostics::default();
        let patch = source.to_synth_patch_diagnosed(None, &mut diagnostics);
        assert_eq!(patch.fx_mod_routes.len(), 1);
        let route = patch.fx_mod_routes[0];
        assert_eq!(route.source, ModSource::Macro6);
        assert_eq!(route.parameter, FxParam::Freq2);
        assert_eq!(route.amount, 0.8);
        let aux = route.auxiliary.unwrap();
        assert_eq!(aux.source, ModSource::ModWheel);
        assert!(aux.inverted);
        assert_eq!(
            modulation_auxiliary_depth(aux.source, 0.5, aux.curve.as_ref(), true),
            0.75
        );
        let bytes = serde_json::to_vec(&patch).unwrap();
        let restored: SynthPatch = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(serde_json::to_vec(&restored).unwrap(), bytes);

        let root = oc_test_support::temp_dir("opencompose-synth-import", "live-fx-auxiliary");
        let file = "fixture.SerumPreset";
        std::fs::write(root.join(file), source.to_vst3_state().unwrap()).unwrap();
        let mut project = patch.to_project_params().unwrap();
        project.push(("serum_file".into(), ParamValue::String(file.into())));
        let reopened = crate::load_project_patch(&project, Some(&root)).unwrap();
        let aux = reopened.fx_mod_routes[0].auxiliary.unwrap();
        assert_eq!(aux.source, ModSource::ModWheel);
        assert!(aux.inverted && aux.curve.is_some());
        assert!(patch.to_ocp_params().unwrap_err().contains("FX auxiliary"));
    }

    #[test]
    fn imported_delay_first_taps_follow_independent_times_and_offsets() {
        let rate = 8_000.0;
        // Past the alignment delay, stereo taps are independent. Ping-pong
        // sends the first left tap into the right delay even at zero feedback.
        for (controls, tempo, expected) in [
            (json!({}), 120.0, [0.5, 0.5]),
            (
                json!({"kParamTimeL": 0.047, "kParamOffsetL": 1.5}),
                120.0,
                [0.375, 0.5],
            ),
            (
                json!({"kParamTimeL": 0.047, "kParamOffsetL": 1.5}),
                240.0,
                [0.1875, 0.25],
            ),
            (
                json!({
                    "kParamTimeL": 0.049, "kParamTimeR": 0.049,
                    "kParamOffsetL": 0.5, "kParamOffsetR": 0.55, "kParamMode": 1.0
                }),
                120.0,
                [0.125, 0.2625],
            ),
            (
                json!({"kParamTimeR": 0.025, "kParamOffsetR": 0.5}),
                120.0,
                [0.5, 0.0625],
            ),
            (
                json!({"kParamTimeL": 0.4, "kParamTimeR": 0.25, "kParamOffsetR": 0.5}),
                240.0,
                [1.2, 0.5],
            ),
            (
                json!({
                    "kParamTimeL": 0.001, "kParamTimeR": 0.006,
                    "kParamOffsetL": 0.5, "kParamOffsetR": 0.5
                }),
                120.0,
                [0.001953125, 0.015625],
            ),
            (
                json!({"kParamBeatSync": 0, "kParamTimeL": 0.25, "kParamTimeR": 0.1,
                "kParamOffsetL": 0.5}),
                90.0,
                [0.125, 0.1],
            ),
            (
                json!({"kParamBeatSync": 0, "kParamTimeL": 0.25, "kParamTimeR": 0.1,
                "kParamOffsetL": 0.25}),
                240.0,
                [0.125, 0.1],
            ),
        ] {
            let synced = controls.get("kParamBeatSync").is_none();
            let mut controls = controls;
            controls["kParamFeedback"] = json!(0.0);
            controls["kParamWet"] = json!(100.0);
            let data = json!({"FXRack0": {"FX": [
                {"type": 4, "FXDelay": {"plainParams": controls}}
            ]}});
            let mut diagnostics = ImportDiagnostics::default();
            let patch = synthetic_preset(data).to_synth_patch_diagnosed(None, &mut diagnostics);
            let mut rack = oc_synth_fx::SynthFxChain::new();
            rack.sync_from_patch(&patch.fx);
            rack.prepare_live(rate);
            let latency = rack.latency_samples();
            rack.set_tempo(tempo);
            assert_eq!(rack.latency_samples(), latency);
            let expected = expected.map(|seconds| latency as f64 + rate * seconds);
            let mut peaks = [(0, 0.0_f64); 2];
            for frame in 0..expected[0].max(expected[1]).ceil() as usize + 10 {
                let input = f64::from(frame == 0);
                for (sample, peak) in rack.process(input, input, rate).into_iter().zip(&mut peaks) {
                    if sample.abs() > peak.1 {
                        *peak = (frame, sample.abs());
                    }
                }
            }
            for (peak, expected) in peaks.into_iter().zip(expected) {
                assert!(
                    peak.1 > 0.5 && (peak.0 as f64 - expected).abs() <= 1.0,
                    "{controls} at {tempo} BPM: {peak:?}, expected {expected}",
                );
            }
            let classes: Vec<_> = diagnostics
                .warnings()
                .iter()
                .map(|warning| warning.class.as_str())
                .collect();
            assert!(!classes.contains(&"fx-delay-routing"));
            assert!(classes.contains(&if synced {
                "fx-delay-time-sync"
            } else {
                "fx-delay-time-free"
            }));
        }
    }

    #[test]
    fn imported_delay_reports_tempo_division_time_routes() {
        let data = json!({
            "FXRack0": { "FX": [
                { "type": 4, "FXDelay": { "plainParams": { "kParamTimeL": 0.25 } } },
                { "type": 4, "FXDelay": { "plainParams": {
                    "kParamTimeL": 0.25, "kParamBeatSync": 0.0
                } } }
            ]},
            "ModSlot0": { "source": [25, 0], "destModuleTypeString": "FXDelay",
                "destModuleID": 0, "destModuleParamName": "kParamTimeL",
                "plainParams": { "kParamAmount": 25.0 } },
            "ModSlot1": { "source": [25, 0], "destModuleTypeString": "FXDelay",
                "destModuleID": 1, "destModuleParamName": "kParamTimeL",
                "plainParams": { "kParamAmount": 25.0 } },
        });
        let mut diagnostics = ImportDiagnostics::default();
        let patch = synthetic_preset(data).to_synth_patch_diagnosed(None, &mut diagnostics);
        assert_eq!(patch.fx_mod_routes.len(), 2);
        assert_eq!(patch.fx_mod_routes[0].fx_index, 0);
        assert_eq!(patch.fx_mod_routes[0].parameter, FxParam::Quarters);
        assert_eq!(patch.fx_mod_routes[1].fx_index, 1);
        assert_eq!(patch.fx_mod_routes[1].parameter, FxParam::Time);
        assert!(
            !diagnostics
                .warnings()
                .iter()
                .any(|warning| warning.class == "fx-delay-route-sync-time")
        );
    }

    #[test]
    fn imported_delay_without_feedback_uses_preset_default() {
        let data = serde_json::json!({
            "FXRack0": {
                "FX": [{
                    "FXDelay": {
                        "plainParams": { "kParamTimeL": 0.05, "kParamWet": 40.0 }
                    },
                    "type": 4
                }]
            }
        });
        let patch = synthetic_preset(data).to_synth_patch(None);
        let delay = patch
            .fx
            .iter()
            .find(|fx| fx.fx_type == SynthFxType::Delay)
            .expect("delay must import");
        assert_eq!(delay.param("feedback"), Some(0.4));
        assert_eq!(delay.param("quarters"), Some(0.25));
    }

    #[test]
    fn imported_distortion_stage_count_is_clamped_to_the_palette() {
        let data = serde_json::json!({
            "FXRack0": {
                "FX": [{
                    "FXDistortion": {
                        "plainParams": { "kParamDrive": 50.0, "kParamNumStages": 9.0 }
                    },
                    "type": 0
                }]
            }
        });
        let patch = synthetic_preset(data).to_synth_patch(None);
        let distortion = patch
            .fx
            .iter()
            .find(|fx| fx.fx_type == SynthFxType::Distortion)
            .expect("distortion must import");
        assert_eq!(distortion.param("stages"), Some(9.0));
        assert_eq!(distortion.param("mode"), Some(0.0));
    }

    #[test]
    fn bass_style_fx_routes_are_imported_to_the_right_slots_and_parameters() {
        // Mirrors BA - Sweet Bass: Macro2 -> distortion wet, Macro4 -> EQ high
        // gain, Macro8 (serialized Macro7) -> flanger wet, plus the LFO
        // depth/feedback and EQ-frequency routes from that preset.
        let data = serde_json::json!({
            "ModSlot3": {
                "source": [26, 0],
                "destModuleTypeString": "FXDistortion",
                "destModuleID": 0,
                "destModuleParamName": "kParamWet",
                "plainParams": { "kParamAmount": 100.0 }
            },
            "ModSlot6": {
                "source": [28, 0],
                "destModuleTypeString": "FXEQ",
                "destModuleID": 1,
                "destModuleParamName": "kParamGain2",
                "plainParams": { "kParamAmount": 39.473676681518555 }
            },
            "ModSlot9": {
                "source": [31, 0],
                "destModuleTypeString": "FXEQ",
                "destModuleID": 1,
                "destModuleParamName": "kParamFreq1",
                "plainParams": { "kParamAmount": 100.0 }
            },
            "ModSlot10": {
                "source": [8, 0],
                "destModuleTypeString": "FXFlanger",
                "destModuleID": 2,
                "destModuleParamName": "kParamFeedback",
                "plainParams": { "kParamAmount": -11.32138967514038 }
            },
            "ModSlot11": {
                "source": [9, 0],
                "destModuleTypeString": "FXFlanger",
                "destModuleID": 2,
                "destModuleParamName": "kParamDepth",
                "plainParams": { "kParamAmount": 47.51026630401611 }
            },
            "ModSlot12": {
                "source": [32, 0],
                "destModuleTypeString": "FXFlanger",
                "destModuleID": 2,
                "destModuleParamName": "kParamWet",
                "plainParams": { "kParamAmount": 100.0 }
            },
            "FXRack0": {
                "FX": [
                    { "type": 0, "FXDistortion": { "plainParams": { "kParamWet": 0.0 } } },
                    { "type": 6, "FXEQ": { "plainParams": { "kParamGain2": 5.0 } } },
                    { "type": 3, "FXFlanger": { "plainParams": { "kParamWet": 0.0 } } }
                ]
            }
        });
        let patch = synthetic_preset(data).to_synth_patch(None);
        assert_eq!(patch.fx.len(), 3);
        assert_eq!(patch.fx_mod_routes.len(), 6);
        let find = |source, parameter| {
            patch
                .fx_mod_routes
                .iter()
                .find(|route| route.source == source && route.parameter == parameter)
                .copied()
                .unwrap_or_else(|| panic!("missing {source:?} -> {parameter:?} route"))
        };
        assert_eq!(find(ModSource::Macro2, FxParam::Wet).fx_index, 0);
        let gain = find(ModSource::Macro4, FxParam::Gain2);
        assert_eq!(gain.fx_index, 1);
        assert!((gain.amount - 0.394_736_766_815_185_55).abs() < 1e-9);
        assert_eq!(find(ModSource::Macro7, FxParam::Freq1).fx_index, 1);
        let feedback = find(ModSource::Lfo3, FxParam::Feedback);
        assert_eq!(feedback.fx_index, 2);
        assert!(feedback.amount < 0.0);
        assert_eq!(find(ModSource::Lfo4, FxParam::Depth).fx_index, 2);
        assert_eq!(find(ModSource::Macro8, FxParam::Wet).fx_index, 2);
    }

    #[test]
    fn fx_routes_to_sent_bus_modules_resolve() {
        let data = serde_json::json!({
            "ModSlot0": {
                "source": [26, 0],
                "destModuleTypeString": "FXDelay",
                "destModuleID": 100,
                "destModuleParamName": "kParamWet",
                "plainParams": { "kParamAmount": 100.0 }
            },
            "FXRack1": {
                "FX": [{ "type": 4, "FXDelay": { "plainParams": { "kParamTimeL": 0.2 } } }]
            },
            "RoutingSlot0": { "plainParams": { "kParamFXBus1Level": 100.0 } }
        });
        let patch = synthetic_preset(data).to_synth_patch(None);
        assert_eq!(patch.fx[0].fx_type, SynthFxType::ParallelRack);
        assert_eq!(patch.fx[1].fx_type, SynthFxType::Delay);
        assert_eq!(patch.fx_mod_routes.len(), 1);
        assert_eq!(patch.fx_mod_routes[0].fx_index, 1);
        assert_eq!(patch.fx_mod_routes[0].parameter, FxParam::Wet);
    }

    #[test]
    fn fx_routes_to_skipped_bus_racks_are_dropped() {
        // the preset IDs are rack*100 + position. This bus rack has no routing send,
        // so it is not imported and a route that addresses it has no target.
        let data = serde_json::json!({
            "ModSlot0": {
                "source": [26, 0],
                "destModuleTypeString": "FXDistortion",
                "destModuleID": 103,
                "destModuleParamName": "kParamWet",
                "plainParams": { "kParamAmount": 100.0 }
            },
            "ModSlot1": {
                "source": [26, 0],
                "destModuleTypeString": "FXDistortion",
                "destModuleID": 0,
                "destModuleParamName": "kParamWet",
                "plainParams": { "kParamAmount": 100.0 }
            },
            "FXRack0": {
                "FX": [
                    { "type": 0, "FXDistortion": { "plainParams": { "kParamWet": 0.0 } } }
                ]
            },
            "FXRack1": {
                "FX": [
                    { "type": 0, "FXDistortion": { "plainParams": { "kParamWet": 0.0 } } }
                ]
            }
        });
        let patch = synthetic_preset(data).to_synth_patch(None);
        assert_eq!(patch.fx.len(), 1);
        assert_eq!(patch.fx[0].fx_type, SynthFxType::Distortion);
        assert_eq!(patch.fx_mod_routes.len(), 1);
        assert_eq!(patch.fx_mod_routes[0].fx_index, 0);
        assert_eq!(patch.fx_mod_routes[0].parameter, FxParam::Wet);
    }

    #[test]
    fn skipped_fx_mod_targets_are_dropped_without_misaddressing() {
        let data = serde_json::json!({
            "ModSlot0": {
                "source": [26, 0],
                "destModuleTypeString": "FXFuture",
                "destModuleID": 0,
                "destModuleParamName": "kParamWet",
                "plainParams": { "kParamAmount": 100.0 }
            },
            "ModSlot1": {
                "source": [26, 0],
                "destModuleTypeString": "FXDelay",
                "destModuleID": 1,
                "destModuleParamName": "kParamOffsetL",
                "plainParams": { "kParamAmount": 100.0 }
            },
            "FXRack0": {
                "FX": [
                    { "type": 99, "FXFuture": { "plainParams": { "kParamWet": 30.0 } } },
                    { "type": 4, "FXDelay": { "plainParams": { "kParamWet": 20.0 } } }
                ]
            }
        });
        let patch = synthetic_preset(data).to_synth_patch(None);
        assert_eq!(patch.fx.len(), 1);
        assert_eq!(patch.fx[0].fx_type, SynthFxType::Delay);
        assert!(patch.fx_mod_routes.is_empty());
    }

    #[test]
    fn imported_distortion_level_and_eq_units_match_the_engine() {
        let data = serde_json::json!({
            "FXRack0": {
                "FX": [
                    {
                        "type": 0,
                        "FXDistortion": {
                            "plainParams": {
                                "kParamDrive": 50.0,
                                "kParamWet": 80.0,
                                "kParamLevelOut": 0.5
                            }
                        }
                    },
                    {
                        "type": 6,
                        "FXEQ": {
                            "plainParams": {
                                "kParamFreq1": 291.48,
                                "kParamFreq2": 5486.7,
                                "kParamGain1": -5.26,
                                "kParamGain2": 5.05
                            }
                        }
                    }
                ]
            }
        });
        let patch = synthetic_preset(data).to_synth_patch(None);
        let distortion = &patch.fx[0];
        assert!((distortion.param("drive").unwrap() - 0.5).abs() < 1e-9);
        assert!((distortion.param("mix").unwrap() - 0.8).abs() < 1e-9);
        // The native wet trim stays neutral; the preset's trim is `level_out`.
        assert!((distortion.param("level").unwrap() - 1.0).abs() < 1e-9);
        // kParamLevelOut 0.5 is unity under the stored `4 * LO^2` law.
        assert!((distortion.param("level_out").unwrap() - 1.0).abs() < 1e-9);
        let eq = &patch.fx[1];
        assert!((eq.param("low").unwrap() - -5.26).abs() < 1e-9);
        assert!((eq.param("high").unwrap() - 5.05).abs() < 1e-9);
        assert!((eq.param("low_freq").unwrap() - 291.48).abs() < 1e-9);
        assert!((eq.param("high_freq").unwrap() - 5486.7).abs() < 1e-9);
        // No type keys: the legacy shelves stay in place.
        assert_eq!(eq.param("type1"), Some(-1.0));
        assert_eq!(eq.param("type2"), Some(-1.0));
        assert_eq!(eq.param("reso1"), Some(60.0));
    }

    #[test]
    fn imported_compressor_threshold_follows_the_stored_taper() {
        // Fit values of 60*log10(1-a) + 13.50 dB; the stored knees at
        // 0.30/0.45/0.60/0.75/0.90 are within 0.2 dB of these.
        for (knob, expected) in [
            (0.0, 13.50),
            (0.30, 4.21),
            (0.45, -2.08),
            (0.60, -10.38),
            (0.75, -22.62),
            (0.90, -46.50),
        ] {
            let value = preset_compressor_threshold(knob);
            assert!(
                (value - expected).abs() < 0.05,
                "knob {knob}: {value:.2} dB vs {expected:.2} dB"
            );
        }
        // The knob mutes at 1; the extended synth-rack floor is -120 dB.
        assert!((preset_compressor_threshold(1.0) + 120.0).abs() < 1e-9);
        // Older reserialized trees may already carry a dB value.
        assert_eq!(preset_compressor_threshold(-24.0), -24.0);
    }

    #[test]
    fn imported_compressor_makeup_is_a_linear_amplitude() {
        assert!((preset_compressor_makeup(1.0)).abs() < 1e-9);
        assert!((preset_compressor_makeup(2.0) - 6.0206).abs() < 0.01);
        assert!((preset_compressor_makeup(3.7475763) - 11.48).abs() < 0.02);
        assert_eq!(preset_compressor_makeup(0.0), 0.0);
    }

    #[test]
    fn imported_level_out_follows_the_preset_square_law() {
        assert!((preset_level_out(None) - 1.0).abs() < 1e-9);
        assert!((preset_level_out(Some(0.5)) - 1.0).abs() < 1e-9);
        assert!((preset_level_out(Some(0.25)) - 0.25).abs() < 1e-9);
        assert!((preset_level_out(Some(1.0)) - 4.0).abs() < 1e-9);
        assert!((preset_level_out(Some(0.0))).abs() < 1e-9);

        let data = serde_json::json!({
            "FXRack0": {
                "FX": [
                    {
                        "type": 0,
                        "FXDistortion": {
                            "plainParams": { "kParamDrive": 20.0, "kParamLevelOut": 1.0 }
                        }
                    },
                    {
                        "type": 6,
                        "FXEQ": { "plainParams": { "kParamLevelOut": 0.5 } }
                    }
                ]
            }
        });
        let patch = synthetic_preset(data).to_synth_patch(None);
        assert!((patch.fx[0].param("level_out").unwrap() - 4.0).abs() < 1e-9);
        assert!((patch.fx[1].param("level_out").unwrap() - 1.0).abs() < 1e-9);
    }

    #[test]
    fn imported_compressor_makeup_passes_through() {
        let data = serde_json::json!({
            "FXRack0": {
                "FX": [{
                    "type": 5,
                    "FXComp": { "plainParams": { "kParamMakeup": 4.0 } }
                }]
            }
        });
        let patch = synthetic_preset(data).to_synth_patch(None);
        let expected = 20.0 * 4.0_f64.log10();
        assert!((patch.fx[0].param("makeup").unwrap() - expected).abs() < 1e-9);
    }

    #[test]
    fn imported_chorus_reads_preset_parameters() {
        let data = serde_json::json!({
            "FXRack0": {
                "FX": [{
                    "type": 2,
                    "FXChorus": {
                        "plainParams": {
                            "kParamRate": 0.5,
                            "kParamDepth": 50.0,
                            "kParamFeedback": 20.0,
                            "kParamWet": 40.0
                        }
                    }
                }]
            }
        });
        let patch = synthetic_preset(data).to_synth_patch(None);
        let chorus = &patch.fx[0];
        assert!((chorus.param("rate").unwrap() - 0.5).abs() < 1e-9);
        assert!((chorus.param("depth").unwrap() - 0.5).abs() < 1e-9);
        assert!((chorus.param("feedback").unwrap() - 0.2).abs() < 1e-9);
        assert!((chorus.param("mix").unwrap() - 0.4).abs() < 1e-9);
    }

    #[test]
    fn note_ratio_import_preserves_hz_route_and_reports_unsupported_pitch_controls() {
        use oc_dsl::ast::ParamValue;
        let data = json!({
            "Oscillator0": {"WTOsc0": {"plainParams": {}}, "plainParams": {
                "kParamPitchMode": "Ratio", "kParamPitchRatio": 4.0, "kParamPitchSource": 4,
                "kParamHzOffset": 10.0
            }},
            "Oscillator1": {"WTOsc1": {"plainParams": {}}, "plainParams": {
                "kParamEnable": 1, "kParamPitchMode": "Ratio", "kParamPitchSource": 2
            }},
            "ModSlot0": {
                "source": [25, 0], "destModuleID": 0, "destModuleTypeString": "Oscillator",
                "destModuleParamName": "kParamHzOffset",
                "plainParams": {"kParamAmount": 9.0, "kParamBipolar": 1}
            },
            "ModSlot1": {
                "source": [25, 0], "destModuleID": 0, "destModuleTypeString": "Oscillator",
                "destModuleParamName": "kParamPitchRatio", "plainParams": {"kParamAmount": 50.0}
            }
        });
        let mut diagnostics = ImportDiagnostics::default();
        let patch = synthetic_preset(data.clone()).to_synth_patch_diagnosed(None, &mut diagnostics);
        assert_eq!(
            patch.note_ratio_pitch,
            [NoteRatioPitch::new(4.0, 10.0), None, None]
        );
        assert_eq!(patch.mod_routes.len(), 1);
        assert_eq!(
            patch.mod_routes[0].destination,
            ModDestination::OscillatorHzOffset(0)
        );
        assert_eq!(patch.mod_routes[0].amount, 0.09);
        assert!(patch.mod_routes[0].bipolar);
        for class in [
            "oscillator-pitch-ratio:source",
            "mod-dest:Oscillator.kParamPitchRatio",
        ] {
            assert!(
                diagnostics
                    .warnings()
                    .iter()
                    .any(|warning| warning.class == class)
            );
        }
        let restored: SynthPatch =
            serde_json::from_value(serde_json::to_value(&patch).unwrap()).unwrap();
        assert_eq!(restored.note_ratio_pitch, patch.note_ratio_pitch);
        assert_eq!(
            restored.mod_routes[0].destination,
            patch.mod_routes[0].destination
        );

        let source = synthetic_preset(data.clone());
        let root =
            oc_test_support::temp_dir("opencompose-synth-import", "source-backed-note-ratio");
        let file = "fixture.SerumPreset";
        std::fs::write(root.join(file), source.to_vst3_state().unwrap()).unwrap();
        let mut edited = patch.clone();
        edited.mod_routes[0].amount = 0.0;
        assert!(
            edited
                .to_ocp_params()
                .unwrap_err()
                .contains("note-source ratio")
        );
        let mut project = edited.to_project_params().unwrap();
        assert!(!project.iter().any(|(key, _)| key == "mod.1.destination"));
        project.push(("serum_file".into(), ParamValue::String(file.into())));
        let reopened = crate::load_project_patch(&project, Some(&root)).unwrap();
        assert_eq!(reopened.note_ratio_pitch, patch.note_ratio_pitch);
        assert_eq!(
            reopened.mod_routes[0].destination,
            patch.mod_routes[0].destination
        );
        assert_eq!(reopened.mod_routes[0].amount, 0.0);

        let mut without_source = data.clone();
        without_source["Oscillator0"]["plainParams"]
            .as_object_mut()
            .unwrap()
            .remove("kParamPitchSource");
        let default_source = synthetic_preset(without_source).to_synth_patch(None);
        assert_eq!(default_source.note_ratio_pitch, patch.note_ratio_pitch);

        for (field, value) in [
            ("kParamPitchRatio", Value::Null),
            ("kParamPitchRatio", json!(65.0)),
            ("kParamHzOffset", json!(1000.5)),
        ] {
            let mut invalid = data.clone();
            invalid["Oscillator0"]["plainParams"][field] = value;
            let mut diagnostics = ImportDiagnostics::default();
            let patch = synthetic_preset(invalid).to_synth_patch_diagnosed(None, &mut diagnostics);
            assert_eq!(patch.note_ratio_pitch[0], None);
            assert!(
                !patch
                    .mod_routes
                    .iter()
                    .any(|route| { route.destination == ModDestination::OscillatorHzOffset(0) })
            );
            assert!(
                diagnostics
                    .warnings()
                    .iter()
                    .any(|warning| { warning.class == "oscillator-pitch-ratio:range" })
            );
        }
    }

    #[test]
    fn reverb_size_import_preserves_static_size_and_live_modulation() {
        let data = json!({
            "FXRack0": {"FX": [
                {"type": 5, "FXReverb": {"plainParams": {"kParamSize": 25.0, "kParamWet": 80.0}}}
            ]},
            "ModSlot0": {
                "source": [25, 0], "destModuleTypeString": "FXReverb", "destModuleID": 0,
                "destModuleParamName": "kParamSize", "plainParams": {"kParamAmount": 50.0}
            }
        });
        let mut diagnostics = ImportDiagnostics::default();
        let patch = synthetic_preset(data).to_synth_patch_diagnosed(None, &mut diagnostics);
        assert_eq!(patch.fx[0].param("size"), Some(0.25));
        assert_eq!(patch.fx[0].param("mix"), Some(0.8));
        assert_eq!(patch.fx_mod_routes.len(), 1);
        let route = patch.fx_mod_routes[0];
        assert_eq!(route.parameter, FxParam::ReverbSize);
        assert_eq!(route.source, ModSource::Macro1);
        assert_eq!(route.amount, 0.5);
        assert!(
            !diagnostics
                .warnings()
                .iter()
                .any(|warning| warning.class == "fx-route:FXReverb.kParamSize")
        );
    }

    #[test]
    fn hyperd_and_conv_import_as_the_real_engine_types() {
        let data = serde_json::json!({
            "FXRack0": {
                "FX": [
                    { "type": 11, "FXConv": { "plainParams": { "kParamWet": 100.0 } } },
                    { "type": 9, "FXHyperD": { "plainParams": { "kParamWet": 50.0 } } }
                ]
            }
        });
        let patch = synthetic_preset(data).to_synth_patch(None);
        assert_eq!(patch.fx.len(), 2);
        assert_eq!(patch.fx[0].fx_type, SynthFxType::Conv);
        assert_eq!(patch.fx[1].fx_type, SynthFxType::HyperD);
        assert!((patch.fx[0].param("mix").unwrap() - 1.0).abs() < 1e-9);
        assert!((patch.fx[1].param("mix").unwrap() - 0.5).abs() < 1e-9);
    }

    #[test]
    fn utils_and_bode_params_follow_the_preset_encoding() {
        let data = serde_json::json!({
            "FXRack0": {
                "FX": [
                    { "type": 12, "FXUtils": { "plainParams": {
                        "kParamHPF": 400.0, "kParamLPF": 500.0, "kParamLFMono": 1.0,
                        "kParamLFXover": 150.0, "kParamWidth": 200.0,
                        "kParamBalance": -50.0, "kParamPolarityL": 1.0,
                        "kParamPolarityR": 0.0, "kParamWet": 50.0
                    }}},
                    { "type": 8, "FXBode": { "plainParams": {
                        "kParamShift": 50.0, "kParamRange": 1000.0,
                        "kParamFeedback": 50.0, "kParamDelayTime": 0.1,
                        "kParamOutputMix": -100.0, "kParamOutputWidth": 25.0,
                        "kParamMonoInput": 1.0, "kParamWet": 100.0
                    }}}
                ]
            }
        });
        let patch = synthetic_preset(data).to_synth_patch(None);
        assert_eq!(patch.fx.len(), 2);
        let utils = &patch.fx[0];
        assert_eq!(utils.fx_type, SynthFxType::Utils);
        assert_eq!(utils.param("hpf"), Some(400.0));
        assert_eq!(utils.param("lpf"), Some(500.0));
        assert_eq!(utils.param("lf_mono"), Some(1.0));
        assert_eq!(utils.param("lf_xover"), Some(150.0));
        assert_eq!(utils.param("width"), Some(200.0));
        assert_eq!(utils.param("balance"), Some(-50.0));
        assert_eq!(utils.param("polarity_l"), Some(1.0));
        assert_eq!(utils.param("polarity_r"), Some(0.0));
        assert_eq!(utils.param("mix"), Some(0.5));
        // Omitted LevelOut keeps the unity 4 * 0.5^2 default.
        assert_eq!(utils.param("level_out"), Some(1.0));

        let bode = &patch.fx[1];
        assert_eq!(bode.fx_type, SynthFxType::Bode);
        assert_eq!(bode.param("shift"), Some(50.0));
        assert_eq!(bode.param("range"), Some(1000.0));
        assert_eq!(bode.param("feedback"), Some(0.5));
        assert_eq!(bode.param("delay"), Some(0.1));
        assert_eq!(bode.param("output_mix"), Some(-100.0));
        assert_eq!(bode.param("output_width"), Some(25.0));
        assert_eq!(bode.param("mono_input"), Some(1.0));
    }

    #[test]
    fn splitter_counts_are_rewritten_for_skipped_children() {
        let data = serde_json::json!({
            "FXRack0": {
                "FX": [
                    { "type": 13, "FXSplit": { "plainParams": {
                        "kParamFreq": 400.0, "kParamModuleCount1": 1.0,
                        "kParamModuleCount2": 1.0
                    }}},
                    // Unknown classes are skipped, so branch 1 must consume nothing.
                    { "type": 99, "FXFuture": { "plainParams": { "kParamWet": 100.0 } } },
                    { "type": 0, "FXDistortion": { "plainParams": { "kParamDrive": 50.0 } } },
                    { "type": 7, "FXEQ": { "plainParams": { "kParamFreq1": 400.0 } } }
                ]
            }
        });
        let patch = synthetic_preset(data).to_synth_patch(None);
        assert_eq!(patch.fx.len(), 3);
        assert_eq!(patch.fx[0].fx_type, SynthFxType::Split);
        assert_eq!(patch.fx[0].param("count1"), Some(0.0));
        assert_eq!(patch.fx[0].param("count2"), Some(1.0));
        assert_eq!(patch.fx[1].fx_type, SynthFxType::Distortion);
        assert_eq!(patch.fx[2].fx_type, SynthFxType::Eq3);
    }

    #[test]
    fn split3_and_split_ms_import_their_branch_counts() {
        let data = serde_json::json!({
            "FXRack0": {
                "FX": [
                    { "type": 14, "FXSplit3": { "plainParams": {
                        "kParamFreq": 200.0, "kParamFreq2": 2_000.0,
                        "kParamModuleCount1": 1.0, "kParamModuleCount2": 0.0,
                        "kParamModuleCount3": 2.0
                    }}},
                    { "type": 0, "FXDistortion": { "plainParams": {} } },
                    { "type": 7, "FXEQ": { "plainParams": {} } },
                    { "type": 5, "FXComp": { "plainParams": {} } },
                    { "type": 15, "FXSplitMS": { "plainParams": {
                        "kParamModuleCount1": 1.0, "kParamModuleCount2": 1.0
                    }}},
                    { "type": 1, "FXFilter": { "plainParams": { "kParamFreq": 0.5 } } },
                    { "type": 1, "FXFilter": { "plainParams": { "kParamFreq": 0.5 } } }
                ]
            }
        });
        let patch = synthetic_preset(data).to_synth_patch(None);
        assert_eq!(patch.fx.len(), 7);
        assert_eq!(patch.fx[0].fx_type, SynthFxType::Split3);
        assert_eq!(patch.fx[0].param("count1"), Some(1.0));
        assert_eq!(patch.fx[0].param("count2"), Some(0.0));
        assert_eq!(patch.fx[0].param("count3"), Some(2.0));
        assert_eq!(patch.fx[4].fx_type, SynthFxType::SplitMs);
        assert_eq!(patch.fx[4].param("count1"), Some(1.0));
        assert_eq!(patch.fx[4].param("count2"), Some(1.0));
        assert_eq!(patch.fx[5].fx_type, SynthFxType::Filter);
        assert_eq!(patch.fx[6].fx_type, SynthFxType::Filter);
    }

    #[test]
    fn nested_split_child_chain_is_imported_in_place() {
        let data = serde_json::json!({
            "FXRack0": {
                "FX": [
                    // Branch 1 of the outer split is the nested split plus its
                    // own child; branch 2 is a single module.
                    { "type": 13, "FXSplit": { "plainParams": {
                        "kParamFreq": 800.0,
                        "kParamModuleCount1": 2.0, "kParamModuleCount2": 1.0
                    }}},
                    { "type": 15, "FXSplitMS": { "plainParams": {
                        "kParamModuleCount1": 1.0, "kParamModuleCount2": 0.0
                    }}},
                    { "type": 4, "FXDelay": { "plainParams": { "kParamTimeL": 0.2 } } },
                    { "type": 3, "FXChorus": { "plainParams": {} } },
                    { "type": 6, "FXReverb": { "plainParams": {} } }
                ]
            }
        });
        let patch = synthetic_preset(data).to_synth_patch(None);
        assert_eq!(patch.fx.len(), 5);
        assert_eq!(patch.fx[0].fx_type, SynthFxType::Split);
        assert_eq!(patch.fx[0].param("count1"), Some(2.0));
        assert_eq!(patch.fx[0].param("count2"), Some(1.0));
        assert_eq!(patch.fx[1].fx_type, SynthFxType::SplitMs);
        assert_eq!(patch.fx[1].param("count1"), Some(1.0));
        assert_eq!(patch.fx[1].param("count2"), Some(0.0));
        assert_eq!(patch.fx[2].fx_type, SynthFxType::Delay);
        assert_eq!(patch.fx[3].fx_type, SynthFxType::Chorus);
        assert_eq!(patch.fx[4].fx_type, SynthFxType::Reverb);
    }

    #[test]
    fn source_backed_send_routes_admit_buses_with_zero_saved_levels() {
        let preset = synthetic_preset(json!({
            "RoutingSlot0": {"plainParams": {"kParamRoutingDest": "kRoutingDestNone"}},
            "RoutingSlot5": {"plainParams": {"kParamRoutingDest": "kRoutingDestNone"}},
            "FXRack1": {"FX": [{"type": 12, "FXUtils": {"plainParams": "default"}}]},
            "FXRack2": {"FX": [{"type": 12, "FXUtils": {"plainParams": "default"}}]},
            "ModSlot0": {
                "source": [25, 0],
                "destModuleTypeString": "RoutingSlot",
                "destModuleID": 0,
                "destModuleParamName": "kParamFXBus1Level",
                "plainParams": {"kParamAmount": 100.0}
            },
            "ModSlot1": {
                "source": [26, 0],
                "destModuleTypeString": "RoutingSlot",
                "destModuleID": 5,
                "destModuleParamName": "kParamFXBus2Level",
                "plainParams": {"kParamAmount": 100.0}
            },
            "ModSlot2": {
                "source": [25, 0],
                "destModuleTypeString": "Oscillator",
                "destModuleID": 0,
                "destModuleParamName": "kParamVolume",
                "plainParams": {"kParamAmount": 40.0}
            },
            "ModSlot3": {
                "source": [25, 0],
                "destModuleTypeString": "RoutingSlot",
                "destModuleID": 7,
                "destModuleParamName": "kParamFXBus1Level",
                "plainParams": {"kParamAmount": 100.0}
            }
        }));
        let patch = preset.to_synth_patch(None);
        assert_eq!(patch.mod_routes.len(), 3);
        assert_eq!(
            patch.mod_routes[0].destination,
            ModDestination::VoiceSend(VoiceSendTarget::from_indices(0, 0).unwrap())
        );
        assert_eq!(
            patch.mod_routes[1].destination,
            ModDestination::VoiceSend(VoiceSendTarget::from_indices(5, 1).unwrap())
        );
        let routing = patch.voice_fx_routing.unwrap();
        assert_eq!(routing.sources[0].sends, [0.0; 2]);
        assert_eq!(routing.filters[0].sends, [0.0; 2]);
        assert_eq!(patch.fx[0].param("count2"), Some(1.0));
        assert_eq!(patch.fx[0].param("count3"), Some(1.0));
        assert_eq!(patch.fx[0].param("gain2"), Some(1.0));
        assert_eq!(patch.fx[0].param("gain3"), Some(1.0));

        let root =
            oc_test_support::temp_dir("opencompose-synth-import", "source-backed-send-routes");
        let file = "fixture.SerumPreset";
        std::fs::write(root.join(file), preset.to_vst3_state().unwrap()).unwrap();
        let mut edited = patch.clone();
        edited.mod_routes[0].amount = 0.0;
        edited.mod_routes[2].amount = 0.25;
        let mut params = edited.to_project_params().unwrap();
        assert!(!params.iter().any(|(key, _)| key == "mod.1.destination"));
        assert!(!params.iter().any(|(key, _)| key == "mod.2.destination"));
        assert!(params.iter().any(|(key, _)| key == "mod.3.destination"));
        params.push((
            "serum_file".into(),
            oc_dsl::ast::ParamValue::String(file.into()),
        ));
        let restored = crate::load_project_patch(&params, Some(&root)).unwrap();
        for (actual, expected) in restored.mod_routes.iter().zip(&edited.mod_routes) {
            assert_eq!(actual.destination, expected.destination);
            assert_eq!(actual.amount, expected.amount);
        }
        assert_eq!(
            restored.mod_routes[2].destination,
            ModDestination::OscillatorALevel
        );
        let native: SynthPatch =
            serde_json::from_value(serde_json::to_value(&patch).unwrap()).unwrap();
        assert_eq!(
            native.mod_routes[1].destination,
            patch.mod_routes[1].destination
        );
    }

    #[test]
    fn exclusive_filter_send_keeps_its_output_route_separate_from_the_returns() {
        let data = serde_json::json!({
            "Global0": {"plainParams":{"kParamFXBus1Vol":0.25}},
            "RoutingSlot0": {"plainParams":"default"},
            "RoutingSlot5": {"plainParams":{"kParamRoutingDest":"kRoutingDestNone","kParamFXBus1Level":50.0}}
        });
        let patch = synthetic_preset(data).to_synth_patch(None);
        let parallel = &patch.fx[0];
        assert_eq!(parallel.param("gain1"), Some(1.0));
        assert_eq!(parallel.param("gain2"), Some(1.0));
        assert_eq!(parallel.param("return2"), Some(0.5));
        let route = patch.voice_fx_routing.unwrap().filters[0];
        assert_eq!(route.output, VoiceOutput::Silent);
        assert_eq!(route.sends, [0.125, 0.0]);
    }

    #[test]
    fn sent_bus_racks_become_parallel_branches() {
        let data = serde_json::json!({
            "FXRack0": {
                "FX": [
                    { "type": 0, "FXDistortion": { "plainParams": {} } }
                ]
            },
            "FXRack1": {
                "FX": [
                    { "type": 4, "FXDelay": { "plainParams": { "kParamTimeL": 0.2 } } }
                ]
            },
            "FXRack2": {
                "FX": [
                    { "type": 12, "FXUtils": { "plainParams": { "kParamHPF": 200.0 } } }
                ]
            },
            "RoutingSlot0": { "plainParams": { "kParamFXBus1Level": 100.0 } },
            "RoutingSlot3": { "plainParams": { "kParamFXBus2Level": 50.0 } }
        });
        let patch = synthetic_preset(data).to_synth_patch(None);
        assert_eq!(patch.fx.len(), 4);
        let parallel = &patch.fx[0];
        assert_eq!(parallel.fx_type, SynthFxType::ParallelRack);
        assert_eq!(parallel.param("count1"), Some(0.0));
        assert_eq!(parallel.param("count2"), Some(1.0));
        assert_eq!(parallel.param("count3"), Some(1.0));
        assert_eq!(parallel.param("gain1"), Some(1.0));
        assert_eq!(parallel.param("gain2"), Some(1.0));
        assert_eq!(parallel.param("gain3"), Some(1.0));
        let routing = patch.voice_fx_routing.unwrap();
        assert_eq!(routing.sources[0].sends, [1.0, 0.0]);
        assert_eq!(routing.sources[3].sends, [0.0, 0.125]);
        assert_eq!(patch.fx[1].fx_type, SynthFxType::Delay);
        assert_eq!(patch.fx[2].fx_type, SynthFxType::Utils);
        assert_eq!(patch.fx[3].fx_type, SynthFxType::Distortion);
    }

    #[test]
    fn split_inside_a_bus_rack_keeps_its_branch_counts() {
        let data = serde_json::json!({
            "FXRack0": {
                "FX": [{ "type": 0, "FXDistortion": { "plainParams": {} } }]
            },
            "FXRack1": {
                "FX": [
                    { "type": 13, "FXSplit": { "plainParams": {
                        "kParamFreq": 600.0,
                        "kParamModuleCount1": 0.0, "kParamModuleCount2": 1.0
                    }}},
                    { "type": 9, "FXFilter": { "plainParams": { "kParamFreq": 0.5 } } }
                ]
            },
            "RoutingSlot2": { "plainParams": { "kParamFXBus1Level": 100.0 } }
        });
        let patch = synthetic_preset(data).to_synth_patch(None);
        assert_eq!(patch.fx.len(), 4);
        assert_eq!(patch.fx[0].fx_type, SynthFxType::ParallelRack);
        assert_eq!(patch.fx[0].param("count2"), Some(2.0));
        assert_eq!(patch.fx[1].fx_type, SynthFxType::Split);
        assert_eq!(patch.fx[1].param("count1"), Some(0.0));
        assert_eq!(patch.fx[1].param("count2"), Some(1.0));
        assert_eq!(patch.fx[2].fx_type, SynthFxType::Filter);
        assert_eq!(patch.fx[3].fx_type, SynthFxType::Distortion);
    }

    #[test]
    fn bus_racks_without_a_send_do_not_enter_the_chain() {
        let data = serde_json::json!({
            "FXRack0": {
                "FX": [{ "type": 0, "FXDistortion": { "plainParams": {} } }]
            },
            "FXRack1": {
                "FX": [{ "type": 4, "FXDelay": { "plainParams": {} } }]
            },
            "RoutingSlot0": { "plainParams": { "kParamRoutingDest": "kRoutingDestMaster" } }
        });
        let patch = synthetic_preset(data).to_synth_patch(None);
        assert_eq!(patch.fx.len(), 1);
        assert_eq!(patch.fx[0].fx_type, SynthFxType::Distortion);
    }

    #[test]
    fn sent_bus_bypasses_unknown_effects_but_keeps_its_return() {
        let data = serde_json::json!({
            "FXRack0": {
                "FX": [{ "type": 0, "FXDistortion": { "plainParams": {} } }]
            },
            "FXRack1": {
                "FX": [{ "type": 99, "FXFuture": { "plainParams": { "kParamWet": 100.0 } } }]
            },
            "RoutingSlot0": { "plainParams": { "kParamFXBus1Level": 100.0 } }
        });
        let mut diagnostics = ImportDiagnostics::default();
        let patch = synthetic_preset(data).to_synth_patch_diagnosed(None, &mut diagnostics);
        assert_eq!(patch.fx.len(), 2);
        assert_eq!(patch.fx[0].fx_type, SynthFxType::ParallelRack);
        assert_eq!(patch.fx[0].param("count2"), Some(0.0));
        assert_eq!(patch.fx[0].param("gain2"), Some(1.0));
        assert_eq!(patch.fx[1].fx_type, SynthFxType::Distortion);
        assert!(
            diagnostics
                .warnings()
                .iter()
                .any(|d| d.context.scope == ImportScope::Effect
                    && d.context.kind == ImportWarningKind::Unsupported)
        );
    }

    #[test]
    #[ignore = "requires an installed preset library (OCP_PRESET_LIBRARY)"]
    fn factory_pluck_imports_its_sent_bus_rack() {
        let Some(root) = std::env::var_os("OCP_PRESET_LIBRARY").map(PathBuf::from) else {
            eprintln!("set OCP_PRESET_LIBRARY to the preset library root; skipping");
            return;
        };
        let path = root.join("Factory/Pluck/PL - Sublime Spark.SerumPreset");
        if !path.is_file() {
            eprintln!("{} is missing; skipping", path.display());
            return;
        }
        let patch = ForeignPreset::load(&path)
            .expect("PL - Sublime Spark must load")
            .to_synth_patch(None);
        let parallel = &patch.fx[0];
        assert_eq!(parallel.fx_type, SynthFxType::ParallelRack);
        assert_eq!(parallel.param("count2"), Some(2.0));
        assert_eq!(parallel.param("count3"), Some(0.0));
        assert_eq!(parallel.param("gain2"), Some(1.0));
        // The Delay lives only on bus 1; the silent bus 2 chain is omitted.
        assert_eq!(
            patch
                .fx
                .iter()
                .filter(|fx| fx.fx_type == SynthFxType::Delay)
                .count(),
            1
        );
    }

    #[test]
    fn imported_eq_band_types_and_resonance_follow_the_preset_encoding() {
        let data = serde_json::json!({
            "FXRack0": {
                "FX": [{
                    "FXEQ": {
                        "plainParams": {
                            "kParamFreq1": 291.48,
                            "kParamFreq2": 5486.7,
                            "kParamGain1": -5.26,
                            "kParamGain2": 5.05,
                            "kParamType1": 1.0,
                            "kParamType2": 2.0,
                            "kParamReso1": 39.82,
                            "kParamReso2": 28.86
                        }
                    }
                }]
            }
        });
        let eq = &synthetic_preset(data).to_synth_patch(None).fx[0];
        assert_eq!(eq.param("type1"), Some(1.0));
        assert_eq!(eq.param("type2"), Some(2.0));
        assert!((eq.param("reso1").unwrap() - 39.82).abs() < 1e-9);
        assert!((eq.param("reso2").unwrap() - 28.86).abs() < 1e-9);
    }

    #[test]
    fn fx_notch_keeps_its_response_instead_of_falling_back_to_lowpass() {
        for (id, expected) in [("N12", 3.0), ("N24", 3.0), ("BandReject", 13.0)] {
            let patch = synthetic_preset(json!({
                "FXRack0":{"FX":[{"type":8,"FXFilter":{"plainParams":{"kParamType":id}}}]}
            }))
            .to_synth_patch(None);
            assert_eq!(patch.fx[0].param("mode"), Some(expected), "{id}");
        }
    }

    #[test]
    fn source_backed_rack_filter_keeps_its_full_cutoff_sweep() {
        let preset = synthetic_preset(json!({
            "FXRack0": {"FX": [{"type": 8, "FXFilter": {"plainParams": {
                "kParamType": "L12",
                "kParamFreq": 0.2
            }}}]},
            "ModSlot0": {
                "source": [25, 0], "destModuleTypeString": "FXFilter",
                "destModuleID": 0, "destModuleParamName": "kParamFreq",
                "plainParams": {"kParamAmount": 50.0}
            }
        }));
        let root = oc_test_support::temp_dir("opencompose-synth-import", "source-backed-fx-cutoff");
        let file = "fixture.SerumPreset";
        std::fs::write(root.join(file), preset.to_vst3_state().unwrap()).unwrap();
        let patch = preset.to_synth_patch(Some(&root));
        assert_eq!(patch.fx[0].filter_cutoff, RackFilterCutoff::FullRange);
        let mut project = patch.to_project_params().unwrap();
        project.push((
            "serum_file".into(),
            oc_dsl::ast::ParamValue::String(file.into()),
        ));
        let restored = crate::load_project_patch(&project, Some(&root)).unwrap();
        assert_eq!(restored.fx[0].filter_cutoff, RackFilterCutoff::FullRange);
        assert_eq!(restored.fx[0].param("cutoff"), patch.fx[0].param("cutoff"));
        let native: SynthPatch =
            serde_json::from_value(serde_json::to_value(&patch).unwrap()).unwrap();
        assert_eq!(native.fx[0].filter_cutoff, RackFilterCutoff::FullRange);
    }

    #[test]
    fn all_pass_voice_filters_keep_their_model_through_project_params() {
        let filter = json!({ "plainParams": {
            "kParamEnable": 1.0, "kParamType": "Allpasses", "kParamReso": 50.0
        }});
        let preset = synthetic_preset(json!({
            "VoiceFilter0": filter,
            "VoiceFilter1": filter
        }));
        let mut diagnostics = ImportDiagnostics::default();
        let patch = preset.to_synth_patch_diagnosed(None, &mut diagnostics);
        let params = patch.to_project_params().unwrap();
        let restored = crate::load_project_patch(&params, None).unwrap();
        assert_eq!(restored.filter_model, FilterModel::AllPass);
        assert_eq!(restored.filter2_model, FilterModel::AllPass);
        assert!(diagnostics.warnings().iter().any(|warning| {
            warning.class == "voice-filter-model:Allpasses"
                && warning.context.kind == ImportWarningKind::Approximation
                && warning.message.contains("resonant TPT all-pass cascade")
        }));
    }

    #[test]
    fn peak_voice_filters_retain_response_and_model_through_project_params() {
        let preset = synthetic_preset(json!({
            "VoiceFilter0": { "plainParams": {
                "kParamEnable": 1.0, "kParamType": "P12", "kParamVar": 25.0
            }},
            "VoiceFilter1": { "plainParams": {
                "kParamEnable": 1.0, "kParamType": "P24", "kParamVar": 50.0
            }}
        }));
        let mut diagnostics = ImportDiagnostics::default();
        let patch = preset.to_synth_patch_diagnosed(None, &mut diagnostics);
        let params = patch.to_project_params().unwrap();
        let mut restored = crate::load_project_patch(&params, None).unwrap();
        assert_eq!(restored.filter_mode, FilterMode::Peak);
        assert_eq!(restored.filter2_mode, FilterMode::Peak);
        assert_eq!(restored.filter_model, FilterModel::Svf);
        assert_eq!(restored.filter2_model, FilterModel::Svf4);
        for key in ["filter.mode", "filter2.mode"] {
            restored.set_param(key, 0.0);
            restored.set_normalized_param(key, 1.0);
        }
        assert_eq!(restored.filter_mode, FilterMode::BandReject);
        assert_eq!(restored.filter2_mode, FilterMode::BandReject);
        for id in ["P12", "P24"] {
            assert!(diagnostics.warnings().iter().any(|warning| {
                warning.class == format!("voice-filter-model:{id}")
                    && warning.message.contains("variation control is unavailable")
            }));
        }
    }

    #[test]
    fn source_backed_eq_uses_the_full_sweep_for_frequency_and_gain_destinations() {
        for (key, parameter) in [
            ("kParamFreq1", FxParam::Freq1),
            ("kParamFreq2", FxParam::Freq2),
            ("kParamGain1", FxParam::Gain1),
            ("kParamGain2", FxParam::Gain2),
        ] {
            let patch = synthetic_preset(json!({
                "FXRack0": {"FX": [{"FXEQ": {"plainParams": {
                    "kParamFreq1": 120.0, "kParamFreq2": 600.0
                }}}]},
                "ModSlot0": {
                    "source": [25, 0], "destModuleTypeString": "FXEQ",
                    "destModuleID": 0, "destModuleParamName": key,
                    "plainParams": {"kParamAmount": 25.0}
                }
            }))
            .to_synth_patch(None);
            let restored: SynthPatch =
                serde_json::from_value(serde_json::to_value(&patch).unwrap()).unwrap();
            assert_eq!(restored.fx[0].filter_cutoff, RackFilterCutoff::FullRange);
            assert_eq!(restored.fx_mod_routes[0].parameter, parameter);
            assert_eq!(restored.fx_mod_routes[0].amount, 0.25);
        }
    }

    #[test]
    fn imported_gain_routes_center_bipolar_inputs_without_doubling_the_sweep() {
        let render = |data| {
            let patch = synthetic_preset(data).to_synth_patch(None);
            let mut synth = oc_synth_core::synth::OpenSynth::new(patch);
            synth.note_on(0, 77, 96);
            (0..4_800)
                .map(|_| synth.next_stereo(48_000))
                .collect::<Vec<_>>()
        };
        for (effect, parameter, settings) in [
            (
                "FXEQ",
                "kParamGain2",
                json!({"kParamType2": 1.0, "kParamFreq2": 698.46}),
            ),
            (
                "FXComp",
                "kParamGain1",
                json!({"kParamMultiband": 1.0, "kParamRatio": 1.0}),
            ),
        ] {
            for (source, bipolar, curved, gain) in [
                (0.0, true, false, -6.0),
                (50.0, true, false, 0.0),
                (100.0, true, false, 6.0),
                (100.0, false, false, 12.0),
                (25.0, true, true, 3.0),
                (75.0, true, true, -3.0),
            ] {
                let mut data = json!({
                    "Macro0": {"plainParams": {"kParamValue": source}},
                    "ModSlot0": {
                        "source": [25, 0], "destModuleTypeString": effect,
                        "destModuleID": 0, "destModuleParamName": parameter,
                        "plainParams": {
                            "kParamAmount": 25.0,
                            "kParamBipolar": if bipolar { 1.0 } else { 0.0 }
                        }
                    }
                });
                if curved {
                    data["ModSlot0"]["plainParams"]["kParamMainCurveData"] = json!(1.0);
                    data["ModSlot0"]["flex"] = json!([{
                        "numPoints": 1, "xVals": [0.0, 1.0], "yVals": [0.0, 1.0]
                    }]);
                }
                data["FXRack0"] = json!({"FX": [{(effect): {"plainParams": settings.clone()}}]});
                let routed = render(data.clone());
                data.as_object_mut().unwrap().remove("ModSlot0");
                data["FXRack0"]["FX"][0][effect]["plainParams"][parameter] = json!(gain);
                let authored = render(data);
                assert!(authored.iter().any(|[left, _]| left.abs() > 0.01));
                assert_eq!(routed, authored, "{effect}, source {source}, gain {gain}");
            }
        }
    }

    #[test]
    fn peak_filter_classes_keep_their_outer_passbands_in_the_rack() {
        for id in ["P12", "P24"] {
            let patch = synthetic_preset(json!({
                "FXRack0": {"FX": [{"type": 8, "FXFilter": {"plainParams": {
                    "kParamType": id,
                    "kParamReso": 40.0,
                    "kParamVar": 25.0
                }}}]}
            }))
            .to_synth_patch(None);
            let filter = &patch.fx[0];
            assert_eq!(filter.param("mode"), Some(4.0));
            assert_eq!(filter.param("resonance"), Some(0.4));
            assert_eq!(filter.param("variation"), Some(0.25));
        }
    }

    #[test]
    fn fx_filter_heq_is_not_imported_as_highpass() {
        let data = serde_json::json!({
            "FXRack0": {
                "FX": [{
                    "type": 8,
                    "FXFilter": {
                        "plainParams": {
                            "kParamType": "HEQ12",
                            "kParamFreq": 0.7853618860244751
                        }
                    }
                }]
            }
        });
        let patch = synthetic_preset(data).to_synth_patch(None);
        assert_eq!(patch.fx[0].fx_type, SynthFxType::Filter);
        // 0 = lowpass fallback (the engine has no shelf response). The old
        // leading-H rule selected 1 = highpass and removed the low end.
        assert_eq!(patch.fx[0].param("mode"), Some(0.0));
    }

    #[test]
    fn comb_filter_models_import_their_variation_routes() {
        let preset = synthetic_preset(json!({
            "VoiceFilter0": { "plainParams": {
                "kParamEnable": 1.0, "kParamType": "CombHL6P", "kParamVar": 37.0
            } },
            "VoiceFilter1": { "plainParams": {
                "kParamEnable": 1.0, "kParamType": "CombHL6N", "kParamVar": 71.0
            } },
            "ModSlot0": {
                "source": [25, 0],
                "destModuleTypeString": "VoiceFilter",
                "destModuleID": 0,
                "destModuleParamName": "kParamVar",
                "plainParams": { "kParamAmount": 50.0 }
            },
            "ModSlot1": {
                "source": [26, 0],
                "destModuleTypeString": "VoiceFilter",
                "destModuleID": 1,
                "destModuleParamName": "kParamVar",
                "plainParams": { "kParamAmount": -20.0 }
            }
        }));
        let patch = preset.to_synth_patch(None);
        assert_eq!(patch.filter_model, FilterModel::DampedCombPositive);
        assert_eq!(patch.filter2_model, FilterModel::DampedCombNegative);
        assert_eq!(patch.filter_variation, 0.37);
        assert_eq!(patch.filter2_variation, 0.71);
        assert_eq!(patch.mod_routes.len(), 2);
        assert_eq!(
            patch.mod_routes[0].destination,
            ModDestination::FilterVariation
        );
        assert_eq!(patch.mod_routes[0].amount, 0.5);
        assert_eq!(
            patch.mod_routes[1].destination,
            ModDestination::Filter2Variation
        );
        assert_eq!(patch.mod_routes[1].amount, -0.2);

        assert_eq!(filter_model("CombP"), FilterModel::CombPositive);
        assert_eq!(filter_model("CombN"), FilterModel::CombNegative);
    }

    #[test]
    fn imports_fx_filter_drive_and_routes_and_reports_approximated_models() {
        let preset = synthetic_preset(json!({
            "VoiceFilter0": { "plainParams": {
                "kParamEnable": 1.0, "kParamType": "CombHL6P", "kParamVar": 49.0
            } },
            "VoiceFilter1": { "plainParams": {
                "kParamEnable": 1.0, "kParamType": "LadderEMS"
            } },
            "FXRack0": { "FX": [{
                "type": 8, "FXFilter": { "plainParams": {
                    "kParamType": "DirtyMg", "kParamDrive": 20.0
                } }
            }] },
            "ModSlot0": {
                "source": [32, 0],
                "destModuleTypeString": "FXFilter",
                "destModuleID": 0,
                "destModuleParamName": "kParamDrive",
                "plainParams": { "kParamAmount": 75.0 }
            }
        }));
        let mut diagnostics = ImportDiagnostics::default();
        let patch = preset.to_synth_patch_diagnosed(None, &mut diagnostics);
        assert_eq!(patch.fx[0].param("drive"), Some(0.2));
        assert_eq!(patch.fx_mod_routes.len(), 1);
        let route = patch.fx_mod_routes[0];
        assert_eq!(route.fx_index, 0);
        assert_eq!(route.parameter, FxParam::Drive);
        assert_eq!(route.source, ModSource::Macro8);
        assert_eq!(route.amount, 0.75);
        for class in ["voice-filter-model:CombHL6P", "fx-filter-model:DirtyMg"] {
            assert!(diagnostics.warnings().iter().any(|warning| {
                warning.class == class && warning.context.kind == ImportWarningKind::Approximation
            }));
        }
        assert!(patch.wide_filter_headroom[1]);
    }

    #[test]
    fn compressor_reads_preset_threshold() {
        let data = serde_json::json!({
            "FXRack0": {
                "FX": [{
                    "type": 5,
                    "FXComp": {
                        "plainParams": {
                            "kParamThresh": 0.5,
                            "kParamRatio": 4.0,
                            "kParamAttack": 10.0,
                            "kParamRelease": 100.0
                        }
                    }
                }]
            }
        });
        let patch = synthetic_preset(data).to_synth_patch(None);
        assert_eq!(patch.fx[0].fx_type, SynthFxType::Compressor);
        let expected = preset_compressor_threshold(0.5) - SINE_CREST_DB;
        assert!((patch.fx[0].param("threshold").unwrap() - expected).abs() < 1e-9);
        // The raw preset key is preserved for diagnostics.
        assert!(
            patch.fx[0]
                .params
                .iter()
                .any(|(key, _)| key == "kParamThresh")
        );
    }

    #[test]
    fn single_band_compressor_maps_onto_the_three_band_compander() {
        let data = serde_json::json!({
            "FXRack0": {
                "FX": [
                    {
                        "type": 5,
                        "FXComp": {
                            "plainParams": {
                                "kParamThresh": 0.5,
                                "kParamRatio": 4.0,
                                "kParamAttack": 10.0,
                                "kParamRelease": 100.0,
                                "kParamMakeup": 2.0,
                                "kParamWet": 100.0,
                                "kParamGain1": 3.5,
                                "kParamCompensatedWetDry": 1.0
                            }
                        }
                    },
                    {
                        "type": 5,
                        "FXComp": {
                            "plainParams": {
                                "kParamThresh": 0.25,
                                "kParamCompensatedWetDry": 0.0
                            }
                        }
                    }
                ]
            }
        });
        let mut diagnostics = ImportDiagnostics::default();
        let patch = synthetic_preset(data).to_synth_patch_diagnosed(None, &mut diagnostics);
        assert_eq!(patch.fx.len(), 2);
        let fx = &patch.fx[0];
        assert_eq!(fx.fx_type, SynthFxType::Compressor);
        assert_eq!(fx.param("crossover_low"), Some(120.0));
        assert_eq!(fx.param("crossover_high"), Some(2_500.0));
        let expected = preset_compressor_threshold(0.5) - SINE_CREST_DB;
        assert!((fx.param("threshold").unwrap() - expected).abs() < 1e-9);
        assert_eq!(fx.param("ratio"), Some(4.0));
        assert_eq!(fx.param("attack"), Some(10.0));
        assert_eq!(fx.param("release"), Some(100.0));
        assert!((fx.param("makeup").unwrap() - 6.0206).abs() < 0.01);
        assert_eq!(fx.param("mix"), Some(1.0));
        assert_eq!(fx.param("band2_gain"), Some(3.5));
        assert_eq!(fx.param("limiter"), Some(0.0));
        assert_eq!(patch.fx[1].param("limiter"), Some(0.0));
        assert_eq!(fx.param("import_gain_range"), Some(1.0));
        assert_eq!(patch.fx_latency_samples(48_000), 0);
        let mut explicit = patch.clone();
        explicit.fx[0].set_param("limiter", 1.0);
        assert_eq!(
            explicit.fx_latency_samples(48_000),
            oc_dsp::compander::lookahead_samples(48_000.0),
        );
        // One deduplicated warning for the two unmapped compensation flags.
        let warning = diagnostics
            .warnings()
            .iter()
            .find(|warning| warning.class == "fx-param:compressor:kParamCompensatedWetDry");
        let warning = warning.expect("unmapped compensation flag must warn");
        assert_eq!(warning.count, 2);
    }

    #[test]
    fn compressor_preserves_explicit_db_thresholds() {
        for params in [
            json!({"kParamThresh": -24.0}),
            json!({"kParamThreshold": -24.0, "kParamThresh": 0.5}),
        ] {
            let patch = synthetic_preset(json!({
                "FXRack0": {"FX": [{"FXComp": {"plainParams": params}}]}
            }))
            .to_synth_patch(None);
            assert_eq!(patch.fx[0].param("threshold"), Some(-24.0));
        }
    }

    #[test]
    fn compressor_threshold_is_highest_at_zero_and_mutes_at_one() {
        assert!((preset_compressor_threshold(0.0) - 13.5).abs() < 1e-9);
        assert!((preset_compressor_threshold(0.5) - (-4.58)).abs() < 0.02);
        assert!((preset_compressor_threshold(1.0) + 120.0).abs() < 1e-9);
        // A dB value written by an older importer is passed through.
        assert_eq!(preset_compressor_threshold(-12.0), -12.0);
    }

    #[test]
    fn fx_bus_racks_are_not_appended_to_the_serial_chain() {
        let data = serde_json::json!({
            "FXRack0": {
                "FX": [{ "type": 3, "FXDelay": { "plainParams": { "kParamWet": 25.0 } } }]
            },
            "FXRack1": {
                "FX": [{
                    "type": 3,
                    "FXDelay": { "plainParams": { "kParamWet": 100.0 } }
                }]
            }
        });
        let patch = synthetic_preset(data).to_synth_patch(None);
        assert_eq!(patch.fx.len(), 1);
        assert_eq!(patch.fx[0].fx_type, SynthFxType::Delay);
    }

    #[test]
    fn percent_controls_use_0_100_scale() {
        assert!((normalize_percent(50.0) - 0.5).abs() < 1e-9);
        assert!((normalize_percent(0.5) - 0.005).abs() < 1e-9);
    }

    #[test]
    fn maps_c_pitch_and_fine() {
        let data = serde_json::json!({
            "Oscillator2": {
                "plainParams": {
                    "kParamEnable": 1.0,
                    "kParamPitch": -7.0,
                    "kParamFine": -50.0
                }
            }
        });
        let patch = synthetic_preset(data).to_synth_patch(None);
        assert!((patch.oscillator_c_semitones + 7.5).abs() < 1e-9);
    }

    #[test]
    fn maps_third_and_fourth_envelopes() {
        let data = serde_json::json!({
            "Env2": {
                "plainParams": {
                    "kParamAttack": 0.25,
                    "kParamDecay": 0.5,
                    "kParamSustain": 0.75,
                    "kParamRelease": 1.5,
                    "kParamCurve1": 25.0
                }
            },
            "Env3": {
                "plainParams": {
                    "kParamAttack": 2.0,
                    "kParamDecay": 3.0,
                    "kParamSustain": 0.25,
                    "kParamRelease": 4.0,
                    "kParamCurve1": 75.0
                }
            }
        });
        let patch = synthetic_preset(data).to_synth_patch(None);
        assert!((patch.env3_attack - 0.25).abs() < 1e-9);
        assert!((patch.env3_decay - 0.5).abs() < 1e-9);
        assert!((patch.env3_sustain - 0.75).abs() < 1e-9);
        assert!((patch.env3_release - 1.5).abs() < 1e-9);
        assert!((patch.env3_curve + 0.5).abs() < 1e-9);
        assert!((patch.env4_attack - 2.0).abs() < 1e-9);
        assert!((patch.env4_decay - 3.0).abs() < 1e-9);
        assert!((patch.env4_sustain - 0.25).abs() < 1e-9);
        assert!((patch.env4_release - 4.0).abs() < 1e-9);
        assert!((patch.env4_curve - 0.5).abs() < 1e-9);
    }

    #[test]
    fn maps_lfo2_through_lfo10_into_extra_lfos() {
        let data = serde_json::json!({
            "LFO1": {
                "plainParams": {
                    "kParamRate": 6.25,
                    "kParamBeatSync": 1.0,
                    "kParamMode": "Trigger",
                    "kParamType": "RandomSH"
                },
                "curveData": {}
            },
            "LFO2": {
                "plainParams": {
                    "kParamRate": 2.0,
                    "kParamBeatSync": 0.0,
                    "kParamMode": "Free"
                },
                "curveData": {
                    "numPoints": 2,
                    "xVals": [0.0, 0.5, 1.0],
                    "yVals": [1.0, 0.0, 1.0],
                    "curveVals": [0.49999997, 0.49999997, 0.49999997]
                }
            }
        });
        let patch = synthetic_preset(data).to_synth_patch(None);
        let lfo2 = patch.extra_lfos[0].clone();
        assert!((lfo2.rate - 6.25).abs() < 1e-9);
        assert_eq!(lfo2.shape_type, LfoShapeType::RandomHold);
        assert!(lfo2.sync);
        assert!(lfo2.retrigger);
        assert_eq!(lfo2.division, 2);
        let lfo3 = patch.extra_lfos[1].clone();
        assert!((lfo3.rate - 2.0).abs() < 1e-9);
        assert_eq!(lfo3.shape_type, LfoShapeType::Curve);
        assert_eq!(*lfo3.shape, LfoShape::triangle());
        assert!(!lfo3.sync);
        assert!(!lfo3.retrigger);
    }

    #[test]
    fn maps_last_mod_slot_and_filter_two_destination() {
        let data = serde_json::json!({
            "ModSlot63": {
                "source": [4, 0],
                "destModuleTypeString": "VoiceFilter",
                "destModuleID": 1,
                "destModuleParamName": "kParamFreq",
                "plainParams": { "kParamAmount": 25.0 }
            }
        });
        let patch = synthetic_preset(data).to_synth_patch(None);
        assert_eq!(patch.mod_routes.len(), 1);
        assert_eq!(patch.mod_routes[0].source, ModSource::Env3);
        assert_eq!(
            patch.mod_routes[0].destination,
            ModDestination::Filter2Cutoff
        );
        assert!((patch.mod_routes[0].amount - 0.25).abs() < 1e-9);
    }

    #[test]
    fn cross_oscillator_warp_import_reports_the_approximation() {
        let preset = synthetic_preset(json!({
            "Oscillator0": {
                "WTOsc0": {"plainParams": {"kParamWarpMenu": "kPD_OSC", "kParamWarp": 0.25}}
            },
            "Oscillator2": {
                "plainParams": {"kParamEnable": 1.0},
                "WTOsc2": {"plainParams": {"kParamWarpMenu2": "kAM_OSC2", "kParamWarp2": 0.5}}
            }
        }));
        let mut diagnostics = ImportDiagnostics::default();
        let patch = preset.to_synth_patch_diagnosed(None, &mut diagnostics);
        assert_eq!(patch.oscillator_a_warp_mode, WarpMode::PdOsc);
        assert_eq!(patch.oscillator_c_warp2_mode, WarpMode::AmOsc2);
        assert!(diagnostics.warnings().iter().any(|warning| {
            warning.class == "oscillator:cross-warp"
                && warning.context.kind == ImportWarningKind::Approximation
                && warning.count == 2
        }));
    }

    #[test]
    fn imports_per_oscillator_wavetable_pitch_tracking() {
        let preset = synthetic_preset(json!({
            "Oscillator0": {
                "plainParams": {"kParamPitchTrack": 0.0},
                "WTOsc0": {"plainParams": "default"}
            },
            "Oscillator1": {
                "plainParams": {"kParamEnable": 1.0},
                "WTOsc1": {"plainParams": "default"}
            },
            "Oscillator2": {
                "plainParams": {"kParamEnable": 1.0, "kParamPitchTrack": 0.0},
                "WTOsc2": {"plainParams": "default"}
            }
        }));
        assert_eq!(
            preset.to_synth_patch(None).oscillator_pitch_track,
            [false, true, false]
        );
    }

    #[test]
    fn imports_oscillator_velocity_zones() {
        let preset = synthetic_preset(json!({
            "Oscillator0": {"plainParams": {"kParamVelocityZoneMax": 7.0}},
            "Oscillator1": {"plainParams": {"kParamEnable": 1.0, "kParamVelocityZoneMin": 8.0}}
        }));
        let patch = preset.to_synth_patch(None);
        let zones = patch.oscillator_velocity_zones.unwrap();
        assert_eq!((zones[0].min, zones[0].max), (0, 7));
        assert_eq!((zones[1].min, zones[1].max), (8, 127));
        assert_eq!((zones[2].min, zones[2].max), (0, 127));
    }

    #[test]
    fn enabled_oscillators_b_and_c_keep_the_default_level_when_omitted() {
        for (plain_params, expected) in [
            (json!({"kParamEnable": 1.0}), 0.5625),
            (json!({"kParamEnable": 1.0, "kParamVolume": 0.0}), 0.0),
            (json!({"kParamVolume": 0.25}), 0.0),
        ] {
            let preset = synthetic_preset(json!({
                "Oscillator1": {"plainParams": plain_params.clone(), "WTOsc1": {"plainParams": "default"}},
                "Oscillator2": {"plainParams": plain_params, "WTOsc2": {"plainParams": "default"}}
            }));
            let patch = preset.to_synth_patch(None);
            assert_eq!(patch.oscillator_b_level, expected);
            assert_eq!(patch.oscillator_c_level, expected);
        }
    }

    #[test]
    fn imports_filter_output_level_for_both_filters_with_qualified_depth() {
        let mut data = serde_json::json!({
            "VoiceFilter0": { "plainParams": { "kParamEnable": 1.0, "kParamLevelOut": 0.0 } },
            "VoiceFilter1": { "plainParams": { "kParamEnable": 1.0, "kParamLevelOut": 0.75 } }
        });
        for (slot, instance, parameter) in [
            (0, 0, "kParamLevelOut"),
            (1, 1, "kParamLevelOut"),
            (2, 1, "kParamVar"),
            (3, 1, "kParamStereo"),
            (4, 1, "kParamX"),
            (5, 1, "kParamY"),
        ] {
            data[format!("ModSlot{slot}")] = serde_json::json!({
                "source": [25, 0], "destModuleTypeString": "VoiceFilter",
                "destModuleID": instance, "destModuleParamName": parameter,
                "plainParams": { "kParamAmount": 25.0 }
            });
        }
        let mut diagnostics = ImportDiagnostics::default();
        let patch = synthetic_preset(data).to_synth_patch_diagnosed(None, &mut diagnostics);
        assert_eq!(patch.filter_output_level, 0.0);
        assert_eq!(patch.filter2_output_level, 1.5);
        assert_eq!(patch.mod_routes.len(), 3);
        assert_eq!(
            patch.mod_routes[0].destination,
            ModDestination::FilterOutputLevel
        );
        assert_eq!(
            patch.mod_routes[1].destination,
            ModDestination::Filter2OutputLevel
        );
        assert_eq!(
            patch.mod_routes[2].destination,
            ModDestination::Filter2Variation
        );
        assert_eq!(patch.mod_routes[0].amount, 0.25);
        assert_eq!(patch.mod_routes[1].amount, 0.25);
        assert_eq!(patch.mod_routes[2].amount, 0.25);
        let warnings = diagnostics.warnings();
        assert!(warnings.iter().any(|warning| {
            warning.class == "mod-depth:VoiceFilter.kParamLevelOut"
                && warning.context.kind == ImportWarningKind::Approximation
                && warning.count == 2
        }));
        for parameter in ["kParamStereo", "kParamX", "kParamY"] {
            assert!(warnings.iter().any(|warning| {
                warning.class == format!("mod-dest:VoiceFilter.{parameter}")
                    && warning.context.kind == ImportWarningKind::Unsupported
            }));
        }
    }

    #[test]
    fn maps_oscillator_a_noise_sub_levels_and_filter_wet_routes() {
        let data = serde_json::json!({
            "Oscillator0": { "plainParams": { "kParamEnable": 1.0, "kParamVolume": 0.0 } },
            "Oscillator3": { "plainParams": { "kParamEnable": 1.0, "kParamVolume": 0.0 } },
            "Oscillator4": { "plainParams": { "kParamVolume": 0.75 } },
            "VoiceFilter0": {
                "plainParams": {
                    "kParamEnable": 1.0, "kParamType": "HN12",
                    "kParamFreq": 0.23245613276958466, "kParamWet": 35.52631735801697
                }
            },
            "ModSlot2": {
                "source": [6, 0], "destModuleTypeString": "Oscillator",
                "destModuleID": 0, "destModuleParamName": "kParamVolume",
                "plainParams": { "kParamAmount": 65.0 }
            },
            "ModSlot6": {
                "source": [6, 0], "destModuleTypeString": "Oscillator",
                "destModuleID": 3, "destModuleParamName": "kParamVolume",
                "plainParams": { "kParamAmount": 25.44 }
            },
            "ModSlot7": {
                "source": [25, 0], "destModuleTypeString": "VoiceFilter",
                "destModuleID": 0, "destModuleParamName": "kParamWet",
                "plainParams": { "kParamAmount": 100.0 }
            }
        });
        let patch = synthetic_preset(data).to_synth_patch(None);
        assert!((patch.filter_wet - 0.355_263_173_580_169_7).abs() < 1e-9);
        let destinations: Vec<_> = patch.mod_routes.iter().map(|r| r.destination).collect();
        assert!(destinations.contains(&ModDestination::OscillatorALevel));
        assert!(destinations.contains(&ModDestination::NoiseLevel));
        assert!(destinations.contains(&ModDestination::FilterWet));
        // The sub volume is stored even though the slot has no enable key; the
        // slot is off until the preset's sub tab is selected.
        assert!((patch.sub_level - 0.0).abs() < 1e-9);
        assert!((patch.sub_semitones - 0.0).abs() < 1e-9);
    }

    #[test]
    fn disabled_voice_filter_bypasses_the_engine_default_lowpass() {
        let data = serde_json::json!({
            "VoiceFilter0": {
                "plainParams": { "kParamEnable": 0.0, "kParamFreq": 0.0, "kParamType": "MgL24" }
            }
        });
        let patch = synthetic_preset(data).to_synth_patch(None);
        assert_eq!(patch.filter_wet, 0.0);
    }

    #[test]
    fn a_stored_filter_without_an_enable_key_is_bypassed() {
        // The format writes `kParamEnable` only on an engaged filter; the
        // controls left beside a disabled one are stale UI values, not a sound.
        let data = serde_json::json!({
            "VoiceFilter0": {
                "plainParams": { "kParamFreq": 0.43168577551841736, "kParamReso": 10.0 }
            },
            "VoiceFilter1": {
                "plainParams": { "kParamReso": 10.0, "kParamType": "MgL24" }
            }
        });
        let patch = synthetic_preset(data).to_synth_patch(None);
        assert_eq!(patch.filter_wet, 0.0);
        assert!(!patch.filter2_enabled);

        // The module is optional; a preset without one is unfiltered as well.
        let patch = synthetic_preset(serde_json::json!({})).to_synth_patch(None);
        assert_eq!(patch.filter_wet, 0.0);
    }

    #[test]
    fn bypass_filter_type_is_passthrough_for_both_voice_filters() {
        let data = serde_json::json!({
            "VoiceFilter0": {
                "plainParams": { "kParamEnable": 1.0, "kParamType": "Bypass", "kParamWet": 100.0 }
            },
            "VoiceFilter1": {
                "plainParams": { "kParamEnable": 1.0, "kParamType": "Bypass", "kParamWet": 100.0 }
            }
        });
        let patch = synthetic_preset(data).to_synth_patch(None);
        assert_eq!(patch.filter_wet, 0.0);
        assert!(!patch.filter2_enabled);
        assert_eq!(patch.filter_mode, FilterMode::LowPass);

        let data = serde_json::json!({
            "FXRack0": {
                "FX": [{
                    "type": 8,
                    "FXFilter": { "plainParams": { "kParamType": "Bypass", "kParamEnable": 1.0 } }
                }]
            }
        });
        let patch = synthetic_preset(data).to_synth_patch(None);
        assert_eq!(patch.fx.len(), 1);
        assert!(!patch.fx[0].enabled);
    }

    #[test]
    fn unison_stereo_defaults_to_full_spread() {
        let data = serde_json::json!({
            "Oscillator0": {
                "plainParams": {
                    "kParamEnable": 1.0,
                    "kParamVolume": 0.5,
                    "kParamUnison": 2.0,
                    "kParamDetune": 0.2,
                    "kParamDetuneWid": 0.0
                }
            }
        });
        let patch = synthetic_preset(data).to_synth_patch(None);
        // the preset's knob defaults to 100 and `kParamDetuneWid` is a detune curve.
        assert_eq!(patch.stereo_width, 1.0);
        assert_eq!(patch.oscillator_b_stereo_width, 1.0);
        assert_eq!(patch.oscillator_c_stereo_width, 1.0);
    }

    #[test]
    fn wavetable_oscillators_use_preset_phase_defaults() {
        let data = serde_json::json!({
            "Oscillator0": {
                "WTOsc0": { "plainParams": { "kParamTablePos": 1.0 } },
                "plainParams": { "kParamEnable": 1.0, "kParamVolume": 0.5 }
            }
        });
        let patch = synthetic_preset(data).to_synth_patch(None);
        assert!((patch.oscillator_start_phase - 0.5).abs() < 1e-9);
        // The engine's own unison stagger supplies the random-phase spread.
        assert!((patch.oscillator_random_phase - 0.0).abs() < 1e-9);
    }

    #[test]
    fn preset_mod_source_ids_and_new_destinations_match_the_contract() {
        assert_eq!(mod_source(1), Some(ModSource::ModWheel));
        assert_eq!(mod_source(3), Some(ModSource::FilterEnvelope));
        assert_eq!(mod_source(4), Some(ModSource::Env3));
        assert_eq!(mod_source(5), Some(ModSource::Env4));
        assert_eq!(mod_source(6), Some(ModSource::Lfo));
        assert_eq!(mod_source(7), Some(ModSource::Lfo2));
        assert_eq!(mod_source(15), Some(ModSource::Lfo10));
        assert_eq!(mod_source(16), Some(ModSource::Velocity));
        assert_eq!(mod_source(17), Some(ModSource::NoteNumber));
        assert_eq!(mod_source(21), Some(ModSource::NoteRandom1));
        assert_eq!(mod_source(22), Some(ModSource::NoteRandom2));
        assert_eq!(mod_source(23), Some(ModSource::Alternate1));
        assert_eq!(mod_source(24), Some(ModSource::Alternate2));
        assert_eq!(mod_source(38), Some(ModSource::Constant));
        assert_eq!(mod_source(18), Some(ModSource::Aftertouch));
        assert_eq!(mod_source(25), Some(ModSource::Macro1));
        assert_eq!(mod_source(28), Some(ModSource::Macro4));
        assert_eq!(mod_source(29), Some(ModSource::Macro5));
        assert_eq!(mod_source(32), Some(ModSource::Macro8));
        assert_eq!(mod_source(2), Some(ModSource::AmpEnvelope));
        // Audio-rate and unidentified IDs are still skipped.
        assert_eq!(mod_source(39), None);
        assert_eq!(
            mod_destination("WTOsc", 2, "kParamTablePos"),
            Some(ModDestination::WavetablePositionC)
        );
        assert_eq!(
            mod_destination("Oscillator", 2, "kParamVolume"),
            Some(ModDestination::OscillatorCLevel)
        );
        // The legacy `OscillatorMix` slot is the engine's B level.
        assert_eq!(
            mod_destination("Oscillator", 1, "kParamVolume"),
            Some(ModDestination::OscillatorMix)
        );
        assert_eq!(
            mod_destination("Oscillator", 0, "kParamVolume"),
            Some(ModDestination::OscillatorALevel)
        );
        assert_eq!(
            mod_destination("Oscillator", 3, "kParamVolume"),
            Some(ModDestination::NoiseLevel)
        );
        assert_eq!(
            mod_destination("Oscillator", 4, "kParamVolume"),
            Some(ModDestination::SubLevel)
        );
        assert_eq!(
            mod_destination("Oscillator", 0, "kParamFine"),
            Some(ModDestination::OscillatorAFineTune)
        );
        assert_eq!(
            mod_destination("SampleOsc", 0, "kParamFine"),
            Some(ModDestination::OscillatorAFineTune)
        );
        assert_eq!(
            mod_destination("VoiceFilter", 1, "kParamReso"),
            Some(ModDestination::Filter2Resonance)
        );
        assert_eq!(
            mod_destination("VoiceFilter", 1, "kParamDrive"),
            Some(ModDestination::Filter2Drive)
        );
        assert_eq!(
            mod_destination("VoiceFilter", 0, "kParamFreq"),
            Some(ModDestination::FilterCutoff)
        );
        assert_eq!(
            mod_destination("Global", 0, "kParamVoiceAmp"),
            Some(ModDestination::VoiceAmp)
        );
    }

    #[test]
    fn import_macro_routes_keep_global_acyclic_rows_and_report_omissions() {
        let route = |slot, sources, amount| {
            json!({
                "source": sources,
                "destModuleTypeString": "Macro",
                "destModuleID": slot,
                "destModuleParamName": "kParamValue",
                "plainParams": {
                    "kParamAmount": amount, "kParamBipolar": 1.0, "kParamAuxInverted": 1.0
                },
            })
        };
        let data = json!({
            "Macro0": { "plainParams": { "kParamValue": 12.5 } },
            "ModSlot0": route(1, [25, 1], -12.5),
            "ModSlot1": route(0, [6, 26], 10.0),
            "ModSlot2": route(3, [16, 0], 25.0),
            "ModSlot3": route(7, [6, 0], 75.0),
            "ModSlot4": route(5, [30, 0], 50.0),
            "ModSlot5": route(4, [1, 0], 50.0),
            "ModSlot6": route(8, [1, 0], 50.0),
        });
        let mut diagnostics = ImportDiagnostics::default();
        let patch = synthetic_preset(data).to_synth_patch_diagnosed(None, &mut diagnostics);
        assert_eq!(patch.macros[0], 0.125);
        assert_eq!(patch.mod_routes.len(), 4);
        let first = patch.mod_routes[0];
        assert_eq!(first.destination, ModDestination::Macro2Value);
        assert_eq!(first.source, ModSource::Macro1);
        assert_eq!(first.amount, -0.0625);
        assert_eq!(first.auxiliary, Some(ModSource::ModWheel));
        assert!(first.auxiliary_inverted && first.bipolar);
        assert_eq!(patch.mod_routes[1].destination, ModDestination::Macro4Value);
        assert_eq!(patch.mod_routes[1].source, ModSource::Velocity);
        assert_eq!(patch.mod_routes[2].destination, ModDestination::Macro8Value);
        assert_eq!(patch.mod_routes[3].destination, ModDestination::Macro5Value);
        for (class, kind, count) in [
            (
                "mod-depth:Macro.kParamValue",
                ImportWarningKind::Approximation,
                4,
            ),
            ("mod-macro-value:cycle", ImportWarningKind::Unsupported, 2),
            (
                "mod-dest:Macro.kParamValue",
                ImportWarningKind::Unsupported,
                1,
            ),
        ] {
            assert!(
                diagnostics.warnings().iter().any(|warning| {
                    warning.class == class && warning.context.kind == kind && warning.count == count
                }),
                "{class}"
            );
        }
    }

    #[test]
    fn bipolar_macro_routes_center_the_input_before_auxiliary_scaling() {
        let render = |data: Value| {
            let mut synth =
                oc_synth_core::synth::OpenSynth::new(synthetic_preset(data).to_synth_patch(None));
            synth.note_on(0, 60, 96);
            (0..1024)
                .map(|_| synth.next_stereo(48_000))
                .collect::<Vec<_>>()
        };
        for (source, expected) in [(0.0, 18.75), (50.0, 25.0), (100.0, 31.25)] {
            let mut data = json!({
                "Oscillator0": {"plainParams": {"kParamVolume": 0.0}},
                "Macro0": {"plainParams": {"kParamValue": source}},
                "Macro1": {"plainParams": {"kParamValue": 25.0}},
                "Macro2": {"plainParams": {"kParamValue": 50.0}},
                "ModSlot0": {
                    "source": [25, 27], "destModuleTypeString": "Macro", "destModuleID": 1,
                    "destModuleParamName": "kParamValue",
                    "plainParams": {"kParamAmount": 25.0, "kParamBipolar": 1.0}
                },
                "ModSlot1": {
                    "source": [26, 0], "destModuleTypeString": "Oscillator", "destModuleID": 0,
                    "destModuleParamName": "kParamVolume",
                    "plainParams": {"kParamAmount": 100.0}
                }
            });
            let routed = render(data.clone());
            data.as_object_mut().unwrap().remove("ModSlot0");
            data["Macro1"]["plainParams"]["kParamValue"] = json!(expected);
            let authored = render(data);
            assert!(authored.iter().any(|[left, _]| left.abs() > 0.001));
            assert_eq!(routed, authored, "source {source}");
        }
    }

    #[test]
    fn import_lfo_point_modulation_keeps_sparse_assignments_and_reports_unusable_routes() {
        use oc_dsl::ast::ParamValue;

        let route = |bus, source| {
            json!({
                "source": [source, 26],
                "destModuleTypeString": "LFOPointModBus",
                "destModuleID": bus,
                "destModuleParamName": "kParamValue",
                "plainParams": {"kParamAmount": 25.0}
            })
        };
        let preset = synthetic_preset(json!({
            "LFO0": {
                "plainParams": {"kParamType": "Path"},
                "pathData": {"isOpen": false, "xVals": [0.2, 0.4, 0.3], "yVals": [0.1, 0.8, 0.9]}
            },
            "LFO2": {
                "plainParams": {"kParamType": "Curve"},
                "curveData": {"numPoints": 3, "xVals": [0.0, 0.5, 0.5, 1.0], "yVals": [1.0, 0.0, 1.0, 1.0]}
            },
            "lfoPointModAssignments": [
                {"busID": 12, "lfoID": 0, "lfoType": 1, "pointID": 2, "target": 0},
                {"busID": 4, "lfoID": 0, "lfoType": 1, "pointID": 1, "target": 1},
                {"busID": 7, "lfoID": 2, "lfoType": 0, "pointID": 1, "target": 2},
                {"busID": 11, "lfoID": 0, "lfoType": 1, "pointID": 0, "target": 2}
            ],
            "ModSlot0": route(12, 39),
            "ModSlot1": route(4, 16),
            "ModSlot2": route(7, 25),
            "ModSlot3": route(11, 25),
            "ModSlot4": route(15, 25),
            "ModSlot5": {
                "source": [25, 0], "destModuleTypeString": "Macro",
                "destModuleID": 2, "destModuleParamName": "kParamValue",
                "plainParams": {"kParamAmount": 25.0}
            }
        }));
        let mut diagnostics = ImportDiagnostics::default();
        let patch = preset.to_synth_patch_diagnosed(None, &mut diagnostics);
        assert_eq!(patch.mod_routes.len(), 3);
        assert_eq!(
            patch.mod_routes[0].destination,
            ModDestination::LfoPointBus(12)
        );
        assert_eq!(patch.mod_routes[0].source, ModSource::LfoY);
        assert_eq!(patch.mod_routes[0].auxiliary, Some(ModSource::Macro2));
        assert_eq!(
            patch.lfo_point_assignments[12],
            Some(LfoPointAssignment {
                lane: 0,
                point: 2,
                axis: LfoPointAxis::X
            })
        );
        assert_eq!(
            patch.lfo_point_assignments[7],
            Some(LfoPointAssignment {
                lane: 2,
                point: 1,
                axis: LfoPointAxis::Bend
            })
        );
        assert!(patch.lfo_point_assignments[4].is_none());
        for (code, count) in [
            ("mod-lfo-point:assignment", 2),
            ("mod-lfo-point:source-scope", 1),
        ] {
            assert!(
                diagnostics
                    .warnings()
                    .iter()
                    .any(|warning| { warning.class == code && warning.count == count }),
                "{code}"
            );
        }
        assert!(patch.to_ocp_params().is_err());
        let root =
            oc_test_support::temp_dir("opencompose-synth-import", "source-backed-point-route");
        let file = "fixture.SerumPreset";
        std::fs::write(root.join(file), preset.to_vst3_state().unwrap()).unwrap();
        let mut edited = patch.clone();
        edited.mod_routes[0].amount = 0.0;
        let mut project = edited.to_project_params().unwrap();
        assert!(!project.iter().any(|(key, _)| key == "mod.1.destination"));
        project.push(("serum_file".into(), ParamValue::String(file.into())));
        project
            .iter_mut()
            .find(|(key, _)| key == "osc.a.level")
            .unwrap()
            .1 = ParamValue::Number(0.3);
        project
            .iter_mut()
            .find(|(key, _)| key == "mod.3.amount")
            .unwrap()
            .1 = ParamValue::Number(0.4);
        let reopened = crate::load_project_patch(&project, Some(&root)).unwrap();
        assert_eq!(reopened.oscillator_a_level, 0.3);
        assert_eq!(reopened.lfo_point_assignments, patch.lfo_point_assignments);
        assert_eq!(
            reopened.mod_routes[0].destination,
            ModDestination::LfoPointBus(12)
        );
        assert_eq!(reopened.mod_routes[0].amount, 0.0);
        assert_eq!(
            reopened.mod_routes[2].destination,
            ModDestination::Macro3Value
        );
        assert_eq!(reopened.mod_routes[2].amount, 0.4);
    }

    #[test]
    fn import_lfo_rate_keeps_global_rows_and_discloses_unsupported_clock_scopes() {
        let route = |slot, sources, amount| {
            json!({
                "source": sources,
                "destModuleTypeString": "LFO",
                "destModuleID": slot,
                "destModuleParamName": "kParamRate",
                "plainParams": {
                    "kParamAmount": amount, "kParamBipolar": 1.0, "kParamAuxInverted": 1.0
                },
            })
        };
        let mut missing_slot = route(0, [25, 0], 50.0);
        missing_slot.as_object_mut().unwrap().remove("destModuleID");
        let data = json!({
            "LFO0": { "plainParams": { "kParamRate": 6.25, "kParamBeatSync": 0.0 } },
            "LFO1": { "plainParams": {
                "kParamRate": (23.0_f64 / 42.0).powi(4) * 100.0,
                "kParamBeatSync": 1.0, "kParamTriplets": 1.0
            } },
            "LFO2": { "plainParams": { "kParamRate": 0.0, "kParamBeatSync": 0.0 } },
            "LFO3": { "plainParams": { "kParamRate": 0.0, "kParamBeatSync": 1.0 } },
            "LFO9": { "plainParams": { "kParamRate": 3.5, "kParamBeatSync": 0.0 } },
            "ModSlot0": route(0, [7, 25], -12.5),
            "ModSlot1": route(9, [32, 0], 87.5),
            "ModSlot2": route(1, [25, 0], 50.0),
            "ModSlot3": route(0, [2, 0], 50.0),
            "ModSlot4": route(0, [25, 16], 50.0),
            "ModSlot5": route(2, [25, 0], 50.0),
            "ModSlot6": route(10, [25, 0], 50.0),
            "ModSlot7": missing_slot,
            "ModSlot8": route(3, [25, 0], 50.0),
        });
        let mut diagnostics = ImportDiagnostics::default();
        let patch = synthetic_preset(data).to_synth_patch_diagnosed(None, &mut diagnostics);
        assert_eq!(patch.mod_routes.len(), 7);
        let first = patch.mod_routes[0];
        assert_eq!(first.destination, ModDestination::Lfo1Rate);
        assert_eq!(first.source, ModSource::Lfo2);
        assert_eq!(first.amount, -0.125);
        assert!(first.bipolar && first.auxiliary_inverted);
        assert_eq!(first.auxiliary, Some(ModSource::Macro1));
        let last = patch.mod_routes[1];
        assert_eq!(last.destination, ModDestination::Lfo10Rate);
        assert_eq!(last.source, ModSource::Macro8);
        assert_eq!(last.amount, 0.875);
        assert!(last.auxiliary.is_none() && !last.auxiliary_inverted);
        assert!(patch.extra_lfos[0].sync);
        let synced = patch.mod_routes[2];
        assert_eq!(synced.destination, ModDestination::Lfo2Rate);
        assert_eq!(synced.source, ModSource::Macro1);
        assert_eq!(synced.amount, 0.5);
        let divisions = oc_synth_core::synth::LFO_SYNC_DIVISIONS;
        assert_eq!(divisions[patch.extra_lfos[0].sync_div.unwrap()], 2.0 / 3.0);
        assert_eq!(divisions[patch.extra_lfos[2].sync_div.unwrap()], 128.0);
        assert_eq!(patch.mod_routes[3].destination, ModDestination::Lfo1Rate);
        assert_eq!(patch.mod_routes[3].source, ModSource::AmpEnvelope);
        assert_eq!(patch.mod_routes[4].destination, ModDestination::Lfo1Rate);
        assert_eq!(patch.mod_routes[4].auxiliary, Some(ModSource::Velocity));
        assert_eq!(patch.mod_routes[5].destination, ModDestination::Lfo3Rate);
        assert_eq!(patch.mod_routes[6].destination, ModDestination::Lfo4Rate);
        assert_eq!(patch.lfo_rate_states[0], Some(LfoRateState::NormalizedFree));
        assert_eq!(patch.lfo_rate_states[2], Some(LfoRateState::NormalizedFree));
        let Some(LfoRateState::SyncGrid(grid)) = patch.lfo_rate_states[1] else {
            panic!("expected a retained triplet grid");
        };
        assert_eq!(grid.beats(0.125), 0.25);
        assert!(
            !diagnostics
                .warnings()
                .iter()
                .any(|warning| warning.class == "mod-lfo-rate:source-scope")
        );
        assert!(diagnostics.warnings().iter().any(|warning| {
            warning.class == "mod-dest:LFO.kParamRate"
                && warning.context.kind == ImportWarningKind::Unsupported
                && warning.count == 2
        }));
    }

    #[test]
    fn import_matrix_keeps_local_destinations_and_reports_unsupported_laws() {
        let route = |module, slot, param, amount| {
            json!({
                "source": [25, 0],
                "destModuleTypeString": module,
                "destModuleID": slot,
                "destModuleParamName": param,
                "plainParams": { "kParamAmount": amount, "kParamBipolar": 1.0 },
            })
        };
        let data = json!({
            "Oscillator0": { "plainParams": { "kParamEnable": 1.0 } },
            "Oscillator1": { "plainParams": { "kParamEnable": 0.0 } },
            "ModSlot0": route("WTOsc", 0, "kParamFine", 25.0),
            "ModSlot1": route("WTOsc", 1, "kParamPitch", -50.0),
            "ModSlot2": route("Oscillator", 2, "kParamPan", 50.0),
            "ModSlot3": route("WTOsc", 0, "kParamCoarsePit", 10.0),
            "ModSlot4": route("WTOsc", 0, "kParamOctave", 20.0),
            "ModSlot5": route("SampleOsc", 0, "kParamPan", 90.0),
            "ModSlot6": route("Env", 0, "kParamAttack", 2.0),
            "ModSlot7": route("Env", 2, "kParamDecay", 4.0),
            "ModSlot8": route("Env", 1, "kParamSustain", 8.0),
            "ModSlot9": route("LFO", 0, "kParamRate", 75.0),
            "ModSlot10": route("Global", 0, "kParamMasterTuning", -50.0),
            "ModSlot11": route("Oscillator", 4, "kParamOctave", 25.0),
            "ModSlot12": route("SubOsc", 4, "kParamFine", -75.0),
            "ModSlot13": route("NoiseOsc", 3, "kParamFine", 50.0),
        });
        let mut diagnostics = ImportDiagnostics::default();
        let patch = synthetic_preset(data).to_synth_patch_diagnosed(None, &mut diagnostics);
        let got: Vec<_> = patch
            .mod_routes
            .iter()
            .map(|route| (route.destination, route.amount))
            .collect();
        assert_eq!(
            got,
            [
                (ModDestination::OscillatorAFineTune, 0.25),
                (ModDestination::OscillatorBPitch, -0.5),
                (ModDestination::OscillatorCPan, 0.5),
                (ModDestination::OscillatorAPitch, 0.1),
                (ModDestination::OscillatorAPitch, 0.2),
                (ModDestination::envelope_attack(0).unwrap(), 0.02),
                (ModDestination::envelope_decay(2).unwrap(), 0.04),
                (ModDestination::envelope_sustain(1).unwrap(), 0.08),
                (ModDestination::Lfo1Rate, 0.75),
                (ModDestination::Pitch, -0.5),
                (ModDestination::SubPitch, 0.25),
                (ModDestination::SubFineTune, -0.75),
            ]
        );
        assert_eq!(patch.mod_routes[1].pitch_range, 12.0);
        assert_eq!(patch.mod_routes[3].pitch_range, 64.0);
        assert_eq!(patch.mod_routes[4].pitch_range, 48.0);
        assert_eq!(patch.mod_routes[9].pitch_range, 24.0);
        assert_eq!(patch.mod_routes[10].pitch_range, 48.0);
        assert!(patch.mod_routes.iter().all(|route| route.bipolar));
        for (class, kind, activity) in [
            (
                "mod-depth:WTOsc.kParamFine",
                ImportWarningKind::Approximation,
                ImportActivity::Active,
            ),
            (
                "mod-depth:WTOsc.kParamPitch",
                ImportWarningKind::Approximation,
                ImportActivity::Inactive,
            ),
            (
                "mod-depth:WTOsc.kParamCoarsePit",
                ImportWarningKind::Approximation,
                ImportActivity::Active,
            ),
            (
                "mod-dest:SampleOsc.kParamPan",
                ImportWarningKind::Unsupported,
                ImportActivity::Active,
            ),
        ] {
            assert!(
                diagnostics.warnings().iter().any(|warning| {
                    warning.class == class
                        && warning.context
                            == ImportContext {
                                kind,
                                activity,
                                scope: ImportScope::VoiceRoute,
                            }
                }),
                "{class}"
            );
        }
    }

    #[test]
    fn import_wavetable_dependencies_report_activity_without_a_content_folder() {
        let mut data = wavetable_preset(["active.wav", "inactive.wav", "other.wav"]);
        data["Oscillator1"]["plainParams"]["kParamEnable"] = json!(0.0);
        let mut diagnostics = ImportDiagnostics::default();
        let patch = synthetic_preset(data).to_synth_patch_diagnosed(None, &mut diagnostics);
        assert!(patch.custom_wavetable.is_none());
        assert!(patch.oscillator_b_wavetable.is_none());
        for (class, activity) in [
            ("wavetable:oscillator A", ImportActivity::Active),
            ("wavetable:oscillator B", ImportActivity::Inactive),
        ] {
            assert!(
                diagnostics.warnings().iter().any(|warning| {
                    warning.class == class
                        && warning.context
                            == ImportContext {
                                kind: ImportWarningKind::MissingDependency,
                                activity,
                                scope: ImportScope::Oscillator,
                            }
                }),
                "{class}"
            );
        }
    }

    #[test]
    fn velocity_is_a_matrix_source_not_an_implicit_gain() {
        let data = serde_json::json!({
            "Global0": {
                "plainParams": {
                    "kParamMasterVolume": 0.5,
                    "kParamVoiceAmp": 0.43
                }
            },
            "ModSlot7": {
                "source": [16, 0],
                "destModuleTypeString": "Global",
                "destModuleID": 0,
                "destModuleParamName": "kParamVoiceAmp",
                "plainParams": { "kParamAmount": 100.0, "kParamBipolar": 1.0 }
            }
        });
        let patch = synthetic_preset(data).to_synth_patch(None);
        assert_eq!(patch.velocity_to_amp, 0.0);
        assert_eq!(patch.mod_routes.len(), 1);
        assert_eq!(patch.mod_routes[0].source, ModSource::Velocity);
        assert_eq!(patch.mod_routes[0].destination, ModDestination::VoiceAmp);
        assert!(patch.mod_routes[0].bipolar);
        assert!((patch.mod_routes[0].amount - 1.0).abs() < 1e-9);
        // Voice Amp is a 0.5-centred gain in the preset; 0.43 is 0.86 of unity.
        assert_eq!(patch.voice_amp, 0.43);
        assert_eq!(
            patch.gain * patch.master_full_scale,
            2.0 * MASTER_VOLUME_DEFAULT
        );
    }

    #[test]
    fn omitted_filter_controls_match_explicit_defaults_on_both_slots() {
        let read = |settings: Value| {
            synthetic_preset(json!({
                "VoiceFilter0": {"plainParams":settings},
                "VoiceFilter1": {"plainParams":settings}
            }))
            .to_synth_patch(None)
        };
        let omitted = read(json!({"kParamEnable":1.0}));
        let explicit = read(json!({"kParamEnable":1.0,"kParamType":"MgL12","kParamReso":10.0}));
        let zero = read(json!({"kParamEnable":1.0,"kParamType":"L12","kParamReso":0.0}));
        assert_eq!(omitted.wide_filter_headroom, [true, true]);
        let mixed = synthetic_preset(json!({
            "VoiceFilter0":{"plainParams":{"kParamEnable":1.0,"kParamType":"HP12"}},
            "VoiceFilter1":{"plainParams":{"kParamEnable":1.0,"kParamType":"H12"}}
        }))
        .to_synth_patch(None);
        assert_eq!(mixed.wide_filter_headroom, [false, true]);
        assert_eq!(omitted.filter_model, explicit.filter_model);
        assert_eq!(omitted.filter2_model, explicit.filter2_model);
        assert_eq!(omitted.filter_resonance, 0.1);
        assert_eq!(omitted.filter2_resonance, 0.1);
        assert_eq!(zero.filter_resonance, 0.0);
        assert_eq!(zero.filter2_resonance, 0.0);
        assert_ne!(zero.filter_model, omitted.filter_model);
    }

    #[test]
    fn missing_master_volume_uses_the_preset_controller_default() {
        let patch = synthetic_preset(serde_json::json!({})).to_synth_patch(None);
        assert!((patch.gain * patch.master_full_scale - MASTER_VOLUME_DEFAULT).abs() < 1e-12);
        let patch = synthetic_preset(serde_json::json!({
            "Global0": { "plainParams": { "kParamMasterVolume": 0.2 } }
        }))
        .to_synth_patch(None);
        assert!((patch.gain * patch.master_full_scale - 0.8 * MASTER_VOLUME_DEFAULT).abs() < 1e-12);
    }

    #[test]
    fn maps_warp_menu_and_amount_to_all_oscillators() {
        let data = serde_json::json!({
            "Oscillator0": {
                "WTOsc0": {
                    "plainParams": { "kParamWarpMenu": "kSync", "kParamWarp": 0.4 }
                }
            },
            "Oscillator1": {
                "WTOsc1": {
                    "plainParams": { "kParamWarpMenu": "kPWM", "kParamWarp": 0.6 }
                }
            },
            "Oscillator2": {
                "WTOsc2": {
                    "plainParams": {
                        "kParamWarpMenu": "kRM_OSC", "kParamWarp": 0.8,
                        "kParamWarpMenu2": "kSelfPD", "kParamWarp2": 0.3,
                        "kParamWarpVar": 0.2, "kParamWarpVar2": 0.4
                    }
                }
            },
        });
        let patch = synthetic_preset(data).to_synth_patch(None);
        assert_eq!(patch.oscillator_a_warp_mode, WarpMode::Sync);
        assert!((patch.oscillator_a_warp_amount - 0.4).abs() < 1e-9);
        assert_eq!(patch.oscillator_b_warp_mode, WarpMode::Pwm);
        assert!((patch.oscillator_b_warp_amount - 0.6).abs() < 1e-9);
        assert_eq!(patch.oscillator_c_warp_mode, WarpMode::RmOsc);
        assert!((patch.oscillator_c_warp_amount - 0.8).abs() < 1e-9);
        assert_eq!(patch.oscillator_c_warp2_mode, WarpMode::SelfPd);
        assert!((patch.oscillator_c_warp2_amount - 0.3).abs() < 1e-9);
        assert!((patch.oscillator_c_warp_var - 0.2).abs() < 1e-9);
        assert!((patch.oscillator_c_warp2_var - 0.4).abs() < 1e-9);
    }

    #[test]
    fn warp_menu_values_map_to_engine_modes() {
        // Every mapped enum name maps to its own mode, in enum order.
        assert_eq!(WARP_MODE_NAMES.len(), 70);
        for (index, (name, mode)) in WARP_MODE_NAMES.iter().enumerate() {
            assert_eq!(*mode as usize, index, "{name}");
            let data = serde_json::json!({
                "Oscillator0": {
                    "WTOsc0": {
                        "plainParams": { "kParamWarpMenu": name, "kParamWarp": 0.5 }
                    }
                }
            });
            let patch = synthetic_preset(data).to_synth_patch(None);
            assert_eq!(patch.oscillator_a_warp_mode, *mode, "menu {name}");
            assert!((patch.oscillator_a_warp_amount - 0.5).abs() < 1e-9);
        }
        // Names outside the preset format's warp menu are not warp modes.
        for invented in ["kBend", "kAsym", "kRing", "kPD", "kFM", "kAM"] {
            let data = serde_json::json!({
                "Oscillator0": {
                    "WTOsc0": {
                        "plainParams": { "kParamWarpMenu": invented, "kParamWarp": 0.5 }
                    }
                }
            });
            let patch = synthetic_preset(data).to_synth_patch(None);
            assert_eq!(patch.oscillator_a_warp_mode, WarpMode::Off, "{invented}");
        }
        // Absent warp keys leave the engine default (Off, zero intensity).
        let patch = synthetic_preset(serde_json::json!({
            "Oscillator0": { "WTOsc0": { "plainParams": {} } }
        }))
        .to_synth_patch(None);
        assert_eq!(patch.oscillator_a_warp_mode, WarpMode::Off);
        assert_eq!(patch.oscillator_a_warp_amount, 0.0);
        assert_eq!(patch.oscillator_a_warp_var, 0.0);
        assert_eq!(patch.oscillator_a_warp2_mode, WarpMode::Off);
    }

    #[test]
    fn maps_per_oscillator_pan_to_the_signed_engine_range() {
        let data = serde_json::json!({
            "Oscillator0": { "plainParams": { "kParamPan": -25.0 } },
            "Oscillator1": {
                "WTOsc1": { "plainParams": {} },
                "plainParams": { "kParamEnable": 1.0, "kParamPan": 50.0 }
            },
            "Oscillator2": {
                "WTOsc2": { "plainParams": {} },
                "plainParams": { "kParamEnable": 1.0, "kParamPan": -50.0 }
            },
        });
        let patch = synthetic_preset(data).to_synth_patch(None);
        assert!((patch.oscillator_a_pan + 0.5).abs() < 1e-12);
        assert!((patch.oscillator_b_pan - 1.0).abs() < 1e-12);
        assert!((patch.oscillator_c_pan + 1.0).abs() < 1e-12);

        let centred = synthetic_preset(serde_json::json!({
            "Oscillator0": { "plainParams": {} }
        }))
        .to_synth_patch(None);
        assert_eq!(centred.oscillator_a_pan, 0.0);
        assert_eq!(centred.oscillator_b_pan, 0.0);
        assert_eq!(centred.oscillator_c_pan, 0.0);
    }

    fn write_test_wav(path: &std::path::Path, shape: fn(f64) -> f64) {
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 44_100,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut writer = hound::WavWriter::create(path, spec).unwrap();
        for index in 0..64 {
            let phase = index as f64 / 64.0;
            writer
                .write_sample((shape(phase) * 30_000.0) as i16)
                .unwrap();
        }
        writer.finalize().unwrap();
    }

    fn wavetable_preset(paths: [&str; 3]) -> Value {
        let mut oscillators = serde_json::Map::new();
        for (index, path) in paths.into_iter().enumerate() {
            let mut mode = serde_json::Map::new();
            mode.insert("plainParams".into(), serde_json::json!({}));
            mode.insert("relativePathToWT".into(), Value::String(path.into()));
            let mut oscillator = serde_json::Map::new();
            oscillator.insert(
                "plainParams".into(),
                serde_json::json!({
                    "kParamEnable": 1.0,
                    "kParamVolume": 0.8,
                    "kParamPan": 0.0
                }),
            );
            oscillator.insert(format!("WTOsc{index}"), Value::Object(mode));
            oscillators.insert(format!("Oscillator{index}"), Value::Object(oscillator));
        }
        Value::Object(oscillators)
    }

    #[test]
    fn playable_import_refuses_named_asset_failures_and_preserves_modulated_tables() {
        use oc_synth_core::synth::PreparedSynthPatch;

        let directory = oc_test_support::temp_dir("playable-import", "named-assets");
        let mut table = wavetable_preset(["tone.wav", "tone.wav", "tone.wav"]);
        table["Oscillator0"]["plainParams"]["kParamVolume"] = serde_json::json!(0.0);
        table["Oscillator1"]["plainParams"]["kParamEnable"] = serde_json::json!(0.0);
        table["Oscillator2"]["plainParams"]["kParamEnable"] = serde_json::json!(0.0);
        table["ModSlot2"] = serde_json::json!({
            "source": [6, 0], "destModuleTypeString": "Oscillator",
            "destModuleID": 0, "destModuleParamName": "kParamVolume",
            "plainParams": { "kParamAmount": 65.0 }
        });
        let table = synthetic_preset(table);
        let sample = synthetic_preset(serde_json::json!({
            "Oscillator0": {
                "plainParams": { "kParamType": "kOsc_Sample", "kParamVolume": 0.5 },
                "SampleOsc0": { "samplePath": "", "samplePathRelative": "tone.wav" }
            }
        }));
        let path = directory.join("tone.wav");
        for preset in [&table, &sample] {
            let error = preset
                .to_playable_synth_patch(Some(&directory))
                .err()
                .unwrap();
            assert!(error.contains("tone.wav"), "{error}");
        }
        std::fs::write(&path, b"bad audio").unwrap();
        assert!(table.to_playable_synth_patch(Some(&directory)).is_err());
        let patch = sample.to_playable_synth_patch(Some(&directory)).unwrap();
        assert!(matches!(
            PreparedSynthPatch::try_new(patch).err(),
            Some(oc_synth_core::synth::SynthSourcePreparationError::Sampler(error))
                if error.contains("tone.wav")
        ));

        write_test_wav(&path, |phase| (std::f64::consts::TAU * phase).sin());
        let patch = table.to_playable_synth_patch(Some(&directory)).unwrap();
        assert!(patch.custom_wavetable.is_some());
        let patch = sample.to_playable_synth_patch(Some(&directory)).unwrap();
        assert!(PreparedSynthPatch::try_new(patch).is_ok());
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn imports_distinct_wavetables_per_oscillator() {
        let dir = std::env::temp_dir().join(format!(
            "opencompose-preset-wavetables-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let sine = |phase: f64| (std::f64::consts::TAU * phase).sin();
        let square = |phase: f64| if phase < 0.5 { 1.0 } else { -1.0 };
        let saw = |phase: f64| phase * 2.0 - 1.0;
        write_test_wav(&dir.join("a.wav"), sine);
        write_test_wav(&dir.join("b.wav"), square);
        write_test_wav(&dir.join("c.wav"), saw);

        let preset = synthetic_preset(wavetable_preset(["a.wav", "b.wav", "c.wav"]));
        let patch = preset.to_synth_patch(Some(&dir));
        assert!(patch.custom_wavetable.is_some());
        assert!(patch.oscillator_b_wavetable.is_some());
        assert!(patch.oscillator_c_wavetable.is_some());

        let render = |mut patch: SynthPatch| {
            patch.oscillator_a_level = 0.0;
            patch.oscillator_c_level = 0.0;
            patch.oscillator_b_level = 0.9;
            patch.oscillator_b_waveform = Waveform::Wavetable;
            patch.oscillator_a_waveform = Waveform::Wavetable;
            patch.unison_voices = 1;
            let mut synth = oc_synth_core::synth::OpenSynth::new(patch);
            synth.note_on(0, 60, 100);
            (0..2_048)
                .flat_map(|_| synth.next_stereo(48_000))
                .collect::<Vec<_>>()
        };
        let imported = render(patch.clone());
        let mut fallback = patch.clone();
        fallback.oscillator_b_wavetable = None;
        assert_ne!(
            imported,
            render(fallback),
            "oscillator B must use its own wavetable instead of A's"
        );

        // Identical paths stay on the shared A table and must render the same
        // as an explicit copy of that table.
        let shared = synthetic_preset(wavetable_preset(["a.wav", "a.wav", "a.wav"]))
            .to_synth_patch(Some(&dir));
        assert!(shared.oscillator_b_wavetable.is_none());
        let table = shared.custom_wavetable.clone().unwrap();
        let mut explicit = shared.clone();
        explicit.oscillator_b_wavetable = Some(table);
        assert_eq!(render(shared), render(explicit));

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The fixture stores A and B wavetable paths at the mode-object root. This
    /// also guards the older bug where the importer looked inside `plainParams`
    /// and silently never loaded a table.
    #[test]
    fn multisample_osc_maps_to_a_real_sampler_layer() {
        let dir = std::env::temp_dir().join(format!(
            "opencompose-preset-multisample-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let samples = dir.join("Multisamples/Factory/Synth/Samples");
        std::fs::create_dir_all(&samples).unwrap();
        write_test_wav(&samples.join("tone.wav"), |phase| {
            (std::f64::consts::TAU * phase * 4.0).sin()
        });
        let sfz = "<group> amp_veltrack=50 ampeg_release=1.5\n\
<region> lokey=0 hikey=127 pitch_keycenter=60 loop_mode=loop_continuous loop_start=0 loop_end=32 sample=Samples/tone.wav\n";
        let data = serde_json::json!({
            "Macro0": { "plainParams": { "kParamValue": 1.0 } },
            "ModSlot0": {
                "source": [25, 0],
                "destModuleTypeString": "MultiSampleOsc",
                "destModuleID": 1,
                "destModuleParamName": "kParamFine",
                "plainParams": { "kParamAmount": 50.0 }
            },
            "Oscillator1": {
                "plainParams": {
                    "kParamEnable": 1.0,
                    "kParamType": "kOsc_MultiSample",
                    "kParamVolume": 0.4,
                    "kParamOctave": -1.0,
                    "kParamFine": 50.0
                },
                "MultiSampleOsc1": {
                    "embedded_sfz": sfz,
                    "sfzPathRelative": "Factory/Synth/Pad.sfz"
                },
                "WTOsc1": { "plainParams": "default" }
            }
        });
        let patch = synthetic_preset(data).to_synth_patch(Some(&dir));
        // B's level is applied to its tagged sample layer by OpenSynth.
        assert_eq!(patch.oscillator_b_level, 0.4);
        assert_eq!(patch.oscillator_b_waveform, Waveform::Square);
        let sampler = patch.sampler.as_ref().expect("sampler layer");
        assert!(!sampler.mono, "retain stereo multisample regions");
        assert_eq!(sampler.regions.len(), 1);
        let region = &sampler.regions[0];
        assert_eq!(region.oscillator_slot, Some(OscillatorSlot::B));
        assert_eq!(region.gain, MULTISAMPLE_LEVEL_GAIN);
        assert_eq!(sampler.velocity_curve, VelocityCurve::Preset);
        assert!((region.tune_cents - (-1150.0)).abs() < 1e-9);
        assert_eq!(region.loop_mode, LoopMode::LoopContinuous);
        assert!((region.ampeg.release - 1.5).abs() < 1e-9);
        assert!(region.sample.is_file());

        assert_eq!(patch.mod_routes.len(), 1);
        assert_eq!(
            patch.mod_routes[0].destination,
            ModDestination::OscillatorBFineTune
        );
        assert_eq!(patch.mod_routes[0].amount, 0.5);
        let mut patch = patch;
        patch.macros[0] = 1.0;
        let mut baked = patch.clone();
        baked.mod_routes.clear();
        baked.sampler.as_mut().unwrap().regions[0].tune_cents += 50.0;
        let render = |patch| {
            let mut synth = oc_synth_core::synth::OpenSynth::new_with_tempo(patch, 120.0);
            synth.note_on(0, 60, 100);
            (0..512)
                .flat_map(|_| synth.next_stereo(44_100))
                .collect::<Vec<_>>()
        };
        let actual = render(patch);
        assert!(actual.iter().any(|sample| sample.abs() > 0.001));
        assert!(
            actual
                .iter()
                .zip(render(baked))
                .all(|(a, b)| (a - b).abs() < 1e-6)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unavailable_path_source_names_the_lfo_in_the_import_review() {
        let preset = synthetic_preset(json!({
            "LFO0": { "plainParams": { "kParamType": "Lorenz" } },
            "ModSlot0": {
                "source": [39, 0], "destModuleTypeString": "Oscillator",
                "destModuleID": 0, "destModuleParamName": "kParamVolume",
                "plainParams": { "kParamAmount": 100.0 }
            },
            "ModSlot1": {
                "source": [6, 40], "destModuleTypeString": "Oscillator",
                "destModuleID": 0, "destModuleParamName": "kParamVolume",
                "plainParams": { "kParamAmount": 100.0 }
            }
        }));
        let mut diagnostics = ImportDiagnostics::default();
        let patch = preset.to_synth_patch_diagnosed(None, &mut diagnostics);
        assert!(patch.mod_routes.is_empty());
        for (class, lane) in [("mod-source:39", 1), ("mod-aux-source:40", 2)] {
            assert!(diagnostics.warnings().iter().any(|warning| {
                warning.class == class
                    && warning
                        .message
                        .contains(&format!("geometric path on LFO {lane}"))
            }));
        }
    }

    #[test]
    fn modulation_output_scaling_applies_before_asset_demand() {
        let route = |output| {
            json!({
                "source": [16, 0], "destModuleTypeString": "SampleOsc",
                "destModuleID": 0, "destModuleParamName": "kParamVolume",
                "plainParams": { "kParamAmount": 80.0, "kParamOut": output }
            })
        };
        assert_eq!(modulation_amount(&route(None)), Some(0.8));
        assert_eq!(modulation_amount(&route(Some(25.0))), Some(0.2));
        assert!(VoiceModulation::from_row(&route(Some(0.0))).is_none());
    }

    #[test]
    fn path_outputs_shape_oscillator_gain_with_velocity_and_amp_envelope() {
        let data = json!({
            "Oscillator0": { "plainParams": { "kParamVolume": 0.0 } },
            "Env0": { "plainParams": { "kParamAttack": 0.01, "kParamRelease": 0.01 } },
            "LFO0": {
                "plainParams": { "kParamType": "Path", "kParamRate": 2.0 },
                "pathData": {
                    "isOpen": false, "numPoints": 2,
                    "xVals": [0.8, 0.8], "yVals": [0.75, 0.75],
                    "curveVals": [0.0, 0.0]
                }
            },
            "ModSlot0": {
                "source": [39, 6], "destModuleTypeString": "Oscillator",
                "destModuleID": 0, "destModuleParamName": "kParamVolume",
                "plainParams": {
                    "kParamAmount": 100.0, "kParamBipolar": 1.0,
                    "kParamMainCurveData": 1.0, "kParamAuxCurveData": 1.0
                },
                "flex": [
                    { "numPoints": 1, "xVals": [0.0, 1.0], "yVals": [1.0, 0.0] },
                    { "numPoints": 1, "xVals": [0.0, 1.0], "yVals": [0.0, 1.0] }
                ]
            }
        });
        let render = |patch, velocity| {
            let mut synth = oc_synth_core::synth::OpenSynth::new(patch);
            synth.note_on(0, 60, velocity);
            (0..1600)
                .map(|frame| {
                    if frame == 800 {
                        synth.note_off(0, 60);
                    }
                    synth.next_stereo(48_000)
                })
                .collect::<Vec<_>>()
        };
        let rms = |frames: &[[f32; 2]]| {
            (frames
                .iter()
                .flatten()
                .map(|&sample| (sample as f64).powi(2))
                .sum::<f64>()
                / (frames.len() * 2) as f64)
                .sqrt()
        };
        let assert_gain = |patch: &SynthPatch, velocity, gain| {
            let actual = render(patch.clone(), velocity);
            let mut baked = patch.clone();
            baked.mod_routes.clear();
            baked.oscillator_a_level = gain;
            let expected = render(baked, velocity);
            assert!(rms(&actual[480..800]) > 1e-4);
            assert!(rms(&actual[..80]) < rms(&actual[480..800]) * 0.4);
            assert!(rms(&actual[1280..]) < 1e-6);
            for (actual, expected) in actual.iter().flatten().zip(expected.iter().flatten()) {
                assert!((actual - expected).abs() < 1e-6, "{actual} != {expected}");
            }
            actual
        };

        let patch = synthetic_preset(data.clone()).to_synth_patch(None);
        assert_eq!(patch.oscillator_a_level, 0.0);
        assert_eq!(patch.mod_routes[0].source, ModSource::LfoY);
        assert_eq!(patch.mod_routes[0].auxiliary, Some(ModSource::Lfo));
        assert_gain(&patch, 127, ((0.75f64 - 0.5) * (1.0 - 0.8)).powi(2));

        let mut data = data;
        data["ModSlot0"]["source"][1] = json!(16);
        data["ModSlot0"]["plainParams"]["kParamAuxCurveData"] = json!(0.0);
        let patch = synthetic_preset(data).to_synth_patch(None);
        let loud = assert_gain(&patch, 127, (0.75f64 - 0.5).powi(2));
        let quiet = assert_gain(&patch, 64, ((0.75f64 - 0.5) * 64.0 / 127.0).powi(2));
        let ratio = rms(&quiet[480..800]) / rms(&loud[480..800]);
        assert!((ratio - (64.0f64 / 127.0).powi(2)).abs() < 1e-4);
    }

    #[test]
    fn import_noise_sample_resolves_scoped_media_and_rejects_escape_paths() {
        let folder = oc_test_support::temp_dir("opencompose-synth-import", "noise-media");
        let tables = folder.join("Tables");
        let sample_dir = folder.join("Samples/Factory Non-Tonal/Noises/Attacks");
        std::fs::create_dir_all(&tables).unwrap();
        std::fs::create_dir_all(&sample_dir).unwrap();
        let sample = sample_dir.join("hit.wav");
        write_test_wav(&sample, |_| 0.5);
        let mut data = json!({
            "Oscillator3": {
                "plainParams": {"kParamEnable": 1.0, "kParamVolume": 0.0, "kParamPitchTrack": 1.0},
                "NoiseOsc3": {
                    "plainParams": {"kParamOneShot": 1.0, "kParamColor": 0.625},
                    "relativePathToNoiseSample": "/Attacks/hit.wav"
                }
            },
            "Macro0": {"plainParams": {"kParamValue": 100.0}},
            "ModSlot0": {
                "source": [25, 0], "destModuleTypeString": "NoiseOsc",
                "destModuleID": 3, "destModuleParamName": "kParamVolume",
                "plainParams": {"kParamAmount": 100.0}
            }
        });
        let loaded = synthetic_preset(data.clone())
            .to_playable_synth_patch(Some(&tables))
            .unwrap();
        let settings = loaded.noise_sample.unwrap();
        assert_eq!(settings.sample, sample.canonicalize().unwrap());
        assert!(settings.one_shot && settings.track_pitch);
        assert_eq!(settings.tune_cents, 1200.0);
        for (relative, file) in [
            ("../Drum/hit.wav", "Samples/Factory Non-Tonal/Drum/hit.wav"),
            ("../../Factory/hit.wav", "Samples/Factory/hit.wav"),
            (
                "../../../Multisamples/Factory/hit.wav",
                "Multisamples/Factory/hit.wav",
            ),
            (r"..\Drum\hit.wav", "Samples/Factory Non-Tonal/Drum/hit.wav"),
        ] {
            let sample = folder.join(file);
            std::fs::create_dir_all(sample.parent().unwrap()).unwrap();
            write_test_wav(&sample, |_| 0.5);
            assert_eq!(
                noise_sample_path(relative, Some(&tables)),
                Some(sample.canonicalize().unwrap()),
                "{relative}"
            );
        }
        write_test_wav(&tables.join("outside.wav"), |_| 0.5);
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(tables.join("outside.wav"), sample_dir.join("alias.wav"))
                .unwrap();
            std::os::unix::fs::symlink(&sample, tables.join("alias.wav")).unwrap();
        }
        for path in [
            "../Samples/Factory Non-Tonal/Noises/Attacks/hit.wav",
            "//Attacks/hit.wav",
            "alias.wav",
            "Attacks/alias.wav",
            "../../../Tables/outside.wav",
            "../../../../Samples/Factory/hit.wav",
        ] {
            data["Oscillator3"]["NoiseOsc3"]["relativePathToNoiseSample"] = json!(path);
            let preset = synthetic_preset(data.clone());
            assert!(
                preset.to_playable_synth_patch(Some(&tables)).is_err(),
                "{path}"
            );
            let mut diagnostics = ImportDiagnostics::default();
            let patch = preset.to_synth_patch_diagnosed(Some(&tables), &mut diagnostics);
            assert!(patch.noise_sample.is_none());
            assert!(
                !patch
                    .mod_routes
                    .iter()
                    .any(|route| route.destination == ModDestination::NoiseLevel)
            );
            assert!(
                diagnostics
                    .warnings()
                    .iter()
                    .any(|warning| warning.class == "noise-sample:media")
            );
        }
    }

    #[test]
    fn import_noise_and_sub_pan_routes_preserve_source_scope_and_pcm() {
        let render = |patch, velocity| {
            let mut synth = oc_synth_core::synth::OpenSynth::new(patch);
            synth.note_on(0, 60, velocity);
            (0..1024)
                .map(|_| synth.next_stereo(48_000))
                .collect::<Vec<_>>()
        };
        for (slot, family, destination) in [
            (3, "NoiseOsc", ModDestination::NoisePan),
            (4, "SubOsc", ModDestination::SubPan),
        ] {
            for destination_family in ["Oscillator", family] {
                let mut data = json!({
                    "Oscillator0": {"plainParams": {"kParamEnable": 0.0}},
                    "Macro0": {"plainParams": {"kParamValue": 100.0}},
                    "ModSlot0": {
                        "source": [25, 16], "destModuleTypeString": destination_family,
                        "destModuleID": slot, "destModuleParamName": "kParamPan",
                        "plainParams": {"kParamAmount": 100.0},
                    }
                });
                data[format!("Oscillator{slot}")] = json!({
                    "plainParams": {"kParamEnable": 1.0, "kParamVolume": 0.5}
                });
                let mut diagnostics = ImportDiagnostics::default();
                let patch =
                    synthetic_preset(data.clone()).to_synth_patch_diagnosed(None, &mut diagnostics);
                assert_eq!(patch.mod_routes.len(), 1);
                assert_eq!(patch.mod_routes[0].destination, destination);
                assert_eq!(patch.mod_routes[0].auxiliary, Some(ModSource::Velocity));
                let output = render(patch.clone(), 127);
                assert!(output.iter().all(|[left, _]| *left == 0.0));
                assert!(output.iter().any(|[_, right]| right.abs() > 0.001));

                data.as_object_mut().unwrap().remove("ModSlot0");
                data[format!("Oscillator{slot}")]["plainParams"]["kParamPan"] = json!(50.0);
                let expected = render(synthetic_preset(data.clone()).to_synth_patch(None), 127);
                assert_eq!(output, expected);
                data[format!("Oscillator{slot}")]["plainParams"]["kParamPan"] =
                    json!(50.0 * 64.0 / 127.0);
                let expected = render(synthetic_preset(data).to_synth_patch(None), 64);
                let scaled = render(patch, 64);
                assert_eq!(scaled, expected);
                assert!(scaled.iter().any(|[left, _]| left.abs() > 0.001));
            }
        }
    }

    #[test]
    fn source_volume_routes_raise_zero_faders_only_on_enabled_sources() {
        for slot in 0..5 {
            for state in [None, Some(false), Some(true)] {
                let mut data = json!({
                    "Macro0": { "plainParams": { "kParamValue": 100.0 } },
                    "ModSlot0": {
                        "source": [25, 0], "destModuleTypeString": "Oscillator",
                        "destModuleID": slot, "destModuleParamName": "kParamVolume",
                        "plainParams": { "kParamAmount": 50.0 }
                    }
                });
                for other in 0..5 {
                    if other != slot {
                        data[format!("Oscillator{other}")] =
                            json!({ "plainParams": { "kParamEnable": 0.0 } });
                    }
                }
                let mut params = json!({ "kParamVolume": 0.0 });
                if let Some(on) = state {
                    params["kParamEnable"] = json!(if on { 1.0 } else { 0.0 });
                }
                data[format!("Oscillator{slot}")] = json!({ "plainParams": params });
                let patch = synthetic_preset(data).to_synth_patch(None);
                let enabled = state.unwrap_or(slot == 0);
                assert_eq!(patch.mod_routes.len(), usize::from(enabled), "slot {slot}");
                let mut synth = oc_synth_core::synth::OpenSynth::new(patch);
                synth.note_on(0, 60, 96);
                let audible = (0..1024)
                    .map(|_| synth.next_stereo(48_000))
                    .any(|[left, right]| left.abs().max(right.abs()) > 1e-5);
                assert_eq!(audible, enabled, "slot {slot}, enable {state:?}");
            }
        }
    }

    #[test]
    fn sample_volume_route_can_raise_its_own_zero_level_layer() {
        let directory = oc_test_support::temp_dir("opencompose-synth-import", "sample-level");
        write_test_wav(&directory.join("sample.wav"), |_| 0.5);
        let data = json!({
            "Oscillator0": {
                "plainParams": {
                    "kParamType": "kOsc_Sample", "kParamVolume": 0.0, "kParamPan": -50.0,
                },
                "SampleOsc0": { "samplePathRelative": "sample.wav" },
            },
            "Oscillator1": {
                "plainParams": {
                    "kParamType": "kOsc_Sample", "kParamEnable": 1.0,
                    "kParamVolume": 0.25, "kParamPan": 50.0,
                },
                "SampleOsc1": { "samplePathRelative": "sample.wav" },
            },
            "Macro0": { "plainParams": { "kParamValue": 100.0 } },
            "ModSlot0": {
                "source": [25, 26], "destModuleTypeString": "SampleOsc",
                "destModuleID": 0, "destModuleParamName": "kParamVolume",
                "plainParams": { "kParamAmount": 25.0, "kParamAuxInverted": 1.0 },
            },
        });
        let mut diagnostics = ImportDiagnostics::default();
        let mapped = synthetic_preset(data.clone())
            .to_synth_patch_diagnosed(Some(&directory), &mut diagnostics);
        let sampler = mapped.sampler.as_ref().unwrap();
        assert_eq!(sampler.oscillator_slots(), [true, true, false]);
        assert_eq!(mapped.oscillator_a_level, 0.0);
        assert_eq!(mapped.oscillator_b_level, 0.25);
        assert_eq!(mapped.mod_routes.len(), 1);
        assert_eq!(
            mapped.mod_routes[0].destination,
            ModDestination::OscillatorALevel
        );
        assert_eq!(mapped.mod_routes[0].amount, 0.25);
        assert_eq!(sampler.regions[0].pan, 0.0);
        assert_eq!(sampler.regions[1].pan, 0.0);
        assert_eq!(mapped.oscillator_a_pan, -1.0);
        assert_eq!(mapped.oscillator_b_pan, 1.0);
        assert!(
            !diagnostics
                .warnings()
                .iter()
                .any(|finding| finding.class.ends_with("zero-level-modulation"))
        );

        let mut missing = data.clone();
        missing["Oscillator0"]["SampleOsc0"]["samplePathRelative"] = json!("unavailable.wav");
        let error = synthetic_preset(missing)
            .to_playable_synth_patch(Some(&directory))
            .err()
            .unwrap();
        assert!(error.contains("unavailable.wav"), "{error}");

        let mut muted_data = data.clone();
        muted_data["ModSlot0"]["plainParams"]["kParamAmount"] = json!(-25.0);
        let mut diagnostics = ImportDiagnostics::default();
        let muted = synthetic_preset(muted_data)
            .to_synth_patch_diagnosed(Some(&directory), &mut diagnostics);
        assert_eq!(
            muted.sampler.as_ref().unwrap().oscillator_slots(),
            [false, true, false]
        );
        assert!(muted.mod_routes.is_empty());
        assert!(
            diagnostics
                .warnings()
                .iter()
                .any(|finding| finding.class == "sample:oscillator A:zero-level-modulation")
        );

        let render = |patch| {
            let mut synth = oc_synth_core::synth::OpenSynth::new(patch);
            synth.note_on(0, 60, 127);
            (0..64)
                .map(|_| synth.next_stereo(44_100))
                .collect::<Vec<_>>()
        };
        let mut swept = data.clone();
        swept["ModSlot1"] = json!({
            "source":[25,0], "destModuleTypeString":"SampleOsc",
            "destModuleID":0, "destModuleParamName":"kParamPan",
            "plainParams":{"kParamAmount":100.0}
        });
        let swept = synthetic_preset(swept).to_synth_patch(Some(&directory));
        assert!(
            swept
                .mod_routes
                .iter()
                .any(|m| m.destination == ModDestination::OscillatorAPan)
        );
        let sweep = render(swept);
        let original = render(muted);
        let modulated = render(mapped);
        assert_ne!(sweep, modulated);
        assert!(modulated.iter().any(|&[left, _]| left.abs() > 1e-4));
        assert!(original.iter().all(|&[left, _]| left == 0.0));
        assert!(original.iter().any(|&[_, right]| right.abs() > 1e-4));
        assert!(
            original
                .iter()
                .zip(&modulated)
                .all(|(before, after)| before[1] == after[1])
        );
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn granular_oscillator_is_silent_without_a_file_backed_sample() {
        let data = serde_json::json!({
            "Oscillator0": {
                "plainParams": {
                    "kParamEnable": 1.0,
                    "kParamType": "kOsc_Granular",
                    "kParamVolume": 0.8
                },
                "GranularOsc0": {
                    "plainParams": { "kParamGrainSize": 0.5 }
                },
                "WTOsc0": { "plainParams": "default" }
            }
        });
        let mut diagnostics = ImportDiagnostics::default();
        let patch = synthetic_preset(data).to_synth_patch_diagnosed(None, &mut diagnostics);
        assert_eq!(patch.oscillator_a_level, 0.0);
        assert!(patch.sampler.is_none());
        assert!(patch.granular[0].is_none());
        assert!(
            diagnostics
                .warnings()
                .iter()
                .any(|warning| warning.class == "oscillator:GranularOsc")
        );
    }

    fn source_content_root(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "opencompose-preset-source-{label}-{}",
            std::process::id()
        ));
        let samples = dir.join("Samples").join("Factory").join("Granular");
        std::fs::create_dir_all(&samples).unwrap();
        write_test_wav(&samples.join("tone.wav"), |phase| {
            (std::f64::consts::TAU * phase).sin()
        });
        dir
    }

    #[test]
    fn maps_a_granular_module_onto_the_grain_engine() {
        let dir = source_content_root("granular");
        let data = serde_json::json!({
            "Oscillator0": {
                "plainParams": {
                    "kParamEnable": 1.0,
                    "kParamType": "kOsc_Granular",
                    "kParamVolume": 0.8
                },
                "GranularOsc0": {
                    "samplePath": "  ",
                    "samplePathRelative": "Factory/Granular/tone.wav",
                    "baseNote": 48,
                    "sampleRate": 44_100,
                    "trimHead": 22_050,
                    "numFrames": 44_100,
                    "plainParams": {
                        "kParamDensity": 120.0,
                        "kParamGrainLength": 0.05,
                        "kParamWindowShape": "kWindowBlackmanHarris",
                        "kParamWindowParam": 70.0,
                        "kParamWindowSkew": -50.0,
                        "kParamRandomOffset": 25.0,
                        "kParamRandomGrainLength": 40.0,
                        "kParamRandomPitch": 2.0,
                        "kParamRandomDir": 30.0,
                        "kParamRandomPan": 60.0,
                        "kParamRandomGain": 20.0,
                        "kParamWarpMenu": "kDistTube"
                    }
                },
                "WTOsc0": { "plainParams": "default" }
            }
        });
        let mut diagnostics = ImportDiagnostics::default();
        let patch = synthetic_preset(data).to_synth_patch_diagnosed(Some(&dir), &mut diagnostics);
        assert_eq!(patch.oscillator_a_waveform, Waveform::Granular);
        assert_eq!(patch.oscillator_a_level, 0.8);
        let granular = patch.granular[0].as_ref().expect("granular patch");
        assert!(granular.sample.ends_with("Factory/Granular/tone.wav"));
        assert_eq!(granular.root_note, 48.0);
        assert_eq!(granular.position, 0.5);
        assert_eq!(granular.density, 120.0);
        assert_eq!(granular.grain_length, 0.05);
        assert_eq!(granular.window, GrainWindow::BlackmanHarris);
        assert!((granular.window_param - 0.7).abs() < 1.0e-9);
        assert!((granular.window_skew + 0.5).abs() < 1.0e-9);
        assert!((granular.random_offset - 0.25).abs() < 1.0e-9);
        assert!((granular.random_length - 0.4).abs() < 1.0e-9);
        assert_eq!(granular.random_pitch, 2.0);
        assert!((granular.random_direction - 0.3).abs() < 1.0e-9);
        assert!((granular.random_pan - 0.6).abs() < 1.0e-9);
        assert!((granular.random_gain - 0.2).abs() < 1.0e-9);
        assert!(
            diagnostics
                .warnings()
                .iter()
                .any(|warning| warning.class == "granular:warp")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn maps_a_spectral_module_onto_the_stft_engine() {
        let dir = source_content_root("spectral");
        let data = serde_json::json!({
            "Oscillator1": {
                "plainParams": {
                    "kParamEnable": 1.0,
                    "kParamType": "kOsc_Spectral",
                    "kParamVolume": 0.6
                },
                "SpectralOsc1": {
                    "samplePathRelative": "Factory/Granular/tone.wav",
                    "baseNote": 60,
                    "plainParams": {
                        "kParamWarpMenu": "kSpectralComb",
                        "kParamWarp": 0.6,
                        "kParamWarpMenu2": "kMirror",
                        "kParamWarp2": 0.4,
                        "kParamSpecFltShift": -12.0,
                        "kParamSpecFltWetDry": 50.0,
                        "kParamFreqLo": 200.0,
                        "kParamFreqHi": 8_000.0,
                        "kParamPhaseLock": 1.0,
                        "kParamTransients": 1.0,
                        "kParamLoHiIsSmooth": 1.0
                    }
                },
                "WTOsc1": { "plainParams": "default" }
            }
        });
        let patch = synthetic_preset(data).to_synth_patch(Some(&dir));
        assert_eq!(patch.oscillator_b_waveform, Waveform::Spectral);
        assert_eq!(patch.oscillator_b_level, 0.6);
        let spectral = patch.spectral[1].as_ref().expect("spectral patch");
        assert!(spectral.sample.ends_with("Factory/Granular/tone.wav"));
        assert_eq!(spectral.root_note, 60.0);
        assert_eq!(spectral.warp, SpectralWarp::Comb);
        assert_eq!(spectral.morph, 0.6);
        assert_eq!(spectral.warp2, SpectralWarp::Mirror);
        assert_eq!(spectral.morph2, 0.4);
        assert!((spectral.bend + 12.0).abs() < 1.0e-9);
        assert!((spectral.filter_mix - 0.5).abs() < 1.0e-9);
        assert_eq!(spectral.low_hz, 200.0);
        assert_eq!(spectral.high_hz, 8_000.0);
        assert_eq!(spectral.phase_lock, 1.0);
        assert!(spectral.transients);
        assert!(spectral.band_smooth);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unmappable_spectral_warp_warns_once_and_stays_off() {
        let dir = source_content_root("spectral-warp");
        let data = serde_json::json!({
            "Oscillator0": {
                "plainParams": {
                    "kParamEnable": 1.0,
                    "kParamType": "kOsc_Spectral",
                    "kParamVolume": 0.6
                },
                "SpectralOsc0": {
                    "samplePathRelative": "Factory/Granular/tone.wav",
                    "plainParams": { "kParamWarpMenu": "kDistTube", "kParamWarp": 0.9 }
                },
                "WTOsc0": { "plainParams": "default" }
            }
        });
        let mut diagnostics = ImportDiagnostics::default();
        let patch = synthetic_preset(data).to_synth_patch_diagnosed(Some(&dir), &mut diagnostics);
        let spectral = patch.spectral[0].as_ref().expect("spectral patch");
        assert_eq!(spectral.warp, SpectralWarp::Off);
        assert_eq!(spectral.morph, 0.0);
        let warnings: Vec<_> = diagnostics
            .warnings()
            .iter()
            .filter(|warning| warning.class == "spectral:warp:kDistTube")
            .collect();
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0].count, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn source_modulation_destinations_map_by_oscillator() {
        assert_eq!(
            mod_destination("GranularOsc", 1, "kParamDensity"),
            Some(ModDestination::SourceDensityB)
        );
        assert_eq!(
            mod_destination("SpectralOsc", 2, "kParamWarp"),
            Some(ModDestination::SourceMorphC)
        );
        assert_eq!(
            mod_destination("SpectralOsc", 2, "kParamWarp2"),
            Some(ModDestination::Warp2AmountC)
        );
        assert_eq!(
            mod_destination("SpectralOsc", 0, "kParamSpecFltShift"),
            Some(ModDestination::SourceBendA)
        );
    }

    #[test]
    fn maps_the_main_fx_rack_and_ignores_unsent_bus_racks() {
        let data = serde_json::json!({
            "FXRack0": {
                "FX": [
                    {
                        "type": 0,
                        "FXDistortion": {
                            "plainParams": {
                                "kParamDrive": 50.0,
                                "kParamFreq": 0.5,
                                "kParamWet": 80.0,
                                "kParamMode": 2
                            }
                        }
                    },
                    {
                        "type": 5,
                        "FXComp": {
                            "plainParams": {
                                "kParamAttack": 12.0,
                                "kParamRelease": 200.0,
                                "kParamRatio": 3.0
                            }
                        }
                    },
                    {
                        "type": 1,
                        "FXFilter": {
                            "plainParams": {
                                "kParamFreq": 0.5,
                                "kParamReso": 40.0,
                                "kParamType": "H12",
                                "kParamWet": 100.0
                            }
                        }
                    },
                    {
                        "type": 9,
                        "FXBode": { "plainParams": { "kParamFreq": 0.5 } }
                    }
                ]
            },
            "FXRack1": {
                "FX": [
                    {
                        "type": 4,
                        "FXDelay": {
                            "plainParams": {
                                "kParamTimeL": 0.125,
                                "kParamFeedback": 40.0,
                                "kParamWet": 25.0
                            }
                        }
                    },
                    {
                        "type": 10,
                        "FXReverb": {
                            "plainParams": {
                                "kParamSize": 60.0,
                                "kParamDamp": 30.0,
                                "kParamWidth": 90.0,
                                "kParamWet": 20.0
                            }
                        }
                    }
                ]
            },
            "FXRack2": {
                "FX": [
                    {
                        "type": 7,
                        "FXPhaser": {
                            "plainParams": {
                                "kParamRate": 0.75,
                                "kParamDepth": 60.0,
                                "kParamFeedback": 50.0,
                                "kParamWet": 50.0,
                                "kParamMode": 4
                            }
                        }
                    },
                    {
                        "type": 3,
                        "FXFlanger": {
                            "plainParams": {
                                "kParamRate": 0.25,
                                "kParamDepth": 80.0,
                                "kParamFeedback": 40.0,
                                "kParamWet": 60.0
                            }
                        }
                    }
                ]
            }
        });
        let patch = synthetic_preset(data).to_synth_patch(None);
        // Without a routing send, the bus racks are silent and must not be
        // appended to the main serial chain.
        assert_eq!(patch.fx.len(), 4);
        assert!(
            patch
                .fx
                .iter()
                .all(|fx| !matches!(fx.fx_type, SynthFxType::Delay | SynthFxType::Reverb))
        );
        assert_eq!(patch.fx[3].fx_type, SynthFxType::Bode);
        assert_eq!(patch.fx[0].fx_type, SynthFxType::Distortion);
        assert!((patch.fx[0].param("drive").unwrap() - 0.5).abs() < 1e-9);
        assert!((patch.fx[0].param("mix").unwrap() - 0.8).abs() < 1e-9);
        assert_eq!(patch.fx[1].fx_type, SynthFxType::Compressor);
        assert!((patch.fx[1].param("attack").unwrap() - 12.0).abs() < 1e-9);
        assert_eq!(patch.fx[2].fx_type, SynthFxType::Filter);
        assert!((patch.fx[2].param("cutoff").unwrap() - cutoff_hz(0.5)).abs() < 1e-9);
        assert!((patch.fx[2].param("resonance").unwrap() - 0.4).abs() < 1e-9);
        assert!((patch.fx[2].param("mode").unwrap() - 1.0).abs() < 1e-9);
        // The Bode module has no equivalent and must not be mapped to a random
        // effect; its raw parameters stay in the preset file.
        assert!(patch.fx.iter().all(|fx| fx.fx_type != SynthFxType::Drive));
        // Unmapped numeric the preset controls are retained on the module.
        assert!(
            patch.fx[1]
                .params
                .iter()
                .any(|(key, _)| key == "kParamRelease")
        );
        assert!(
            patch.fx[2]
                .params
                .iter()
                .any(|(key, _)| key == "kParamFreq")
        );
    }

    #[test]
    fn reverb_import_maps_the_fdn_controls_and_warns_once() {
        let data = serde_json::json!({
            "FXRack0": {
                "FX": [
                    {
                        "type": 6,
                        "FXReverb": {
                            "plainParams": {
                                "kParamSize": 60.0,
                                "kParamDamp": 30.0,
                                "kParamPreDelay": 0.05,
                                "kParamWidth": 90.0,
                                "kParamWet": 20.0,
                                "kParamType": "Hall",
                                "kParamFeedback": 50.0,
                                "kParamDelay": 40.0,
                                "kParamFreqB": 20.0,
                                "kParamFreqC": 30.0,
                                "kParamVintageScaleA": 10.0
                            }
                        }
                    },
                    {
                        "type": 6,
                        "FXReverb": {
                            "plainParams": {
                                "kParamSize": 40.0,
                                "kParamType": "Plate",
                                "kParamFeedback": 50.0
                            }
                        }
                    }
                ]
            }
        });
        let mut diagnostics = ImportDiagnostics::default();
        let patch = synthetic_preset(data).to_synth_patch_diagnosed(None, &mut diagnostics);
        assert_eq!(patch.fx.len(), 2);
        assert_eq!(patch.fx[0].fx_type, SynthFxType::Reverb);
        assert!((patch.fx[0].param("size").unwrap() - 0.6).abs() < 1e-9);
        assert!((patch.fx[0].param("damp").unwrap() - 0.3).abs() < 1e-9);
        assert!((patch.fx[0].param("predelay").unwrap() - 0.05).abs() < 1e-9);
        assert!((patch.fx[0].param("width").unwrap() - 0.9).abs() < 1e-9);
        assert!((patch.fx[0].param("mix").unwrap() - 0.2).abs() < 1e-9);
        assert!((patch.fx[0].param("feedback").unwrap() - 0.5).abs() < 1e-9);
        assert_eq!(patch.fx[0].param("mode"), Some(0.0));
        assert!((patch.fx[0].param("vintage").unwrap() - 0.1).abs() < 1e-9);
        assert!((patch.fx[1].param("size").unwrap() - 0.4).abs() < 1e-9);
        assert_eq!(patch.fx[1].param("mode"), Some(1.0));
        let warning = |class: &str| {
            diagnostics
                .warnings()
                .iter()
                .find(|warning| warning.class == class)
        };
        assert_eq!(warning("fx-param:reverb:kParamType").unwrap().count, 2);
        assert_eq!(warning("fx-param:reverb:kParamDelay").unwrap().count, 1);
        assert_eq!(
            diagnostics
                .warnings()
                .iter()
                .filter(|warning| warning.class.starts_with("fx-param:reverb:"))
                .count(),
            2
        );
    }

    #[test]
    fn imports_library_root_wavetables_noise_color_and_real_fx_keys() {
        let dir = source_content_root("step6-real-keys");
        let tables_dir = dir.join("Tables").join("Analog");
        std::fs::create_dir_all(&tables_dir).unwrap();
        let wt_path = tables_dir.join("Basic.wav");
        // Write a minimal valid 16-bit mono 2048-sample single-frame wavetable.
        let mut wav = Vec::new();
        let frames: u32 = 2048;
        let data_bytes = frames * 2;
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data_bytes).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&44_100u32.to_le_bytes());
        wav.extend_from_slice(&(44_100u32 * 2).to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_bytes.to_le_bytes());
        for i in 0..frames {
            let s = ((std::f64::consts::TAU * i as f64 / frames as f64).sin() * 16_000.0) as i16;
            wav.extend_from_slice(&s.to_le_bytes());
        }
        std::fs::write(&wt_path, wav).unwrap();
        let preset_path = dir.join("Presets").join("Factory").join("test.SerumPreset");
        std::fs::create_dir_all(preset_path.parent().unwrap()).unwrap();
        let inferred = infer_content_root(&preset_path).expect("inferred library root");
        assert_eq!(inferred, dir);

        let data = serde_json::json!({
            "Oscillator0": {
                "plainParams": { "kParamEnable": 1.0, "kParamType": "kOsc_Wavetable", "kParamVolume": 0.7 },
                "WTOsc0": { "relativePathToWT": "Analog/Basic.wav", "plainParams": {} }
            },
            "Oscillator3": {
                "plainParams": { "kParamEnable": 1.0, "kParamVolume": 0.2 },
                "NoiseOsc3": { "plainParams": { "kParamColor": 0.75 } }
            },
            "FXRack0": {
                "FX": [
                    { "type": 1, "FXDistortion": { "plainParams": { "kParamPrePost": 1.0, "kParamLPHP": 75.0, "kParamDrive": 40.0 } } },
                    { "type": 2, "FXHyperD": { "plainParams": { "kParamDimESize": 60.0, "kParamDimEWet": 30.0 } } },
                    { "type": 3, "FXPhaser": { "plainParams": { "kParamNumPoles": 8.0, "kParamFreq": 300.0 } } },
                    { "type": 5, "FXComp": { "plainParams": { "kParamThresh": 0.5 } } },
                    { "type": 6, "FXReverb": { "plainParams": { "kParamType": "kVintage", "kParamVintageScale": 40.0, "kParamPreDelay": 0.06, "kParamPreDelayBeatSync": 1.0 } } },
                    { "type": 12, "FXConv": { "plainParams": { "kParamDecay": 4.0 } } }
                ]
            },
            "ModSlot0": {
                "source": [25, 0],
                "destModuleTypeString": "FXComp",
                "destModuleID": 3,
                "destModuleParamName": "kParamThresh",
                "plainParams": { "kParamAmount": 50.0 }
            },
            "ModSlot1": {
                "source": [25, 0],
                "destModuleTypeString": "FXHyperD",
                "destModuleID": 1,
                "destModuleParamName": "kParamDimESize",
                "plainParams": { "kParamAmount": 40.0 }
            }
        });
        let mut diagnostics = ImportDiagnostics::default();
        let patch =
            synthetic_preset(data).to_synth_patch_diagnosed(Some(&inferred), &mut diagnostics);
        assert!(
            patch.custom_wavetable.is_some(),
            "inferred library root must resolve Tables/"
        );
        assert!((patch.noise_color - 0.75).abs() < 1e-9);
        assert_eq!(patch.fx[0].param("filter_pos"), Some(1.0));
        assert!((patch.fx[0].param("filter_shape").unwrap() - 0.75).abs() < 1e-9);
        assert_eq!(patch.fx[0].param("tone"), Some(0.0));
        assert!((patch.fx[1].param("dim_size").unwrap() - 0.6).abs() < 1e-9);
        assert_eq!(patch.fx[2].param("poles"), Some(8.0));
        assert_eq!(patch.fx[4].param("mode"), Some(2.0));
        assert!((patch.fx[4].param("vintage").unwrap() - 0.4).abs() < 1e-9);
        assert!(patch.fx[4].param("predelay_quarters").unwrap() > 0.0);
        assert_eq!(patch.fx[5].param("decay"), Some(1.0));
        assert_eq!(patch.fx_mod_routes.len(), 2);
        assert_eq!(
            patch.fx_mod_routes[0].parameter,
            FxParam::CompressorThreshold
        );
        assert_eq!(patch.fx_mod_routes[1].parameter, FxParam::DimSize);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fx_numeric_type_is_a_fallback_for_unknown_module_names() {
        let data = serde_json::json!({
            "FXRack0": {
                "FX": [{
                    "type": 4,
                    "FXSomethingNew": {
                        "plainParams": { "kParamTimeL": 0.5 }
                    }
                }]
            }
        });
        let patch = synthetic_preset(data).to_synth_patch(None);
        assert_eq!(patch.fx.len(), 1);
        assert_eq!(patch.fx[0].fx_type, SynthFxType::Delay);
        assert_eq!(
            patch.fx[0].param("quarters"),
            Some(oc_device_schema::delay::MAX_QUARTERS)
        );
    }

    #[test]
    fn fx_numeric_types_follow_preset_order() {
        // Pinned against the factory switch and all 626 factory presets.
        assert_eq!(
            PRESET_FX_TYPES,
            [
                SynthFxType::Distortion,
                SynthFxType::Flanger,
                SynthFxType::Phaser,
                SynthFxType::Chorus,
                SynthFxType::Delay,
                SynthFxType::Compressor,
                SynthFxType::Reverb,
                SynthFxType::Eq3,
                SynthFxType::Filter,
                SynthFxType::HyperD,
                SynthFxType::Bode,
                SynthFxType::Conv,
                SynthFxType::Utils,
                SynthFxType::Split,
                SynthFxType::Split3,
                SynthFxType::SplitMs,
            ]
        );
        for (index, expected) in PRESET_FX_TYPES.iter().enumerate() {
            assert_eq!(
                preset_fx_type_from_index(index as f64),
                Some(*expected),
                "id {index}"
            );
        }
        assert_eq!(preset_fx_type_from_index(16.0), None);
        assert_eq!(preset_fx_type_from_index(-1.0), None);
    }

    #[test]
    fn rejects_non_preset_bytes() {
        assert!(ForeignPreset::parse(b"not a preset").is_err());
    }

    #[test]
    #[ignore = "requires a local preset installation"]
    fn factory_presets_import_without_errors() {
        fn collect(dir: &std::path::Path, files: &mut Vec<std::path::PathBuf>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    collect(&path, files);
                } else if path.extension().is_some_and(|ext| ext == "SerumPreset") {
                    files.push(path);
                }
            }
        }
        let Some(root) = std::env::var_os("OCP_PRESET_LIBRARY").map(PathBuf::from) else {
            eprintln!("set OCP_PRESET_LIBRARY to the preset library root; skipping");
            return;
        };
        if !root.exists() {
            eprintln!("factory presets not installed; skipping");
            return;
        }
        let mut files = Vec::new();
        collect(&root, &mut files);
        println!("factory presets: {}", files.len());
        let mut errors = Vec::new();
        let mut total_fx = 0usize;
        let mut total_routes = 0usize;
        let mut total_fx_routes = 0usize;
        for path in &files {
            match ForeignPreset::load(path) {
                Ok(preset) => {
                    let patch = preset.to_synth_patch(None);
                    total_fx += patch.fx.len();
                    total_routes += patch.mod_routes.iter().filter(|r| r.amount != 0.0).count();
                    total_fx_routes += patch.fx_mod_routes.len();
                    if !patch.gain.is_finite() || !patch.oscillator_a_level.is_finite() {
                        errors.push((path.clone(), "non-finite patch value".to_string()));
                    }
                    if patch
                        .fx_mod_routes
                        .iter()
                        .any(|route| route.fx_index >= patch.fx.len() || !route.amount.is_finite())
                    {
                        errors.push((path.clone(), "invalid FX modulation route".to_string()));
                    }
                }
                Err(error) => errors.push((path.clone(), error)),
            }
        }
        println!(
            "imported {} presets, {} FX modules, {} active routes, {} active FX routes",
            files.len() - errors.len(),
            total_fx,
            total_routes,
            total_fx_routes
        );
        for (path, error) in errors.iter().take(20) {
            eprintln!("FAIL {}: {error}", path.display());
        }
        assert!(errors.is_empty(), "{} presets failed", errors.len());
    }

    #[test]
    #[ignore = "requires a local preset installation"]
    fn factory_presets_report_unmapped_classes() {
        fn collect(dir: &std::path::Path, files: &mut Vec<std::path::PathBuf>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    collect(&path, files);
                } else if path.extension().is_some_and(|ext| ext == "SerumPreset") {
                    files.push(path);
                }
            }
        }
        fn is_module_class(class: &str) -> bool {
            class.starts_with("fx-module:")
                || class == "fx-module-budget"
                || class.starts_with("oscillator:")
                || class.starts_with("wavetable:")
                || (class.starts_with("sample:") && !class.starts_with("sample-sfz-opcode:"))
        }
        let Some(root) = std::env::var_os("OCP_PRESET_LIBRARY").map(PathBuf::from) else {
            eprintln!("set OCP_PRESET_LIBRARY to the preset library root; skipping");
            return;
        };
        let content = std::env::var_os("OCP_PRESET_TABLES")
            .map(PathBuf::from)
            .unwrap_or_else(|| root.join("../Tables"));
        if !root.exists() {
            eprintln!("factory presets not installed; skipping");
            return;
        }
        let mut files = Vec::new();
        collect(&root, &mut files);
        let mut classes: std::collections::BTreeMap<String, (usize, usize)> =
            std::collections::BTreeMap::new();
        let mut clean = 0usize;
        let mut no_module = 0usize;
        let mut failed = 0usize;
        for path in &files {
            let Ok(preset) = ForeignPreset::load(path) else {
                failed += 1;
                continue;
            };
            let mut diagnostics = ImportDiagnostics::default();
            preset.to_synth_patch_diagnosed(Some(&content), &mut diagnostics);
            let warnings = diagnostics.warnings();
            if warnings.is_empty() {
                clean += 1;
            }
            if !warnings
                .iter()
                .any(|warning| is_module_class(&warning.class))
            {
                no_module += 1;
            }
            for warning in warnings {
                let entry = classes.entry(warning.class.clone()).or_default();
                entry.0 += 1;
                entry.1 += warning.count;
            }
        }
        println!("presets: {}", files.len());
        println!("parse failures: {failed}");
        println!("presets with no module-class warning: {no_module}");
        println!("presets with no warning at all: {clean}");
        println!("residual classes: {}", classes.len());
        for (class, (presets, instances)) in &classes {
            println!("  {class}\tpresets={presets}\tinstances={instances}");
        }
        assert!(files.len() > 500, "factory presets should be installed");
    }

    #[test]
    #[ignore = "requires an installed preset library (OCP_PRESET_LIBRARY)"]
    fn sweet_bass_factory_preset_routes_fx_parameters() {
        let Some(root) = std::env::var_os("OCP_PRESET_LIBRARY").map(PathBuf::from) else {
            eprintln!("set OCP_PRESET_LIBRARY to the preset library root; skipping");
            return;
        };
        let path = root.join("Factory/Bass/Misc/BA - Sweet Bass.SerumPreset");
        if !path.is_file() {
            eprintln!("{} is missing; skipping", path.display());
            return;
        }
        let preset = ForeignPreset::load(&path).expect("BA - Sweet Bass must load");
        let patch = preset.to_synth_patch(None);
        let position = |fx_type| {
            patch
                .fx
                .iter()
                .position(|fx| fx.fx_type == fx_type)
                .unwrap_or_else(|| panic!("missing {fx_type:?}"))
        };
        let distortion = position(SynthFxType::Distortion);
        let eq = position(SynthFxType::Eq3);
        let flanger = position(SynthFxType::Flanger);
        let find = |source, parameter| {
            patch
                .fx_mod_routes
                .iter()
                .find(|route| route.source == source && route.parameter == parameter)
                .copied()
                .unwrap_or_else(|| panic!("missing {source:?} -> {parameter:?}"))
        };
        // The acceptance routes from the task.
        assert_eq!(find(ModSource::Macro2, FxParam::Wet).fx_index, distortion);
        assert_eq!(find(ModSource::Macro4, FxParam::Gain2).fx_index, eq);
        // the preset serializes this macro as `Macro7` (0-based); engine source ids
        // label the same slot `Macro8`.
        assert_eq!(find(ModSource::Macro8, FxParam::Wet).fx_index, flanger);
        // Macro3 opens both time-based wet mixes.
        let delay = position(SynthFxType::Delay);
        let reverb = position(SynthFxType::Reverb);
        let macro3: Vec<_> = patch
            .fx_mod_routes
            .iter()
            .filter(|route| route.source == ModSource::Macro3 && route.parameter == FxParam::Wet)
            .collect();
        assert_eq!(macro3.len(), 2);
        assert!(macro3.iter().any(|route| route.fx_index == delay));
        assert!(macro3.iter().any(|route| route.fx_index == reverb));
        // The importer keeps the macro out of the base wet value.
        assert_eq!(patch.fx[distortion].param("mix"), Some(0.0));
        // the preset's delay feedback default is 40%.
        assert!((patch.fx[delay].param("feedback").unwrap() - 0.4).abs() < 1e-5);
    }

    fn write_probe_wav(path: &std::path::Path) -> usize {
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 44_100,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut writer = hound::WavWriter::create(path, spec).unwrap();
        for frame in 0..2_000 {
            let value = if frame < 1_000 { 0.2 } else { 0.8 };
            writer
                .write_sample((value * f64::from(i16::MAX)) as i16)
                .unwrap();
        }
        writer.finalize().unwrap();
        2_000
    }

    #[test]
    fn sample_oscillator_imports_unison_slot_fields() {
        let dir = std::env::temp_dir().join(format!("opencompose-preset-u-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let wav = dir.join("probe.wav");
        write_probe_wav(&wav);
        let sfz = format!(
            "<region> sample={} pitch_keycenter=60 offset=1200 end=2000\n\
             <region> sample={} pitch_keycenter=72 seq_position=2 seq_length=2\n",
            wav.display(),
            wav.display()
        );
        let data = serde_json::json!({
            "Oscillator0": {
                "MultiSampleOsc0": { "embedded_sfz": sfz },
                "plainParams": {
                    "kParamEnable": 1.0,
                    "kParamType": "kOsc_MultiSample",
                    "kParamVolume": 0.5,
                    "kParamUnison": 3.0,
                    "kParamDetune": 0.2,
                    "kParamUnisonStereo": 50.0
                }
            }
        });
        let patch = synthetic_preset(data).to_synth_patch(Some(&dir));
        let sampler = patch.sampler.expect("sample layer");
        assert_eq!(sampler.regions.len(), 2);
        assert_eq!(sampler.regions[0].offset, Some(1_200));
        assert_eq!(sampler.regions[0].seq_length, None);
        assert_eq!(sampler.regions[1].seq_position, Some(2));
        assert_eq!(sampler.regions[1].seq_length, Some(2));
        for region in &sampler.regions {
            assert_eq!(region.unison, 3);
            assert!((region.unison_detune_cents - 26.750).abs() < 0.01);
            assert!((region.unison_width - 0.5).abs() < 1e-9);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn warp_destinations_are_per_oscillator() {
        let data = serde_json::json!({
            "ModSlot0": {
                "source": [16, 0],
                "destModuleTypeString": "WTOsc",
                "destModuleID": 1,
                "destModuleParamName": "kParamWarp",
                "plainParams": { "kParamAmount": 100.0 }
            },
            "ModSlot1": {
                "source": [16, 0],
                "destModuleTypeString": "WTOsc",
                "destModuleID": 0,
                "destModuleParamName": "kParamWarp2",
                "plainParams": { "kParamAmount": 50.0 }
            }
        });
        let patch = synthetic_preset(data).to_synth_patch(None);
        assert_eq!(patch.mod_routes.len(), 2);
        assert_eq!(patch.mod_routes[0].destination, ModDestination::WarpAmountB);
        assert_eq!(
            patch.mod_routes[1].destination,
            ModDestination::Warp2AmountA
        );
        assert_eq!(
            mod_destination("WTOsc", 2, "kParamWarp"),
            Some(ModDestination::WarpAmountC)
        );
    }

    #[test]
    fn sampled_oscillator_routes_do_not_bind_to_wavetable_controls() {
        let route = |module, index, parameter, amount, bypass| {
            json!({
                "source": [25, 0],
                "destModuleTypeString": module,
                "destModuleID": index,
                "destModuleParamName": parameter,
                "plainParams": { "kParamAmount": amount, "kParamBypass": bypass },
            })
        };
        let data = json!({
            "Oscillator0": {
                "plainParams": { "kParamType": "kOsc_MultiSample", "kParamVolume": 0.0 },
                "WTOsc0": { "plainParams": { "kParamWarp2": 0.3 } },
            },
            "Oscillator1": {
                "plainParams": { "kParamType": "kOsc_Wavetable", "kParamEnable": 1.0, "kParamVolume": 0.5 },
                "WTOsc1": { "plainParams": { "kParamWarp2": 0.25 } },
            },
            "Oscillator2": {
                "plainParams": { "kParamType": "kOsc_Sample", "kParamEnable": 1.0, "kParamVolume": 0.0 },
                "SampleOsc2": { "plainParams": "default" },
            },
            "ModSlot0": route("MultiSampleOsc", 0, "kParamWarp2", 50.0, 0.0),
            "ModSlot1": route("Oscillator", 0, "kParamVolume", 50.0, 0.0),
            "ModSlot2": route("WTOsc", 0, "kParamTablePos", 20.0, 0.0),
            "ModSlot3": route("WTOsc", 1, "kParamWarp2", 50.0, 0.0),
            "ModSlot4": route("SampleOsc", 2, "kParamWarp2", 70.0, 1.0),
            "ModSlot5": route("SampleOsc", 2, "kParamVolume", 0.0, 0.0),
        });
        let mut diagnostics = ImportDiagnostics::default();
        let patch = synthetic_preset(data).to_synth_patch_diagnosed(None, &mut diagnostics);
        assert!(patch.sampler.is_none());
        assert_eq!(patch.oscillator_a_level, 0.0);
        assert_eq!(patch.oscillator_b_level, 0.5);
        assert_eq!(patch.oscillator_c_level, 0.0);
        assert_eq!(patch.mod_routes.len(), 1);
        assert_eq!(
            patch.mod_routes[0].destination,
            ModDestination::Warp2AmountB
        );
        let warning = |class| {
            diagnostics
                .warnings()
                .iter()
                .find(|warning| warning.class == class)
        };
        assert!(warning("mod-dest:MultiSampleOsc.kParamWarp2").is_some());
        assert!(warning("mod-dest:Oscillator.kParamVolume").is_some());
        assert_eq!(
            warning("mod-dest:WTOsc.kParamTablePos")
                .unwrap()
                .context
                .activity,
            ImportActivity::Inactive
        );
        let silent = warning("sample:oscillator A:zero-level-modulation").unwrap();
        assert_eq!(silent.count, 1);
        assert_eq!(silent.context.scope, ImportScope::Oscillator);
        assert_eq!(silent.context.activity, ImportActivity::Active);
        assert!(warning("sample:oscillator C:zero-level-modulation").is_none());
        assert!(warning("mod-dest:SampleOsc.kParamWarp2").is_none());
    }

    #[test]
    fn declared_sample_mode_without_payload_does_not_use_inactive_wavetable() {
        let data = json!({
            "Oscillator0": {
                "plainParams": { "kParamType": "kOsc_MultiSample", "kParamVolume": 0.75 },
                "WTOsc0": { "plainParams": { "kParamWarp": 0.4 } },
            },
        });
        let mut diagnostics = ImportDiagnostics::default();
        let patch = synthetic_preset(data).to_synth_patch_diagnosed(None, &mut diagnostics);
        assert_eq!(patch.oscillator_a_level, 0.0);
        assert!(patch.sampler.is_none());
        assert!(diagnostics.warnings().iter().any(|warning| {
            warning.class == "sample:oscillator A:path"
                && warning.context.kind == ImportWarningKind::MissingDependency
        }));
    }

    #[test]
    fn multiband_compressor_maps_onto_the_three_band_device() {
        let data = serde_json::json!({
            "FXRack0": {
                "FX": [{
                    "type": 5,
                    "FXComp": {
                        "plainParams": {
                            "kParamMultiband": 1.0,
                            "kParamXoverLow": 150.0,
                            "kParamXoverHi": 3_000.0,
                            "kParamAttack": 90.0,
                            "kParamRelease": 251.0,
                            "kParamMakeup": 3.7475763196925396,
                            "kParamThreshUD0": 0.0,
                            "kParamThreshUD1": 101.58734321594238,
                            "kParamRatioBelow": 0.75,
                            "kParamGain0": 4.6,
                            "kParamGain1": 0.75,
                            "kParamGain2": -3.0,
                            "kParamWet": 100.0
                        }
                    }
                }]
            }
        });
        let patch = synthetic_preset(data).to_synth_patch(None);
        assert_eq!(patch.fx.len(), 1);
        let fx = &patch.fx[0];
        assert_eq!(fx.fx_type, SynthFxType::Multiband);
        assert_eq!(fx.param("band_count"), Some(1.0));
        assert_eq!(fx.param("detector_link"), Some(0.0));
        assert_eq!(fx.param("crossover_1"), Some(150.0));
        assert_eq!(fx.param("crossover_2"), Some(3_000.0));
        assert_eq!(fx.param("mix"), Some(1.0));
        // Linear make-up amplitude -> dB.
        assert!((fx.param("makeup").unwrap() - 11.475).abs() < 0.01);
        assert_eq!(fx.param("band1_attack"), Some(90.0));
        assert_eq!(fx.param("band1_release"), Some(251.0));
        assert_eq!(fx.param("band2_attack"), Some(90.0));
        // Thresholds use the stored 0.240*value - 38.4 dB fit.
        assert!((fx.param("band1_threshold").unwrap() + 38.4).abs() < 1e-9);
        assert!((fx.param("band2_threshold").unwrap() - (-14.019)).abs() < 0.01);
        assert!((fx.param("band2_threshold_below").unwrap() - (-27.019)).abs() < 0.01);
        // A band with no stored threshold uses the stored module default.
        assert_eq!(fx.param("band3_threshold"), Some(-15.0));
        assert_eq!(fx.param("band1_makeup"), Some(4.6));
        assert_eq!(fx.param("band2_makeup"), Some(0.75));
        assert_eq!(fx.param("band3_makeup"), Some(-3.0));
        // RatioBelow 0.75 -> upward slope 0.585 -> ratio 2.41.
        assert!((fx.param("band1_ratio_below").unwrap() - 2.4096).abs() < 0.01);
        assert_eq!(fx.param("band3_ratio"), Some(3.17));
        // The module has no range clamp; the device's zero range would disable
        // dynamics, so imported bands get the full window.
        assert_eq!(fx.param("band1_range"), Some(60.0));
    }

    #[test]
    fn multiband_compressor_preserves_a_quiet_band_beside_a_loud_band() {
        let patch = synthetic_preset(json!({
            "FXRack0": {"FX": [{"FXComp": {"plainParams": {
                "kParamMultiband": 1.0,
                "kParamRatio": 4.0
            }}}]}
        }))
        .to_synth_patch(None);
        let render_high_tone = |low_amplitude| {
            let mut rack = oc_synth_fx::SynthFxChain::new();
            rack.sync_from_patch(&patch.fx);
            let sample_rate = 48_000.0;
            let mut high = 0.0;
            for frame in 0..24_000 {
                let time = f64::from(frame) / sample_rate;
                let low = (std::f64::consts::TAU * 80.0 * time).sin();
                let high_phase = std::f64::consts::TAU * 8_000.0 * time;
                let input = low_amplitude * low + 0.02 * high_phase.sin();
                let [left, _] = rack.process(input, input, sample_rate);
                if frame >= 12_000 {
                    high += left * high_phase.sin();
                }
            }
            high
        };
        let quiet_only = render_high_tone(0.0);
        let quiet_and_loud = render_high_tone(0.45);
        assert!(quiet_only.abs() > 10.0);
        assert!((quiet_and_loud / quiet_only - 1.0).abs() < 0.05);
    }

    #[test]
    fn multiband_compressor_imports_each_band_makeup_route() {
        let mut data = json!({
            "FXRack0": {"FX": [{"FXComp": {"plainParams": {
                "kParamMultiband": 1.0,
                "kParamGain0": -8.0,
                "kParamGain1": -6.0,
                "kParamGain2": -4.0
            }}}]}
        });
        for index in 0..3 {
            data[format!("ModSlot{index}")] = json!({
                "source": [25 + index, 0], "destModuleTypeString": "FXComp",
                "destModuleID": 0, "destModuleParamName": format!("kParamGain{index}"),
                "plainParams": {"kParamAmount": 25.0}
            });
        }
        let patch = synthetic_preset(data).to_synth_patch(None);
        assert_eq!(patch.fx_mod_routes.len(), 3);
        for (index, parameter) in [
            FxParam::Band1Makeup,
            FxParam::Band2Makeup,
            FxParam::Band3Makeup,
        ]
        .into_iter()
        .enumerate()
        {
            let route = patch.fx_mod_routes[index];
            assert_eq!(route.parameter, parameter);
            assert_eq!(route.amount, 0.25);
            assert_eq!(
                patch.fx[0].param(parameter.native_name()),
                Some([-8.0, -6.0, -4.0][index])
            );
        }
    }

    #[test]
    fn multiband_global_threshold_scales_down_knees_without_moving_upward_thresholds() {
        let import = |global| {
            let mut diagnostics = ImportDiagnostics::default();
            let patch = synthetic_preset(json!({
                "FXRack0": {"FX": [{"FXComp": {"plainParams": {
                    "kParamMultiband": 1.0,
                    "kParamThresh": global,
                    "kParamThreshUD0": 50.0,
                    "kParamRatioBelow": 0.75
                }}}]}
            }))
            .to_synth_patch_diagnosed(None, &mut diagnostics);
            let warned = diagnostics
                .warnings()
                .iter()
                .any(|warning| warning.class == "fx-threshold:multiband:upward");
            (patch, warned)
        };
        let (default, default_warning) = import(None);
        let (neutral, neutral_warning) = import(Some(0.5));
        let (changed, changed_warning) = import(Some(0.75));
        let (open, _) = import(Some(0.0));
        let (closed, _) = import(Some(1.0));
        assert!(!default_warning);
        assert!(!neutral_warning);
        assert!(!changed_warning);
        for (patch, fader) in [(neutral, 0.5), (changed, 0.75), (open, 0.0), (closed, 1.0)] {
            assert_eq!(patch.fx[0].param("global_threshold"), Some(fader));
            for key in [
                "band1_threshold",
                "band1_threshold_below",
                "band2_threshold",
                "band2_threshold_below",
            ] {
                assert_eq!(patch.fx[0].param(key), default.fx[0].param(key));
            }
        }
    }

    #[test]
    fn imported_multiband_threshold_routes_match_the_authored_fader() {
        let render = |data: Value| {
            let patch = synthetic_preset(data).to_synth_patch(None);
            let mut synth = oc_synth_core::synth::OpenSynth::new(patch);
            synth.note_on(0, 77, 96);
            (0..8_192)
                .map(|_| synth.next_stereo(48_000))
                .collect::<Vec<_>>()
        };
        let data = json!({
            "Oscillator0": {"plainParams": {"kParamVolume": 0.4}},
            "FXRack0": {"FX": [{"FXComp": {"plainParams": {
                "kParamMultiband": 1.0, "kParamThresh": 0.5, "kParamRatio": 4.0,
                "kParamAttack": 1.0, "kParamThreshUD0": 40.0
            }}}]},
            "Macro0": {"plainParams": {"kParamValue": 100.0}},
            "ModSlot0": {
                "source": [25, 0], "destModuleTypeString": "FXComp", "destModuleID": 0,
                "destModuleParamName": "kParamThresh", "plainParams": {"kParamAmount": 75.0}
            },
            "ModSlot1": {
                "source": [25, 0], "destModuleTypeString": "FXComp", "destModuleID": 0,
                "destModuleParamName": "kParamThresh", "plainParams": {"kParamAmount": -50.0}
            }
        });
        let routed = render(data.clone());
        let mut fixed = data;
        fixed.as_object_mut().unwrap().remove("ModSlot0");
        fixed.as_object_mut().unwrap().remove("ModSlot1");
        let key = &mut fixed["FXRack0"]["FX"][0]["FXComp"]["plainParams"]["kParamThresh"];
        *key = json!(0.25);
        let open = render(fixed.clone());
        fixed["FXRack0"]["FX"][0]["FXComp"]["plainParams"]["kParamThresh"] = json!(0.75);
        let compressed = render(fixed);
        assert_eq!(routed, compressed);
        let energy = |samples: &[[f32; 2]]| {
            samples[4_096..]
                .iter()
                .map(|[left, right]| left * left + right * right)
                .sum::<f32>()
        };
        assert!(energy(&open) > 10.0 * energy(&compressed));
        assert!(energy(&compressed) > 1e-6);
    }

    #[test]
    fn maps_bass_transpose_keytrack_portamento_and_levels() {
        let data = serde_json::json!({
            "Oscillator0": {
                "WTOsc0": { "plainParams": { "kParamTablePos": 1.0 } },
                "plainParams": {
                    "kParamEnable": 1.0,
                    "kParamVolume": 0.48022,
                    "kParamOctave": -2.0,
                    "kParamUnison": 2.0,
                    "kParamDetune": 0.08895044317242551,
                    "kParamUnisonStereo": 23.4375
                }
            },
            "Oscillator4": {
                "SubOsc4": { "plainParams": { "kParamShape": "kSaw" } },
                "plainParams": { "kParamEnable": 1.0, "kParamOctave": -3.0,
                                 "kParamVolume": 0.5877192616462708 }
            },
            "VoiceFilter0": {
                "plainParams": { "kParamEnable": 1.0, "kParamType": "MgL24",
                                 "kParamFreq": 0.0, "kParamReso": 3.8671147,
                                 "kParamDrive": 14.0350878, "kParamKeyTrack": 1.0 }
            },
            "Global0": {
                "plainParams": { "kParamMonoToggle": 1.0, "kParamPortaAlways": 1.0,
                                 "kParamPortamentoTime": 0.07517805662784978,
                                 "kParamMasterVolume": 0.19551098293192926 }
            }
        });
        let patch = synthetic_preset(data).to_synth_patch(None);
        // A's octave is independent of B/C.
        assert!((patch.oscillator_a_semitones - (-24.0)).abs() < 1e-9);
        // Sub octave is absolute: -3 octaves, not the engine's legacy -1,
        // and the bass uses a saw sub, not the engine's legacy sine.
        assert!((patch.sub_semitones - (-36.0)).abs() < 1e-9);
        assert_eq!(patch.sub_waveform, SubShape::Saw);
        // the preset unison detune: +/-200 * stored^1.25 cents.
        assert!((patch.detune_cents - 9.7155).abs() < 0.001);
        assert!((patch.stereo_width - 0.234375).abs() < 1e-9);
        // Keytrack is a 0/1 flag and the stored origin is C1 (32).
        assert!((patch.filter_keytrack - 1.0).abs() < 1e-9);
        assert!((patch.filter_keytrack_origin - 32.0).abs() < 1e-9);
        // Base cutoff is MIDI note 0, not the engine's old 20 Hz floor.
        assert!((patch.filter_cutoff - 8.175_798_915_643_707).abs() < 1e-9);
        // Drive/resonance are percent.
        assert!((patch.filter_drive - 0.140350878).abs() < 1e-6);
        assert!((patch.filter_resonance - 0.038671147).abs() < 1e-6);
        // Portamento is in seconds. Master level is relative to the stored default.
        assert!((patch.glide_time - 0.07517805662784978).abs() < 1e-9);
        assert!(
            (patch.gain * patch.master_full_scale
                - 0.19551098293192926 * 4.0 * MASTER_VOLUME_DEFAULT)
                .abs()
                < 1e-9
        );
    }

    #[test]
    fn master_volume_is_a_linear_amplitude() {
        for (value, expected) in [
            (0.0, 0.0),
            (0.125, 0.5 * MASTER_VOLUME_DEFAULT),
            (0.25, MASTER_VOLUME_DEFAULT),
            (0.5, 2.0 * MASTER_VOLUME_DEFAULT),
            (0.75, 3.0 * MASTER_VOLUME_DEFAULT),
            (1.0, 4.0 * MASTER_VOLUME_DEFAULT),
        ] {
            let data = serde_json::json!({
                "Global0": { "plainParams": { "kParamMasterVolume": value } }
            });
            let patch = synthetic_preset(data).to_synth_patch(None);
            assert!((patch.gain * patch.master_full_scale - expected).abs() < 1e-12);
        }
    }

    #[test]
    fn cutoff_normalization_spans_midi_zero_to_22050() {
        assert!((cutoff_hz(0.0) - 8.175_798_915_643_707).abs() < 1e-9);
        assert!((cutoff_hz(1.0) - 22_050.0).abs() < 0.5);
        // The documented 11.4-octave exponent.
        let ratio = cutoff_hz(0.5) / cutoff_hz(0.0);
        assert!((ratio - 2f64.powf(5.7)).abs() < 1e-6);
    }

    #[test]
    fn cutoff_law_matches_preset_corners() {
        // The imported L12 cutoff curve spans these corner frequencies at
        // zero resonance. Keep the low and midrange control mapping stable;
        // the upper end approaches Nyquist and is rate dependent.
        for (normalized, stored_hz) in [
            (0.0, 8.2),
            (0.05, 12.1),
            (0.10, 18.0),
            (0.20, 39.7),
            (0.35, 132.5),
            (0.50, 425.7),
            (0.65, 1403.0),
        ] {
            let error = cutoff_hz(normalized) / stored_hz - 1.0;
            assert!(error.abs() < 0.03, "x={normalized}: {error}");
        }
        // 11.4 octaves per unit is the fitted slope of the same probe set.
        let decades = (cutoff_hz(0.6) / cutoff_hz(0.1)).log2() / (0.6 - 0.1);
        assert!((decades - 11.4).abs() < 0.25, "{decades}");
    }

    #[test]
    fn imports_pitch_summing_octave_quantization_level_out_centering_and_voice_flags() {
        let data = json!({
            "Oscillator0": { "plainParams": {
                "kParamEnable": 1.0, "kParamOctave": 0.0, "kParamPitch": 12.0,
                "kParamCoarsePit": -15.0, "kParamKeyZoneMin": 48.0, "kParamKeyZoneMax": 72.0
            } },
            "Oscillator1": { "plainParams": { "kParamEnable": 1.0, "kParamOctave": -4.0 } },
            "Oscillator4": { "plainParams": {
                "kParamEnable": 1.0, "kParamOctave": -1.0, "kParamCoarsePit": -4.75,
                "kParamKeyZoneMin": 85.0, "kParamKeyZoneMax": 108.0
            } },
            "RoutingSlot0": { "plainParams": { "kParamViaEnv1": 0.0 } },
            "VoiceFilter0": { "plainParams": {
                "kParamEnable": 1.0, "kParamType": "LadderAcid", "kParamVar": 60.0,
                "kParamKeyTrack": 1.0
            } },
            "VoiceFilter1": { "plainParams": {
                "kParamEnable": 1.0, "kParamType": "MgL12", "kParamKeyTrack": 0.0
            } },
            "Env0": { "plainParams": { "kParamHold": 0.205, "kParamDecay": 32.0 } },
            "FXRack0": { "FX": [{
                "type": 14, "FXUtils": { "plainParams": { "kParamLevelOut": 0.0 } }
            }] },
            "ModSlot0": {
                "source": [25, 0], "destModuleTypeString": "WTOsc",
                "destModuleID": 0, "destModuleParamName": "kParamOctave",
                "plainParams": { "kParamAmount": 30.29, "kParamBipolar": 0.0 }
            },
            "ModSlot1": {
                "source": [25, 0], "destModuleTypeString": "VoiceFilter",
                "destModuleID": 0, "destModuleParamName": "kParamLevelOut",
                "plainParams": {
                    "kParamAmount": 100.0, "kParamBipolar": 1.0,
                    "kParamCurveIn": -50.0, "kParamSmoothRise": 50.0
                }
            },
            "ModSlot2": {
                "source": [25, 0], "destModuleTypeString": "FXUtils",
                "destModuleID": 0, "destModuleParamName": "kParamLevelOut",
                "plainParams": { "kParamAmount": 100.0, "kParamBipolar": 1.0 }
            }
        });
        let patch = synthetic_preset(data).to_synth_patch(None);
        assert!((patch.oscillator_a_semitones - (-3.0)).abs() < 1e-9);
        assert!((patch.oscillator_b_semitones - (-48.0)).abs() < 1e-9);
        assert!((patch.sub_semitones - (-16.75)).abs() < 1e-9);
        assert!(patch.wide_filter_headroom[0]);
        assert!((patch.filter_variation - 0.6).abs() < 1e-9);
        assert_eq!(patch.filter2_variation, 0.0);
        assert_eq!(patch.filter_keytrack, 1.0);
        assert_eq!(patch.filter2_keytrack, Some(0.0));
        assert!(patch.amp_env_bypass[0]);
        assert!(!patch.amp_env_bypass[1]);
        assert!((patch.amp_hold - 0.205).abs() < 1e-9);
        assert_eq!(patch.decay, 32.0);
        let zones = patch.oscillator_key_zones.expect("key zones imported");
        assert_eq!((zones[0].min, zones[0].max), (48, 72));
        assert_eq!((zones[4].min, zones[4].max), (85, 108));
        // Octave route spans 4 octaves (48 st) quantized to 12 st steps.
        assert_eq!(patch.mod_routes[0].pitch_range, 48.0);
        assert_eq!(patch.mod_routes[0].pitch_step_semitones, 12.0);
        // Bipolar unipolar-source FilterOutputLevel and FX LevelOut halve to +/-0.5.
        assert_eq!(patch.mod_routes[1].amount, 0.5);
        assert!((patch.mod_routes[1].curve_in - (-0.5)).abs() < 1e-9);
        assert!(patch.mod_routes[1].slew_up > 0.0);
        assert_eq!(patch.fx_mod_routes.len(), 1);
        assert_eq!(patch.fx_mod_routes[0].amount, 0.5);
    }

    #[test]
    fn empty_unassigned_granular_slot_silences_oscillator_without_failing_playable_import() {
        let data = json!({
            "Oscillator0": { "plainParams": { "kParamEnable": 1.0, "kParamVolume": 0.7 } },
            "Oscillator2": {
                "plainParams": { "kParamEnable": 1.0, "kParamType": "kOsc_Granular" },
                "GranularOsc2": { "plainParams": "default", "samplePath": "", "sampleRate": 44100 }
            }
        });
        let patch = synthetic_preset(data)
            .to_playable_synth_patch(None)
            .expect("empty unassigned GranularOsc slot should not hard-fail playable import");
        assert!(patch.oscillator_a_level > 0.0);
        assert_eq!(patch.oscillator_c_level, 0.0);
        assert!(patch.granular[2].is_none());
    }

    #[test]
    fn imports_granular_spectral_scan_rate_sample_loop_and_multisample_overrides() {
        let dir = source_content_root("commit4-sources");
        let data = json!({
            "Oscillator0": {
                "plainParams": {
                    "kParamEnable": 1.0, "kParamType": "kOsc_Granular",
                    "kParamScanRate": 50.0, "kParamLoopMode": "kPingPong",
                    "kParamLoopStart": 10.0, "kParamLoopEnd": 90.0,
                    "kParamPitchTrack": 0.0
                },
                "GranularOsc0": {
                    "samplePathRelative": "Factory/Granular/tone.wav",
                    "sampleRate": 44100, "numFrames": 88200, "baseNote": 60, "gain": 0.0
                }
            },
            "Oscillator1": {
                "plainParams": {
                    "kParamEnable": 1.0, "kParamType": "kOsc_Sample",
                    "kParamLoopMode": "kForward", "kParamLoopStart": 25.0,
                    "kParamLoopEnd": 75.0, "kParamPitchTrack": 0.0
                },
                "SampleOsc1": {
                    "samplePathRelative": "Factory/Granular/tone.wav",
                    "numFrames": 10000, "trimHead": 1000, "trimTail": 1000,
                    "baseNote": 60,
                    "plainParams": { "kParamWarpMenu": "kFilterHPF", "kParamWarp": 0.5 }
                }
            },
            "Oscillator2": {
                "plainParams": { "kParamEnable": 1.0, "kParamType": "kOsc_MultiSample" },
                "MultiSampleOsc2": {
                    "embedded_sfz": "<region> sample=Factory/Granular/tone.wav ampeg_attack=0.001 amp_veltrack=0",
                    "plainParams": {
                        "kParamEnvOverride": 1.0, "kParamEnvAttack": 0.4,
                        "kParamVelTrackOverride": 1.0, "kParamVelTrack": 60.0,
                        "kParamWarpMenu": "kFilterLPF", "kParamWarp": 0.75
                    }
                }
            },
            "ModSlot0": {
                "source": [25, 0], "destModuleTypeString": "MultiSampleOsc",
                "destModuleID": 2, "destModuleParamName": "kParamWarp",
                "plainParams": { "kParamAmount": 50.0 }
            }
        });
        let patch = synthetic_preset(data).to_synth_patch(Some(&dir));
        let g = patch.granular[0].as_ref().expect("granular imported");
        assert!((g.scan_rate - 0.25).abs() < 1e-6); // 50% / 2.0 s = 0.25 dur/s
        assert!(g.ping_pong);
        assert!((g.loop_start - 0.2).abs() < 1e-6);
        assert!((g.loop_end - 1.8).abs() < 1e-6);
        assert!(!g.pitch_track);
        assert!((g.gain - 1.0).abs() < 1e-9);

        assert_eq!(patch.oscillator_b_warp_mode, WarpMode::FilterHpf);
        assert_eq!(patch.oscillator_c_warp_mode, WarpMode::FilterLpf);
        assert_eq!(patch.mod_routes.len(), 1);
        assert_eq!(patch.mod_routes[0].destination, ModDestination::WarpAmountC);

        let sampler = patch.sampler.as_ref().expect("sampler imported");
        let sample_region = sampler
            .regions
            .iter()
            .find(|r| r.oscillator_slot == Some(OscillatorSlot::B))
            .expect("SampleOsc B region");
        assert_eq!(sample_region.offset, Some(1000));
        assert_eq!(sample_region.end, Some(9000));
        assert_eq!(sample_region.loop_mode, LoopMode::LoopContinuous);
        assert_eq!(sample_region.loop_start, Some(3000));
        assert_eq!(sample_region.loop_end, Some(7000));
        assert!(!sample_region.pitch_track);

        let ms_region = sampler
            .regions
            .iter()
            .find(|r| r.oscillator_slot == Some(OscillatorSlot::C))
            .expect("MultiSampleOsc C region");
        assert!((ms_region.ampeg.attack - 0.4).abs() < 1e-9);
        assert!((ms_region.amp_veltrack - 60.0).abs() < 1e-9);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

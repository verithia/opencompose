//! Bind authored names with facts from the playback source's native layout.
use crate::block_source::BlockSource;
use oc_dsl::{
    ast::{PresetDef, Project as Score},
    authored::{
        PlacementId, PresetId, Project, TrackId,
        lowering::{ResolvedPreview, ScorePurpose},
        preview::{PreviewError, RootTarget},
        routing::{NativeOutputPort, NativePortRef, PortSupport},
        validation::{Capabilities, Severity},
    },
};
use oc_host::ports::AudioPort;
use std::path::Path;

/// Resolve named routes before the score hands flat pairs to the renderer.
/// Each probe applies the document's preset state through the normal source
/// owner. Numeric-only projects do not instantiate an inventory probe.
pub fn capabilities(
    project: &Project,
    sample_rate: u32,
    root: Option<&Path>,
) -> Result<Capabilities, String> {
    let probes = project
        .native_output_probes()
        .map_err(|error| error.to_string())?;
    probe_outputs(project, probes, sample_rate, root)
}

/// Keep partial inventories local to the preview. Publishing them as project
/// facts would make other outputs disappear from the editor.
pub fn row_preview<'a>(
    project: &'a Project,
    tracks: &[TrackId],
    sample_rate: u32,
    root: Option<&Path>,
) -> Result<ResolvedPreview<'a>, String> {
    selection_preview(
        project,
        tracks,
        &[],
        RootTarget::default(),
        sample_rate,
        root,
    )
}

/// Resolve an authored preview selection over tracks, placements, and optional
/// instrument/output narrowing through the single dependency graph owner so
/// upstream sidechain detectors stay active without leaking audible sends.
pub fn selection_preview<'a>(
    project: &'a Project,
    tracks: &[TrackId],
    placements: &[PlacementId],
    target: RootTarget,
    sample_rate: u32,
    root: Option<&Path>,
) -> Result<ResolvedPreview<'a>, String> {
    let empty_caps = Capabilities::default();
    let facts = match ResolvedPreview::resolve_targets_with(
        project,
        tracks,
        placements,
        target,
        &empty_caps,
    ) {
        Ok(Some(selection)) => {
            let probes = selection
                .native_output_probes()
                .map_err(|error| error.to_string())?;
            if probes.is_empty() {
                return Ok(selection);
            }
            probe_outputs(project, probes, sample_rate, root)?
        }
        // A symbolic alias can leave a receiver ambiguous. In that case
        // establish its identity before pruning any possible detector feed.
        Err(error @ PreviewError::NeedsOutputFacts) => {
            let facts = capabilities(project, sample_rate, root)?;
            if facts.native_outputs.is_empty() {
                return Err(error.to_string());
            }
            facts
        }
        Err(error) => return Err(error.to_string()),
        Ok(None) => return Err("empty row selection".into()),
    };
    ResolvedPreview::resolve_targets_with(project, tracks, placements, target, &facts)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "empty row selection".into())
}

fn probe_outputs(
    project: &Project,
    probes: Vec<(PresetId, PresetDef)>,
    sample_rate: u32,
    root: Option<&Path>,
) -> Result<Capabilities, String> {
    let mut capabilities = Capabilities::default();
    if !probes.is_empty() {
        crate::encode::validate_sample_rate(sample_rate)?;
    }
    for (id, preset) in probes {
        if preset.state.is_some() || preset.create_from.is_some() {
            return Err(format!(
                "Cannot verify named outputs for preset '{}' with a native state selector",
                preset.name
            ));
        }
        let source = BlockSource::new(
            Some(&preset),
            &preset.params,
            Path::new(""),
            sample_rate,
            project.properties().tempo,
            root,
        )?;
        let names: Vec<_> = match &source {
            BlockSource::Clap(plugin) => plugin
                .output_port_names()
                .map(|name| name.map(str::to_owned))
                .collect(),
            BlockSource::Vst3(plugin) => plugin
                .output_port_names()
                .map(|name| name.map(str::to_owned))
                .collect(),
            _ => continue,
        };
        let ports = source.output_ports();
        if names.len() == ports.len() {
            capabilities
                .native_outputs
                .insert(id, inventory(&ports, names)?);
        }
    }
    Ok(capabilities)
}

/// Recheck authored relationships that could not be decided when the
/// document opened without a device inventory.
pub fn validate_captured(project: &Project, caps: &Capabilities) -> Result<(), String> {
    if !caps.native_outputs.is_empty()
        && let Some(finding) = project
            .validate_with(caps)
            .into_iter()
            .find(|finding| finding.severity() == Severity::Error)
    {
        return Err(finding.to_string());
    }
    Ok(())
}

pub fn lower(
    project: &Project,
    purpose: ScorePurpose,
    sample_rate: u32,
    root: Option<&Path>,
) -> Result<Score, String> {
    let caps = capabilities(project, sample_rate, root)?;
    validate_captured(project, &caps)?;
    project
        .lower_with_capabilities(purpose, &caps)
        .map_err(|error| error.to_string())
}

fn inventory(
    buses: &[AudioPort],
    names: Vec<Option<String>>,
) -> Result<Vec<NativeOutputPort>, String> {
    let total = buses
        .iter()
        .try_fold(0u32, |total, port| total.checked_add(port.channels))
        .filter(|&total| total as usize <= oc_dsl::authored::MAX_EDGES)
        .ok_or("Native audio output layout is too large")?;
    let mut inventory: Vec<_> = (1..=total.div_ceil(2))
        .map(|number| NativeOutputPort::declared(number, None))
        .collect();
    let mut first = 0;
    for (bus, (port, name)) in buses.iter().zip(names).enumerate() {
        let end = first + port.channels;
        // A flat pair can straddle two odd-width buses. Such a pair stays
        // selectable by number but has no single native bus identity.
        if first % 2 == 0 && port.first_pair == first as usize / 2 {
            for flat in first / 2..end / 2 {
                inventory[flat as usize] = NativeOutputPort::hosted(
                    flat + 1,
                    (port.channels == 2).then(|| name.clone()).flatten(),
                    NativePortRef {
                        bus: bus as u32,
                        pair: flat - first / 2,
                        channels: port.channels,
                        pairs: port.pair_count() as u32,
                    },
                    PortSupport::Ready,
                );
            }
        }
        first = end;
    }
    Ok(inventory)
}

/// Structured missing SFZ sample diagnostic from resource-aware playback
/// preflight, shared across CLI, session, and GUI export.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct MissingSfzSample {
    pub preset: String,
    pub sfz_path: String,
    pub line: usize,
    pub sample: String,
    pub partial_render: bool,
}

impl std::fmt::Display for MissingSfzSample {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Preset '{}': SFZ '{}' line {}: missing sample '{}'{}",
            self.preset,
            self.sfz_path,
            self.line,
            self.sample,
            if self.partial_render {
                " (partial render)"
            } else {
                ""
            }
        )
    }
}

/// Inspect active built-in sampler SFZ presets referenced by unmuted placements
/// and report any unresolvable `sample=` dependencies without scanning unused
/// presets or re-reading shared SFZ files.
pub fn missing_sfz_samples(
    project: &Project,
    root: Option<&Path>,
) -> Result<Vec<MissingSfzSample>, String> {
    use oc_dsl::ast::ParamValue;
    use oc_dsl::authored::{ClipContent, PlacedContent, Value};
    use std::collections::{BTreeSet, HashMap};

    let shared: HashMap<_, _> = project.clips.iter().map(|clip| (clip.id, clip)).collect();
    let mut active_presets: BTreeSet<&str> = BTreeSet::new();
    for track in &project.tracks {
        if track.muted {
            continue;
        }
        for placement in &track.placements {
            if placement.muted {
                continue;
            }
            let clip = match &placement.content {
                PlacedContent::Inline(clip) => clip.as_ref(),
                PlacedContent::Shared(reference) => {
                    let Some(clip) = reference.id.and_then(|id| shared.get(&id)) else {
                        continue;
                    };
                    *clip
                }
            };
            if let ClipContent::Instrument(content) = &clip.content {
                for inst in &content.instruments {
                    active_presets.insert(inst.preset.as_str());
                }
            }
        }
    }

    let mut sources = HashMap::new();
    let mut missing = Vec::new();
    for preset in &project.presets {
        if !active_presets.contains(preset.name.as_str()) {
            continue;
        }
        let is_sampler = matches!(
            &preset.source,
            oc_dsl::authored::PresetSource::Device { plugin, .. }
                if plugin.as_deref() == Some(oc_synth::sampler::PLUGIN_ID)
        );
        let mut params: Vec<(String, ParamValue)> = Vec::new();
        let mut sfz_label: Option<String> = None;
        for (key, value) in &preset.params {
            let name = key.canonical_text();
            if name == "sampler.sfz_file"
                && let Value::Text(path) = value
            {
                sfz_label = Some(path.clone());
            } else if name == "sampler.sfz_text" && sfz_label.is_none() {
                sfz_label = Some("<inline sfz>".to_owned());
            }
            let param_value = match value {
                Value::Text(text) => ParamValue::String(text.clone()),
                Value::Number(num) => ParamValue::Number(*num),
                Value::Bool(flag) => ParamValue::Bool(*flag),
                Value::Symbol(ident) => ParamValue::String(ident.clone()),
                _ => continue,
            };
            params.push((name, param_value));
        }
        if !is_sampler && sfz_label.is_none() {
            continue;
        }
        let Some(sfz_path) = sfz_label else {
            continue;
        };
        let patch = oc_synth::sampler::patch_from_params_in(&params, root, &mut sources)?;
        for entry in patch.missing_samples {
            missing.push(MissingSfzSample {
                preset: preset.name.clone(),
                sfz_path: sfz_path.clone(),
                line: entry.line,
                sample: entry.sample,
                partial_render: true,
            });
        }
    }
    Ok(missing)
}

#[cfg(test)]
mod sfz_preflight_tests {
    use super::*;

    #[test]
    fn missing_sfz_samples_reports_exact_line_and_tracks_moved_relative_paths() {
        let dir = tempfile::tempdir().unwrap();
        let wav = dir.path().join("a.wav");
        std::fs::write(&wav, b"RIFF").unwrap();
        std::fs::write(
            dir.path().join("missing.sfz"),
            "<region> key=60 seq_length=3 seq_position=1 sample=a.wav\n\
             <region> key=60 seq_length=3 seq_position=2 sample=a.wav\n\
             <region> key=60 seq_length=3 seq_position=3 sample=absent.wav\n",
        )
        .unwrap();
        let src = r#"@project "Probe"
  tempo: 120
@preset Keys | source: builtin, plugin: "builtin.sampler"
  params: {sampler.sfz_file: "missing.sfz"}
@track "Probe"
  @clip tones [0 - 2]
    - Tone | preset: Keys
      @0 C4 0.5q v=110
"#;
        let project = oc_dsl::authored::parse(src).unwrap();
        let found = missing_sfz_samples(&project, Some(dir.path())).unwrap();
        assert_eq!(
            found,
            vec![MissingSfzSample {
                preset: "Keys".into(),
                sfz_path: "missing.sfz".into(),
                line: 3,
                sample: "absent.wav".into(),
                partial_render: true,
            }]
        );

        // Moving an SFZ together with its relative sibling sample resolves cleanly.
        let sub = dir.path().join("moved_bank");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("tone.wav"), b"RIFF").unwrap();
        std::fs::write(sub.join("bank.sfz"), "<region> key=60 sample=tone.wav\n").unwrap();
        let moved_src = src.replace("missing.sfz", "moved_bank/bank.sfz");
        let moved_project = oc_dsl::authored::parse(&moved_src).unwrap();
        assert!(
            missing_sfz_samples(&moved_project, Some(dir.path()))
                .unwrap()
                .is_empty()
        );
    }
}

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
        PreviewTarget::default(),
        sample_rate,
        root,
    )
}

#[derive(Default)]
pub struct PreviewTarget {
    pub root: RootTarget,
    /// A name lookup needs the selected instrument's inventory even when
    /// the project uses numbered sends. It never widens the audible set.
    pub named_port: bool,
}

/// Resolve an authored preview selection over tracks, placements, and optional
/// instrument/output narrowing through the single dependency graph owner so
/// upstream sidechain detectors stay active without leaking audible sends.
pub fn selection_preview<'a>(
    project: &'a Project,
    tracks: &[TrackId],
    placements: &[PlacementId],
    target: PreviewTarget,
    sample_rate: u32,
    root: Option<&Path>,
) -> Result<ResolvedPreview<'a>, String> {
    let named_tap = target.root.instrument.filter(|_| target.named_port);
    let target = target.root;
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
                .native_output_probes(named_tap)
                .map_err(|error| error.to_string())?;
            if probes.is_empty() {
                return Ok(selection);
            }
            probe_outputs(project, probes, sample_rate, root)?
        }
        // A symbolic alias can leave a receiver ambiguous. In that case
        // establish its identity before pruning any possible detector feed.
        Err(error @ PreviewError::NeedsOutputFacts) => {
            let probes = project
                .output_probes_for(None, named_tap)
                .map_err(|e| e.to_string())?;
            let facts = probe_outputs(project, probes, sample_rate, root)?;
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
    missing_sfz_samples_in(project, root, None)
}

/// Inspect the same main and detector routes as a selected playback graph.
/// Without a selection, include all unmuted placements.
pub fn missing_sfz_samples_in(
    project: &Project,
    root: Option<&Path>,
    selection: Option<&oc_dsl::authored::preview::Plan>,
) -> Result<Vec<MissingSfzSample>, String> {
    use oc_dsl::ast::ParamValue;
    use oc_dsl::authored::{ClipContent, Value};
    use std::collections::{BTreeSet, HashMap};

    // Most projects have no SFZ sources. Keep the common path independent
    // of placement count, and never stringify unrelated patch state.
    let mut sfz = project
        .presets
        .iter()
        .filter_map(|preset| {
            let mut label = None;
            for (key, value) in &preset.params {
                if let Some([group, field]) = key.schema_path()
                    && group == "sampler"
                {
                    match (field.as_str(), value) {
                        ("sfz_file", Value::Text(path) | Value::Symbol(path)) => {
                            label = Some(path.as_str())
                        }
                        ("sfz_text", Value::Text(_) | Value::Symbol(_)) => {
                            return Some((preset, "<inline sfz>"));
                        }
                        _ => {}
                    }
                }
            }
            label.map(|path| (preset, path))
        })
        .peekable();
    if sfz.peek().is_none() {
        return Ok(Vec::new());
    }
    let retained = selection.map(|plan| plan.retained_instruments());
    let active = selection.is_none().then(|| project.unmuted_clip_ids());
    let mut active_presets = BTreeSet::new();
    for clip in project.definitions() {
        if active.as_ref().is_some_and(|ids| !ids.contains(&clip.id)) {
            continue;
        }
        if let ClipContent::Instrument(content) = &clip.content {
            active_presets.extend(
                content
                    .instruments
                    .iter()
                    .filter(|inst| retained.as_ref().is_none_or(|ids| ids.contains(&inst.id)))
                    .map(|inst| inst.preset.as_str()),
            );
        }
    }

    let mut sources = HashMap::new();
    let mut missing = Vec::new();
    for (preset, sfz_path) in sfz {
        if !active_presets.contains(preset.name.as_str()) {
            continue;
        }
        let mut params: Vec<(String, ParamValue)> = Vec::new();
        for (key, value) in &preset.params {
            let param_value = match value {
                Value::Text(text) => ParamValue::String(text.clone()),
                Value::Number(num) => ParamValue::Number(*num),
                Value::Bool(flag) => ParamValue::Bool(*flag),
                Value::Symbol(ident) => ParamValue::String(ident.clone()),
                _ => continue,
            };
            params.push((key.canonical_text(), param_value));
        }
        let patch = oc_synth::sampler::patch_from_params_in(&params, root, &mut sources)?;
        for entry in patch.missing_samples {
            missing.push(MissingSfzSample {
                preset: preset.name.clone(),
                sfz_path: sfz_path.to_owned(),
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
    fn selected_preflight_includes_the_detector_and_skips_an_unrelated_bank() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(
            root.path().join("key.sfz"),
            "<region> key=60 sample=missing.wav\n",
        )
        .unwrap();
        let project = oc_dsl::authored::parse(r#"@project
  tempo: 120
@preset p | source: builtin, plugin: "builtin.open_synth"
@preset key_bank | source: builtin, plugin: "builtin.sampler"
  params: {sampler.sfz_file: "key.sfz"}
@preset other_bank | source: builtin, plugin: "builtin.sampler"
  params: {sampler.sfz_file: "not-installed.sfz"}
@bus sum
  effects:
    - duck | compression: threshold=-40dB, ratio=10:1, attack=0.1ms, release=100ms, knee=0dB, makeup=0dB, mix=100%
@clip lead
  - x | preset: p, routes: [sum]
    @0 A4 w
@clip key
  - kick | preset: key_bank, routes: [bus(sum).fx(duck).sidechain1: 100%]
    @0 C4 q
@clip other
  - y | preset: other_bank
    @0 C4 q
@track selected
  clip: lead [0 - 4]
@track control
  clip: key [0 - 4]
@track unrelated
  clip: other [0 - 4]
"#).unwrap();
        let scope = |row: usize| {
            row_preview(
                &project,
                &[project.tracks[row].id],
                48000,
                Some(root.path()),
            )
            .unwrap()
            .lower()
            .unwrap()
            .0
        };
        let check = |row| missing_sfz_samples_in(&project, Some(root.path()), Some(&scope(row)));
        let found = check(0).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].preset, "key_bank");
        assert_eq!(found[0].sample, "missing.wav");
        assert!(check(2).is_err());
        assert!(missing_sfz_samples(&project, Some(root.path())).is_err());
    }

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
@clip tones
  - Tone | preset: Keys
    @0 C4 0.5q v=110

@track "Probe"
  clip: tones [0 - 2]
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

        // Multiple uses of one instrument yield one diagnostic. A muted
        // placement or row alone cannot make an SFZ a render dependency.
        let reused = format!("{src}  clip: tones [2 - 4]\n");
        let parse = |text: &str| oc_dsl::authored::parse(text).unwrap();
        let check = |text: &str| missing_sfz_samples(&parse(text), Some(dir.path())).unwrap();
        assert_eq!(check(&reused), found);
        assert!(check(&src.replace("[0 - 2]", "[0 - 2], mute")).is_empty());
        assert!(check(&src.replace("@track \"Probe\"", "@track \"Probe\" | mute")).is_empty());
        assert!(check(&src.replace("sampler.sfz_file", "sampler.file")).is_empty());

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

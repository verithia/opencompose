//! Separate editable source from read-only playback snapshots. A lowered
//! score never crosses the document publication boundary.
use anyhow::{Context, Result, bail, ensure};
use oc_audio::bounded_file::{FileAccess, ReadError, read_regular_file, read_state_bytes};
use oc_dsl::{
    ast,
    authored::{self, Project, lowering::ScorePurpose},
    diff::compressed::{self, CodecLimits},
};
use oc_engine::authored_routes::{
    self, SamplerCoverageReport, SamplerPreflight, SamplerPreflightOptions,
};
use std::{io::Write, path::Path};

pub(crate) struct AccessNotice {
    pub code: &'static str,
    pub recovery: &'static str,
}

pub(crate) fn access_notice(access: FileAccess) -> AccessNotice {
    match access {
        FileAccess::Missing => AccessNotice {
            code: "project_not_found",
            recovery: "Project file or folder not found. Check the path and reconnect the volume if needed.",
        },
        FileAccess::Denied => AccessNotice {
            code: "project_access_denied",
            recovery: "Project access denied. Check folder and file permissions for the app running this command, then retry.",
        },
        FileAccess::TimedOut => AccessNotice {
            code: "project_access_timeout",
            recovery: "Project access timed out. Check the volume or network connection before retrying.",
        },
        FileAccess::Unavailable => AccessNotice {
            code: "project_unavailable",
            recovery: "Cannot access the project. Check that the file and its folder are readable before retrying.",
        },
    }
}

fn project_read_error(error: ReadError) -> anyhow::Error {
    match error {
        ReadError::Io(access, _) => {
            let notice = access_notice(access);
            anyhow::anyhow!("{}: {}", notice.code, notice.recovery)
        }
        ReadError::Invalid(message) => anyhow::anyhow!("Cannot read project: {message}"),
    }
}

fn bytes(input: &Path) -> Result<Vec<u8>> {
    read_regular_file(input, CodecLimits::default().max_encoded_bytes).map_err(project_read_error)
}

#[test]
fn project_access_diagnostics_preserve_the_reason_without_exposing_paths() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("private-name.ocp");
    let missing = bytes(&path).unwrap_err().to_string();
    assert!(missing.contains("project_not_found") && !missing.contains("private-name"));
    let refused = std::io::Error::new(std::io::ErrorKind::PermissionDenied, "private-name");
    let denied = project_read_error(refused.into()).to_string();
    assert!(denied.contains("project_access_denied") && denied.contains("permissions"));
    assert!(!denied.contains("private-name"));
    std::fs::write(&path, b"contents").unwrap();
    assert_eq!(bytes(&path).unwrap(), b"contents");
}

mod diagnostics;

fn report_version(written: Option<&str>) -> Result<()> {
    if let Some(message) = oc_dsl::version::resolve(written)?.notice() {
        eprintln!("warning: {message}");
    }
    Ok(())
}

fn checked(data: &[u8]) -> Result<Project> {
    let document = authored::parse_bytes(data, Default::default())?;
    diagnostics::require_valid(&authored::validate(&document))?;
    report_version(document.project.version.as_deref())?;
    Ok(document.project)
}

pub fn read(input: &Path) -> Result<Project> {
    checked(&bytes(input)?)
}

pub fn named_row<'a>(names: impl Iterator<Item = &'a str>, track: &str) -> Result<usize> {
    let mut matches = names.enumerate().filter(|(_, name)| *name == track);
    let (index, _) = matches
        .next()
        .with_context(|| format!("track '{track}' not found"))?;
    ensure!(
        matches.next().is_none(),
        "Ambiguous playlist track '{track}'"
    );
    Ok(index)
}

pub enum RenderPurpose<'a> {
    Bounce(&'a str),
    Score(ScorePurpose),
    Stems,
}

pub struct RenderInput {
    pub bounce_taps: Option<authored::lowering::contributions::RowTaps>,
    pub score: ast::Project,
    pub document: Option<Project>,
    pub stem_groups: Option<oc_engine::render::StemGroups>,
    pub missing_sfz_samples: Vec<oc_engine::authored_routes::MissingSfzSample>,
    pub sampler_coverage: SamplerCoverageReport,
}

pub fn render(
    input: &Path,
    purpose: RenderPurpose<'_>,
    sample_rate: Option<u32>,
) -> Result<RenderInput> {
    let data = bytes(input)?;
    if data.starts_with(b"OCPC") || (!data.is_empty() && b"OCPC".starts_with(&data)) {
        let score = compressed::decode_project_with_limits(&data, CodecLimits::default())?;
        report_version(score.ocp_version.as_deref())?;
        let bounce_tracks = match purpose {
            RenderPurpose::Bounce(name) => vec![named_row(
                score.tracks.iter().map(|t| t.name.as_str()),
                name,
            )?],
            _ => Vec::new(),
        };
        return Ok(RenderInput {
            score,
            bounce_taps: (!bounce_tracks.is_empty()).then_some(
                authored::lowering::contributions::RowTaps::Physical(bounce_tracks),
            ),
            document: None,
            stem_groups: None,
            missing_sfz_samples: Vec::new(),
            sampler_coverage: SamplerCoverageReport::default(),
        });
    }
    let document = authored::parse_bytes(&data, Default::default())?;
    report_version(document.project.version.as_deref())?;
    let rate = sample_rate
        .or_else(|| {
            document
                .project
                .export
                .and_then(|settings| settings.sample_rate)
        })
        .unwrap_or(44_100);
    let caps = oc_engine::authored_routes::capabilities(&document.project, rate, Some(root(input)))
        .map_err(anyhow::Error::msg)?;
    diagnostics::require_valid(&authored::validation::validate_with(&document, &caps))?;
    let mut bounce_taps = None;
    let mut bounce_scope = None;
    let has_sampler = authored_routes::has_sfz_samplers(&document.project);
    let (score, stem_groups, contributions) = match purpose {
        RenderPurpose::Bounce(name) => {
            let rows = &document.project.tracks;
            let index = named_row(rows.iter().map(|t| t.name.as_str()), name)?;
            let row = rows[index].id;
            let scope = document
                .project
                .row_print_scope(row, &caps)
                .with_context(|| format!("Cannot bounce track '{name}'"))?;
            let export = scope.lower_with_contributions_and_capabilities(&caps)?;
            let print = export
                .into_row_print(row)
                .with_context(|| format!("Cannot bounce track '{name}'"))?;
            bounce_scope = Some(scope);
            bounce_taps = Some(print.taps);
            (print.score, None, None)
        }
        RenderPurpose::Score(ScorePurpose::Playback) if has_sampler => {
            let export = document.project.lower_playback_with_contributions(&caps)?;
            (export.score, None, Some(export.contributions))
        }
        RenderPurpose::Score(purpose) => (
            document.project.lower_with_capabilities(purpose, &caps)?,
            None,
            None,
        ),
        RenderPurpose::Stems if has_sampler => {
            let (export, groups) =
                oc_engine::render::StemGroups::lower_with_contributions(&document.project, &caps)?;
            (export.score, Some(groups), Some(export.contributions))
        }
        RenderPurpose::Stems => {
            let (score, groups) = oc_engine::render::StemGroups::lower(&document.project, &caps)?;
            (score, Some(groups), None)
        }
    };
    declared_media(&document.project, &score, input)?;
    let SamplerPreflight {
        missing_sfz_samples,
        coverage,
    } = if let Some(contributions) = contributions {
        authored_routes::sampler_preflight(
            &document.project,
            &score,
            &contributions,
            SamplerPreflightOptions {
                cache: None,
                root: Some(root(input)),
                sample_rate: rate,
                source_span: Some(&|id| diagnostics::source_line(&document, id)),
                page: None,
            },
        )
        .map_err(anyhow::Error::msg)?
    } else {
        SamplerPreflight {
            missing_sfz_samples: authored_routes::missing_sfz_samples(
                bounce_scope.as_ref().unwrap_or(&document.project),
                Some(root(input)),
            )
            .map_err(anyhow::Error::msg)?,
            coverage: SamplerCoverageReport::default(),
        }
    };
    Ok(RenderInput {
        bounce_taps,
        score,
        document: Some(document.project),
        stem_groups,
        missing_sfz_samples,
        sampler_coverage: coverage,
    })
}

/// Strip transient sequential editor IDs so semantic round-trip comparison
/// checks authored content rather than post-edit allocation watermarks.
fn strip_transient_ids(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(map) => {
            map.remove("id");
            map.remove("identity_high_water");
            for child in map.values_mut() {
                strip_transient_ids(child);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                strip_transient_ids(item);
            }
        }
        _ => {}
    }
}

fn first_json_diff(a: &serde_json::Value, b: &serde_json::Value, path: &str) -> Option<String> {
    if a == b {
        return None;
    }
    match (a, b) {
        (serde_json::Value::Object(ma), serde_json::Value::Object(mb)) => {
            for (k, va) in ma {
                let child = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                match mb.get(k) {
                    Some(vb) => {
                        if let Some(diff) = first_json_diff(va, vb, &child) {
                            return Some(diff);
                        }
                    }
                    None => return Some(format!("{child}: dropped on reopen")),
                }
            }
            for k in mb.keys() {
                if !ma.contains_key(k) {
                    let child = if path.is_empty() {
                        k.clone()
                    } else {
                        format!("{path}.{k}")
                    };
                    return Some(format!("{child}: added on reopen"));
                }
            }
        }
        (serde_json::Value::Array(aa), serde_json::Value::Array(ab)) => {
            if aa.len() != ab.len() {
                return Some(format!("{path}: length {} != {}", aa.len(), ab.len()));
            }
            for (i, (va, vb)) in aa.iter().zip(ab.iter()).enumerate() {
                let child = format!("{path}[{i}]");
                if let Some(diff) = first_json_diff(va, vb, &child) {
                    return Some(diff);
                }
            }
        }
        _ => {}
    }
    Some(format!("{path}: {a} != {b}"))
}

pub fn canonical(project: &Project) -> Result<String> {
    diagnostics::require_valid(&project.validate())?;
    let (text, reopened) = authored::serialize_and_reopen(project, Default::default())?;
    let canonical_reopened = authored::serialize(&reopened);
    if canonical_reopened != text {
        bail!("Project state serialization is not idempotent");
    }
    if project != &reopened {
        // Reconcile transient numeric editor IDs against the input project so
        // edited documents with non-dense IDs or higher watermarks round-trip
        // cleanly while real semantic differences still fail with a field path.
        let comparable = authored::reconcile_identity(project, &reopened).unwrap_or(reopened);
        let mut lhs = serde_json::to_value(project)?;
        let mut rhs = serde_json::to_value(&comparable)?;
        strip_transient_ids(&mut lhs);
        strip_transient_ids(&mut rhs);
        if let Some(diff) = first_json_diff(&lhs, &rhs, "project") {
            bail!(
                "Project state is not exactly representable as canonical OCP (first mismatch at {diff})"
            );
        }
    }
    Ok(text)
}

pub fn publish(path: &Path, bytes: &[u8]) -> Result<()> {
    let folder = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut staged = tempfile::NamedTempFile::new_in(folder)?;
    staged.write_all(bytes)?;
    if let Ok(metadata) = path.symlink_metadata() {
        if !metadata.is_file() || metadata.permissions().readonly() {
            bail!("Expected a writable regular file");
        }
        staged.as_file().set_permissions(metadata.permissions())?;
    }
    staged.as_file().sync_all()?;
    staged.persist(path)?;
    Ok(())
}
pub fn write(path: &Path, project: &Project) -> Result<()> {
    publish(path, saved_text(project)?.as_bytes())
}

fn saved_text(project: &Project) -> Result<String> {
    // This writer regenerates the entire document. Include the resolved
    // declaration in the canonical round trip, even on the first save.
    let version = oc_dsl::version::resolve(project.version.as_deref())?;
    if !version.assumed() {
        return canonical(project);
    }
    let mut stamped = project.clone();
    stamped.version = Some(version.number().to_owned());
    canonical(&stamped)
}

pub fn compile(input: &Path) -> Result<()> {
    let data = if input == Path::new("-") {
        read_state_bytes(
            std::io::stdin().lock(),
            CodecLimits::default().max_decoded_bytes,
        )
        .map_err(anyhow::Error::msg)?
    } else {
        bytes(input)?
    };
    let raw: serde_json::Value = serde_json::from_slice(&data)?;
    let project: Project = serde_json::from_slice(&data)?;
    if raw != serde_json::to_value(&project)? {
        bail!("Expected complete canonical project state");
    }
    print!("{}", canonical(&project)?);
    Ok(())
}

pub fn parse(input: &Path, json: bool) -> Result<()> {
    let project = read(input)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&project)?);
    } else {
        println!(
            "OK: \"{}\" — {} tracks, {} clips, {} buses, {} sections",
            project.name.as_deref().unwrap_or("untitled"),
            project.tracks.len(),
            project.definitions().count(),
            project.buses.len(),
            project.sections.len()
        );
        for (i, track) in project.tracks.iter().enumerate() {
            println!(
                "  Track {i}: {} — {} placements",
                track.name,
                track.placements.len()
            );
        }
    }
    Ok(())
}

pub fn format(input: &Path, write: bool) -> Result<()> {
    let data = bytes(input)?;
    let source = std::str::from_utf8(&data).context("Project file is not valid UTF-8")?;
    let document = authored::parse_bytes(&data, Default::default())?;
    diagnostics::require_valid(&authored::validate(&document))?;
    let formatted = authored::format_preserving_comments(source, Default::default())?;
    if write {
        publish(input, formatted.as_bytes())?;
        println!("Formatted: {}", input.display());
    } else {
        print!("{formatted}");
    }
    Ok(())
}

pub fn export(input: &Path, output: Option<&Path>) -> Result<()> {
    let project = read(input)?;
    let json = serde_json::to_string_pretty(&project)? + "\n";
    if let Some(path) = output {
        publish(path, json.as_bytes())?;
    } else {
        print!("{json}");
    }
    Ok(())
}

pub(super) fn root(input: &Path) -> &Path {
    input
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

fn authored_media_owners(document: &Project) -> std::collections::HashMap<String, String> {
    use authored::{
        ClipContent, PlacedContent,
        lowering::{instance_key, performance_key},
    };
    use std::collections::HashMap;
    let mut owners = HashMap::new();
    let shared: HashMap<_, _> = document.clips.iter().map(|clip| (clip.id, clip)).collect();
    for row in &document.tracks {
        for placement in &row.placements {
            if row.muted || placement.muted {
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
                for instrument in &content.instruments {
                    owners.insert(
                        performance_key(&clip.name, &instrument.name, placement.id),
                        format!("Track '{}', preset '{}'", row.name, instrument.preset),
                    );
                }
            }
        }
    }
    for definition in document.definitions() {
        if let ClipContent::Sample(_) = &definition.content {
            owners.insert(
                instance_key(&definition.name, "sample"),
                format!("audio clip '{}'", definition.name),
            );
        }
    }
    owners
}

/// Pair engine media diagnostics with the authored owners. Playback names
/// identify instances and occurrences, not the user's preset or clip.
fn declared_media(document: &Project, score: &ast::Project, input: &Path) -> Result<()> {
    use oc_dsl::source_map::SourceOwner;
    let missing = oc_dsl::media::missing_diagnostics(score, root(input));
    if missing.is_empty() {
        return Ok(());
    }
    let owners = authored_media_owners(document);
    let clips = score.audio_clips();
    let mut errors = vec![];
    for (message, subject) in missing {
        let key = match subject.owner {
            SourceOwner::Preset(i) => score.presets.get(i).map(|p| &p.name),
            SourceOwner::AudioClip(i) => clips.get(i).map(|c| &c.track),
            _ => None,
        };
        match key.and_then(|key| owners.get(key)) {
            Some(owner) => errors.push(format!("{owner}: {message}")),
            None => errors.push(message),
        }
    }
    bail!("{}", errors.join("\n"))
}

fn preflight(document: &Project, project: &ast::Project, input: &Path) -> Result<()> {
    let root = root(input);
    declared_media(document, project, input)?;
    oc_engine::render_cache::validate_instrument_media(project, Some(root)).map_err(|error| {
        let owners = authored_media_owners(document);
        let owner = error.preset.as_ref().and_then(|preset| owners.get(preset));
        match owner {
            Some(owner) => anyhow::anyhow!("{owner}: {}", error.cause),
            None => anyhow::Error::msg(error.cause),
        }
    })?;
    oc_engine::audio_clip::validate(project, input.parent()).map_err(anyhow::Error::msg)?;
    let refusals = oc_engine::graph::validate_effect_parameters(project, 48_000, Some(root));
    if !refusals.is_empty() {
        bail!("{}", refusals.join("\n"));
    }
    Ok(())
}

fn playback_capabilities(
    document: &Project,
    input: &Path,
) -> Result<authored::validation::Capabilities> {
    authored_routes::capabilities(document, 48_000, Some(root(input))).map_err(anyhow::Error::msg)
}

pub fn validate_playback(document: &Project, input: &Path) -> Result<()> {
    let caps = playback_capabilities(document, input)?;
    preflight(
        document,
        &document.lower_with_capabilities(ScorePurpose::Playback, &caps)?,
        input,
    )
}

pub use diagnostics::{check, print_sampler_coverage, validate};

pub fn dataset(input: &Path) -> Result<Project, String> {
    let imported = oc_data::midi2dsl::midi_for_authoring(input)?;
    oc_data::midi2dsl::validate_dataset_summary(&imported.summary)?;
    oc_data::midi2dsl::authored_import(&imported)
}

mod variations;

pub fn randomize(
    input: &Path,
    preset: Option<&str>,
    count: u32,
    seed: u64,
    output: &Path,
) -> Result<()> {
    use authored::{PresetSource, Value};
    use oc_dsl::address::{ParameterIdentity, SchemaPath};
    let document = read(input)?;
    let synth = |p: &authored::PresetDefinition| matches!(&p.source,PresetSource::Device{plugin:Some(id),..} if id==oc_synth::synth::PLUGIN_ID);
    let index = document
        .presets
        .iter()
        .position(|p| preset.map_or_else(|| synth(p), |name| p.name == name))
        .context("Project has no OpenSynth preset")?;
    let target = &document.presets[index];
    if !synth(target) {
        bail!("Preset '{}' is not an OpenSynth patch", target.name);
    }
    let numeric = target
        .params
        .iter()
        .all(|(key, v)| !key.is_hosted() && matches!(v, Value::Number(_)));
    let mut base = if numeric {
        target
            .params
            .iter()
            .filter_map(|(key, v)| match v {
                Value::Number(n) => Some((key.canonical_text(), ast::ParamValue::Number(*n))),
                _ => None,
            })
            .collect()
    } else {
        // Ask the playback adapter for native settings. A value such as
        // 50% depends on the receiver's domain, so don't reimplement that
        // conversion here. Only changed settings are written back.
        let schedule = document.schedule()?;
        let key = schedule
            .instances
            .values()
            .find(|instance| instance.preset.id == target.id)
            .map(|instance| instance.name.as_str())
            .context("A patch using units needs an active instrument for conversion")?;
        let projected = document.lower()?;
        projected
            .presets
            .into_iter()
            .find(|p| p.name == key)
            .context("Missing projected patch")?
            .params
    };
    // Projection may bind aliases and indexed keys. Match by receiver, not by
    // display spelling. Preserve the authored parameter identity on edits.
    let receiver =
        |name: &str| authored::synth_receiver_key(name).unwrap_or_else(|| name.to_owned());
    let rules: std::collections::HashMap<_, _> = oc_synth::synth::random::CONSTRAINTS
        .iter()
        .map(|rule| (receiver(rule.param), rule.param))
        .collect();
    let mut original = std::collections::HashMap::new();
    ensure!(
        base.len() == target.params.len(),
        "Missing projected patch parameters"
    );
    for ((key, _), (name, _)) in base.iter_mut().zip(&target.params) {
        let resolved = receiver(key);
        ensure!(
            resolved == receiver(&name.canonical_text()),
            "Unexpected projected patch parameter {key}"
        );
        if let Some(constraint) = rules.get(&resolved) {
            *key = (*constraint).to_owned();
        }
    }
    for ((key, value), pair) in base.iter().zip(&target.params) {
        ensure!(
            original.insert(key.as_str(), (value, pair)).is_none(),
            "Duplicate patch parameter {key}"
        );
    }
    let slug = super::filename_slug(&target.name);
    let variation = |i: u32| -> Result<String> {
        let mut variant = document.clone();
        let params =
            oc_synth::synth::random::randomize_params(&base, seed.wrapping_add(u64::from(i)));
        variant.presets[index].make_mut().params = params
            .into_iter()
            .map(|(key, value)| {
                if let Some(&(before, pair)) = original.get(key.as_str()) {
                    if *before == value {
                        return Ok(pair.clone());
                    }
                    let ast::ParamValue::Number(n) = value else {
                        bail!("Expected a numeric patch setting");
                    };
                    return Ok((pair.0.clone(), Value::Number(n)));
                }
                let ast::ParamValue::Number(n) = value else {
                    bail!("Expected a numeric patch setting");
                };
                let path = SchemaPath::new(key.split('.').map(String::from).collect())
                    .map_err(|e| anyhow::anyhow!("{e:?}"))?;
                Ok((ParameterIdentity::SchemaPath(path), Value::Number(n)))
            })
            .collect::<Result<Vec<_>>>()?;
        saved_text(&variant)
    };
    variations::write(input, output, &slug, count, variation)?;
    for i in 0..count {
        println!("{}", output.join(format!("{slug}-{i:03}.ocp")).display());
    }
    println!(
        "Wrote {count} variation(s) of '{}' to {}",
        target.name,
        output.display()
    );
    Ok(())
}

/// A preset's main inserts run on a dedicated stage before its fader.
/// For inspection only, put that exact chain on the source so the dry
/// pass measures the signal at the leveler. A shared bus is never eligible.
pub fn level_source(project: &Project, score: &mut ast::Project, index: usize) -> Result<String> {
    let source = &mut score.tracks[index];
    let schedule = project.schedule()?;
    let chain = schedule
        .instance_by_name(&source.name)
        .and_then(|instance| {
            instance
                .preset
                .effects
                .iter()
                .find(|group| group.selector.is_main_port())
        })
        .context("Select a single instrument with a main-output leveler")?;
    let stage = score
        .buses
        .iter_mut()
        .find(|b| Some(&b.name) == source.mix.output.as_ref())
        .context("No active main-output insert chain")?;
    if chain.chain.is_empty()
        || !source.mix.sends.is_empty()
        || !source.effects.is_empty()
        || !stage
            .effects
            .iter()
            .map(|e| &e.effect_type)
            .eq(chain.chain.iter().map(|e| &e.device))
        || stage
            .effects
            .iter()
            .any(|e| e.sidechain_source.is_some() || e.bypass)
    {
        bail!("Inspecting a leveler requires one isolated, active main-output insert chain");
    }
    source.effects = std::mem::take(&mut stage.effects);
    Ok(source.name.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_writing_a_project_adds_an_assumed_header() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("project.ocp");
        let source = "// heading\n@project\n";
        std::fs::write(&file, source).unwrap();
        format(&file, true).unwrap();
        let formatted = std::fs::read_to_string(&file).unwrap();
        assert!(formatted.contains("// heading"));
        assert!(!formatted.contains("@ocp"));
        let mut project = read(&file).unwrap();
        assert_eq!(project.version, None);
        write(&file, &project).unwrap();
        let saved = std::fs::read_to_string(&file).unwrap();
        let explicit = read(&file).unwrap();
        assert_eq!(explicit.version.as_deref(), Some(oc_dsl::DSL_VERSION));
        assert!(project.version.is_none());
        write(&file, &explicit).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), saved);
        project.version = Some("9.9.9".into());
        assert!(write(&file, &project).is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), saved);
        let invalid = "@ocp \"9.9.9\"\n@project\n";
        std::fs::write(&file, invalid).unwrap();
        assert!(read(&file).is_err());
        assert!(format(&file, true).is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), invalid);
    }

    #[test]
    fn canonical_roundtrip_accepts_reindexed_edited_project() {
        let before = "@preset p | source: builtin\n@clip a\n  - v | preset: p\n    @0 C4 q\n@track t\n  clip: a [1:1 - 2:1]\n";
        let after = "@preset p | source: builtin\n@clip a\n  - v | preset: p\n    @0 C4 q\n    @1 D4 q\n    @2 E4 q\n@track t\n  clip: a [1:1 - 2:1]\n  clip: a [3:1 - 4:1]\n";
        let initial = authored::parse(before).unwrap();
        let parsed = authored::parse(after).unwrap();
        // Reconciling assigns non-dense IDs above the initial watermark.
        let edited = authored::reconcile_identity(&initial, &parsed).unwrap();
        assert!(edited.identity_high_water > 0);
        let text = canonical(&edited).expect("reindexed edited project must compile canonically");
        let reparsed = authored::parse(&text).unwrap();
        assert_eq!(reparsed.clips[0].name, "a");
        assert_eq!(reparsed.tracks[0].name, "t");
        assert_eq!(reparsed.tracks[0].placements.len(), 2);
    }
}

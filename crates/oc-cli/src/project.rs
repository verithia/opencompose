//! Separate editable source from read-only playback snapshots. A lowered
//! score never crosses the document publication boundary.
use anyhow::{Context, Result, bail};
use oc_audio::bounded_file::{read_regular_state_file, read_state_bytes};
use oc_dsl::{
    ast,
    authored::{self, Project},
    diff::compressed::{self, CodecLimits},
};
use std::{io::Write, path::Path};

fn bytes(input: &Path) -> Result<Vec<u8>> {
    read_regular_state_file(input, CodecLimits::default().max_encoded_bytes)
        .map_err(anyhow::Error::msg)
        .with_context(|| format!("Cannot read project {}", input.display()))
}

pub fn read(input: &Path) -> Result<Project> {
    Ok(authored::parse(std::str::from_utf8(&bytes(input)?)?)?)
}

pub fn render(input: &Path) -> Result<(ast::Project, Option<Project>)> {
    let data = bytes(input)?;
    if data.starts_with(b"OCPC") || (!data.is_empty() && b"OCPC".starts_with(&data)) {
        return Ok((
            compressed::decode_project_with_limits(&data, CodecLimits::default())?,
            None,
        ));
    }
    let project = authored::parse(std::str::from_utf8(&data)?)?;
    let score = crate::samples::render(&project)?;
    declared_media(&project, &score, input)?;
    Ok((score, Some(project)))
}

pub fn canonical(project: &Project) -> Result<String> {
    let text = authored::serialize(project);
    let reopened = authored::parse(&text)?;
    if project != &reopened || authored::serialize(&reopened) != text {
        bail!("Project state is not exactly representable as canonical OCP");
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
    publish(path, canonical(project)?.as_bytes())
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
    project.schedule()?;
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
    let project = read(input)?;
    if write {
        self::write(input, &project)?;
        println!("Formatted: {}", input.display());
    } else {
        print!("{}", canonical(&project)?);
    }
    Ok(())
}

pub fn export(input: &Path, output: Option<&Path>) -> Result<()> {
    let project = read(input)?;
    project.schedule()?;
    let json = serde_json::to_string_pretty(&project)? + "\n";
    if let Some(path) = output {
        publish(path, json.as_bytes())?;
    } else {
        print!("{json}");
    }
    Ok(())
}

fn root(input: &Path) -> &Path {
    input
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

/// Pair engine media diagnostics with the authored owners. Playback names
/// identify instances and occurrences, not the user's preset or clip.
fn declared_media(document: &Project, score: &ast::Project, input: &Path) -> Result<()> {
    use authored::{ClipContent, PlacedContent, lowering::instance_key};
    use oc_dsl::source_map::SourceOwner;
    use std::collections::HashMap;
    let missing = oc_dsl::media::missing_diagnostics(score, root(input));
    if missing.is_empty() {
        return Ok(());
    }
    let mut owners = HashMap::new();
    let mut rows = HashMap::new();
    for row in &document.tracks {
        for placement in &row.placements {
            let name = match &placement.content {
                PlacedContent::Inline(c) => &c.name,
                PlacedContent::Shared(r) => &r.name,
            };
            if !row.muted && !placement.muted {
                rows.entry(name).or_insert(&row.name);
            }
        }
    }
    for definition in document.definitions() {
        match &definition.content {
            ClipContent::Instrument(clip) => {
                for instrument in &clip.instruments {
                    let Some(row) = rows.get(&definition.name) else {
                        continue;
                    };
                    owners.insert(
                        instance_key(&definition.name, &instrument.name),
                        format!("Track '{row}', preset '{}'", instrument.preset),
                    );
                }
            }
            ClipContent::Sample(_) => {
                owners.insert(
                    instance_key(&definition.name, "sample"),
                    format!("audio clip '{}'", definition.name),
                );
            }
            ClipContent::Automation(_) => {}
        }
    }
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
    oc_engine::audio_clip::validate(project, input.parent()).map_err(anyhow::Error::msg)?;
    let refusals = oc_engine::graph::validate_effect_parameters(project, 48_000, Some(root));
    if !refusals.is_empty() {
        bail!("{}", refusals.join("\n"));
    }
    Ok(())
}

pub fn validate_playback(document: &Project, input: &Path) -> Result<()> {
    preflight(document, &crate::samples::render(document)?, input)
}

pub fn check(input: &Path, json: bool, playback: bool) -> Result<()> {
    let data = bytes(input)?;
    let document = authored::parse_document(std::str::from_utf8(&data)?);
    let mut diagnostics = Vec::new();
    let result = match document {
        Ok(doc) => {
            for warning in doc.warnings {
                diagnostics.push(serde_json::json!({"code":format!("{:?}",warning.kind),"severity":"warning","hint":warning.hint,"start":warning.span.start(),"end":warning.span.end()}));
            }
            if playback {
                validate_playback(&doc.project, input)
            } else {
                doc.project
                    .schedule()
                    .map(|_| ())
                    .map_err(anyhow::Error::from)
            }
        }
        Err(error) => {
            diagnostics.push(serde_json::json!({"code":"authored.syntax","severity":"error","message":error.kind.to_string(),"start":error.span.start(),"end":error.span.end()}));
            Err(error.into())
        }
    };
    if json {
        if let Err(error) = &result
            && !diagnostics.iter().any(|d| d["severity"] == "error")
        {
            diagnostics.push(serde_json::json!({"code":"project.preflight","category":"playback","severity":"error","message":error.to_string()}));
        }
        println!(
            "{}",
            serde_json::to_string_pretty(
                &serde_json::json!({"valid":result.is_ok(),"diagnostics":diagnostics})
            )?
        );
    } else if result.is_ok() {
        println!("Valid: {}", input.display());
    }
    result
}

/// Playlist rows may contain multiple instruments, and a reused definition
/// may sound on several rows. A single-track operation needs a one-to-one
/// mapping. Selecting a row must never include a neighbor's performance.
pub fn track_index(project: &Project, score: &ast::Project, row_index: usize) -> Result<usize> {
    use authored::{ClipContent, PlacedContent, lowering::instance_key};
    let row = project
        .tracks
        .get(row_index)
        .context("Unknown track index")?;
    let mut keys = std::collections::BTreeSet::new();
    let shared: std::collections::HashMap<_, _> = project.clips.iter().map(|c| (c.id, c)).collect();
    let other_uses: std::collections::HashSet<_> = project
        .tracks
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != row_index)
        .flat_map(|(_, row)| &row.placements)
        .filter_map(|p| match &p.content {
            PlacedContent::Shared(r) => r.id,
            _ => None,
        })
        .collect();
    for placement in &row.placements {
        let clip = match &placement.content {
            PlacedContent::Inline(c) => c.as_ref(),
            PlacedContent::Shared(r) => shared
                .get(&r.id.context("Unknown clip")?)
                .copied()
                .context("Missing clip")?,
        };
        if other_uses.contains(&clip.id) {
            bail!("Track '{}' shares a source with another row", row.name);
        }
        match &clip.content {
            ClipContent::Instrument(content) => {
                for entry in &content.instruments {
                    keys.insert(instance_key(&clip.name, &entry.name));
                }
            }
            ClipContent::Sample(_) => {
                keys.insert(instance_key(&clip.name, "sample"));
            }
            ClipContent::Automation(_) => {}
        }
    }
    if keys.len() != 1 {
        bail!(
            "Track '{}' must select exactly one playback source",
            row.name
        );
    }
    score
        .tracks
        .iter()
        .position(|t| keys.contains(&t.name))
        .context("Track has no active source")
}

pub fn dataset(input: &Path) -> Result<Project, String> {
    let imported = oc_data::midi2dsl::midi_for_authoring(input)?;
    oc_data::midi2dsl::validate_dataset_summary(&imported.summary)?;
    oc_data::midi2dsl::authored_import(&imported)
}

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
    let base = if numeric {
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
            .iter()
            .find(|(_, instance)| instance.preset.id == target.id)
            .map(|(key, _)| key)
            .context("A patch using units needs an active instrument for conversion")?;
        let projected = document.lower()?;
        let settings = projected
            .presets
            .into_iter()
            .find(|p| &p.name == key)
            .context("Missing projected patch")?
            .params;
        if !settings
            .iter()
            .map(|(k, _)| k.as_str())
            .eq(target.params.iter().map(|(k, _)| k.canonical_text()))
        {
            bail!("Randomization requires built-in parameter names");
        }
        settings
    };
    let original: std::collections::HashMap<_, _> = base
        .iter()
        .zip(&target.params)
        .map(|((key, value), pair)| (key.as_str(), (value, pair)))
        .collect();
    let slug = super::filename_slug(&target.name);
    let variation = |i: u32| -> Result<String> {
        let mut variant = document.clone();
        let params =
            oc_synth::synth::random::randomize_params(&base, seed.wrapping_add(u64::from(i)));
        variant.presets[index].params = params
            .into_iter()
            .map(|(key, value)| {
                if let Some((before, pair)) = original.get(key.as_str())
                    && **before == value
                {
                    return Ok((*pair).clone());
                }
                let ast::ParamValue::Number(n) = value else {
                    bail!("Expected a numeric patch setting");
                };
                let path = SchemaPath::new(key.split('.').map(String::from).collect())
                    .map_err(|e| anyhow::anyhow!("{e:?}"))?;
                Ok((ParameterIdentity::SchemaPath(path), Value::Number(n)))
            })
            .collect::<Result<Vec<_>>>()?;
        canonical(&variant)
    };
    // Validate every conversion before publishing the first variation.
    // Recompute by seed rather than accumulating N complete documents.
    for i in 0..count {
        variation(i)?;
    }
    std::fs::create_dir_all(output)?;
    for i in 0..count {
        let path = output.join(format!("{slug}-{i:03}.ocp"));
        publish(&path, variation(i)?.as_bytes())?;
        println!("{}", path.display());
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
pub fn level_source(project: &Project, score: &mut ast::Project, row: usize) -> Result<String> {
    let index = track_index(project, score, row)?;
    let source = &mut score.tracks[index];
    let schedule = project.schedule()?;
    let chain = schedule
        .instances
        .get(&source.name)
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

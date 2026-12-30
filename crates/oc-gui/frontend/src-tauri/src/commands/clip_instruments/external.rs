//! Browse and copy self-contained presets from another `.ocp` project (`IP06`).
//! Copies required media, SFZ, and state files into the destination project so
//! the destination reopens cleanly even when the source project is offline.
use super::*;
use oc_dsl::{
    ast::CreateFrom,
    authored::{EffectId, parse as parse_authored},
    source_map::SourceLimits,
};
use std::{
    collections::HashMap,
    fs,
    io::Read,
    path::{Component, Path, PathBuf},
};

mod workspace_copy;
pub(crate) use workspace_copy::{CopyOptions, prepare_copy, workspace_catalog};

#[derive(Debug, Clone, Serialize)]
pub(crate) struct ExternalAsset {
    pub(crate) field: String,
    pub(crate) path: String,
    pub(crate) exists: bool,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct ExternalPreset {
    pub(crate) name: String,
    pub(crate) kind: &'static str,
    pub(crate) detail: String,
    pub(crate) effect_count: usize,
    pub(crate) assets: Vec<ExternalAsset>,
    pub(crate) missing_assets: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct ExternalProjectCatalog {
    pub(crate) project_name: String,
    pub(crate) path: String,
    pub(crate) presets: Vec<ExternalPreset>,
}

fn read_bounded_ocp(path: &Path) -> Result<String, Issue> {
    let max_bytes = SourceLimits::default().max_source_bytes();
    let file = fs::File::open(path).map_err(|err| {
        Issue::refusal(
            "clip.external_project",
            format!("Cannot open external project: {err}"),
        )
    })?;
    let mut text = String::new();
    let mut limited = file.take((max_bytes + 1) as u64);
    limited.read_to_string(&mut text).map_err(|err| {
        Issue::refusal(
            "clip.external_project",
            format!("Cannot read external project: {err}"),
        )
    })?;
    if text.len() > max_bytes {
        return Err(Issue::refusal(
            "clip.external_project",
            "External project exceeds the maximum supported source size.",
        ));
    }
    Ok(text)
}

fn resolve_asset_path(base_dir: &Path, raw: &str) -> PathBuf {
    let p = Path::new(raw);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        base_dir.join(p)
    }
}

fn extract_sfz_opcode_value(rest: &str) -> &str {
    // SFZ allows spaces in paths; values end before the next `opcode=` or `<header>`.
    let mut end = rest.len();
    for (idx, _) in rest.match_indices([' ', '\t']) {
        let after = rest[idx..].trim_start();
        if after.starts_with('<') {
            end = idx;
            break;
        }
        let token = after.split_whitespace().next().unwrap_or("");
        if let Some((lhs, _)) = token.split_once('=')
            && !lhs.is_empty()
            && lhs.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            end = idx;
            break;
        }
    }
    rest[..end].trim()
}

/// Collect relative `sample=` paths referenced by an SFZ instrument file.
fn collect_sfz_samples(sfz_path: &Path) -> Vec<String> {
    let Ok(file) = fs::File::open(sfz_path) else {
        return Vec::new();
    };
    let mut text = String::new();
    if file
        .take(4 * 1024 * 1024)
        .read_to_string(&mut text)
        .is_err()
    {
        return Vec::new();
    }
    let mut default_path = String::new();
    let mut samples = Vec::new();
    for raw_line in text.lines() {
        let line = raw_line.split("//").next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.split("default_path=").nth(1) {
            default_path = extract_sfz_opcode_value(rest).replace('\\', "/");
        }
        if let Some(rest) = line.split("sample=").nth(1) {
            let sample = extract_sfz_opcode_value(rest).replace('\\', "/");
            if !sample.is_empty() {
                let full = if default_path.is_empty() || Path::new(&sample).is_absolute() {
                    sample
                } else {
                    format!("{default_path}{sample}")
                };
                if !samples.contains(&full) {
                    samples.push(full);
                }
            }
        }
    }
    samples
}

fn collect_preset_assets(source_dir: &Path, preset: &PresetDefinition) -> Vec<ExternalAsset> {
    let mut assets = Vec::new();
    let mut push = |field: &str, raw: &str| {
        let resolved = resolve_asset_path(source_dir, raw);
        let exists = resolved.is_file();
        assets.push(ExternalAsset {
            field: field.to_owned(),
            path: raw.to_owned(),
            exists,
        });
        if exists
            && resolved
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("sfz"))
            && let Some(sfz_dir) = resolved.parent()
        {
            for sample in collect_sfz_samples(&resolved) {
                let sample_path = resolve_asset_path(sfz_dir, &sample);
                assets.push(ExternalAsset {
                    field: "sfz.sample".to_owned(),
                    path: sample,
                    exists: sample_path.is_file(),
                });
            }
        }
    };

    if let PresetSource::Device {
        file: Some(path), ..
    } = &preset.source
    {
        push("file", path);
    }
    if let PresetSource::Kit { layers, .. } = &preset.source {
        for layer in layers {
            push("layer.sample", &layer.sample);
        }
    }
    if let Some(state) = &preset.state {
        push("state", state);
    }
    if let Some(CreateFrom::File(path)) = &preset.create_from {
        push("create_from", path);
    }
    assets
}

pub(super) fn inspect_external_project(path: &Path) -> Result<ExternalProjectCatalog, Issue> {
    let source_dir = path.parent().ok_or_else(|| {
        Issue::refusal("clip.external_project", "External project path is invalid.")
    })?;
    let text = read_bounded_ocp(path)?;
    let project = parse_authored(&text).map_err(|err| {
        Issue::refusal(
            "clip.external_project",
            format!("External project could not be parsed: {err}"),
        )
    })?;
    let project_name = project
        .name
        .clone()
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| {
            path.file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("Project")
                .to_owned()
        });
    let presets = project
        .presets
        .iter()
        .map(|preset| {
            let (kind, detail) = plan::preset_kind_and_detail(preset);
            let effect_count = preset.effects.iter().map(|g| g.chain.len()).sum();
            let assets = collect_preset_assets(source_dir, preset);
            let missing_assets = assets
                .iter()
                .filter(|a| !a.exists)
                .map(|a| a.path.clone())
                .collect();
            ExternalPreset {
                name: preset.name.clone(),
                kind,
                detail,
                effect_count,
                assets,
                missing_assets,
            }
        })
        .collect();
    Ok(ExternalProjectCatalog {
        project_name,
        path: path.to_string_lossy().into_owned(),
        presets,
    })
}

fn sanitize_slug(name: &str) -> String {
    let mut slug = String::new();
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            slug.push(ch.to_ascii_lowercase());
        } else if !slug.ends_with('-') && !slug.is_empty() {
            slug.push('-');
        }
    }
    let slug = slug.trim_matches('-');
    if slug.is_empty() {
        "preset".to_owned()
    } else {
        slug.chars().take(48).collect()
    }
}

fn safe_relative_subpath(raw: &str) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in Path::new(&raw.replace('\\', "/")).components() {
        if let Component::Normal(part) = comp {
            out.push(part);
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from("asset.bin")
    } else {
        out
    }
}

fn to_posix(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// Remove any newly copied asset files if publishing fails after staging.
pub(in crate::commands) struct StagedFiles(Vec<PathBuf>);

impl StagedFiles {
    pub(super) fn empty() -> Self {
        Self(Vec::new())
    }

    pub(super) fn extend(&mut self, mut other: Self) {
        self.0.append(&mut other.0);
    }

    pub(in crate::commands) fn clear_keep(&mut self) {
        self.0.clear();
    }
}

impl Drop for StagedFiles {
    fn drop(&mut self) {
        for path in self.0.iter().rev() {
            let _ = fs::remove_file(path);
        }
    }
}

/// Load a preset from an external `.ocp` project, verify all referenced assets,
/// copy required files into the destination project, and return a standalone
/// `PresetDefinition` with no provenance link back to the source project.
pub(super) fn stage_external_preset(
    source_project_path: &Path,
    preset_name: &str,
    dest_project_path: Option<&Path>,
    existing_preset_names: &[String],
    ids: &mut Ids,
) -> Result<(PresetDefinition, StagedFiles), Issue> {
    let source_dir = source_project_path.parent().ok_or_else(|| {
        Issue::refusal("clip.external_project", "External project path is invalid.")
    })?;
    let text = read_bounded_ocp(source_project_path)?;
    let external = parse_authored(&text).map_err(|err| {
        Issue::refusal(
            "clip.external_project",
            format!("External project could not be parsed: {err}"),
        )
    })?;
    let found = find_preset(&external, preset_name)?;

    let assets = collect_preset_assets(source_dir, found);
    let missing: Vec<&str> = assets
        .iter()
        .filter(|a| !a.exists)
        .map(|a| a.path.as_str())
        .collect();
    if !missing.is_empty() {
        return Err(Issue::refusal(
            "clip.external_asset_missing",
            format!(
                "Cannot copy preset '{}': missing asset file(s): {}",
                found.name,
                missing.join(", ")
            ),
        ));
    }

    let mut copied = found.clone();
    let needs_files = !assets.is_empty();
    let mut staged_paths = StagedFiles::empty();
    if needs_files {
        let dest_dir = dest_project_path.and_then(Path::parent).ok_or_else(|| {
            Issue::refusal(
                "clip.project_unsaved",
                "Save this project before importing a preset with local media or state files.",
            )
        })?;
        let final_name = available(
            &found.name,
            existing_preset_names.iter().map(String::as_str),
        );
        let slug = sanitize_slug(&final_name);
        let import_root_rel = PathBuf::from("media").join("imported").join(&slug);
        let mut copied_map: HashMap<PathBuf, PathBuf> = HashMap::new();

        let copy_one = |src: &Path,
                        rel_hint: &Path,
                        copied_map: &mut HashMap<PathBuf, PathBuf>,
                        staged: &mut StagedFiles|
         -> Result<String, Issue> {
            let canonical_src = fs::canonicalize(src).unwrap_or_else(|_| src.to_path_buf());
            if let Some(existing_rel) = copied_map.get(&canonical_src) {
                return Ok(to_posix(existing_rel));
            }
            let base_rel = import_root_rel.join(rel_hint);
            let mut candidate_rel = base_rel.clone();
            let mut suffix = 2usize;
            while dest_dir.join(&candidate_rel).exists() {
                let stem = base_rel
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("asset");
                let ext = base_rel.extension().and_then(|s| s.to_str());
                let file_name = match ext {
                    Some(ext) => format!("{stem}_{suffix}.{ext}"),
                    None => format!("{stem}_{suffix}"),
                };
                candidate_rel = base_rel.with_file_name(file_name);
                suffix += 1;
            }
            let abs_dest = dest_dir.join(&candidate_rel);
            if let Some(parent) = abs_dest.parent() {
                fs::create_dir_all(parent).map_err(|err| {
                    Issue::refusal(
                        "clip.external_copy",
                        format!("Failed to create destination folder: {err}"),
                    )
                })?;
            }
            fs::copy(src, &abs_dest).map_err(|err| {
                Issue::refusal(
                    "clip.external_copy",
                    format!("Failed to copy asset '{}': {err}", src.display()),
                )
            })?;
            staged.0.push(abs_dest);
            copied_map.insert(canonical_src, candidate_rel.clone());
            Ok(to_posix(&candidate_rel))
        };

        if let PresetSource::Device {
            file: Some(raw_file),
            ..
        } = &mut copied.source
        {
            let src = resolve_asset_path(source_dir, raw_file);
            if src
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("sfz"))
            {
                // Copy SFZ and all referenced samples preserving their relative paths
                // under the same imported subfolder so the SFZ loads offline.
                let sfz_dir = src.parent().unwrap_or(source_dir);
                let sfz_name = src
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("instrument.sfz");
                let sfz_rel = PathBuf::from(sfz_name);
                let new_sfz = copy_one(&src, &sfz_rel, &mut copied_map, &mut staged_paths)?;
                for sample in collect_sfz_samples(&src) {
                    let sample_src = resolve_asset_path(sfz_dir, &sample);
                    let sample_rel = safe_relative_subpath(&sample);
                    let _ = copy_one(&sample_src, &sample_rel, &mut copied_map, &mut staged_paths)?;
                }
                *raw_file = new_sfz;
            } else {
                let rel = safe_relative_subpath(raw_file);
                *raw_file = copy_one(&src, &rel, &mut copied_map, &mut staged_paths)?;
            }
        }
        if let PresetSource::Kit { layers, .. } = &mut copied.source {
            for layer in layers {
                let src = resolve_asset_path(source_dir, &layer.sample);
                let rel = safe_relative_subpath(&layer.sample);
                layer.sample = copy_one(&src, &rel, &mut copied_map, &mut staged_paths)?;
            }
        }
        if let Some(state) = &mut copied.state {
            let src = resolve_asset_path(source_dir, state);
            let rel = safe_relative_subpath(state);
            *state = copy_one(&src, &rel, &mut copied_map, &mut staged_paths)?;
        }
        if let Some(CreateFrom::File(path)) = &mut copied.create_from {
            let src = resolve_asset_path(source_dir, path);
            let rel = safe_relative_subpath(path);
            *path = copy_one(&src, &rel, &mut copied_map, &mut staged_paths)?;
        }
    }

    copied.id = PresetId(ids.next()?);
    copied.name = available(
        &found.name,
        existing_preset_names.iter().map(String::as_str),
    );
    for group in &mut copied.effects {
        for effect in &mut group.chain {
            effect.id = EffectId(ids.next()?);
        }
    }

    Ok((copied, staged_paths))
}

fn find_preset<'a>(project: &'a Project, name: &str) -> Result<&'a PresetDefinition, Issue> {
    let mut matches = project.presets.iter().filter(|preset| preset.name == name);
    let preset = matches.next().ok_or_else(|| {
        Issue::refusal(
            "clip.external_preset",
            "The selected preset was not found in the external project.",
        )
    })?;
    if matches.next().is_some() {
        return Err(Issue::refusal(
            "clip.external_preset",
            "The external project contains more than one preset with that name.",
        ));
    }
    Ok(preset)
}

pub(super) async fn list_presets(path: String) -> Result<ExternalProjectCatalog, Issue> {
    run_blocking(move || Ok(inspect_external_project(Path::new(&path))))
        .await
        .map_err(clip_scoped::publication)?
}

//! Restrict an agent copy to the selected workspace and publish only the
//! selected preset and the portable files it actually depends on.
use super::*;
use crate::{
    commands::{clip_local::DeclarationChange, handoff::HandoffMedia, shared::ProjectMedia},
    project_ownership::open_directory_handle,
    project_resources::MAX_TOTAL_BYTES,
    state::clip_document::ClipDocument,
};
use oc_audio::bounded_file::{BoundedRegularFile, FileAccess, ReadError};
use oc_dsl::{
    ast::EffectType,
    authored::{self, Value},
    media::{self, MediaKind},
};
use oc_synth::{
    sampler,
    synth::{self, document::PatchDocument},
};
use sha2::{Digest, Sha256};

mod hosted;

const MAX_FILES: usize = 128;
const MAX_FILE_BYTES: usize = 64 * 1024 * 1024;
const MAX_SFZ_BYTES: usize = 4 * 1024 * 1024;
const MAX_PATH_BYTES: usize = 4096;
const MAX_PRESET_NAME_BYTES: usize = 1024;

pub(crate) struct PreparedCopy {
    pub(crate) preset_name: String,
    pub(crate) asset_count: usize,
    pub(crate) plugin_dependencies_unverified: bool,
    pub(crate) changes: Vec<DeclarationChange>,
    pub(crate) preset: PresetDefinition,
    pub(crate) media: Option<HandoffMedia>,
}

#[derive(Default)]
pub(crate) struct CopyOptions<'a> {
    pub(crate) source_sha256: Option<&'a str>,
    pub(crate) keep_destination_effects: bool,
}

struct WorkspaceSource {
    path: PathBuf,
    project: Project,
    source_sha256: String,
    pin: fs::File,
}

#[derive(Serialize)]
pub(crate) struct WorkspaceCatalog {
    source_project: String,
    source_sha256: String,
    presets: Vec<WorkspacePreset>,
    total: usize,
    next_offset: Option<usize>,
}

#[derive(Serialize)]
struct WorkspacePreset {
    name: String,
    kind: &'static str,
    effect_count: usize,
}

pub(crate) fn workspace_catalog(
    workspace: &Path,
    media: &ProjectMedia,
    source_project: &str,
    source_sha256: Option<&str>,
    offset: usize,
    limit: usize,
) -> Result<WorkspaceCatalog, Issue> {
    let source = read_project(workspace, media, source_project, source_sha256)?;
    let mut presets = Vec::new();
    let path_bytes = serde_json::to_vec(source_project)
        .map_err(|_| project_refusal())?
        .len();
    let mut bytes = crate::ai::agent_loop::wire::MAX_SENT_CHARS.saturating_sub(path_bytes + 512);
    if bytes <= 128 {
        return Err(project_refusal());
    }
    // Use preset ordinals for paging so a bounded response stays stable under
    // the source witness, including names too long to import.
    let mut next = offset;
    for preset in source.project.presets.iter().skip(offset) {
        if preset.name.len() <= MAX_PRESET_NAME_BYTES {
            let (kind, _) = plan::preset_kind_and_detail(preset);
            let item = WorkspacePreset {
                name: preset.name.clone(),
                kind,
                effect_count: preset.effects.iter().map(|group| group.chain.len()).sum(),
            };
            let len = serde_json::to_vec(&item)
                .map_err(|_| project_refusal())?
                .len()
                + 1;
            if presets.len() >= limit || len > bytes {
                break;
            }
            bytes -= len;
            presets.push(item);
        }
        next += 1;
    }
    let total = source.project.presets.len();
    Ok(WorkspaceCatalog {
        source_project: source_project.to_owned(),
        source_sha256: source.source_sha256,
        presets,
        total,
        next_offset: (next > offset && next < total).then_some(next),
    })
}

pub(crate) fn prepare_copy(
    workspace: &Path,
    document: &ClipDocument,
    media: &ProjectMedia,
    source_project: &str,
    name: &str,
    dry_run: bool,
    options: CopyOptions<'_>,
) -> Result<PreparedCopy, Issue> {
    if name.len() > MAX_PRESET_NAME_BYTES {
        return Err(name_refusal());
    }
    let source = read_project(workspace, media, source_project, options.source_sha256)?;
    let mut preset = find_preset(&source.project, name)?.clone();
    if document.named_preset_slot(name).is_ok() {
        for suffix in 2..=document.project.presets.len() + 1 {
            let candidate = format!("{name} {suffix}");
            if document.named_preset_slot(&candidate).is_err() {
                preset.name = candidate;
                break;
            }
        }
    }
    if preset.name.len() > MAX_PRESET_NAME_BYTES {
        return Err(name_refusal());
    }
    let name = HandoffMedia::preset_directory().map_err(|_| publication_refusal())?;
    let source_dir = source.path.parent().ok_or_else(project_refusal)?;
    let mut package = Package {
        workspace,
        pin: source.pin,
        name,
        bytes: 0,
        state_bytes_checked: 0,
        plugin_dependencies_unverified: false,
        assets: HashMap::new(),
        files: Vec::new(),
    };
    if options.keep_destination_effects {
        preset.effects.clear();
    }
    package.rewrite_preset(&mut preset, source_dir)?;
    let dsl =
        authored::serialize_preset(&source.project, &preset).map_err(|_| project_refusal())?;
    let asset_count = package.files.len();
    let staged = if asset_count == 0 {
        None
    } else if dry_run {
        HandoffMedia::preset_destination(media, workspace).map_err(|_| publication_refusal())?;
        None
    } else {
        Some(
            HandoffMedia::stage_preset(media, workspace, package.pin, &package.name, package.files)
                .map_err(|_| publication_refusal())?,
        )
    };
    Ok(PreparedCopy {
        preset_name: preset.name.clone(),
        asset_count,
        plugin_dependencies_unverified: package.plugin_dependencies_unverified,
        changes: vec![DeclarationChange::Insert {
            dsl: dsl.trim().to_owned(),
            after: None,
            declaration_base: None,
        }],
        preset,
        media: staged,
    })
}

fn read_project(
    workspace: &Path,
    media: &ProjectMedia,
    source_project: &str,
    expected_sha256: Option<&str>,
) -> Result<WorkspaceSource, Issue> {
    let path = portable_path(source_project).map_err(|_| project_refusal())?;
    if !path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("ocp"))
        || media.path.as_ref() == Some(&workspace.join(&path))
        || !workspace.is_absolute()
        || workspace.canonicalize().ok().as_deref() != Some(workspace)
    {
        return Err(project_refusal());
    }
    let pin = open_directory_handle(workspace).ok_or_else(project_refusal)?;
    let limits = SourceLimits::default();
    let (bytes, _) = BoundedRegularFile::open_beneath_directory(
        workspace,
        &pin,
        &path,
        limits.max_source_bytes(),
    )
    .and_then(BoundedRegularFile::read_with_handle)
    .map_err(|_| project_refusal())?;
    let source_sha256 = format!("{:x}", Sha256::digest(&bytes));
    if expected_sha256.is_some_and(|expected| expected != source_sha256) {
        return Err(Issue::refusal(
            "clip.external_stale",
            "The source project changed. Query its presets again.",
        ));
    }
    let project = authored::parse_bytes(&bytes, limits)
        .map_err(|_| project_refusal())?
        .project;
    Ok(WorkspaceSource {
        path,
        project,
        source_sha256,
        pin,
    })
}

fn project_refusal() -> Issue {
    Issue::refusal(
        "clip.external_project",
        "Choose another readable .ocp project inside the current workspace.",
    )
}

fn name_refusal() -> Issue {
    Issue::refusal(
        "clip.external_preset",
        "Preset names must fit within 1 KiB.",
    )
}

fn asset_refusal() -> Issue {
    Issue::refusal(
        "clip.external_asset",
        "A preset resource is unavailable, outside the workspace, or exceeds the copy limits.",
    )
}

fn unsupported() -> Issue {
    Issue::refusal(
        "clip.external_asset_unsupported",
        "This preset uses a resource whose dependencies cannot be verified for an automatic copy.",
    )
}

fn publication_refusal() -> Issue {
    Issue::refusal(
        "clip.external_copy",
        "Cannot stage preset resources in the saved project folder.",
    )
}

fn portable_path(raw: &str) -> Result<PathBuf, Issue> {
    if raw.is_empty()
        || raw.len() > MAX_PATH_BYTES
        || raw.contains(':')
        || raw.chars().any(char::is_control)
    {
        return Err(asset_refusal());
    }
    let path = PathBuf::from(raw.replace('\\', "/"));
    let mut relative = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => relative.push(part),
            Component::CurDir => {}
            _ => return Err(asset_refusal()),
        }
    }
    if relative.components().count() > 32 {
        return Err(asset_refusal());
    }
    Ok(relative)
}

#[derive(Clone, Copy, Hash, PartialEq, Eq)]
enum Format {
    Plain,
    Sfz,
    OpenSynth,
    PluginState,
}

#[derive(Clone, Copy)]
enum SfzOutput {
    PackageRelative,
    ProjectRelative,
}

struct Package<'a> {
    workspace: &'a Path,
    pin: fs::File,
    name: String,
    bytes: usize,
    state_bytes_checked: usize,
    plugin_dependencies_unverified: bool,
    assets: HashMap<(PathBuf, Format), usize>,
    files: Vec<(String, Vec<u8>)>,
}

impl Package<'_> {
    fn copy_root(&self, name: &str) -> String {
        format!("media/{}/{name}", self.name)
    }

    fn rewrite_preset(
        &mut self,
        preset: &mut PresetDefinition,
        source_dir: &Path,
    ) -> Result<(), Issue> {
        let mut hosted = false;
        let opensynth = match &mut preset.source {
            PresetSource::Device {
                kind, plugin, file, ..
            } => {
                if plugin
                    .as_ref()
                    .is_some_and(|plugin| plugin.contains(['/', '\\']))
                {
                    return Err(unsupported());
                }
                if let Some(format) = hosted::format(*kind) {
                    hosted = true;
                    self.plugin_dependencies_unverified = true;
                    if file.is_some() {
                        return Err(unsupported());
                    }
                    self.rewrite_plugin_state(
                        &mut preset.params,
                        source_dir,
                        &preset.name,
                        Some(format),
                        plugin.as_deref(),
                    )?;
                } else if *kind == DeviceKind::Sample
                    && plugin
                        .as_deref()
                        .is_some_and(|selector| selector.eq_ignore_ascii_case("sfizz"))
                {
                    self.plugin_dependencies_unverified = true;
                }
                if let Some(path) = file {
                    let original = source_dir.join(portable_path(path)?);
                    let format = if *kind == DeviceKind::Sample && is_sfz(&original) {
                        Format::Sfz
                    } else {
                        Format::Plain
                    };
                    let name = self.copy(original, format, &[])?;
                    *path = self.copy_root(&name);
                }
                *kind == DeviceKind::Builtin && plugin.as_deref() == Some(synth::PLUGIN_ID)
            }
            PresetSource::Kit { layers, .. } => {
                for layer in layers {
                    let original = source_dir.join(portable_path(&layer.sample)?);
                    let name = self.copy(original, Format::Plain, &[])?;
                    layer.sample = self.copy_root(&name);
                }
                false
            }
        };
        if let Some(state) = &mut preset.state {
            if !opensynth {
                return Err(unsupported());
            }
            let original = source_dir.join(portable_path(state)?);
            let name = self.copy(original, Format::OpenSynth, &[])?;
            *state = self.copy_root(&name);
        }
        if let Some(CreateFrom::File(path)) = &mut preset.create_from {
            if !opensynth {
                return Err(unsupported());
            }
            let original = source_dir.join(portable_path(path)?);
            let name = self.copy(original, Format::OpenSynth, &[])?;
            *path = self.copy_root(&name);
        }
        if let Some(CreateFrom::Native(name)) = &preset.create_from
            && name.contains(['/', '\\'])
        {
            return Err(unsupported());
        }
        if !hosted {
            self.rewrite_parameters(preset, source_dir)?;
        }
        for effect in preset.effects.iter_mut().flat_map(|group| &mut group.chain) {
            if let EffectType::Plugin(reference) = &effect.device {
                self.plugin_dependencies_unverified = true;
                let (format, selector) = oc_host::effect_plugin_selector(reference);
                self.rewrite_plugin_state(
                    &mut effect.attributes,
                    source_dir,
                    &preset.name,
                    format,
                    Some(selector),
                )?;
            }
            if effect.device == EffectType::TransferShaper {
                for (key, value) in &mut effect.attributes {
                    if key.canonical_text() == "curve_file"
                        && let Value::Text(path) = value
                    {
                        let original = source_dir.join(portable_path(path)?);
                        let name = self.copy(original, Format::Plain, &[])?;
                        *path = self.copy_root(&name);
                    }
                }
            }
        }
        Ok(())
    }

    fn rewrite_parameters(
        &mut self,
        preset: &mut PresetDefinition,
        source_dir: &Path,
    ) -> Result<(), Issue> {
        let sampler_root = preset
            .params
            .iter()
            .rev()
            .find_map(|(key, value)| {
                match (normalized_key(&key.canonical_text()).as_str(), value) {
                    ("samplerroot", Value::Text(path)) => Some(path.as_str()),
                    _ => None,
                }
            })
            .map(|path| portable_path(path).map(|path| source_dir.join(path)))
            .transpose()?;
        let mut roots = vec![source_dir.to_path_buf()];
        roots.extend(sampler_root);
        for (key, value) in &mut preset.params {
            let key = key.canonical_text();
            if media::plugin_state_parameter(&key).is_some() {
                return Err(unsupported());
            }
            let Value::Text(path) = value else {
                continue;
            };
            let normalized = normalized_key(&key);
            if normalized == "samplersfztext" {
                *path = self.rewrite_sfz(path, &roots, SfzOutput::ProjectRelative)?;
                continue;
            }
            let Some(kind) = media::instrument_parameter_media(&key) else {
                continue;
            };
            let original = source_dir.join(portable_path(path)?);
            let format = match kind {
                MediaKind::File if normalized == "samplersfzfile" => Format::Sfz,
                MediaKind::File => Format::Plain,
                MediaKind::SynthDocument => Format::OpenSynth,
                MediaKind::Directory if normalized == "samplerroot" => continue,
                MediaKind::Directory | MediaKind::Document => return Err(unsupported()),
            };
            let name = self.copy(original, format, &roots[1..])?;
            *path = self.copy_root(&name);
        }
        // Every copied region now names a file in its package.
        preset
            .params
            .retain(|(key, _)| normalized_key(&key.canonical_text()) != "samplerroot");
        Ok(())
    }

    fn copy(
        &mut self,
        path: PathBuf,
        format: Format,
        extra_roots: &[PathBuf],
    ) -> Result<String, Issue> {
        let index = self
            .try_copy(path, format, extra_roots)?
            .ok_or_else(asset_refusal)?;
        Ok(self.files[index].0.clone())
    }

    fn try_copy(
        &mut self,
        path: PathBuf,
        format: Format,
        extra_roots: &[PathBuf],
    ) -> Result<Option<usize>, Issue> {
        let key = (path, format);
        if let Some(&index) = self.assets.get(&key) {
            return Ok(Some(index));
        }
        let file_limit = match format {
            Format::Sfz => MAX_SFZ_BYTES,
            Format::PluginState => oc_host::plugin_state_io::MAX_PLUGIN_STATE_BYTES,
            Format::OpenSynth | Format::Plain => MAX_FILE_BYTES,
        };
        let limit = file_limit.min(MAX_TOTAL_BYTES - self.bytes);
        let file = match BoundedRegularFile::open_beneath_directory(
            self.workspace,
            &self.pin,
            &key.0,
            limit,
        ) {
            Ok(file) => file,
            Err(ReadError::Io(FileAccess::Missing, _)) => return Ok(None),
            Err(_) => return Err(asset_refusal()),
        };
        if self.files.len() >= MAX_FILES {
            return Err(asset_refusal());
        }
        let raw = file.read().map_err(|_| asset_refusal())?;
        let parent = key.0.parent().ok_or_else(asset_refusal)?;
        let bytes = match format {
            Format::Plain | Format::PluginState => raw,
            Format::Sfz => {
                let source = String::from_utf8(raw).map_err(|_| asset_refusal())?;
                let absolute_roots = [parent.to_path_buf()]
                    .into_iter()
                    .chain(extra_roots.iter().cloned())
                    .collect::<Vec<_>>();
                self.rewrite_sfz(&source, &absolute_roots, SfzOutput::PackageRelative)?
                    .into_bytes()
            }
            Format::OpenSynth => {
                let mut patch = PatchDocument::from_json(&raw).map_err(|_| unsupported())?;
                for path in patch.sample_paths_mut() {
                    let relative = portable_path(path.to_str().ok_or_else(asset_refusal)?)?;
                    let name = self.copy(parent.join(relative), Format::Plain, &[])?;
                    *path = PathBuf::from(name);
                }
                patch.to_json().map_err(|_| unsupported())?
            }
        };
        let total = self
            .bytes
            .checked_add(bytes.len())
            .filter(|total| *total <= MAX_TOTAL_BYTES)
            .ok_or_else(asset_refusal)?;
        if self.files.len() >= MAX_FILES {
            return Err(asset_refusal());
        }
        let index = self.files.len();
        let number = index + 1;
        let ext = key
            .0
            .extension()
            .and_then(|ext| ext.to_str())
            .filter(|ext| ext.len() <= 12 && ext.bytes().all(|byte| byte.is_ascii_alphanumeric()));
        let name = ext.map_or_else(
            || format!("asset-{number}"),
            |ext| format!("asset-{number}.{ext}"),
        );
        self.bytes = total;
        self.files.push((name, bytes));
        self.assets.insert(key, index);
        Ok(Some(index))
    }

    fn rewrite_sfz(
        &mut self,
        text: &str,
        roots: &[PathBuf],
        output: SfzOutput,
    ) -> Result<String, Issue> {
        let mut problem = None;
        let text = sampler::rewrite_sfz_sample_paths(text, |sample, default_path| {
            if problem.is_some() {
                return None;
            }
            match self.sfz_sample(sample, default_path, roots) {
                Ok(path) => Some(match output {
                    SfzOutput::PackageRelative => path,
                    SfzOutput::ProjectRelative => self.copy_root(&path),
                }),
                Err(error) => {
                    problem = Some(error);
                    None
                }
            }
        });
        if let Some(error) = problem {
            return Err(error);
        }
        text.map_err(|_| unsupported())
    }

    fn sfz_sample(
        &mut self,
        sample: &str,
        default_path: Option<&str>,
        roots: &[PathBuf],
    ) -> Result<String, Issue> {
        let sample = portable_path(sample)?;
        if let Some(default_path) = default_path.filter(|path| !path.is_empty()) {
            let default_path = portable_path(default_path)?;
            for root in roots {
                if let Some(index) =
                    self.try_copy(root.join(&default_path).join(&sample), Format::Plain, &[])?
                {
                    return Ok(self.files[index].0.clone());
                }
            }
        }
        for root in roots {
            if let Some(index) = self.try_copy(root.join(&sample), Format::Plain, &[])? {
                return Ok(self.files[index].0.clone());
            }
        }
        Err(asset_refusal())
    }
}

fn is_sfz(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("sfz"))
}

fn normalized_key(key: &str) -> String {
    key.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|ch| ch.to_ascii_lowercase())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::clip_document::Candidate;

    mod hosted;

    const DESTINATION: &str = "@preset \"10\" | source: builtin, plugin: \"builtin.open_synth\"\n\
@preset \"10 2\" | source: builtin, plugin: \"builtin.open_synth\"\n";
    const SAMPLE: &str = "@preset \"10\" | source: sample, file: \"tones/keys.sfz\"\n";

    fn with_projects(
        test: impl FnOnce(&Path, &ClipDocument, &ProjectMedia, &crate::state::AppStateInner),
    ) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let destination = root.join("target.ocp");
        let state = AppState::new();
        let mut inner = state.lock_inner();
        inner.audio.set_automatic_preload(false);
        crate::commands::install_clip_project(
            &mut inner,
            destination,
            Candidate::parse(DESTINATION.into()).unwrap(),
            true,
        )
        .unwrap();
        let media = ProjectMedia::capture(&inner);
        test(&root, inner.authored.as_ref().unwrap(), &media, &inner);
    }

    fn provision_sfz(root: &Path) -> PathBuf {
        let source = root.join("source");
        fs::create_dir_all(source.join("tones/low notes")).unwrap();
        fs::write(source.join("preset.ocp"), SAMPLE).unwrap();
        fs::write(
            source.join("tones/keys.sfz"),
            "<control> default_path=\"low notes\"\n<region> sample=\"C 4.wav\" key=60\n",
        )
        .unwrap();
        fs::write(source.join("tones/low notes/C 4.wav"), b"sample bytes").unwrap();
        source
    }

    #[test]
    fn preset_copy_dry_run_renames_and_leaves_no_media() {
        with_projects(|root, document, media, _| {
            provision_sfz(root);
            let copy = prepare_copy(
                root,
                document,
                media,
                "source/preset.ocp",
                "10",
                true,
                CopyOptions::default(),
            )
            .unwrap();
            assert!(copy.media.is_none());
            assert_eq!(copy.preset_name, "10 3");
            assert_eq!(copy.asset_count, 2);
            assert!(!copy.plugin_dependencies_unverified);
            assert!(!root.join("media").exists());
            let [DeclarationChange::Insert { dsl, .. }] = copy.changes.as_slice() else {
                panic!("Expected one preset insertion.");
            };
            let project = authored::parse(dsl).unwrap();
            assert_eq!(project.presets[0].name, "10 3");
            assert!(!dsl.contains("source/preset.ocp"));
            assert!(!dsl.contains("tones/keys.sfz"));
        });
    }

    #[test]
    fn rejected_staged_preset_copy_withdraws_its_files_and_new_directories() {
        with_projects(|root, document, media, inner| {
            provision_sfz(root);
            let copy = prepare_copy(
                root,
                document,
                media,
                "source/preset.ocp",
                "10",
                false,
                CopyOptions::default(),
            )
            .unwrap();
            let [DeclarationChange::Insert { dsl, .. }] = copy.changes.as_slice() else {
                panic!("Expected one preset insertion.");
            };
            let project = authored::parse(dsl).unwrap();
            let PresetSource::Device {
                file: Some(sfz), ..
            } = &project.presets[0].source
            else {
                panic!("Expected the copied SFZ.");
            };
            let path = root.join(sfz);
            let staged = copy.media.unwrap();
            staged.check_publication(inner).unwrap();
            let before = fs::read_to_string(&path).unwrap();
            assert!(before.contains("sample=\"asset-1.wav\" key=60"), "{before}");
            assert!(!before.contains("low notes"));
            drop(staged);
            assert!(!path.exists());
            assert!(!root.join("media").exists());
            assert_eq!(inner.dsl_source.as_str(), DESTINATION);
        });
    }

    #[test]
    fn changed_staged_resource_refuses_publication_and_preserves_other_writer() {
        with_projects(|root, document, media, inner| {
            provision_sfz(root);
            let copy = prepare_copy(
                root,
                document,
                media,
                "source/preset.ocp",
                "10",
                false,
                CopyOptions::default(),
            )
            .unwrap();
            let [DeclarationChange::Insert { dsl, .. }] = copy.changes.as_slice() else {
                panic!("Expected one preset insertion.");
            };
            let project = authored::parse(dsl).unwrap();
            let PresetSource::Device {
                file: Some(sfz), ..
            } = &project.presets[0].source
            else {
                panic!("Expected the copied SFZ.");
            };
            let sfz = root.join(sfz);
            fs::write(&sfz, b"replacement").unwrap();
            let staged = copy.media.unwrap();
            assert!(staged.check_publication(inner).is_err());
            drop(staged);
            assert_eq!(fs::read(sfz).unwrap(), b"replacement");
            assert_eq!(inner.dsl_source.as_str(), DESTINATION);
        });
    }

    #[cfg(unix)]
    #[test]
    fn preset_copy_refuses_source_and_destination_symlinks() {
        use std::os::unix::fs::symlink;

        with_projects(|root, document, media, _| {
            let source = provision_sfz(root);
            let isolated = tempfile::tempdir().unwrap();
            let external_project = isolated.path().join("preset.ocp");
            fs::write(&external_project, SAMPLE).unwrap();
            symlink(&external_project, root.join("alias.ocp")).unwrap();
            symlink(isolated.path(), root.join("external")).unwrap();
            let absolute = source.join("preset.ocp");
            for unsafe_source in [
                "alias.ocp",
                "external/preset.ocp",
                "../preset.ocp",
                absolute.to_str().unwrap(),
            ] {
                assert!(
                    prepare_copy(
                        root,
                        document,
                        media,
                        unsafe_source,
                        "10",
                        false,
                        CopyOptions::default()
                    )
                    .is_err()
                );
            }

            let sample = source.join("tones/low notes/C 4.wav");
            fs::remove_file(&sample).unwrap();
            let outside_sample = isolated.path().join("secret.wav");
            fs::write(&outside_sample, b"external material").unwrap();
            symlink(&outside_sample, &sample).unwrap();
            let failure = prepare_copy(
                root,
                document,
                media,
                "source/preset.ocp",
                "10",
                false,
                CopyOptions::default(),
            )
            .err()
            .unwrap();
            assert_eq!(failure.code, "clip.external_asset");
            assert!(!root.join("media").exists());

            fs::remove_file(&sample).unwrap();
            fs::write(&sample, b"local sample").unwrap();
            symlink(isolated.path(), root.join("media")).unwrap();
            for dry_run in [false, true] {
                let failure = prepare_copy(
                    root,
                    document,
                    media,
                    "source/preset.ocp",
                    "10",
                    dry_run,
                    CopyOptions::default(),
                )
                .err()
                .unwrap();
                assert_eq!(failure.code, "clip.external_copy");
            }
            assert_eq!(fs::read_dir(isolated.path()).unwrap().count(), 2);
        });
    }
}

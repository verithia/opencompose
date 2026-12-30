//! Bounded, fail-closed collection of project-relative resources for Save As.
//! Plugin binaries and opaque plugin-internal external libraries are not collected.
use oc_audio::bounded_file::BoundedRegularFile;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Seek;
use std::path::{Component, Path, PathBuf};

use oc_dsl::ast::Project;
use oc_dsl::media::{self, MediaDeclaration, MediaKind};

#[cfg(test)]
use crate::edit_history::{SamplePaths, SampleRefs};
use crate::project_ownership::ProjectOrigin;

mod reservations;
mod staged_resource;
use CreatedResource as Created;
use reservations::References;
pub(crate) use reservations::ResourceLocks;
pub(crate) use staged_resource::{
    Created as CreatedResource, ResourceEvidence, safe_directory as safe_resource_directory,
};

/// Per-file and per-project bounds, checked before anything is written.
const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;
pub(crate) const MAX_TOTAL_BYTES: usize = 256 * 1024 * 1024;
pub(crate) const MAX_FILES: usize = 1024;

fn market_audio(path: &Path) -> bool {
    path.parent() == Some(Path::new(crate::samples::SAMPLES_SUBDIR))
        && oc_sample::store::is_sample_audio_path(path)
}

fn resource_size_limit(path: &Path) -> u64 {
    if market_audio(path) {
        oc_sample::store::MAX_SAMPLE_BYTES as u64
    } else {
        MAX_FILE_BYTES
    }
}
/// Files a Save As copied, and what it left in the source directory.
#[derive(Debug, Default)]
pub struct Collected {
    /// Newly created files, removed again if publishing the DSL fails.
    created: Vec<Created>,
    reused: BTreeMap<PathBuf, ResourceEvidence>,
    /// Resources that stayed behind, one line each, with the reason.
    pub warnings: Vec<String>,
}

/// Publish DSL last, so a failed Save As does not replace a valid saved project.
#[cfg(test)]
pub fn save(project: &Project, source: &str, old: Option<&Path>, new: &Path) -> Result<(), String> {
    stage_score(project, source, old, new, None)?
        .file
        .publish()
        .map(|_| ())
}

pub(crate) struct StagedProject<T> {
    pub(crate) file: StagedFile,
    pub(crate) rewritten: Option<(T, String)>,
}

/// Copy the assets and sync the score without replacing the destination.
#[cfg(test)]
fn test_expectation(path: &Path) -> Result<crate::project_ownership::FileExpectation, String> {
    crate::project_ownership::capture_expectation(path)
        .map_err(|error| format!("Cannot inspect the save destination: {error}"))
}

#[cfg(test)]
pub(crate) fn stage_score(
    project: &Project,
    source: &str,
    old: Option<&Path>,
    new: &Path,
    library: Option<&Path>,
) -> Result<StagedProject<Project>, String> {
    let expected = test_expectation(new)?;
    stage_score_with_expectation(project, source, old, new, library, expected, None)
}

pub(crate) fn stage_score_with_expectation(
    project: &Project,
    source: &str,
    old: Option<&Path>,
    new: &Path,
    library: Option<&Path>,
    expected: crate::project_ownership::FileExpectation,
    origin: Option<&ProjectOrigin>,
) -> Result<StagedProject<Project>, String> {
    if std::fs::symlink_metadata(new).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err("Refusing to save through a project symlink".into());
    }
    let (destination, mut collection) = prepare_collection(project, old, new, origin)?;
    let rewritten = {
        let paths = collection.add_library_patches(library)?;
        if paths.is_empty() {
            None
        } else {
            let rewritten = oc_dsl::parser::rewrite_synth_state_paths(source, &paths)
                .map_err(|error| error.to_string())?;
            if rewritten == source {
                return Err("Cannot locate the collected patch paths in the project text".into());
            }
            let mut next = project.clone();
            let rewrite = |params: &mut Vec<(String, oc_dsl::ast::ParamValue)>| {
                for (key, value) in params {
                    if key == "open_synth_state_file"
                        && let oc_dsl::ast::ParamValue::String(path) = value
                        && let Some(relative) = paths.get(path)
                    {
                        *path = relative.clone();
                    }
                }
            };
            for preset in &mut next.presets {
                rewrite(&mut preset.params);
            }
            for track in &mut next.tracks {
                if let Some(params) = &mut track.engine_params {
                    rewrite(params);
                }
            }
            Some((next, rewritten))
        }
    };
    let source = rewritten.as_ref().map_or(source, |(_, text)| text);
    Ok(StagedProject {
        file: stage_text(collection, &destination, new, source, expected)?,
        rewritten,
    })
}

/// A lowered score omits muted and unplaced clips. Collect their media too.
#[cfg(test)]
pub(crate) fn save_clips(
    project: &oc_dsl::authored::Project,
    source: &str,
    old: Option<&Path>,
    new: &Path,
) -> Result<(), String> {
    stage_clips(project, source, old, new)?
        .publish()
        .map(|_| ())
}

#[cfg(test)]
pub(crate) fn stage_clips(
    project: &oc_dsl::authored::Project,
    source: &str,
    old: Option<&Path>,
    new: &Path,
) -> Result<StagedFile, String> {
    let expected = test_expectation(new)?;
    Ok(stage_clips_with_expectation(
        project,
        source,
        old,
        new,
        None,
        expected,
        ClipSource::default(),
    )?
    .file)
}

#[derive(Default)]
pub(crate) struct ClipSource<'a> {
    pub origin: Option<&'a ProjectOrigin>,
    pub media: crate::state::MediaHistory,
}

pub(crate) fn stage_clips_with_expectation(
    project: &oc_dsl::authored::Project,
    source: &str,
    old: Option<&Path>,
    new: &Path,
    library: Option<&Path>,
    expected: crate::project_ownership::FileExpectation,
    ClipSource { origin, media }: ClipSource<'_>,
) -> Result<StagedProject<oc_dsl::authored::Project>, String> {
    use oc_dsl::authored::{ClipContent, PresetSource};
    if std::fs::symlink_metadata(new).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err("Refusing to save through a project symlink".into());
    }
    let (destination, mut collection) = collection_roots(old, new, origin)?;
    // A generated print must pass its digest check even if declared below.
    let history_samples = if collection.in_place {
        Vec::new()
    } else {
        media.visit(|print| collection.add_print(print))?
    };
    for clip in project.definitions() {
        if let ClipContent::Sample(sample) = &clip.content {
            let audio = Path::new(&sample.sample);
            collection.add(audio, &clip.name)?;
        }
    }
    for preset in &project.presets {
        match &preset.source {
            PresetSource::Kit { layers, .. } => {
                for layer in layers {
                    collection.add(Path::new(&layer.sample), &preset.name)?;
                }
            }
            PresetSource::Device {
                file: Some(file), ..
            } => collection.add(Path::new(file), &preset.name)?,
            _ => {}
        }
        if let Some(oc_dsl::ast::CreateFrom::File(path)) = &preset.create_from {
            collection.add(Path::new(path), &preset.name)?;
        }
        if let Some(path) = &preset.state {
            collection.add(Path::new(path), &preset.name)?;
        }
    }
    for declaration in oc_dsl::media::authored_parameter_media(project) {
        collection.declare(&declaration)?;
    }
    // Only history-exclusive files need a journal-authorized read. Keep
    // ordinary Save As semantics for assets the document already required.
    for path in history_samples {
        let path = Path::new(&path);
        if !path.is_absolute() {
            collection.add_history_sample(path)?;
        }
    }
    let paths = collection.add_library_patches(library)?;
    let rewritten = if paths.is_empty() {
        None
    } else {
        let tree = oc_dsl::authored::scan_source(source).map_err(|e| e.to_string())?;
        Some(tree.relocate_synth_states(project, &paths)?)
    };
    let source = rewritten.as_ref().map_or(source, |(_, text)| text);
    Ok(StagedProject {
        file: stage_text(collection, &destination, new, source, expected)?,
        rewritten,
    })
}

/// Own the temporary file and copied assets until the document accepts the write.
pub(crate) struct StagedFile {
    temporary: PathBuf,
    target: PathBuf,
    staged: crate::project_ownership::FileEvidence,
    prepared: crate::project_ownership::PreparedTarget,
    collected: Option<Collected>,
    source_guard: Option<(PathBuf, ProjectOrigin)>,
    pub(crate) destination_origin: ProjectOrigin,
    // StagedFile::drop rolls back new files before the fields are dropped.
    _resource_locks: ResourceLocks,
}

impl StagedFile {
    pub(crate) fn publish(mut self) -> Result<crate::project_ownership::FileFingerprint, String> {
        if let Some(collected) = &self.collected {
            for created in &collected.created {
                created.verify().map_err(|error| error.to_string())?;
            }
            for reused in collected.reused.values() {
                reused.verify().map_err(|error| error.to_string())?;
            }
        }
        if self
            .source_guard
            .as_ref()
            .is_some_and(|(path, origin)| !origin.names_resource_directory(path))
        {
            return Err("The original project folder changed during Save As.".into());
        }
        if !self
            .destination_origin
            .names_resource_directory(&self.target)
        {
            return Err("The save destination folder changed.".into());
        }
        let fingerprint = crate::project_ownership::replace_staged(
            &self.temporary,
            &self.target,
            &self.prepared,
            &self.staged,
        )
        .map_err(|error| format!("Could not publish the project file: {error}"))?;
        if let Some(collected) = self.collected.take() {
            for warning in collected.warnings {
                log::warn!("save as: {warning}");
            }
        }
        Ok(fingerprint)
    }
}

impl Drop for StagedFile {
    fn drop(&mut self) {
        if let Some(collected) = self.collected.take() {
            if let Err(error) = crate::project_ownership::withdraw_owned_file(
                &self.temporary,
                &self.staged.fingerprint,
            ) {
                log::warn!("Could not withdraw the staged project: {error}");
            }
            rollback(collected.created);
        }
    }
}

#[cfg(test)]
thread_local! {
    pub(crate) static AFTER_STAGE: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) };
}

fn stage_text(
    collection: Collection,
    destination: &Path,
    new: &Path,
    source: &str,
    expected: crate::project_ownership::FileExpectation,
) -> Result<StagedFile, String> {
    let account = crate::process_lock::ProcessLock::account_data().map_err(|e| e.to_string())?;
    stage_text_in(collection, destination, new, source, expected, &account)
}

fn stage_text_in(
    collection: Collection,
    destination: &Path,
    new: &Path,
    source: &str,
    expected: crate::project_ownership::FileExpectation,
    account: &Path,
) -> Result<StagedFile, String> {
    let source_guard = collection
        .observed_source
        .as_ref()
        .filter(|_| collection.has_relative || collection.in_place)
        .cloned();
    if source_guard
        .as_ref()
        .is_some_and(|(path, origin)| !origin.names_resource_directory(path))
    {
        return Err("The original project folder changed during Save As.".into());
    }
    let filename = new
        .file_name()
        .ok_or("The save destination has no filename.")?;
    let destination_origin = ProjectOrigin::from_canonical(&destination.join(filename));
    if !destination_origin.names_resource_directory(new) {
        return Err("The save destination folder changed.".into());
    }
    let prepared = crate::project_ownership::PreparedTarget::prepare(new, expected)
        .map_err(|error| format!("Could not prepare the project file: {error}"))?;
    let resource_locks = ResourceLocks::for_save(account, destination, &collection)?;
    let collected = publish_collection(collection, destination, new)?;
    let (temporary, staged) = match staged_resource::stage_document(destination, source.as_bytes())
    {
        Ok(pair) => pair,
        Err(error) => {
            rollback(collected.created);
            return Err(error.to_string());
        }
    };
    let staged = StagedFile {
        temporary,
        target: new.to_owned(),
        staged,
        prepared,
        collected: Some(collected),
        source_guard,
        destination_origin,
        _resource_locks: resource_locks,
    };
    #[cfg(test)]
    if let Some(after) = AFTER_STAGE.take() {
        after();
    }
    Ok(staged)
}

fn relative(path: &Path) -> Result<(), String> {
    if path.as_os_str().is_empty()
        || path
            .components()
            .any(|p| !matches!(p, Component::Normal(_)))
    {
        return Err(format!(
            "Save As requires a confined relative resource: {}",
            path.display()
        ));
    }
    Ok(())
}

fn is_sfz(path: &Path) -> bool {
    path.extension()
        .is_some_and(|value| value.eq_ignore_ascii_case("sfz"))
}

enum ResourceKind<'a> {
    Declared,
    HistoricalSample,
    Print(&'a crate::edit_history::AudioPrint),
}

/// The media a Save As carries, gathered before anything is written.
struct Collection {
    root: PathBuf,
    source_missing: bool,
    has_relative: bool,
    observed_source: Option<(PathBuf, ProjectOrigin)>,
    files: BTreeMap<PathBuf, Vec<u8>>,
    collected_synth_documents: BTreeSet<PathBuf>,
    absolute_synth_states: BTreeSet<String>,
    plain_save: bool,
    in_place: bool,
    references: References,
    warnings: Vec<String>,
}

impl Collection {
    fn new(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            source_missing: false,
            has_relative: false,
            observed_source: None,
            files: BTreeMap::new(),
            collected_synth_documents: BTreeSet::new(),
            absolute_synth_states: BTreeSet::new(),
            plain_save: false,
            in_place: false,
            references: References::default(),
            warnings: Vec::new(),
        }
    }

    fn bytes(&self) -> usize {
        self.files.values().map(Vec::len).sum()
    }

    // Plain saves preserve missing or nonportable references. Absolute media
    // also stays in place when the project moves to another directory.
    fn reserve_reference(&mut self, path: &Path, directory: bool) -> Result<bool, String> {
        let relative = !path.is_absolute();
        self.has_relative |= relative;
        if self.source_missing && relative {
            return Err(format!(
                "The original project folder is unavailable. Cannot copy relative resource '{}'.",
                path.display()
            ));
        }
        if self.in_place || path.is_absolute() {
            let parent = if directory {
                path
            } else {
                path.parent().unwrap_or(Path::new(""))
            };
            self.references.insert(&self.root, parent);
        }
        Ok(self.in_place)
    }

    /// Collect one declaration, dispatching on how the engine reads it.
    fn declare(&mut self, declaration: &MediaDeclaration) -> Result<(), String> {
        let path = PathBuf::from(&declaration.path);
        let kind = declaration.kind;
        if !self.plain_save && kind == MediaKind::SynthDocument && path.is_absolute() {
            self.absolute_synth_states.insert(declaration.path.clone());
        }
        if self.reserve_reference(&path, matches!(kind, MediaKind::Directory))? {
            return Ok(());
        }
        if declaration.optional && !self.present(&path) {
            self.warnings.push(format!(
                "{}: optional sample '{}' is not on disk, so it is not copied",
                declaration.owner, declaration.path
            ));
            return Ok(());
        }
        match kind {
            MediaKind::Directory => self.add_directory(&path, &declaration.owner),
            MediaKind::Document => {
                self.add(&path, &declaration.owner)?;
                // An absolute document keeps its own meaning; only a
                // project-relative one carries media into the new directory.
                if path.is_absolute() {
                    return Ok(());
                }
                let Some(bytes) = self.files.get(&path).cloned() else {
                    return Ok(());
                };
                let document: oc_synth::audio_region::RegionDocument =
                    serde_json::from_slice(&bytes)
                        .map_err(|e| format!("Region document {}: {e}", path.display()))?;
                for referenced in document.media_files()? {
                    self.add(
                        &path.parent().unwrap_or(Path::new("")).join(referenced),
                        &declaration.owner,
                    )?;
                }
                Ok(())
            }
            MediaKind::SynthDocument => self.add_synth_document(&path, &declaration.owner),
            MediaKind::File => self.add(&path, &declaration.owner),
        }
    }

    /// Collect the checked document and its sibling sample files as a unit.
    fn add_synth_document(&mut self, path: &Path, owner: &str) -> Result<(), String> {
        use oc_synth::synth::document::PatchDocument;

        if path.is_absolute() {
            return self.add(path, owner);
        }
        relative(path)?;
        // A generic file declaration may already have copied the document
        // bytes. Its sample dependencies still need one traversal per save.
        if self.collected_synth_documents.contains(path) {
            return Ok(());
        }
        if !self.files.contains_key(path) {
            self.insert(path, owner)?;
        }
        let document = PatchDocument::from_json(&self.files[path])
            .map_err(|error| format!("{owner}: OpenSynth state {}: {error}", path.display()))?;
        let parent = path.parent().unwrap_or(Path::new(""));
        for sample in document.sample_paths() {
            let sample = parent.join(sample);
            if !std::fs::symlink_metadata(self.root.join(&sample))
                .is_ok_and(|metadata| metadata.is_file())
            {
                return Err(format!(
                    "{owner}: portable patch sample is missing or invalid: {}",
                    sample.display()
                ));
            }
            if !self.files.contains_key(&sample) {
                self.insert(&sample, owner)?;
            }
        }
        self.collected_synth_documents.insert(path.to_owned());
        Ok(())
    }

    fn add_sample_credit(&mut self, audio: &Path, owner: &str) -> Result<(), String> {
        use crate::samples::{credit, local::PROJECT_DIR};
        use oc_sample::store::{is_sample_audio_path, sample_sidecar_path};

        if self.in_place || !is_sample_audio_path(audio) {
            return Ok(());
        }
        let pulled = market_audio(audio);
        let path = if pulled {
            sample_sidecar_path(audio)
        } else if audio.starts_with(PROJECT_DIR) {
            credit::companion_path(audio)
        } else {
            return Ok(());
        };
        let (Some(bytes), Some(parent), Some(name)) =
            (self.files.get(audio), path.parent(), path.file_name())
        else {
            return Ok(());
        };
        if let Some(existing) = self.files.get(&path) {
            return if pulled {
                credit::verify_market_credit(existing, audio, bytes)
                    .map_err(|error| format!("{owner}: {error}"))
            } else {
                Ok(())
            };
        }
        let parent = self
            .root
            .join(parent)
            .canonicalize()
            .map_err(|_| format!("{owner}: cannot locate the sample credit folder"))?;
        if !parent.starts_with(&self.root) {
            return Err(format!("{owner}: the sample credit folder changed"));
        }
        let _reading = ResourceLocks::read_sample_directory(&parent)
            .map_err(|_| format!("{owner}: cannot reserve the sample folder for reading"))?;
        if let Some(credit) = credit::read_for_audio(&parent.join(name), audio, bytes, pulled)
            .map_err(|e| format!("{owner}: {e}"))?
        {
            self.insert_credit(path, credit)?;
        }
        Ok(())
    }

    /// Apply the same project budget to direct files, their credits and staged groups.
    fn check_capacity(
        &self,
        additional_files: usize,
        additional_bytes: usize,
    ) -> Result<(), String> {
        if self.files.len() + additional_files > MAX_FILES
            || self.bytes() + additional_bytes > MAX_TOTAL_BYTES
        {
            return Err(format!(
                "Save As collection exceeds {MAX_FILES} files or the 256MiB/project bound"
            ));
        }
        Ok(())
    }

    fn insert_credit(&mut self, path: PathBuf, credit: Vec<u8>) -> Result<(), String> {
        if self.files.contains_key(&path) {
            return Ok(());
        }
        self.check_capacity(1, credit.len())?;
        self.files.insert(path, credit);
        Ok(())
    }

    /// True when a declaration's file is on disk where the engine would look.
    fn present(&self, path: &Path) -> bool {
        if path.is_absolute() {
            path.is_file()
        } else {
            self.root.join(path).is_file()
        }
    }

    // The journal is untrusted. Only ordinary project-local audio qualifies.
    fn add_history_sample(&mut self, path: &Path) -> Result<(), String> {
        if self.files.contains_key(path) {
            return Ok(());
        }
        relative(path)?;
        if !oc_sample::store::is_sample_audio_path(path) {
            return Err("History refers to an unsupported sample type.".into());
        }
        if self.reserve_reference(path, false)? {
            return Ok(());
        }
        self.insert_resource(path, "Undo/Redo sample", ResourceKind::HistoricalSample)
    }

    fn add_print(&mut self, print: crate::edit_history::AudioPrint) -> Result<(), String> {
        let path = print.relative();
        if self.reserve_reference(&path, false)? {
            return Ok(());
        }
        self.insert_resource(&path, "Undo/Redo audio", ResourceKind::Print(&print))
    }

    fn add(&mut self, path: &Path, owner: &str) -> Result<(), String> {
        if self.reserve_reference(path, false)? {
            return Ok(());
        }
        // Absolute references retain their meaning; they are not advertised as portable.
        if path.is_absolute() {
            if !path.is_file() {
                self.warnings.push(format!(
                    "{owner}: '{}' is not on disk, so it is not copied",
                    path.display()
                ));
            }
            return Ok(());
        }
        relative(path)?;
        if self.files.contains_key(path) {
            return Ok(());
        }
        if is_sfz(path) {
            return self.add_sfz(path, owner);
        }
        self.insert(path, owner)
    }

    /// Copy one file into the collection.
    fn insert(&mut self, path: &Path, owner: &str) -> Result<(), String> {
        self.insert_resource(path, owner, ResourceKind::Declared)
    }

    fn insert_resource(
        &mut self,
        path: &Path,
        owner: &str,
        kind: ResourceKind<'_>,
    ) -> Result<(), String> {
        let print = match kind {
            ResourceKind::Print(record) => Some(record),
            _ => None,
        };
        if self.files.contains_key(path) {
            // Each staged print is created by exactly one edit. Reject a
            // corrupt journal before it can repeatedly hash the same payload.
            return if print.is_some() {
                Err("Duplicate generated audio record.".into())
            } else {
                Ok(())
            };
        }
        let mut source = self.root.join(path);
        let file_limit = resource_size_limit(path);
        let captured = if matches!(kind, ResourceKind::Declared) {
            source = source
                .canonicalize()
                .map_err(|e| format!("{owner}: cannot read '{}': {e}", path.display()))?;
            if !source.starts_with(&self.root) {
                return Err(format!(
                    "{owner}: '{}' escapes the project directory",
                    path.display()
                ));
            }
            None
        } else {
            // Journal rows are data, not permission to follow a new path.
            // Pin the entire walk, including parents, to the project root.
            let opened;
            let pin = if let Some((original, origin)) = &self.observed_source {
                origin.pinned_resource_directory(original)
            } else {
                opened = crate::project_ownership::open_directory_handle(&self.root);
                opened.as_ref()
            }
            .ok_or("The original project folder is unavailable or changed.")?;
            let limit = print.map_or(file_limit, |_| {
                crate::edit_history::AudioPrint::MAX_PCM_BYTES + 1024
            });
            Some(
                BoundedRegularFile::open_beneath_directory(&self.root, pin, path, limit as usize)
                    .map_err(|_| {
                    format!(
                        "{owner}: '{}' is missing, redirected or over budget.",
                        path.display()
                    )
                })?,
            )
        };
        let parent = source
            .parent()
            .ok_or_else(|| format!("{owner}: missing resource folder"))?;
        let _reading = ResourceLocks::read_sample_directory(parent)
            .map_err(|_| format!("{owner}: cannot reserve the source folder for reading"))?;
        let size = if let Some(file) = &captured {
            file.metadata().len()
        } else {
            let metadata = source.metadata().map_err(|e| e.to_string())?;
            if !metadata.is_file() {
                return Err(format!("{owner}: '{}' is not a file", path.display()));
            }
            metadata.len()
        };
        if let Some(record) = print {
            if source != self.root.join(path) || !record.matches_size(size) {
                return Err(format!(
                    "Generated audio '{}' changed size or location.",
                    path.display()
                ));
            }
        } else if size > file_limit {
            return Err(format!(
                "{owner}: '{}' exceeds the {} MiB file limit for Save As",
                path.display(),
                file_limit / (1024 * 1024)
            ));
        }
        self.check_capacity(1, size as usize)?;
        let large_credit = if print.is_none() && size > MAX_FILE_BYTES {
            use crate::samples::credit;
            use oc_sample::store::{sample_sidecar_path, sidecar_describes_audio_size};

            let credit_path = sample_sidecar_path(path);
            let bytes = if let Some(bytes) = self.files.get(&credit_path) {
                (bytes.len() <= oc_sample::store::MAX_SIDECAR_BYTES).then(|| bytes.clone())
            } else if source == self.root.join(path) {
                credit::read_credit(&self.root.join(&credit_path), true)
                    .map_err(|error| format!("{owner}: {error}"))?
            } else {
                None
            };
            let bytes = bytes
                .filter(|bytes| sidecar_describes_audio_size(bytes, path, size))
                .ok_or_else(|| {
                    format!(
                        "{owner}: a file over 64 MiB requires its matching market sample receipt"
                    )
                })?;
            Some((credit_path, bytes))
        } else {
            None
        };
        let input = match captured {
            Some(file) => file,
            None => BoundedRegularFile::try_open_no_follow(&source, size as usize)
                .map_err(|_| format!("{owner}: could not reopen '{}'.", path.display()))?,
        };
        let (bytes, mut file) = input
            .read_with_handle()
            .map_err(|_| format!("{owner}: could not read '{}'.", path.display()))?;
        if matches!(kind, ResourceKind::HistoricalSample) {
            file.rewind().map_err(|e| e.to_string())?;
            oc_engine::audio_clip::probe_audio(path, file).map_err(|_| {
                format!(
                    "{owner}: '{}' has no readable audio header.",
                    path.display()
                )
            })?;
        }
        if bytes.len() as u64 != size {
            return Err("Resource changed during collection".into());
        }
        if let Some(record) = print
            && crate::project_ownership::FileFingerprint::of_bytes(None, &bytes).sha256
                != record.sha256
        {
            return Err(format!(
                "Generated audio '{}' changed since it was printed.",
                path.display()
            ));
        }
        if let Some((credit_path, credit_bytes)) = large_credit {
            crate::samples::credit::verify_market_credit(&credit_bytes, path, &bytes)
                .map_err(|error| format!("{owner}: {error}"))?;
            self.files.insert(path.into(), bytes);
            return self.insert_credit(credit_path, credit_bytes);
        }
        self.files.insert(path.into(), bytes);
        drop(_reading);
        self.add_sample_credit(path, owner)
    }

    /// Copy a directory the engine searches (`sampler.root`), following the same bounds.
    fn add_directory(&mut self, path: &Path, owner: &str) -> Result<(), String> {
        if path.is_absolute() {
            if !path.is_dir() {
                self.warnings.push(format!(
                    "{owner}: '{}' is not on disk, so it is not copied",
                    path.display()
                ));
            }
            return Ok(());
        }
        relative(path)?;
        let source = self
            .root
            .join(path)
            .canonicalize()
            .map_err(|e| format!("{owner}: cannot read '{}': {e}", path.display()))?;
        if !source.starts_with(&self.root) || !source.is_dir() {
            return Err(format!(
                "{owner}: '{}' escapes the project directory",
                path.display()
            ));
        }
        let mut pending = vec![source];
        let mut visited = std::collections::BTreeSet::new();
        while let Some(directory) = pending.pop() {
            if !visited.insert(directory.clone()) {
                continue;
            }
            for entry in std::fs::read_dir(&directory).map_err(|e| format!("{owner}: {e}"))? {
                let entry = entry.map_err(|e| format!("{owner}: {e}"))?;
                let entry = entry.path();
                let Ok(resolved) = entry.canonicalize() else {
                    continue;
                };
                if !resolved.starts_with(&self.root) {
                    self.warnings.push(format!(
                        "{owner}: '{}' resolves outside the project directory, so it is not copied",
                        entry.display()
                    ));
                    continue;
                }
                if resolved.is_dir() {
                    pending.push(resolved);
                } else if resolved.is_file() {
                    let relative = resolved
                        .strip_prefix(&self.root)
                        .map_err(|_| format!("{owner}: '{}' escapes", entry.display()))?
                        .to_path_buf();
                    // The audio insertion verifies and collects its local credit.
                    if relative.starts_with(crate::samples::local::PROJECT_DIR)
                        && crate::samples::credit::is_companion_path(&relative)
                    {
                        continue;
                    }
                    self.insert(&relative, owner)?;
                }
            }
        }
        Ok(())
    }

    /// Copy an `.sfz` together with the samples it references. A partial copy
    /// would leave the copied instrument pointing at nothing, so the group
    /// either moves whole or stays where it is with a warning.
    fn add_sfz(&mut self, path: &Path, owner: &str) -> Result<(), String> {
        let mut group = Collection::new(&self.root);
        let staged = (|| -> Result<(), String> {
            group.insert(path, owner)?;
            let document = self
                .root
                .join(path)
                .canonicalize()
                .map_err(|e| format!("{owner}: cannot read '{}': {e}", path.display()))?;
            let root = self.root.clone();
            let patch =
                oc_synth::sampler::patch_from_sfz_file(&document, std::slice::from_ref(&root))
                    .map_err(|e| format!("{owner}: {e}"))?;
            for region in &patch.regions {
                let relative = region.sample.strip_prefix(&self.root).map_err(|_| {
                    format!(
                        "{owner}: sample '{}' is outside the project directory",
                        region.sample.display()
                    )
                })?;
                group.insert(relative, owner)?;
            }
            Ok(())
        })();
        let outcome = staged.and_then(|()| self.merge(group));
        if let Err(reason) = outcome {
            self.warnings.push(format!(
                "Save As left '{}' ({owner}) in '{}': {reason}",
                path.display(),
                self.root.display()
            ));
        }
        Ok(())
    }

    fn add_library_patches(
        &mut self,
        library: Option<&Path>,
    ) -> Result<BTreeMap<String, String>, String> {
        let Some(library) = library.filter(|_| !self.absolute_synth_states.is_empty()) else {
            return Ok(BTreeMap::new());
        };
        let root =
            std::path::absolute(library.join("assets")).map_err(|error| error.to_string())?;
        let mut paths = BTreeMap::new();
        let mut group = Collection::new(&root);
        for original in &self.absolute_synth_states {
            let path = Path::new(original);
            if path.parent() != Some(&root) {
                continue;
            }
            let Some(file) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            let Some(digest) = file.strip_suffix(".json") else {
                continue;
            };
            if digest.len() != 32 || !digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                continue;
            }
            if !std::fs::symlink_metadata(&root).is_ok_and(|metadata| metadata.is_dir())
                || !std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_file())
            {
                return Err(format!(
                    "Cannot collect OpenSynth library state: {}",
                    path.display()
                ));
            }
            group.root = root.canonicalize().map_err(|error| error.to_string())?;
            group
                .add_synth_document(Path::new(file), &format!("OpenSynth library state {file}"))?;
            paths.insert(original.clone(), format!("media/patches/library/{file}"));
        }
        group.files = group
            .files
            .into_iter()
            .map(|(path, bytes)| (Path::new("media/patches/library").join(path), bytes))
            .collect();
        for (path, bytes) in &group.files {
            if let Some(existing) = self.files.get(path)
                && existing != bytes
            {
                return Err(format!("Save As resource collision: {}", path.display()));
            }
        }
        group.files.retain(|path, _| !self.files.contains_key(path));
        self.merge(group)?;
        Ok(paths)
    }

    /// Merge a staged group, re-checking the project bounds against everything
    /// collected so far.
    fn merge(&mut self, group: Collection) -> Result<(), String> {
        self.check_capacity(group.files.len(), group.bytes())?;
        self.files.extend(group.files);
        self.warnings.extend(group.warnings);
        Ok(())
    }
}

/// Returns the files it created for rollback, plus what it left behind.
#[cfg(test)]
pub fn collect(project: &Project, old: Option<&Path>, new: &Path) -> Result<Collected, String> {
    let (destination, collection) = prepare_collection(project, old, new, None)?;
    publish_collection(collection, &destination, new)
}

fn prepare_collection(
    project: &Project,
    old: Option<&Path>,
    new: &Path,
    origin: Option<&ProjectOrigin>,
) -> Result<(PathBuf, Collection), String> {
    let (destination, mut collection) = collection_roots(old, new, origin)?;
    for declaration in media::declarations(project) {
        collection.declare(&declaration)?;
    }
    Ok((destination, collection))
}

fn collection_roots(
    old: Option<&Path>,
    new: &Path,
    origin: Option<&ProjectOrigin>,
) -> Result<(PathBuf, Collection), String> {
    let destination_path = new
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let destination = destination_path
        .canonicalize()
        .map_err(|e| format!("Save directory: {e}"))?;
    let source_path = old
        .and_then(Path::parent)
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut collection = match source_path.canonicalize() {
        Ok(source) => {
            let mut collection = Collection::new(&source);
            collection.in_place = source == destination;
            // A new name in the same directory can reuse relative files,
            // but must still gather library voices for the new project.
            collection.plain_save =
                collection.in_place && old.is_some_and(|p| p.file_name() == new.file_name());
            collection
        }
        Err(error)
            if error.kind() == std::io::ErrorKind::NotFound && source_path != destination_path =>
        {
            // A new project file can stand on its own unless collection needs
            // its original folder to resolve a relative resource.
            let mut collection = Collection::new(source_path);
            collection.source_missing = true;
            collection
        }
        Err(error) => return Err(error.to_string()),
    };
    let observed_source = old.zip(origin);
    if observed_source.is_some_and(|(path, origin)| !origin.recover_resource_directory(path)) {
        if collection.in_place {
            return Err(
                "The original project folder changed. Choose another folder for Save As.".into(),
            );
        }
        collection.source_missing = true;
    }
    collection.observed_source =
        observed_source.map(|(path, origin)| (path.to_owned(), origin.clone()));
    Ok((destination, collection))
}

fn publish_collection(
    collection: Collection,
    destination: &Path,
    new: &Path,
) -> Result<Collected, String> {
    let Collection {
        files, warnings, ..
    } = collection;
    // Validate every target before any writes. Never overwrite a resource or follow a symlink.
    let mut reusable = BTreeMap::new();
    for (path, bytes) in &files {
        let target = destination.join(path);
        if Some(path.file_name().unwrap()) == new.file_name() && path.components().count() == 1 {
            return Err("Project filename collides with a resource".into());
        }
        let mut cursor = destination.to_path_buf();
        for part in path.components() {
            cursor.push(part);
            if let Ok(meta) = std::fs::symlink_metadata(&cursor)
                && meta.file_type().is_symlink()
            {
                return Err("Save destination contains a symlink".into());
            }
        }
        match target.symlink_metadata() {
            Ok(_) => {
                let expected = crate::project_ownership::FileFingerprint::of_bytes(None, bytes);
                let evidence = ResourceEvidence::capture(target.clone(), expected.length).map_err(
                    |error| format!("Save As resource collision: {} ({error})", target.display()),
                )?;
                if evidence.fingerprint.sha256 != expected.sha256
                    || evidence.fingerprint.length != expected.length
                {
                    return Err(format!("Save As resource collision: {}", target.display()));
                }
                reusable.insert(target, evidence);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    let mut created = vec![];
    let result = (|| -> Result<(), String> {
        for (path, bytes) in files {
            let target = destination.join(path);
            if reusable.contains_key(&target) {
                continue;
            }
            std::fs::create_dir_all(target.parent().unwrap()).map_err(|e| e.to_string())?;
            // Keep small saves free of helper names. For larger collections
            // prefer temporary links over one live handle per copied sample.
            let prefer_link = created.len() >= 16;
            created.push(Created::install(target, &bytes, prefer_link).map_err(|e| e.to_string())?);
        }
        Ok(())
    })();
    if let Err(error) = result {
        rollback(created);
        return Err(error);
    }
    Ok(Collected {
        created,
        reused: reusable,
        warnings,
    })
}

fn rollback(mut files: Vec<Created>) {
    // Drop each pin immediately. The next withdrawal may need to reopen
    // its helper and park the public entry under descriptor pressure.
    while let Some(file) = files.pop() {
        file.rollback();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static FIXTURE_ID: AtomicU64 = AtomicU64::new(0);

    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "ocp-save-{}-{}-{}",
                std::process::id(),
                FIXTURE_ID.fetch_add(1, Ordering::Relaxed),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir(&root).unwrap();
            std::fs::create_dir_all(root.join("old")).unwrap();
            std::fs::create_dir_all(root.join("new")).unwrap();
            Self(root)
        }
        fn old(&self) -> PathBuf {
            self.0.join("old")
        }
        fn new_dir(&self) -> PathBuf {
            self.0.join("new")
        }
        fn source(&self) -> PathBuf {
            self.old().join("song.ocp")
        }
        fn target(&self) -> PathBuf {
            self.new_dir().join("song.ocp")
        }
        fn run(&self, project: &Project) -> Result<Collected, String> {
            collect(project, Some(&self.source()), &self.target())
        }
        /// Save As, then reopen the copy from its own directory.
        fn save_as(&self, project: &Project) -> Project {
            save(
                project,
                &oc_dsl::serialize(project),
                Some(&self.source()),
                &self.target(),
            )
            .unwrap();
            oc_dsl::parse(&std::fs::read_to_string(self.target()).unwrap()).unwrap()
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    #[test]
    fn a_save_as_collection_waits_for_local_sample_acceptance() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::write(root.join("kit.wav"), b"sample").unwrap();
        let mut files = Collection::new(&root);
        let pending = ResourceLocks::reserve_sample_directory(&root).unwrap();
        assert!(files.insert(Path::new("kit.wav"), "kit").is_err());
        assert!(files.files.is_empty());
        drop(pending);
        files.insert(Path::new("kit.wav"), "kit").unwrap();
    }

    #[test]
    fn concurrent_fixtures_have_independent_directories() {
        let handles: Vec<_> = (0..32).map(|_| std::thread::spawn(Fixture::new)).collect();
        let fixtures: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        let paths: std::collections::HashSet<_> = fixtures.iter().map(|f| &f.0).collect();
        assert_eq!(paths.len(), fixtures.len());
        assert!(fixtures.iter().all(|f| f.0.join("old").is_dir()));
    }
    fn project(key: &str, path: &str) -> Project {
        oc_dsl::parse(&format!("@project \"Save\"\n  tempo: 120\n  time_signature: 4/4\n@preset voice\n  source: clap\n  plugin: \"test\"\n  params: {{{key}: \"{path}\"}}\n@track audio | preset: voice\n")).unwrap()
    }
    fn render(project: &Project, root: PathBuf) -> Vec<f32> {
        let mut cache = oc_engine::render_cache::RenderCache::new();
        cache.set_resource_root(Some(root));
        cache
            .render_full(
                project,
                Path::new("unused.sf2"),
                8000,
                &mut std::collections::HashMap::new(),
            )
            .unwrap()
    }
    fn write_wavetable(path: &Path) {
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 48000,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let mut writer = hound::WavWriter::create(path, spec).unwrap();
        for frame in 0..2048 {
            writer
                .write_sample((std::f32::consts::TAU * frame as f32 / 2048.0).sin())
                .unwrap();
        }
        writer.finalize().unwrap();
    }
    fn write_sample(path: &Path) {
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 8000,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let mut writer = hound::WavWriter::create(path, spec).unwrap();
        for frame in 0..8000 {
            writer
                .write_sample((std::f32::consts::TAU * 220.0 * frame as f32 / 8000.0).sin() * 0.5)
                .unwrap();
        }
        writer.finalize().unwrap();
    }

    #[test]
    fn collects_declared_state_only_and_reuses_identical_files() {
        let f = Fixture::new();
        std::fs::write(f.old().join("voice.bin"), b"state").unwrap();
        std::fs::write(f.old().join("unrelated.bin"), b"do not copy").unwrap();
        let p = project("clap_state_file", "voice.bin");
        assert_eq!(f.run(&p).unwrap().created.len(), 1);
        assert_eq!(
            std::fs::read(f.new_dir().join("voice.bin")).unwrap(),
            b"state"
        );
        assert!(!f.new_dir().join("unrelated.bin").exists());
        assert!(f.run(&p).unwrap().created.is_empty());
    }

    #[test]
    fn saved_insert_state_uses_the_new_project_directory() {
        let f = Fixture::new();
        let bytes = oc_host::encode_plugin_state(
            oc_host::PluginFormat::Vst3,
            "test.fake.effect",
            &0.125_f64.to_le_bytes(),
        );
        let project = oc_dsl::parse(
            r#"@project
  tempo: 120
@preset tone
  source: builtin
  plugin: "builtin.test_tone"
@track lead | preset: tone, instrument: synth/lead
  @phrase notes [1:1 - 2:1]
    C4 q
@master
  effects:
    - plugin("vst3.test.fake.effect"): state_file="insert.bank"
"#,
        )
        .unwrap();
        std::fs::write(f.old().join("insert.bank"), bytes).unwrap();
        let original = render(&project, f.old());
        let copied = f.save_as(&project);
        std::fs::remove_file(f.old().join("insert.bank")).unwrap();
        assert_eq!(render(&copied, f.new_dir()), original);
        assert_eq!(&original[1024..1026], &[0.25, 0.375]);
    }

    #[test]
    fn collision_missing_and_escape_resources_fail_without_copying() {
        let f = Fixture::new();
        std::fs::write(f.old().join("voice.bin"), b"state").unwrap();
        std::fs::write(f.new_dir().join("voice.bin"), b"keep").unwrap();
        assert!(
            f.run(&project("state_file", "voice.bin"))
                .unwrap_err()
                .contains("collision")
        );
        assert_eq!(
            std::fs::read(f.new_dir().join("voice.bin")).unwrap(),
            b"keep"
        );
        for (key, path) in [
            ("state_file", "missing.bin"),
            ("state_file", "../outside.bin"),
        ] {
            assert!(f.run(&project(key, path)).is_err());
        }
        assert_eq!(std::fs::read_dir(f.new_dir()).unwrap().count(), 1);
    }

    #[test]
    fn a_parameter_the_engine_never_reads_is_skipped_not_refused() {
        let f = Fixture::new();
        std::fs::write(f.old().join("voice.bin"), b"state").unwrap();
        let collected = f.run(&project("unreviewed_file", "voice.bin")).unwrap();
        assert!(collected.created.is_empty());
        assert!(collected.warnings.is_empty());
        assert!(!f.new_dir().join("voice.bin").exists());
    }

    #[test]
    fn a_plugin_presets_stale_file_is_skipped_and_kept() {
        let f = Fixture::new();
        let p = oc_dsl::parse(
            "@project \"Stale\"\n  tempo: 120\n@preset lead\n  source: clap\n  plugin: \"com.acme.lead\"\n  file: \"gone.wav\"\n@track lead | preset: lead\n",
        )
        .unwrap();
        assert!(f.run(&p).unwrap().created.is_empty());
        let reopened = f.save_as(&p);
        assert_eq!(reopened.presets[0].file.as_deref(), Some("gone.wav"));
    }

    #[test]
    fn collects_region_media_relative_to_document_and_rolls_back_only_new_files() {
        let f = Fixture::new();
        std::fs::create_dir(f.old().join("regions")).unwrap();
        std::fs::write(f.old().join("regions/sample.wav"), b"audio").unwrap();
        let doc = serde_json::json!({"sample_rate":8000,"regions":[{"file":"sample.wav",
            "region":{"timeline_start":0,"source_start":0,"length":400,"gain":1.0,"envelope":[]}}]});
        std::fs::write(f.old().join("regions/state.json"), doc.to_string()).unwrap();
        let p = project("audio_region_state_file", "regions/state.json");
        let collected = f.run(&p).unwrap();
        assert_eq!(collected.created.len(), 2);
        assert_eq!(
            std::fs::read(f.new_dir().join("regions/sample.wav")).unwrap(),
            b"audio"
        );
        rollback(collected.created);
        assert!(!f.new_dir().join("regions/sample.wav").exists());
        assert!(f.old().join("regions/sample.wav").exists());
    }

    #[cfg(unix)]
    #[test]
    fn destination_symlinks_are_rejected() {
        let f = Fixture::new();
        std::fs::write(f.old().join("voice.bin"), b"state").unwrap();
        std::os::unix::fs::symlink(f.old().join("voice.bin"), f.new_dir().join("voice.bin"))
            .unwrap();
        assert!(
            f.run(&project("state_file", "voice.bin"))
                .unwrap_err()
                .contains("symlink")
        );
    }

    #[test]
    fn failed_project_publication_rolls_back_resources_and_success_reopens() {
        let f = Fixture::new();
        let p = project("state_file", "voice.bin");
        let source = oc_dsl::serialize(&p);
        std::fs::write(f.old().join("voice.bin"), b"state").unwrap();
        let old = f.source();
        let new = f.target();
        std::fs::create_dir(&new).unwrap();
        assert!(save(&p, &source, Some(&old), &new).is_err());
        assert!(!f.new_dir().join("voice.bin").exists());
        assert!(new.is_dir());
        std::fs::remove_dir(&new).unwrap();
        save(&p, &source, Some(&old), &new).unwrap();
        assert_eq!(
            oc_dsl::parse(&std::fs::read_to_string(&new).unwrap()).unwrap(),
            p
        );
        assert_eq!(
            std::fs::read(f.new_dir().join("voice.bin")).unwrap(),
            b"state"
        );
    }

    #[test]
    fn saved_native_project_renders_identically_after_original_resources_are_removed() {
        use oc_synth::synth::{SynthPatch, document::PatchDocument};
        let f = Fixture::new();
        let document = PatchDocument {
            version: PatchDocument::PORTABLE_VERSION,
            name: "Save As".into(),
            author: "OpenCompose".into(),
            category: "test".into(),
            use_policy: "diagnostic_only".into(),
            patch: SynthPatch::default(),
        };
        std::fs::write(f.old().join("voice.json"), document.to_json().unwrap()).unwrap();
        // Save As stores the score adapter's relative patch path.
        let mut p = oc_dsl::parse(
            r#"@project
@preset bass
  source: builtin
  plugin: "builtin.open_synth"
@track bass | instrument: synth/virtual_analog, preset: bass
  @phrase line [1:1 - 2:1]
    C2 q f
    G2 q mf
"#,
        )
        .unwrap();
        p.tracks.truncate(1);
        let preset = p.tracks[0].preset.as_ref().unwrap();
        p.presets.retain(|v| &v.name == preset);
        p.presets[0].params = vec![(
            "open_synth_state_file".into(),
            oc_dsl::ast::ParamValue::String("voice.json".into()),
        )];
        let before = render(&p, f.old());
        assert!(before.iter().any(|v| v.abs() > 0.001));
        save(&p, &oc_dsl::serialize(&p), Some(&f.source()), &f.target()).unwrap();
        std::fs::remove_file(f.old().join("voice.json")).unwrap();
        let reopened = oc_dsl::parse(&std::fs::read_to_string(f.target()).unwrap()).unwrap();
        assert_eq!(before, render(&reopened, f.new_dir()));
    }

    #[test]
    fn save_as_collects_portable_native_state_and_its_sibling_sample() {
        use oc_synth::sampler::SamplerPatch;
        use oc_synth::synth::{SynthPatch, document::PatchDocument};

        let f = Fixture::new();
        let media = f.old().join("media");
        std::fs::create_dir_all(&media).unwrap();
        let audio: Vec<_> = (0..4_000)
            .map(|index| (index as f32 * 0.32).sin() * 0.3)
            .collect();
        let sample = oc_engine::wav::mono_wav_bytes(&audio, 8_000).unwrap();
        std::fs::write(media.join("tone.wav"), &sample).unwrap();
        let doc = PatchDocument {
            version: PatchDocument::PORTABLE_VERSION,
            name: "Sampled voice".into(),
            author: "OpenCompose".into(),
            category: "Test".into(),
            use_policy: "Fixture".into(),
            patch: SynthPatch {
                oscillator_a_level: 0.0,
                sampler: Some(SamplerPatch {
                    regions: vec![
                        serde_json::from_value(serde_json::json!({"sample":"tone.wav"})).unwrap(),
                    ],
                    ..Default::default()
                }),
                ..Default::default()
            },
        };
        std::fs::write(media.join("voice.json"), doc.to_json().unwrap()).unwrap();
        let project = oc_dsl::parse(
            "@project \"Portable voice\"\n  tempo: 120\n@preset voice\n  source: builtin\n  plugin: \"builtin.open_synth\"\n  params: {open_synth_state_file: \"media/voice.json\"}\n@track lead | preset: voice, instrument: synth/lead_square\n  @phrase note [1:1 - 2:1]\n    C4 q\n"
        ).unwrap();
        let before = render(&project, f.old());
        assert!(before.iter().any(|sample| sample.abs() > 0.01));
        let reopened = f.save_as(&project);
        assert_eq!(
            std::fs::read(f.new_dir().join("media/tone.wav")).unwrap(),
            sample
        );
        // The same file can be declared as media before two presets use it.
        // Collect its dependencies once, consistently with the captured bytes.
        let mut collection = Collection::new(&f.old().canonicalize().unwrap());
        let path = Path::new("media/voice.json");
        collection.add(path, "media").unwrap();
        collection.add_synth_document(path, "voice").unwrap();
        assert_eq!(collection.files[Path::new("media/tone.wav")], sample);
        std::fs::remove_dir_all(media).unwrap();
        collection.add_synth_document(path, "layer").unwrap();
        assert_eq!(before, render(&reopened, f.new_dir()));
    }

    #[test]
    fn a_relative_wavetable_moves_and_still_renders_from_the_new_directory() {
        const SOURCE: &str = "@project \"Table\"\n  tempo: 120\n  time_signature: 4/4\n@preset table\n  source: builtin\n  plugin: \"builtin.open_synth\"\n  params: {wavetable.file: \"wt.wav\", osc.a.waveform: 4}\n@track table | preset: table\n  @phrase p [1:1 - 1:2]\n    @0 C4 q v=100\n";
        let f = Fixture::new();
        write_wavetable(&f.old().join("wt.wav"));
        let p = oc_dsl::parse(SOURCE).unwrap();
        let before = render(&p, f.old());
        assert!(
            before.iter().any(|v| v.abs() > 0.001),
            "wavetable is silent"
        );
        save(&p, SOURCE, Some(&f.source()), &f.target()).unwrap();
        // The resource moves; the path in the document is not rewritten.
        assert_eq!(std::fs::read_to_string(f.target()).unwrap(), SOURCE);
        assert_eq!(
            std::fs::read(f.new_dir().join("wt.wav")).unwrap(),
            std::fs::read(f.old().join("wt.wav")).unwrap()
        );
        let reopened = oc_dsl::parse(&std::fs::read_to_string(f.target()).unwrap()).unwrap();
        assert!(oc_dsl::media::missing(&reopened, &f.new_dir()).is_empty());
        std::fs::remove_file(f.old().join("wt.wav")).unwrap();
        assert_eq!(before, render(&reopened, f.new_dir()));
    }

    #[test]
    fn a_relative_sampler_sample_moves_and_still_renders_from_the_new_directory() {
        let f = Fixture::new();
        write_sample(&f.old().join("tone.wav"));
        let p = oc_dsl::parse(
            "@project \"Sampler\"\n  tempo: 120\n  time_signature: 4/4\n@preset sampler\n  source: builtin\n  plugin: \"builtin.sampler\"\n  params: {sampler.sample_file: \"tone.wav\", sampler.root_note: 60}\n@track sampler | preset: sampler\n  @phrase p [1:1 - 1:2]\n    @0 C4 q v=100\n",
        )
        .unwrap();
        let before = render(&p, f.old());
        let peak = before.iter().fold(0.0f32, |peak, v| peak.max(v.abs()));
        assert!(peak > 0.01, "sampler is silent");
        let reopened = f.save_as(&p);
        assert_eq!(
            std::fs::read(f.new_dir().join("tone.wav")).unwrap(),
            std::fs::read(f.old().join("tone.wav")).unwrap()
        );
        assert!(oc_dsl::media::missing(&reopened, &f.new_dir()).is_empty());
        std::fs::remove_file(f.old().join("tone.wav")).unwrap();
        assert_eq!(before, render(&reopened, f.new_dir()));
    }

    #[test]
    fn historical_sample_names_are_bounded_and_must_be_local_audio() {
        let f = Fixture::new();
        let root = f.old().canonicalize().unwrap();
        let mut c = Collection::new(&root);
        let audio = root.join("valid.wav");
        write_sample(&audio);
        std::fs::write(root.join("private.txt"), b"unrelated").unwrap();
        std::fs::write(root.join("fake.wav"), b"unrelated").unwrap();
        assert!(c.add_history_sample(Path::new("fake.wav")).is_err());
        for bad in [
            audio.as_path(),
            Path::new("private.txt"),
            Path::new("../outside.wav"),
            Path::new("missing.wav"),
        ] {
            assert!(c.add_history_sample(bad).is_err());
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&audio, root.join("alias.wav")).unwrap();
            std::os::unix::fs::symlink(&root, root.join("alias")).unwrap();
            for bad in ["alias.wav", "alias/valid.wav"] {
                assert!(c.add_history_sample(Path::new(bad)).is_err());
            }
        }
        assert!(c.files.is_empty());
        c.add_history_sample(Path::new("valid.wav")).unwrap();
        assert_eq!(c.files.len(), 1);

        let mut refs = SamplePaths::default();
        for i in 0..=crate::edit_history::MAX_SAMPLE_PATHS {
            refs.record(&format!("{i}.wav"));
        }
        assert!(matches!(
            refs.changed_refs(Default::default()),
            SampleRefs::OverBudget
        ));
        let mut refs = SamplePaths::default();
        assert!(refs.extend_refs(&SampleRefs::OverBudget).is_err());
        let mut refs = SamplePaths::default();
        assert!(
            refs.extend_refs(&SampleRefs::Paths(vec![audio.display().to_string()]))
                .is_err()
        );
        let mut refs = SamplePaths::default();
        refs.record(&"x".repeat(128 * 1024 + 1));
        assert!(refs.finish().is_err());
    }

    #[test]
    fn generated_audio_requires_a_bounded_matching_record_for_the_larger_budget() {
        use crate::edit_history::AudioPrint;
        let mut print = AudioPrint {
            original: None,
            writer: 3,
            serial: 21,
            frames: AudioPrint::MAX_PCM_BYTES / 8,
            bytes: AudioPrint::MAX_PCM_BYTES + 68,
            sha256: [0; 32],
            sample_rate: 48000,
            bounce: true,
            placements: vec![],
        };
        assert_eq!(resource_size_limit(&print.relative()), MAX_FILE_BYTES);
        assert!(print.matches_size(print.bytes));
        assert!(!print.matches_size(print.bytes - 1));
        print.frames += 1;
        print.bytes += 8;
        assert!(!print.matches_size(print.bytes));
        print.frames = u64::MAX;
        assert!(!print.matches_size(print.bytes));
    }

    #[test]
    fn managed_market_audio_has_its_own_collection_size_ceiling() {
        let market_limit = oc_sample::store::MAX_SAMPLE_BYTES as u64;
        for extension in [
            "wav", "wave", "FLAC", "aiff", "aif", "mp3", "ogg", "oga", "m4a",
        ] {
            let path = format!("media/samples/hit.{extension}");
            assert_eq!(resource_size_limit(Path::new(&path)), market_limit);
        }
        for path in [
            "media/samples/index.json",
            "media/samples/hit.sfz",
            "media/samples/nested/hit.wav",
            "media/local-samples/hit.wav",
            "hit.wav",
        ] {
            assert_eq!(resource_size_limit(Path::new(path)), MAX_FILE_BYTES);
        }
    }

    #[test]
    fn an_sfz_moves_with_the_samples_it_references() {
        let f = Fixture::new();
        std::fs::create_dir_all(f.old().join("media/samples")).unwrap();
        std::fs::write(f.old().join("media/samples/kick.wav"), b"kick").unwrap();
        std::fs::write(
            f.old().join("media/kit.sfz"),
            "<control> default_path=samples\n<region> sample=kick.wav\n",
        )
        .unwrap();
        let p = oc_dsl::parse(
            "@project \"Kit\"\n  tempo: 120\n@preset kit\n  source: builtin\n  plugin: \"builtin.sampler\"\n  params: {sampler.sfz_file: \"media/kit.sfz\"}\n@track kit | preset: kit\n",
        )
        .unwrap();
        let collected = f.run(&p).unwrap();
        assert!(collected.warnings.is_empty(), "{:?}", collected.warnings);
        assert_eq!(collected.created.len(), 2);
        assert_eq!(
            std::fs::read(f.new_dir().join("media/kit.sfz")).unwrap(),
            std::fs::read(f.old().join("media/kit.sfz")).unwrap()
        );
        assert_eq!(
            std::fs::read(f.new_dir().join("media/samples/kick.wav")).unwrap(),
            b"kick"
        );
        let reopened = f.save_as(&p);
        assert!(oc_dsl::media::missing(&reopened, &f.new_dir()).is_empty());
    }

    #[test]
    fn an_sfz_whose_samples_leave_the_project_stays_behind_with_a_warning() {
        let f = Fixture::new();
        std::fs::create_dir(f.old().join("media")).unwrap();
        let outside = f.0.join("outside.wav");
        std::fs::write(&outside, b"outside").unwrap();
        std::fs::write(
            f.old().join("media/kit.sfz"),
            format!(
                "<region> sample={}\n",
                outside.canonicalize().unwrap().display()
            ),
        )
        .unwrap();
        let p = oc_dsl::parse(
            "@project \"Kit\"\n  tempo: 120\n@preset kit\n  source: builtin\n  plugin: \"builtin.sampler\"\n  params: {sampler.sfz_file: \"media/kit.sfz\"}\n@track kit | preset: kit\n",
        )
        .unwrap();
        let collected = f.run(&p).unwrap();
        assert!(collected.created.is_empty());
        assert_eq!(collected.warnings.len(), 1, "{:?}", collected.warnings);
        assert!(collected.warnings[0].contains("media/kit.sfz"));
        assert!(
            collected.warnings[0].contains(&f.old().canonicalize().unwrap().display().to_string()),
            "{:?}",
            collected.warnings
        );
        assert!(!f.new_dir().join("media/kit.sfz").exists());
    }

    #[test]
    fn a_missing_absolute_resource_is_skipped_with_a_warning() {
        let f = Fixture::new();
        let missing = f.0.join("gone.bin");
        let collected = f
            .run(&project("state_file", &missing.display().to_string()))
            .unwrap();
        assert!(collected.created.is_empty());
        assert_eq!(collected.warnings.len(), 1, "{:?}", collected.warnings);
        assert!(collected.warnings[0].contains("gone.bin"));
    }

    #[test]
    fn a_plain_save_collects_nothing() {
        let f = Fixture::new();
        write_wavetable(&f.old().join("wt.wav"));
        let p = oc_dsl::parse(
            "@project \"Table\"\n  tempo: 120\n@preset table\n  source: builtin\n  plugin: \"builtin.open_synth\"\n  params: {wavetable.file: \"wt.wav\"}\n@track table | preset: table\n",
        )
        .unwrap();
        let collected = collect(&p, Some(&f.source()), &f.source()).unwrap();
        assert!(collected.created.is_empty());
        assert!(collected.warnings.is_empty());
    }

    const KIT_SOURCE: &str = "@project \"Kit\"\n  tempo: 120\n  time_signature: 4/4\n@kit basic\n  pad kick | note: C2\n  pad snare | note: D2\n  layer kick | low: 1, high: 127, sample: \"media/kick.wav\"\n  layer snare | low: 1, high: 127, sample: \"media/snare.wav\"\n@track drums | instrument: drums/drumkit, preset: basic\n  @pattern beat [1:1 - 1:2]\n    kick 1:0 ff\n    snare 1:1 ff\n";

    #[test]
    fn separate_profiles_cannot_adopt_uncommitted_media() {
        const CHILD: &str = "OC_TEST_SAVE_FOLDER";
        const ACCOUNT: &str = "OC_TEST_SAVE_ACCOUNT";
        let kit = oc_dsl::parse(KIT_SOURCE).unwrap();
        if let Some(folder) = std::env::var_os(CHILD) {
            let folder = PathBuf::from(folder);
            let account = PathBuf::from(std::env::var_os(ACCOUNT).unwrap());
            let old = folder.join("old/song.ocp");
            let target = folder.join("new/other.ocp");
            let (destination, media) = prepare_collection(&kit, Some(&old), &target, None).unwrap();
            let expected = crate::project_ownership::capture_expectation(&target).unwrap();
            if let Ok(staged) =
                stage_text_in(media, &destination, &target, KIT_SOURCE, expected, &account)
            {
                staged.publish().unwrap();
            }
            return;
        }
        let f = Fixture::new();
        std::fs::create_dir(f.old().join("media")).unwrap();
        write_sample(&f.old().join("media/kick.wav"));
        write_sample(&f.old().join("media/snare.wav"));
        let staged = stage_score(&kit, KIT_SOURCE, Some(&f.source()), &f.target(), None).unwrap();
        let second = f.new_dir().join("other.ocp");
        let account = crate::process_lock::ProcessLock::account_data().unwrap();
        let publish = || {
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "project_resources::tests::separate_profiles_cannot_adopt_uncommitted_media",
                ])
                .env(CHILD, &f.0)
                .env(ACCOUNT, &account)
                .env("OPENCOMPOSE_CONFIG_DIR", f.0.join("profile"))
                .status()
                .unwrap();
            assert!(result.success());
        };
        publish();
        drop(staged);
        assert!(
            !second.exists(),
            "the other project adopted media that rollback removes"
        );
        assert!(!f.new_dir().join("media/kick.wav").exists());
        publish();
        let winner = oc_dsl::parse(&std::fs::read_to_string(second).unwrap()).unwrap();
        assert!(oc_dsl::media::missing(&winner, &f.new_dir()).is_empty());
        assert_eq!(render(&winner, f.new_dir()), render(&kit, f.old()));
    }

    #[test]
    fn refusing_a_replaced_staging_name_leaves_the_replacement_alone() {
        let f = Fixture::new();
        let project = oc_dsl::parse(KIT_SOURCE).unwrap();
        let path = f.target();
        let staged = stage_score(&project, KIT_SOURCE, Some(&path), &path, None).unwrap();
        let temporary = staged.file.temporary.clone();
        std::fs::rename(&temporary, f.new_dir().join("moved")).unwrap();
        std::fs::write(&temporary, KIT_SOURCE).unwrap();
        assert!(staged.file.publish().is_err());
        assert!(!path.exists());
        assert_eq!(std::fs::read_to_string(temporary).unwrap(), KIT_SOURCE);
    }

    #[test]
    fn local_sample_placement_excludes_exact_and_grouped_in_place_references() {
        let f = Fixture::new();
        let account = f.0.join("account");
        let target = f.target();
        let directory = f.new_dir().canonicalize().unwrap();
        let media = directory.join("media/local-samples");
        std::fs::create_dir_all(&media).unwrap();
        let sample = || ResourceLocks::sample_in(&account, &media);
        for count in [0, MAX_FILES] {
            let save = || {
                let mut collection = Collection::new(&directory);
                collection.in_place = true;
                collection.add(Path::new("media/local-samples/kick.wav"), "kick")?;
                for index in 0..count {
                    collection.add(&PathBuf::from(format!("track-{index}/lead.wav")), "lead")?;
                }
                stage_text_in(
                    collection,
                    &directory,
                    &target,
                    KIT_SOURCE,
                    test_expectation(&target)?,
                    &account,
                )
            };
            let pending = sample().unwrap();
            assert!(save().is_err());
            drop(pending);
            let staged = save().unwrap();
            assert!(matches!(
                sample(),
                Err(crate::process_lock::LockError::InUse)
            ));
            drop(staged);
            drop(sample().unwrap());
            assert!(!target.exists());
        }
    }

    #[test]
    fn save_reserves_absolute_and_parent_relative_media_in_the_same_namespace() {
        let f = Fixture::new();
        let account = f.0.join("account");
        let directory = f.new_dir().canonicalize().unwrap();
        let media = f.old().canonicalize().unwrap().join("media/local-samples");
        std::fs::create_dir_all(&media).unwrap();
        let target = f.target();
        for (source, old) in [
            (media.join("kick.wav"), target.clone()),
            (media.join("kick.wav"), f.source()),
            (
                PathBuf::from("../old/media/local-samples/kick.wav"),
                target.clone(),
            ),
        ] {
            let stage = || {
                let (destination, mut collection) = collection_roots(Some(&old), &target, None)?;
                collection.add(&source, "kick")?;
                stage_text_in(
                    collection,
                    &destination,
                    &target,
                    KIT_SOURCE,
                    test_expectation(&target)?,
                    &account,
                )
            };
            let pending = ResourceLocks::sample_in(&account, &media).unwrap();
            assert!(stage().is_err());
            assert!(!target.exists());
            drop(pending);

            let staged = stage().unwrap();
            assert!(matches!(
                ResourceLocks::sample_in(&account, &media),
                Err(crate::process_lock::LockError::InUse)
            ));
            drop(staged);
            assert!(!directory.join("media").exists());
        }
    }

    #[cfg(unix)]
    #[test]
    fn plain_save_resolves_a_symlinked_parent_before_reserving_media() {
        let f = Fixture::new();
        let account = f.0.join("account");
        let directory = f.new_dir().canonicalize().unwrap();
        let media = f.old().canonicalize().unwrap().join("media/local-samples");
        std::fs::create_dir_all(&media).unwrap();
        std::os::unix::fs::symlink(&media, directory.join("sample-link")).unwrap();
        let target = f.target();
        let text = KIT_SOURCE.replace("media/", "sample-link/");
        let project = oc_dsl::parse(&text).unwrap();
        let stage = || {
            let (destination, collection) =
                prepare_collection(&project, Some(&target), &target, None)?;
            stage_text_in(
                collection,
                &destination,
                &target,
                &text,
                test_expectation(&target)?,
                &account,
            )
        };
        let pending = ResourceLocks::sample_in(&account, &media).unwrap();
        assert!(stage().is_err());
        assert!(!target.exists());
        drop(pending);
        stage().unwrap().publish().unwrap();
        assert_eq!(std::fs::read_to_string(target).unwrap(), text);
        assert!(!media.join("kick.wav").exists());
    }

    #[test]
    fn save_refuses_if_a_created_or_reused_resource_changes() {
        for reused in [false, true] {
            let f = Fixture::new();
            std::fs::create_dir(f.old().join("media")).unwrap();
            write_sample(&f.old().join("media/kick.wav"));
            write_sample(&f.old().join("media/snare.wav"));
            let kick = f.new_dir().join("media/kick.wav");
            if reused {
                std::fs::create_dir(kick.parent().unwrap()).unwrap();
                std::fs::copy(f.old().join("media/kick.wav"), &kick).unwrap();
            }
            let project = oc_dsl::parse(KIT_SOURCE).unwrap();
            let staged =
                stage_score(&project, KIT_SOURCE, Some(&f.source()), &f.target(), None).unwrap();
            let mut bytes = std::fs::read(&kick).unwrap();
            if reused {
                // An identical payload at a new file identity still needs
                // its own adoption decision.
                let incoming = f.new_dir().join("incoming.wav");
                std::fs::rename(&kick, &incoming).unwrap();
                std::fs::write(&kick, &bytes).unwrap();
            } else {
                bytes[0] ^= 1;
                std::fs::write(&kick, &bytes).unwrap();
            }

            assert!(staged.file.publish().is_err());
            assert!(!f.target().exists());
            assert!(!f.new_dir().join("media/snare.wav").exists());
            assert_eq!(std::fs::read(&kick).unwrap(), bytes);
        }
    }

    #[test]
    fn staged_rollback_keeps_replacements_and_in_place_edits() {
        for replace in [false, true] {
            let f = Fixture::new();
            std::fs::create_dir(f.old().join("media")).unwrap();
            write_sample(&f.old().join("media/kick.wav"));
            write_sample(&f.old().join("media/snare.wav"));
            let project = oc_dsl::parse(KIT_SOURCE).unwrap();
            let staged =
                stage_score(&project, KIT_SOURCE, Some(&f.source()), &f.target(), None).unwrap();
            let dir = f.new_dir().join("media");
            let kick = dir.join("kick.wav");
            let modified = kick.metadata().unwrap().modified().unwrap();
            let mut expected = std::fs::read(&kick).unwrap();
            if replace {
                // Even identical bytes and timestamps don't transfer ownership.
                std::fs::rename(&kick, f.new_dir().join("previous.wav")).unwrap();
            } else {
                expected[0] ^= 1;
            }
            std::fs::write(&kick, &expected).unwrap();
            std::fs::File::options()
                .write(true)
                .open(&kick)
                .unwrap()
                .set_modified(modified)
                .unwrap();
            if replace {
                drop(staged);
            } else {
                std::fs::create_dir(f.target()).unwrap();
                assert!(staged.file.publish().is_err());
                std::fs::remove_dir(f.target()).unwrap();
            }
            assert_eq!(std::fs::read(&kick).unwrap(), expected);
            assert!(!dir.join("snare.wav").exists());
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
            std::fs::remove_file(&kick).unwrap();
            save(&project, KIT_SOURCE, Some(&f.source()), &f.target()).unwrap();
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
        }
    }

    #[cfg(unix)]
    #[test]
    fn staged_rollback_does_not_follow_a_replaced_directory_or_file() {
        use std::os::unix::fs::symlink;
        for parent in [true, false] {
            let f = Fixture::new();
            std::fs::create_dir(f.old().join("media")).unwrap();
            write_sample(&f.old().join("media/kick.wav"));
            write_sample(&f.old().join("media/snare.wav"));
            let project = oc_dsl::parse(KIT_SOURCE).unwrap();
            let staged =
                stage_score(&project, KIT_SOURCE, Some(&f.source()), &f.target(), None).unwrap();
            let media = f.new_dir().join("media");
            let path = if parent {
                media.clone()
            } else {
                media.join("kick.wav")
            };
            let moved = f.new_dir().join("moved");
            std::fs::rename(&path, &moved).unwrap();
            // The new symlink leads back to exactly the installed file.
            symlink(&moved, &path).unwrap();
            drop(staged);
            assert!(path.is_symlink());
            assert!(media.join("kick.wav").is_file());
        }
    }

    #[test]
    fn plain_saves_reserve_direct_parents_and_keep_missing_paths() {
        let f = Fixture::new();
        let text = KIT_SOURCE.replace("media/", "media/sub/");
        let kit = oc_dsl::parse(&text).unwrap();
        let path = f.target();
        let plain = || {
            stage_score(&kit, &text, Some(&path), &path, None)
                .unwrap()
                .file
        };
        let first = plain();
        let second = plain();
        assert_eq!(first._resource_locks.files.len(), 2);
        assert_eq!(second._resource_locks.files.len(), 2);
        assert!(first.collected.as_ref().unwrap().created.is_empty());
        assert!(!f.new_dir().join("media").exists());
        drop(first);
        second.publish().unwrap();
        assert_eq!(std::fs::read_to_string(path).unwrap(), text);
    }

    #[test]
    fn a_plain_save_with_many_missing_parents_keeps_bounded_reservations() {
        let f = Fixture::new();
        let account = f.0.join("account");
        let target = f.target();
        let text = KIT_SOURCE.replace("media/", "media/sub/");
        let local = oc_dsl::parse(&text).unwrap();
        let plain = || {
            let (directory, mut collection) =
                prepare_collection(&local, Some(&target), &target, None)?;
            for index in 0..=MAX_FILES {
                collection.add(&PathBuf::from(format!("absent-{index}/take.wav")), "take")?;
            }
            stage_text_in(
                collection,
                &directory,
                &target,
                &text,
                test_expectation(&target)?,
                &account,
            )
        };
        let output = f.new_dir().join("media/sub");
        std::fs::create_dir_all(&output).unwrap();
        let nested = output.join("other.ocp");
        let writer = || {
            let directory = output.canonicalize().unwrap();
            let mut collection = Collection::new(&f.old());
            collection
                .files
                .insert("kick.wav".into(), b"media".to_vec());
            stage_text_in(
                collection,
                &directory,
                &nested,
                &text,
                test_expectation(&nested)?,
                &account,
            )
        };
        let pending = plain().unwrap();
        assert_eq!(pending._resource_locks.files.len(), 1);
        assert!((1..=16).contains(&pending._resource_locks.intents.len()));
        assert!(writer().is_err());
        assert!(!output.join("kick.wav").exists());
        drop(pending);
        let pending = writer().unwrap();
        assert!(plain().is_err());
        drop(pending);
        assert!(!output.join("kick.wav").exists());
        plain().unwrap().publish().unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), text);
        assert!(!f.new_dir().join("absent-0").exists());
    }

    #[test]
    fn staged_nested_samples_exclude_plain_saves_in_both_layouts() {
        for inner_collects in [false, true] {
            for in_place_first in [false, true] {
                let f = Fixture::new();
                let samples = f.old().join("media/sub");
                std::fs::create_dir_all(&samples).unwrap();
                write_sample(&samples.join("kick.wav"));
                write_sample(&samples.join("snare.wav"));
                let nested = f.new_dir().join("media");
                std::fs::create_dir(&nested).unwrap();
                let outer_text = KIT_SOURCE.replace("media/", "media/sub/");
                let inner_text = KIT_SOURCE.replace("media/", "sub/");
                let (old, target, text, plain, plain_text) = if inner_collects {
                    (
                        f.old().join("media/source.ocp"),
                        nested.join("other.ocp"),
                        inner_text,
                        f.target(),
                        outer_text,
                    )
                } else {
                    (
                        f.source(),
                        f.target(),
                        outer_text,
                        nested.join("other.ocp"),
                        inner_text,
                    )
                };
                let kit = oc_dsl::parse(&text).unwrap();
                let local = oc_dsl::parse(&plain_text).unwrap();
                let stage = |same: bool| {
                    if same {
                        stage_score(&local, &plain_text, Some(&plain), &plain, None)
                    } else {
                        stage_score(&kit, &text, Some(&old), &target, None)
                    }
                };
                let first = stage(in_place_first).unwrap();
                if !in_place_first {
                    // Check intermediate coverage independently of the
                    // reader's direct-reference lock on the leaf.
                    assert_eq!(
                        first.file._resource_locks.files.len(),
                        if inner_collects { 2 } else { 3 }
                    );
                }
                assert!(stage(!in_place_first).is_err());
                drop(first);
                assert!(!plain.exists() && !target.exists());
                assert!(!nested.join("sub/kick.wav").exists());
                stage(false).unwrap().file.publish().unwrap();
                stage(true).unwrap().file.publish().unwrap();
                assert!(oc_dsl::media::missing(&local, plain.parent().unwrap()).is_empty());
            }
        }
    }

    #[test]
    fn nested_destinations_cannot_adopt_each_others_staged_samples() {
        for nested_first in [false, true] {
            let f = Fixture::new();
            let samples = f.old().join("media");
            std::fs::create_dir(&samples).unwrap();
            write_sample(&samples.join("kick.wav"));
            write_sample(&samples.join("snare.wav"));
            let nested = f.new_dir().join("media");
            if nested_first {
                std::fs::create_dir(&nested).unwrap();
            }
            let stage = |inside| {
                let (text, old, target) = if inside {
                    (
                        KIT_SOURCE.replace("media/", ""),
                        samples.join("source.ocp"),
                        nested.join("other.ocp"),
                    )
                } else {
                    (KIT_SOURCE.to_string(), f.source(), f.target())
                };
                let kit = oc_dsl::parse(&text).unwrap();
                stage_score(&kit, &text, Some(&old), &target, None)
            };
            let first = stage(nested_first).unwrap();
            let contender = stage(!nested_first).and_then(|next| next.file.publish());
            drop(first);
            let winner = if nested_first {
                f.target()
            } else {
                nested.join("other.ocp")
            };
            if contender.is_ok() {
                let reopened = oc_dsl::parse(&std::fs::read_to_string(&winner).unwrap()).unwrap();
                assert!(oc_dsl::media::missing(&reopened, winner.parent().unwrap()).is_empty());
            }
            assert!(contender.is_err());
            assert!(!winner.exists());
            assert!(!nested.join("kick.wav").exists());
            stage(!nested_first).unwrap().file.publish().unwrap();
            let reopened = oc_dsl::parse(&std::fs::read_to_string(&winner).unwrap()).unwrap();
            assert!(oc_dsl::media::missing(&reopened, winner.parent().unwrap()).is_empty());
            assert_eq!(
                std::fs::read(nested.join("kick.wav")).unwrap(),
                std::fs::read(samples.join("kick.wav")).unwrap()
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_staged_reservation_ends_even_with_inherited_descriptors() {
        let f = Fixture::new();
        std::fs::create_dir(f.old().join("media")).unwrap();
        write_sample(&f.old().join("media/kick.wav"));
        write_sample(&f.old().join("media/snare.wav"));
        let kit = oc_dsl::parse(KIT_SOURCE).unwrap();
        let stage = |path: &Path| stage_score(&kit, KIT_SOURCE, Some(&f.source()), path, None);
        let blocked = f.new_dir().join("occupied.ocp");
        let sample = f.new_dir().join("media/kick.wav");

        // Like an inherited descriptor, try_clone shares the open file
        // description. Hold every duplicate until the next save succeeds.
        let mut inherited = Vec::new();
        let mut reserve = |path: &Path| {
            let staged = stage(path).unwrap();
            let locks = &staged.file._resource_locks;
            assert!(!locks.files.is_empty());
            inherited.extend(
                locks
                    .files
                    .iter()
                    .chain(&locks.intents)
                    .map(|file| file.try_clone().unwrap()),
            );
            assert!(stage(&f.target()).is_err());
            assert!(sample.is_file());
            staged.file
        };

        drop(reserve(&f.target()));
        assert!(!sample.exists());
        let staged = reserve(&blocked);
        std::fs::create_dir(&blocked).unwrap();
        assert!(staged.publish().is_err());
        assert!(!sample.exists());
        reserve(&f.target()).publish().unwrap();
        assert!(sample.is_file());
        stage(&f.new_dir().join("next.ocp"))
            .unwrap()
            .file
            .publish()
            .unwrap();
        assert_eq!(
            std::fs::read(&sample).unwrap(),
            std::fs::read(f.old().join("media/kick.wav")).unwrap()
        );
        drop(inherited);
    }

    #[test]
    fn staged_media_cannot_be_adopted_before_commit_or_rollback() {
        let f = Fixture::new();
        std::fs::create_dir(f.old().join("media")).unwrap();
        write_sample(&f.old().join("media/kick.wav"));
        write_sample(&f.old().join("media/snare.wav"));
        let kit = oc_dsl::parse(KIT_SOURCE).unwrap();
        let stage = |target: &Path| stage_score(&kit, KIT_SOURCE, Some(&f.source()), target, None);
        let first = stage(&f.target()).unwrap();
        let sample = f.new_dir().join("media/kick.wav");
        assert!(sample.is_file());
        let other = f.new_dir().join("other.ocp");
        for target in [f.target(), other.clone()] {
            assert!(stage(&target).is_err());
            assert!(!target.exists());
        }
        // Independent folders can publish while this one is reserved.
        let separate = Fixture::new();
        stage(&separate.target()).unwrap().file.publish().unwrap();
        drop(first);
        assert!(!sample.exists());
        assert!(oc_dsl::media::missing(&kit, &separate.new_dir()).is_empty());

        // A failed replacement gives up the reservation and its own assets.
        let staged = stage(&other).unwrap();
        std::fs::create_dir(&other).unwrap();
        assert!(staged.file.publish().is_err());
        assert!(!sample.exists());
        stage(&f.target()).unwrap().file.publish().unwrap();
        // An occupied target is refused before touching the winner's assets.
        assert!(stage(&other).is_err());
        let winner = oc_dsl::parse(&std::fs::read_to_string(f.target()).unwrap()).unwrap();
        assert!(oc_dsl::media::missing(&winner, &f.new_dir()).is_empty());
        assert_eq!(render(&winner, f.new_dir()), render(&kit, f.old()));
    }

    #[test]
    fn a_relative_kit_moves_its_layer_samples_and_still_renders() {
        let f = Fixture::new();
        std::fs::create_dir_all(f.old().join("media")).unwrap();
        write_sample(&f.old().join("media/kick.wav"));
        write_sample(&f.old().join("media/snare.wav"));
        let p = oc_dsl::parse(KIT_SOURCE).unwrap();
        let before = render(&p, f.old());
        assert!(
            before.iter().any(|value| value.abs() > 0.001),
            "the kit is silent"
        );
        save(&p, KIT_SOURCE, Some(&f.source()), &f.target()).unwrap();
        // The document keeps its relative paths; both samples move beside it.
        assert_eq!(std::fs::read_to_string(f.target()).unwrap(), KIT_SOURCE);
        for name in ["kick.wav", "snare.wav"] {
            assert_eq!(
                std::fs::read(f.new_dir().join("media").join(name)).unwrap(),
                std::fs::read(f.old().join("media").join(name)).unwrap()
            );
        }
        let reopened = oc_dsl::parse(&std::fs::read_to_string(f.target()).unwrap()).unwrap();
        assert!(oc_dsl::media::missing(&reopened, &f.new_dir()).is_empty());
        std::fs::remove_dir_all(f.old().join("media")).unwrap();
        assert_eq!(before, render(&reopened, f.new_dir()));
        // A plain save in the same directory still collects nothing.
        let plain = collect(&reopened, Some(&f.target()), &f.target()).unwrap();
        assert!(plain.created.is_empty());
        assert!(plain.warnings.is_empty());
    }

    #[test]
    fn a_missing_kit_layer_is_skipped_with_a_warning() {
        let f = Fixture::new();
        std::fs::create_dir_all(f.old().join("media")).unwrap();
        write_sample(&f.old().join("media/kick.wav"));
        write_sample(&f.old().join("media/snare.wav"));
        let p = oc_dsl::parse(KIT_SOURCE).unwrap();
        std::fs::remove_file(f.old().join("media/snare.wav")).unwrap();
        let collected = f.run(&p).unwrap();
        assert_eq!(collected.created.len(), 1, "{:?}", collected.created);
        assert!(f.new_dir().join("media/kick.wav").is_file());
        assert!(!f.new_dir().join("media/snare.wav").exists());
        assert_eq!(collected.warnings.len(), 1, "{:?}", collected.warnings);
        assert!(
            collected.warnings[0].contains("media/snare.wav"),
            "{:?}",
            collected.warnings
        );
        assert!(
            !collected.warnings[0].contains("kick.wav"),
            "{:?}",
            collected.warnings
        );
        // The saved document still loads; the absent layer stays optional.
        let reopened = f.save_as(&p);
        assert!(oc_dsl::media::missing(&reopened, &f.new_dir()).is_empty());
    }

    #[test]
    fn the_project_bounds_refuse_before_anything_is_written() {
        let f = Fixture::new();
        std::fs::write(f.old().join("voice.bin"), b"state").unwrap();
        let root = f.old().canonicalize().unwrap();
        let mut collection = Collection::new(&root);
        for index in 0..MAX_FILES {
            collection
                .files
                .insert(PathBuf::from(format!("f{index}")), Vec::new());
        }
        let error = collection
            .insert(Path::new("voice.bin"), "preset 'x'")
            .unwrap_err();
        assert!(error.contains("256MiB/project bound"));
        assert_eq!(
            collection
                .insert_credit(PathBuf::from("voice.json"), vec![1])
                .unwrap_err(),
            error
        );
        assert!(!collection.files.contains_key(Path::new("voice.json")));
        assert!(!f.new_dir().join("voice.bin").exists());
        let mut group = Collection::new(&root);
        group
            .files
            .insert(PathBuf::from("kit.sfz"), b"sfz".to_vec());
        assert_eq!(collection.merge(group).unwrap_err(), error);

        let empty = Collection::new(&root);
        assert!(empty.check_capacity(MAX_FILES, MAX_TOTAL_BYTES).is_ok());
        assert_eq!(
            empty.check_capacity(1, MAX_TOTAL_BYTES + 1).unwrap_err(),
            error
        );
    }
}

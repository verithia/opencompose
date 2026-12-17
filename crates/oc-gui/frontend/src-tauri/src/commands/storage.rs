//! The Storage page: what this build keeps on disk, and the one safe deletion.
//!
//! Every count is read from the filesystem, so the page reports what is there
//! rather than what a project claims to use. The clear action deletes files
//! inside the open project's `media/samples` directory only; it never walks
//! outside it and never touches the project file.

use std::path::{Path, PathBuf};

use serde::Serialize;
use tauri::State;

use crate::project_data::OwnerAccess;
use crate::state::AppState;

use super::shared::run_blocking;

/// Installed SoundFont packs and where they live.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SoundfontStorage {
    pub dir: String,
    /// Packs the pack index knows; a folder can hold files no index names.
    pub installed: usize,
    /// Every soundfont file under the directory.
    pub files: usize,
    pub bytes: u64,
}

/// One plugin format and how many bundles were found for it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FormatStorage {
    pub format: String,
    pub count: usize,
    pub bytes: u64,
}

/// Plugin bundles found in one search path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PluginFolder {
    pub path: String,
    pub count: usize,
    pub bytes: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
/// Plugin storage usage.
pub struct PluginStorage {
    pub measured: bool,
    pub by_format: Vec<FormatStorage>,
    pub folders: Vec<PluginFolder>,
    pub bytes: u64,
}

/// The open project's sample cache.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SampleStorage {
    /// `null` until the project has a file, so it has no media folder yet.
    pub dir: Option<String>,
    pub files: usize,
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
/// Clip PCM cache usage.
pub struct ClipPcmStorage {
    pub decoded: oc_engine::media_cache::ClipCacheUsage,
    pub processed: oc_engine::media_cache::ClipCacheUsage,
    /// Vocal analyses and tune or harmony bakes, under their own bound.
    pub vocal: oc_engine::vocal_cache::VocalCacheUsage,
}

fn clip_pcm_report() -> ClipPcmStorage {
    ClipPcmStorage {
        decoded: oc_engine::media_cache::shared().disk_usage(),
        processed: oc_engine::derived_cache::shared().disk_usage(),
        vocal: oc_engine::vocal_cache::usage(
            oc_engine::vocal_analysis::default_cache_dir().as_deref(),
        ),
    }
}

/// What the app keeps for projects and workspace folders: edit histories, AI
/// notes, recovery copies and conversations, each with whether the file or
/// folder it belongs to is gone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProjectDataStorage {
    pub items: Vec<crate::project_data::stale::DataItem>,
    /// How long a gone item waits before the startup sweep removes it.
    pub stale_after_days: u64,
    pub total_bytes: u64,
}

fn project_data_report(access: OwnerAccess) -> ProjectDataStorage {
    let mut items = crate::project_data::stale::inventory(std::time::SystemTime::now(), access);
    // The page labels due items as scheduled for deletion on next startup.
    if OwnerAccess::BACKGROUND == OwnerAccess::StoredOnly {
        for item in &mut items {
            item.due = false;
        }
    }
    ProjectDataStorage {
        total_bytes: items.iter().map(|item| item.bytes).sum(),
        stale_after_days: crate::project_data::stale::STALE_AFTER.as_secs() / 86_400,
        items,
    }
}

/// One folder of app data the page reports by size.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AppFolderId {
    /// Installed helper runtimes, such as the stem separator.
    Runtimes,
    /// The cached plugin catalog.
    PluginIndex,
    /// The preset library.
    Presets,
    /// Sample provider plugins.
    SampleProviders,
    /// Audition renders waiting to be handed to a conversation.
    AuditionScratch,
    /// Measured loudness trims of presets.
    PresetTrims,
    /// Diagnostic logs.
    Logs,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AppFolder {
    pub id: AppFolderId,
    pub path: String,
    pub files: usize,
    pub bytes: u64,
}

/// The folder the log row reports: the one this run's diagnostics log is in,
/// otherwise the folder the ordinary logger writes for `profile`.
fn logs_folder(profile: Option<&Path>) -> PathBuf {
    oc_diag::log_path()
        .and_then(|path| path.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| crate::diagnostics::log_dir_in(profile))
}

fn app_folders() -> Vec<AppFolder> {
    let config = crate::private_fs::config_dir();
    let cache_root = oc_engine::media_cache::default_cache_dir()
        .and_then(|media| media.parent().map(Path::to_path_buf));
    let logs = logs_folder(oc_audio::private_fs::explicit_config_dir().as_deref());
    let samples = std::env::var_os("OPENCOMPOSE_SAMPLE_PLUGIN_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| config.join("sample-providers"));
    let folders: [(AppFolderId, Option<PathBuf>); 7] = [
        (
            AppFolderId::Runtimes,
            crate::plugin_store::separator_runtime::root(),
        ),
        (
            AppFolderId::PluginIndex,
            Some(crate::plugin_index::index_dir()),
        ),
        (
            AppFolderId::Presets,
            Some(super::patch::preset_library().dir().to_path_buf()),
        ),
        (AppFolderId::SampleProviders, Some(samples)),
        (
            AppFolderId::AuditionScratch,
            super::audition_scratch::scratch_dir().ok(),
        ),
        (
            AppFolderId::PresetTrims,
            cache_root.map(|root| root.join("preset-trims")),
        ),
        (AppFolderId::Logs, Some(logs)),
    ];
    folders
        .into_iter()
        .filter_map(|(id, path)| {
            let path = path?;
            let (files, bytes) = dir_usage(&path, 0);
            Some(AppFolder {
                id,
                path: path.display().to_string(),
                files,
                bytes,
            })
        })
        .collect()
}

/// Everything the Storage page shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StorageReport {
    pub soundfonts: SoundfontStorage,
    pub plugins: PluginStorage,
    pub samples: SampleStorage,
    pub clip_pcm: ClipPcmStorage,
    /// Conversations: messages, DSL versions and the archived audition audio.
    pub sessions: SessionStorage,
    /// Histories, notes, recovery copies and conversations by project.
    pub project_data: ProjectDataStorage,
    /// The other folders the app keeps.
    pub app_folders: Vec<AppFolder>,
    /// The private file this build writes its own preferences to.
    pub preferences: String,
}

/// One workspace directory of conversations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WorkspaceStorage {
    /// The directory a person recognises, e.g. `/Users/me/songs`.
    pub path: String,
    /// The hash directory the store groups it under.
    pub key: String,
    pub sessions: Vec<SessionEntry>,
    pub bytes: u64,
}

/// One conversation, with the size it occupies on disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SessionEntry {
    pub id: String,
    pub title: String,
    pub bytes: u64,
    pub updated: String,
}

/// Conversation storage, split by workspace plus the shared audition archive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SessionStorage {
    pub root: String,
    pub workspaces: Vec<WorkspaceStorage>,
    /// Every archived audition file: clips and renders, referenced or not.
    pub audio_bytes: u64,
    /// The archive's two directories, their sizes and their shared budget.
    pub auditions: crate::ai::sessions::AuditionArchive,
    pub total_bytes: u64,
}

/// Label for one plugin format, as the page shows it.
fn format_label(format: oc_audio::PluginFormat) -> &'static str {
    match format {
        oc_audio::PluginFormat::Vst3 => "VST3",
        oc_audio::PluginFormat::Clap => "CLAP",
        oc_audio::PluginFormat::Au => "AU",
        oc_audio::PluginFormat::Lv2 => "LV2",
        oc_audio::PluginFormat::Vst2 => "VST2",
        oc_audio::PluginFormat::Internal => "Built-in",
    }
}

/// Measure the discovered bundle directory or the stand-alone plugin file.
fn plugin_bytes(path: &Path) -> u64 {
    std::fs::symlink_metadata(path).map_or(0, |metadata| {
        if metadata.is_dir() {
            dir_usage(path, 0).1
        } else {
            metadata.len()
        }
    })
}

/// Files and bytes under `dir`, following subdirectories to a fixed depth.
fn dir_usage(dir: &Path, depth: usize) -> (usize, u64) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return (0, 0);
    };
    let mut files = 0;
    let mut bytes = 0;
    for entry in entries.flatten() {
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if metadata.is_dir() {
            if depth < 3 {
                let (nested_files, nested_bytes) = dir_usage(&entry.path(), depth + 1);
                files += nested_files;
                bytes += nested_bytes;
            }
            continue;
        }
        files += 1;
        bytes += metadata.len();
    }
    (files, bytes)
}

/// The sample cache of the open project, or `None` before it has a file.
fn samples_dir(state: &AppState) -> Option<PathBuf> {
    let file = state.lock_inner().file_path.clone()?;
    let root = file.parent()?;
    Some(root.join(crate::samples::SAMPLES_SUBDIR))
}

fn samples_report_at(dir: Option<&Path>) -> SampleStorage {
    let Some(dir) = dir else {
        return SampleStorage {
            dir: None,
            files: 0,
            bytes: 0,
        };
    };
    let (files, bytes) = dir_usage(dir, 0);
    SampleStorage {
        dir: Some(dir.display().to_string()),
        files,
        bytes,
    }
}

/// Conversation storage: every workspace's messages and DSL versions, plus the
/// shared audition archive.
fn sessions_report() -> SessionStorage {
    sessions_report_at(crate::ai::sessions::Store::config().root())
}

/// The same report for an explicit store root, so tests do not touch the
/// operator's conversations.
fn sessions_report_at(root: &Path) -> SessionStorage {
    let root = root.to_path_buf();
    // Audition clips live in one shared archive; a session's size includes the
    // assets its own messages reference, or a conversation with a dozen
    // auditions would report a few kilobytes.
    let clips = shared_assets(&root.join("audition-media"));
    let renders = shared_assets(&root.join("audition-renders"));
    let auditions = crate::ai::sessions::audition_archive(&root);

    let mut groups: Vec<WorkspaceStorage> = Vec::new();
    let mut total = 0u64;
    let mut referenced = std::collections::HashSet::new();
    for entry in std::fs::read_dir(&root).into_iter().flatten().flatten() {
        let workspace = entry.path();
        if !workspace.is_dir()
            || workspace
                .file_name()
                .is_some_and(|name| name == "audition-media" || name == "audition-renders")
        {
            continue;
        }
        let key = workspace
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default()
            .to_string();
        let mut sessions: Vec<SessionEntry> = Vec::new();
        let mut workspace_bytes = 0u64;
        for session in std::fs::read_dir(&workspace)
            .into_iter()
            .flatten()
            .flatten()
        {
            let dir = session.path();
            if !dir.is_dir() {
                continue;
            }
            let Some(meta) = crate::ai::sessions::read_meta_for_storage(&dir) else {
                continue;
            };
            let (_, own) = dir_usage(&dir, 0);
            let hashes = referenced_hashes(&dir);
            let bytes = own + asset_bytes(&hashes, &clips) + asset_bytes(&hashes, &renders);
            referenced.extend(hashes);
            workspace_bytes += bytes;
            sessions.push(SessionEntry {
                id: meta.id,
                title: meta.title,
                bytes,
                updated: meta.updated,
            });
        }
        if sessions.is_empty() {
            continue;
        }
        sessions.sort_by_key(|session| std::cmp::Reverse(session.bytes));
        total += workspace_bytes;
        groups.push(WorkspaceStorage {
            path: workspace_path(&workspace),
            key,
            sessions,
            bytes: workspace_bytes,
        });
    }
    groups.sort_by_key(|group| std::cmp::Reverse(group.bytes));
    let archive_bytes = auditions.media.bytes + auditions.renders.bytes;
    // A session's own size already counts the assets it names, so only what no
    // conversation references is added on top.
    let named = asset_bytes(&referenced, &clips) + asset_bytes(&referenced, &renders);
    total += archive_bytes.saturating_sub(named);
    SessionStorage {
        root: root.display().to_string(),
        workspaces: groups,
        audio_bytes: archive_bytes,
        auditions,
        total_bytes: total,
    }
}

/// Every file in one archive directory, keyed by the content hash in its name.
fn shared_assets(dir: &Path) -> std::collections::HashMap<String, u64> {
    let mut assets = std::collections::HashMap::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        let bytes = entry.metadata().map(|meta| meta.len()).unwrap_or(0);
        assets.insert(stem.to_ascii_lowercase(), bytes);
    }
    assets
}

/// The asset hashes one session's messages name.
fn referenced_hashes(dir: &Path) -> std::collections::HashSet<String> {
    let Ok(text) = std::fs::read_to_string(dir.join("messages.jsonl")) else {
        return std::collections::HashSet::new();
    };
    let mut seen = std::collections::HashSet::new();
    for token in text.split(|c: char| !c.is_ascii_hexdigit()) {
        if token.len() == 64 {
            seen.insert(token.to_ascii_lowercase());
        }
    }
    seen
}

/// Bytes of shared audition assets these hashes name, counted once.
fn asset_bytes(
    hashes: &std::collections::HashSet<String>,
    assets: &std::collections::HashMap<String, u64>,
) -> u64 {
    hashes
        .iter()
        .filter_map(|hash| assets.get(hash))
        .sum::<u64>()
}

/// The directory a workspace hash stands for, read from one of its sessions.
fn workspace_path(workspace: &Path) -> String {
    for session in std::fs::read_dir(workspace).into_iter().flatten().flatten() {
        if let Some(meta) = crate::ai::sessions::read_meta_for_storage(&session.path())
            && let Some(path) = meta.workspace.as_deref().filter(|path| !path.is_empty())
        {
            return path.to_string();
        }
    }
    workspace.display().to_string()
}

fn soundfonts_report() -> SoundfontStorage {
    let dir = crate::soundfont_store::dir();
    let installed = crate::soundfont_store::installed(&dir)
        .map(|packs| packs.len())
        .unwrap_or(0);
    let (files, bytes) = dir_usage(&dir, 0);
    SoundfontStorage {
        dir: dir.display().to_string(),
        installed,
        files,
        bytes,
    }
}

// Opening Storage or clearing a project cache must not inspect plugin roots.
static LAST_PLUGIN_REPORT: std::sync::Mutex<Option<PluginStorage>> = std::sync::Mutex::new(None);

fn plugins_report() -> PluginStorage {
    let previous = oc_host::published_scan_snapshot();
    let observations = crate::plugin_inventory::observe_plugin_roots(previous.as_deref(), false);
    plugins_report_for(&observations, plugin_bytes, |path| dir_usage(path, 0))
}

fn plugins_report_for(
    roots: &[oc_host::RootObservation],
    bundle_bytes: impl Fn(&Path) -> u64,
    folder_usage: impl Fn(&Path) -> (usize, u64),
) -> PluginStorage {
    let complete = roots
        .iter()
        .filter(|root| root.access == oc_host::RootAccess::Complete);
    let mut seen = std::collections::HashSet::new();
    let bundles = complete
        .clone()
        .flat_map(|root| &root.bundles)
        .filter(|bundle| seen.insert((bundle.path(), bundle.format)));
    let mut counts: Vec<FormatStorage> = Vec::new();
    for bundle in bundles {
        let label = format_label(bundle.format);
        let bytes = bundle_bytes(bundle.path());
        match counts.iter_mut().find(|entry| entry.format == label) {
            Some(entry) => {
                entry.count += 1;
                entry.bytes += bytes;
            }
            None => counts.push(FormatStorage {
                format: label.to_string(),
                count: 1,
                bytes,
            }),
        }
    }
    counts.sort_by(|a, b| a.format.cmp(&b.format));
    let folders: Vec<PluginFolder> = complete
        .map(|root| {
            let (count, bytes) = folder_usage(Path::new(&root.path));
            PluginFolder {
                path: root.path.clone(),
                count,
                bytes,
            }
        })
        .collect();
    PluginStorage {
        measured: true,
        by_format: counts,
        bytes: folders.iter().map(|folder| folder.bytes).sum(),
        folders,
    }
}

fn report(state: &AppState) -> StorageReport {
    report_at(samples_dir(state).as_deref())
}

fn report_at(samples: Option<&Path>) -> StorageReport {
    StorageReport {
        soundfonts: soundfonts_report(),
        plugins: LAST_PLUGIN_REPORT
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
            .unwrap_or_default(),
        samples: samples_report_at(samples),
        clip_pcm: clip_pcm_report(),
        sessions: sessions_report(),
        project_data: project_data_report(OwnerAccess::BACKGROUND),
        app_folders: app_folders(),
        preferences: crate::gui_settings::path().display().to_string(),
    }
}

/// Scan one block of the Storage page without walking the other sections. The
/// filesystem walk runs on the blocking pool, so the webview keeps painting.
#[tauri::command]
pub async fn storage_scan(
    state: State<'_, AppState>,
    section: String,
) -> Result<serde_json::Value, String> {
    let samples = samples_dir(&state);
    run_blocking(move || {
        let value = match section.as_str() {
            "clip_pcm" => serde_json::to_value(clip_pcm_report()).unwrap_or_default(),
            "project_data" => {
                serde_json::to_value(project_data_report(OwnerAccess::Inspect)).unwrap_or_default()
            }
            "app_folders" => serde_json::to_value(app_folders()).unwrap_or_default(),
            "sessions" => serde_json::to_value(sessions_report()).unwrap_or_default(),
            "soundfonts" => serde_json::to_value(soundfonts_report()).unwrap_or_default(),
            "plugins" => serde_json::to_value({
                let mut plugins = plugins_report();
                plugins.bytes = plugins.by_format.iter().map(|entry| entry.bytes).sum();
                *LAST_PLUGIN_REPORT
                    .lock()
                    .unwrap_or_else(|error| error.into_inner()) = Some(plugins.clone());
                plugins
            })
            .unwrap_or_default(),
            "samples" => {
                serde_json::to_value(samples_report_at(samples.as_deref())).unwrap_or_default()
            }
            other => serde_json::json!({ "error": format!("unknown storage section '{other}'") }),
        };
        Ok(value)
    })
    .await
}

/// Counts and paths; opening the page writes nothing.
#[tauri::command]
pub async fn storage_report(state: State<'_, AppState>) -> Result<StorageReport, String> {
    let samples = samples_dir(&state);
    run_blocking(move || Ok(report_at(samples.as_deref()))).await
}

/// Reclaim generated clip audio that no reader still needs.
#[tauri::command]
pub async fn clear_clip_pcm_cache() -> Result<ClipPcmStorage, String> {
    run_blocking(|| {
        oc_engine::media_cache::shared().clear();
        oc_engine::derived_cache::shared().clear();
        if let Some(dir) = oc_engine::vocal_analysis::default_cache_dir() {
            oc_engine::vocal_cache::clear(&dir);
        }
        Ok(clip_pcm_report())
    })
    .await
}

/// Delete the open project's sample cache and report what is left.
#[tauri::command]
pub fn clear_sample_cache(state: State<AppState>) -> Result<StorageReport, String> {
    let Some(dir) = samples_dir(&state) else {
        return Err(
            "Save the project first: its media folder lives beside the project file.".into(),
        );
    };
    match std::fs::read_dir(&dir) {
        Ok(entries) => {
            for entry in entries.flatten() {
                let path = entry.path();
                let removed = if path.is_dir() {
                    std::fs::remove_dir_all(&path)
                } else {
                    std::fs::remove_file(&path)
                };
                if let Err(error) = removed {
                    return Err(format!("cannot remove '{}': {error}", path.display()));
                }
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("cannot read '{}': {error}", dir.display())),
    }
    Ok(report(&state))
}

/// Delete every archived audition file, referenced or not, and report what is
/// left. Conversations keep the paths their messages name.
#[tauri::command]
pub fn clear_audition_archive(state: State<AppState>) -> Result<StorageReport, String> {
    crate::ai::sessions::Store::config()
        .clear_audition_archive()
        .map_err(|error| format!("cannot clear the audition archive: {error}"))?;
    Ok(report(&state))
}

/// Remove a cache folder no reader uses any more, off the startup path. The
/// folder holds only files the cache can rebuild.
pub(crate) fn retire_cache(dir: PathBuf) {
    if !dir.is_dir()
        || oc_engine::media_cache::default_cache_dir().as_deref() == Some(dir.as_path())
    {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("retire-cache".into())
        .spawn(move || {
            if let Err(error) = std::fs::remove_dir_all(&dir) {
                log::warn!("cannot remove the retired cache {}: {error}", dir.display());
            }
        });
}

/// Remove the data of one project or workspace folder that is gone, and
/// report what is left. The open project's data is refused.
#[tauri::command]
pub async fn remove_project_data(
    state: State<'_, AppState>,
    requests: State<'_, crate::ai_service::Requests>,
    kind: crate::project_data::stale::DataKind,
    key: String,
) -> Result<ProjectDataStorage, String> {
    let open = state.lock_inner().file_path.clone();
    let requests = requests.inner().clone();
    run_blocking(move || {
        let busy = |id: &str| requests.session_busy(id).unwrap_or(true);
        crate::project_data::stale::remove(kind, &key, open.as_deref(), &busy)
            .map_err(|error| error.to_string())?;
        Ok(project_data_report(OwnerAccess::BACKGROUND))
    })
    .await
}

/// Open one https address in the platform's browser.
#[tauri::command]
pub fn open_url(url: String) -> Result<(), String> {
    open_https_url(&url)
}

/// Open an https address in the platform's browser.
///
/// Every surface that opens a web page calls this function, so an address with
/// another scheme, or one carrying whitespace, is refused before a process
/// starts.
pub fn open_https_url(url: &str) -> Result<(), String> {
    if !url.starts_with("https://") || url.chars().any(char::is_whitespace) {
        return Err(format!("not an https address: {url}"));
    }
    #[cfg(target_os = "macos")]
    let mut command = {
        let mut command = std::process::Command::new("open");
        command.arg(url);
        command
    };
    #[cfg(target_os = "windows")]
    let mut command = {
        // No shell: cmd re-parses and expands the URL. rundll32 receives it as
        // one argument, the same path the plugin store uses for vendor pages.
        let mut command = std::process::Command::new("rundll32");
        command.args(["url.dll,FileProtocolHandler", url]);
        command
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut command = {
        let mut command = std::process::Command::new("xdg-open");
        command.arg(url);
        command
    };
    command
        .spawn()
        .map(|_| ())
        .map_err(|error| format!("cannot open {url}: {error}"))
}

/// Open a folder the page names in the platform's file manager.
#[tauri::command]
pub fn open_storage_folder(path: String) -> Result<(), String> {
    let target = PathBuf::from(&path);
    if !target.is_dir() {
        return Err(format!("not a folder: {path}"));
    }
    #[cfg(target_os = "macos")]
    let mut command = {
        let mut command = std::process::Command::new("open");
        command.arg(&target);
        command
    };
    #[cfg(target_os = "windows")]
    let mut command = {
        let mut command = std::process::Command::new("explorer");
        command.arg(&target);
        command
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut command = {
        let mut command = std::process::Command::new("xdg-open");
        command.arg(&target);
        command
    };
    command
        .spawn()
        .map(|_| ())
        .map_err(|error| format!("cannot open '{}': {error}", target.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_report_lists_project_data_with_its_state_and_every_app_folder() {
        use crate::edit_history::journal;
        let dir = tempfile::tempdir().unwrap();
        let _sessions = crate::ai::sessions::test_root(dir.path().join("sessions"));
        let _notes = crate::ai::project_instructions::test_root(&dir.path().join("notes"));
        let live = dir.path().join("live.ocp");
        std::fs::write(&live, "x").unwrap();
        let gone = dir.path().join("gone.ocp");
        for project in [&live, &gone] {
            journal::Marker::new(project, None)
                .write(&journal::dir_for(project))
                .unwrap();
        }
        let passive = project_data_report(OwnerAccess::StoredOnly);
        assert!(passive.items.iter().all(|item| !item.gone && !item.due));
        let report = project_data_report(OwnerAccess::Inspect);
        assert_eq!(passive.total_bytes, report.total_bytes);
        let state = |path: &Path| {
            let canonical = crate::project_data::canonical_path(path)
                .display()
                .to_string();
            report
                .items
                .iter()
                .find(|item| item.path.as_deref() == Some(canonical.as_str()))
                .map(|item| (item.kind, item.gone, item.due))
        };
        use crate::project_data::stale::DataKind;
        assert_eq!(state(&live), Some((DataKind::History, false, false)));
        assert_eq!(state(&gone), Some((DataKind::History, true, false)));
        assert_eq!(report.stale_after_days, 30);
        assert!(report.total_bytes > 0);
        let ids: Vec<AppFolderId> = app_folders().iter().map(|folder| folder.id).collect();
        assert_eq!(ids.len(), 7, "{ids:?}");
    }

    #[test]
    fn the_log_row_names_the_folder_the_ordinary_logger_writes() {
        // A run without diagnostics flags has no session log file.
        assert_eq!(oc_diag::log_path(), None);
        let profile = Path::new("profile-root");
        assert_eq!(logs_folder(Some(profile)), profile.join("logs"));
        assert_eq!(logs_folder(None), oc_diag::log_dir());
        let folders = app_folders();
        let logs = folders
            .iter()
            .find(|folder| folder.id == AppFolderId::Logs)
            .unwrap();
        let tauri_plugin_log::TargetKind::Folder { path, .. } =
            crate::diagnostics::app_log_target()
        else {
            panic!("the ordinary logger writes a file");
        };
        assert_eq!(logs.path, path.display().to_string());
    }

    #[test]
    fn only_https_addresses_reach_the_browser() {
        // Refused before a process starts: the vendor pages all arrive here.
        for url in [
            "http://vital.audio/",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "https://vital.audio/ x",
            "",
        ] {
            let error = open_https_url(url).unwrap_err();
            assert!(error.contains("not an https address"), "{error}");
        }
    }

    #[test]
    fn a_missing_directory_counts_as_empty() {
        let dir = std::env::temp_dir().join("opencompose-storage-missing-does-not-exist");
        assert_eq!(dir_usage(&dir, 0), (0, 0));
    }

    #[test]
    fn the_report_counts_both_audition_directories_against_one_budget() {
        let root = std::env::temp_dir().join(format!(
            "opencompose-storage-auditions-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        for (dir, hash, bytes) in [
            ("audition-media", "a".repeat(64), 4_096u64),
            ("audition-renders", "b".repeat(64), 8_192u64),
        ] {
            let path = root.join(dir).join(format!("{hash}.wav"));
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, vec![0u8; bytes as usize]).unwrap();
        }

        let report = sessions_report_at(&root);
        assert_eq!(report.auditions.media.files, 1);
        assert_eq!(report.auditions.media.bytes, 4_096);
        assert_eq!(report.auditions.renders.files, 1);
        assert_eq!(report.auditions.renders.bytes, 8_192);
        assert_eq!(
            report.auditions.media.dir,
            root.join("audition-media").display().to_string()
        );
        assert_eq!(
            report.auditions.renders.dir,
            root.join("audition-renders").display().to_string()
        );
        // Both directories share the cap, and both count as audition audio.
        assert_eq!(report.auditions.budget_bytes, 256 * 1024 * 1024);
        assert_eq!(report.audio_bytes, 4_096 + 8_192);
        // Neither archive directory is read as a workspace.
        assert!(report.workspaces.is_empty(), "{:?}", report.workspaces);
        // No conversation names them, so both are part of the total.
        assert_eq!(report.total_bytes, 4_096 + 8_192);

        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_session_counts_the_audio_its_messages_reference() {
        let root = std::env::temp_dir().join(format!(
            "opencompose-storage-sessions-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let session = root.join("ws-key").join("session-1");
        std::fs::create_dir_all(&session).unwrap();
        std::fs::create_dir_all(root.join("audition-media")).unwrap();
        let referenced = "a".repeat(64);
        let orphan = "b".repeat(64);
        std::fs::write(
            session.join("meta.json"),
            r#"{"id":"001a18de8dfe80000","title":"a take","created":"2026-11-01T00:00:00Z","updated":"2026-11-01T00:00:00Z","model":"m","provider":"p","workspace_key":"ws-key","workspace":"/songs","turns":1,"tokens":0}"#,
        )
        .unwrap();
        std::fs::write(
            session.join("messages.jsonl"),
            format!(
                "{{\"v\":1,\"kind\":\"turn\",\"at\":\"2026-11-01T00:00:00Z\",\"messages\":[{{\"role\":\"user\",\"content\":\"{referenced}\"}}]}}\n"
            ),
        )
        .unwrap();
        std::fs::write(
            root.join("audition-media")
                .join(format!("{referenced}.wav")),
            vec![0u8; 4096],
        )
        .unwrap();
        std::fs::write(
            root.join("audition-media").join(format!("{orphan}.wav")),
            vec![0u8; 8192],
        )
        .unwrap();

        let report = sessions_report_at(&root);
        let entry = &report.workspaces[0].sessions[0];
        assert!(entry.bytes >= 4096, "{}", entry.bytes);
        assert_eq!(report.audio_bytes, 4096 + 8192);
        // The workspace path comes from the session, not its hash directory.
        assert_eq!(report.workspaces[0].path, "/songs");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn plugin_storage_never_measures_a_refused_root_or_its_bundles() {
        let scratch = tempfile::tempdir().unwrap();
        let readable = scratch.path().join("Available");
        let refused = scratch.path().join("Revoked");
        for path in [&readable, &refused] {
            std::fs::create_dir(path).unwrap();
            std::fs::write(path.join("Mock.clap"), b"fixture").unwrap();
        }
        let folders = [&readable, &refused].map(|path| oc_host::PluginFolder {
            path: path.display().to_string(),
            origin: oc_host::FolderOrigin::User,
        });
        let mut observed =
            oc_host::walk_plugin_roots(&folders, &mut oc_host::DirectDirectoryAccess);
        assert_eq!(observed[1].bundles.len(), 1);
        observed[1].access = oc_host::RootAccess::Incomplete;
        let report = plugins_report_for(
            &observed,
            |path| {
                assert!(path.starts_with(&readable));
                7
            },
            |path| {
                assert_eq!(path, readable);
                (1, 7)
            },
        );
        assert_eq!(report.folders.len(), 1);
        assert_eq!(report.by_format[0].count, 1);
        assert_eq!(report.bytes, 7);
    }

    #[test]
    fn usage_walks_the_directory_it_is_given() {
        let dir = std::env::temp_dir().join(format!(
            "opencompose-storage-usage-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(dir.join("nested")).unwrap();
        std::fs::write(dir.join("one.wav"), [0u8; 4]).unwrap();
        std::fs::write(dir.join("nested/two.wav"), [0u8; 6]).unwrap();
        assert_eq!(dir_usage(&dir, 0), (2, 10));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn every_plugin_format_has_a_label() {
        for format in [
            oc_audio::PluginFormat::Vst3,
            oc_audio::PluginFormat::Clap,
            oc_audio::PluginFormat::Au,
            oc_audio::PluginFormat::Lv2,
            oc_audio::PluginFormat::Vst2,
            oc_audio::PluginFormat::Internal,
        ] {
            assert!(!format_label(format).is_empty());
        }
    }
}

/// Select any path the panel names in the platform's file manager.
///
/// The plugin and sample rows show where a file lives; revealing it is the only
/// useful action a path can offer besides copying it.
#[tauri::command]
pub fn reveal_path(path: String) -> Result<(), String> {
    crate::diagnostics::reveal_in_file_manager(&path)
}

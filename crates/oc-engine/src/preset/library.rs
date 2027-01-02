//! On-disk user patch library.
//!
//! One JSON file per patch under `~/.opencompose/presets` (override with
//! `OCP_PRESET_LIBRARY_DIR`). Writes go through a temporary file in the same
//! directory and are published with a rename, so a crash leaves either the old
//! file or the new one. A file that does not parse is skipped with a warning;
//! one bad preset never hides the rest of the library.
//!
//! Favourite and last-used are browsing preferences, not project data. A user
//! library patch carries them in its own file; factory patches have no file, so
//! their preferences live under `factory:<name>` in `preferences.json` beside
//! the library directory. That store never becomes a second library.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use oc_dsl::ast::{Effect, ParamValue};
use serde::{Deserialize, Serialize};

use super::{PresetBackend, PresetTier, SoundPreset};

/// Extension every library entry uses.
pub const LIBRARY_FILE_EXTENSION: &str = "ocp-preset";

/// Preference store that sits beside the library directory.
pub const PREFERENCES_FILE_NAME: &str = "preferences.json";

/// Factory rows have no file of their own, so the store keys them explicitly.
pub const FACTORY_PREFERENCE_PREFIX: &str = "factory:";

/// Browsing preferences for one patch.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatchUsage {
    #[serde(default)]
    pub favorite: bool,
    /// Unix seconds; `None` until a load records it.
    #[serde(default)]
    pub last_used_at: Option<u64>,
}

/// Wall clock in Unix seconds, the unit the records store.
pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

/// Preference store for patches that are not user-library files.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PresetPreferences {
    #[serde(default = "preferences_version")]
    pub version: u32,
    #[serde(default)]
    pub patches: BTreeMap<String, PatchUsage>,
    #[serde(skip)]
    path: PathBuf,
}

impl Default for PresetPreferences {
    fn default() -> Self {
        Self::at(Self::default_path())
    }
}

impl PresetPreferences {
    /// `~/.opencompose/preferences.json`, or the path named by
    /// `OCP_PRESET_PREFERENCES`. It sits beside the library directory so a
    /// library override moves the preferences with it.
    pub fn default_path() -> PathBuf {
        if let Some(path) = std::env::var_os("OCP_PRESET_PREFERENCES")
            && !path.is_empty()
        {
            return PathBuf::from(path);
        }
        Self::path_beside(&PresetLibrary::default_dir())
    }

    /// Preferences file beside a library directory.
    pub fn path_beside(library_dir: &Path) -> PathBuf {
        library_dir
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(PREFERENCES_FILE_NAME)
    }

    /// A preference store at an explicit path.
    pub fn at(path: impl Into<PathBuf>) -> Self {
        Self {
            version: preferences_version(),
            patches: BTreeMap::new(),
            path: path.into(),
        }
    }

    /// Effective preference file path.
    pub fn path(&self) -> PathBuf {
        self.path_or_default()
    }

    /// Read the store. A missing or unreadable file is an empty store, never a
    /// failed command, so browsing still works with a damaged preference file.
    pub fn load(&self) -> Self {
        let path = self.path_or_default();
        let Ok(content) = std::fs::read_to_string(&path) else {
            return Self::at(path);
        };
        match serde_json::from_str::<Self>(&content) {
            Ok(mut stored) => {
                stored.path = path;
                stored
            }
            Err(error) => {
                log::warn!(
                    "Ignoring unreadable preference file {}: {error}",
                    path.display()
                );
                Self::at(path)
            }
        }
    }

    /// Write the preference store atomically.
    pub fn save(&self) -> Result<(), String> {
        let path = self.path_or_default();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("Failed to create preference dir: {error}"))?;
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|error| format!("Failed to encode preferences: {error}"))?;
        write_atomically(&path, &json)
    }

    /// Usage record for a factory preset.
    pub fn factory_usage(&self, name: &str) -> PatchUsage {
        self.patches
            .get(&factory_key(name))
            .copied()
            .unwrap_or_default()
    }

    /// Set the favorite flag for a factory preset.
    pub fn set_factory_favorite(&mut self, name: &str, favorite: bool) {
        self.patches.entry(factory_key(name)).or_default().favorite = favorite;
    }

    /// Record when a factory preset was last used.
    pub fn mark_factory_used(&mut self, name: &str, at: u64) {
        self.patches
            .entry(factory_key(name))
            .or_default()
            .last_used_at = Some(at);
    }

    fn path_or_default(&self) -> PathBuf {
        if self.path.as_os_str().is_empty() {
            Self::default_path()
        } else {
            self.path.clone()
        }
    }
}

fn preferences_version() -> u32 {
    1
}

fn factory_key(name: &str) -> String {
    format!("{FACTORY_PREFERENCE_PREFIX}{name}")
}

/// Whether a save created a file or replaced the matching one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveOutcome {
    Created,
    Replaced,
}

/// Published record with the file references the library reader would return.
pub(super) struct SavedPreset {
    pub(super) outcome: SaveOutcome,
    pub(super) preset: SoundPreset,
    usage: PatchUsage,
}

/// One scan of the library directory.
#[derive(Debug, Clone, Default)]
pub struct LibraryScan {
    pub presets: Vec<SoundPreset>,
    /// Browsing preferences keyed by preset name, parallel to `presets`.
    pub usage: BTreeMap<String, PatchUsage>,
    /// Reasons a file was skipped, in file-name order.
    pub warnings: Vec<String>,
    pub truncated: bool,
}

/// What a scan depends on: each candidate file's path, size and modification
/// time. Sorting keeps the comparison independent of directory order.
fn directory_fingerprint(dir: &Path) -> Vec<(PathBuf, u64, Option<std::time::SystemTime>)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut fingerprint: Vec<(PathBuf, u64, Option<std::time::SystemTime>)> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| extension.eq_ignore_ascii_case(LIBRARY_FILE_EXTENSION))
        })
        .map(|path| {
            let metadata = std::fs::metadata(&path).ok();
            let length = metadata.as_ref().map(|meta| meta.len()).unwrap_or(0);
            let modified = metadata.and_then(|meta| meta.modified().ok());
            (path, length, modified)
        })
        .collect();
    fingerprint.sort();
    fingerprint
}

type ScanCache = Option<(
    PathBuf,
    Vec<(PathBuf, u64, Option<std::time::SystemTime>)>,
    LibraryScan,
)>;

fn scan_cache() -> &'static std::sync::Mutex<ScanCache> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<ScanCache>> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(None))
}

fn cached_scan(
    dir: &Path,
    fingerprint: &[(PathBuf, u64, Option<std::time::SystemTime>)],
) -> Option<LibraryScan> {
    let cache = scan_cache()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let (cached_dir, cached_fingerprint, scan) = cache.as_ref()?;
    (cached_dir == dir && cached_fingerprint == fingerprint).then(|| scan.clone())
}

fn remember_scan(
    dir: &Path,
    fingerprint: Vec<(PathBuf, u64, Option<std::time::SystemTime>)>,
    scan: &LibraryScan,
) {
    let mut cache = scan_cache()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    *cache = Some((dir.to_path_buf(), fingerprint, scan.clone()));
}

/// Directory-backed patch library.
#[derive(Debug, Clone)]
pub struct PresetLibrary {
    dir: PathBuf,
}

impl Default for PresetLibrary {
    fn default() -> Self {
        Self::at(Self::default_dir())
    }
}

impl PresetLibrary {
    /// User library directory: `~/.opencompose/presets`, or the path named by
    /// `OCP_PRESET_LIBRARY_DIR` when that is set.
    ///
    /// A test build never resolves the operator's home: without the override it
    /// answers a process-keyed directory under the system temp directory.
    pub fn default_dir() -> PathBuf {
        if let Some(dir) = std::env::var_os("OCP_PRESET_LIBRARY_DIR")
            && !dir.is_empty()
        {
            return PathBuf::from(dir);
        }
        oc_audio::private_fs::config_dir().join("presets")
    }

    /// A library rooted at an explicit directory.
    pub fn at(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// Library directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Read every entry. Corrupt files and duplicate names are reported as
    /// warnings and skipped instead of failing the whole scan.
    ///
    /// An unchanged directory answers the previous scan: the panel lists the
    /// library on every open, and re-parsing every file for a listing that has
    /// not moved is what made a large or network-mounted library stall.
    pub fn scan(&self) -> LibraryScan {
        let fingerprint = directory_fingerprint(&self.dir);
        if let Some(cached) = cached_scan(&self.dir, &fingerprint) {
            return cached;
        }
        let scan = self.scan_uncached(None);
        remember_scan(&self.dir, fingerprint, &scan);
        scan
    }

    /// Bounded scan for read-only discovery. Skip symlinks and large records.
    pub fn scan_for_catalog(&self) -> LibraryScan {
        if !std::fs::symlink_metadata(&self.dir).is_ok_and(|metadata| metadata.is_dir()) {
            return LibraryScan::default();
        }
        self.scan_uncached(Some(256))
    }

    fn scan_uncached(&self, entry_limit: Option<usize>) -> LibraryScan {
        let mut scan = LibraryScan::default();
        let Ok(mut entries) = std::fs::read_dir(&self.dir) else {
            return scan;
        };
        let mut paths: Vec<PathBuf> = (&mut entries)
            .take(entry_limit.unwrap_or(usize::MAX))
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.extension()
                    .and_then(|extension| extension.to_str())
                    .is_some_and(|extension| extension.eq_ignore_ascii_case(LIBRARY_FILE_EXTENSION))
            })
            .collect();
        scan.truncated = entries.next().is_some();
        paths.sort();

        let mut names: Vec<String> = Vec::new();
        for path in paths {
            let content = if entry_limit.is_some() {
                oc_audio::bounded_file::BoundedRegularFile::try_open_no_follow(&path, 128 * 1024)
                    .map_err(|_| "Cannot open a bounded preset record".to_owned())
                    .and_then(|file| file.read())
                    .and_then(|bytes| String::from_utf8(bytes).map_err(|error| error.to_string()))
            } else {
                std::fs::read_to_string(&path).map_err(|error| error.to_string())
            };
            let content = match content {
                Ok(content) => content,
                Err(error) => {
                    scan.warnings
                        .push(format!("Skipped {}: {error}", path.display()));
                    continue;
                }
            };
            let stored = match serde_json::from_str::<StoredPreset>(&content) {
                Ok(stored) => stored,
                Err(error) => {
                    log::warn!(
                        "Skipping unreadable preset file {}: {error}",
                        path.display()
                    );
                    scan.warnings
                        .push(format!("Skipped {}: {error}", path.display()));
                    continue;
                }
            };
            let mut preset = stored.preset;
            if preset.name.trim().is_empty() {
                scan.warnings
                    .push(format!("Skipped {}: empty preset name", path.display()));
                continue;
            }
            if names.iter().any(|name| name == &preset.name) {
                log::warn!(
                    "Skipping duplicate library preset '{}' in {}",
                    preset.name,
                    path.display()
                );
                scan.warnings.push(format!(
                    "Skipped {}: duplicate preset '{}'",
                    path.display(),
                    preset.name
                ));
                continue;
            }
            if let Some(state) = stored.library_state {
                let Some(path) = self.collected_state(&state) else {
                    scan.warnings.push(format!(
                        "Skipped {}: invalid or missing collected patch state",
                        path.display()
                    ));
                    continue;
                };
                preset
                    .params
                    .push(("open_synth_state_file".into(), ParamValue::String(path)));
            }
            names.push(preset.name.clone());
            if oc_synth::synth::has_relative_project_patch_assets(&preset.params) {
                scan.warnings.push(format!(
                    "Library patch '{}' uses a project-relative asset. Save it again from its source project to collect its assets.",
                    preset.name
                ));
            }
            preset.tier = PresetTier::UserLibrary;
            preset.id = library_id(&preset.name);
            scan.usage.insert(
                preset.name.clone(),
                PatchUsage {
                    favorite: stored.favorite,
                    last_used_at: stored.last_used_at,
                },
            );
            scan.presets.push(preset);
        }
        scan.presets
            .sort_by_key(|preset| preset.name.to_lowercase());
        scan
    }

    fn collected_state(&self, name: &str) -> Option<String> {
        let digest = name.strip_suffix(".json")?;
        if digest.len() != 32 || !digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        let root = self.dir.join("assets");
        if !std::fs::symlink_metadata(&root).ok()?.is_dir() {
            return None;
        }
        let path = std::path::absolute(root.join(name)).ok()?;
        std::fs::symlink_metadata(&path)
            .ok()?
            .is_file()
            .then_some(())?;
        Some(path.to_str()?.to_owned())
    }

    /// Write one preset. Saving the same name again replaces its file; a
    /// different name that sanitises to the same file name gets a stable hash
    /// suffix instead of overwriting the other patch. An overwrite keeps the
    /// favourite flag and last-used stamp the user already set.
    pub fn save(&self, preset: &SoundPreset) -> Result<SaveOutcome, String> {
        self.save_with_snapshot(preset).map(|saved| saved.outcome)
    }

    pub(super) fn save_with_snapshot(&self, preset: &SoundPreset) -> Result<SavedPreset, String> {
        let _lock = self.write_lock()?;
        self.save_project_patch_unlocked(preset, None)
    }

    /// Save a project-local patch, optionally overwriting.
    pub fn save_project_patch(
        &self,
        preset: &SoundPreset,
        project_dir: Option<&Path>,
        overwrite: bool,
    ) -> Result<SaveOutcome, String> {
        let _lock = self.write_lock()?;
        if !overwrite && self.find_file(preset.name.trim()).is_some() {
            return Err(format!(
                "A library patch named '{}' already exists",
                preset.name
            ));
        }
        self.save_project_patch_unlocked(preset, project_dir)
            .map(|saved| saved.outcome)
    }

    /// Import a shared patch without replacing the recipient's library entries.
    pub fn import_project_patch(&self, mut preset: SoundPreset) -> Result<LibraryEntry, String> {
        let _lock = self.write_lock()?;
        let base = preset.name.trim().to_owned();
        if base.is_empty() {
            return Err("Preset name cannot be empty".into());
        }
        preset.name = base.clone();
        for index in 2.. {
            if self.find_file(&preset.name).is_none() {
                break;
            }
            preset.name = format!("{base} ({index})");
        }
        let saved = self.save_project_patch_unlocked(&preset, None)?;
        let mut entry = LibraryEntry::from(&saved.preset);
        entry.favorite = saved.usage.favorite;
        entry.last_used_at = saved.usage.last_used_at;
        Ok(entry)
    }

    fn save_project_patch_unlocked(
        &self,
        preset: &SoundPreset,
        project_dir: Option<&Path>,
    ) -> Result<SavedPreset, String> {
        if preset.name.trim().is_empty() {
            return Err("Preset name cannot be empty".into());
        }
        let mut snapshot = preset.clone();
        let mut assets = super::library_assets::Assets::new(&self.dir);
        let library_state = if matches!(&snapshot.backend, PresetBackend::BuiltinPlugin { plugin_id } if plugin_id == oc_synth::synth::PLUGIN_ID)
        {
            super::portability::materialize_inserts(&mut snapshot)?;
            Some(assets.snapshot(&mut snapshot, project_dir)?)
        } else {
            None
        };
        let saved = self.save_unlocked(snapshot, library_state)?;
        assets.retain();
        Ok(saved)
    }

    fn write_lock(&self) -> Result<std::fs::File, String> {
        std::fs::create_dir_all(&self.dir)
            .map_err(|error| format!("Failed to create library dir: {error}"))?;
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.dir.join(".write.lock"))
            .map_err(|error| format!("Failed to open preset library lock: {error}"))?;
        fs4::FileExt::lock(&file)
            .map_err(|error| format!("Failed to lock preset library: {error}"))?;
        Ok(file)
    }

    fn save_unlocked(
        &self,
        mut preset: SoundPreset,
        library_state: Option<String>,
    ) -> Result<SavedPreset, String> {
        let name = preset.name.trim();
        let mut path = self.file_for(name);
        let mut outcome = SaveOutcome::Created;
        if path.exists() {
            if same_preset_file(&path, name) {
                outcome = SaveOutcome::Replaced;
            } else {
                path = self.collision_file_for(name);
                if path.exists() && same_preset_file(&path, name) {
                    outcome = SaveOutcome::Replaced;
                }
            }
        }
        let usage = if same_preset_file(&path, name) {
            read_stored(&path)
                .map(|stored| PatchUsage {
                    favorite: stored.favorite,
                    last_used_at: stored.last_used_at,
                })
                .unwrap_or_default()
        } else {
            PatchUsage::default()
        };

        let state_path = library_state
            .as_deref()
            .map(|state| {
                self.collected_state(state)
                    .ok_or("Missing collected patch state")
            })
            .transpose()?;
        preset.id = library_id(name);
        preset.name = name.to_string();
        preset.tier = PresetTier::UserLibrary;
        let mut record = StoredPreset {
            preset,
            library_state,
            favorite: usage.favorite,
            last_used_at: usage.last_used_at,
        };
        let json = serde_json::to_string_pretty(&record)
            .map_err(|error| format!("Failed to encode preset: {error}"))?;
        write_atomically(&path, &json)?;
        log::info!(
            "Saved preset '{}' to library: {}",
            record.preset.name,
            path.display()
        );
        if let Some(path) = state_path {
            record
                .preset
                .params
                .push(("open_synth_state_file".into(), ParamValue::String(path)));
        }
        Ok(SavedPreset {
            outcome,
            preset: record.preset,
            usage,
        })
    }

    /// Set the favourite flag on the file holding `name`. Returns whether the
    /// library has that patch.
    pub fn set_favorite(&self, name: &str, favorite: bool) -> Result<bool, String> {
        self.update_usage(name, |usage| usage.favorite = favorite)
    }

    /// Record that `name` was loaded at `at` (Unix seconds). Returns whether
    /// the library has that patch.
    pub fn mark_used(&self, name: &str, at: u64) -> Result<bool, String> {
        self.update_usage(name, |usage| usage.last_used_at = Some(at))
    }

    fn update_usage(
        &self,
        name: &str,
        update: impl FnOnce(&mut PatchUsage),
    ) -> Result<bool, String> {
        if !self.dir.is_dir() {
            return Ok(false);
        }
        let _lock = self.write_lock()?;
        let Some(path) = self.find_file(name) else {
            return Ok(false);
        };
        let mut record =
            read_stored(&path).ok_or_else(|| format!("Failed to read {}", path.display()))?;
        let mut usage = PatchUsage {
            favorite: record.favorite,
            last_used_at: record.last_used_at,
        };
        update(&mut usage);
        record.favorite = usage.favorite;
        record.last_used_at = usage.last_used_at;
        let json = serde_json::to_string_pretty(&record)
            .map_err(|error| format!("Failed to encode preset: {error}"))?;
        write_atomically(&path, &json)?;
        Ok(true)
    }

    fn find_file(&self, name: &str) -> Option<PathBuf> {
        let entries = std::fs::read_dir(&self.dir).ok()?;
        let mut paths: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.extension()
                    .and_then(|extension| extension.to_str())
                    .is_some_and(|extension| extension.eq_ignore_ascii_case(LIBRARY_FILE_EXTENSION))
            })
            .collect();
        paths.sort();
        paths.into_iter().find(|path| same_preset_file(path, name))
    }

    /// Remove every file that holds `name`. Returns whether anything matched.
    pub fn remove(&self, name: &str) -> Result<bool, String> {
        if !self.dir.is_dir() {
            return Ok(false);
        }
        let _lock = self.write_lock()?;
        let entries = std::fs::read_dir(&self.dir).map_err(|error| error.to_string())?;
        let mut removed = false;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|extension| extension.to_str())
                != Some(LIBRARY_FILE_EXTENSION)
            {
                continue;
            }
            if same_preset_file(&path, name) {
                std::fs::remove_file(&path)
                    .map_err(|error| format!("Failed to remove {}: {error}", path.display()))?;
                removed = true;
            }
        }
        Ok(removed)
    }

    /// File used for a first save of `name`.
    pub fn file_for(&self, name: &str) -> PathBuf {
        self.dir.join(format!(
            "{}.{LIBRARY_FILE_EXTENSION}",
            sanitize_filename(name)
        ))
    }

    fn collision_file_for(&self, name: &str) -> PathBuf {
        self.dir.join(format!(
            "{}-{:08x}.{LIBRARY_FILE_EXTENSION}",
            sanitize_filename(name),
            name_hash(name)
        ))
    }
}

/// A preset loaded from the library, as sent to the GUI.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LibraryEntry {
    pub name: String,
    pub category: String,
    pub tags: Vec<String>,
    pub patch: Option<String>,
    pub params: Vec<(String, ParamValue)>,
    pub effects: Vec<Effect>,
    /// Browsing preferences, not project data.
    pub favorite: bool,
    pub last_used_at: Option<u64>,
}

impl From<&SoundPreset> for LibraryEntry {
    fn from(preset: &SoundPreset) -> Self {
        Self {
            name: preset.name.clone(),
            category: preset.category.label().to_string(),
            tags: preset.tags.clone(),
            patch: preset.patch.clone(),
            params: preset.params.clone(),
            effects: preset.effects.clone(),
            favorite: false,
            last_used_at: None,
        }
    }
}

impl LibraryEntry {
    /// Build an entry with the preferences the scan read from the same file.
    pub fn from_scan(preset: &SoundPreset, scan: &LibraryScan) -> Self {
        let mut entry = Self::from(preset);
        if let Some(usage) = scan.usage.get(&preset.name) {
            entry.favorite = usage.favorite;
            entry.last_used_at = usage.last_used_at;
        }
        entry
    }
}

/// Browser order: favourites first by name, then most recently used, then the
/// order the entries arrived in. `sort_by` is stable, so ties keep that order.
pub fn sort_for_browser(entries: &mut [LibraryEntry]) {
    entries.sort_by(|left, right| match (left.favorite, right.favorite) {
        (true, true) => left.name.to_lowercase().cmp(&right.name.to_lowercase()),
        (true, false) => Ordering::Less,
        (false, true) => Ordering::Greater,
        (false, false) => right.last_used_at.cmp(&left.last_used_at),
    });
}

/// On-disk record: the preset plus the two preference fields. Both are
/// optional so files written before the fields existed still load.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredPreset {
    #[serde(flatten)]
    preset: SoundPreset,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    library_state: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    favorite: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_used_at: Option<u64>,
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn read_stored(path: &Path) -> Option<StoredPreset> {
    let content = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&content).ok()
}

fn library_id(name: &str) -> String {
    format!("library:{name}")
}

fn same_preset_file(path: &Path, name: &str) -> bool {
    let Ok(content) = std::fs::read_to_string(path) else {
        return false;
    };
    serde_json::from_str::<SoundPreset>(&content)
        .map(|preset| preset.name == name)
        .unwrap_or(false)
}

fn write_atomically(path: &Path, contents: &str) -> Result<(), String> {
    let Some(parent) = path.parent() else {
        return Err("Preset path has no parent directory".into());
    };
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("preset");
    let temporary = parent.join(format!(".{file_name}.{}.tmp", std::process::id()));
    if let Err(error) = std::fs::write(&temporary, contents) {
        let _ = std::fs::remove_file(&temporary);
        return Err(format!("Failed to write preset: {error}"));
    }
    if let Err(error) = std::fs::rename(&temporary, path) {
        let _ = std::fs::remove_file(&temporary);
        return Err(format!("Failed to publish preset: {error}"));
    }
    Ok(())
}

/// Keep names readable as file names; everything else becomes `_`.
pub fn sanitize_filename(name: &str) -> String {
    let slug: String = name
        .chars()
        .map(|character| {
            if character.is_alphanumeric()
                || character == '-'
                || character == '_'
                || character == ' '
            {
                character
            } else {
                '_'
            }
        })
        .collect();
    let slug = slug.trim();
    if slug.is_empty() {
        "patch".into()
    } else {
        slug.to_string()
    }
}

/// FNV-1a, truncated: only used to separate names that share a file slug.
fn name_hash(name: &str) -> u32 {
    let mut hash: u32 = 0x811c_9dc5;
    for byte in name.as_bytes() {
        hash ^= u32::from(*byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preset::{PresetBackend, PresetCategory};

    #[test]
    fn a_test_build_keeps_the_default_store_out_of_the_operator_home() {
        if std::env::var_os("OCP_PRESET_LIBRARY_DIR").is_some() {
            return;
        }
        let dir = PresetLibrary::default_dir();
        assert!(
            dir.starts_with(std::env::temp_dir()),
            "the test build resolved the operator's library: {}",
            dir.display()
        );
        let preferences = PresetPreferences::default_path();
        assert!(
            preferences.starts_with(std::env::temp_dir()),
            "the test build resolved the operator's preferences: {}",
            preferences.display()
        );
        assert_eq!(preferences, PresetPreferences::path_beside(&dir));
    }

    struct TempLibrary {
        dir: PathBuf,
        library: PresetLibrary,
    }

    impl TempLibrary {
        fn new(label: &str) -> Self {
            let dir = unique_dir(label);
            let library = PresetLibrary::at(dir.clone());
            Self { dir, library }
        }
    }

    impl Drop for TempLibrary {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// A directory that is not the library itself, for stores that sit beside
    /// it (the factory preferences).
    struct TempRoot {
        path: PathBuf,
    }

    impl TempRoot {
        fn new(label: &str) -> Self {
            let path = unique_dir(label);
            std::fs::create_dir_all(&path).unwrap();
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    fn unique_dir(label: &str) -> PathBuf {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let unique = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "ocp-preset-library-{label}-{}-{stamp}-{unique}",
            std::process::id()
        ))
    }

    fn synth_preset(name: &str) -> SoundPreset {
        SoundPreset {
            id: String::new(),
            name: name.to_string(),
            category: PresetCategory::Synth,
            tags: vec!["user".into()],
            backend: PresetBackend::BuiltinPlugin {
                plugin_id: "builtin.open_synth".into(),
            },
            tier: PresetTier::Builtin,
            patch: Some("Glass Pad".into()),
            params: vec![
                ("osc.a.level".into(), ParamValue::Number(0.5)),
                ("filter.cutoff".into(), ParamValue::Number(4200.0)),
            ],
            effects: vec![],
        }
    }

    #[test]
    fn sparse_capture_resolves_defaults_and_keeps_typed_parameters() {
        use oc_synth::synth::{SynthPatch, document::PatchDocument, load_project_patch};

        let temp = TempLibrary::new("round-trip");
        let library = temp.library.clone();
        let mut original = synth_preset("Dust Pad");
        original.params.extend([
            ("filter.model".into(), ParamValue::Number(11.0)),
            ("amp.attack".into(), ParamValue::Time(0.025)),
            ("osc.a.detune".into(), ParamValue::Cents(42.0)),
            ("output.loudness_trim_db".into(), ParamValue::Db(-6.0)),
            (
                "lfo.shape.x".into(),
                ParamValue::Array(vec![1.0, 0.25, 0.0]),
            ),
            ("fx.2.type".into(), ParamValue::String("drive".into())),
            ("fx.2.drive".into(), ParamValue::Number(0.65)),
            ("fx.4.type".into(), ParamValue::String("delay".into())),
            ("fx.4.enabled".into(), ParamValue::Bool(false)),
            ("fx.4.time".into(), ParamValue::Time(0.125)),
            ("fxmod.1.source".into(), ParamValue::Number(1.0)),
            ("fxmod.1.fx_index".into(), ParamValue::Number(1.0)),
            ("fxmod.1.amount".into(), ParamValue::Number(0.2)),
        ]);
        let expected = load_project_patch(&original.params, None).unwrap();
        assert_eq!(expected.fx.len(), 2);
        assert_eq!(library.save(&original).unwrap(), SaveOutcome::Created);

        let scan = library.scan();
        assert!(scan.warnings.is_empty(), "{:?}", scan.warnings);
        assert_eq!(scan.presets.len(), 1);
        let preset = &scan.presets[0];
        assert_eq!(preset.name, "Dust Pad");
        assert_eq!(preset.tier, PresetTier::UserLibrary);
        assert_eq!(preset.id, "library:Dust Pad");
        assert_eq!(preset.patch.as_deref(), Some("Glass Pad"));
        for pair in original
            .params
            .iter()
            .filter(|(key, _)| !key.starts_with("fx."))
        {
            assert!(
                preset.params.contains(pair),
                "missing typed override {pair:?}"
            );
        }
        assert!(
            preset
                .params
                .contains(&("fx.2.time".into(), ParamValue::Time(0.125)))
        );
        let state = preset
            .params
            .iter()
            .find_map(|(key, value)| match (key.as_str(), value) {
                ("open_synth_state_file", ParamValue::String(path)) => Some(path),
                _ => None,
            })
            .expect("even a sparse preset has a frozen base document");
        let document = PatchDocument::from_json(&std::fs::read(state).unwrap()).unwrap();
        assert_eq!(document.version, PatchDocument::PORTABLE_VERSION);
        assert!(document.sample_paths().next().is_none());
        // The arrays apply to the frozen source order exactly once.
        assert_eq!(document.patch.lfo_shape, SynthPatch::default().lfo_shape);
        let actual = load_project_patch(&preset.params, None).unwrap();
        assert_eq!(actual.loudness_gain, expected.loudness_gain);
        assert_eq!(
            serde_json::to_value(&actual).unwrap(),
            serde_json::to_value(&expected).unwrap()
        );

        let moved_root = tempfile::tempdir().unwrap();
        let moved_dir = moved_root.path().join("presets");
        std::fs::rename(library.dir(), &moved_dir).unwrap();
        let moved = PresetLibrary::at(moved_dir).scan().presets.pop().unwrap();
        let copy = TempLibrary::new("copied-sparse");
        let imported = copy.library.import_project_patch(moved).unwrap();
        drop(moved_root);
        let copied = load_project_patch(&imported.params, None).unwrap();
        assert_eq!(copied.loudness_gain, expected.loudness_gain);
        assert_eq!(
            serde_json::to_value(&copied).unwrap(),
            serde_json::to_value(&expected).unwrap()
        );
    }

    #[test]
    fn invalid_controls_cannot_replace_or_import_a_library_patch() {
        let temp = TempLibrary::new("bad-voice");
        let library = &temp.library;
        let original = synth_preset("Kept");
        library.save(&original).unwrap();
        let file = library.file_for("Kept");
        let contents = std::fs::read(&file).unwrap();
        let asset_count = || {
            std::fs::read_dir(library.dir().join("assets"))
                .unwrap()
                .count()
        };
        let before = asset_count();
        for (bad_key, bad_value) in [
            ("filter.model", ParamValue::Number(100.0)),
            ("amp.attack", ParamValue::Frequency(0.25)),
            ("lfo.shape.y", ParamValue::Array(vec![2.0])),
            ("fx.3.time", ParamValue::Time(0.125)),
        ] {
            let mut bad = original.clone();
            bad.params.push((bad_key.into(), bad_value));
            assert!(
                library.save_project_patch(&bad, None, true).is_err(),
                "{bad_key}"
            );
            assert!(library.import_project_patch(bad).is_err(), "{bad_key}");
            assert_eq!(std::fs::read(&file).unwrap(), contents);
            assert_eq!(asset_count(), before);
            assert_eq!(library.scan().presets.len(), 1);
        }
    }

    #[test]
    fn an_unchanged_library_answers_the_previous_scan() {
        let temp = TempLibrary::new("scan-cache");
        let library = temp.library.clone();
        library.save(&synth_preset("Dust Pad")).unwrap();

        let first = library.scan();
        assert_eq!(first.presets.len(), 1);
        // A second scan of an untouched directory reuses the parse.
        let second = library.scan();
        assert_eq!(second.presets.len(), 1);

        // A new file changes the fingerprint, so the next scan reads it.
        library.save(&synth_preset("Glass Pad")).unwrap();
        let third = library.scan();
        assert_eq!(third.presets.len(), 2);
        assert!(
            third
                .presets
                .iter()
                .any(|preset| preset.name == "Glass Pad")
        );

        // A rewritten file is read again even when its name did not change.
        let path = library.find_file("Glass Pad").expect("the saved file");
        let mut stored = std::fs::read_to_string(&path).unwrap();
        stored = stored.replace("Glass Pad", "Glass Pad 2");
        std::fs::write(&path, stored).unwrap();
        let fourth = library.scan();
        assert!(
            fourth
                .presets
                .iter()
                .any(|preset| preset.name == "Glass Pad 2")
        );
    }

    #[test]
    fn packaged_samples_are_deduplicated_and_failed_overwrites_roll_back() {
        use oc_synth::sampler::{SampleRegion, SamplerPatch};
        use oc_synth::synth::{SynthPatch, document::PatchDocument};

        let temp = TempLibrary::new("collect");
        let root = tempfile::tempdir().unwrap();
        let sample = root.path().join("source.wav");
        let bytes = crate::wav::mono_wav_bytes(&[0.2; 64], 48_000).unwrap();
        std::fs::write(&sample, &bytes).unwrap();
        let source_doc = root.path().join("state.json");
        let mut document = PatchDocument {
            version: PatchDocument::PORTABLE_VERSION,
            name: "Original".into(),
            author: "Fixture".into(),
            category: "Synth".into(),
            use_policy: "Fixture".into(),
            patch: SynthPatch {
                sampler: Some(SamplerPatch {
                    regions: vec![
                        serde_json::from_value::<SampleRegion>(
                            serde_json::json!({"sample":"source.wav"}),
                        )
                        .unwrap(),
                    ],
                    ..Default::default()
                }),
                ..Default::default()
            },
        };
        let write =
            |doc: &PatchDocument| std::fs::write(&source_doc, doc.to_json().unwrap()).unwrap();
        write(&document);
        let mut preset = synth_preset("Packaged");
        preset.params.push((
            "open_synth_state_file".into(),
            ParamValue::String("state.json".into()),
        ));
        let library = &temp.library;
        library
            .save_project_patch(&preset, Some(root.path()), false)
            .unwrap();
        let asset_dir = library.dir().join("assets");
        let assets = || std::fs::read_dir(&asset_dir).unwrap().count();
        assert_eq!(assets(), 2);
        library
            .save_project_patch(&preset, Some(root.path()), true)
            .unwrap();
        assert_eq!(assets(), 2);

        std::fs::write(
            &sample,
            crate::wav::mono_wav_bytes(&[0.4; 64], 48_000).unwrap(),
        )
        .unwrap();
        let mut invalid_metadata = preset.clone();
        invalid_metadata.name = "x".repeat(1025);
        let error = library
            .save_project_patch(&invalid_metadata, Some(root.path()), false)
            .unwrap_err();
        assert!(error.contains("invalid preset metadata"), "{error}");
        assert_eq!(
            assets(),
            2,
            "a failed document rolls back its copied sample"
        );
        document
            .patch
            .sampler
            .as_mut()
            .unwrap()
            .regions
            .push(serde_json::from_value(serde_json::json!({"sample":"missing.wav"})).unwrap());
        write(&document);
        assert!(
            library
                .save_project_patch(&preset, Some(root.path()), true)
                .is_err()
        );
        assert_eq!(assets(), 2);
        drop(root);
        library.set_favorite("Packaged", true).unwrap();
        let relocated = tempfile::tempdir().unwrap();
        let relocated_dir = relocated.path().join("presets");
        std::fs::rename(library.dir(), &relocated_dir).unwrap();
        let moved = PresetLibrary::at(&relocated_dir).scan();
        assert!(moved.warnings.is_empty(), "{:?}", moved.warnings);
        assert!(moved.usage["Packaged"].favorite);
        let saved = moved.presets.into_iter().next().unwrap();
        let loaded = oc_synth::synth::load_project_patch(&saved.params, None).unwrap();
        let collected = &loaded.sampler.unwrap().regions[0].sample;
        assert_eq!(
            collected.parent(),
            Some(relocated_dir.join("assets").as_path())
        );
        assert_eq!(std::fs::read(collected).unwrap(), bytes);
    }

    #[test]
    fn saving_the_same_name_replaces_its_file() {
        let temp = TempLibrary::new("replace");
        let library = temp.library.clone();
        library.save(&synth_preset("Dust Pad")).unwrap();
        let mut changed = synth_preset("Dust Pad");
        changed.params = vec![("output.gain".into(), ParamValue::Number(0.9))];
        assert_eq!(library.save(&changed).unwrap(), SaveOutcome::Replaced);
        let scan = library.scan();
        assert_eq!(scan.presets.len(), 1);
        assert!(scan.presets[0].params.starts_with(&changed.params));
    }

    #[test]
    fn names_that_share_a_slug_do_not_overwrite_each_other() {
        let temp = TempLibrary::new("slug");
        let library = temp.library.clone();
        library.save(&synth_preset("A/B")).unwrap();
        library.save(&synth_preset("A_B")).unwrap();
        let mut names: Vec<String> = library
            .scan()
            .presets
            .into_iter()
            .map(|preset| preset.name)
            .collect();
        names.sort();
        assert_eq!(names, vec!["A/B".to_string(), "A_B".to_string()]);
    }

    #[test]
    fn a_corrupt_file_is_skipped_with_a_warning() {
        let temp = TempLibrary::new("corrupt");
        let library = temp.library.clone();
        library.save(&synth_preset("Good")).unwrap();
        std::fs::write(temp.dir.join("broken.ocp-preset"), "{ not json").unwrap();
        let scan = library.scan();
        assert_eq!(scan.presets.len(), 1);
        assert_eq!(scan.presets[0].name, "Good");
        assert_eq!(scan.warnings.len(), 1);
        assert!(scan.warnings[0].contains("broken.ocp-preset"));
    }

    #[test]
    fn duplicate_names_on_disk_keep_the_first_file_only() {
        let temp = TempLibrary::new("duplicate");
        let library = temp.library.clone();
        library.save(&synth_preset("Twice")).unwrap();
        let second = temp.dir.join("twice-copy.ocp-preset");
        std::fs::write(
            &second,
            serde_json::to_string(&synth_preset("Twice")).unwrap(),
        )
        .unwrap();
        let scan = library.scan();
        assert_eq!(scan.presets.len(), 1);
        assert_eq!(scan.warnings.len(), 1);
        assert!(scan.warnings[0].contains("duplicate"));
    }

    #[test]
    fn remove_takes_the_entry_out_of_the_scan() {
        let temp = TempLibrary::new("remove");
        let library = temp.library.clone();
        library.save(&synth_preset("Gone")).unwrap();
        assert!(library.remove("Gone").unwrap());
        assert!(!library.remove("Gone").unwrap());
        assert!(library.scan().presets.is_empty());
    }

    /// Names in the order the browser shows them.
    fn ordered_names(library: &PresetLibrary) -> Vec<String> {
        let scan = library.scan();
        let mut entries: Vec<LibraryEntry> = scan
            .presets
            .iter()
            .map(|preset| LibraryEntry::from_scan(preset, &scan))
            .collect();
        sort_for_browser(&mut entries);
        entries.into_iter().map(|entry| entry.name).collect()
    }

    #[test]
    fn favourites_and_recent_order_survive_a_reread() {
        let temp = TempLibrary::new("usage-order");
        let library = temp.library.clone();
        for name in ["Zeta", "Alpha", "Beta", "Gamma"] {
            library.save(&synth_preset(name)).unwrap();
        }
        assert_eq!(ordered_names(&library), ["Alpha", "Beta", "Gamma", "Zeta"]);

        assert!(library.set_favorite("Zeta", true).unwrap());
        assert_eq!(ordered_names(&library), ["Zeta", "Alpha", "Beta", "Gamma"]);

        assert!(library.mark_used("Gamma", 100).unwrap());
        assert_eq!(ordered_names(&library), ["Zeta", "Gamma", "Alpha", "Beta"]);
        assert!(library.mark_used("Beta", 200).unwrap());
        assert_eq!(ordered_names(&library), ["Zeta", "Beta", "Gamma", "Alpha"]);

        // A fresh handle sees what the files hold, not what this process cached.
        let reread = PresetLibrary::at(temp.dir.clone());
        let scan = reread.scan();
        assert_eq!(
            scan.usage.get("Zeta"),
            Some(&PatchUsage {
                favorite: true,
                last_used_at: None,
            })
        );
        assert_eq!(
            scan.usage.get("Beta"),
            Some(&PatchUsage {
                favorite: false,
                last_used_at: Some(200),
            })
        );
        assert_eq!(scan.usage.get("Alpha"), Some(&PatchUsage::default()));
        assert_eq!(ordered_names(&reread), ["Zeta", "Beta", "Gamma", "Alpha"]);
    }

    #[test]
    fn a_file_without_the_preference_fields_still_loads() {
        let temp = TempLibrary::new("legacy");
        let legacy = serde_json::to_string(&synth_preset("Old Patch")).unwrap();
        std::fs::create_dir_all(&temp.dir).unwrap();
        std::fs::write(temp.dir.join("old.ocp-preset"), legacy).unwrap();
        let scan = temp.library.scan();
        assert!(scan.warnings.is_empty(), "{:?}", scan.warnings);
        assert_eq!(scan.presets.len(), 1);
        assert_eq!(scan.presets[0].name, "Old Patch");
        assert_eq!(scan.usage.get("Old Patch"), Some(&PatchUsage::default()));
        let entry = LibraryEntry::from_scan(&scan.presets[0], &scan);
        assert!(!entry.favorite);
        assert_eq!(entry.last_used_at, None);
    }

    #[test]
    fn saving_over_a_favourite_keeps_the_preferences() {
        let temp = TempLibrary::new("save-keeps-usage");
        let library = temp.library.clone();
        library.save(&synth_preset("Kept")).unwrap();
        library.set_favorite("Kept", true).unwrap();
        library.mark_used("Kept", 12).unwrap();

        let mut changed = synth_preset("Kept");
        changed.params = vec![("output.gain".into(), ParamValue::Number(0.9))];
        assert_eq!(library.save(&changed).unwrap(), SaveOutcome::Replaced);

        let scan = library.scan();
        assert!(scan.presets[0].params.starts_with(&changed.params));
        assert_eq!(
            scan.usage.get("Kept"),
            Some(&PatchUsage {
                favorite: true,
                last_used_at: Some(12),
            })
        );
    }

    #[test]
    fn unknown_preset_names_are_not_recorded() {
        let temp = TempLibrary::new("missing");
        let library = temp.library.clone();
        assert!(!library.set_favorite("Nope", true).unwrap());
        assert!(!library.mark_used("Nope", 1).unwrap());
        assert!(library.scan().presets.is_empty());
    }

    #[test]
    fn factory_preferences_round_trip_beside_the_library() {
        let root = TempRoot::new("factory-preferences");
        let presets = root.path().join("presets");
        let path = PresetPreferences::path_beside(&presets);
        assert_eq!(path, root.path().join(PREFERENCES_FILE_NAME));

        let mut preferences = PresetPreferences::at(path.clone());
        assert_eq!(
            preferences.factory_usage("Glass Pad"),
            PatchUsage::default()
        );
        preferences.set_factory_favorite("Glass Pad", true);
        preferences.mark_factory_used("Glass Pad", 77);
        preferences.mark_factory_used("Init", 5);
        preferences.save().unwrap();

        let loaded = PresetPreferences::at(path.clone()).load();
        assert_eq!(
            loaded.factory_usage("Glass Pad"),
            PatchUsage {
                favorite: true,
                last_used_at: Some(77),
            }
        );
        assert_eq!(loaded.factory_usage("Init").last_used_at, Some(5));
        // The rename publishes the file, so no temporary sibling is left behind.
        let leftovers = std::fs::read_dir(root.path())
            .unwrap()
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
            .count();
        assert_eq!(leftovers, 0);
    }

    #[test]
    fn a_damaged_preference_file_reads_as_empty() {
        let root = TempRoot::new("bad-preferences");
        let path = root.path().join(PREFERENCES_FILE_NAME);
        std::fs::write(&path, "{ not json").unwrap();
        let loaded = PresetPreferences::at(path).load();
        assert!(loaded.patches.is_empty());
    }

    #[test]
    fn library_save_preserves_custom_conv_ir_across_rack_compaction() {
        let temp = TempLibrary::new("conv-ir");
        let root = tempfile::tempdir().unwrap();
        let ir = root.path().join("hall.wav");
        std::fs::write(
            &ir,
            crate::wav::mono_wav_bytes(&[0.75, 0.0, 0.25, 0.0], 48_000).unwrap(),
        )
        .unwrap();
        let mut preset = synth_preset("Custom IR");
        // Sparse slot 2 compacts into slot 1 on save; the decoded impulse must survive.
        preset.params = vec![
            ("fx.2.type".into(), ParamValue::String("conv".into())),
            ("fx.2.ir_file".into(), ParamValue::String("hall.wav".into())),
            ("fx.2.mix".into(), ParamValue::Number(1.0)),
        ];
        temp.library
            .save_project_patch(&preset, Some(root.path()), false)
            .unwrap();
        drop(root);
        let scan = temp.library.scan();
        assert!(scan.warnings.is_empty(), "{:?}", scan.warnings);
        let saved = scan.presets.into_iter().next().unwrap();
        let loaded = oc_synth::synth::load_project_patch(&saved.params, None).unwrap();
        assert_eq!(loaded.fx.len(), 1);
        assert_eq!(loaded.fx[0].fx_type, oc_synth::synth::SynthFxType::Conv);
        assert!(
            loaded.fx[0].impulse.is_some(),
            "compacted library Conv module must preserve its embedded impulse response"
        );
    }

    #[test]
    fn library_save_preserves_in_place_inherited_fx_overrides() {
        let temp = TempLibrary::new("inherited-fx");
        let root = tempfile::tempdir().unwrap();
        let mut base = oc_synth::synth::SynthPatch::default();
        let mut delay = oc_synth::synth::SynthFx::new(oc_synth::synth::SynthFxType::Delay);
        delay.set_param("time", 0.25);
        delay.set_param("feedback", 0.45);
        base.fx.push(delay);
        let doc = oc_synth::synth::document::PatchDocument {
            version: oc_synth::synth::document::PatchDocument::PORTABLE_VERSION,
            name: "Delay Base".into(),
            author: "OpenCompose".into(),
            category: "Synth".into(),
            use_policy: "free".into(),
            patch: base,
        };
        std::fs::write(root.path().join("delay.json"), doc.to_json().unwrap()).unwrap();

        let mut preset = synth_preset("Delay Override");
        preset.params = vec![
            (
                "open_synth_state_file".into(),
                ParamValue::String("delay.json".into()),
            ),
            ("fx.1.time".into(), ParamValue::Time(0.375)),
            ("fx.1.mix".into(), ParamValue::Percentage(50.0)),
        ];
        temp.library
            .save_project_patch(&preset, Some(root.path()), false)
            .expect("saving file-backed preset with in-place FX overrides must succeed");
        drop(root);

        let scan = temp.library.scan();
        assert!(scan.warnings.is_empty(), "{:?}", scan.warnings);
        let saved = scan.presets.into_iter().next().unwrap();
        let loaded = oc_synth::synth::load_project_patch(&saved.params, None).unwrap();
        assert_eq!(loaded.fx.len(), 1);
        assert_eq!(loaded.fx[0].fx_type, oc_synth::synth::SynthFxType::Delay);
        assert_eq!(loaded.fx[0].param("time"), Some(0.375));
        assert_eq!(loaded.fx[0].param("mix"), Some(0.5));
        assert_eq!(loaded.fx[0].param("feedback"), Some(0.45));
    }

    #[test]
    fn library_save_handles_mixed_inherited_fx_swaps_appends_truncation_and_clear() {
        let root = tempfile::tempdir().unwrap();
        let mut base = oc_synth::synth::SynthPatch::default();
        let mut delay = oc_synth::synth::SynthFx::new(oc_synth::synth::SynthFxType::Delay);
        delay.set_param("time", 0.25);
        delay.set_param("feedback", 0.45);
        let mut comp = oc_synth::synth::SynthFx::new(oc_synth::synth::SynthFxType::Compressor);
        comp.set_param("ratio", 6.0);
        comp.set_param("attack", 8.0);
        base.fx = vec![delay, comp];
        let doc = oc_synth::synth::document::PatchDocument {
            version: oc_synth::synth::document::PatchDocument::PORTABLE_VERSION,
            name: "Two Slot".into(),
            author: "OpenCompose".into(),
            category: "Synth".into(),
            use_policy: "free".into(),
            patch: base,
        };
        std::fs::write(root.path().join("two.json"), doc.to_json().unwrap()).unwrap();

        let save_and_reload = |label: &str, extra: Vec<(&str, ParamValue)>| {
            let temp = TempLibrary::new(label);
            let mut preset = synth_preset(label);
            preset.params.push((
                "open_synth_state_file".into(),
                ParamValue::String("two.json".into()),
            ));
            preset
                .params
                .extend(extra.into_iter().map(|(k, v)| (k.to_owned(), v)));
            let live = oc_synth::synth::load_project_patch(&preset.params, Some(root.path()))
                .expect("live patch must load");
            temp.library
                .save_project_patch(&preset, Some(root.path()), false)
                .expect("library save must succeed");
            let scan = temp.library.scan();
            assert!(scan.warnings.is_empty(), "{:?}", scan.warnings);
            let saved = scan.presets.into_iter().next().unwrap();
            // Load with root=None to prove the saved patch is self-contained.
            let reloaded = oc_synth::synth::load_project_patch(&saved.params, None)
                .expect("saved library patch must reload without original project root");
            (live, reloaded)
        };

        // 1. Mixed swap: replace slot 1 with reverb, keep inherited slot 2 compressor.
        let (live, reloaded) = save_and_reload(
            "mixed-swap",
            vec![
                ("fx.1.type", ParamValue::String("reverb".into())),
                ("fx.1.size", ParamValue::Number(0.75)),
            ],
        );
        assert_eq!(reloaded.fx.len(), 2);
        assert_eq!(live.fx.len(), 2);
        assert_eq!(reloaded.fx[0].fx_type, oc_synth::synth::SynthFxType::Reverb);
        assert_eq!(reloaded.fx[0].param("size"), Some(0.75));
        assert_eq!(
            reloaded.fx[1].fx_type,
            oc_synth::synth::SynthFxType::Compressor
        );
        assert_eq!(reloaded.fx[1].param("ratio"), Some(6.0));
        assert_eq!(reloaded.fx[1].param("attack"), Some(8.0));

        // 2. Append slot 3 + sparse append slot 4 while preserving inherited slots 1 & 2.
        let (_, appended) = save_and_reload(
            "mixed-append",
            vec![
                ("fx.4.type", ParamValue::String("chorus".into())),
                ("fx.4.mix", ParamValue::Percentage(60.0)),
            ],
        );
        assert_eq!(appended.fx.len(), 3);
        assert_eq!(appended.fx[0].fx_type, oc_synth::synth::SynthFxType::Delay);
        assert_eq!(
            appended.fx[1].fx_type,
            oc_synth::synth::SynthFxType::Compressor
        );
        assert_eq!(appended.fx[2].fx_type, oc_synth::synth::SynthFxType::Chorus);
        assert_eq!(appended.fx[2].param("mix"), Some(0.6));

        // 3. Truncate to slot 1 only via fx.count: 1.
        let (_, truncated) =
            save_and_reload("mixed-trunc", vec![("fx.count", ParamValue::Number(1.0))]);
        assert_eq!(truncated.fx.len(), 1);
        assert_eq!(truncated.fx[0].fx_type, oc_synth::synth::SynthFxType::Delay);
        assert_eq!(truncated.fx[0].param("time"), Some(0.25));

        // 4. Clear inherited rack via fx.count: 0 even if stale fx.1.time is present.
        let (_, cleared) = save_and_reload(
            "mixed-clear",
            vec![
                ("fx.count", ParamValue::Number(0.0)),
                ("fx.1.time", ParamValue::Number(0.5)),
            ],
        );
        assert!(cleared.fx.is_empty());
    }

    #[test]
    fn library_save_preserves_filter_metadata_and_matches_playback_validation() {
        let root = tempfile::tempdir().unwrap();
        let mut base = oc_synth::synth::SynthPatch::default();
        let mut filter = oc_synth::synth::SynthFx::new(oc_synth::synth::SynthFxType::Filter);
        filter.filter_cutoff = oc_synth::synth::fx::RackFilterCutoff::FullRange;
        filter.filter_slope = Some(oc_synth::synth::fx::RackFilterSlope::Db6);
        let mut mb = oc_synth::synth::SynthFx::new(oc_synth::synth::SynthFxType::Multiband);
        mb.set_param("band_count", 0.0);
        base.fx = vec![filter, mb];
        let doc = oc_synth::synth::document::PatchDocument {
            version: oc_synth::synth::document::PatchDocument::PORTABLE_VERSION,
            name: "Filter Dist".into(),
            author: "OpenCompose".into(),
            category: "Synth".into(),
            use_policy: "free".into(),
            patch: base,
        };
        std::fs::write(root.path().join("filter_dist.json"), doc.to_json().unwrap()).unwrap();
        std::fs::write(
            root.path().join("hall.wav"),
            crate::wav::mono_wav_bytes(&[0.5, 0.0, 0.25, 0.0], 48_000).unwrap(),
        )
        .unwrap();

        // Filter metadata (FullRange + Db6), deferred fuzzy enum (`soft_clip`), and
        // `Cents` on a semitone control must all survive library capture and reload.
        let temp = TempLibrary::new("filter-meta");
        let mut preset = synth_preset("Filter Meta");
        preset.params = vec![
            (
                "open_synth_state_file".into(),
                ParamValue::String("filter_dist.json".into()),
            ),
            ("fx.1.cutoff".into(), ParamValue::Frequency(1200.0)),
            (
                "fx.2.band_count".into(),
                ParamValue::String("3_bands".into()),
            ),
            ("osc.a.semitones".into(), ParamValue::Cents(50.0)),
        ];
        temp.library
            .save_project_patch(&preset, Some(root.path()), false)
            .expect("save with filter metadata, fuzzy enum, and cents on semitones");
        let scan = temp.library.scan();
        let saved = scan.presets.into_iter().next().unwrap();
        let reloaded = oc_synth::synth::load_project_patch(&saved.params, None).unwrap();
        assert_eq!(reloaded.fx.len(), 2);
        assert_eq!(
            reloaded.fx[0].filter_cutoff,
            oc_synth::synth::fx::RackFilterCutoff::FullRange
        );
        assert_eq!(
            reloaded.fx[0].filter_slope,
            Some(oc_synth::synth::fx::RackFilterSlope::Db6)
        );
        assert_eq!(reloaded.fx[0].param("cutoff"), Some(1200.0));
        assert_eq!(reloaded.fx[1].param("band_count"), Some(1.0));
        assert!((reloaded.oscillator_a_semitones - 0.5).abs() < 1e-9);

        // `fx.<slot>.ir_file` targeting a non-Conv or absent slot is refused by both
        // playback loading and library capture.
        for bad_slot in ["fx.2.ir_file", "fx.3.ir_file"] {
            let mut bad = synth_preset("Bad IR");
            bad.params = vec![
                (
                    "open_synth_state_file".into(),
                    ParamValue::String("filter_dist.json".into()),
                ),
                (bad_slot.into(), ParamValue::String("hall.wav".into())),
            ];
            assert!(
                oc_synth::synth::load_project_patch(&bad.params, Some(root.path())).is_err(),
                "{bad_slot} on non-Conv/absent slot must fail playback load"
            );
            assert!(
                temp.library
                    .save_project_patch(&bad, Some(root.path()), true)
                    .is_err(),
                "{bad_slot} on non-Conv/absent slot must fail library save"
            );
        }
    }

    #[test]
    fn anchoring_respects_active_wavetable_and_ignores_orphan_serum_root() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("active.wav"), b"stub").unwrap();
        let mut params = vec![
            (
                "wavetable.file".into(),
                ParamValue::String("stale.wav".into()),
            ),
            (
                "osc.a.wavetable_file".into(),
                ParamValue::String("active.wav".into()),
            ),
            ("serum_root".into(), ParamValue::String("orphan_dir".into())),
        ];
        assert!(oc_synth::synth::has_relative_project_patch_assets(&params));
        oc_synth::synth::anchor_project_patch_assets(&mut params, Some(root.path()))
            .expect("anchor active wavetable asset");
        // Superseded `wavetable.file` and orphan `serum_root` stay untouched;
        // the active `osc.a.wavetable_file` gets anchored.
        assert_eq!(params[0].1, ParamValue::String("stale.wav".into()));
        assert_eq!(
            params[1].1,
            ParamValue::String(
                root.path()
                    .join("active.wav")
                    .to_string_lossy()
                    .into_owned()
            )
        );
        assert_eq!(params[2].1, ParamValue::String("orphan_dir".into()));

        // Only orphan `serum_root` without `serum_file` is NOT treated as a relative asset.
        let orphan_only = vec![("serum_root".into(), ParamValue::String("dir".into()))];
        assert!(!oc_synth::synth::has_relative_project_patch_assets(
            &orphan_only
        ));
    }
}

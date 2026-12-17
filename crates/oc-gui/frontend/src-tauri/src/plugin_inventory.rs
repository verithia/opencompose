//! Startup and panel reads serve the last inventory. Checking a stamp can
//! itself reach a protected folder or an offline volume, so only a requested
//! scan compares the saved key with live directories, bundles and receipts.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::UNIX_EPOCH;

use oc_host::{
    DirectoryAccess, DirectoryListing, DirectoryOutcome, InventorySnapshot, RootAccess,
    RootObservation,
};
use serde::{Deserialize, Serialize};
use tauri::Emitter;

use crate::plugin_store::{self, InstalledPlugin};
use crate::private_fs;

/// The cache file under `~/.opencompose`.
const CACHE_FILE: &str = "plugin-inventory.json";
/// Includes metadata semantics so obsolete plugin classifications refresh.
const SCHEMA: &str = "opencompose_plugin_inventory_v3";
const LEGACY_SCHEMA: &str = "opencompose_plugin_inventory_v2";
/// A larger file is junk, not a cache.
const MAX_CACHE_BYTES: u64 = 4 * 1024 * 1024;
/// Emitted with the entry count after a refresh replaces the inventory.
pub const UPDATED_EVENT: &str = "plugin_inventory_updated";

/// A directory the inventory reads; its mtime moves when a bundle is added or
/// removed, which is the only change the stored list cannot see.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct DirectoryStamp {
    path: String,
    modified_nanos: Option<u64>,
}

/// The scan-receipt file: rewriting it changes both its mtime and its length.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ReceiptStamp {
    path: String,
    modified_nanos: Option<u64>,
    bytes: u64,
}

/// One bundle binary: replacing it in place moves its mtime and size, while the
/// parent directory keeps its own mtime.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct BundleStamp {
    path: String,
    modified_nanos: Option<u64>,
    bytes: u64,
}

/// Everything a stored inventory depends on. Equal keys mean the stored lists
/// still describe the local machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct InventoryKey {
    schema: String,
    /// A new build can add or rename built-in plugins.
    version: String,
    builtins: usize,
    directories: Vec<DirectoryStamp>,
    receipts: ReceiptStamp,
    runtimes: DirectoryStamp,
    /// Missing bundle stamps are refreshed at the next requested scan.
    #[serde(default)]
    bundles: Vec<BundleStamp>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedInventory {
    key: InventoryKey,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    plugins: Vec<oc_host::PluginInfo>,
    #[serde(default)]
    snapshot: Option<InventorySnapshot>,
    installed: Vec<InstalledPlugin>,
}

/// The lists the process currently serves, with the key they were taken from.
#[derive(Debug, Clone)]
struct Served {
    key: InventoryKey,
    installed: Vec<InstalledPlugin>,
    snapshot: InventorySnapshot,
}

static HANDLE: OnceLock<tauri::AppHandle> = OnceLock::new();
static SCAN: Mutex<()> = Mutex::new(());
static FULL_SCANS: AtomicU64 = AtomicU64::new(0);

fn served() -> &'static Mutex<Option<Served>> {
    static SERVED: OnceLock<Mutex<Option<Served>>> = OnceLock::new();
    SERVED.get_or_init(|| Mutex::new(None))
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

/// The cache file; `OCP_PLUGIN_INVENTORY` overrides it for harnesses.
fn cache_path() -> PathBuf {
    std::env::var_os("OCP_PLUGIN_INVENTORY")
        .map(PathBuf::from)
        .unwrap_or_else(|| private_fs::config_dir().join(CACHE_FILE))
}

static WAITING: Mutex<Option<String>> = Mutex::new(None);

pub fn waiting_folder() -> Option<String> {
    lock(&WAITING).clone()
}

type PluginDirectoryReader = crate::directory_reader::DirectoryReader<DirectoryListing>;

fn plugin_directory_reader() -> PluginDirectoryReader {
    PluginDirectoryReader::new(
        "plugin-directory-reader",
        std::sync::Arc::new(|path, _| oc_host::DirectDirectoryAccess.list(path)),
    )
}

struct PluginDirectoryState {
    reader: PluginDirectoryReader,
    refused: HashSet<PathBuf>,
}

fn saved_directory_state() -> &'static Mutex<PluginDirectoryState> {
    static STATE: OnceLock<Mutex<PluginDirectoryState>> = OnceLock::new();
    STATE.get_or_init(|| {
        Mutex::new(PluginDirectoryState {
            reader: plugin_directory_reader(),
            refused: HashSet::new(),
        })
    })
}

struct BudgetedDirectoryAccess<'a> {
    reader: &'a mut PluginDirectoryReader,
    refused: HashSet<PathBuf>,
}

impl<'a> BudgetedDirectoryAccess<'a> {
    fn new(
        reader: &'a mut PluginDirectoryReader,
        previous: Option<&InventorySnapshot>,
        force: bool,
    ) -> Self {
        let refused = if force {
            HashSet::new()
        } else {
            previous
                .into_iter()
                .flat_map(|snapshot| &snapshot.roots)
                .flat_map(|root| &root.failures)
                .filter(|failure| failure.kind == oc_host::RootFailureKind::PermissionDenied)
                .map(|failure| PathBuf::from(&failure.path))
                .collect()
        };
        Self { reader, refused }
    }
}

impl DirectoryAccess for BudgetedDirectoryAccess<'_> {
    fn list(&mut self, path: &Path) -> DirectoryListing {
        use crate::directory_reader::{DIRECTORY_BUDGET, WAIT_NOTICE, Wait};
        if self.refused.contains(path) {
            return DirectoryListing::failed(DirectoryOutcome::Refused);
        }
        let listing = self.reader.list(
            path,
            0,
            &Wait {
                budget: DIRECTORY_BUDGET,
                notice_after: WAIT_NOTICE,
                notice: &|| *lock(&WAITING) = Some(path.display().to_string()),
            },
        );
        *lock(&WAITING) = None;
        let listing =
            listing.unwrap_or_else(|| DirectoryListing::failed(DirectoryOutcome::TimedOut));
        if listing.outcome == DirectoryOutcome::Refused {
            self.refused.insert(path.to_path_buf());
        }
        listing
    }
}

#[cfg(test)]
fn key_now() -> InventoryKey {
    let observations = oc_host::walk_plugin_roots(
        &oc_host::plugin_scan_roots(),
        &mut BudgetedDirectoryAccess::new(&mut plugin_directory_reader(), None, false),
    );
    key_for(
        &observations,
        plugin_store::receipts_path().as_deref(),
        plugin_store::separator_runtime::root().as_deref(),
    )
}

fn key_for(
    observations: &[RootObservation],
    receipts: Option<&Path>,
    runtimes: Option<&Path>,
) -> InventoryKey {
    #[cfg(test)]
    tests::check_live_access();
    let paths: std::collections::BTreeSet<_> = observations
        .iter()
        .filter(|root| root.access == RootAccess::Complete)
        .flat_map(|root| &root.bundles)
        .map(|bundle| &bundle.path)
        .collect();
    InventoryKey {
        schema: SCHEMA.to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        builtins: oc_host::builtin::builtin_plugin_list().len(),
        directories: observations
            .iter()
            .map(|root| DirectoryStamp {
                path: root.path.clone(),
                modified_nanos: None,
            })
            .collect(),
        receipts: receipts.map(receipt_stamp).unwrap_or(ReceiptStamp {
            path: String::new(),
            modified_nanos: None,
            bytes: 0,
        }),
        runtimes: runtimes.map(directory_stamp).unwrap_or(DirectoryStamp {
            path: String::new(),
            modified_nanos: None,
        }),
        bundles: paths
            .into_iter()
            .map(|path| bundle_stamp(Path::new(path)))
            .collect(),
    }
}

/// A bundle's loadable binary, or the bundle path itself when no binary
/// resolves yet; the directory mtime still reports a broken install growing one.
fn bundle_stamp(bundle: &Path) -> BundleStamp {
    let binary = oc_host::bundle::binary_path(bundle).unwrap_or_else(|| bundle.to_path_buf());
    let meta = std::fs::metadata(&binary).ok();
    BundleStamp {
        path: binary.to_string_lossy().into_owned(),
        modified_nanos: meta
            .as_ref()
            .and_then(|meta| meta.modified().ok())
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|duration| duration.as_nanos() as u64),
        bytes: meta.map(|meta| meta.len()).unwrap_or(0),
    }
}

fn modified_nanos(path: &Path) -> Option<u64> {
    std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos() as u64)
}

fn directory_stamp(path: &Path) -> DirectoryStamp {
    DirectoryStamp {
        path: path.to_string_lossy().into_owned(),
        modified_nanos: modified_nanos(path),
    }
}

fn receipt_stamp(path: &Path) -> ReceiptStamp {
    ReceiptStamp {
        path: path.to_string_lossy().into_owned(),
        modified_nanos: modified_nanos(path),
        bytes: std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0),
    }
}

/// The stored inventory, or `None` when the file is missing, oversized,
/// unreadable, or from another schema. A corrupt file is ignored, not repaired:
/// the next scan replaces it.
fn read(path: &Path) -> Option<CachedInventory> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_CACHE_BYTES {
        return None;
    }
    use std::io::Read;
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(MAX_CACHE_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_CACHE_BYTES {
        return None;
    }
    let mut cache: CachedInventory = serde_json::from_slice(&bytes).ok()?;
    match cache.key.schema.as_str() {
        SCHEMA if cache.snapshot.is_some() => Some(cache),
        LEGACY_SCHEMA => {
            let folders = cache
                .key
                .directories
                .iter()
                .map(|directory| oc_host::PluginFolder {
                    path: directory.path.clone(),
                    origin: oc_host::FolderOrigin::Convention,
                })
                .collect::<Vec<_>>();
            cache.snapshot = Some(InventorySnapshot::from_legacy(
                std::mem::take(&mut cache.plugins),
                &folders,
            ));
            Some(cache)
        }
        _ => None,
    }
}

fn write(path: &Path, cache: &CachedInventory) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(cache).map_err(std::io::Error::other)?;
    private_fs::write_atomic(path, &bytes)
}

/// Both desktop and windowless hosts restore metadata only. Use this build's
/// built-ins even if the cache came from a different version.
fn restore(path: &Path) -> (Vec<oc_host::PluginInfo>, Option<Served>) {
    let mut plugins = oc_host::builtin::builtin_plugin_list();
    let Some(cache) = read(path) else {
        return (plugins, None);
    };
    let mut snapshot = cache.snapshot.expect("read accepts a known snapshot");
    plugins.extend(
        snapshot
            .plugins
            .iter()
            .filter(|plugin| plugin.format != oc_host::PluginFormat::Internal)
            .cloned(),
    );
    snapshot.plugins.clone_from(&plugins);
    (
        plugins,
        Some(Served {
            key: cache.key,
            installed: cache.installed,
            snapshot,
        }),
    )
}

pub fn start(app: tauri::AppHandle) {
    let _ = HANDLE.set(app);
    let (plugins, previous) = restore(&cache_path());
    if let Some(cache) = &previous {
        let generation = oc_host::published_scan_generation();
        let _ = oc_host::install_plugin_inventory_snapshot(cache.snapshot.clone(), generation);
    } else {
        oc_host::install_plugin_inventory(plugins);
    }
    *lock(served()) = previous;
}

#[tauri::command]
pub fn plugin_scan_status() -> Option<Vec<oc_host::RootInventory>> {
    oc_host::published_scan_snapshot().map(|snapshot| snapshot.roots.clone())
}

/// Do not call cached_plugins here. It starts a scan when nothing is published.
pub fn plugins() -> Vec<oc_host::PluginInfo> {
    oc_host::published_plugins().map_or_else(oc_host::builtin::builtin_plugin_list, |plugins| {
        plugins.to_vec()
    })
}

pub fn installed() -> Vec<InstalledPlugin> {
    lock(served())
        .as_ref()
        .map(|cache| cache.installed.clone())
        .unwrap_or_default()
}

/// Explicit retry includes previously quarantined bundles.
pub fn rescan() -> Vec<oc_host::PluginInfo> {
    discover(true)
}

/// Read configured plugin roots through the same bounded folder owner for
/// inventory and storage. Only an explicit inventory rescan retries refusals.
pub(crate) fn observe_plugin_roots(
    previous: Option<&InventorySnapshot>,
    retry_denied: bool,
) -> Vec<RootObservation> {
    observe_roots(
        &oc_host::plugin_scan_roots(),
        &mut lock(saved_directory_state()),
        previous,
        retry_denied,
    )
}

fn observe_roots(
    roots: &[oc_host::PluginFolder],
    state: &mut PluginDirectoryState,
    previous: Option<&InventorySnapshot>,
    retry_denied: bool,
) -> Vec<RootObservation> {
    let PluginDirectoryState { reader, refused } = state;
    let mut access = BudgetedDirectoryAccess::new(reader, previous, retry_denied);
    if !retry_denied {
        access.refused.extend(refused.drain());
    }
    let observed = oc_host::walk_plugin_roots(roots, &mut access);
    *refused = observed
        .iter()
        .flat_map(|root| &root.failures)
        .filter(|failure| failure.kind == oc_host::RootFailureKind::PermissionDenied)
        .map(|failure| PathBuf::from(&failure.path))
        .collect();
    observed
}

/// The normal scan honours quarantine and reuses an unchanged inventory.
/// A concurrent full scan fulfils both requests. A normal scan cannot replace
/// an explicit request to retry previously quarantined bundles.
pub fn discover(force: bool) -> Vec<oc_host::PluginInfo> {
    let completed = FULL_SCANS.load(Ordering::Acquire);
    let _scan = lock(&SCAN);
    if completed != FULL_SCANS.load(Ordering::Acquire) {
        return plugins();
    }
    let generation = oc_host::published_scan_generation();
    let previous = oc_host::published_scan_snapshot();
    let observations = observe_plugin_roots(previous.as_deref(), force);
    let receipt_file = plugin_store::receipts_path();
    let runtime_root = plugin_store::separator_runtime::root();
    let mut key = key_for(
        &observations,
        receipt_file.as_deref(),
        runtime_root.as_deref(),
    );
    if !force
        && observations
            .iter()
            .all(|root| matches!(root.access, RootAccess::Complete | RootAccess::Removed))
        && lock(served()).as_ref().is_some_and(|cache| {
            cache.snapshot.is_complete()
                && cache.key == key
                && observations
                    .iter()
                    .map(|root| (&root.path, root.access))
                    .eq(cache
                        .snapshot
                        .roots
                        .iter()
                        .map(|root| (&root.path, root.access)))
        })
    {
        return plugins();
    }
    let scan = oc_host::scan_observed_plugins(observations, force);
    let snapshot =
        oc_host::merge_inventory(previous.as_deref(), &scan.roots, &scan.plugins, generation);
    let Some(published) = oc_host::install_plugin_inventory_snapshot(snapshot, generation) else {
        return plugins();
    };
    if let Some(path) = receipt_file {
        key.receipts = receipt_stamp(&path);
    }
    if let Some(snapshot) = oc_host::published_scan_snapshot()
        && snapshot.generation == generation.saturating_add(1)
    {
        store(key, (*snapshot).clone());
    }
    if force {
        FULL_SCANS.fetch_add(1, Ordering::Release);
    }
    if let Some(app) = HANDLE.get() {
        let _ = app.emit(UPDATED_EVENT, published.len());
    }
    published.to_vec()
}

pub fn refreshing() -> bool {
    matches!(SCAN.try_lock(), Err(std::sync::TryLockError::WouldBlock))
}

fn store(key: InventoryKey, snapshot: InventorySnapshot) {
    let installed = plugin_store::installed_from_snapshot(&snapshot);
    let cache = CachedInventory {
        key: key.clone(),
        plugins: Vec::new(),
        snapshot: Some(snapshot.clone()),
        installed: installed.clone(),
    };
    if let Err(error) = write(&cache_path(), &cache) {
        log::warn!("plugin inventory cache: {error}");
    }
    *lock(served()) = Some(Served {
        key,
        installed,
        snapshot,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_incomplete_plugin_walk_cannot_request_bundle_metadata() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join("Uninspected.vst3"), b"fixture").unwrap();
        let folders = [oc_host::PluginFolder {
            path: directory.path().to_string_lossy().into_owned(),
            origin: oc_host::FolderOrigin::User,
        }];
        let mut roots = oc_host::walk_plugin_roots(&folders, &mut oc_host::DirectDirectoryAccess);
        assert_eq!(key_for(&roots, None, None).bundles.len(), 1);
        roots[0].access = RootAccess::Incomplete;
        assert!(key_for(&roots, None, None).bundles.is_empty());
    }

    #[test]
    fn a_revoked_plugin_folder_stays_refused_until_an_explicit_retry() {
        use std::sync::{Arc, atomic::AtomicBool};

        let folder = tempfile::tempdir().unwrap();
        let allowed = Arc::new(AtomicBool::new(true));
        let reads = Arc::new(AtomicU64::new(0));
        let expected = folder.path().to_owned();
        let reader = PluginDirectoryReader::new("test-plugin-reader", {
            let allowed = Arc::clone(&allowed);
            let reads = Arc::clone(&reads);
            Arc::new(move |path, _| {
                assert_eq!(path, expected);
                reads.fetch_add(1, Ordering::Relaxed);
                if allowed.load(Ordering::Relaxed) {
                    oc_host::DirectDirectoryAccess.list(path)
                } else {
                    DirectoryListing::failed(DirectoryOutcome::Refused)
                }
            })
        });
        let roots = [oc_host::PluginFolder {
            path: folder.path().to_string_lossy().into_owned(),
            origin: oc_host::FolderOrigin::User,
        }];
        let mut state = PluginDirectoryState {
            reader,
            refused: HashSet::new(),
        };
        let mut walk = |previous: Option<&InventorySnapshot>, force| {
            let observations = observe_roots(&roots, &mut state, previous, force);
            oc_host::merge_inventory(previous, &observations, &[], 0)
        };

        let previous = walk(None, false);
        assert_eq!(previous.roots[0].access, RootAccess::Complete);
        allowed.store(false, Ordering::Relaxed);
        let denied = walk(Some(&previous), false);
        assert_eq!(denied.roots[0].access, RootAccess::Incomplete);
        assert_eq!(
            denied.roots[0].failures[0].kind,
            oc_host::RootFailureKind::PermissionDenied
        );
        assert_eq!(reads.load(Ordering::Relaxed), 2);
        let still_denied = walk(None, false);
        assert_eq!(still_denied.roots[0].failures, denied.roots[0].failures);
        assert_eq!(reads.load(Ordering::Relaxed), 2);
        allowed.store(true, Ordering::Relaxed);
        assert_eq!(
            walk(Some(&still_denied), true).roots[0].access,
            RootAccess::Complete
        );
        assert_eq!(reads.load(Ordering::Relaxed), 3);
    }

    // Fail before probing any real plugin folders, even if the result would
    // merely mark the cache stale and return the same visible metadata.
    thread_local! {
        static PASSIVE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    pub(super) fn check_live_access() {
        assert!(
            !PASSIVE.get(),
            "passive inventory access requested live folder stamps"
        );
    }
    fn browse(path: &Path) -> (Vec<oc_host::PluginInfo>, Option<Served>) {
        PASSIVE.set(true);
        let restored = restore(path);
        let _ = plugins();
        let _ = installed();
        PASSIVE.set(false);
        restored
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "ocp-plugin-inventory-{tag}-{}-{}",
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn join(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// The plugin folders, receipt file and runtime root the key is built from.
    struct Fixture {
        root: TempDir,
        vst3: PathBuf,
        receipts: PathBuf,
        runtimes: PathBuf,
    }

    impl Fixture {
        fn new(tag: &str) -> Self {
            let root = TempDir::new(tag);
            let vst3 = root.join("VST3");
            std::fs::create_dir_all(&vst3).unwrap();
            let receipts = root.join("plugin-scan-receipts.json");
            std::fs::write(&receipts, b"[]").unwrap();
            let runtimes = root.join("runtimes");
            std::fs::create_dir_all(&runtimes).unwrap();
            Self {
                root,
                vst3,
                receipts,
                runtimes,
            }
        }

        fn key(&self) -> InventoryKey {
            let observations = oc_host::walk_plugin_roots(
                &[oc_host::PluginFolder {
                    path: self.vst3.to_string_lossy().into_owned(),
                    origin: oc_host::FolderOrigin::User,
                }],
                &mut oc_host::DirectDirectoryAccess,
            );
            key_for(&observations, Some(&self.receipts), Some(&self.runtimes))
        }

        fn cache(&self, key: &InventoryKey) -> CachedInventory {
            CachedInventory {
                key: key.clone(),
                plugins: Vec::new(),
                snapshot: Some(InventorySnapshot {
                    plugins: vec![plugin("Loud")],
                    ..InventorySnapshot::default()
                }),
                installed: vec![InstalledPlugin {
                    name: "Loud".into(),
                    format: "vst3".into(),
                    path: format!("{}/Loud.vst3", self.vst3.display()),
                }],
            }
        }

        fn cache_file(&self) -> PathBuf {
            self.root.join("plugin-inventory.json")
        }
    }

    fn plugin(name: &str) -> oc_host::PluginInfo {
        oc_host::PluginInfo {
            id: format!("vst3:{}", name.to_lowercase()),
            name: name.into(),
            vendor: String::new(),
            format: oc_host::PluginFormat::Vst3,
            path: format!("/plugins/{name}.vst3"),
            category: oc_host::PluginCategory::Effect,
            num_params: 0,
            version: None,
            architectures: Vec::new(),
            state_abi: None,
        }
    }

    /// Coarse filesystems stamp directory mtimes by the second.
    fn tick() {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }

    /// Write a bundle whose binary sits where this platform's loader looks for
    /// it, and return that binary's path.
    fn write_bundle_binary(bundle: &Path, stem: &str, bytes: &[u8]) -> PathBuf {
        #[cfg(target_os = "macos")]
        let directory = bundle.join("Contents/MacOS");
        #[cfg(target_os = "linux")]
        let directory = bundle.join(format!("Contents/{}-linux", std::env::consts::ARCH));
        #[cfg(target_os = "windows")]
        let directory = bundle.join(format!("Contents/{}-win", std::env::consts::ARCH));
        #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
        let directory = bundle.join("Contents");

        std::fs::create_dir_all(&directory).unwrap();
        let binary = directory.join(stem);
        std::fs::write(&binary, bytes).unwrap();
        binary
    }

    #[test]
    fn a_plugin_binary_rewritten_in_place_moves_the_key() {
        let fixture = Fixture::new("bundle-update");
        let bundle = fixture.vst3.join("Loud.vst3");
        let binary = write_bundle_binary(&bundle, "Loud", b"first build");
        assert_eq!(
            oc_host::bundle::binary_path(&bundle),
            Some(binary.clone()),
            "the fixture must sit where the bundle walk finds it"
        );
        let key = fixture.key();
        assert_eq!(key, fixture.key(), "an untouched bundle must keep the key");

        // A rebuild replaces the binary in place: same path, same length, a new
        // mtime. The parent directory's mtime does not move.
        tick();
        std::fs::write(&binary, b"other build").unwrap();
        assert_ne!(key, fixture.key(), "a replaced binary must move the key");

        // A build of a different length moves it as well.
        let key = fixture.key();
        tick();
        std::fs::write(&binary, b"a longer build").unwrap();
        assert_ne!(key, fixture.key(), "a resized binary must move the key");
    }

    #[test]
    fn the_cache_key_matches_until_a_plugin_folder_changes() {
        let fixture = Fixture::new("key");
        let key = fixture.key();
        assert_eq!(key, fixture.key(), "unchanged folders must share a key");

        tick();
        std::fs::write(fixture.vst3.join("Loud.vst3"), b"bundle").unwrap();
        assert_ne!(key, fixture.key(), "a new bundle must move the key");

        let key = fixture.key();
        tick();
        let mut receipts = std::fs::read(&fixture.receipts).unwrap();
        receipts.push(b'\n');
        std::fs::write(&fixture.receipts, receipts).unwrap();
        assert_ne!(
            key,
            fixture.key(),
            "a rewritten receipt file must move the key"
        );

        let key = fixture.key();
        tick();
        std::fs::create_dir(fixture.runtimes.join("spleeter")).unwrap();
        assert_ne!(
            key,
            fixture.key(),
            "a new managed runtime must move the key"
        );
    }

    #[test]
    fn startup_restores_a_warm_or_stale_inventory_without_validating_paths() {
        let fixture = Fixture::new("restore");
        let path = fixture.cache_file();
        let key = fixture.key();
        write(&path, &fixture.cache(&key)).unwrap();
        let (plugins, warm) = browse(&path);
        assert!(plugins.iter().any(|p| p.name == "Loud"));
        assert_eq!(warm.unwrap().installed[0].name, "Loud");
        tick();
        std::fs::write(fixture.vst3.join("New.vst3"), b"bundle").unwrap();
        assert_ne!(fixture.key(), key);
        let (plugins, stale) = browse(&path);
        assert_eq!(stale.unwrap().key, key);
        assert!(plugins.iter().any(|p| p.name == "Loud"));
        assert!(!plugins.iter().any(|p| p.name == "New"));
    }

    #[test]
    fn desktop_and_headless_restore_builtin_metadata_on_cold_or_corrupt_cache() {
        let fixture = Fixture::new("cold");
        let path = fixture.cache_file();
        for bytes in [None, Some(b"{ malformed".as_slice())] {
            if let Some(bytes) = bytes {
                std::fs::write(&path, bytes).unwrap();
            }
            let (plugins, previous) = browse(&path);
            assert!(previous.is_none());
            assert!(!plugins.is_empty());
            assert!(
                plugins
                    .iter()
                    .all(|p| p.format == oc_host::PluginFormat::Internal)
            );
        }
    }

    #[test]
    fn legacy_cache_preserves_classes_when_their_first_new_scan_is_refused() {
        let fixture = Fixture::new("legacy-denied");
        let mut cache = fixture.cache(&fixture.key());
        cache.key.schema = LEGACY_SCHEMA.into();
        cache.snapshot = None;
        let mut old = plugin("Loud");
        old.path = fixture.vst3.join("Vendor/Loud.vst3").display().to_string();
        cache.plugins = vec![old.clone()];
        write(&fixture.cache_file(), &cache).unwrap();
        let (_, restored) = browse(&fixture.cache_file());
        let root = fixture.vst3.display().to_string();
        let observations = [RootObservation {
            path: root.clone(),
            origin: oc_host::FolderOrigin::Standard,
            access: RootAccess::Incomplete,
            failures: vec![oc_host::RootFailure {
                path: root,
                kind: oc_host::RootFailureKind::PermissionDenied,
            }],
            bundles: vec![],
        }];
        let restored = restored.unwrap();
        assert_ne!(restored.key.schema, SCHEMA);
        let merged = oc_host::merge_inventory(Some(&restored.snapshot), &observations, &[], 1);
        assert_eq!(merged.plugins, vec![old]);
        assert!(merged.roots[0].stale);
        assert!(!merged.is_complete());
    }

    #[test]
    fn a_new_bundle_below_a_vendor_changes_the_observed_key() {
        let fixture = Fixture::new("nested");
        let vendor = fixture.vst3.join("Vendor");
        std::fs::create_dir(&vendor).unwrap();
        let old = fixture.key();
        let bundle = vendor.join("Keys.vst3");
        std::fs::create_dir(&bundle).unwrap();
        let new = fixture.key();
        assert_eq!(new.directories, old.directories);
        assert_ne!(new.bundles, old.bundles);
    }

    /// Measures cold scan versus warm cache read latency with installed plug-ins.
    ///
    /// ```sh
    /// mkdir -p /tmp/ocp-inventory
    /// export OCP_TEST_PLUGINS=1
    /// export OCP_PLUGIN_SCAN_HELPER=target/debug/opencompose-plugin-scan-helper
    /// export OCP_PLUGIN_SCAN_RECEIPTS=/tmp/ocp-inventory/receipts.json
    /// export OCP_PLUGIN_INVENTORY=/tmp/ocp-inventory/plugin-inventory.json
    /// cargo test -p oc-gui --lib -- plugin_inventory --ignored --nocapture
    /// ```
    #[test]
    #[ignore]
    fn review_plugin_inventory_cache_timings() {
        assert!(
            oc_host::external_plugin_tests_enabled(),
            "Set OCP_TEST_PLUGINS=1 to measure installed plug-ins"
        );
        let path = cache_path();
        let _ = std::fs::remove_file(&path);

        let started = std::time::Instant::now();
        let scanned = rescan();
        let scan = started.elapsed();

        let started = std::time::Instant::now();
        let key = key_now();
        let key_time = started.elapsed();

        let started = std::time::Instant::now();
        let cached = read(&path).expect("rescan must leave a readable cache");
        let read_time = started.elapsed();

        let started = std::time::Instant::now();
        oc_host::install_plugin_inventory(cached.snapshot.unwrap().plugins);
        let install_time = started.elapsed();

        let started = std::time::Instant::now();
        let served = plugins();
        let serve_time = started.elapsed();

        eprintln!(
            "inventory: {} entries, cache {} bytes | scan {:?}, key {:?}, read {:?}, install {:?}, warm serve {:?}",
            scanned.len(),
            std::fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0),
            scan,
            key_time,
            read_time,
            install_time,
            serve_time
        );
        assert_eq!(cached.key, key);
        assert_eq!(served.len(), scanned.len());
    }
}

//! Per-root completeness and the merge that preserves observations.
//!
//! A scan returns one observation per configured root. A complete root
//! replaces its bundle set; an incomplete root keeps the previous set and is
//! marked stale. This is separate from bundle scan status: a bundle that now
//! crashes or is quarantined also keeps its previous class entries.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::{FolderOrigin, PluginFormat, PluginInfo};

/// A failure to list one directory while walking a root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RootFailure {
    pub path: String,
    pub kind: RootFailureKind,
}

/// Stable failure kinds; adapters choose their own wording.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RootFailureKind {
    PermissionDenied,
    TimedOut,
    Missing,
    Prompting,
    Unreadable,
    Limit,
}

/// Whether a root was observed completely, or why it was not.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RootAccess {
    /// Every directory under the root was listed.
    Complete,
    /// At least one directory under the root could not be listed.
    Incomplete,
    /// The configured root itself did not exist.
    Removed,
    /// A directory read is waiting for the operating system's user consent.
    Prompting,
}

/// The result of inspecting one bundle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BundleOutcome {
    Passed,
    Failed,
    Crashed,
    TimedOut,
    Quarantined,
    NotInspected,
    /// LV2/AU metadata could not be read.
    Unreadable,
}

impl BundleOutcome {
    /// A passing bundle is the only complete replacement for its class set.
    pub fn passed(self) -> bool {
        matches!(self, Self::Passed)
    }
}

/// One bundle named by a root walk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScannedBundle {
    pub path: String,
    pub format: PluginFormat,
    pub outcome: BundleOutcome,
    #[serde(skip)]
    pub(crate) native_path: Option<std::path::PathBuf>,
}

impl ScannedBundle {
    /// The original filesystem path when this bundle came from a live walk.
    pub fn path(&self) -> &std::path::Path {
        self.native_path
            .as_deref()
            .unwrap_or_else(|| std::path::Path::new(&self.path))
    }
}

/// What one walk observed for one root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RootObservation {
    pub path: String,
    pub origin: FolderOrigin,
    pub access: RootAccess,
    pub failures: Vec<RootFailure>,
    /// Bundles found before the walk ended. Empty when the root itself was
    /// refused or missing. Non-empty for an incomplete root if the scan kept
    /// what it saw; the merge deliberately ignores those entries.
    pub bundles: Vec<ScannedBundle>,
}

/// What the published inventory retains for one root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RootInventory {
    pub path: String,
    pub origin: FolderOrigin,
    pub access: RootAccess,
    /// Entries in this root were retained from an earlier generation.
    pub stale: bool,
    pub failures: Vec<RootFailure>,
    pub bundles: Vec<ScannedBundle>,
}

/// One published inventory generation and the observations behind it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct InventorySnapshot {
    pub generation: u64,
    #[serde(default)]
    pub roots: Vec<RootInventory>,
    pub plugins: Vec<PluginInfo>,
}

type BundleKey = (String, PluginFormat);

/// Merge a new walk with the previously published snapshot.
///
/// `fresh_plugins` contains everything the current scan loaded (including
/// built-ins). `previous` supplies entries that an incomplete root or failed
/// bundle must keep. The caller owns generation monotonicity and publication.
impl InventorySnapshot {
    pub fn is_complete(&self) -> bool {
        self.roots.iter().all(|root| {
            matches!(root.access, RootAccess::Complete | RootAccess::Removed)
                && root.bundles.iter().all(|bundle| bundle.outcome.passed())
        })
    }

    /// Whether this bundle passed in a root observed on the latest scan.
    pub fn bundle_available(&self, info: &PluginInfo) -> bool {
        self.roots.iter().any(|root| {
            root.access == RootAccess::Complete
                && root.bundles.iter().any(|bundle| {
                    bundle.path == info.path
                        && bundle.format == info.format
                        && bundle.outcome.passed()
                })
        })
    }

    /// Resolve against the published classes and their load eligibility.
    /// This never runs discovery or a plugin helper.
    pub fn resolve_for_load(&self, format: PluginFormat, selector: &str) -> Option<&PluginInfo> {
        let info = crate::resolve_inventory_selector(&self.plugins, format, selector)?;
        self.admits_load(info).then_some(info)
    }

    /// A refused bundle's descriptor is useful for browsing but cannot authorize a load.
    /// An explicitly verified bundle can be outside the scanned roots.
    pub fn admits_load(&self, info: &PluginInfo) -> bool {
        self.retained_bundle_outcome(info).is_none()
    }

    /// Retained metadata remains available for browsing. An earlier class
    /// listing cannot authorize constructing a bundle the latest scan refused.
    pub(crate) fn retained_bundle_outcome(&self, info: &PluginInfo) -> Option<BundleOutcome> {
        if self.bundle_available(info) {
            return None;
        }
        self.roots.iter().find_map(|root| {
            let bundle = root
                .bundles
                .iter()
                .find(|bundle| bundle.path == info.path && bundle.format == info.format)?;
            Some(if root.stale {
                BundleOutcome::NotInspected
            } else {
                bundle.outcome
            })
        })
    }

    /// Recover provenance for a flat inventory without touching its paths.
    pub fn from_legacy(plugins: Vec<PluginInfo>, folders: &[crate::PluginFolder]) -> Self {
        use std::path::Path;
        let mut roots: Vec<RootInventory> = folders
            .iter()
            .map(|folder| RootInventory {
                path: folder.path.clone(),
                origin: folder.origin,
                access: RootAccess::Complete,
                stale: false,
                failures: Vec::new(),
                bundles: Vec::new(),
            })
            .collect();
        for plugin in plugins
            .iter()
            .filter(|plugin| plugin.format != PluginFormat::Internal)
        {
            let path = Path::new(&plugin.path);
            if let Some(root) = roots
                .iter_mut()
                .filter(|root| path.starts_with(&root.path))
                .max_by_key(|root| Path::new(&root.path).components().count())
                && !root
                    .bundles
                    .iter()
                    .any(|bundle| bundle.path == plugin.path && bundle.format == plugin.format)
            {
                root.bundles.push(ScannedBundle {
                    path: plugin.path.clone(),
                    format: plugin.format,
                    outcome: BundleOutcome::Passed,
                    native_path: None,
                });
            }
        }
        Self {
            generation: 0,
            roots,
            plugins,
        }
    }
}

pub fn merge_inventory(
    previous: Option<&InventorySnapshot>,
    observations: &[RootObservation],
    fresh_plugins: &[PluginInfo],
    generation: u64,
) -> InventorySnapshot {
    let mut fresh_by_bundle: HashMap<BundleKey, Vec<PluginInfo>> = HashMap::new();
    let mut internal: Vec<PluginInfo> = Vec::new();
    for plugin in fresh_plugins {
        if plugin.format == PluginFormat::Internal {
            internal.push(plugin.clone());
        } else {
            fresh_by_bundle
                .entry((plugin.path.clone(), plugin.format))
                .or_default()
                .push(plugin.clone());
        }
    }

    let mut previous_by_bundle: HashMap<BundleKey, Vec<PluginInfo>> = HashMap::new();
    let mut previous_roots: HashMap<&str, &RootInventory> = HashMap::new();
    if let Some(previous) = previous {
        for root in &previous.roots {
            previous_roots.insert(root.path.as_str(), root);
        }
        for plugin in previous
            .plugins
            .iter()
            .filter(|plugin| plugin.format != PluginFormat::Internal)
        {
            previous_by_bundle
                .entry((plugin.path.clone(), plugin.format))
                .or_default()
                .push(plugin.clone());
        }
    }

    let mut selected: HashMap<BundleKey, Vec<PluginInfo>> = HashMap::new();
    // A complete overlapping walk may prove an old bundle disappeared.
    let complete_roots: Vec<_> = observations
        .iter()
        .filter(|root| root.access == RootAccess::Complete)
        .collect();
    let mut roots = Vec::with_capacity(observations.len());

    for observation in observations {
        let previous_root = previous_roots.get(observation.path.as_str()).copied();
        let (access, stale, bundles) = match observation.access {
            RootAccess::Complete => (RootAccess::Complete, false, observation.bundles.clone()),
            RootAccess::Removed => (RootAccess::Removed, false, Vec::new()),
            RootAccess::Incomplete | RootAccess::Prompting => (
                observation.access,
                true,
                previous_root
                    .map(|root| {
                        root.bundles
                            .iter()
                            .filter(|bundle| {
                                const MAX_COMPONENTS: usize =
                                    crate::scan_roots::MAX_BUNDLE_DEPTH + 1;
                                !complete_roots.iter().any(|complete| {
                                    std::path::Path::new(&bundle.path)
                                        .strip_prefix(&complete.path)
                                        .is_ok_and(|relative| {
                                            (1..=MAX_COMPONENTS)
                                                .contains(&relative.components().count())
                                        })
                                        && !complete
                                            .bundles
                                            .iter()
                                            .any(|found| found.path == bundle.path)
                                })
                            })
                            .cloned()
                            .collect()
                    })
                    .unwrap_or_default(),
            ),
        };

        for bundle in &bundles {
            let key = (bundle.path.clone(), bundle.format);
            let entries = match observation.access {
                // A complete observation replaces the bundle's class set.
                RootAccess::Complete if bundle.outcome.passed() => {
                    fresh_by_bundle.get(&key).cloned().unwrap_or_default()
                }
                // A failed bundle is an incomplete observation of its classes.
                RootAccess::Complete => previous_by_bundle.get(&key).cloned().unwrap_or_default(),
                // An incomplete root keeps exactly what the previous root knew.
                RootAccess::Incomplete | RootAccess::Prompting => {
                    previous_by_bundle.get(&key).cloned().unwrap_or_default()
                }
                RootAccess::Removed => Vec::new(),
            };
            if observation.access == RootAccess::Complete && bundle.outcome.passed() {
                selected.insert(key, entries);
            } else {
                selected.entry(key).or_insert(entries);
            }
        }

        roots.push(RootInventory {
            path: observation.path.clone(),
            origin: observation.origin,
            access,
            stale,
            failures: observation.failures.clone(),
            bundles,
        });
    }

    let mut plugins = internal;
    let mut seen = HashSet::new();
    for root in &roots {
        for bundle in &root.bundles {
            let key = (bundle.path.clone(), bundle.format);
            if seen.insert(key.clone())
                && let Some(entries) = selected.get(&key)
            {
                plugins.extend(entries.iter().cloned());
            }
        }
    }

    crate::plugin_identity::qualify_vst3_installations(&mut plugins);
    InventorySnapshot {
        generation,
        roots,
        plugins,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PluginCategory;

    fn plugin(name: &str, path: &str) -> PluginInfo {
        PluginInfo {
            id: format!("vst3:cid:{name:0>32}"),
            name: name.into(),
            vendor: String::new(),
            format: PluginFormat::Vst3,
            path: path.into(),
            category: PluginCategory::Instrument,
            num_params: 0,
            version: None,
            architectures: Vec::new(),
            state_abi: None,
        }
    }

    fn bundle(path: &str, outcome: BundleOutcome) -> ScannedBundle {
        ScannedBundle {
            path: path.into(),
            format: PluginFormat::Vst3,
            outcome,
            native_path: None,
        }
    }

    fn root(path: &str, access: RootAccess, bundles: Vec<ScannedBundle>) -> RootObservation {
        RootObservation {
            path: path.into(),
            origin: FolderOrigin::User,
            access,
            failures: Vec::new(),
            bundles,
        }
    }

    fn snapshot(
        roots: Vec<RootInventory>,
        plugins: Vec<PluginInfo>,
        generation: u64,
    ) -> InventorySnapshot {
        InventorySnapshot {
            generation,
            roots,
            plugins,
        }
    }

    fn root_inventory(path: &str, bundles: Vec<ScannedBundle>) -> RootInventory {
        RootInventory {
            path: path.into(),
            origin: FolderOrigin::User,
            access: RootAccess::Complete,
            stale: false,
            failures: Vec::new(),
            bundles,
        }
    }

    #[test]
    fn a_denied_root_beside_a_readable_root_keeps_previous_entries() {
        let a1 = plugin("A1", "/a/A1.vst3");
        let b1 = plugin("B1", "/b/B1.vst3");
        let previous = snapshot(
            vec![
                root_inventory("/a", vec![bundle("/a/A1.vst3", BundleOutcome::Passed)]),
                root_inventory("/b", vec![bundle("/b/B1.vst3", BundleOutcome::Passed)]),
            ],
            vec![a1, b1.clone()],
            1,
        );
        let a2 = plugin("A2", "/a/A2.vst3");
        let observations = vec![
            root(
                "/a",
                RootAccess::Complete,
                vec![bundle("/a/A2.vst3", BundleOutcome::Passed)],
            ),
            RootObservation {
                failures: vec![RootFailure {
                    path: "/b".into(),
                    kind: RootFailureKind::PermissionDenied,
                }],
                ..root("/b", RootAccess::Incomplete, Vec::new())
            },
        ];
        let merged = merge_inventory(Some(&previous), &observations, &[a2], 2);

        assert!(merged.plugins.iter().any(|p| p.name == "A2"));
        assert!(!merged.plugins.iter().any(|p| p.name == "A1"));
        assert!(merged.plugins.iter().any(|p| p.name == "B1"));
        let b = merged.roots.iter().find(|r| r.path == "/b").unwrap();
        assert!(b.stale);
        assert_eq!(b.access, RootAccess::Incomplete);
        assert_eq!(b.failures[0].kind, RootFailureKind::PermissionDenied);
        assert_eq!(merged.generation, 2);
    }

    #[test]
    fn a_missing_root_is_removed_and_a_refused_root_keeps_entries() {
        let b1 = plugin("B1", "/b/B1.vst3");
        let previous = snapshot(
            vec![root_inventory(
                "/b",
                vec![bundle("/b/B1.vst3", BundleOutcome::Passed)],
            )],
            vec![b1],
            1,
        );
        let removed = merge_inventory(
            Some(&previous),
            &[root("/b", RootAccess::Removed, Vec::new())],
            &[],
            2,
        );
        assert!(!removed.plugins.iter().any(|p| p.name == "B1"));
        assert_eq!(removed.roots[0].access, RootAccess::Removed);

        let refused = merge_inventory(
            Some(&previous),
            &[root("/b", RootAccess::Incomplete, Vec::new())],
            &[],
            2,
        );
        assert!(refused.plugins.iter().any(|p| p.name == "B1"));
        assert!(refused.roots[0].stale);
    }

    #[test]
    fn an_empty_complete_root_removes_only_its_entries() {
        let a1 = plugin("A1", "/a/A1.vst3");
        let b1 = plugin("B1", "/b/B1.vst3");
        let previous = snapshot(
            vec![
                root_inventory("/a", vec![bundle("/a/A1.vst3", BundleOutcome::Passed)]),
                root_inventory("/b", vec![bundle("/b/B1.vst3", BundleOutcome::Passed)]),
            ],
            vec![a1, b1],
            1,
        );
        let merged = merge_inventory(
            Some(&previous),
            &[
                root("/a", RootAccess::Complete, Vec::new()),
                root("/b", RootAccess::Incomplete, Vec::new()),
            ],
            &[],
            2,
        );
        assert!(!merged.plugins.iter().any(|p| p.name == "A1"));
        assert!(merged.plugins.iter().any(|p| p.name == "B1"));
    }

    #[test]
    fn a_failed_bundle_keeps_its_previous_classes() {
        let a1 = plugin("A1", "/a/A1.vst3");
        let previous = snapshot(
            vec![root_inventory(
                "/a",
                vec![bundle("/a/A1.vst3", BundleOutcome::Passed)],
            )],
            vec![a1],
            1,
        );
        let merged = merge_inventory(
            Some(&previous),
            &[root(
                "/a",
                RootAccess::Complete,
                vec![bundle("/a/A1.vst3", BundleOutcome::Crashed)],
            )],
            &[],
            2,
        );
        assert!(merged.plugins.iter().any(|p| p.name == "A1"));
        assert_eq!(merged.roots[0].bundles[0].outcome, BundleOutcome::Crashed);
        assert_eq!(
            merged.retained_bundle_outcome(&merged.plugins[0]),
            Some(BundleOutcome::Crashed)
        );
    }

    #[test]
    fn overlapping_roots_do_not_duplicate_entries() {
        let a1 = plugin("A1", "/shared/A1.vst3");
        let previous = snapshot(
            vec![root_inventory(
                "/b",
                vec![bundle("/shared/A1.vst3", BundleOutcome::Passed)],
            )],
            vec![a1.clone()],
            1,
        );
        let merged = merge_inventory(
            Some(&previous),
            &[
                root(
                    "/a",
                    RootAccess::Complete,
                    vec![bundle("/shared/A1.vst3", BundleOutcome::Passed)],
                ),
                root("/b", RootAccess::Incomplete, Vec::new()),
            ],
            &[a1],
            2,
        );
        assert_eq!(merged.plugins.len(), 1);
    }

    #[test]
    fn builtins_come_from_the_current_scan() {
        let builtin = |name: &str| PluginInfo {
            id: format!("builtin.{name}"),
            name: name.into(),
            vendor: String::new(),
            format: PluginFormat::Internal,
            path: String::new(),
            category: PluginCategory::Effect,
            num_params: 0,
            version: None,
            architectures: Vec::new(),
            state_abi: None,
        };
        let merged = merge_inventory(None, &[], &[builtin("gain")], 1);
        assert!(merged.plugins.iter().any(|p| p.name == "gain"));
    }
}

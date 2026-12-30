//! Bounded project-relative sample references for journal entries and ranges.
//! The journal tracks names only. The Save As owner checks file permissions,
//! content and copy limits before publishing a new project.

use serde::{Deserialize, Serialize, de};
use std::{collections::BTreeSet, path::Path};

pub(crate) const MAX_SAMPLE_PATHS: usize = 1024;
const MAX_PATH_BYTES: usize = 128 * 1024;

/// Project-relative audio touched by either direction of one Clip delta.
/// Oversized histories remain editable but cannot be copied incompletely.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum SampleRefs {
    #[default]
    Empty,
    Paths(#[serde(deserialize_with = "read_paths")] Vec<String>),
    /// Contains an absolute path into a managed folder. Absolute names can
    /// veto deletion but never grant Save As permission to read a file.
    WithExternal(#[serde(deserialize_with = "read_paths")] Vec<String>),
    OverBudget,
}

impl SampleRefs {
    pub fn is_empty(&self) -> bool {
        matches!(self, Self::Empty)
    }

    pub fn heap_bytes(&self) -> usize {
        match self {
            Self::Paths(paths) | Self::WithExternal(paths) => {
                paths.capacity() * std::mem::size_of::<String>()
                    + paths.iter().map(String::capacity).sum::<usize>()
            }
            _ => 0,
        }
    }
}

// A damaged journal can contain millions of short strings within the row
// byte limit. Enforce both bounds as we decode, without trusting any length hint.
fn read_paths<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    struct Paths;

    impl<'de> de::Visitor<'de> for Paths {
        type Value = Vec<String>;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a bounded list of project sample paths")
        }

        fn visit_seq<A: de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let mut paths = Vec::new();
            let mut bytes = 0usize;
            while let Some(path) = seq.next_element::<String>()? {
                bytes = bytes.saturating_add(path.len());
                if paths.len() >= MAX_SAMPLE_PATHS || bytes > MAX_PATH_BYTES {
                    return Err(de::Error::custom(
                        "history sample paths exceed their budget",
                    ));
                }
                paths.push(path);
            }
            Ok(paths)
        }
    }
    d.deserialize_seq(Paths)
}

/// Collect only changed sample paths, bounded independently of journal depth.
/// The path budget leaves room for JSON escaping in a journal row.
#[derive(Default)]
pub(crate) struct SamplePaths {
    unique: BTreeSet<String>,
    bytes: usize,
    overflow: bool,
}

/// These names only veto cleanup. They never authorize opening an external path.
pub(crate) fn managed_folders(path: &str) -> impl Iterator<Item = &str> {
    path.split(['/', '\\']).filter(|part| {
        part.eq_ignore_ascii_case("samples")
            || part
                .get(..8)
                .is_some_and(|s| s.eq_ignore_ascii_case("handoff-"))
    })
}

impl SamplePaths {
    pub(crate) fn record(&mut self, path: &str) {
        if Path::new(path).is_absolute() && managed_folders(path).next().is_none() {
            return;
        }
        if self.overflow || self.unique.contains(path) {
            return;
        }
        if self.unique.len() >= MAX_SAMPLE_PATHS
            || self.bytes.saturating_add(path.len()) > MAX_PATH_BYTES
        {
            self.overflow = true;
            return;
        }
        self.bytes += path.len();
        self.unique.insert(path.to_owned());
    }

    /// A path appearing on both sides stays reachable without this entry.
    /// Recording it on every gain gesture would inflate the live window.
    pub(crate) fn changed_refs(self, other: Self) -> SampleRefs {
        if self.overflow || other.overflow {
            return SampleRefs::OverBudget;
        }
        let mut changed = Self::default();
        for path in self.unique.symmetric_difference(&other.unique) {
            changed.record(path);
        }
        match changed.finish() {
            Err(_) => SampleRefs::OverBudget,
            Ok(paths) if paths.is_empty() => SampleRefs::Empty,
            Ok(paths) if paths.iter().any(|p| Path::new(p).is_absolute()) => {
                SampleRefs::WithExternal(paths)
            }
            Ok(paths) => SampleRefs::Paths(paths),
        }
    }

    pub(crate) fn extend_refs(&mut self, refs: &SampleRefs) -> Result<(), String> {
        match refs {
            SampleRefs::Empty => return Ok(()),
            SampleRefs::OverBudget => self.overflow = true,
            SampleRefs::Paths(paths) | SampleRefs::WithExternal(paths)
                if paths.len() > MAX_SAMPLE_PATHS =>
            {
                self.overflow = true
            }
            SampleRefs::Paths(paths) | SampleRefs::WithExternal(paths) => {
                for path in paths {
                    if matches!(refs, SampleRefs::Paths(_)) && Path::new(path).is_absolute() {
                        return Err("Unexpected absolute sample path in history.".into());
                    }
                    self.record(path);
                    if self.overflow {
                        break;
                    }
                }
            }
        }
        if self.overflow {
            return Err("Save As exceeds the history sample path budget.".into());
        }
        Ok(())
    }

    pub(crate) fn finish(self) -> Result<Vec<String>, String> {
        if self.overflow {
            return Err("Save As exceeds the history sample path budget.".into());
        }
        Ok(self.unique.into_iter().collect())
    }
}

//! Canonical native class identity, legacy aliases, and executable state.
//!
//! Identity (class + installation) is not hashed state (binary/state content
//! digests). This module keeps the two types separate.

use std::io::Read;
use std::path::Path;

use oc_audio::bounded_file::FileStamp;
use sha2::{Digest, Sha256};

use crate::{PluginFormat, PluginInfo};

pub use crate::vst3_instance::vst3_class_id_bytes;
pub use oc_dsl::authored::{Vst3ClassSelector, parse_vst3_class_selector};

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789ABCDEF";
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push(DIGITS[(byte >> 4) as usize] as char);
        output.push(DIGITS[(byte & 15) as usize] as char);
    }
    output
}

/// The canonical selector for one VST3 class.
pub fn vst3_class_id_selector(factory: [i8; 16]) -> String {
    format!(
        "vst3:cid:{}",
        hex(&vst3_class_id_bytes(factory)).to_lowercase()
    )
}

/// The bundle's stable installation identity.
///
/// This hashes the canonical path, not the binary contents. The path identity
/// survives a binary update and changes when the installation moves.
pub fn bundle_key(path: &Path) -> String {
    let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let mut hasher = Sha256::new();
    hasher.update(b"opencompose.plugin.bundle.v1\0");
    hasher.update(canonical.as_os_str().as_encoded_bytes());
    hex(hasher.finalize().as_slice()).to_lowercase()
}

/// The pre-CID VST3 selector, kept only as a legacy lookup alias.
pub fn legacy_vst3_selector(name: &str) -> String {
    format!("vst3:{}", name.replace(' ', "_").to_lowercase())
}

/// The selector a native or translated host uses inside the selected bundle.
pub fn vst3_load_selector(info: &PluginInfo) -> &str {
    if parse_vst3_class_selector(&info.id).is_some() {
        &info.id
    } else {
        &info.name
    }
}

/// A published descriptor carries its installation qualifier when needed.
pub fn persisted_plugin_selector(info: &PluginInfo) -> String {
    info.id.clone()
}

/// Qualify only classes installed in multiple bundles. A sibling in the
/// same library is a distinct class, even when both display names match.
pub(crate) fn qualify_installations(plugins: &mut [PluginInfo]) {
    use std::collections::{HashMap, HashSet};
    #[derive(Clone, Copy, PartialEq, Eq, Hash)]
    enum Class {
        Vst2(crate::vst2::shell::ShellId),
        Vst3([u8; 16]),
    }
    fn identity(plugin: &PluginInfo) -> Option<(Class, bool)> {
        match plugin.format {
            PluginFormat::Vst2 => crate::vst2::shell::parse(&plugin.id)
                .map(|(id, path)| (Class::Vst2(id), path.is_some())),
            PluginFormat::Vst3 => parse_vst3_class_selector(&plugin.id)
                .map(|id| (Class::Vst3(id.cid), id.bundle.is_some())),
            _ => None,
        }
    }

    let mut first = HashMap::new();
    let mut duplicates = HashSet::new();
    for info in plugins.iter() {
        if let Some((id, _)) = identity(info)
            && *first.entry(id).or_insert(&info.path) != &info.path
        {
            duplicates.insert(id);
        }
    }
    if duplicates.is_empty() {
        return;
    }
    for info in plugins {
        if let Some((id, false)) = identity(info)
            && duplicates.contains(&id)
        {
            match id {
                Class::Vst2(_) => {
                    info.id.push('@');
                    info.id.push_str(&info.path);
                }
                Class::Vst3(_) => {
                    info.id.push('#');
                    info.id.push_str(&bundle_key(Path::new(&info.path)));
                }
            }
        }
    }
}

/// A resolved binary's execution identity used by caches and receipts.
///
/// The digest is deliberately separate from `PluginInfo.id`: it must not be
/// written into a project selector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginBinaryIdentity {
    pub path: String,
    pub digest: [u8; 32],
    stamp: FileStamp,
}

const MAX_HASH_BYTES: u64 = 1024 * 1024 * 1024;

/// Fingerprint the executable an installation resolves to.
///
/// A path that is not an on-disk executable (for example an in-process test
/// fixture) returns `None`; callers must not invent a digest for it.
pub fn plugin_binary_identity(info: &PluginInfo) -> Option<PluginBinaryIdentity> {
    if info.format == PluginFormat::Internal {
        return None;
    }
    plugin_binary_identity_path(Path::new(&info.path))
}

/// Fingerprint a bundle or bare executable path.
pub fn plugin_binary_identity_path(bundle: &Path) -> Option<PluginBinaryIdentity> {
    let binary = crate::bundle::binary_path(bundle).unwrap_or_else(|| bundle.to_path_buf());
    let mut file = open_executable(&binary)?;
    let stamp = FileStamp::read(&file).ok()?;
    if stamp.length > MAX_HASH_BYTES {
        return None;
    }
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 128 * 1024];
    let mut constrained = (&mut file).take(stamp.length + 1);
    let mut bytes = 0;
    loop {
        let read = constrained.read(&mut buffer).ok()?;
        if read == 0 {
            break;
        }
        bytes += read as u64;
        hasher.update(&buffer[..read]);
    }
    if bytes != stamp.length {
        return None;
    }
    let identity = PluginBinaryIdentity {
        path: binary.to_string_lossy().into_owned(),
        digest: hasher.finalize().into(),
        stamp,
    };
    (FileStamp::read(&file).ok() == Some(stamp) && identity.metadata_matches(&binary))
        .then_some(identity)
}

pub(super) fn open_executable(path: &Path) -> Option<std::fs::File> {
    if !std::fs::metadata(path).ok()?.is_file() {
        return None;
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // A replacement with a FIFO between stat and open cannot block preparation.
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options.open(path).ok()?;
    file.metadata().ok()?.is_file().then_some(file)
}

impl PluginBinaryIdentity {
    pub fn metadata_matches(&self, binary: &Path) -> bool {
        binary.as_os_str() == self.path.as_str()
            && open_executable(binary).and_then(|file| FileStamp::read(&file).ok())
                == Some(self.stamp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cid_selector_round_trips_without_the_name() {
        let cid = [1_i8, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
        let selector = vst3_class_id_selector(cid);
        let parsed = parse_vst3_class_selector(&selector).unwrap();
        assert_eq!(parsed.cid, vst3_class_id_bytes(cid));
        assert_eq!(parsed.bundle, None);
    }

    #[test]
    fn a_bundle_qualifier_survives_another_bundle_with_the_same_cid() {
        let cid = [7_i8; 16];
        let selector = format!(
            "{}#{}",
            vst3_class_id_selector(cid),
            bundle_key(Path::new("/a"))
        );
        let parsed = parse_vst3_class_selector(&selector).unwrap();
        assert_eq!(parsed.cid, vst3_class_id_bytes(cid));
        assert!(parsed.bundle.is_some());
    }

    #[test]
    fn a_name_is_not_a_class_selector() {
        assert!(parse_vst3_class_selector("vst3:sitala").is_none());
        assert!(parse_vst3_class_selector("vst3:Sitala Kit").is_none());
        assert!(parse_vst3_class_selector("clap:example").is_none());
    }

    #[test]
    fn the_legacy_selector_matches_the_old_scanner_spelling() {
        assert_eq!(legacy_vst3_selector("Sitala Kit"), "vst3:sitala_kit");
    }

    #[test]
    fn a_binary_identity_is_not_the_logical_selector() {
        let root = std::env::temp_dir().join(format!(
            "ocp-plugin-identity-{}-{}",
            std::process::id(),
            std::thread::current().name().unwrap_or("test")
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("Fixture.so");
        std::fs::write(&path, b"binary").unwrap();
        let info = PluginInfo {
            id: "vst3:cid:00000000000000000000000000000000".into(),
            name: "Fixture".into(),
            vendor: String::new(),
            format: PluginFormat::Vst3,
            path: path.to_string_lossy().into_owned(),
            category: crate::PluginCategory::Effect,
            num_params: 0,
            version: None,
            architectures: Vec::new(),
            state_abi: None,
        };
        let identity = plugin_binary_identity(&info).unwrap();
        assert_eq!(identity.stamp.length, 6);
        assert_eq!(identity.digest, Sha256::digest(b"binary").as_slice());
        assert_eq!(info.id, "vst3:cid:00000000000000000000000000000000");
        let _ = std::fs::remove_dir_all(&root);
    }
}

//! Canonical native class identity, legacy aliases, and executable state.
//!
//! Identity (class + installation) is not hashed state (binary/state content
//! digests). This module keeps the two types separate.

use std::io::Read;
use std::path::Path;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{PluginFormat, PluginInfo};

/// A parsed `vst3:cid:<hex>[#<bundle key>]` selector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Vst3ClassSelector {
    pub cid: [u8; 16],
    pub bundle: Option<String>,
}

pub use crate::vst3_instance::vst3_class_id_bytes;

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789ABCDEF";
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push(DIGITS[(byte >> 4) as usize] as char);
        output.push(DIGITS[(byte & 15) as usize] as char);
    }
    output
}

fn parse_hex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) || !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let mut bytes = Vec::with_capacity(text.len() / 2);
    for pair in text.as_bytes().chunks_exact(2) {
        let high = (pair[0] as char).to_digit(16)?;
        let low = (pair[1] as char).to_digit(16)?;
        bytes.push(((high << 4) | low) as u8);
    }
    Some(bytes)
}

fn parse_cid(text: &str) -> Option<[u8; 16]> {
    if text.len() != 32 {
        return None;
    }
    let bytes = parse_hex(text)?;
    bytes.try_into().ok()
}

/// The canonical selector for one VST3 class.
pub fn vst3_class_id_selector(factory: [i8; 16]) -> String {
    format!(
        "vst3:cid:{}",
        hex(&vst3_class_id_bytes(factory)).to_lowercase()
    )
}

/// Parse only the native-class selector form; return `None` for every legacy
/// name, path, or non-VST3 selector.
pub fn parse_vst3_class_selector(selector: &str) -> Option<Vst3ClassSelector> {
    let prefix = selector.get(..9)?;
    if !prefix.eq_ignore_ascii_case("vst3:cid:") {
        return None;
    }
    let rest = &selector[9..];
    let (cid_text, bundle) = match rest.split_once('#') {
        Some((cid, bundle)) => (cid, Some(bundle.to_string())),
        None => (rest, None),
    };
    let cid = parse_cid(cid_text)?;
    if bundle
        .as_deref()
        .is_some_and(|key| key.len() != 64 || !key.bytes().all(|byte| byte.is_ascii_hexdigit()))
    {
        return None;
    }
    Some(Vst3ClassSelector {
        cid,
        bundle: bundle.map(|key| key.to_ascii_lowercase()),
    })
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

/// A published VST3 descriptor carries its installation qualifier when needed.
pub fn persisted_plugin_selector(info: &PluginInfo) -> String {
    info.id.clone()
}

pub(crate) fn qualify_vst3_installations(plugins: &mut [PluginInfo]) {
    use std::collections::{HashMap, HashSet};
    let mut paths: HashMap<_, HashSet<_>> = HashMap::new();
    for info in plugins.iter() {
        if let Some(class) = parse_vst3_class_selector(&info.id) {
            paths
                .entry(class.cid)
                .or_default()
                .insert(info.path.clone());
        }
    }
    for info in plugins {
        if let Some(class) = parse_vst3_class_selector(&info.id)
            && class.bundle.is_none()
            && paths[&class.cid].len() > 1
        {
            info.id = format!("{}#{}", info.id, bundle_key(Path::new(&info.path)));
        }
    }
}

/// A resolved binary's execution identity used by caches and receipts.
///
/// The digest is deliberately separate from `PluginInfo.id`: it must not be
/// written into a project selector.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginBinaryIdentity {
    pub path: String,
    pub bytes: u64,
    pub modified_nanos: Option<u64>,
    pub digest: [u8; 32],
    #[cfg(unix)]
    file_identity: (u64, u64, i64, i64),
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
    let listed = std::fs::metadata(&binary).ok()?;
    if !listed.is_file() || listed.len() > MAX_HASH_BYTES {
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
    let mut file = options.open(&binary).ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.len() > MAX_HASH_BYTES {
        return None;
    }
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 128 * 1024];
    let mut constrained = (&mut file).take(metadata.len() + 1);
    let mut bytes = 0;
    loop {
        let read = constrained.read(&mut buffer).ok()?;
        if read == 0 {
            break;
        }
        bytes += read as u64;
        hasher.update(&buffer[..read]);
    }
    if bytes != metadata.len() {
        return None;
    }
    let stamp = PluginBinaryIdentity {
        path: binary.to_string_lossy().into_owned(),
        bytes,
        modified_nanos: modified_nanos(&metadata),
        digest: hasher.finalize().into(),
        #[cfg(unix)]
        file_identity: unix_file_identity(&metadata),
    };
    (stamp.matches_metadata(&file.metadata().ok()?) && stamp.metadata_matches(&binary))
        .then_some(stamp)
}

fn modified_nanos(metadata: &std::fs::Metadata) -> Option<u64> {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos() as u64)
}

#[cfg(unix)]
fn unix_file_identity(metadata: &std::fs::Metadata) -> (u64, u64, i64, i64) {
    use std::os::unix::fs::MetadataExt;
    (
        metadata.dev(),
        metadata.ino(),
        metadata.ctime(),
        metadata.ctime_nsec(),
    )
}

impl PluginBinaryIdentity {
    fn matches_metadata(&self, metadata: &std::fs::Metadata) -> bool {
        #[cfg(unix)]
        if unix_file_identity(metadata) != self.file_identity {
            return false;
        }
        metadata.is_file()
            && metadata.len() == self.bytes
            && modified_nanos(metadata) == self.modified_nanos
    }

    pub fn metadata_matches(&self, binary: &Path) -> bool {
        binary.as_os_str() == self.path.as_str()
            && std::fs::metadata(binary).is_ok_and(|metadata| self.matches_metadata(&metadata))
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
        assert_eq!(identity.bytes, 6);
        assert_eq!(identity.digest, Sha256::digest(b"binary").as_slice());
        assert_eq!(info.id, "vst3:cid:00000000000000000000000000000000");
        let _ = std::fs::remove_dir_all(&root);
    }
}

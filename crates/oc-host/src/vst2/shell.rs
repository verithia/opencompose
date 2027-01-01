//! A shell exports one entry point for multiple devices. The host supplies
//! the chosen ID even before the descriptor exists, scoped to the instance.
use crate::PluginInfo;
use std::{num::NonZeroI32, path::Path};

/// An opaque four-byte VST2 child ID. Zero belongs to the directory.
pub type ShellId = NonZeroI32;
pub(crate) const PREFIX: &str = "vst2:shell:";

pub(crate) fn selector(id: ShellId) -> String {
    format!("{PREFIX}{id:08x}")
}

pub(crate) fn parse(selector: &str) -> Option<(ShellId, Option<&str>)> {
    let token = selector.strip_prefix(PREFIX)?;
    let (hex, path) = match token.split_once('@') {
        Some((hex, path)) if !path.is_empty() => (hex, Some(path)),
        Some(_) => return None,
        None => (token, None),
    };
    if hex.len() != 8 || !hex.bytes().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    Some((
        ShellId::new(u32::from_str_radix(hex, 16).ok()? as i32)?,
        path,
    ))
}

/// The native installation and optional child to instantiate.
#[derive(Clone, Copy)]
pub struct Vst2Target<'a> {
    pub path: &'a Path,
    pub child: Option<ShellId>,
    /// Report offline processing from native entry through retirement.
    pub offline: bool,
}
impl<'a> From<&'a Path> for Vst2Target<'a> {
    fn from(path: &'a Path) -> Self {
        Self {
            path,
            child: None,
            offline: false,
        }
    }
}
impl<'a> Vst2Target<'a> {
    pub fn from_info(info: &'a PluginInfo) -> Self {
        Self::new(Path::new(&info.path), &info.id)
    }
    pub fn new(path: &'a Path, selector: &str) -> Self {
        Self {
            path,
            offline: false,
            child: parse(selector).map(|(id, _)| id),
        }
    }
}

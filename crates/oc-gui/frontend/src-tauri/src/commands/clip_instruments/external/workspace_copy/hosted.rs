//! Carry saved state without opening an external plugin or resolving its selector.
use super::*;
use oc_dsl::address::ParameterIdentity;
use oc_host::{
    PluginFormat, PluginStateContext,
    preset_parameters::{HostOwnedParameter, HostStateEncoding, classify_host_parameter},
};

pub(super) fn format(kind: DeviceKind) -> Option<PluginFormat> {
    Some(match kind {
        DeviceKind::Clap => PluginFormat::Clap,
        DeviceKind::Vst3 => PluginFormat::Vst3,
        DeviceKind::Vst2 => PluginFormat::Vst2,
        DeviceKind::Au => PluginFormat::Au,
        DeviceKind::Lv2 => PluginFormat::Lv2,
        DeviceKind::Builtin | DeviceKind::Soundfont | DeviceKind::Sample => return None,
    })
}

impl Package<'_> {
    pub(super) fn rewrite_plugin_state(
        &mut self,
        params: &mut [(ParameterIdentity, Value)],
        source_dir: &Path,
        preset: &str,
        format: Option<PluginFormat>,
        selector: Option<&str>,
    ) -> Result<(), Issue> {
        if selector.is_some_and(|selector| !portable_selector(selector)) {
            return Err(unsupported());
        }
        for (key, value) in params {
            let key = key.canonical_text();
            if media::plugin_state_parameter(&key).is_none() {
                continue;
            }
            // An unqualified insert can resolve differently in each inventory.
            // The state declaration does not establish which backend will load it.
            let (format, selector) = format.zip(selector).ok_or_else(unsupported)?;
            let Some(HostOwnedParameter::State(encoding)) =
                classify_host_parameter(format, &key).map_err(|_| invalid_state())?
            else {
                return Err(unsupported());
            };
            let Value::Text(text) = value else {
                return Err(invalid_state());
            };
            if text.trim().is_empty() {
                return Err(invalid_state());
            }
            let context = PluginStateContext::new(format, Some(selector), preset);
            match encoding {
                HostStateEncoding::File => {
                    let path = source_dir.join(portable_path(text)?);
                    let index = self
                        .try_copy(path, Format::PluginState, &[])?
                        .ok_or_else(asset_refusal)?;
                    let (name, bytes) = &self.files[index];
                    validate(bytes, &context, &mut self.state_bytes_checked)?;
                    *text = self.copy_root(name);
                }
                HostStateEncoding::Hex => {
                    let bytes = oc_engine::render_cache::decode_plugin_state_hex(
                        context.format_label(),
                        text,
                    )
                    .map_err(|_| invalid_state())?;
                    validate(&bytes, &context, &mut self.state_bytes_checked)?;
                }
                HostStateEncoding::ImportedVst3Resource => return Err(unsupported()),
            }
        }
        Ok(())
    }
}

fn portable_selector(selector: &str) -> bool {
    let selector = selector.trim();
    !selector.is_empty()
        && !selector.contains(['/', '\\'])
        && !selector.chars().any(char::is_control)
        && !matches!(selector.as_bytes(), [letter, b':', ..] if letter.is_ascii_alphabetic())
}

fn validate(
    bytes: &[u8],
    context: &PluginStateContext<'_>,
    bytes_checked: &mut usize,
) -> Result<(), Issue> {
    // Multiple devices can reference one copied file. Bound validation work
    // even when package bytes are deduplicated.
    *bytes_checked = bytes_checked
        .checked_add(bytes.len())
        .filter(|total| *total <= MAX_TOTAL_BYTES)
        .ok_or_else(asset_refusal)?;
    oc_host::validate_plugin_state_offline(bytes, context).map_err(|_| invalid_state())
}

fn invalid_state() -> Issue {
    Issue::refusal(
        "clip.external_plugin_state",
        "Saved plugin state is malformed or does not match the declared plugin and format.",
    )
}

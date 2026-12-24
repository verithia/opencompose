//! Typed arguments for the device preset library.

use schemars::JsonSchema;
use serde::Deserialize;

use crate::tool_registry::ToolId;
use crate::tool_registry::arguments::ToolArguments;

#[derive(Debug, Deserialize, JsonSchema)]
/// List mixer insert presets, or choose device builtin.open_synth for paged factory and profile user patch discovery. For OpenSynth, filter by source and query, then pass a listed factory id to get a portable authored preset declaration. User patches return metadata and desktop loading guidance.
pub struct DevicePresetsListArgs {
    #[schemars(description = "Optional device id from devices_catalog; omit to list every device")]
    pub device: Option<String>,
    #[schemars(description = "OpenSynth only: exact preset id from a listing")]
    pub id: Option<String>,
    #[schemars(description = "OpenSynth only: case-insensitive name/category search")]
    pub query: Option<String>,
    #[schemars(description = "OpenSynth only: factory, user or all (default all)")]
    pub source: Option<String>,
    #[schemars(description = "OpenSynth listing offset from next_offset")]
    pub offset: Option<usize>,
    #[schemars(description = "OpenSynth page length, 1 to 24 (default 12)")]
    pub limit: Option<usize>,
}

impl ToolArguments for DevicePresetsListArgs {
    const ID: ToolId = ToolId::DevicePresetsList;
    const FIELD_ORDER: &'static [&'static str] =
        &["device", "id", "query", "source", "offset", "limit"];
}

#[derive(Debug, Deserialize, JsonSchema)]
/// Apply a device preset to the effect insert at index on target, as one undo entry. The preset must belong to the device the insert holds: a preset for another device is refused with the same sentence the apply_device_preset command returns. An unknown preset id is refused by name. Use device_presets_list for ids and devices_catalog for the insert's device.
pub struct DevicePresetApplyArgs {
    #[schemars(description = "Preset id from device_presets_list")]
    pub id: String,
    #[schemars(description = "track:N | bus:name | master | preset:name")]
    pub target: String,
    #[schemars(description = "Effect index in the target's chain")]
    pub effect_index: usize,
    #[schemars(
        description = "Device id the effect insert holds; a preset for another device is refused"
    )]
    pub device: String,
}

impl ToolArguments for DevicePresetApplyArgs {
    const ID: ToolId = ToolId::DevicePresetApply;
    const FIELD_ORDER: &'static [&'static str] = &["id", "target", "effect_index", "device"];
}

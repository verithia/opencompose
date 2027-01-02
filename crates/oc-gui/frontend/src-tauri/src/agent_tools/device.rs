//! Typed arguments for the device preset library.

use schemars::JsonSchema;
use serde::Deserialize;

use crate::tool_registry::ToolId;
use crate::tool_registry::arguments::ToolArguments;

#[derive(Debug, Deserialize, JsonSchema)]
/// List mixer insert presets or OpenSynth patches with search, tag/source filtering, and paging. Pass an exact id to inspect full parameters (or an OpenSynth authored declaration); omit id for bounded summaries.
pub struct DevicePresetsListArgs {
    #[schemars(
        description = "Optional device id from devices_catalog or builtin.open_synth; omit to search across all mixer devices"
    )]
    pub device: Option<String>,
    #[schemars(description = "Exact preset id from a listing to fetch full parameters or source")]
    pub id: Option<String>,
    #[schemars(description = "Case-insensitive name, category, tag or intent search")]
    pub query: Option<String>,
    #[schemars(description = "Role or character tag filter (e.g. vocal, plate, send, warm)")]
    pub tag: Option<String>,
    #[schemars(description = "Filter by preset origin: factory, user or all (default all)")]
    pub source: Option<String>,
    #[schemars(description = "Listing offset from next_offset")]
    pub offset: Option<usize>,
    #[schemars(
        description = "Page length: 1 to 64 for mixer devices (default 24), 1 to 24 for builtin.open_synth (default 12)"
    )]
    pub limit: Option<usize>,
}

impl ToolArguments for DevicePresetsListArgs {
    const ID: ToolId = ToolId::DevicePresetsList;
    const FIELD_ORDER: &'static [&'static str] =
        &["device", "id", "query", "tag", "source", "offset", "limit"];
}

#[derive(Debug, Deserialize, JsonSchema)]
/// Apply a device preset to the effect insert at index on target, as one undo entry. The preset must belong to the device the insert holds: a preset for another device is refused with the same sentence the apply_device_preset command returns. Set lock_mix true on 100% wet send returns to keep existing wet/dry controls untouched. An unknown preset id is refused by name. Use device_presets_list for ids and devices_catalog for the insert's device.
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
    #[schemars(
        description = "When true, preserve existing wet/dry balance (mix, dry_gain, wet_gain) on the insert"
    )]
    pub lock_mix: Option<bool>,
}

impl ToolArguments for DevicePresetApplyArgs {
    const ID: ToolId = ToolId::DevicePresetApply;
    const FIELD_ORDER: &'static [&'static str] =
        &["id", "target", "effect_index", "device", "lock_mix"];
}

import { invoke } from "@tauri-apps/api/core";
import type { ProjectSnapshot } from "../types/project";
import { associateEditAuthored, type EditReply } from "./clipReply";
import type { ClipBase, ClipEditTarget } from "./projectApi";

export type InstrumentSources = {
  plugins: { id: string; format: string; vendor: string; name: string }[];
  programs: { program: number; name: string }[];
  inventory_stamp: number | null;
  plugin_inventory: "ready" | "unavailable" | "incomplete";
};

export type InstrumentSource =
  | { kind: "reuse"; preset_id: number }
  | { kind: "synth" | "kit" }
  | { kind: "soundfont"; program: number }
  | { kind: "plugin"; format: string; plugin_id: string; inventory_stamp: number }
  | { kind: "external_project"; path: string; preset_name: string };

export type ReplacementStatus = "current" | "compatible" | "needs_mapping" | "incompatible" | "bound";

export type PadImpact = {
  pad: string;
  note: number | null;
  reason: { kind: "missing" } | { kind: "note_changed"; to_note: number | null };
  note_count: number;
};

export type ReplacementImpact = {
  status: ReplacementStatus;
  reason: string | null;
  affected_notes: number;
  used_pads: string[];
  mismatched_pads: PadImpact[];
  target_pads: string[];
  family_change: boolean;
  has_aux_outputs: boolean;
  has_aux_effects: boolean;
  has_automation: boolean;
  has_control_links: boolean;
  has_incoming_sidechains: boolean;
};

export type ProjectPresetSummary = {
  id: number;
  name: string;
  kind: "device" | "kit";
  detail: string;
  effect_count: number;
  use_count: number;
  impact: ReplacementImpact;
};

export type PresetReplacementInspection = {
  base: ClipBase;
  instrument_name: string;
  current_preset_id: number;
  presets: ProjectPresetSummary[];
  create_device_impact: ReplacementImpact;
  create_kit_impact: ReplacementImpact;
};

export type ExternalAsset = { field: string; path: string; exists: boolean };
export type ExternalPreset = {
  name: string;
  kind: "device" | "kit";
  detail: string;
  effect_count: number;
  assets: ExternalAsset[];
  missing_assets: string[];
};
export type ExternalProjectCatalog = {
  project_name: string;
  path: string;
  presets: ExternalPreset[];
};

export type ManagePresetAction =
  | { kind: "create"; name: string; source: string; program?: number; plugin?: string; file?: string }
  | { kind: "rename"; preset_id: number; name: string }
  | { kind: "duplicate"; preset_id: number; name?: string }
  | { kind: "delete"; preset_id: number };

export const instrumentSources = () => invoke<InstrumentSources>("clip_instrument_sources");
export const inspectPresetReplacement = (
  base: ClipBase,
  request: ClipEditTarget & { instrument_id: number },
) => invoke<PresetReplacementInspection>("clip_inspect_preset_replacement", { request: { base, ...request } });
export const externalProjectPresets = (path: string) =>
  invoke<ExternalProjectCatalog>("clip_external_project_presets", { path });
export const managePreset = (base: ClipBase, action: ManagePresetAction) =>
  invoke<EditReply>("clip_manage_preset", { request: { base, action } });

export const addInstrument = (base: ClipBase, target: ClipEditTarget, source: InstrumentSource) =>
  invoke<EditReply>("clip_add_instrument", { request: { base, ...target, source } });

export type PresetChange = ClipEditTarget & {
  instrument_id: number;
  from_preset_id: number;
  preset_id?: number;
  source?: InstrumentSource;
  pad_map?: Record<string, string>;
};
// A successful occurrence edit may allocate new event IDs. Only the returned
// authored object proves that declaration order and chord membership survive.
const presetOccurrences = new WeakMap<NonNullable<ProjectSnapshot["authored"]>, PresetChange>();
export const presetOccurrence = (source: ProjectSnapshot["authored"]) => source && presetOccurrences.get(source);

export async function replacePreset(base: ClipBase, change: PresetChange): Promise<EditReply> {
  const snapshot = await invoke<EditReply>("clip_replace_preset", { request: { base, ...change } });
  if (change.scope === "occurrence") associateEditAuthored(snapshot, authored => presetOccurrences.set(authored, change));
  return snapshot;
}

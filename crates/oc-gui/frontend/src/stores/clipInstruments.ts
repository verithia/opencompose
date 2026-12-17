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
  | { kind: "plugin"; format: string; plugin_id: string; inventory_stamp: number };

export const instrumentSources = () => invoke<InstrumentSources>("clip_instrument_sources");
export const addInstrument = (base: ClipBase, target: ClipEditTarget, source: InstrumentSource) =>
  invoke<EditReply>("clip_add_instrument", { request: { base, ...target, source } });

type PresetChange = ClipEditTarget & {
  instrument_id: number; from_preset_id: number; preset_id: number;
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

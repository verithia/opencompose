import { invoke } from "@tauri-apps/api/core";
import type { ProjectSnapshot } from "../types/project";
import type { ClipBase, ClipScope } from "./projectApi";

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
export const addInstrument = (base: ClipBase, placement: number, clip: number, scope: ClipScope, source: InstrumentSource) =>
  invoke<ProjectSnapshot>("clip_add_instrument", { request: { base, placement_id: placement, clip_id: clip, scope, source } });

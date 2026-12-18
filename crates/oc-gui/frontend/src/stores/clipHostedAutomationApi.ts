import { invoke } from "@tauri-apps/api/core";
import type { TimeRange } from "../types/project";
import type { EditReply } from "./clipReply";
import type { InsertAutomationControls, NativePluginTouch } from "./pluginApi";
import type { ClipBase } from "./projectApi";

export type ClipHostedControlTarget = {
  base: ClipBase;
  placement_id: number;
  clip_id: number;
  instrument_id: number;
};

export type ClipHostedControl = { id: number; label: string };
export type ClipHostedControlCatalogue = { preset: string; listed: boolean; controls: ClipHostedControl[] };
export type AuthoredInsert =
  | ({ kind: "clip"; preset_id: number; output_id?: number; effect_id: number } & Omit<ClipHostedControlTarget, "base">)
  | { kind: "bus"; bus_id: number; effect_id: number }
  | { kind: "master"; effect_id: number };

export const openAuthoredInsertAutomationControls = (base: ClipBase, insert: AuthoredInsert, editor: boolean) => {
  if (insert.kind === "clip") {
    const { kind, preset_id, output_id, effect_id, ...target } = insert;
    return invoke<InsertAutomationControls>("open_insert_automation_controls", {
      editor, authored: { kind, target: { ...target, base }, preset_id, effect_id,
        ...(output_id === undefined ? {} : { output_id }) },
    });
  }
  return invoke<InsertAutomationControls>("open_insert_automation_controls", {
    editor, authored: { ...insert, base },
  });
};

export const clipHostedAutomationControls = (target: ClipHostedControlTarget) =>
  invoke<ClipHostedControlCatalogue>("clip_hosted_automation_controls", { target });

export const createClipHostedAutomation = (target: ClipHostedControlTarget, parameter_id: number, range: TimeRange,
  touch?: NativePluginTouch, expected_label?: string) =>
  invoke<EditReply>("create_clip_hosted_automation", { request: { target, parameter_id, range, touch, ...(expected_label === undefined ? {} : { expected_label }) } });

/**
 * Value ranges of authored automation targets, from the schema that owns
 * them: mixer level and pan from the clip control ranges, hosted plug-in
 * parameters from their normalized domain. A built-in parameter whose range
 * depends on the device in its chain returns nothing, and the caller keeps
 * the values the lane already carries.
 */
import { CLIP_CONTROLS } from "../data/clipControls.gen";
import type { AuthoredAutomationValue } from "../stores/projectApi";

export interface ValueBounds {
  min: number;
  max: number;
}

type Control = "Vol" | "Pan" | { To: { destination: string } };
type Target =
  | { ClipMix: { control: Control } }
  | { BusMix: { control: Control } }
  | { MasterMix: { control: "Vol" } }
  | Record<string, { parameter?: { Hosted?: unknown } | { SchemaPath?: unknown } }>;

type Kind = "vol" | "send" | "pan" | "hosted";

function kind(target: unknown): Kind | undefined {
  if (!target || typeof target !== "object") return;
  const [[variant, body]] = Object.entries(target as Target) as [string, Record<string, unknown>][];
  if (!body || typeof body !== "object") return;
  if (variant === "MasterMix") return "vol";
  if (variant === "ClipMix" || variant === "BusMix") {
    const control = body.control;
    return control === "Pan" ? "pan" : control === "Vol" ? "vol"
      : control && typeof control === "object" && "To" in control ? "send" : undefined;
  }
  const parameter = body.parameter;
  return parameter && typeof parameter === "object" && "Hosted" in parameter ? "hosted" : undefined;
}

/** The bounds a value of this shape may take at `target`, if the schema knows them. */
export function automationValueBounds(target: unknown, value: AuthoredAutomationValue): ValueBounds | undefined {
  const at = kind(target);
  if (!at) return;
  if ("Level" in value) {
    const level = value.Level;
    if (level !== "Silence" && "Percent" in level) {
      return { min: 0, max: at === "hosted" ? 100 : Infinity };
    }
    if (at === "hosted") return;
    const range = at === "send" ? CLIP_CONTROLS.sendLevelDb : CLIP_CONTROLS.outputGainDb;
    return { min: range.min, max: range.max };
  }
  if ("Number" in value) {
    if (at === "pan") return { min: CLIP_CONTROLS.pan.min, max: CLIP_CONTROLS.pan.max };
    if (at === "hosted") return { min: 0, max: 1 };
  }
}

/** Keep a pointer-chosen value inside the bounds, without moving an authored
 * value that already lies outside them. */
export function clampToBounds(value: number, bounds: ValueBounds | undefined, authored?: number): number {
  if (!bounds) return value;
  const low = authored !== undefined && Number.isFinite(authored) ? Math.min(bounds.min, authored) : bounds.min;
  const high = authored !== undefined && Number.isFinite(authored) ? Math.max(bounds.max, authored) : bounds.max;
  return Math.min(high, Math.max(low, value));
}

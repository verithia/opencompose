import { formatParameterValue } from "../utils/parameterUnits";
import { paramValueToRawString } from "../utils/authoredAdapters";
import type { UnitId } from "../data/units.gen";
import { For, Show, createMemo, createSignal } from "solid-js";
import type { ParamValue, PresetDef } from "../types/project";
import type { ResolvedSynthFxSlot } from "../stores/trackApi";
import { Dropdown } from "./Dropdown";
import { useTooltip } from "./Tooltip";
import { SYNTH_CATALOG } from "../data/synthCatalog";
import type { SynthControl } from "../data/synthCatalog.gen";
import { synthOptionLabel } from "../utils/synthOptionLabel";
import { i18n, type I18nKey } from "../stores/i18n";

export type FxKind = string;

interface ParamSpec {
  key: string;
  label: string;
  min: number;
  max: number;
  step: number;
  fallback: number;
  unit: UnitId;
  control: SynthControl;
  /** Discrete choices render a select instead of a range slider. */
  choices?: { value: number; label: string; rawLabel: string }[];
}

interface FileParamSpec {
  key: string;
  label: string;
}

export interface FxModule {
  /** Project parameter index (1-based, matching `fx.N.*`). */
  index: number;
  kind: FxKind;
  enabled: boolean;
  /** Every non-type/enabled `fx.N.<field>` key, kept as raw text. */
  fields: [string, string][];
}

// The rack's module list and per-module controls come from the parameter
// catalog; the extra nine modules are rack-ready but have no editor controls.
const FX_TYPES = SYNTH_CATALOG.fxTypes.map((entry) => ({ id: entry.id, label: entry.label }));

export const effectLabel = (kind: FxKind) =>
  synthOptionLabel(FX_TYPES.find(entry => entry.id === kind)?.label ?? kind);

function catalogSpecs(kind: FxKind): ParamSpec[] {
  const entry = SYNTH_CATALOG.fxTypes.find((fx) => fx.id === kind);
  if (!entry) return [];
  return entry.params
    .filter((param) => param.control !== "none")
    .map((param) => ({
      key: param.key,
      label: i18n.t(param.label as I18nKey),
      min: param.min,
      max: param.max,
      step: param.step,
      fallback: param.default,
      unit: param.unit,
      control: param.control,
      choices: param.options.length > 0
        ? param.options.map((option) => ({ value: option.id, label: synthOptionLabel(option.label), rawLabel: option.label }))
        : undefined,
    }));
}

function fileSpecs(kind: FxKind): FileParamSpec[] {
  const entry = SYNTH_CATALOG.fxTypes.find((fx) => fx.id === kind);
  if (!entry) return [];
  return entry.params
    .filter((param) => param.kind === "string")
    .map((param) => ({
      key: param.key,
      label: i18n.t(param.label as I18nKey),
    }));
}

function paramText(value: ParamValue): string {
  if ("String" in value) return value.String;
  if ("Array" in value) return value.Array.join(", ");
  if ("Number" in value) return String(value.Number);
  if ("Db" in value) return String(value.Db);
  if ("Percentage" in value) return String(value.Percentage);
  if ("Frequency" in value) return String(value.Frequency);
  if ("Cents" in value) return String(value.Cents);
  if ("Time" in value) return String(value.Time);
  if ("Bool" in value) return value.Bool ? "1" : "0";
  return "";
}

/** Preserve authored units and JSON string quoting across rack rebuilds. */
function rackFieldText(value: ParamValue): string {
  return paramValueToRawString(value);
}

function numberFromParam(
  value: ParamValue | undefined,
  fallback: number,
  spec?: Pick<ParamSpec, "min" | "max" | "unit" | "choices">,
): number {
  if (!value) return fallback;
  if ("Bool" in value) return value.Bool ? 1 : 0;
  if ("Time" in value && spec?.unit === "ms") {
    return Number.isFinite(value.Time) ? value.Time * 1000 : fallback;
  }
  if ("Cents" in value && spec?.unit === "st") {
    return Number.isFinite(value.Cents) ? value.Cents / 100 : fallback;
  }
  if ("Percentage" in value && spec && (spec.unit === "fraction" || (spec.unit === "none" && spec.min === 0 && spec.max === 1))) {
    const pct = value.Percentage;
    if (Number.isFinite(pct) && pct >= 0 && pct <= 100) {
      return spec.min + (pct / 100) * (spec.max - spec.min);
    }
  }
  if ("String" in value) {
    const parsed = Number.parseFloat(value.String);
    if (Number.isFinite(parsed)) return parsed;
    const choices = spec?.choices;
    if (choices && choices.length > 0) {
      const trimmed = value.String.trim().toLowerCase();
      const exact = choices.find((choice) =>
        choice.rawLabel.toLowerCase() === trimmed || choice.label.toLowerCase() === trimmed,
      );
      if (exact) return exact.value;
      const normalize = (text: string) => text.trim().toLowerCase().replaceAll(/[\s_-]+/g, "");
      const needle = normalize(value.String);
      const fuzzy = choices.find((choice) =>
        normalize(choice.rawLabel) === needle || normalize(choice.label) === needle,
      );
      if (fuzzy) return fuzzy.value;
    }
    return fallback;
  }
  const parsed = Number.parseFloat(paramText(value));
  return Number.isFinite(parsed) ? parsed : fallback;
}

function kindFromParam(value: ParamValue | undefined): FxKind {
  if (!value) return "drive";
  if ("String" in value) {
    const trimmed = value.String.trim();
    const numeric = Number(trimmed);
    if (trimmed !== "" && Number.isInteger(numeric) && SYNTH_CATALOG.fxTypes[numeric]) {
      return SYNTH_CATALOG.fxTypes[numeric].id;
    }
    const normalized = trimmed.toLowerCase().replaceAll(/[ _-]/g, "");
    const named = FX_TYPES.find((entry) =>
      entry.id === normalized || entry.label.toLowerCase().replaceAll(/[ _-]/g, "") === normalized
    );
    if (named) return named.id;
    if (normalized === "eq" || normalized === "equalizer") return "eq3";
    if (normalized === "comp") return "compressor";
    if (normalized === "overdrive") return "drive";
    if (normalized === "dist" || normalized === "saturation" || normalized === "saturator") return "distortion";
    if (normalized === "echo") return "delay";
    if (normalized === "verb") return "reverb";
    if (normalized === "dimension") return "hyperd";
    if (normalized === "convolution" || normalized === "ir") return "conv";
    if (normalized === "mbcomp" || normalized === "multibandcomp") return "multiband";
    return "drive";
  }
  const index = Math.round(numberFromParam(value, 0));
  return SYNTH_CATALOG.fxTypes[index]?.id ?? "drive";
}

function defaultFields(kind: FxKind): [string, string][] {
  return catalogSpecs(kind).map((spec): [string, string] => [spec.key, String(spec.fallback)]);
}

/** True when a preset loads base synth state from an external file or origin. */
export function hasInheritedSynthState(preset: PresetDef): boolean {
  if (preset.state?.trim()) return true;
  if (preset.create_from) return true;
  return preset.params.some(([key, value]) =>
    (key === "open_synth_state_file" || key === "serum_file")
    && "String" in value && value.String.trim().length > 0,
  );
}

/**
 * True when authored `fx.*` keys fully specify the rack without relying on
 * inherited state-file slots (no inherited state, explicit `fx.count: 0`, or
 * explicit `fx.count` with every active slot typed).
 */
export function hasExplicitFxRack(preset: PresetDef): boolean {
  if (!hasInheritedSynthState(preset)) return true;
  const countEntry = preset.params.findLast(([key]) => key === "fx.count");
  if (!countEntry) return false;
  const count = Math.round(numberFromParam(countEntry[1], -1));
  if (count === 0) return true;
  if (count < 0) return false;
  for (let slot = 1; slot <= count; slot += 1) {
    const hasType = preset.params.some(([key]) => {
      const match = /^fx\.(\d+)\.type$/.exec(key);
      return match !== null && Number(match[1]) === slot;
    });
    if (!hasType) return false;
  }
  return true;
}

/**
 * Effective rack modules: uses authored `fx.*` keys when explicit, or merges
 * the backend-resolved inherited slots with live authored overrides (preserving
 * raw authored units such as `0.375s` and `50%`). Returns `[]` while an
 * inherited rack is unresolved so untyped overrides never masquerade as Drive.
 */
export function resolveFxModules(
  preset: PresetDef,
  resolvedRack?: readonly ResolvedSynthFxSlot[] | null,
): FxModule[] {
  if (hasExplicitFxRack(preset)) return readModules(preset);
  if (!resolvedRack) return [];
  const authoredBySlot = new Map<number, Map<string, ParamValue>>();
  for (const [key, value] of preset.params) {
    const match = /^fx\.(\d+)\.(.+)$/.exec(key);
    if (!match) continue;
    const slot = Number(match[1]);
    const field = match[2];
    let map = authoredBySlot.get(slot);
    if (!map) {
      map = new Map();
      authoredBySlot.set(slot, map);
    }
    map.set(field, value);
  }
  return resolvedRack.map((slot) => {
    const authored = authoredBySlot.get(slot.index);
    const mergedFields = new Map<string, string>();
    for (const [field, value] of slot.params) {
      mergedFields.set(field, rackFieldText(value));
    }
    if (authored) {
      for (const [field, value] of authored) {
        if (field === "type" || field === "enabled") continue;
        mergedFields.set(field, rackFieldText(value));
      }
    }
    const authoredEnabled = authored?.get("enabled");
    return {
      index: slot.index,
      kind: slot.kind,
      enabled: authoredEnabled !== undefined ? numberFromParam(authoredEnabled, 1) >= 0.5 : slot.enabled,
      fields: [...mergedFields.entries()],
    };
  });
}

export function readModules(preset: PresetDef): FxModule[] {
  const countEntry = preset.params.findLast(([key]) => key === "fx.count");
  const declaredCount = countEntry
    ? Math.max(0, Math.min(16, Math.round(numberFromParam(countEntry[1], 16))))
    : 16;
  if (declaredCount === 0) return [];
  const slots = new Map<number, { type?: ParamValue; enabled?: ParamValue; fields: Map<string, string> }>();
  for (const [key, value] of preset.params) {
    const match = /^fx\.(\d+)\.(.+)$/.exec(key);
    if (!match) continue;
    const index = Number(match[1]);
    const field = match[2];
    if (!Number.isInteger(index) || index < 1 || index > declaredCount || !field) continue;
    let slot = slots.get(index);
    if (!slot) {
      slot = { fields: new Map() };
      slots.set(index, slot);
    }
    if (field === "type") slot.type = value;
    else if (field === "enabled") slot.enabled = value;
    else slot.fields.set(field, rackFieldText(value));
  }
  return [...slots.entries()]
    .filter(([, slot]) => slot.type !== undefined)
    .sort(([left], [right]) => left - right)
    .map(([index, slot]) => ({
      index,
      kind: kindFromParam(slot.type),
      enabled: slot.enabled === undefined ? true : numberFromParam(slot.enabled, 1) >= 0.5,
      fields: [...slot.fields.entries()],
    }));
}

/**
 * Rebuild the whole rack as one batch. Deleting every prior `fx.N.*` key before
 * writing the new slots keeps removed/reordered modules from leaving orphans.
 */
function rackParams(
  current: FxModule[],
  next: FxModule[],
  preset?: PresetDef,
): [string, string | null][] {
  const deleted = new Set<string>();
  const params: [string, string | null][] = [];
  const markDelete = (key: string) => {
    if (deleted.has(key)) return;
    deleted.add(key);
    params.push([key, null]);
  };
  for (const module of current) {
    markDelete(`fx.${module.index}.type`);
    markDelete(`fx.${module.index}.enabled`);
    for (const [field] of module.fields) {
      markDelete(`fx.${module.index}.${field}`);
    }
  }
  if (preset) {
    for (const [key] of preset.params) {
      if (/^fx\.\d+\./.test(key)) markDelete(key);
    }
  }
  next.forEach((module, position) => {
    const index = position + 1;
    params.push([`fx.${index}.type`, module.kind]);
    params.push([`fx.${index}.enabled`, module.enabled ? "1" : "0"]);
    const fields = module.fields.length > 0 ? module.fields : defaultFields(module.kind);
    for (const [field, value] of fields) {
      params.push([`fx.${index}.${field}`, value]);
    }
  });
  // Explicit count lets an empty rack clear FX imported from a preset.
  params.push(["fx.count", String(next.length)]);
  return params;
}

function displayValue(spec: ParamSpec, value: number): string {
  return formatParameterValue(value, spec.step, spec.unit);
}

function displayParam(spec: ParamSpec, value: number): string {
  const choice = spec.choices?.find((entry) => entry.value === Math.round(value));
  return choice?.label ?? displayValue(spec, value);
}

/** Wide-range positive frequency sliders use logarithmic travel so low/mid cutoffs are playable. */
function usesLogSlider(spec: ParamSpec): boolean {
  return spec.unit === "Hz" && spec.min > 0 && spec.max / spec.min >= 10;
}

function sliderRatioFromValue(spec: ParamSpec, current: number): number {
  const clamped = Math.max(spec.min, Math.min(spec.max, current));
  if (usesLogSlider(spec)) {
    return Math.log(clamped / spec.min) / Math.log(spec.max / spec.min);
  }
  const span = spec.max - spec.min;
  return span > 0 ? (clamped - spec.min) / span : 0;
}

function valueFromSliderRatio(spec: ParamSpec, ratio: number): number {
  const t = Math.max(0, Math.min(1, ratio));
  if (usesLogSlider(spec)) {
    const raw = spec.min * Math.pow(spec.max / spec.min, t);
    return Math.min(spec.max, Math.max(spec.min, Math.round(raw * 10) / 10));
  }
  return spec.min + t * (spec.max - spec.min);
}

function sliderFillPercent(spec: ParamSpec, current: number): string {
  const ratio = sliderRatioFromValue(spec, current);
  return `${Math.round(ratio * 1000) / 10}%`;
}

/** Curated single-module FX presets targeting only `fx.<slot>.*` without touching oscillators or sibling slots. */
const MODULE_PRESETS: Record<string, { id: string; label: string; params: Record<string, number> }[]> = {
  reverb: [
    { id: "tight-room", label: "Tight Room", params: { size: 0.28, damp: 0.55, predelay: 0.01, width: 0.75, mix: 0.22 } },
    { id: "bright-plate", label: "Bright Plate", params: { size: 0.55, damp: 0.25, predelay: 0.028, width: 1.0, mix: 0.26 } },
    { id: "lush-hall", label: "Lush Hall", params: { size: 0.82, damp: 0.42, predelay: 0.04, width: 1.0, mix: 0.34 } },
  ],
  delay: [
    { id: "slap", label: "Slapback", params: { time: 0.11, feedback: 0.18, tone: 0.45, mix: 0.22 } },
    { id: "stereo-echo", label: "Stereo Echo", params: { time: 0.375, feedback: 0.42, tone: 0.55, mix: 0.28 } },
    { id: "dub-wash", label: "Dub Wash", params: { time: 0.5, feedback: 0.68, tone: 0.35, mix: 0.36 } },
  ],
  chorus: [
    { id: "subtle", label: "Subtle Polish", params: { rate: 0.45, depth: 0.22, feedback: 0.08, mix: 0.25 } },
    { id: "ensemble", label: "Rich Ensemble", params: { rate: 0.9, depth: 0.55, feedback: 0.22, mix: 0.45 } },
  ],
  distortion: [
    { id: "warm-drive", label: "Warm Drive", params: { drive: 0.35, tone: 0.45, mix: 0.7 } },
    { id: "heavy-fuzz", label: "Heavy Fuzz", params: { drive: 0.82, tone: 0.65, mix: 0.9 } },
  ],
  drive: [
    { id: "gentle", label: "Gentle Saturation", params: { drive: 0.25, tone: 0.6, mix: 0.6 } },
    { id: "pushed", label: "Pushed Overdrive", params: { drive: 0.72, tone: 0.5, mix: 1.0 } },
  ],
  phaser: [
    { id: "warm-swirl", label: "Warm Swirl", params: { rate: 0.4, depth: 0.6, feedback: 0.35, mix: 0.45 } },
    { id: "jet", label: "Resonant Jet", params: { rate: 0.85, depth: 0.88, feedback: 0.72, mix: 0.65 } },
  ],
  flanger: [
    { id: "glass", label: "Glassy Motion", params: { rate: 0.3, depth: 0.35, feedback: 0.3, mix: 0.3 } },
    { id: "jet", label: "Jet Sweep", params: { rate: 0.2, depth: 0.75, feedback: 0.72, mix: 0.5 } },
  ],
  filter: [
    { id: "warm-lp", label: "Warm Low-Pass", params: { cutoff: 1400, resonance: 0.25, mix: 1.0 } },
    { id: "bright-hp", label: "Clean High-Pass", params: { cutoff: 180, resonance: 0.1, mix: 1.0 } },
  ],
};

/** Count active modulation routes targeting `fxmod` destinations in `preset`. */
function countFxModRoutes(preset: PresetDef): number {
  let count = 0;
  for (const [key, value] of preset.params) {
    if (!/^mod\.\d+\.dest$/.test(key)) continue;
    const text = paramText(value).toLowerCase();
    if (text.includes("fx") || text.includes("delay") || text.includes("reverb") || text.includes("filter")) {
      count += 1;
    }
  }
  return count;
}

export function SynthFxEditor(props: {
  preset: PresetDef;
  setParams: (params: [string, string | null][], replaceSynth?: boolean) => Promise<string | null>;
  onError?: (message: string, key?: I18nKey) => void;
  resolvedRack?: readonly ResolvedSynthFxSlot[] | null;
  rackState?: "ready" | "loading" | "error";
}) {
  const [newType, setNewType] = createSignal<FxKind>("drive");
  const [drafts, setDrafts] = createSignal<Record<string, number>>({});
  const [typeChangeNote, setTypeChangeNote] = createSignal<string | null>(null);
  const draftVersions = new Map<string, number>();
  const touchDraft = (key: string) => {
    const next = (draftVersions.get(key) ?? 0) + 1;
    draftVersions.set(key, next);
    return next;
  };
  const rackLocked = () => props.rackState === "loading" || props.rackState === "error";
  const modules = createMemo(() => resolveFxModules(props.preset, props.resolvedRack));
  const rawValues = createMemo(() => {
    const map = new Map<string, ParamValue>();
    if (!hasExplicitFxRack(props.preset) && props.resolvedRack) {
      for (const slot of props.resolvedRack) {
        for (const [field, val] of slot.params) {
          map.set(`fx.${slot.index}.${field}`, val);
        }
      }
    }
    for (const [key, value] of props.preset.params) {
      const match = /^fx\.0*(\d+)\.(.+)$/.exec(key);
      if (match) map.set(`fx.${Number(match[1])}.${match[2]}`, value);
      else if (key.startsWith("fx.")) map.set(key, value);
    }
    return map;
  });
  const value = (key: string, spec: ParamSpec) =>
    drafts()[key] ?? numberFromParam(rawValues().get(key), spec.fallback, spec);
  const stringValue = (key: string): string | null => {
    const raw = rawValues().get(key);
    return raw && "String" in raw && raw.String.trim() ? raw.String : null;
  };
  const commitRack = async (next: FxModule[]) => {
    if (rackLocked()) return;
    await props.setParams(rackParams(modules(), next, props.preset));
    draftVersions.clear();
    setDrafts({});
  };
  const setEnabled = async (module: FxModule, enabled: boolean) => {
    if (rackLocked()) return;
    await props.setParams([[`fx.${module.index}.enabled`, enabled ? "1" : "0"]]);
  };
  /** Apply a single-module preset or default reset to `fx.<slot>.*` only, leaving oscillators, sibling slots, splits, and assets untouched. */
  const applyModulePreset = async (module: FxModule, presetId: string) => {
    if (rackLocked()) return;
    const updates: [string, string | null][] = [];
    if (presetId === "__default__") {
      for (const spec of catalogSpecs(module.kind)) {
        updates.push([`fx.${module.index}.${spec.key}`, String(spec.fallback)]);
      }
    } else {
      const choice = (MODULE_PRESETS[module.kind] ?? []).find((entry) => entry.id === presetId);
      if (!choice) return;
      for (const [field, val] of Object.entries(choice.params)) {
        updates.push([`fx.${module.index}.${field}`, String(val)]);
      }
    }
    if (updates.length === 0) return;
    const error = await props.setParams(updates);
    if (error) props.onError?.(error);
    draftVersions.clear();
    setDrafts({});
  };
  const setParam = async (module: FxModule, key: string, next: number) => {
    if (rackLocked()) return;
    const fullKey = `fx.${module.index}.${key}`;
    const version = touchDraft(fullKey);
    await props.setParams([[fullKey, String(next)]]);
    if (draftVersions.get(fullKey) !== version) return;
    setDrafts((current) => {
      if (!(fullKey in current)) return current;
      const copy = { ...current };
      delete copy[fullKey];
      return copy;
    });
  };
  const browseFile = async (module: FxModule, field: string) => {
    if (rackLocked()) return;
    try {
      const { open } = await import("@tauri-apps/plugin-dialog");
      const path = await open({
        multiple: false,
        filters: [{ name: i18n.t("synth.ui.audioFiles"), extensions: ["wav", "flac", "aiff", "aif"] }],
      });
      if (!path || Array.isArray(path)) return;
      const error = await props.setParams([[`fx.${module.index}.${field}`, JSON.stringify(path)]]);
      if (error) props.onError?.(error, "synth.ui.irFailure");
    } catch (error) {
      props.onError?.(String(error), "synth.ui.irFailure");
    }
  };
  const clearFile = async (module: FxModule, field: string) => {
    if (rackLocked()) return;
    const error = await props.setParams([[`fx.${module.index}.${field}`, null]]);
    if (error) props.onError?.(error, "synth.ui.irFailure");
  };
  const setDraft = (key: string, next: number) => {
    touchDraft(key);
    setDrafts((current) => ({ ...current, [key]: next }));
  };

  return (
    <section class="synth-fx-rack" aria-label={i18n.t("synth.ui.fxRack")}>
      <header class="synth-fx-rack-header">
        <div class="synth-fx-rack-title">
          <b>{i18n.t("synth.ui.fxRack")}</b>
        </div>
        <div class="synth-fx-add">
          <Dropdown
            label={i18n.t("synth.ui.fxType")}
            hideLabel
            class="synth-fx-type-picker"
            disabled={rackLocked()}
            value={newType()}
            options={FX_TYPES.map((entry) => ({ value: entry.id, label: synthOptionLabel(entry.label) }))}
            onSelect={(next) => setNewType(next)}
          />
          <button
            class="synth-fx-add-button"
            disabled={rackLocked()}
            onClick={() => void commitRack([
              ...modules(),
              { index: 0, kind: newType(), enabled: true, fields: defaultFields(newType()) },
            ])}
          >{i18n.t("synth.ui.fxAdd")}</button>
        </div>
      </header>
      <Show when={typeChangeNote()}>
        {(note) => (
          <div class="synth-fx-mod-warning" role="status" data-fx-mod-warning>
            <span>{note()}</span>
            <button type="button" onClick={() => setTypeChangeNote(null)}>×</button>
          </div>
        )}
      </Show>

      <Show
        when={modules().length > 0}
        fallback={
          <div class="synth-fx-empty">
            {props.rackState === "loading"
              ? i18n.t("synth.ui.loading")
              : props.rackState === "error"
                ? i18n.t("synth.ui.patchFailure")
                : i18n.t("synth.ui.fxEmpty")}
          </div>
        }
      >
        <div class="synth-fx-chain">
          <For each={modules()}>
            {(module, position) => (
              <article class="synth-fx-module" classList={{ bypassed: !module.enabled }}>
                <header>
                  <span class="synth-fx-module-index">{String(position() + 1).padStart(2, "0")}</span>
                  <Dropdown
                    label={i18n.t("synth.ui.fxModuleType", { n: position() + 1 })}
                    hideLabel
                    class="synth-fx-type"
                    disabled={rackLocked()}
                    value={module.kind}
                    options={FX_TYPES.map((entry) => ({ value: entry.id, label: synthOptionLabel(entry.label) }))}
                    onSelect={(kind) => {
                      if (kind !== module.kind) {
                        const modCount = countFxModRoutes(props.preset);
                        if (modCount > 0) {
                          setTypeChangeNote(
                            `Slot ${position() + 1} changed from ${effectLabel(module.kind)} to ${effectLabel(kind)}; verify ${modCount} modulation route(s) that target FX parameters.`,
                          );
                        }
                      }
                      const next = modules().map((entry, index) =>
                        index === position() ? { ...entry, kind, fields: defaultFields(kind) } : entry
                      );
                      void commitRack(next);
                    }}
                  />
                  <Show when={(MODULE_PRESETS[module.kind]?.length ?? 0) > 0 || catalogSpecs(module.kind).length > 0}>
                    <Dropdown
                      label={`Slot ${position() + 1} preset`}
                      hideLabel
                      class="synth-fx-module-preset"
                      disabled={rackLocked()}
                      value=""
                      triggerAttrs={{ "data-fx-module-preset": String(module.index) }}
                      options={[
                        { value: "", label: i18n.t("device.presets.section") },
                        ...(MODULE_PRESETS[module.kind] ?? []).map((entry) => ({
                          value: entry.id,
                          label: entry.label,
                        })),
                        { value: "__default__", label: "Reset module" },
                      ]}
                      onSelect={(presetId) => {
                        if (presetId) void applyModulePreset(module, String(presetId));
                      }}
                    />
                  </Show>
                  <label class="synth-fx-enable">
                    <input
                      type="checkbox"
                      checked={module.enabled}
                      disabled={rackLocked()}
                      aria-label={i18n.t("synth.ui.fxEnable", { name: effectLabel(module.kind) })}
                      onChange={(event) => void setEnabled(module, event.currentTarget.checked)}
                    />
                    <span>{i18n.t("synth.ui.fxEnabled")}</span>
                  </label>
                  <div class="synth-fx-module-actions">
                    <button
                      aria-label={i18n.t("synth.ui.fxUp")}
                      disabled={rackLocked() || position() === 0}
                      onClick={() => {
                        const next = [...modules()];
                        const target = next[position()];
                        next[position()] = next[position() - 1];
                        next[position() - 1] = target;
                        void commitRack(next);
                      }}
                    >↑</button>
                    <button
                      aria-label={i18n.t("synth.ui.fxDown")}
                      disabled={rackLocked() || position() === modules().length - 1}
                      onClick={() => {
                        const next = [...modules()];
                        const target = next[position()];
                        next[position()] = next[position() + 1];
                        next[position() + 1] = target;
                        void commitRack(next);
                      }}
                    >↓</button>
                    <button
                      aria-label={i18n.t("synth.ui.fxRemove")}
                      disabled={rackLocked()}
                      onClick={() => void commitRack(modules().filter((_, index) => index !== position()))}
                    >×</button>
                  </div>
                </header>
      <Show when={typeChangeNote()}>
        {(note) => (
          <div class="synth-fx-mod-warning" role="status" data-fx-mod-warning>
            <span>{note()}</span>
            <button type="button" onClick={() => setTypeChangeNote(null)}>×</button>
          </div>
        )}
      </Show>
                <Show when={catalogSpecs(module.kind).length === 0 && fileSpecs(module.kind).length === 0}>
                  <p class="synth-fx-note">{i18n.t("synth.ui.fxNoControls")}</p>
                </Show>
                <Show when={fileSpecs(module.kind).length > 0}>
                  <div class="synth-fx-files">
                    <For each={fileSpecs(module.kind)}>
                      {(spec) => {
                        const fullKey = `fx.${module.index}.${spec.key}`;
                        const currentPath = () => stringValue(fullKey);
                        const tip = useTooltip(() => currentPath() ?? i18n.t("synth.ui.builtinIr"));
                        return (
                          <div class="synth-fx-file-row" data-param={fullKey}>
                            <span class="synth-fx-file-label">{spec.label}</span>
                            <button
                              type="button"
                              class="synth-fx-file-browse"
                              disabled={rackLocked()}
                              aria-label={i18n.t("synth.ui.fxParam", { effect: effectLabel(module.kind), param: spec.label })}
                              onClick={() => void browseFile(module, spec.key)}
                            >
                              {i18n.t("synth.ui.loadIr")}
                            </button>
                            <span class="synth-fx-file-name" classList={{ empty: !currentPath() }} {...tip}>
                              {currentPath()?.split(/[\\/]/).pop() ?? i18n.t("synth.ui.builtinIr")}
                            </span>
                            <Show when={currentPath()}>
                              <button
                                type="button"
                                class="synth-fx-file-clear"
                                disabled={rackLocked()}
                                aria-label={i18n.t("synth.ui.clearIr")}
                                onClick={() => void clearFile(module, spec.key)}
                              >×</button>
                            </Show>
                          </div>
                        );
                      }}
                    </For>
                  </div>
                </Show>
                <div class="synth-fx-params">
                  <For each={catalogSpecs(module.kind)}>
                    {(spec) => {
                      const key = `${module.index}.${spec.key}`;
                      const current = () => value(`fx.${key}`, spec);
                      return (
                        <div
                          class="synth-fx-param"
                          classList={{ "is-select": !!spec.choices, "is-toggle": spec.control === "toggle" }}
                          data-param={`fx.${key}`}
                        >
                          <Show
                            when={spec.control === "toggle"}
                            fallback={
                              <>
                                <span>
                                  <em>{spec.label}</em>
                                  <Show when={!spec.choices}>
                                    <output>{displayParam(spec, current())}</output>
                                  </Show>
                                </span>
                                <Show
                                  when={spec.choices}
                                  fallback={
                                    <input
                                      type="range"
                                      disabled={rackLocked()}
                                      aria-label={i18n.t("synth.ui.fxParam", { effect: effectLabel(module.kind), param: spec.label })}
                                      min={usesLogSlider(spec) ? 0 : spec.min}
                                      max={usesLogSlider(spec) ? 1 : spec.max}
                                      step={usesLogSlider(spec) ? 0.001 : spec.step}
                                      value={usesLogSlider(spec) ? sliderRatioFromValue(spec, current()) : current()}
                                      style={{ "--slider-fill": sliderFillPercent(spec, current()) }}
                                      onInput={(event) => {
                                        const raw = Number(event.currentTarget.value);
                                        setDraft(`fx.${key}`, usesLogSlider(spec) ? valueFromSliderRatio(spec, raw) : raw);
                                      }}
                                      onChange={(event) => {
                                        const raw = Number(event.currentTarget.value);
                                        void setParam(module, spec.key, usesLogSlider(spec) ? valueFromSliderRatio(spec, raw) : raw);
                                      }}
                                      onDblClick={() => void setParam(module, spec.key, spec.fallback)}
                                    />
                                  }
                                >
                                  <Dropdown
                                    label={i18n.t("synth.ui.fxParam", { effect: effectLabel(module.kind), param: spec.label })}
                                    hideLabel
                                    class="synth-fx-select"
                                    disabled={rackLocked()}
                                    value={Math.round(current())}
                                    options={(spec.choices ?? []).map((choice) => ({ value: choice.value, label: choice.label }))}
                                    onSelect={(next) => void setParam(module, spec.key, next)}
                                  />
                                </Show>
                              </>
                            }
                          >
                            <label class="synth-fx-toggle">
                              <input
                                type="checkbox"
                                disabled={rackLocked()}
                                aria-label={i18n.t("synth.ui.fxParam", { effect: effectLabel(module.kind), param: spec.label })}
                                checked={current() >= 0.5}
                                onChange={(event) => void setParam(module, spec.key, event.currentTarget.checked ? 1 : 0)}
                              />
                              <span>{spec.label}</span>
                            </label>
                          </Show>
                        </div>
                      );
                    }}
                  </For>
                </div>
              </article>
            )}
          </For>
        </div>
      </Show>
    </section>
  );
}

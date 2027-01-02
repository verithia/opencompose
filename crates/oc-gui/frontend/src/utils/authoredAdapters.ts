/**
 * Pure adapters projecting authored `@preset`, `@kit`, `@bus`, and `@master`
 * definitions onto the typed UI shapes (`PresetDef`, `Effect`) consumed by
 * `PresetEditor`, `OpenSynthEditor`, `DrumKitPanel`, `EffectsRack`, and
 * `DevicePanel` without duplicating any editor widget.
 */
import type { Effect, EffectType, ParamValue, Pitch, PresetDef } from "../types/project";
import { DRUMKIT_PLUGIN } from "./drumkit";
import type { ClipEffect, Port } from "./clipMusic";
import { decodeExactDecimal, type WireDecimal } from "./clipRows";

type AuthoredLike = { project: unknown } | null | undefined;

type AuthoredValue =
  | { Number: number }
  | { Level: "Silence" | { Db: number } | { Percent: number } }
  | { Hertz: number }
  | { Kilohertz: number }
  | { Seconds: number | string | WireDecimal }
  | { Semitones: number }
  | { Cents: number }
  | { TruePeak: number }
  | { Bool: boolean }
  | { Symbol: string }
  | { Text: string }
  | { Array: number[] }
  | { Ratio: [number, number] };

type AuthoredParamIdentity = { SchemaPath?: string[]; Hosted?: { label?: string; id: number; name?: string } };

export interface AuthoredPresetRaw {
  id?: number;
  name: string;
  bend_range?: number | null;
  source: {
    Device?: {
      kind: string;
      plugin?: string | null;
      program?: number | null;
      file?: string | null;
      root_note?: Pitch | null;
    };
    Kit?: {
      max_voices?: number | null;
      pads: {
        name: string;
        note: Pitch;
        gain?: "Silence" | { Db: number } | { Percent: number } | null;
        decay?: number | string | WireDecimal | null;
        one_shot?: boolean | null;
        choke?: number | null;
      }[];
      layers?: {
        pad: string;
        low: number;
        high: number;
        sample: string;
      }[];
    };
  };
  create_from?: PresetDef["create_from"];
  state?: string | null;
  params?: [AuthoredParamIdentity, AuthoredValue][];
  effects?: { selector: Port; chain: ClipEffect[] }[];
}

export function authoredValueToParamValue(value: unknown): ParamValue | undefined {
  if (!value || typeof value !== "object") return undefined;
  const v = value as Record<string, unknown>;
  if (typeof v.Number === "number") return { Number: v.Number };
  if (typeof v.Bool === "boolean") return { Bool: v.Bool };
  if (typeof v.Hertz === "number") return { Frequency: v.Hertz };
  if (typeof v.Kilohertz === "number") return { Frequency: v.Kilohertz * 1000 };
  if (typeof v.Cents === "number") return { Cents: v.Cents };
  if (typeof v.Semitones === "number") return { Cents: v.Semitones * 100 };
  if (typeof v.TruePeak === "number") return { Db: v.TruePeak };
  if (typeof v.Symbol === "string") return { String: v.Symbol };
  if (typeof v.Text === "string") return { String: v.Text };
  if (v.Seconds !== undefined) {
    const num = decodeExactDecimal(v.Seconds);
    if (num !== undefined) return { Time: num };
  }
  if (Array.isArray(v.Array) && v.Array.every(n => typeof n === "number")) {
    return { Array: v.Array as number[] };
  }
  if (Array.isArray(v.Ratio) && v.Ratio.length === 2 && typeof v.Ratio[0] === "number" && typeof v.Ratio[1] === "number" && v.Ratio[1] > 0) {
    return { Number: v.Ratio[0] / v.Ratio[1] };
  }
  if (v.Level !== undefined) {
    if (v.Level === "Silence") return { Db: -120 };
    if (v.Level && typeof v.Level === "object") {
      const lv = v.Level as Record<string, unknown>;
      if (typeof lv.Db === "number") return { Db: lv.Db };
      if (typeof lv.Percent === "number") return { Percentage: lv.Percent };
    }
  }
  return undefined;
}

function keyName(key: AuthoredParamIdentity): string | undefined {
  if (Array.isArray(key.SchemaPath) && key.SchemaPath.length > 0) return key.SchemaPath.join(".");
  if (key.Hosted) {
    if (key.Hosted.label !== undefined && typeof key.Hosted.id === "number") {
      return `${JSON.stringify(key.Hosted.label)}#${key.Hosted.id}`;
    }
    if (key.Hosted.name) return key.Hosted.name;
  }
  return undefined;
}

function pitchToMidi(pitch: Pitch): number {
  const base: Record<string, number> = { C: 0, D: 2, E: 4, F: 5, G: 7, A: 9, B: 11 };
  const acc: Record<string, number> = {
    DoubleFlat: -2, Flat: -1, Natural: 0, Sharp: 1, DoubleSharp: 2,
  };
  return (pitch.octave + 1) * 12 + (base[pitch.note] ?? 0) + (acc[pitch.accidental] ?? 0);
}

export function authoredEffectToUiEffect(effect: {
  label?: string | null;
  device: EffectType;
  attributes?: [AuthoredParamIdentity, unknown][];
}): Effect {
  let bypass = false;
  const params: [string, ParamValue][] = [];
  for (const [key, raw] of effect.attributes ?? []) {
    const name = keyName(key);
    if (!name) continue;
    if (name === "bypass") {
      const pv = authoredValueToParamValue(raw);
      if (pv && "Bool" in pv) bypass = pv.Bool;
      continue;
    }
    const pv = authoredValueToParamValue(raw);
    if (pv) params.push([name, pv]);
  }
  return {
    label: effect.label ?? null,
    effect_type: effect.device,
    params,
    bypass,
    sidechain_source: null,
  };
}

export function authoredPresetToDef(preset: AuthoredPresetRaw): PresetDef {
  const params: [string, ParamValue][] = [];
  for (const [key, raw] of preset.params ?? []) {
    const name = keyName(key);
    if (!name) continue;
    const pv = authoredValueToParamValue(raw);
    if (pv) params.push([name, pv]);
  }

  let source: string | null = null;
  let plugin: string | null = null;
  let program: number | null = null;
  let file: string | null = null;
  let root_note: Pitch | null = null;

  if (preset.source.Device) {
    const d = preset.source.Device;
    source = d.kind.toLowerCase();
    plugin = d.plugin ?? (source === "builtin" ? "builtin.open_synth" : null);
    program = d.program ?? null;
    file = d.file ?? null;
    root_note = d.root_note ?? null;
  } else if (preset.source.Kit) {
    const kit = preset.source.Kit;
    source = "builtin";
    plugin = DRUMKIT_PLUGIN;
    if (kit.max_voices != null) {
      params.push(["kit.max_voices", { Number: kit.max_voices }]);
    }
    for (const pad of kit.pads) {
      params.push([`pad.${pad.name}.note`, { Number: pitchToMidi(pad.note) }]);
      if (pad.gain === "Silence") {
        params.push([`pad.${pad.name}.gain`, { Db: -120 }]);
      } else if (pad.gain && typeof pad.gain === "object") {
        if ("Db" in pad.gain) {
          params.push([`pad.${pad.name}.gain`, { Db: pad.gain.Db }]);
        } else if ("Percent" in pad.gain) {
          const db = pad.gain.Percent > 0 ? 20 * Math.log10(pad.gain.Percent / 100) : -120;
          params.push([`pad.${pad.name}.gain`, { Db: db }]);
        }
      }
      if (pad.decay != null) {
        const d = decodeExactDecimal(pad.decay);
        if (d !== undefined) params.push([`pad.${pad.name}.decay`, { Time: d }]);
      }
      if (pad.one_shot != null) {
        params.push([`pad.${pad.name}.one_shot`, { Bool: pad.one_shot }]);
      }
      if (pad.choke != null) {
        params.push([`pad.${pad.name}.choke`, { Number: pad.choke }]);
      }
    }
    const layerCount = new Map<string, number>();
    for (const layer of kit.layers ?? []) {
      const idx = layerCount.get(layer.pad) ?? 0;
      layerCount.set(layer.pad, idx + 1);
      params.push([`layer.${layer.pad}.${idx}.sample`, { String: layer.sample }]);
      params.push([`layer.${layer.pad}.${idx}.low`, { Number: layer.low }]);
      params.push([`layer.${layer.pad}.${idx}.high`, { Number: layer.high }]);
    }
  }

  const mainGroup = (preset.effects ?? []).find(
    (g) => g.selector === "Main" || (typeof g.selector === "object" && "Output" in g.selector && g.selector.Output === 1),
  );
  const effects = (mainGroup?.chain ?? []).map(authoredEffectToUiEffect);

  return {
    name: preset.name,
    source,
    plugin,
    program,
    bend_range: preset.bend_range ?? null,
    patch: null,
    file,
    root_note,
    extends: null,
    params,
    effects,
    create_from: preset.create_from ?? null,
    state: preset.state ?? null,
  };
}

export function authoredPresets(authored: AuthoredLike): readonly AuthoredPresetRaw[] {
  const raw = (authored?.project as { presets?: AuthoredPresetRaw[] } | undefined)?.presets;
  return Array.isArray(raw) ? raw : [];
}

export function authoredPresetsToDefs(authored: AuthoredLike): PresetDef[] {
  return authoredPresets(authored).map(authoredPresetToDef);
}

export function authoredPresetUsage(authored: AuthoredLike): Record<string, string[]> {
  const usage: Record<string, string[]> = {};
  const proj = authored?.project as {
    presets?: AuthoredPresetRaw[];
    clips?: { name: string; content?: { Instrument?: { instruments?: { name: string; preset: string }[] } } }[];
    tracks?: { name: string; placements: { content?: { Inline?: { name: string; content?: { Instrument?: { instruments?: { name: string; preset: string }[] } } } } }[] }[];
  } | undefined;
  if (!proj) return usage;
  for (const p of proj.presets ?? []) usage[p.name] = [];
  const visitClip = (clip: { name: string; content?: { Instrument?: { instruments?: { name: string; preset: string }[] } } }, ownerLabel: string) => {
    for (const inst of clip.content?.Instrument?.instruments ?? []) {
      if (usage[inst.preset]) {
        const entry = `${ownerLabel} · ${inst.name}`;
        if (!usage[inst.preset].includes(entry)) usage[inst.preset].push(entry);
      }
    }
  };
  for (const clip of proj.clips ?? []) visitClip(clip, clip.name);
  for (const track of proj.tracks ?? []) {
    for (const placement of track.placements ?? []) {
      const inline = placement.content?.Inline;
      if (inline) visitClip(inline, track.name);
    }
  }
  return usage;
}

export function paramValueToRawString(pv: ParamValue): string {
  const numberText = (value: number) => Object.is(value, -0) ? "-0" : String(value);
  if ("Number" in pv) return numberText(pv.Number);
  if ("Db" in pv) return `${numberText(pv.Db)}dB`;
  if ("Percentage" in pv) return `${numberText(pv.Percentage)}%`;
  if ("Frequency" in pv) return `${numberText(pv.Frequency)}Hz`;
  if ("Cents" in pv) return `${numberText(pv.Cents)}ct`;
  if ("Time" in pv) return `${numberText(pv.Time)}s`;
  if ("Bool" in pv) return pv.Bool ? "true" : "false";
  if ("String" in pv) return JSON.stringify(pv.String);
  return `[${pv.Array.map(numberText).join(", ")}]`;
}

export function effectTypeToString(type: EffectType): string {
  if (typeof type === "object" && "Plugin" in type) return `plugin:${type.Plugin}`;
  return type;
}

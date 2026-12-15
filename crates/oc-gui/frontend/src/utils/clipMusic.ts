import type { Pitch } from "../types/project";
import { clipPosition } from "./clipRows";
import type { ProjectClock } from "./projectClock";

type Fraction = { num: number; den: number };
export type Step = "Follow" | { Fixed: Fraction };
type Performance = { duration?: Fraction; velocity?: number; dynamics?: string };
type InstrumentEvent = {
  id: number; position?: unknown; channel?: number;
  kind: {
    Notes?: { pitches: Pitch[]; performance: Performance };
    Hits?: { pads: string[]; performance: Performance };
    Rest?: { duration?: Fraction };
  };
};
export type Level = "Silence" | { Db: number } | { Percent: number };
export type Port = "Main" | { Output: number } | { Port: string };
export type Destination = "Master" | { Bus: string } | { Sidechain: {
  owner: "Master" | { Bus: string } | { Clip: { clip: string; instrument: string; output: Port } };
  effect: { Label: string } | { Position: number };
  input: number;
} };
export type Send = {
  destination: Destination; name?: string; level?: Level; pan?: number;
  tap?: "pre" | "pre_fx" | "post"; scope?: { kind: "placement"; name: string } | { kind: "all" };
};
export type Mix = { gain?: Level; pan?: number; routes?: "Omitted" | { Explicit: Send[] } };
export type Output = { id?: number; instrument: number; selector: Port; mix: Mix };
export type Part = {
  id: number; name: string; preset: string; midi_channel?: number; events: InstrumentEvent[];
  transpose?: { semitones: number; cents?: number }; main_mix?: Mix;
};
export type Score = { step?: Step; instruments: Part[]; outputs?: Output[] };
export type ClipEffect = { id?: number; label?: string; device: string | { Plugin: string } };
export type Preset = {
  id?: number;
  name: string;
  source: {
    Device?: { kind: string; plugin?: string; file?: string; program?: number };
    Kit?: { pads: { name: string; note: Pitch }[] };
  };
  effects?: { selector: Port; chain: ClipEffect[] }[];
};

export function isCanonicalHostedInsert(device: ClipEffect["device"]): device is { Plugin: string } {
  return typeof device === "object" && (/^vst3:cid:/i.test(device.Plugin) || device.Plugin.startsWith("clap:"));
}
export function isListedHostedInsert(device: ClipEffect["device"]): device is { Plugin: string } {
  if (typeof device !== "object") return false;
  const plugin = device.Plugin;
  return /^(?:vst2|lv2)\..+$/i.test(plugin) || /^au[.:].+$/.test(plugin)
    || /[/\\].+\.component$/.test(plugin);
}

export function isAutomationHostedInsert(device: ClipEffect["device"]): device is { Plugin: string } {
  return isCanonicalHostedInsert(device) || isListedHostedInsert(device);
}

const quarters = (value?: Fraction) => value?.den ? value.num / value.den : 1;
export const fixedStep = (step?: Step) => step && step !== "Follow" ? quarters(step.Fixed) : undefined;

// Follow the authored cursor, including rests and instantaneous controllers.
// The roll shows the whole definition. Only thumbnails crop to a placement.
export function* timedSounds(part: Part, mode: Step | undefined, clock: ProjectClock, origin: number) {
  const step = fixedStep(mode);
  let cursor = 0;
  for (const event of part.events) {
    const { position, kind } = event;
    const sound = kind.Notes ?? kind.Hits;
    const start = position == null ? cursor : clipPosition(position, clock, origin);
    const duration = sound || kind.Rest ? quarters(sound?.performance.duration ?? kind.Rest?.duration) : 0;
    cursor = start + (step ?? duration);
    if (sound) yield { event, sound, start, duration };
  }
}

export function outputs(score: Score, part: Part): Output[] {
  const selected = score.outputs?.filter(output => output.instrument === part.id) ?? [];
  if (part.main_mix || !selected.length)
    selected.unshift({ instrument: part.id, selector: "Main", mix: part.main_mix ?? {} });
  return selected;
}

// A named port can literally be called "out2". Keep it distinct from port 2.
export const portKey = (port: Port) => port === "Main" ? "out1"
  : "Output" in port ? "out" + port.Output : "port:" + port.Port;

export function outputEffects(preset: Preset | undefined, port: Port) {
  const group = preset?.effects?.find(fx => portKey(fx.selector) === portKey(port));
  return group?.chain.map(fx => fx.label ?? (typeof fx.device === "string" ? fx.device : fx.device.Plugin)) ?? [];
}

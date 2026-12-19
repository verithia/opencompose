import { devicesCatalog, findDevice } from "../devices/catalog";
import { effectDeviceId } from "../devices/effectIds";
import { effectLabel } from "../devices/effectNames";
import type { Pitch } from "../types/project";
import { clipPosition } from "./clipRows";
import type { ProjectClock } from "./projectClock";
import { amountToDb } from "./mixerRouting";

type Fraction = { num: number; den: number };
export type QuarterFraction = { num: bigint; den: bigint };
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
export type ClipEffect = {
  id?: number; label?: string; device: import("../types/project").EffectType;
  attributes?: [{ SchemaPath?: string[] }, { Number?: number; Bool?: boolean }][];
};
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
const maxRational = (1n << 127n) - 1n;

export function quarterFraction(value: number): QuarterFraction {
  return { num: BigInt(Math.round(value * 1e10)), den: 10_000_000_000n };
}

function exactFraction(value: Fraction | undefined, fallback: number): QuarterFraction {
  return value && Number.isSafeInteger(value.num) && Number.isSafeInteger(value.den) && value.den > 0
    ? { num: BigInt(value.num), den: BigInt(value.den) }
    : quarterFraction(fallback);
}

export function combineQuarters(left: QuarterFraction, right: QuarterFraction, direction = 1n): QuarterFraction {
  const num = left.num * right.den + direction * right.num * left.den, den = left.den * right.den;
  let a = num < 0n ? -num : num, b = den;
  while (b) [a, b] = [b, a % b];
  const reduced = { num: num / a, den: den / a };
  return reduced.den > maxRational || reduced.num > maxRational || reduced.num < -maxRational
    ? quarterFraction(Number(reduced.num) / Number(reduced.den)) : reduced;
}

/** A decimal spelling for derived fractions that exceed the authored parser's
 * numerator or denominator bound. Exact fractions within the bound stay intact.
 */
export function boundedQuarterText(time: QuarterFraction): string | undefined {
  // Match the two 1,000,000 limits in oc_dsl::units. The plain decimal
  // keeps the denominator within that bound and applies it to the integer part.
  const limit = 1_000_000n;
  const magnitude = time.num < 0n ? -time.num : time.num;
  if (time.den <= limit && magnitude <= limit) return;
  const rounded = (magnitude * limit * 2n + time.den) / (2n * time.den);
  const sign = time.num < 0n && rounded !== 0n ? "-" : "";
  const fraction = String(rounded % limit).padStart(6, "0").replace(/0+$/, "");
  return `${sign}${rounded / limit}${fraction ? "." + fraction : ""}q`;
}

// Follow the authored cursor, including rests and instantaneous controllers.
// The roll shows the whole definition. Only thumbnails crop to a placement.
export function* timedSounds(part: Pick<Part, "events">, mode: Step | undefined, clock: ProjectClock, origin: number, exact = false) {
  const step = fixedStep(mode);
  const fixed = exact && mode && mode !== "Follow" ? exactFraction(mode.Fixed, step!) : undefined;
  let cursor = 0;
  let exactCursor: QuarterFraction = { num: 0n, den: 1n };
  for (let eventSlot = 0; eventSlot < part.events.length; eventSlot++) {
    const event = part.events[eventSlot];
    const { position, kind } = event;
    const sound = kind.Notes ?? kind.Hits;
    const start = position == null ? cursor : clipPosition(position, clock, origin);
    const duration = sound || kind.Rest ? quarters(sound?.performance.duration ?? kind.Rest?.duration) : 0;
    cursor = start + (step ?? duration);
    let exactStart: QuarterFraction | undefined, exactDuration: QuarterFraction | undefined;
    if (exact) {
      const explicit = (position as { exact?: { anchored?: boolean; has_time?: boolean; musical?: Fraction } } | undefined)?.exact;
      exactStart = position == null ? exactCursor : exactFraction(!explicit?.anchored && !explicit?.has_time ? explicit?.musical : undefined, start);
      exactDuration = exactFraction(sound?.performance.duration ?? kind.Rest?.duration, duration);
      exactCursor = combineQuarters(exactStart, fixed ?? exactDuration);
    }
    if (sound) yield { event, eventSlot, sound, start, duration, exactStart, exactDuration };
  }
}

export function outputs(score: Score, part: Part): Output[] {
  return selectedOutputs(part, score.outputs?.filter(output => output.instrument === part.id) ?? []);
}

export function selectedOutputs(part: Part, configured: readonly Output[]): Output[] {
  const selected = [...configured];
  if (part.main_mix || !selected.length)
    selected.unshift({ instrument: part.id, selector: "Main", mix: part.main_mix ?? {} });
  return selected;
}

const implicitMaster: readonly Send[] = [{ destination: "Master" }];

export function effectiveOutputRoutes(mix?: Mix): readonly Send[] {
  return !mix?.routes || mix.routes === "Omitted" ? implicitMaster : mix.routes.Explicit;
}

export function clipLevelDb(value?: Level): number {
  return value === "Silence" ? -Infinity : !value ? 0
    : "Db" in value ? value.Db : amountToDb(value.Percent / 100);
}

// A named port can literally be called "out2". Keep it distinct from port 2.
export const portKey = (port: Port) => port === "Main" ? "out1"
  : "Output" in port ? "out" + port.Output : "port:" + port.Port;

export type NamedPort = Extract<Port, { Port: string }>;
export type PortNumber = (preset: number, selector: NamedPort) => number | undefined;
export const isNamedPort = (selector: Port): selector is NamedPort => selector !== "Main" && "Port" in selector;

/** A physical output can bind a row only when that identity names it uniquely. */
export function indexOutputPorts<T>(items: Iterable<T>, selector: (item: T) => Port, key = portKey) {
  const index = new Map<string, T | null>();
  for (const item of items) {
    const id = key(selector(item));
    index.set(id, index.has(id) ? null : item);
  }
  return index;
}

export function resolvedPortKey(selector: Port, preset?: number, number?: PortNumber): string {
  const resolved = preset != null && isNamedPort(selector)
    ? number?.(preset, selector) : undefined;
  return portKey(resolved === undefined ? selector : { Output: resolved });
}

export function indexEffectPorts(preset?: Preset) {
  const groups = preset?.effects ?? [];
  return { presetId: preset?.id, groups, exact: indexOutputPorts(groups, group => group.selector),
    named: groups.map(group => group.selector).filter(isNamedPort) };
}

type EffectPorts = ReturnType<typeof indexEffectPorts>;

export function effectPortNeedsProof(ports: EffectPorts, selector: Port) {
  return !!ports.groups.length && !ports.exact.has(portKey(selector)) && (isNamedPort(selector) || !!ports.named.length);
}

/** Resolve aliases at most once for this preset and proof. A proven collision has no editable chain. */
export function effectChainLookup(ports: EffectPorts, number?: PortNumber) {
  let aliases: EffectPorts["exact"] | undefined;
  return (selector: Port): ClipEffect[] | undefined => {
    const key = portKey(selector);
    if (!number) return ports.exact.get(key)?.chain;
    const resolve = (port: Port) => resolvedPortKey(port, ports.presetId, number);
    aliases ??= indexOutputPorts(ports.groups, group => group.selector, resolve);
    return aliases.get(resolve(selector))?.chain;
  };
}

export function clipEffectName(effect: ClipEffect) {
  const device = effectDeviceId(effect.device);
  return effect.label ?? (device ? findDevice(devicesCatalog(), device)?.name : undefined) ?? effectLabel(effect.device);
}

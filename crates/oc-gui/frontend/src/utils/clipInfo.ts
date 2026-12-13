import { i18n } from "../stores/i18n";
import { seconds, type ClipRow, type ClipRowPlacement, type Decimal } from "./clipRows";
import type { ProjectClock } from "./projectClock";

type Port = "Main" | { Output: number } | { Port: string };
type Level = "Silence" | { Db: number } | { Percent: number };
type Destination = "Master" | { Bus: string } | { Sidechain: {
  owner: { Bus: string } | { Clip: { clip: string; instrument: string; output: Port } };
  effect: { Label: string } | { Position: number };
  input: number;
} };
type Mix = { routes?: "Omitted" | { Explicit: { destination: Destination; level?: Level }[] } };
type Score = {
  instruments: { id: number; name: string; preset: string; main_mix?: Mix }[];
  outputs?: { instrument: number; selector: Port; mix: Mix }[];
};
export type Sample = {
  source_range?: { start: Decimal; end: Decimal };
  pitch?: { semitones: number; cents?: number };
  warp?: unknown[];
  tune?: unknown;
  tempo_follow?: boolean;
  harmonies?: unknown[];
  gain_envelope?: unknown[];
  keep_pitch?: boolean;
  gain?: Level;
  mix?: Mix;
  stretch?: number;
  speed?: number;
  reverse?: boolean;
  bypass_processing?: boolean;
};

const t = i18n.t;
const fmt = (value: number) => Number(value.toFixed(3));
const level = (value?: Level) => !value ? "0 dB" : value === "Silence" ? "−∞ dB"
  : "Db" in value ? fmt(value.Db) + " dB" : fmt(value.Percent) + "%";
const port = (value: Port) => value === "Main" ? "out1"
  : "Output" in value ? "out" + value.Output : value.Port;

function destination(route: Destination): string {
  if (route === "Master") return t("mixer.master");
  if ("Bus" in route) return route.Bus;
  const { owner, effect, input } = route.Sidechain;
  const source = "Bus" in owner ? owner.Bus : [owner.Clip.clip, owner.Clip.instrument, port(owner.Clip.output)].join(" / ");
  return source + " · " + ("Label" in effect ? effect.Label : "FX " + effect.Position) + " · SC " + input;
}

function routes(mix?: Mix) {
  if (!mix?.routes || mix.routes === "Omitted") return t("mixer.master");
  return mix.routes.Explicit.map(route =>
    destination(route.destination) + (route.level ? " · " + level(route.level) : "")
  ).join(", ") || t("gainEditor.none");
}

export function instrumentCount(p: ClipRowPlacement) {
  return p.kind === "notes" ? (p.data as Score).instruments.length : 0;
}

export function positionLabel(clock: ProjectClock, at: number) {
  const pos = clock.barBeatAt(at);
  return [pos.bar, pos.beat, pos.subdivision].join(":");
}

/** Read the same authored details for both the keyboard menu and the tooltip. */
export function clipInfo(row: ClipRow, p: ClipRowPlacement, clock: ProjectClock, count: number) {
  const details = [
    { label: t("panel.clips"), value: p.clipName + " · " + t("arrangement.uses", { n: count }) },
    { label: t("clip.info.track"), value: row.name },
    { label: t("clip.info.position"), value: positionLabel(clock, p.start) + " – " + positionLabel(clock, p.end) },
    { label: t("clip.info.duration"), value: t("clip.info.durationValue", {
      beats: fmt(p.end - p.start), seconds: fmt(clock.secondsAt(p.end) - clock.secondsAt(p.start)),
    }) },
  ];
  if (p.offset) details.push({ label: t("clip.info.sourceOffset"), value: fmt(p.offset) + "q" });
  if (p.end - p.start > p.pass + 1e-9) details.push({ label: t("clip.info.loop"), value: fmt(p.pass) + "q" });
  if (p.target) details.push({ label: t("clip.info.parameter"), value: p.target });
  if (p.kind === "notes") {
    const score = p.data as Score;
    for (const part of score.instruments) {
      const outputs = score.outputs?.filter(out => out.instrument === part.id) ?? [];
      if (part.main_mix || !outputs.length) outputs.unshift({ instrument: part.id, selector: "Main", mix: part.main_mix ?? {} });
      const ports = outputs.map(out => port(out.selector) + " → " + routes(out.mix));
      details.push({ label: part.name, value: part.preset + " · " + ports.join(", ") });
    }
  }
  if (p.file) {
    const media = p.data as Sample;
    const range = media.source_range;
    details.push({ label: t("clip.info.file"), value: p.file + (range
      ? " · " + fmt(seconds(range.start)) + " – " + fmt(seconds(range.end)) + " s" : "") });
    const processing = [
      media.reverse && t("clipPlayback.reverse"),
      media.speed && t("clipPlayback.speed") + " " + fmt(media.speed),
      media.stretch && t("clip.info.stretch") + " ×" + fmt(media.stretch),
      media.pitch && t("clipPlayback.pitch") + " " + fmt(media.pitch.semitones + (media.pitch.cents ?? 0) / 100),
      media.keep_pitch && t("clipPlayback.keepPitch"),
      media.warp?.length && t("clipPlayback.warp") + " ×" + media.warp.length,
    ].filter(Boolean);
    if (media.bypass_processing || processing.length) details.push({ label: t("clipPlayback.mode"),
      value: media.bypass_processing ? t("clipPlayback.off") : processing.join(" · ") });
    details.push({ label: t("clip.info.gain"), value: level(media.gain) },
      { label: t("mixer.routesTo"), value: routes(media.mix) });
  }
  return details;
}

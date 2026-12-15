import type { BusTarget } from "../stores/projectApi";
import { i18n } from "../stores/i18n";
import { destination, routes } from "./clipInfo";
import { portKey, type Destination, type Mix, type Port, type Score, type Send } from "./clipMusic";
import type { ClipRow } from "./clipRows";

type Bus = { id: number; name: string; mix?: Mix };
export type RouteProject = {
  buses: Bus[];
  clips?: { id: number; name: string; content: { Instrument?: Score } }[];
  controls?: { links: unknown[] };
};
export type BusChoice = { name: string; bus?: string; context: string; to: BusTarget };

export const sends = (mix?: Mix): Send[] => !mix?.routes || mix.routes === "Omitted"
  ? [{ destination: "Master" }] : mix.routes.Explicit;

function node(clip: string, part: string, port: Port) {
  return JSON.stringify([clip, part, portKey(port)]);
}

function owner(to: Destination) {
  if (to === "Master") return;
  if ("Bus" in to) return "bus:" + to.Bus;
  const target = to.Sidechain.owner;
  if ("Bus" in target) return "bus:" + target.Bus;
  return node(target.Clip.clip, target.Clip.instrument, target.Clip.output);
}

// Find upstream buses once per picker, including sidechain paths through
// unplaced definitions. Keep different outputs of an instrument independent.
function upstream(project: RouteProject, rows: ClipRow[], source: string) {
  const inputs = new Map<string, Set<string>>();
  function connect(from: string, mix?: Mix) {
    for (const send of sends(mix)) {
      const to = owner(send.destination);
      if (to == null) continue;
      if (!inputs.has(to)) inputs.set(to, new Set());
      inputs.get(to)!.add(from);
    }
  }
  for (const bus of project.buses) connect("bus:" + bus.name, bus.mix);
  const seen = new Set<number>();
  function instrument(id: number, name: string, score: Score) {
    if (seen.has(id)) return;
    seen.add(id);
    const parts = new Map(score.instruments.map(part => [part.id, part.name]));
    for (const part of score.instruments) {
      if (part.main_mix) connect(node(name, part.name, "Main"), part.main_mix);
    }
    for (const output of score.outputs ?? []) {
      const part = parts.get(output.instrument);
      if (part != null) connect(node(name, part, output.selector), output.mix);
    }
  }
  for (const clip of project.clips ?? []) {
    if (clip.content.Instrument) instrument(clip.id, clip.name, clip.content.Instrument);
  }
  for (const row of rows) for (const item of row.placements) {
    if (item.kind === "notes") instrument(item.clipId, item.clipName, item.data as Score);
  }
  const result = new Set([source]);
  for (const key of result) for (const from of inputs.get(key) ?? []) result.add(from);
  return result;
}

export function routeChoices(project: RouteProject, rows: ClipRow[], active: Send[],
  source: { clip: string; instrument: string; port: Port }) {
  const choices: BusChoice[] = [];
  if (!active.some(send => send.destination === "Master")) {
    choices.push({ name: destination("Master"), context: i18n.t("routing.kindMain"), to: { kind: "master" } });
  }
  // Only the native graph resolves control-link targets. Master and a
  // newly created bus cannot reach this source through an existing link.
  if (project.controls?.links.length) return choices;
  const blocked = upstream(project, rows, node(source.clip, source.instrument, source.port));
  for (const send of active) {
    const to = send.destination;
    if (to !== "Master" && "Bus" in to) blocked.add("bus:" + to.Bus);
  }
  for (const bus of project.buses) {
    if (!blocked.has("bus:" + bus.name)) choices.push({
      name: destination({ Bus: bus.name }), bus: bus.name, context: "→ " + routes(bus.mix), to: { kind: "bus", bus_id: bus.id },
    });
  }
  return choices;
}

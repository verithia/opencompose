import type { AuthoredInsert } from "../stores/clipHostedAutomationApi";
import type { MixerInputSource, MixerNode } from "../stores/projectApi";
import type { ProjectSnapshot } from "../types/project";
import { port } from "./clipInfo";
import { effectiveOutputRoutes, isAutomationHostedInsert, portKey, selectedOutputs,
  type ClipEffect, type Level, type Mix, type Output, type Preset, type Score, type Send } from "./clipMusic";

type Project = NonNullable<ProjectSnapshot["authored"]>["project"];
type Definition = { id: number; name: string; content: { Instrument: Score } | { Sample: { mix?: Mix } } | { Automation: unknown } };
type Placement = { id: number; muted?: boolean; content?: { Shared: { id?: number | null; name: string } } | { Inline: Definition } };
type MixerProject = Omit<Project, "tracks" | "buses"> & {
  clips?: Definition[];
  presets?: Preset[];
  tracks: { muted?: boolean; placements: Placement[] }[];
  buses: { id: number; name: string; muted?: boolean; mix?: Mix; effects?: ClipEffect[] }[];
  master?: { gain?: Level; effects?: ClipEffect[] } | null;
};

type InsertOwner = Extract<MixerNode, { kind: "master" | "bus" }>;
export type MixerEffect = { id: number; label?: string; device: ClipEffect["device"]; automation?: AuthoredInsert };

export interface AuthoredMixerNode {
  id: string;
  kind: "master" | "bus" | "output";
  name: string;
  port: string;
  gain?: Level;
  muted?: boolean;
  /** The node every fader on this channel edits. */
  owner: MixerNode;
  /** How this node appears as the source of a send; the master has none. */
  source?: MixerInputSource;
  effects: MixerEffect[];
}

export interface AuthoredMixerEdge {
  id: string;
  from: string;
  to: string;
  source: MixerInputSource;
  index: number;
  route: Send;
}

function effects(chain: ClipEffect[] = [], target?: Omit<Extract<AuthoredInsert, {kind: "clip"}>, "effect_id"> | InsertOwner): MixerEffect[] {
  return chain.map((effect, index) => ({
    id: effect.id ?? index,
    label: effect.label,
    device: effect.device,
    automation: target && effect.id != null && isAutomationHostedInsert(effect.device)
      ? { ...target, effect_id: effect.id } : undefined,
  }));
}

/** A sidechain whose receiving clip has no placement, so it has no node. */
export interface UnplacedSidechain {
  id: string;
  from: string;
  clip: string;
  route: Send;
}

/** The graph follows audio definitions and their authored routes. Shared
 * placements use one editable output, even when several timeline rows use it. */
export function authoredMixerGraph(project: Project) {
  const model = project as MixerProject;
  const nodes: AuthoredMixerNode[] = [];
  const pending: { node: AuthoredMixerNode; mix?: Mix }[] = [];
  const master: AuthoredMixerNode = { id: "master", kind: "master", name: "", port: port("Main"),
    gain: model.master?.gain, owner: { kind: "master" }, effects: effects(model.master?.effects, { kind: "master" }) };
  nodes.push(master);

  const buses = new Map<string, AuthoredMixerNode>();
  for (const bus of model.buses) {
    const owner = { kind: "bus", bus_id: bus.id } as const;
    const node: AuthoredMixerNode = { id: `bus:${bus.id}`, kind: "bus", name: bus.name, port: port("Main"),
      gain: bus.mix?.gain, muted: bus.muted, owner, source: owner, effects: effects(bus.effects, owner) };
    nodes.push(node);
    pending.push({ node, mix: bus.mix });
    buses.set(bus.name, node);
  }

  const definitions = model.clips ?? [];
  const byId = new Map(definitions.map(clip => [clip.id, clip]));
  const byName = new Map(definitions.map(clip => [clip.name, clip]));
  const presets = new Map(model.presets?.map(preset => [preset.name, preset]));
  const uses = new Map<number, { clip: Definition; placement: number; muted: boolean }>();
  for (const row of model.tracks) for (const placement of row.placements) {
    const content = placement.content;
    if (!content) continue;
    const clip = "Inline" in content ? content.Inline :
      content.Shared.id == null ? byName.get(content.Shared.name) : byId.get(content.Shared.id);
    if (!clip) continue;
    const muted = row.muted === true || placement.muted === true;
    const use = uses.get(clip.id);
    if (use) {
      if (use.muted && !muted) use.placement = placement.id;
      use.muted &&= muted;
    } else uses.set(clip.id, { clip, placement: placement.id, muted });
  }

  const outputsByAddress = new Map<string, AuthoredMixerNode>();
  const address = (clip: string, instrument: string, output: string) => JSON.stringify([clip, instrument, output]);
  for (const { clip, placement, muted } of uses.values()) {
    if ("Sample" in clip.content) {
      const mix = clip.content.Sample.mix;
      const owner = { kind: "sample", clip_id: clip.id } as const;
      const node: AuthoredMixerNode = { id: `sample:${clip.id}`, kind: "output", name: clip.name,
        port: port("Main"), gain: mix?.gain, muted, owner, source: owner, effects: [] };
      nodes.push(node);
      pending.push({ node, mix });
      continue;
    }
    if (!("Instrument" in clip.content)) continue;
    const score = clip.content.Instrument;
    const byInstrument = new Map<number, Output[]>();
    for (const output of score.outputs ?? []) {
      const bank = byInstrument.get(output.instrument);
      if (bank) bank.push(output);
      else byInstrument.set(output.instrument, [output]);
    }
    for (const part of score.instruments) {
      const preset = presets.get(part.preset);
      const chains = new Map(preset?.effects?.map(group => [portKey(group.selector), group.chain]));
      for (const output of selectedOutputs(part, byInstrument.get(part.id) ?? [])) {
        const key = portKey(output.selector);
        // The backend addresses the definition, so every placement hears the edit.
        const reference = { kind: "instrument", clip_id: clip.id, instrument_id: part.id,
          output_id: output.id ?? null } as const;
        const automation = preset?.id != null && (output.id != null || key === "out1") ? {
          kind: "clip" as const, placement_id: placement, clip_id: clip.id, instrument_id: part.id,
          preset_id: preset.id, output_id: output.id,
        } : undefined;
        const node: AuthoredMixerNode = { id: `output:${clip.id}:${part.id}:${output.id ?? "main"}`, kind: "output",
          name: `${clip.name} · ${part.name}`, port: port(output.selector), gain: output.mix.gain, muted,
          owner: reference, source: reference, effects: effects(chains.get(key), automation) };
        nodes.push(node);
        pending.push({ node, mix: output.mix });
        outputsByAddress.set(address(clip.name, part.name, key), node);
      }
    }
  }

  const edges: AuthoredMixerEdge[] = [];
  const unplaced: UnplacedSidechain[] = [];
  for (const { node, mix } of pending) {
    const source = node.source!;
    effectiveOutputRoutes(mix).forEach((route, index) => {
      const target = route.destination;
      let receiver: AuthoredMixerNode | undefined;
      if (target === "Master") receiver = master;
      else if ("Bus" in target) receiver = buses.get(target.Bus);
      else {
        const { owner } = target.Sidechain;
        if (owner === "Master") receiver = master;
        else if ("Bus" in owner) receiver = buses.get(owner.Bus);
        else {
          const { clip, instrument, output } = owner.Clip;
          receiver = outputsByAddress.get(address(clip, instrument, portKey(output)));
          const definition = byName.get(clip);
          if (!receiver && (!definition || !uses.has(definition.id))) unplaced.push({ id: `${node.id}:${index}`, from: node.id, clip, route });
        }
      }
      if (receiver) edges.push({ id: `${node.id}:${index}`, from: node.id, to: receiver.id, index, route, source });
    });
  }
  return { nodes, edges, unplaced };
}

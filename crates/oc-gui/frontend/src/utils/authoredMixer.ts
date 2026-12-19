import type { AuthoredInsert } from "../stores/clipHostedAutomationApi";
import type { MixerInputSource, MixerNode } from "../stores/projectApi";
import type { ProjectSnapshot } from "../types/project";
import { port } from "./clipInfo";
import { changedSlots } from "./retainedSlots";
import { effectChainLookup, effectPortNeedsProof, effectiveOutputRoutes, indexEffectPorts, indexOutputPorts, isAutomationHostedInsert, isNamedPort, portKey, resolvedPortKey, selectedOutputs,
  type ClipEffect, type Level, type Mix, type NamedPort, type Output, type Port, type PortNumber, type Preset, type Score, type Send } from "./clipMusic";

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

function sameSiblings(before: object, after: object, ...children: string[]) {
  const keys = Object.keys(before);
  return keys.length === Object.keys(after).length && keys.every(key =>
    Object.hasOwn(after, key) && (children.includes(key) || Object.is(Reflect.get(before, key), Reflect.get(after, key))));
}

function sameSlots<T>(before: T[] | undefined, after: T[] | undefined, same: (a: T, b: T) => boolean) {
  if (before === after) return true;
  if (!before || !after) return false;
  return changedSlots(before, after)?.every(i => same(before[i], after[i])) === true;
}

function sameDefinitionOutsideEvents(before: Definition, after: Definition) {
  if (before === after) return true;
  const a = before.content, b = after.content;
  return "Instrument" in a && "Instrument" in b && sameSiblings(before, after, "content") &&
    sameSiblings(a, b, "Instrument") && sameSiblings(a.Instrument, b.Instrument, "instruments") &&
    sameSlots(a.Instrument.instruments, b.Instrument.instruments, (left, right) =>
      sameSiblings(left, right, "events") && Array.isArray(left.events) && Array.isArray(right.events) &&
      changedSlots(left.events, right.events) !== undefined);
}

function samePlacementOutsideEvents(before: Placement, after: Placement) {
  if (before === after) return true;
  const a = before.content, b = after.content;
  return !!a && !!b && "Inline" in a && "Inline" in b && sameSiblings(before, after, "content") &&
    sameSiblings(a, b, "Inline") && sameDefinitionOutsideEvents(a.Inline, b.Inline);
}

/** An exact-base delta can replace events without touching the mixer inputs.
 * Every other sibling must keep its identity, including fields added later. */
export function sameMixerInputs(before: Project, after: Project) {
  if (before === after) return true;
  const a = before as MixerProject, b = after as MixerProject;
  // The authored revision is publication metadata.
  return sameSiblings(a, b, "revision", "clips", "tracks") &&
    sameSlots(a.clips, b.clips, sameDefinitionOutsideEvents) &&
    sameSlots(a.tracks, b.tracks, (left, right) => left === right ||
      (sameSiblings(left, right, "placements") && sameSlots(left.placements, right.placements, samePlacementOutsideEvents)));
}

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
  owner?: MixerNode;
  canVerify?: boolean;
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

type InsertTarget = Omit<Extract<AuthoredInsert, { kind: "clip" }>, "effect_id"> | InsertOwner;

function effects(chain: ClipEffect[] = [], target?: InsertTarget): MixerEffect[] {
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

type IndexedPreset = {
  preset: Preset;
  slot: number;
  effectPorts: ReturnType<typeof indexEffectPorts>;
};
type OutputNode = { output: Output; node: AuthoredMixerNode };
type InstrumentOutputs = {
  preset?: IndexedPreset;
  outputs: Map<string, OutputNode>;
  named: NamedPort[];
};
type EffectBinding = { node: string; preset: IndexedPreset; selector: Port; automation?: InsertTarget };
type DetectorBinding = { edge: AuthoredMixerEdge; receiver?: InstrumentOutputs; selector: Port };
type PortRequest = (slot: number, preset: number | undefined, selectors: readonly NamedPort[]) => void;

/** The graph follows audio definitions and their authored routes. Shared
 * placements use one editable output, even when several timeline rows use it. */
export function authoredMixerTopology(project: Project, request: PortRequest) {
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
  const presets = new Map<string, IndexedPreset>(model.presets?.map((preset, slot) => [
    preset.name,
    { preset, slot, effectPorts: indexEffectPorts(preset) },
  ]));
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

  const instrumentOutputs = new Map<string, InstrumentOutputs>();
  const pendingEffects: EffectBinding[] = [];
  const requestedGroups = new Set<IndexedPreset>();
  const requestedOutputs = new Set<InstrumentOutputs>();
  const address = (clip: string, instrument: string) => JSON.stringify([clip, instrument]);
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
      const indexed = presets.get(part.preset);
      const preset = indexed?.preset;
      const receivers: InstrumentOutputs = { preset: indexed, outputs: new Map(), named: [] };
      instrumentOutputs.set(address(clip.name, part.name), receivers);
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
          owner: reference, source: reference, effects: effects(indexed?.effectPorts.exact.get(key)?.chain, automation) };
        if (indexed && effectPortNeedsProof(indexed.effectPorts, output.selector)) {
          if (isNamedPort(output.selector)) request(indexed.slot, preset?.id, [output.selector]);
          if (!requestedGroups.has(indexed)) {
            request(indexed.slot, preset?.id, indexed.effectPorts.named);
            requestedGroups.add(indexed);
          }
        }
        if (indexed && (indexed.effectPorts.named.length || isNamedPort(output.selector)))
          pendingEffects.push({ node: node.id, preset: indexed, selector: output.selector, automation });
        nodes.push(node);
        pending.push({ node, mix: output.mix });
        receivers.outputs.set(key, { output, node });
        if (isNamedPort(output.selector)) receivers.named.push(output.selector);
      }
    }
  }

  const edges: AuthoredMixerEdge[] = [];
  const unplaced: UnplacedSidechain[] = [];
  const pendingDetectors: DetectorBinding[] = [];
  const unverified = new Map<string, AuthoredMixerNode>();
  const placedNames = new Set([...uses.values()].map(({ clip }) => clip.name));
  for (const { node, mix } of pending) {
    const source = node.source!;
    effectiveOutputRoutes(mix).forEach((route, index) => {
      const target = route.destination;
      let receiver: AuthoredMixerNode | undefined;
      let detector: Omit<DetectorBinding, "edge"> | undefined;
      if (target === "Master") receiver = master;
      else if ("Bus" in target) receiver = buses.get(target.Bus);
      else {
        const { owner } = target.Sidechain;
        if (owner === "Master") receiver = master;
        else if ("Bus" in owner) receiver = buses.get(owner.Bus);
        else {
          const { clip, instrument, output } = owner.Clip;
          const addresses = instrumentOutputs.get(address(clip, instrument));
          const indexed = addresses?.preset;
          receiver = addresses?.outputs.get(portKey(output))?.node;
          if (!receiver && !placedNames.has(clip)) {
            unplaced.push({ id: `${node.id}:${index}`, from: node.id, clip, route });
            return;
          }
          if (!receiver) {
            const canVerify = !!indexed && indexed.preset.id != null && (isNamedPort(output) || !!addresses?.named.length);
            if (addresses && indexed && canVerify) {
              if (isNamedPort(output)) request(indexed.slot, indexed.preset.id, [output]);
              if (!requestedOutputs.has(addresses)) {
                request(indexed.slot, indexed.preset.id, addresses.named);
                requestedOutputs.add(addresses);
              }
            }
            detector = { receiver: addresses, selector: output };
            const id = `unverified:${JSON.stringify([clip, instrument, portKey(output)])}`;
            receiver = unverified.get(id);
            if (!receiver) {
              receiver = { id, kind: "output", name: `${clip} · ${instrument}`, port: port(output), canVerify, effects: [] };
              nodes.push(receiver);
              unverified.set(id, receiver);
            }
          }
        }
      }
      if (receiver) {
        const edge = { id: `${node.id}:${index}`, from: node.id, to: receiver.id, index, route, source };
        edges.push(edge);
        if (detector) pendingDetectors.push({ ...detector, edge });
      }
    });
  }
  return { model: { nodes, edges, unplaced }, pendingEffects, pendingDetectors };
}

export function bindAuthoredMixerPorts(topology: ReturnType<typeof authoredMixerTopology>, number?: PortNumber) {
  const { model, pendingEffects, pendingDetectors } = topology;
  if (!number) return model;
  const updatedEffects = new Map<string, MixerEffect[]>();
  const chains = new Map<IndexedPreset, ReturnType<typeof effectChainLookup>>();
  for (const { node, preset, selector, automation } of pendingEffects) {
    let lookup = chains.get(preset);
    if (!lookup) {
      lookup = effectChainLookup(preset.effectPorts, number);
      chains.set(preset, lookup);
    }
    const chain = lookup(selector);
    if (chain !== preset.effectPorts.exact.get(portKey(selector))?.chain)
      updatedEffects.set(node, effects(chain, automation));
  }
  const updatedEdges = new Map<string, AuthoredMixerEdge>();
  const usedUnverified = new Set<string>();
  const outputs = new Map<InstrumentOutputs, Map<string, OutputNode | null>>();
  for (const { edge, receiver, selector } of pendingDetectors) {
    const key = (port: Port) => resolvedPortKey(port, receiver?.preset?.preset.id, number);
    let match: OutputNode | null | undefined;
    if (receiver?.preset) {
      let indexed = outputs.get(receiver);
      if (!indexed) {
        indexed = indexOutputPorts(receiver.outputs.values(), entry => entry.output.selector, key);
        outputs.set(receiver, indexed);
      }
      match = indexed.get(key(selector));
    }
    if (match) updatedEdges.set(edge.id, { ...edge, to: match.node.id });
    else usedUnverified.add(edge.to);
  }
  if (!updatedEffects.size && !updatedEdges.size) return model;
  return {
    nodes: model.nodes.filter(node => node.owner || usedUnverified.has(node.id)).map(node => {
      const chain = updatedEffects.get(node.id);
      return chain ? { ...node, effects: chain } : node;
    }),
    edges: model.edges.map(edge => updatedEdges.get(edge.id) ?? edge),
    unplaced: model.unplaced,
  };
}

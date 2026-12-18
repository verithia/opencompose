import { createEffect, createMemo, createSignal, on, onCleanup } from "solid-js";
import { audioIoStore } from "./audioIo";
import { readOutputPorts, type ClipBase } from "./projectApi";
import { store } from "./project";
import { portKey, type NamedPort, type PortNumber } from "../utils/clipMusic";

function sameBase(a: ClipBase, b: ClipBase | undefined): boolean {
  return b !== undefined && a.document_start === b.document_start && a.revision === b.revision &&
    a.content_epoch === b.content_epoch && a.save_epoch === b.save_epoch && a.workspace_epoch === b.workspace_epoch;
}

type NamedPortRequest = { slot: number; preset_id: number; selectors: NamedPort[] };

const utf8 = new TextEncoder();
// These are the producer limits for clip_read_output_ports.
const MAX_PRESETS = 128;
const MAX_SELECTORS_PER_PRESET = 128;
const MAX_SELECTORS = 1024;
const MAX_NAME_BYTES = 65_536;

function sameRequests(a: NamedPortRequest[], b: NamedPortRequest[]) {
  return a.length === b.length && a.every((item, i) => {
    const other = b[i];
    return item.slot === other.slot && item.preset_id === other.preset_id &&
      item.selectors.length === other.selectors.length &&
      item.selectors.every((selector, j) => selector.Port === other.selectors[j].Port);
  });
}

/** Accumulate only the named selectors needed for an otherwise unmatched join. */
export function outputPortRequests() {
  const presets = new Map<number, { request: NamedPortRequest; names: Set<string> }>();
  let count = 0;
  let bytes = MAX_NAME_BYTES;
  return {
    add(slot: number, presetId: number | undefined, selectors: readonly NamedPort[]) {
      if (presetId == null || !selectors.length || count >= MAX_SELECTORS || !bytes) return;
      let entry = presets.get(presetId);
      if (!entry && presets.size >= MAX_PRESETS) return;
      for (const selector of selectors) {
        if (count >= MAX_SELECTORS || entry?.names.size === MAX_SELECTORS_PER_PRESET || !bytes) break;
        if (entry?.names.has(selector.Port) || selector.Port.length > bytes) continue;
        const length = utf8.encode(selector.Port).length;
        if (length > bytes) continue;
        if (!entry) {
          entry = { request: { slot, preset_id: presetId, selectors: [] }, names: new Set() };
          presets.set(presetId, entry);
        }
        entry.names.add(selector.Port);
        entry.request.selectors.push(selector);
        count++;
        bytes -= length;
      }
    },
    list: () => [...presets.values()].map(({ request }) => ({
      ...request,
      selectors: [...request.selectors].sort((a, b) => a.Port < b.Port ? -1 : a.Port === b.Port ? 0 : 1),
    })).sort((a, b) => a.slot - b.slot),
  };
}

function preparationEpoch(ready: () => boolean) {
  let wasReady = ready();
  return createMemo((epoch: number) => {
    const current = ready();
    const completed = current && !wasReady;
    wasReady = current;
    return epoch + Number(completed);
  }, 0);
}

export function staleOutputMapping(reason: unknown): boolean {
  const code = reason && typeof reason === "object" && "code" in reason ? reason.code : undefined;
  return code === "clip.route_facts_stale" || code === "authored.output_facts";
}

export function useOutputPorts(requests: () => NamedPortRequest[]) {
  const request = createMemo(requests, [], { equals: sameRequests });
  const [refresh, setRefresh] = createSignal(0);
  const generation = () => store.documentIdentity().generation;
  const rate = audioIoStore.rateValue;
  const playback = preparationEpoch(() => store.transport().playing && !store.transport().starting);
  const render = preparationEpoch(() => !store.rendering());
  const [proof, setProof] = createSignal<{ current: () => boolean; number: PortNumber }>();
  const pending = () => store.documentLoadPending;
  let invalidateRequest = () => {};
  const invalidate = () => {
    invalidateRequest();
    setProof(undefined);
  };
  createEffect(on([request, generation, rate, pending, playback, render, refresh], ([presets, document, sampleRate, loading]) => {
    invalidate();
    const base = store.moveBase();
    if (!base || !presets.length || loading) return;
    let live = true;
    invalidateRequest = () => { live = false; };
    onCleanup(invalidateRequest);
    const current = () => {
      // A same-path save can advance the base without publishing a new score.
      store.documentDecisionPending();
      return live && document === generation() && sampleRate === rate()
        && !pending() && sameBase(base, store.moveBase());
    };
    void readOutputPorts(base, presets).then(result => {
      if (!current() || !sameBase(result.base, base)) return;
      const byPreset = new Map(result.presets.map(({ preset_id, ports }) =>
        [preset_id, new Map(ports.map(({ selector, number }) => [portKey(selector), number]))]));
      setProof(result.presets.some(({ ports }) => ports.length)
        ? { current, number: (preset, selector) => byPreset.get(preset)?.get(portKey(selector)) }
        : undefined);
    }).catch(() => {});
  }));
  // A note edit can invalidate the proof without changing the selectors.
  // Read again when the inspection changes or playback prepares the ports.
  return {
    number: createMemo((): PortNumber | undefined => {
      const result = proof();
      return result?.current() ? result.number : undefined;
    }),
    refresh: () => setRefresh(version => version + 1),
    invalidate,
    canRefresh: () => request().length > 0 && !pending(),
  };
}

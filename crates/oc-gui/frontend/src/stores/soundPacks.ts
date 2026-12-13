/**
 * Starter sound packs from the signed catalog and the one install that may run
 * at a time. The state lives at module level so an install keeps going, and
 * keeps its result, when the guide moves to another step or closes.
 */
import { createSignal } from "solid-js";
import { installWithProgress } from "./installProgress";
import * as api from "./api";
import type { SoundPackItem, SoundPackProgress } from "./api";
import { localScan } from "./localScan";

export type PackInstallState =
  | { status: "installing"; progress: SoundPackProgress | null; cancelError: string | null }
  | { status: "installed" }
  | { status: "failed"; error: string }
  | { status: "cancelled" };

const [items, setItems] = createSignal<SoundPackItem[]>([]);
const [loaded, setLoaded] = createSignal(false);
const [listError, setListError] = createSignal<string>();
const [states, setStates] = createSignal<Record<string, PackInstallState>>({});
const [active, setActive] = createSignal<string | null>(null);

/** A reset drops every reply from the runs before it. */
let generation = 0;
/** Ids whose cancel the user asked for, so the rejection that follows reads as a cancel. */
const cancelling = new Set<string>();
let cancelPending: (() => boolean) | undefined;

const setState = (id: string, state: PackInstallState) =>
  setStates((previous) => ({ ...previous, [id]: state }));

async function load(): Promise<void> {
  const run = generation;
  try {
    const listing = await api.soundPacksList();
    if (run !== generation) return;
    if (!Array.isArray(listing?.items)) throw new TypeError("sound_packs_list");
    setItems(listing.items);
    setLoaded(true);
    setListError(undefined);
  } catch (cause) {
    if (run !== generation) return;
    setLoaded(false);
    setListError(String(cause));
  }
}

async function install(id: string): Promise<void> {
  if (active() !== null) return;
  const run = generation;
  cancelling.delete(id);
  setActive(id);
  setState(id, { status: "installing", progress: null, cancelError: null });
  const task = installWithProgress<SoundPackProgress>(api.SOUND_PACK_PROGRESS_EVENT, payload => {
    if (run !== generation || payload?.id !== id) return;
    const current = states()[id];
    if (current?.status !== "installing") return;
    setState(id, { ...current, progress: payload });
  }, () => api.soundPackInstall(id));
  cancelPending = task.cancelPending;
  try {
    if (!await task.finished) {
      if (run === generation) setState(id, { status: "cancelled" });
      return;
    }
    if (run !== generation) return;
    setState(id, { status: "installed" });
    // The pack's folder is searched from now on; a fresh count shows it.
    if (localScan.summary()) void localScan.start();
  } catch (cause) {
    if (run !== generation) return;
    setState(id, cancelling.has(id) ? { status: "cancelled" } : { status: "failed", error: String(cause) });
  } finally {
    if (run === generation) {
      cancelPending = undefined;
      cancelling.delete(id);
      setActive(null);
    }
  }
}

async function cancel(id: string): Promise<void> {
  if (active() !== id || cancelPending?.()) return;
  cancelling.add(id);
  try {
    await api.soundPackCancel(id);
  } catch (cause) {
    cancelling.delete(id);
    const current = states()[id];
    if (current?.status === "installing") setState(id, { ...current, cancelError: String(cause) });
  }
}

export const soundPacks = {
  /** Catalog rows, in catalog order; empty until `load` answers or when it fails. */
  items,
  loaded,
  listError,
  /** The pack being installed, if any. */
  active,
  stateOf: (id: string): PackInstallState | undefined => states()[id],
  load,
  install,
  cancel,
  /** Forget everything; tests and a fresh guide use it. */
  reset: () => {
    generation += 1;
    cancelPending?.();
    cancelPending = undefined;
    cancelling.clear();
    setItems([]);
    setListError(undefined);
    setLoaded(false);
    setStates({});
    setActive(null);
  },
};

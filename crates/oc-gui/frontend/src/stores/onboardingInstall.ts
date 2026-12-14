/** One optional download. The editor can still cancel it after the guide closes. */
import { installWithProgress } from "./installProgress";
import { createSignal } from "solid-js";
import * as api from "./api";
import { i18n, type I18nKey } from "./i18n";
import { localScan } from "./localScan";
import { pluginStore } from "./pluginStore";
import { soundPacks } from "./soundPacks";

interface Job {
  id: string;
  name: string;
  kind: "plugin" | "font" | "starter";
  cancelling: boolean;
  cancelPending?: () => boolean;
}
type Result = { key: I18nKey; name: string; error?: string };

const [fonts, setFonts] = createSignal<api.SoundfontItem[]>([]);
const [fontError, setFontError] = createSignal<string>();
const [fontProgress, setFontProgress] = createSignal<api.SoundfontProgress>();
const [reading, setReading] = createSignal(false);
const [active, setActive] = createSignal<Job | null>(null);
const [results, setResults] = createSignal<Record<string, Result>>({});
const [notice, setNotice] = createSignal<Result>();
const [cancelError, setCancelError] = createSignal<string>();
const locked = () => !!active() || soundPacks.active() !== null;
const busy = () => active()?.kind === "starter" ? null : active()?.id ?? null;
const describe = (result: Result) => i18n.t(result.key, { name: result.name, error: result.error ?? "" });

/** An install receipt covers its immediate reread, which can still be stale.
 * Subsequent inventories must be able to report that the item was removed. */
const [receipts, setReceipts] = createSignal<{ catalog: api.PluginCatalog | null; ids: string[] }>();
function installedPlugin(id: string) {
  const current = receipts();
  return current?.catalog === pluginStore.catalog() && current.ids.includes(id);
}

async function loadFonts(added?: api.SoundfontItem) {
  const previous = fonts();
  let next = previous;
  try {
    const listing = await api.soundfontsList();
    const shown = new Set(previous.map(item => item.id));
    next = listing.items.filter(item => item.source === "index" && (!item.installed || shown.has(item.id)));
    setFontError(undefined);
  } catch (cause) {
    setFontError(String(cause));
  }
  if (added) {
    const receipt = { ...added, installed: true };
    next = [receipt, ...next.filter(item => item.id !== added.id)];
  }
  setFonts(next.slice(0, 2));
}

const hasEntries = () => (pluginStore.catalog()?.entries.length ?? 0) > 0;
const listFailed = () => !!pluginStore.error()
  || fontError() !== undefined || soundPacks.listError() !== undefined;
const indexBusy = () => pluginStore.loading() || pluginStore.refreshing() || reading();
const attempted = () => !!(pluginStore.catalog() || pluginStore.error() || pluginStore.refreshError());

/** Even reading sound indexes can inspect files. The guide requires an explicit
 * request, including for the network fallback when there is no cached index. */
async function loadCatalog() {
  if (indexBusy()) return;
  const retry = attempted();
  const retryLists = listFailed();
  setReading(true);
  try {
    if (!retry || pluginStore.error()) await pluginStore.load(true);
    if (!hasEntries()) {
      // Local list retries never trigger an index fetch or wait for its cooldown.
      if (retryLists || pluginStore.error() || pluginStore.refreshBlocked()) return;
      const outcome = await pluginStore.refresh(retry);
      if (retry && outcome && !outcome.changed) await pluginStore.load(true);
    }
    if (hasEntries()) {
      const firstListing = !soundPacks.loaded() && soundPacks.listError() === undefined;
      await Promise.all([
        !retryLists || firstListing || fontError() !== undefined ? loadFonts() : undefined,
        !soundPacks.loaded() ? soundPacks.load() : undefined,
      ]);
    }
  } finally {
    setReading(false);
  }
}

async function run(job: Job, perform: () => Promise<Result>) {
  if (locked()) return;
  setCancelError(undefined);
  setNotice(undefined);
  setResults(previous => {
    const next = { ...previous };
    delete next[job.id];
    return next;
  });
  setActive(job);
  let result: Result;
  try {
    result = await perform();
  } catch (cause) {
    result = job.cancelling
      ? { name: job.name, key: "onboarding.starters.cancelled" }
      : { name: job.name, key: job.kind === "font" ? "soundfont.installFailed" : "onboarding.plugins.failed", error: String(cause) };
  }
  setResults(previous => ({ ...previous, [job.id]: result }));
  setActive(null);
  setNotice(result);
}

function install(entry: api.PluginCatalogEntry) {
  const { id, name } = entry;
  if (installedPlugin(id)) return;
  return run({ id, name, kind: "plugin", cancelling: false }, async () => {
    const outcome = await pluginStore.install(entry);
    if (outcome.status !== "installed") {
      return { name, key: outcome.status === "needs_confirmation"
        ? "onboarding.plugins.needsConfirmation" : "onboarding.plugins.opened" };
    }
    await pluginStore.load(true);
    const catalog = pluginStore.catalog();
    setReceipts(previous => ({
      catalog, ids: previous?.catalog === catalog ? [...previous.ids, id] : [id],
    }));
    if (localScan.summary()) void localScan.start();
    return { name, key: "onboarding.plugins.installed" };
  });
}

function installFont(item: api.SoundfontItem) {
  const { id, name } = item;
  if (fonts().some(font => font.id === id && font.installed)) return;
  const job: Job = { id, name, kind: "font", cancelling: false };
  return run(job, async () => {
    setFontProgress(undefined);
    const task = installWithProgress<api.SoundfontProgress>(api.SOUNDFONT_PROGRESS_EVENT, payload => {
      if (active() === job && payload.id === id) setFontProgress(payload);
    }, () => api.soundfontInstall(id));
    job.cancelPending = task.cancelPending;
    if (!await task.finished) return { name, key: "onboarding.starters.cancelled" };
    await loadFonts(item);
    if (localScan.summary()) void localScan.start();
    return { name, key: "onboarding.plugins.installed" };
  });
}

function installStarter(item: api.SoundPackItem) {
  const { id, name } = item;
  return run({ id, name, kind: "starter", cancelling: false }, async () => {
    await soundPacks.install(id);
    const state = soundPacks.stateOf(id);
    if (state?.status === "failed") return { name, key: "onboarding.starters.installFailed", error: state.error };
    return { name, key: state?.status === "installed" ? "onboarding.starters.done" : "onboarding.starters.cancelled" };
  });
}

async function cancel() {
  const job = active();
  if (!job || job.cancelling) return;
  job.cancelling = true;
  setCancelError(undefined);
  if (job.cancelPending?.()) return;
  try {
    if (job.kind === "starter") {
      await soundPacks.cancel(job.id);
      const state = soundPacks.stateOf(job.id);
      if (state?.status === "installing" && state.cancelError) throw state.cancelError;
    } else {
      await api.cancelInstall(job.id);
    }
  } catch (cause) {
    job.cancelling = false;
    if (active() === job) setCancelError(String(cause));
  }
}

export const guideInstall = {
  fonts, fontError, fontProgress, reading, listFailed, indexBusy, attempted, hasEntries, loadCatalog,
  active, busy, locked, install, installedPlugin, installFont, installStarter, cancel, cancelError,
  notice, describe, dismiss: () => setNotice(undefined),
  result: (id: string) => results()[id],
  reset: () => { setReceipts(undefined); setResults({}); setNotice(undefined); setFonts([]); setFontError(undefined); },
};

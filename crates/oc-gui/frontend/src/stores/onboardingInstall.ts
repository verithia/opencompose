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

async function loadFonts() {
  try {
    const listing = await api.soundfontsList();
    setFonts(listing.items.filter(item => item.source === "index" && !item.installed).slice(0, 2));
    setFontError(undefined);
  } catch (cause) {
    setFontError(String(cause));
  }
}

const hasEntries = () => (pluginStore.catalog()?.entries.length ?? 0) > 0;
const listFailed = () => fontError() !== undefined || soundPacks.listError() !== undefined;
const indexBusy = () => pluginStore.loading() || pluginStore.refreshing() || reading();
const attempted = () => !!(pluginStore.catalog() || pluginStore.error() || pluginStore.refreshError());

/** Even reading sound indexes can inspect files. The guide requires an explicit
 * request, including for the network fallback when there is no cached index. */
async function loadCatalog() {
  if (indexBusy()) return;
  const retry = attempted();
  setReading(true);
  try {
    if (!retry) await pluginStore.load();
    if (!hasEntries()) {
      const outcome = await pluginStore.refresh(retry);
      if (retry && !outcome?.changed) await pluginStore.load(true);
    }
    if (hasEntries()) {
      // A list failure must not invalidate a successful sibling or refresh the index again.
      const retryLists = listFailed();
      await Promise.all([
        !retryLists || fontError() !== undefined ? loadFonts() : undefined,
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
  return run({ id, name, kind: "plugin", cancelling: false }, async () => {
    const outcome = await pluginStore.install(entry);
    if (outcome.status !== "installed") {
      return { name, key: outcome.status === "needs_confirmation"
        ? "onboarding.plugins.needsConfirmation" : "onboarding.plugins.opened" };
    }
    await pluginStore.load(true);
    void localScan.start();
    return { name, key: "onboarding.plugins.installed" };
  });
}

function installFont(item: api.SoundfontItem) {
  const { id, name } = item;
  const job: Job = { id, name, kind: "font", cancelling: false };
  return run(job, async () => {
    setFontProgress(undefined);
    const task = installWithProgress<api.SoundfontProgress>(api.SOUNDFONT_PROGRESS_EVENT, payload => {
      if (active() === job && payload.id === id) setFontProgress(payload);
    }, () => api.soundfontInstall(id));
    job.cancelPending = task.cancelPending;
    if (!await task.finished) return { name, key: "onboarding.starters.cancelled" };
    await loadFonts();
    void localScan.start();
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
  active, busy, locked, install, installFont, installStarter, cancel, cancelError,
  notice, describe, dismiss: () => setNotice(undefined),
  result: (id: string) => results()[id],
  reset: () => { setResults({}); setNotice(undefined); setFonts([]); setFontError(undefined); },
};

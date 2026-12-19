/**
 * The space the open project's edit history occupies, and the size past which
 * the History tab and the status bar offer to clear older entries. Nothing is
 * ever cleared without the person's action.
 */
import { createSignal } from "solid-js";
import type { HistoryInfo } from "../types/undo";
import { measureHistory } from "../utils/historyTiming";
import * as api from "./api";
import { store } from "./project";

const NOTICE_KEY = "opencompose.history.noticeBytes";
/** Default size of the notice: 1 GiB. */
export const DEFAULT_NOTICE_BYTES = 1024 ** 3;

function storedNoticeBytes(): number {
  const stored = Number(globalThis.localStorage?.getItem(NOTICE_KEY));
  return Number.isFinite(stored) && stored > 0 ? stored : DEFAULT_NOTICE_BYTES;
}

const [loaded, setLoaded] = createSignal<{ owner: string; info: HistoryInfo }>();
const [noticeBytes, setNoticeBytesSignal] = createSignal(storedNoticeBytes());

let request = 0;
let cached: string | undefined;
let reading: { key: string; promise: Promise<void> } | undefined;
const owner = () => `${store.documentIdentity().generation}:${store.filePath()}`;

function info(): HistoryInfo | null {
  const current = loaded();
  return current?.owner === owner() ? current.info : null;
}

/** Read the size again, e.g. after a project opened or the history was cleared. */
function refresh(force = false): Promise<void> {
  if (store.documentLoadPending) return Promise.resolve();
  const document = owner();
  const revision = store.documentRevision();
  if (revision < 0) return Promise.resolve();
  const key = `${document}:${revision}`;
  if (reading?.key === key) return reading.promise;
  if (!force && cached === key) return Promise.resolve();
  const token = ++request;
  const current = () => token === request && document === owner()
    && revision === store.documentRevision() && !store.documentLoadPending;

  async function read(retry: boolean) {
    const start = performance.now();
    try {
      const next = await api.historyInfo(revision);
      if (!current() || !next || typeof next.bytes !== "number") return;
      measureHistory("storage", start);
      setLoaded({ owner: document, info: next });
      cached = next.pending && !retry ? undefined : key;
      if (next.pending && retry) {
        // Storage reflects persisted bytes. Give the periodic writer a chance
        // to settle while keeping the already reported size visible.
        setTimeout(() => { if (current()) void read(false); }, 1250);
      }
    } catch {
      if (!retry && current()) cached = undefined;
    }
  }
  const promise = read(true).finally(() => {
    if (reading?.promise === promise) reading = undefined;
  });
  reading = { key, promise };
  return promise;
}

/** Adopt a size a command already reported, without a second read. */
function adopt(next: HistoryInfo): void {
  if (!next || typeof next.bytes !== "number") return;
  request += 1;
  reading = undefined;
  const document = owner();
  cached = next.pending ? undefined : `${document}:${store.documentRevision()}`;
  setLoaded({ owner: document, info: next });
}

function setNoticeBytes(bytes: number) {
  if (!Number.isFinite(bytes) || bytes <= 0) return;
  setNoticeBytesSignal(bytes);
  globalThis.localStorage?.setItem(NOTICE_KEY, String(bytes));
}

/** Whether the history has grown past the notice size. */
function overNotice(): boolean {
  const current = info();
  return !!current && current.journaled && current.bytes > noticeBytes();
}

export const historyStorage = { info, refresh, adopt, noticeBytes, setNoticeBytes, overNotice };

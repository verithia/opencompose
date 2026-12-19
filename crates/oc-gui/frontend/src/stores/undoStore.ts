import { createSignal } from "solid-js";
import type { ProjectSnapshot } from "../types/project";
import type { HistoryBrief, HistoryStep, HistoryUpdate, UndoHistoryEntry } from "../types/undo";
import { measureHistory } from "../utils/historyTiming";
import * as api from "./api";
import type { EditReply } from "./clipReply";
import { isPackedEditReply } from "./clipReplyTransport";

/** How long the footer keeps an undo's line. */
export const HISTORY_NOTICE_MS = 4000;

/** What the footer says after a history step. */
export type HistoryNotice =
  | { kind: "undid" | "redid"; brief: HistoryBrief }
  | { kind: "agent_editing" };

/** The pages of the history the History tab has loaded, newest first. */
export interface HistoryView {
  entries: UndoHistoryEntry[];
  total: number;
  applied: number;
  journaled: boolean;
}

const EMPTY_VIEW: HistoryView = { entries: [], total: 0, applied: 0, journaled: false };

/**
 * Apply an update to the view it was asked for: keep the held levels the
 * backend reports unchanged, with their applied state at the new cursor, under
 * the newer levels it sent. Unchanged entries keep their identity.
 */
export function mergeHistoryUpdate(base: HistoryView, update: HistoryUpdate): HistoryView {
  const kept = base.entries
    .filter(entry => entry.index <= update.kept)
    .map(entry => {
      const applied = entry.index <= update.applied;
      return entry.applied === applied ? entry : { ...entry, applied };
    });
  return {
    entries: [...update.entries, ...kept],
    total: update.total,
    applied: update.applied,
    journaled: update.journaled,
  };
}

/** The ids a view holds, oldest first, from its oldest level; none if any is missing. */
function heldIds(view: HistoryView): { from: number; known: number[] } | null {
  const oldest = view.entries.at(-1);
  if (!oldest) return null;
  const known: number[] = [];
  for (let at = view.entries.length - 1; at >= 0; at--) {
    const id = view.entries[at].id;
    if (typeof id !== "number") return null;
    known.push(id);
  }
  return { from: oldest.index, known };
}

export function createUndoStore(
  applySnapshot: (snapshot: ProjectSnapshot) => boolean | void,
  setError: (message: string) => void,
  context: () => string | number = () => 0,
  currentRevision: () => number | null = () => 0,
  reserveStep?: () => (() => void) | null | undefined,
  resolveReply: (reply: EditReply) => ProjectSnapshot | Promise<ProjectSnapshot> = reply =>
    isPackedEditReply(reply) || reply.edit_patch ? api.getProject() : reply,
  /**
   * The open document without its revision. A view loaded at an older
   * revision of the same document is the base its next read updates.
   */
  documentContext: () => string | number = context,
) {
  const [undoState, setUndoState] = createSignal<{ canUndo: boolean; canRedo: boolean }>({
    canUndo: false,
    canRedo: false,
  });

  const [loaded, setLoaded] = createSignal<{ owner: string | number; document: string | number; view: HistoryView }>();
  // A stale page loses its actions immediately, even if the next read fails.
  function historyView(): HistoryView {
    const page = loaded();
    return page && ownsContext(page.owner) ? page.view : EMPTY_VIEW;
  }
  const [notice, setNotice] = createSignal<HistoryNotice | null>(null);
  let noticeTimer: ReturnType<typeof setTimeout> | undefined;
  /** Open History views; with none, an edit reads no history page. */
  let watchers = 0;

  let stateRequest = 0;
  let historyRequest = 0;
  let reading: { request: number; owner: string | number } | undefined;
  let olderPage: HistoryView | undefined;
  const ownsContext = (owner: string | number) => owner === context();

  function showNotice(next: HistoryNotice) {
    setNotice(next);
    if (noticeTimer !== undefined) clearTimeout(noticeTimer);
    noticeTimer = setTimeout(() => { setNotice(null); noticeTimer = undefined; }, HISTORY_NOTICE_MS);
  }

  /**
   * Read the newest levels. A view of the same document loaded at an earlier
   * revision asks only for the levels it does not hold unchanged.
   */
  async function readHistory(request: number, owner: string | number) {
    if (request !== historyRequest || !ownsContext(owner)) return;
    const revision = currentRevision();
    if (revision === null) return;
    const document = documentContext();
    const previous = loaded();
    const base = previous && previous.document === document ? previous.view : undefined;
    const held = base ? heldIds(base) : null;
    const read = { request, owner };
    reading = read;
    const started = performance.now();
    const current = () => request === historyRequest && ownsContext(owner) && currentRevision() === revision;
    try {
      if (base && held) {
        const update = await api.historySince(revision, held.from, held.known);
        if (current() && update && Array.isArray(update.entries)) {
          measureHistory("update", started);
          setLoaded({ owner, document, view: mergeHistoryUpdate(base, update) });
        }
        return;
      }
      const page = await api.historyPage(revision);
      if (current() && page && Array.isArray(page.entries)) {
        measureHistory("first-page", started);
        setLoaded({ owner, document, view: page });
      }
    } catch { /* ignore */ }
    finally {
      if (reading === read) reading = undefined;
    }
  }

  async function refreshUndoState() {
    const request = ++stateRequest;
    const history = ++historyRequest;
    const owner = context();
    try {
      const state = await api.getUndoState();
      if (request !== stateRequest || !ownsContext(owner)) return;
      setUndoState({ canUndo: state.can_undo, canRedo: state.can_redo });
    } catch { /* ignore */ }
    if (watchers > 0 && request === stateRequest && ownsContext(owner)) await readHistory(history, owner);
  }

  async function refreshHistory() {
    await readHistory(++historyRequest, context());
  }

  /** Append the page older than the oldest loaded entry. */
  async function loadOlderHistory() {
    const current = historyView();
    const oldest = current.entries.at(-1);
    if (!oldest || oldest.index <= 1 || olderPage === current) return;
    const request = historyRequest;
    const owner = context();
    const revision = currentRevision();
    if (revision === null) return;
    const stillCurrent = () => request === historyRequest && ownsContext(owner)
      && currentRevision() === revision && historyView() === current;
    olderPage = current;
    try {
      const page = await api.historyPage(revision, oldest.index - 1);
      if (!stillCurrent()) return;
      if (page.total !== current.total || page.applied !== current.applied) {
        await refreshAfterPrune();
        return;
      }
      setLoaded({ owner, document: documentContext(), view: { ...page, entries: [...current.entries, ...page.entries] } });
    } catch (e) {
      if (stillCurrent()) setError(String(e));
    } finally {
      if (olderPage === current) olderPage = undefined;
    }
  }

  function refreshVisibleHistory() {
    if (!watchers) return;
    // Most snapshots start refreshUndoState immediately. A save or reload
    // can advance the revision without scheduling that status read.
    const request = historyRequest;
    queueMicrotask(() => {
      if (watchers && request === historyRequest) ensureHistory();
    });
  }

  function ensureHistory() {
    const pending = reading?.request === historyRequest && ownsContext(reading.owner);
    if (historyView() === EMPTY_VIEW && !pending) void refreshHistory();
  }

  /** A History view is open; returns the call that closes it. */
  function watchHistory(): () => void {
    watchers += 1;
    ensureHistory();
    let closed = false;
    return () => {
      if (closed) return;
      closed = true;
      watchers -= 1;
    };
  }

  // One sequence follows the revisions produced by its own accepted steps.
  // A new document or independent edit starts a separate sequence immediately.
  type Sequence = { owner: string | number; tail?: Promise<void> };
  let sequence: Sequence | undefined;

  async function step(
    run: (revision: number) => Promise<HistoryStep<EditReply>>,
    kind: "undid" | "redid" | "jumped",
  ) {
    if (currentRevision() === null) return;
    const group: Sequence = sequence && ownsContext(sequence.owner) ? sequence : { owner: context() };
    sequence = group;
    const current = () => sequence === group && ownsContext(group.owner);
    let refresh: Promise<void> | undefined;

    async function dispatch() {
      if (!current()) return;
      const revision = currentRevision();
      if (revision === null) return;
      const release = reserveStep?.();
      if (release === null) return;
      try {
        const answer = await run(revision);
        if (!current()) return;
        if (answer.status === "refused") {
          if (answer.reason === "agent_editing") {
            sequence = undefined;
            showNotice({ kind: "agent_editing" });
          }
          return;
        }
        const resolved = resolveReply(answer.snapshot);
        const snapshot = resolved instanceof Promise ? await resolved : resolved;
        if (!current()) return;
        if (applySnapshot(snapshot) === false) {
          if (sequence === group) sequence = undefined;
          return;
        }
        if (snapshot.document_start !== answer.snapshot.document_start || snapshot.revision !== answer.snapshot.revision ||
          snapshot.content_epoch !== answer.snapshot.content_epoch) {
          // Recovery may have caught up to an independent edit. Queued steps
          // still belong to the older history cursor.
          if (sequence === group) sequence = undefined;
          refresh = refreshUndoState();
          return;
        }
        group.owner = context();
        if (kind !== "jumped" && answer.brief) showNotice({ kind, brief: answer.brief });
        // Reads already have request guards. Never block the next shortcut on a page.
        refresh = refreshUndoState();
      } catch (e) {
        if (!current()) return;
        sequence = undefined;
        setError(String(e));
      } finally { release?.(); }
    }

    const turn = group.tail ? group.tail.then(dispatch) : dispatch();
    group.tail = turn;
    await turn;
    if (sequence === group && group.tail === turn) sequence = undefined;
    await refresh;
  }

  const undo = () => step(api.historyUndo, "undid");
  const redo = () => step(api.historyRedo, "redid");
  /** Jump so `level` entries are applied; 0 is before the oldest kept one. */
  async function restoreUndoLevel(level: number, entry?: UndoHistoryEntry) {
    const page = historyView();
    if (page === EMPTY_VIEW || (entry && !page.entries.includes(entry))) return;
    await step(revision => api.historyJump(level, revision, page.total), "jumped");
  }

  // Clearing retained levels changes their indices, but does not cancel
  // acknowledgements of unrelated Undo/Redo commands already in flight.
  function refreshAfterPrune() {
    setLoaded(undefined);
    return refreshUndoState();
  }

  function clearUndoHistory() {
    sequence = undefined;
    setUndoState({ canUndo: false, canRedo: false });
    void refreshAfterPrune();
  }

  return {
    undoState,
    historyView,
    historyNotice: notice,
    refreshUndoState,
    refreshHistory,
    refreshVisibleHistory,
    refreshAfterPrune,
    loadOlderHistory,
    watchHistory,
    undo,
    redo,
    restoreUndoLevel,
    clearUndoHistory,
  };
}

import { createComputed, createRoot, createSignal } from "solid-js";
import { listen } from "@tauri-apps/api/event";
import type { ProjectSnapshot } from "../types/project";
import { store } from "./project";
import { log } from "./log";
import { i18n } from "./i18n";
import { getProject, terminalEditAnswer, type TerminalEditStamp } from "./projectApi";

const [attachedGeneration, setAttachedGeneration] = createSignal<number>();
export const terminalAttached = () => attachedGeneration() === store.documentIdentity().generation;
const setTerminalAttached = (attached: boolean) =>
  setAttachedGeneration(attached ? store.documentIdentity().generation : undefined);

type Check = TerminalEditStamp & { reply: string };
type Grant = { generation: number; request: Check; released?: TerminalEditStamp; retry?: boolean };

// A granted write survives listener and panel remounts. Only a replacement
// document or its own completion can retire it, never another client's reply.
const [grant, setGrant] = createSignal<Grant>();

// A same-revision inverse advances only the content epoch.
function reached(snapshot: Partial<TerminalEditStamp>, end: TerminalEditStamp) {
  return snapshot.document_start === end.document_start &&
    snapshot.revision !== undefined && snapshot.revision >= end.revision &&
    snapshot.content_epoch !== undefined && snapshot.content_epoch >= end.content_epoch;
}

function current() {
  const owner = grant();
  if (!owner || owner.generation !== store.documentIdentity().generation) return;
  if (owner.released && reached(store.clockTarget(), owner.released)) return;
  return owner;
}
export const terminalEditing = () => !!current();
export const terminalRefreshNeeded = () => !!current()?.retry;

async function refresh(owner: Grant) {
  try {
    const snapshot = await getProject();
    if (current() !== owner) return;
    if (snapshot.transaction_id == null && snapshot.document_start === owner.request.document_start &&
        reached(snapshot, owner.released ?? owner.request)) {
      store.applyExternalSnapshot(snapshot);
      if (current() !== owner) return;
      // If the answer itself failed in transit, only a fresh read can
      // establish a base. Never replay the mutation or grant.
      if (!owner.released && !store.documentLoadPending) {
        const live = store.clockTarget();
        if (live.revision === snapshot.revision && live.content_epoch === snapshot.content_epoch) {
          setGrant(undefined);
          return;
        }
      }
    }
  } catch (error) {
    log.warn("project", String(error));
  }
  if (current() === owner) setGrant({ ...owner, retry: true });
}

export function retryTerminalRefresh() {
  const owner = current();
  if (!owner?.retry) return;
  const checking = { ...owner, retry: false };
  setGrant(checking);
  void refresh(checking);
}

async function answer(request: Check, ready: boolean) {
  const reply = request?.reply;
  if (typeof reply !== "string" || !/^terminal-ready-[a-f0-9]{64}$/.test(reply)) return;
  const pending = current();
  if (pending?.request.reply === reply) return;
  const live = store.clockTarget();
  const valid = [request.document_start, request.content_epoch, request.revision]
    .every(n => Number.isSafeInteger(n) && n >= 0);
  const accept = ready && !pending && valid && live.document_start === request.document_start &&
    live.content_epoch === request.content_epoch && store.acceptsTerminalEdit(request.revision);
  if (!accept) {
    try { await terminalEditAnswer(reply, false); }
    catch (error) { log.warn("project", String(error)); }
    return;
  }

  // Disable the authored surfaces synchronously, before acknowledging.
  const owner = { generation: live.generation, request };
  setGrant(owner);
  setTerminalAttached(true);
  let released: TerminalEditStamp | null | undefined;
  try { released = await terminalEditAnswer(reply, true); }
  catch (error) { log.warn("project", String(error)); }
  if (current() !== owner) return;
  if (released === null) {
    setGrant(undefined);
    return;
  }
  const completed = { ...owner, released };
  setGrant(completed);
  if (current() === completed) await refresh(completed);
  if (!released && store.documentIdentity().generation === live.generation)
    store.setError(i18n.t("status.terminalUnknown"));
}

export interface ExternalProjectChange {
  snapshot: ProjectSnapshot;
  replaces_document: boolean;
}

/** External tool edits already own their backend history entry. */
export function mountExternalProjectChanges(startupReady: Promise<unknown>): () => void {
  // Save As changes the backend project lock without replacing the open
  // document. The attachment must stay cleared even if a later save returns
  // to the previous path.
  const stopWatchingDocument = createRoot(dispose => {
    // Drop the cached nonce once the document has caught up. Subsequent
    // project revisions need no per-row admission checks.
    createComputed(() => {
      if (grant() && !current()) setGrant(undefined);
    });
    let previous = store.filePath();
    createComputed(() => {
      const current = store.filePath();
      if (current !== previous) setTerminalAttached(false);
      previous = current;
    });
    return dispose;
  });
  let alive = true;
  let ready = false;
  let pending: ExternalProjectChange | undefined;
  let unlisten: (() => void) | undefined;
  void listen<ExternalProjectChange>("agent_project_changed", ({ payload }) => {
    if (!alive) return;
    if (ready) store.applyExternalSnapshot(payload.snapshot, payload.replaces_document);
    else if (!pending || payload.snapshot.revision > pending.snapshot.revision ||
      (payload.snapshot.revision === pending.snapshot.revision &&
        (payload.snapshot.save_epoch ?? 0) > (pending.snapshot.save_epoch ?? 0))) {
      pending = {
        ...payload,
        replaces_document: payload.replaces_document || !!pending?.replaces_document
          && (pending.snapshot.file_path === payload.snapshot.file_path ||
            (pending.snapshot.document_start !== undefined && pending.snapshot.document_start === payload.snapshot.document_start)),
      };
    }
  }).then(release => {
    if (alive) unlisten = release;
    else release();
  }).catch(error => { if (alive) log.warn("project", String(error)); });
  const terminal = [
    listen<boolean>("terminal_attachment", ({ payload }) => {
      if (alive) setTerminalAttached(payload);
    }),
    listen<Check>("terminal_edit_check", ({ payload }) => {
      if (alive) void answer(payload, ready);
    }),
  ];
  for (const listener of terminal) void listener.catch(error => log.warn("project", String(error)));
  void startupReady.then(() => {
    if (!alive) return;
    ready = true;
    if (pending) store.applyExternalSnapshot(pending.snapshot, pending.replaces_document);
    pending = undefined;
  }).catch(error => { if (alive) log.warn("project", String(error)); });
  return () => {
    stopWatchingDocument();
    alive = false;
    pending = undefined;
    setTerminalAttached(false);
    unlisten?.();
    for (const listener of terminal) void listener.then(release => release(), () => {});
  };
}

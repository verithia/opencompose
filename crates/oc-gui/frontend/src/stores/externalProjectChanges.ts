import { createComputed, createRoot, createSignal, onCleanup } from "solid-js";
import { listen } from "@tauri-apps/api/event";
import type { EditReply } from "./clipReply";
import { isPackedEditReply } from "./clipReplyTransport";
import { dialogOpen } from "./dialog";
import { holdDocumentWrite } from "./documentAdmission";
import { store } from "./project";
import { log } from "./log";
import { i18n } from "./i18n";
import { getProject, terminalEditAnswer, type TerminalEditStamp } from "./projectApi";

const [attachedGeneration, setAttachedGeneration] = createSignal<number>();
export const terminalAttached = () => attachedGeneration() === store.documentIdentity().generation;
const setTerminalAttached = (attached: boolean) =>
  setAttachedGeneration(attached ? store.documentIdentity().generation : undefined);

type Check = TerminalEditStamp & { reply: string };

// Undefined is still awaiting a decision. Null confirms the vote has
// retired without a known version, so it always needs a project read.
type Grant = { request: Check; released?: TerminalEditStamp | null; recovery?: "retry" | "syncing" };

// A granted write survives listener and panel remounts. Only a replacement
// document or its own completion can retire it, never another client's reply.
const [grant, setGrant] = createSignal<Grant>();
const PUBLICATION_GRACE_MS = 100;

function validStamp(s: Partial<TerminalEditStamp>): s is TerminalEditStamp {
  return [s.document_start, s.content_epoch, s.revision].every(n =>
    n !== undefined && Number.isSafeInteger(n) && n >= 0);
}

// A same-revision inverse advances only the content epoch.
function reached(snapshot: Partial<TerminalEditStamp>, end: TerminalEditStamp) {
  return snapshot.document_start === end.document_start &&
    snapshot.revision !== undefined && snapshot.revision >= end.revision &&
    snapshot.content_epoch !== undefined && snapshot.content_epoch >= end.content_epoch;
}

function covers(snapshot: TerminalEditStamp, floor: TerminalEditStamp) {
  return reached(snapshot, floor) ||
    (snapshot.document_start !== floor.document_start && snapshot.document_start > floor.revision &&
      snapshot.document_start <= snapshot.revision);
}

function current() {
  const owner = grant();
  if (!owner) return;
  // A full remount creates a fresh UI generation even for the same document.
  const live = store.clockTarget();
  if (live.document_start !== owner.request.document_start) return;
  if (!store.documentLoadPending && owner.released && reached(live, owner.released)) return;
  return owner;
}
export const terminalEditing = () => !!current();
// The protocol owns the writer until its acknowledgement and publication settle.
holdDocumentWrite(terminalEditing, "clip");
// A bridge call can remain unsettled. Offer the same recovery as a rejected
// call without invalidating a slow but otherwise valid acknowledgement.
const [delayed, setDelayed] = createSignal<Grant>();
export function terminalRefreshNeeded() {
  const owner = current();
  return !!owner && (owner.recovery === "retry" || delayed() === owner);
}

export function terminalSynchronizing() {
  const owner = current();
  return !!owner && (owner.released !== undefined || owner.recovery !== undefined);
}

async function refresh(owner: Grant): Promise<"applied" | "retry" | "superseded"> {
  const generation = store.documentIdentity().generation;
  try {
    const snapshot = await getProject();
    if (current() !== owner) return "superseded";
    const floor = owner.released ?? owner.request;
    // A newer installation starts at its installation revision. It may
    // have won after the check and missed the listener. A local Open
    // still owns its own installation and any pending draft decision.
    const live = store.clockTarget();
    if (!store.documentLoadPending && live.generation === generation && snapshot.transaction_id == null &&
        validStamp(snapshot) && validStamp(live) && covers(snapshot, floor) && covers(snapshot, live)) {
      const replaces = snapshot.document_start !== live.document_start;
      store.applyExternalSnapshot(snapshot, replaces);
      if (current() !== owner) return "applied";
      // A matching no-op read has no publication event.
      const now = store.clockTarget();
      if (now.document_start === snapshot.document_start && now.revision === snapshot.revision &&
          now.content_epoch === snapshot.content_epoch && store.dslSource() === snapshot.dsl_source) {
        setGrant(undefined);
        return "applied";
      }
    }
  } catch (error) {
    log.warn("project", String(error));
  }
  if (current() !== owner) return "superseded";
  setGrant({ ...owner, recovery: "retry" });
  return "retry";
}

async function vote(owner: Grant, accept: boolean): Promise<void> {
  let released: TerminalEditStamp | null;
  try {
    released = await terminalEditAnswer(owner.request.reply, accept);
  } catch (error) {
    log.warn("project", String(error));
    if (current() !== owner) return;
    // An IPC failure may precede the writer taking its lock. A refusal
    // with the same nonce joins the writer or retires its pending vote.
    // Never retry a yes, or read the project before this fence completes.
    if (accept) return vote(owner, false);
    setGrant({ ...owner, recovery: "retry" });
    return;
  }
  if (current() !== owner) return;
  const completed = { ...owner, released };
  setGrant(completed);
  if (current() !== completed) return;
  // The backend emits before releasing the permit, but the event and invoke
  // reply can reach the webview in either order.
  if (accept && released) {
    await new Promise<void>(resolve => setTimeout(resolve, PUBLICATION_GRACE_MS));
  }
  // A publication can retire this read and admit another writer in the same document.
  if (current() !== completed || await refresh(completed) === "superseded") return;
  if (!accept && store.clockTarget().document_start === owner.request.document_start)
    store.setError(i18n.t("status.terminalUnknown"));
}

export function retryTerminalRefresh() {
  const owner = current();
  if (!owner || !terminalRefreshNeeded()) return;
  const checking: Grant = { ...owner, recovery: "syncing" };
  setGrant(checking);
  if (checking.released === undefined) void vote(checking, false);
  else void refresh(checking);
}

async function answer(request: Check, ready: boolean) {
  const reply = request?.reply;
  if (typeof reply !== "string" || !/^terminal-ready-[a-f0-9]{64}$/.test(reply)) return;
  const pending = current();
  if (pending?.request.reply === reply) return;
  const live = store.clockTarget();
  const accept = ready && !pending && validStamp(request) && live.document_start === request.document_start &&
    live.content_epoch === request.content_epoch && store.acceptsTerminalEdit(request.revision);
  if (!accept) {
    try { await terminalEditAnswer(reply, false); }
    catch (error) { log.warn("project", String(error)); }
    return;
  }

  // Disable the authored surfaces synchronously, before acknowledging.
  const owner = { request };
  setGrant(owner);
  await vote(owner, true);
}

export interface ExternalProjectChange {
  snapshot: EditReply;
  replaces_document: boolean;
}

function newerPublication(next: EditReply, queued: EditReply): boolean {
  if (next.revision !== queued.revision) return next.revision > queued.revision;
  if ((next.save_epoch ?? 0) !== (queued.save_epoch ?? 0))
    return (next.save_epoch ?? 0) > (queued.save_epoch ?? 0);
  // An inverse can advance the next edit base without a new revision or save.
  const packed = isPackedEditReply(next) || isPackedEditReply(queued);
  return (packed || !!next.authored && !!queued.authored) && next.transaction_id == null &&
    validStamp(next) && validStamp(queued) && next.document_start === queued.document_start &&
    next.file_path === queued.file_path && (packed || next.edit_patch || queued.edit_patch || next.dsl_source === queued.dsl_source) &&
    next.content_epoch > queued.content_epoch;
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
    createComputed(() => {
      const owner = grant();
      if (!owner || owner.recovery === "retry") return;
      const timer = setTimeout(() => {
        if (current() === owner) setDelayed(owner);
      }, 5000);
      onCleanup(() => {
        clearTimeout(timer);
        setDelayed(stale => stale === owner ? undefined : stale);
      });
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
    if (ready) void store.applyAgentEditReply(payload.snapshot, { replacesDocument: payload.replaces_document, current: () => alive });
    else if (!pending || newerPublication(payload.snapshot, pending.snapshot)) {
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
      if (alive) void answer(payload, ready && !dialogOpen());
    }),
  ];
  for (const listener of terminal) void listener.catch(error => log.warn("project", String(error)));
  void startupReady.then(() => {
    if (!alive) return;
    ready = true;
    if (pending) void store.applyAgentEditReply(pending.snapshot, { replacesDocument: pending.replaces_document, current: () => alive });
    pending = undefined;
  }).catch(error => { if (alive) log.warn("project", String(error)); });
  return () => {
    stopWatchingDocument();
    alive = false;
    pending = undefined;
    // Reinstalling listeners is not a detach. Only the attachment event,
    // a path change or a replacement may change the badge.
    unlisten?.();
    for (const listener of terminal) void listener.then(release => release(), () => {});
  };
}

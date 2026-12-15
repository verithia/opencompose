import { createComputed, createRoot, createSignal } from "solid-js";
import { emit, listen } from "@tauri-apps/api/event";
import type { ProjectSnapshot } from "../types/project";
import { store } from "./project";
import type { ClipBase } from "./projectApi";
import { log } from "./log";

const [attachedGeneration, setAttachedGeneration] = createSignal<number>();
export const terminalAttached = () => attachedGeneration() === store.documentIdentity().generation;
const setTerminalAttached = (attached: boolean) =>
  setAttachedGeneration(attached ? store.documentIdentity().generation : undefined);

export interface ExternalProjectChange {
  snapshot: ProjectSnapshot;
  replaces_document: boolean;
  terminal_placement_base?: ClipBase;
}

/** External tool edits already own their backend history entry. */
export function mountExternalProjectChanges(startupReady: Promise<unknown>): () => void {
  // Save As changes the backend project lock without replacing the open
  // document. The attachment must stay cleared even if a later save returns
  // to the previous path.
  const stopWatchingPath = createRoot(dispose => {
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
    if (ready) store.applyExternalSnapshot(payload.snapshot, payload.replaces_document,
      terminalAttached() ? payload.terminal_placement_base : undefined);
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
    listen<{ revision: number; reply: string }>("terminal_edit_check", ({ payload }) => {
      if (!alive || !/^terminal-ready-[a-f0-9]{64}$/.test(payload.reply)) return;
      setTerminalAttached(true);
      void emit(payload.reply, ready && store.acceptsTerminalEdit(payload.revision))
        .catch(error => log.warn("project", String(error)));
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
    stopWatchingPath();
    alive = false;
    pending = undefined;
    setTerminalAttached(false);
    unlisten?.();
    for (const listener of terminal) void listener.then(release => release(), () => {});
  };
}

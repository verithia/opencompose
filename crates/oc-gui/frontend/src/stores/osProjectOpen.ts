/** OS-open notifications wake a durable backend queue; document guards run here. */
import { createEffect, createSignal } from "solid-js";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { store, type DocumentDecision } from "./project";
import { workspaceStore } from "./workspace";

interface ProjectOpenRequest { id: number; path: string }
function request(value: unknown): ProjectOpenRequest | null {
  if (!value || typeof value !== "object") return null;
  const candidate = value as Partial<ProjectOpenRequest>;
  return typeof candidate.id === "number" && Number.isSafeInteger(candidate.id) && candidate.id > 0
    && typeof candidate.path === "string" && /\.ocp$/i.test(candidate.path)
    && (/^\//.test(candidate.path) || /^[a-z]:[\\/]/i.test(candidate.path) || /^\\\\/.test(candidate.path))
    ? candidate as ProjectOpenRequest : null;
}

async function peek() {
  return request(await invoke<unknown>("peek_project_open_request"));
}

/** Check for a launch document without consuming it ahead of the normal guards. */
export async function hasQueuedProject(): Promise<boolean> {
  try {
    return !!await peek();
  } catch {
    // The regular delivery path reports bridge errors.
    return false;
  }
}

/** Register before startup completes; consume only afterward, with acknowledgment. */
export function mountOsProjectOpen(startupReady: Promise<unknown>, modal: () => boolean = () => false): () => void {
  const blocked = () => modal() || store.documentDecisionPending();
  const [ready, setReady] = createSignal(false);
  let alive = true, running = false, rerun = false;
  let unlisten: (() => void) | undefined;
  let held: DocumentDecision | null = null;
  let handled: number | undefined;
  async function acknowledge(id: number) {
    await invoke("acknowledge_project_open_request", { id });
    handled = undefined;
  }

  const drain = async () => {
    rerun = true;
    if (running || !ready() || blocked()) return;
    running = true;
    try {
      do {
        rerun = false;
        while (alive && !blocked()) {
          const pending = await peek();
          if (!pending || !alive || blocked()) break;
          if (handled === pending.id) {
            await acknowledge(pending.id);
            continue;
          }
          const owner = store.beginDocumentDecision();
          if (!owner) break;
          held = owner;
          try {
            // Duplicate delivery of the current document is only a focus request.
            if ((pending.path !== store.filePath() || !store.authored()) &&
                await store.confirmDiscardChanges(owner) && alive) {
              await store.openFile(pending.path, "clip", owner, {
                restoreWorkspace: true,
                publishWorkspace: workspaceStore.publishScope,
              });
            }
          } finally {
            try {
              handled = pending.id;
              if (alive) await acknowledge(pending.id);
            } finally {
              held = null;
              owner.release();
            }
          }
        }
      } while (alive && rerun && !blocked());
    } catch (error) {
      if (alive) store.setError(String(error));
    } finally { running = false; }
  };
  void listen("project_open_requested", () => { void drain(); }).then(dispose => {
    if (!alive) dispose();
    else { unlisten = dispose; void drain(); }
  }).catch(error => { if (alive) store.setError(String(error)); });
  void startupReady.then(() => { if (alive) setReady(true); }).catch(error => {
    if (alive) store.setError(String(error));
  });
  createEffect(() => { if (ready() && !blocked()) void drain(); });
  return () => {
    alive = false;
    unlisten?.();
    held?.release();
  };
}

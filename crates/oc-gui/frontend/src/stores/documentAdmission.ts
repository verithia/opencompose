import { createSignal, onCleanup } from "solid-js";

// Claims describe live input and submitted writes without storing project content.
// A draft's reader returns a stable value while the input is unchanged.
export type DraftReader = () => unknown;
type DraftScope = "document" | "terminal" | "clip" | "note" | "sample";
type WriteScope = "document" | "clip";
const drafts = new Set<{ read: DraftReader; scope: DraftScope }>();
const [changed, setChanged] = createSignal(0);
const writes = new Set<{ current: () => boolean; scope: WriteScope }>();

export function useDocumentDraft(read: DraftReader, scope: DraftScope = "document") {
  const claim = { read, scope };
  drafts.add(claim);
  setChanged(value => value + 1);
  onCleanup(() => {
    drafts.delete(claim);
    setChanged(value => value + 1);
  });
  return read;
}

function hasScopedDraft(scopes: DraftScope[], owner?: DraftReader) {
  changed();
  for (const { read, scope } of drafts) {
    if (scopes.includes(scope) && read !== owner && read() !== undefined) return true;
  }
  return false;
}

export function hasNoteDraft() {
  return hasScopedDraft(["note"]);
}

// A clip write can rebuild any clip form. The form submitting its own draft
// may proceed unless another form also has something to preserve.
export function hasClipDraft(owner?: DraftReader) {
  return hasScopedDraft(["clip", "note", "sample"], owner);
}

export function hasSampleDraft() {
  return hasScopedDraft(["sample"]);
}

function currentDrafts(includeTerminal = false): Map<() => unknown, unknown> {
  changed();
  const current = new Map<() => unknown, unknown>();
  for (const { read, scope } of drafts) {
    if (!includeTerminal && scope === "terminal") continue;
    const value = read();
    if (value !== undefined) current.set(read, value);
  }
  return current;
}

export function hasDocumentDraft() {
  return currentDrafts().size > 0;
}

export function hasTerminalDraft() {
  return currentDrafts(true).size > 0;
}

export function captureDocumentDrafts() {
  const seen = currentDrafts();
  return () => {
    const live = currentDrafts();
    // A field may be explicitly cancelled while a picker is open. Any new
    // field or changed input needs a new decision before it can be discarded.
    return [...live].every(([read, value]) => seen.has(read) && Object.is(value, seen.get(read)));
  };
}

export function documentWritePending(scope?: WriteScope) {
  changed();
  for (const claim of writes) if ((!scope || claim.scope === scope) && claim.current()) return true;
  return false;
}

export function holdDocumentWrite(current: () => boolean, scope: WriteScope = "document") {
  const claim = { current, scope };
  writes.add(claim);
  setChanged(value => value + 1);
  return () => {
    if (writes.delete(claim)) setChanged(value => value + 1);
  };
}

// The workspace selection can move without a project snapshot.
const [workspaceEpoch, setWorkspaceEpoch] = createSignal<number>();
export { workspaceEpoch };

export function admitWorkspaceView(epoch: number | undefined) {
  const previous = workspaceEpoch();
  if (epoch !== undefined && previous !== undefined && epoch < previous) return false;
  setWorkspaceEpoch(epoch);
  return true;
}

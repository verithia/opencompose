import { createSignal, onCleanup } from "solid-js";

// Claims describe live input and submitted writes without storing project content.
// A draft's reader returns a stable value while the input is unchanged.
const drafts = new Set<{ read: () => unknown; terminalOnly: boolean }>();
const [changed, setChanged] = createSignal(0);
const writes = new Set<() => boolean>();

export function useDocumentDraft(read: () => unknown, scope: "document" | "terminal" = "document") {
  const claim = { read, terminalOnly: scope === "terminal" };
  drafts.add(claim);
  setChanged(value => value + 1);
  onCleanup(() => {
    drafts.delete(claim);
    setChanged(value => value + 1);
  });
}

function currentDrafts(includeTerminal = false): Map<() => unknown, unknown> {
  changed();
  const current = new Map<() => unknown, unknown>();
  for (const { read, terminalOnly } of drafts) {
    if (!includeTerminal && terminalOnly) continue;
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

export function documentWritePending() {
  changed();
  for (const current of writes) if (current()) return true;
  return false;
}

export function holdDocumentWrite(current: () => boolean) {
  writes.add(current);
  setChanged(value => value + 1);
  return () => {
    if (writes.delete(current)) setChanged(value => value + 1);
  };
}

import { onCleanup } from "solid-js";

// Terminal admission reads live form state without turning it into project
// content or preventing the form's own Apply command.
const drafts = new Set<() => boolean>();

// A submitted edit can outlive its form. Release it in the caller's finally.
export function holdDockDraft(pending: () => boolean) {
  // Two instances reading the same signal still have separate lifetimes.
  const owner = () => pending();
  drafts.add(owner);
  return () => { drafts.delete(owner); };
}

export function useDockDraft(pending: () => boolean) {
  onCleanup(holdDockDraft(pending));
}

export function hasDockDraft() {
  for (const pending of drafts) if (pending()) return true;
  return false;
}

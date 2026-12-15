import { createSignal, onCleanup } from "solid-js";

const [openDialogs, setOpenDialogs] = createSignal(0);

/** Escape and external edits must respect every open dialog, including nested ones. */
export const dialogOpen = () => openDialogs() > 0;

export function trackDialog() {
  setOpenDialogs(count => count + 1);
  onCleanup(() => setOpenDialogs(count => Math.max(0, count - 1)));
}

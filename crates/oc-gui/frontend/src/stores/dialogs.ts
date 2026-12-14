import { createSignal, onCleanup } from "solid-js";

const [openDialogs, setOpenDialogs] = createSignal(0);

/** Includes nested dialogs and portals, regardless of which element has focus. */
export const dialogOpen = () => openDialogs() > 0;

export function registerDialog() {
  setOpenDialogs(count => count + 1);
  onCleanup(() => setOpenDialogs(count => count - 1));
}

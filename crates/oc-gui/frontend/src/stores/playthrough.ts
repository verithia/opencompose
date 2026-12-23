/**
 * Project playthrough MP4 recording dialog state shared by the toolbar, File
 * menu, command palette and App mount point.
 */
import { createSignal } from "solid-js";

const [dialogOpen, setDialogOpen] = createSignal(false);

export function openPlaythroughDialog(): void {
  setDialogOpen(true);
}

export function closePlaythroughDialog(): void {
  setDialogOpen(false);
}

export const playthroughStore = {
  open: dialogOpen,
  openDialog: openPlaythroughDialog,
  close: closePlaythroughDialog,
};

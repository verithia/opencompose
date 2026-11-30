/**
 * Plugin folders a guarded location keeps out of the inventory.
 *
 * macOS asks the user before an app reads Documents, Desktop, Downloads or
 * another drive. The backend asks about each such plugin folder in the
 * background and leaves it unread until the user allows it; this store holds
 * the folders still left out, for the status bar to name. It reads again
 * when the user answers and when the inventory changes.
 */
import { createSignal } from "solid-js";
import { listen } from "@tauri-apps/api/event";
import { blockedPluginFolders, FOLDER_ACCESS_EVENT, type BlockedFolder, type GuardedArea } from "./pluginApi";

const [blocked, setBlocked] = createSignal<BlockedFolder[]>([]);

let request = 0;

/** Read the left-out folders again. */
async function refresh(): Promise<void> {
  const own = ++request;
  try {
    const next = await blockedPluginFolders();
    if (own === request && Array.isArray(next)) setBlocked(next);
  } catch { /* the next answer or inventory change reads again */ }
}

let started = false;

/** Read now, and again whenever an answer or a new inventory arrives. */
function start(): void {
  void refresh();
  if (started) return;
  started = true;
  void listen(FOLDER_ACCESS_EVENT, () => void refresh());
  void listen("plugin_inventory_updated", () => void refresh());
}

/** The one guarded location every left-out folder lies in, or null when they span several. */
function area(): GuardedArea | null {
  const areas = new Set(blocked().map((folder) => folder.access.area));
  return areas.size === 1 ? [...areas][0] : null;
}

export const folderAccess = { blocked, refresh, start, area };

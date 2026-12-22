import { admitWorkspaceView, captureDocumentDrafts, workspaceEpoch } from "./documentAdmission";
/**
 * The workspace the app is working in: one directory, the `.ocp` files it holds,
 * and the recent directories the chooser lists.
 *
 * The current workspace is the backend's, so it lives here rather than in a
 * component: switching tabs unmounts the AI panel, and the start surface is a
 * sibling of the timeline. Every action answers a fresh view, so the timeline,
 * the chooser and the panel's header read one signal.
 */
import { createSignal } from "solid-js";
import { invoke } from "@tauri-apps/api/core";
import { store, type ProjectReader } from "./project";
import { i18n } from "./i18n";
import { directoryOf } from "../ai/sessions";
import type { ProjectWorkspaceScope } from "../types/project";

/** One `.ocp` file in the workspace. */
export interface WorkspaceProject {
  name: string;
  path: string;
}

/** One remembered directory. */
export interface WorkspaceEntry {
  name: string;
  path: string;
  opened: string;
}

/**
 * What the backend reports: the directory conversations are scoped to, whether
 * the operator chose to work without one, and the files to open. A view with no
 * path and `detached: false` means nothing has been chosen yet.
 */
export interface WorkspaceView {
  path: string | null;
  selection_epoch?: number;
  name?: string | null;
  detached: boolean;
  /** True when a directory was chosen, not merely adopted from the open file. */
  chosen: boolean;
  /** False when no directory is available to list. */
  exists: boolean;
  projects: WorkspaceProject[];
  /** Files the directory holds before the backend cut the list. */
  total_projects: number;
}

const [view, updateView] = createSignal<WorkspaceView | null>(null);
function setView(next: WorkspaceView | null) {
  if (admitWorkspaceView(next?.selection_epoch)) updateView(next);
}
const [recents, setRecents] = createSignal<WorkspaceEntry[]>([]);
const [asked, setAsked] = createSignal(false);
const [busy, setBusy] = createSignal(false);
const [failure, setFailure] = createSignal<{ message: string; folder?: string } | null>(null);
const error = () => failure()?.message ?? null;
const failedFolder = () => failure()?.folder;
function setError(message: string | null, folder?: string) {
  setFailure(message === null ? null : { message, folder });
}
const [chooserOpen, setChooserOpen] = createSignal(false);

/** The view a command answer carries, or `null` when it is not one. */
export function workspaceView(payload: unknown): WorkspaceView | null {
  const value = payload as Partial<WorkspaceView> | null;
  if (!value || typeof value !== "object" || typeof value.detached !== "boolean") return null;
  const projects = Array.isArray(value.projects)
    ? value.projects.filter((project): project is WorkspaceProject =>
      !!project && typeof project.path === "string" && typeof project.name === "string")
    : [];
  return {
    path: typeof value.path === "string" && value.path ? value.path : null,
    name: typeof value.name === "string" ? value.name : null,
    detached: value.detached,
    ...(Number.isSafeInteger(value.selection_epoch) ? { selection_epoch: value.selection_epoch } : {}),
    // An answer that does not say is read as a chosen directory, which is what
    // its path means on a backend that predates the field.
    chosen: value.chosen !== false,
    exists: value.exists !== false,
    projects,
    total_projects: typeof value.total_projects === "number" && value.total_projects > projects.length
      ? value.total_projects
      : projects.length,
  };
}

/** The recent list a `workspaces_list` answer carries, or an empty list. */
export function workspaceEntries(payload: unknown): WorkspaceEntry[] {
  if (!Array.isArray(payload)) return [];
  return payload.filter((entry): entry is WorkspaceEntry => {
    const value = entry as Partial<WorkspaceEntry> | null;
    return !!value && typeof value.path === "string" && typeof value.name === "string";
  });
}

/**
 * The directory the AI panel scopes conversations to, or `null` when detached.
 *
 * Only a chosen folder is a fixed scope; anything else follows the open project,
 * read live, so opening another file moves the conversations at once.
 */
function scopePath(): string | null {
  const current = view();
  if (current?.chosen && current.path) return current.path;
  const open = store.filePath();
  return open ? directoryOf(open) : null;
}

/**
 * True while the start surface stands in for the timeline: nothing is open yet.
 *
 * It stays until a project is opened or created, with or without a chosen
 * folder, so the folder's projects and the way to create one stay reachable.
 * Before the backend answers there is nothing to decide with, so the timeline
 * keeps the area.
 */
function startSurface(): boolean {
  if (!asked() || !view()) return false;
  // Every project has a file, because its edit history is kept beside it, so
  // with no file open there is no document to edit: only ways to get one.
  return !store.filePath();
}

async function init(): Promise<void> {
  // A command-line open already staged this view with the document.
  if (!view()) await syncView();
  setAsked(true);
  await refresh();
}

/** Publish the scope from the same native commit as the document. */
function publishScope(scope: ProjectWorkspaceScope): Promise<void> {
  const previous = view();
  const sameFolder = previous && previous.path === scope.path && previous.chosen === scope.chosen
    && previous.detached === scope.detached;
  setView({
    ...(sameFolder ? previous : { exists: !!scope.path, projects: [], total_projects: 0 }),
    ...scope,
  });
  return syncView();
}

/** Ignore listings from superseded documents or folder selections. */
async function syncView(): Promise<void> {
  const previous = view();
  const generation = store.documentIdentity().generation;
  const file = store.filePath();
  const current = () => previous === view() && generation === store.documentIdentity().generation
    && file === store.filePath();
  try {
    const answer = workspaceView(await invoke("workspace_current"));
    if (answer && current()) setView(answer);
  } catch (e) {
    if (current()) setError(errorText(e));
  }
}

async function refresh(): Promise<void> {
  try {
    setRecents(workspaceEntries(await invoke("workspaces_list")));
  } catch (e) {
    setError(errorText(e));
  }
}

/** Makes `path` (a directory, or a project file's directory) the workspace. */
async function open(path: string, kind: "folder" | "project" = "folder"): Promise<boolean> {
  setBusy(true);
  setError(null);
  try {
    const answer = workspaceView(await invoke("workspace_open", { path, folderOnly: kind === "folder" }));
    if (!answer) throw new Error(i18n.t("workspace.unavailable"));
    setView(answer);
    await refresh();
    return true;
  } catch (e) {
    setError(i18n.t("workspace.retryFolder") + " " + errorText(e), kind === "folder" ? path : undefined);
    return false;
  } finally {
    setBusy(false);
  }
}

/** A native picker can stay open while an edit or a project replacement lands. */
export function projectPickerTarget() {
  const base = store.captureDocumentAuthority();
  const dirty = store.dirty();
  const draft = store.dslDraft();
  const sameFields = captureDocumentDrafts();
  return () => !store.loading() && base() && store.dirty() === dirty && store.dslDraft() === draft && sameFields();
}

/** Both formats use .ocp. A rejected file never selects another reader. */
async function openProject(
  path: string | null, reader: ProjectReader = "clip", source: "workspace" | "toolbar" = "workspace",
): Promise<boolean> {
  if (busy() || store.loading()) return false;
  const owner = store.beginDocumentDecision({ reportBusy: true });
  if (!owner) return false;
  setBusy(true);
  setError(null);
  const report = (message: string) => {
    if (source === "workspace") setError(message);
    else store.setError(message);
    return false;
  };
  try {
    if (!await store.confirmDiscardChanges(owner)) return false;
    const listed = view();
    const nested = path !== null && path === store.filePath()
      && listed?.chosen && listed.path && listed.path !== directoryOf(path)
      && listed.projects.some(project => project.path === path);
    if (path === null) {
      const current = projectPickerTarget();
      const { open: pick } = await import("@tauri-apps/plugin-dialog");
      const defaultPath = scopePath() ?? (listed?.path || undefined);
      const picked = await pick({
        title: i18n.t(reader === "score" ? "workspace.openScoreProject" : "workspace.openProject"),
        filters: [{ name: "OpenCompose", extensions: ["ocp"] }],
        ...(defaultPath ? { defaultPath } : {}),
      });
      if (typeof picked !== "string" || !picked) return false;
      if (!owner.current() || !current()) return report(i18n.t("workspace.projectChanged"));
      path = picked;
    }
    const before = store.documentIdentity().generation;
    const opened = await store.openFile(path, reader, owner);
    if (store.loading() || (store.documentIdentity().generation !== before && store.filePath() !== path)) return false;
    if (!opened) {
      const hint = reader === "score"
        ? i18n.t("workspace.scoreOpenFailed", { action: i18n.t("workspace.openProject") })
        : i18n.t("workspace.clipOpenFailed", {
          action: i18n.t("workspace.openScoreProject"),
        });
      return report([hint, store.error()].filter(Boolean).join(" "));
    }
    // A rejected document must leave the conversation scope and recents alone.
    if (source === "workspace") {
      if (nested) await syncView();
      else if (!await open(path, "project")) store.setError(error());
      setChooserOpen(false);
    }
    return true;
  } catch (e) {
    return report(errorText(e));
  } finally {
    setBusy(false);
    owner.release();
  }
}

async function openFolder(): Promise<void> {
  const { open: pick } = await import("@tauri-apps/plugin-dialog");
  const picked = await pick({ directory: true, multiple: false });
  if (typeof picked === "string") await open(picked);
}

function openProjectFile(reader: ProjectReader = "clip", source: "workspace" | "toolbar" = "workspace") {
  return openProject(null, reader, source);
}

/** The first free `untitled*.ocp` name in the chosen directory. */
function freeProjectName(projects: WorkspaceProject[]): string {
  const taken = new Set(projects.map((project) => project.name.toLowerCase()));
  if (!taken.has("untitled.ocp")) return "untitled.ocp";
  for (let index = 2; index < 1000; index += 1) {
    const name = `untitled ${index}.ocp`;
    if (!taken.has(name)) return name;
  }
  return `untitled ${Date.now()}.ocp`;
}

/**
 * Creates the first project in the chosen directory and opens it, so a folder
 * with no `.ocp` is a place to start rather than the end of the chooser.
 */
async function newProjectHere(template: "starter" | ProjectReader = "clip"): Promise<boolean> {
  const current = view();
  const dir = current?.path;
  const selection = workspaceEpoch();
  if (busy() || store.loading() || store.filePath()) return false;
  const owner = store.beginDocumentDecision({ reportBusy: true });
  if (!owner) return false;
  setBusy(true);
  setError(null);
  try {
    if (!await store.confirmDiscardChanges(owner) || selection !== workspaceEpoch()) return false;
    const stillCurrent = projectPickerTarget();
    const wasDirty = store.dirty();
    const name = freeProjectName(current?.projects ?? []);
    const defaultPath = dir ? `${dir.replace(/[\\/]+$/, "")}/${name}` : name;
    const { save: pick } = await import("@tauri-apps/plugin-dialog");
    const picked = await pick({
      title: i18n.t(template === "score" ? "workspace.newScoreProject"
        : template === "starter" ? "workspace.starterProject" : "workspace.newProject"),
      defaultPath,
      filters: [{ name: "OpenCompose", extensions: ["ocp"] }],
    });
    if (!picked) return false;
    // A project may have changed while the native picker was open.
    if (store.filePath() || (!wasDirty && store.dirty())) {
      setError(i18n.t("dialog.unsavedTitle"));
      return false;
    }
    if (!owner.current() || !stillCurrent()) {
      setError(i18n.t("workspace.projectChanged"));
      return false;
    }
    const path = /\.ocp$/i.test(picked) ? picked : `${picked}.ocp`;
    // One command creates, names and writes the project; nothing to rename or
    // save afterwards, so the document never exists under a default name.
    const created = await store.newProjectAt(path, template, owner);
    if (!created) {
      setError(store.error() ?? i18n.t("workspace.createFailed"));
      return false;
    }
    setChooserOpen(false);
    await syncView();
    return true;
  } catch (e) {
    setError(errorText(e));
    return false;
  } finally {
    setBusy(false);
    owner.release();
  }
}

/** Continue without a workspace: conversations live under `detached`. */
async function continueDetached(): Promise<void> {
  setBusy(true);
  setError(null);
  try {
    const answer = workspaceView(await invoke("workspace_detached"));
    if (answer) setView(answer);
    setChooserOpen(false);
  } catch (e) {
    setError(errorText(e));
  } finally {
    setBusy(false);
  }
}

async function forget(path: string): Promise<void> {
  try {
    setRecents(workspaceEntries(await invoke("workspace_forget", { path })));
    if (failedFolder() === path) setError(null);
  } catch (e) {
    setError(errorText(e));
  }
}

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

export const workspaceStore = {
  view,
  recents,
  busy,
  error,
  failedFolder,
  chooserOpen,
  init,
  publishScope,
  refresh,
  open,
  openProject,
  openFolder,
  openProjectFile,
  newProjectHere,
  continueDetached,
  forget,
  scopePath,
  startSurface,
  /** Opening the chooser re-reads the view, so it shows the backend's answer. */
  openChooser: () => {
    setChooserOpen(true);
    void syncView();
  },
  closeChooser: () => setChooserOpen(false),
  /** Clears the run state between tests. */
  reset: () => {
    setView(null);
    setRecents([]);
    setAsked(false);
    setBusy(false);
    setError(null);
    setChooserOpen(false);
  },
};

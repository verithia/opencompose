/** Native project file dialogs shared by the toolbar, the menus and commands. */
import { store, type ProjectReader } from "./project";
import { importAlignedStems } from "./api";
import { i18n } from "./i18n";
import { projectPickerTarget, workspaceStore } from "./workspace";

let stemImportPending = false;

/** A native yes/no prompt; every confirmation uses the same dialog wrapper. */
export async function confirm(
  message: string,
  options?: { title?: string; kind?: "info" | "warning" | "error" },
): Promise<boolean> {
  const { ask } = await import("@tauri-apps/plugin-dialog");
  return ask(message, options);
}

export async function openAlignedStemsDialog() {
  if (stemImportPending) return;
  if (!store.filePath() || store.project.tracks.length || store.project.sections?.length) {
    store.setError(i18n.t("handoff.destination"));
    return;
  }
  const revision = store.projectRevision;
  stemImportPending = true;
  try {
    const { ask, message, open } = await import("@tauri-apps/plugin-dialog");
    const paths = await open({
      multiple: true,
      filters: [{ name: "WAV / MIDI", extensions: ["wav", "mid", "midi"] }],
    });
    if (!paths?.length) return;
    const title = i18n.t("command.file.importAlignedStems");
    if (!await ask(i18n.t("handoff.confirm"), { title })) return;
    const imported = await importAlignedStems(paths, revision);
    if (!store.applyImportedAudioSnapshot(imported.snapshot)) return;
    store.setSelectedTrackIndex(imported.midi_track_count);
    const summary = i18n.t("handoff.summary", {
      stems: imported.stem_count,
      midi: imported.midi_track_count,
    });
    const origin = imported.timestamped_stem_count === imported.stem_count
      ? i18n.t("handoff.originMatched")
      : i18n.t("handoff.originUnverified");
    const warnings = imported.midi?.warnings ?? [];
    await message([summary, origin, ...warnings.slice(0, 8)].join("\n"), { title });
  } catch (error) {
    store.setError(String(error));
  } finally {
    stemImportPending = false;
  }
}

export async function openFileDialog(reader: ProjectReader = "clip") {
  await workspaceStore.openProjectFile(reader, "toolbar");
}

/** `untitled.ocp` beside the open project, or in the workspace folder. */
function newProjectDefaultPath(): string {
  const open = store.filePath();
  const dir = open ? open.replace(/[\\/][^\\/]*$/, "") : workspaceStore.scopePath();
  return dir ? `${dir.replace(/[\\/]+$/, "")}/untitled.ocp` : "untitled.ocp";
}

/** The picked path with the `.ocp` extension a project file needs. */
function projectPath(picked: string): string {
  return /\.ocp$/i.test(picked) ? picked : `${picked}.ocp`;
}

/**
 * File > New and the toolbar's New: the same guard as Open, then the file's
 * place. Every project has a file from the start, because its edit history is
 * kept beside it.
 */
export async function newProjectDialog(kind: ProjectReader | "starter" = "clip") {
  if (workspaceStore.busy() || store.loading()) return;
  const owner = store.beginDocumentDecision({ reportBusy: true });
  if (!owner) return;
  try {
    if (!await store.confirmDiscardChanges(owner)) return;
    const current = projectPickerTarget();
    const { save } = await import("@tauri-apps/plugin-dialog");
    const picked = await save({
      title: i18n.t(kind === "score" ? "workspace.newScoreProject"
        : kind === "starter" ? "workspace.starterProject" : "workspace.newProject"),
      defaultPath: newProjectDefaultPath(),
      filters: [{ name: "OpenCompose", extensions: ["ocp"] }],
    });
    if (!picked) return;
    if (!owner.current() || !current()) {
      store.setError(i18n.t("workspace.projectChanged"));
      return;
    }
    await store.newProjectAt(projectPath(picked), kind, owner);
  } catch (error) {
    store.setError(String(error));
  } finally { owner.release(); }
}

/** File > Move Project: another file for the project, history included. */
export async function moveProjectDialog() {
  const current = store.filePath();
  const base = store.moveBase();
  if (!current || !base || store.hasPendingInput() || store.dslDraft()) return;
  const owner = store.beginDocumentDecision();
  if (!owner) return;
  const stillCurrent = projectPickerTarget();
  try {
    const { save } = await import("@tauri-apps/plugin-dialog");
    const picked = await save({
      title: i18n.t("command.file.moveProject"),
      defaultPath: current,
      filters: [{ name: "OpenCompose", extensions: ["ocp"] }],
    });
    if (picked && owner.current() && stillCurrent()) await store.moveProject(projectPath(picked), base);
  } catch (error) {
    store.setError(String(error));
  } finally { owner.release(); }
}

export async function saveFileDialog() {
  if (store.filePath()) {
    return store.saveFile();
  } else {
    return saveAsFileDialog();
  }
}

export function saveAsFileDialog() {
  return store.saveAsFile();
}

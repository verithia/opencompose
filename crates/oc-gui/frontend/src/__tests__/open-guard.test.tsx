/**
 * The Open/New guard: a dirty document asks before a load replaces it.
 *
 * Save writes first and aborts the load when it fails, Don't Save loads, and
 * Cancel writes nothing and touches neither the document nor the file.
 */
import { beforeEach, describe, expect, it, vi } from "vitest";
import { fireEvent, render, waitFor } from "@solidjs/testing-library";
import {
  invokeMock, makeSavedFile, makeSnapshot, openDialogMock, saveDialogMock,
} from "./setup";
import { store } from "../stores/project";
import { recoveryStore } from "../stores/recovery";
import { workspaceStore } from "../stores/workspace";
import { i18n } from "../stores/i18n";
import { dispatchKeydown } from "../stores/keymap";
import { Toolbar } from "../components/Toolbar";
import { RoutingToolbar } from "../components/RoutingToolbar";

const OLD_PATH = "/songs/old.ocp";
const NEW_PATH = "/songs/new.ocp";

/** The commands the app sends, in order. */
let calls: string[] = [];

function dirtySnapshot() {
  return { ...makeSnapshot(), file_path: OLD_PATH, dirty: true };
}

function cleanSnapshot() {
  return { ...makeSnapshot(), file_path: OLD_PATH, dirty: false };
}

function mockBackend(options: {
  project?: () => unknown;
  recoveries?: () => unknown;
  save?: () => unknown;
  clock?: () => unknown;
} = {}) {
  invokeMock.mockImplementation(async (cmd: string, args?: unknown) => {
    calls.push(cmd);
    if (cmd === "scan_plugins") return [];
    if (cmd === "get_project") return options.project ? options.project() : cleanSnapshot();
    if (cmd === "clip_project") {
      const { path, create } = args as { path: string; create: boolean };
      return { ...makeSnapshot({ name: create ? "Fresh" : "Opened" }), file_path: path,
        authored: { project: { tracks: [], buses: [] }, playback_gap: null } };
    }
    if (cmd === "open_file") {
      return { ...makeSnapshot({ name: "Opened" }), file_path: NEW_PATH };
    }
    if (cmd === "new_project_at") return { ...makeSnapshot({ name: "Fresh" }), file_path: (args as { path: string }).path };
    if (cmd === "save_file") return options.save ? options.save() : makeSavedFile(OLD_PATH);
    if (cmd === "clip_clock" && options.clock) return options.clock();
    if (cmd === "list_recoveries") return options.recoveries ? options.recoveries() : [];
    if (cmd === "set_loop_region") return { enabled: false, start_beats: null, end_beats: null };
    if (cmd === "workspace_open") {
      return {
        path: "/songs", detached: false, chosen: true, exists: true,
        projects: [], total_projects: 0,
      };
    }
    if (cmd === "workspaces_list") return [];
    if (cmd === "get_undo_state") {
      return {
        can_undo: false, can_redo: false,

      };
    }
    if (cmd === "history_page") return [];
    return makeSnapshot();
  });
}

function overlay(container: HTMLElement) {
  return container.querySelector(".quit-overlay");
}

beforeEach(async () => {
  vi.clearAllMocks();
  i18n.setLocale("en");
  calls = [];
  workspaceStore.reset();
  // A prompt left open by an earlier case must not answer this one.
  store.answerUnsavedPrompt("cancel");
  openDialogMock.mockReset();
  openDialogMock.mockResolvedValue(NEW_PATH);
  saveDialogMock.mockReset();
  saveDialogMock.mockResolvedValue(null);
});

describe("the Open guard", () => {
  it("does not open or write anything when Cancel answers the prompt", async () => {
    mockBackend({ project: dirtySnapshot });
    await store.initProject();
    const view = render(() => <Toolbar />);

    fireEvent.click(view.getByLabelText(i18n.t("toolbar.openFile")));
    await waitFor(() => expect(overlay(view.container)).toBeInTheDocument());
    fireEvent.click(view.container.querySelector(".quit-btn-cancel")!);
    await waitFor(() => expect(overlay(view.container)).not.toBeInTheDocument());

    expect(calls).not.toContain("clip_project");
    expect(calls).not.toContain("save_file");
    expect(openDialogMock).not.toHaveBeenCalled();
    expect(store.filePath()).toBe(OLD_PATH);
    expect(store.dirty()).toBe(true);
  });

  it.each([["clip", "clip_project"], ["score", "open_file"]] as const)(
    "binds the %s reader to the complete admitted edit base", async (reader, command) => {
      const base = { document_start: 7, revision: 11, content_epoch: 9, save_epoch: 3 };
      mockBackend({ project: () => ({ ...cleanSnapshot(), ...base }) });
      await store.initProject();
      await store.openFile(NEW_PATH, reader);
      expect(invokeMock).toHaveBeenCalledWith(command, expect.objectContaining({
        path: NEW_PATH, expectedRevision: base.revision, base,
      }));
    },
  );

  it("keeps a clean tempo draft and restores field focus after Cancel", async () => {
    mockBackend();
    await store.initProject();
    const view = render(() => <Toolbar />);
    const tempo = view.getByLabelText(i18n.t("toolbar.tempo")) as HTMLInputElement;
    tempo.focus();
    fireEvent.input(tempo, { target: { value: "90" } });
    fireEvent.click(view.getByLabelText(i18n.t("toolbar.openFile")));

    const cancel = view.container.querySelector<HTMLButtonElement>(".quit-btn-cancel")!;
    expect(view.container.querySelector(".quit-btn-save")).toBeDisabled();
    expect(overlay(view.container)?.parentElement).toBe(view.container);
    expect(cancel).toHaveFocus();
    fireEvent.change(tempo);
    fireEvent.click(cancel);
    await waitFor(() => expect(store.documentDecisionActive()).toBe(false));
    expect(tempo).toHaveFocus();
    expect(tempo).toHaveValue(90);
    expect(calls).not.toContain("set_tempo");
    expect(openDialogMock).not.toHaveBeenCalled();
  });

  it("explains that pointer Open must wait when leaving the tempo field submits an edit", async () => {
    const initial = { ...cleanSnapshot(), document_start: 1, revision: 1, content_epoch: 1, save_epoch: 0,
      authored: { project: { tracks: [], buses: [] }, playback_gap: null } };
    let finish!: (snapshot: typeof initial) => void;
    mockBackend({ project: () => initial, clock: () => new Promise(resolve => { finish = resolve; }) });
    await store.initProject();
    const view = render(() => <Toolbar />);
    const tempo = view.getByLabelText(i18n.t("toolbar.tempo"));
    const open = view.getByLabelText(i18n.t("toolbar.openFile"));
    tempo.focus();
    fireEvent.input(tempo, { target: { value: "90" } });

    fireEvent.pointerDown(open);
    open.focus();
    expect(calls).toContain("clip_clock");
    fireEvent.pointerUp(open);
    fireEvent.click(open);
    expect(store.error()).toBe(i18n.t("project.waitForEdit"));
    expect(overlay(view.container)).toBeNull();
    expect(openDialogMock).not.toHaveBeenCalled();

    finish({ ...initial, revision: 2, content_epoch: 2 });
    await waitFor(() => expect(store.documentDecisionPending()).toBe(false));
    expect(openDialogMock).not.toHaveBeenCalled();
    fireEvent.click(open);
    await waitFor(() => expect(openDialogMock).toHaveBeenCalledOnce());
    await waitFor(() => expect(store.filePath()).toBe(NEW_PATH));
  });

  it.each([["o", openDialogMock], ["n", saveDialogMock]] as const)("explains that Mod+%s must wait for a write", async (key, picker) => {
    let finish!: (saved: ReturnType<typeof makeSavedFile>) => void;
    mockBackend({ save: () => new Promise(resolve => { finish = resolve; }) });
    await store.initProject();
    const saving = store.saveFile();
    const shortcut = () => dispatchKeydown(new KeyboardEvent("keydown", { key, metaKey: true, cancelable: true }));
    try {
      expect(shortcut()).toBe(true);
      expect(store.error()).toBe(i18n.t("project.waitForEdit"));
      expect(picker).not.toHaveBeenCalled();
      expect(store.unsavedPrompt()).toBeNull();
    } finally {
      finish(makeSavedFile(OLD_PATH));
      await saving;
    }
    expect(picker).not.toHaveBeenCalled();
    expect(shortcut()).toBe(true);
    await waitFor(() => expect(picker).toHaveBeenCalledOnce());
    await waitFor(() => expect(store.documentDecisionPending()).toBe(false));
  });

  it("saves a dirty project without applying or silently discarding a pending bus name", async () => {
    mockBackend({ project: dirtySnapshot });
    await store.initProject();
    const view = render(() => <><Toolbar /><RoutingToolbar onSelectNode={() => {}} /></>);
    const bus = view.getByLabelText(i18n.t("routing.newBusName")) as HTMLInputElement;
    fireEvent.input(bus, { target: { value: "draft_bus" } });

    fireEvent.click(view.getByLabelText(i18n.t("toolbar.openFile")));
    fireEvent.click(view.container.querySelector(".quit-btn-save")!);
    await waitFor(() => expect(store.dirty()).toBe(false));
    expect(view.container.querySelector(".quit-btn-save")).toBeDisabled();
    expect(bus).toHaveValue("draft_bus");
    expect(calls).not.toContain("add_bus");
    expect(openDialogMock).not.toHaveBeenCalled();

    fireEvent.click(view.container.querySelector(".quit-btn-discard")!);
    await waitFor(() => expect(store.filePath()).toBe(NEW_PATH));
    expect(bus).toHaveValue("");
    expect(calls.indexOf("save_file")).toBeLessThan(calls.indexOf("clip_project"));
  });

  it("keeps a live field when the first save would rebind the untitled project", async () => {
    mockBackend({ project: () => ({ ...dirtySnapshot(), file_path: null }) });
    await store.initProject();
    const view = render(() => <><Toolbar /><RoutingToolbar onSelectNode={() => {}} /></>);
    const bus = view.getByLabelText(i18n.t("routing.newBusName"));
    fireEvent.input(bus, { target: { value: "draft_bus" } });
    fireEvent.click(view.getByLabelText(i18n.t("toolbar.openFile")));
    expect(view.container.querySelector(".quit-btn-save")).toBeDisabled();
    await store.saveForUnsavedPrompt();
    expect(saveDialogMock).not.toHaveBeenCalled();
    expect(calls).not.toContain("save_file");
    fireEvent.click(view.container.querySelector(".quit-btn-cancel")!);
    await waitFor(() => expect(store.documentDecisionActive()).toBe(false));
    expect(bus).toHaveValue("draft_bus");
  });

  it("refuses a native picker result when the live field has changed after discard was answered", async () => {
    mockBackend();
    await store.initProject();
    let finish!: (path: string) => void;
    openDialogMock.mockImplementationOnce(() => new Promise<string>(resolve => { finish = resolve; }));
    const view = render(() => <><Toolbar /><RoutingToolbar onSelectNode={() => {}} /></>);
    const bus = view.getByLabelText(i18n.t("routing.newBusName")) as HTMLInputElement;
    fireEvent.input(bus, { target: { value: "first_bus" } });
    fireEvent.click(view.getByLabelText(i18n.t("toolbar.openFile")));
    fireEvent.click(view.container.querySelector(".quit-btn-discard")!);
    await waitFor(() => expect(openDialogMock).toHaveBeenCalledOnce());

    fireEvent.input(bus, { target: { value: "later_bus" } });
    finish(NEW_PATH);
    await waitFor(() => expect(store.documentDecisionActive()).toBe(false));
    expect(store.filePath()).toBe(OLD_PATH);
    expect(calls).not.toContain("clip_project");
    expect(bus).toHaveValue("later_bus");
    expect(bus).toBeEnabled();
  });

  it("opens the picked file after Don't Save", async () => {
    mockBackend({ project: dirtySnapshot });
    await store.initProject();
    const view = render(() => <Toolbar />);

    fireEvent.click(view.getByLabelText(i18n.t("toolbar.openFile")));
    await waitFor(() => expect(overlay(view.container)).toBeInTheDocument());
    fireEvent.click(view.container.querySelector(".quit-btn-discard")!);

    await waitFor(() => expect(calls).toContain("clip_project"));
    expect(openDialogMock).toHaveBeenCalled();
    expect(store.filePath()).toBe(NEW_PATH);
    expect(store.dirty()).toBe(false);
  });

  it("writes the file before opening when Save succeeds", async () => {
    mockBackend({ project: dirtySnapshot });
    await store.initProject();
    const view = render(() => <Toolbar />);

    fireEvent.click(view.getByLabelText(i18n.t("toolbar.openFile")));
    await waitFor(() => expect(overlay(view.container)).toBeInTheDocument());
    fireEvent.click(view.container.querySelector(".quit-btn-save")!);

    await waitFor(() => expect(calls).toContain("clip_project"));
    expect(calls.indexOf("save_file")).toBeLessThan(calls.indexOf("clip_project"));
    expect(calls.indexOf("save_file")).toBeGreaterThan(-1);
    expect(overlay(view.container)).not.toBeInTheDocument();
  });

  it("keeps the open guard when the backend only wrote a copy", async () => {
    mockBackend({
      project: dirtySnapshot,
      save: () => ({ ...makeSavedFile(OLD_PATH), published: false }),
    });
    await store.initProject();
    const proceed = store.confirmDiscardChanges();
    await store.saveForUnsavedPrompt();
    expect(store.unsavedPrompt()).not.toBeNull();
    expect(store.dirty()).toBe(true);
    store.answerUnsavedPrompt("cancel");
    expect(await proceed).toBe(false);
  });

  it("keeps the prompt open and aborts the open when Save fails", async () => {
    mockBackend({
      project: dirtySnapshot,
      save: () => { throw new Error("Save As resource collision"); },
    });
    await store.initProject();
    const view = render(() => <Toolbar />);

    fireEvent.click(view.getByLabelText(i18n.t("toolbar.openFile")));
    await waitFor(() => expect(overlay(view.container)).toBeInTheDocument());
    fireEvent.click(view.container.querySelector(".quit-btn-save")!);

    await waitFor(() => expect(store.error()).toContain("resource collision"));
    expect(overlay(view.container)).toBeInTheDocument();
    expect(calls).not.toContain("clip_project");
    expect(openDialogMock).not.toHaveBeenCalled();
    expect(store.filePath()).toBe(OLD_PATH);
    expect(store.dirty()).toBe(true);
  });

  it("opens immediately when the project is clean", async () => {
    mockBackend();
    await store.initProject();
    const view = render(() => <Toolbar />);

    fireEvent.click(view.getByLabelText(i18n.t("toolbar.openFile")));
    await waitFor(() => expect(calls).toContain("clip_project"));
    expect(overlay(view.container)).not.toBeInTheDocument();
    expect(openDialogMock).toHaveBeenCalled();
  });

  it("guards a recent-file click before adopting its workspace", async () => {
    mockBackend({ project: dirtySnapshot });
    await store.initProject();
    const view = render(() => <Toolbar />);

    const opening = workspaceStore.openProject(NEW_PATH);
    await waitFor(() => expect(overlay(view.container)).toBeInTheDocument());
    fireEvent.click(view.container.querySelector(".quit-btn-cancel")!);

    expect(await opening).toBe(false);
    expect(calls).not.toContain("workspace_open");
    expect(calls).not.toContain("clip_project");
    expect(store.filePath()).toBe(OLD_PATH);
  });
});

describe("explicit score actions on the toolbar", () => {
  it.each(["workspace.newScoreProject", "workspace.openScoreProject"] as const)(
    "guards %s before the picker, then uses the explicit score command on discard", async key => {
      mockBackend({ project: dirtySnapshot });
      await store.initProject();
      const view = render(() => <Toolbar />);
      const expectedRevision = store.projectRevision;
      const pickAction = () => {
        fireEvent.click(view.getByRole("button", { name: i18n.t("toolbar.fileMenu") }));
        fireEvent.click(view.getByRole("menuitem", { name: i18n.t(key) }));
      };
      pickAction();
      await waitFor(() => expect(overlay(view.container)).toBeInTheDocument());
      fireEvent.click(view.container.querySelector(".quit-btn-cancel")!);
      await waitFor(() => expect(overlay(view.container)).not.toBeInTheDocument());
      await waitFor(() => expect(workspaceStore.busy()).toBe(false));
      expect(saveDialogMock).not.toHaveBeenCalled();
      expect(openDialogMock).not.toHaveBeenCalled();
      expect(calls).not.toContain("clip_project");
      saveDialogMock.mockResolvedValueOnce(NEW_PATH);
      pickAction();
      await waitFor(() => expect(overlay(view.container)).toBeInTheDocument());
      fireEvent.click(view.container.querySelector(".quit-btn-discard")!);
      await waitFor(() => expect(store.filePath()).toBe(NEW_PATH));
      if (key === "workspace.newScoreProject") {
        expect(invokeMock).toHaveBeenCalledWith("new_project_at", { path: NEW_PATH });
        expect(calls).not.toContain("open_file");
      } else {
        expect(invokeMock).toHaveBeenCalledWith("open_file", { path: NEW_PATH, expectedRevision });
        expect(calls).not.toContain("new_project_at");
      }
      expect(calls).not.toContain("clip_project");
      expect(calls).not.toContain("workspace_open");
    },
  );
});

describe("the New guard", () => {
  it("does not create a project when Cancel answers the prompt", async () => {
    mockBackend({ project: dirtySnapshot });
    await store.initProject();
    const view = render(() => <Toolbar />);

    fireEvent.click(view.getByLabelText(i18n.t("toolbar.newProject")));
    await waitFor(() => expect(overlay(view.container)).toBeInTheDocument());
    fireEvent.click(view.container.querySelector(".quit-btn-cancel")!);
    await waitFor(() => expect(overlay(view.container)).not.toBeInTheDocument());

    expect(calls).not.toContain("new_project");
    expect(calls).not.toContain("save_file");
    expect(store.filePath()).toBe(OLD_PATH);
  });

  it("creates the project after Don't Save, at the file the person picks", async () => {
    mockBackend({ project: dirtySnapshot });
    await store.initProject();
    saveDialogMock.mockResolvedValueOnce("/songs/Fresh");
    const view = render(() => <Toolbar />);

    fireEvent.click(view.getByLabelText(i18n.t("toolbar.newProject")));
    await waitFor(() => expect(overlay(view.container)).toBeInTheDocument());
    fireEvent.click(view.container.querySelector(".quit-btn-discard")!);

    await waitFor(() => expect(calls).toContain("clip_project"));
    expect(invokeMock).toHaveBeenCalledWith("clip_project", expect.objectContaining({ path: "/songs/Fresh.ocp", create: true }));
    expect(saveDialogMock).toHaveBeenCalledWith(expect.objectContaining({ defaultPath: "/songs/untitled.ocp" }));
    expect(store.project.name).toBe("Fresh");
    expect(calls).not.toContain("new_project");
  });

  it("creates nothing when the file picker is cancelled", async () => {
    mockBackend({ project: cleanSnapshot });
    await store.initProject();
    const view = render(() => <Toolbar />);
    fireEvent.click(view.getByLabelText(i18n.t("toolbar.newProject")));
    await waitFor(() => expect(saveDialogMock).toHaveBeenCalled());
    expect(calls).not.toContain("clip_project");
    expect(calls).not.toContain("new_project");
    expect(store.filePath()).toBe(OLD_PATH);
  });

  it("does not create a project when Save fails", async () => {
    mockBackend({
      project: dirtySnapshot,
      save: () => { throw new Error("disk is full"); },
    });
    await store.initProject();
    const view = render(() => <Toolbar />);

    fireEvent.click(view.getByLabelText(i18n.t("toolbar.newProject")));
    await waitFor(() => expect(overlay(view.container)).toBeInTheDocument());
    fireEvent.click(view.container.querySelector(".quit-btn-save")!);

    await waitFor(() => expect(store.error()).toContain("disk is full"));
    expect(calls).not.toContain("new_project");
    expect(overlay(view.container)).toBeInTheDocument();
  });
});

describe("recovery after a load", () => {
  it("offers a copy that is newer than the file just opened", async () => {
    const copy = {
      path: "/home/.opencompose/recovery/abc/2000-old.ocp",
      project_name: "Old",
      saved_at_ms: 2000,
      size: 128,
      newer_than_disk: true,
      restore_disabled_reason: null,
    };
    mockBackend({ recoveries: () => [copy] });
    await store.initProject();

    await store.openFile(NEW_PATH);

    await waitFor(() => expect(recoveryStore.promptOpen()).toBe(true));
    expect(recoveryStore.newer()?.path).toBe(copy.path);
    // The list was read after the open, not only at startup.
    expect(calls.lastIndexOf("list_recoveries")).toBeGreaterThan(calls.indexOf("clip_project"));
  });
});

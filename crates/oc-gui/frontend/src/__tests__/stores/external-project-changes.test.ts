import { emit as emitReply } from "@tauri-apps/api/event";
import { beforeEach, afterEach, describe, expect, it, vi } from "vitest";
import { invokeMock, listenMock, makeSavedFile, makeSnapshot, TRANSPORT_STOPPED } from "../setup";
import { store } from "../../stores/project";
import { mountExternalProjectChanges, terminalAttached, type ExternalProjectChange } from "../../stores/externalProjectChanges";

let stop: (() => void) | undefined;
const snapshot = (revision: number, name = "Current", path: string | null = "/music/current.ocp") => ({
  ...makeSnapshot({ name }), revision, file_path: path,
});
const emit = (event: ExternalProjectChange) => {
  const callback = listenMock.mock.calls.find(call => call[0] === "agent_project_changed")![1];
  callback({ payload: event });
};
const calls = (command: string) => invokeMock.mock.calls.filter(([name]) => name === command);

beforeEach(async () => {
  invokeMock.mockReset(); listenMock.mockReset();
  listenMock.mockResolvedValue(() => {});
  invokeMock.mockImplementation(async (command: string) => {
    if (command === "get_project") return snapshot(10);
    if (command === "get_transport_state") return TRANSPORT_STOPPED();
    if (command === "get_undo_state") return { can_undo: true, can_redo: false };
    if (command === "history_page") return [];
    return undefined;
  });
  await store.initProject();
  invokeMock.mockClear();
});
afterEach(() => { stop?.(); stop = undefined; });
async function mount(ready: Promise<unknown> = Promise.resolve()) {
  stop = mountExternalProjectChanges(ready);
  await Promise.resolve();
}

describe("external project synchronization", () => {
  it("adopts an edit and refreshes backend history without creating another undo entry", async () => {
    await mount();
    emit({ snapshot: snapshot(11, "Edited"), replaces_document: false });
    expect(store.project.name).toBe("Edited");
    expect(store.projectRevision).toBe(11);
    await vi.waitFor(() => expect(calls("get_undo_state")).toHaveLength(1));
    expect(store.undoState().canUndo).toBe(true);
    // No History view is open, so no history page is read.
    expect(invokeMock.mock.calls.map(([name]) => name)).toEqual(["get_undo_state"]);
  });

  it.each(["open_file", "clip_project"])("pins %s to the prompt's saved revision until installation", async command => {
    const loaded = { ...snapshot(11), dirty: true };
    const edited = { ...snapshot(12, "Late edit"), save_epoch: 1, dirty: true };
    store.applyExternalSnapshot(loaded);
    const generation = store.documentIdentity().generation;
    invokeMock.mockImplementation(async name => {
      if (name === "save_file") return { ...makeSavedFile(loaded.file_path!), revision: 11 };
      if (name === command) throw { kind: "project", message: "changed" };
      if (name === "get_project") return edited;
      if (name === "get_undo_state") return { can_undo: true, can_redo: false };
    });
    const prompt = store.confirmDiscardChanges();
    await store.saveForUnsavedPrompt();
    expect(await prompt).toBe(true);
    expect(store.dirty()).toBe(false);
    if (command === "open_file") await store.openFile("/other.ocp");
    else await store.openClipFile("/other.ocp");
    expect(calls(command)[0][1]).toMatchObject({ path: "/other.ocp", expectedRevision: 11 });
    expect(store.documentIdentity()).toEqual({ generation, path: loaded.file_path });
    expect(store.projectRevision).toBe(12);
    expect(store.project.name).toBe("Late edit");
    expect(store.dirty()).toBe(true);
    const retry = store.confirmDiscardChanges();
    store.answerUnsavedPrompt("cancel");
    expect(await retry).toBe(false);
  });

  it.each(["external", "playback", "rename", "refresh-only"])("reconciles a %s edit when Open fails", async kind => {
    const loaded = { ...snapshot(10), document_start: 8, save_epoch: 2 };
    const edited = { ...loaded, ...snapshot(11, "Surviving edit"), dirty: true };
    let live = loaded;
    let rejectOpen!: () => void;
    let finishEdit!: () => void;
    invokeMock.mockImplementation(async command => {
      if (command === "get_project") return live;
      if (command === "get_undo_state") return { can_undo: true, can_redo: false };
      if (command === "open_file") return new Promise((_, reject) => {
        rejectOpen = () => reject({ kind: "project_in_use" });
      });
      if (command === "set_audio_clip_playback" || command === "rename_preset") {
        return new Promise(resolve => { finishEdit = () => resolve(edited); });
      }
      if (command === "get_transport_state") return TRANSPORT_STOPPED();
    });
    await store.initProject();
    const generation = store.documentIdentity().generation;
    const pending = kind === "playback" ? store.setAudioClipPlayback(0, { reverse: true })
      : kind === "rename" ? store.renamePreset("old", "new") : null;
    const opening = store.openFile("/busy.ocp");
    await vi.waitFor(() => expect(rejectOpen).toBeDefined());
    live = edited;
    if (pending) {
      finishEdit();
      await pending;
    } else if (kind === "external") {
      expect(store.applyExternalSnapshot(edited)).toBe(false);
    }
    expect(store.projectRevision).toBe(10);
    rejectOpen();
    await opening;
    expect(store.projectRevision).toBe(11);
    expect(store.documentIdentity()).toEqual({ generation, path: loaded.file_path });
    expect(store.project.name).toBe("Surviving edit");
    expect(store.dirty()).toBe(true);
    await vi.waitFor(() => expect(store.undoState().canUndo).toBe(true));
    expect(calls("get_undo_state")).toHaveLength(1);
  });

  it.each(["playback", "rename"])("keeps a %s reply that arrives after the failed Open refresh", async kind => {
    const edited = { ...snapshot(11, "Later edit"), dirty: true };
    let finish!: () => void;
    invokeMock.mockImplementationOnce(() => new Promise(resolve => { finish = () => resolve(edited); }));
    const editing = kind === "playback" ? store.setAudioClipPlayback(0, { reverse: true })
      : store.renamePreset("old", "new");
    invokeMock.mockRejectedValueOnce({ kind: "project_in_use" });
    await store.openFile("/busy.ocp");
    finish();
    await editing;
    expect(store.projectRevision).toBe(11);
    expect(store.dirty()).toBe(true);
    expect(calls("get_undo_state")).toHaveLength(1);
  });

  it("recognizes a replacement installed by a superseded Open when the next Open fails", async () => {
    invokeMock.mockResolvedValueOnce({ ...snapshot(10), document_start: 7, save_epoch: 2 });
    await store.initProject();
    const generation = store.documentIdentity().generation;
    store.setBlockSelection([{ kind: "clip", trackIndex: 0, index: 0 }]);
    let release!: () => void;
    invokeMock.mockImplementationOnce(() => new Promise(resolve => {
      release = () => resolve(snapshot(11, "Superseded"));
    }));
    const first = store.openFile("/first.ocp");
    await vi.waitFor(() => expect(release).toBeDefined());
    invokeMock.mockRejectedValueOnce({ kind: "project_in_use" });
    invokeMock.mockResolvedValueOnce({
      ...snapshot(12, "Survivor", "/first.ocp"), document_start: 11, save_epoch: 2, dirty: true,
    });
    await store.openFile("/busy.ocp");
    release();
    await first;
    expect(store.documentIdentity()).toEqual({ generation: generation + 1, path: "/first.ocp" });
    expect(store.blockSelection()).toEqual([]);
    expect(store.projectRevision).toBe(12);
    expect(store.dirty()).toBe(true);
    expect(store.applyAiSnapshot({ ...snapshot(15, "Stale"), document_start: 7, save_epoch: 2 })).toBe(false);
  });

  it("an external same-path save supersedes a late Save As reply", async () => {
    const start = { ...snapshot(10), document_start: 8, save_epoch: 1 };
    invokeMock.mockResolvedValueOnce(start);
    await store.initProject();
    let release!: () => void;
    invokeMock.mockImplementationOnce(() => new Promise(resolve => {
      release = () => resolve({ ...makeSavedFile("/copy.ocp"), revision: 10, save_epoch: 2 });
    }));
    const saving = store.saveFile("/copy.ocp");
    expect(store.applyExternalSnapshot({ ...start, save_epoch: 3 })).toBe(true);
    release();
    expect(await saving).toBe(false);
    expect(store.filePath()).toBe(start.file_path);
  });

  it("ignores failed-load reconciliation superseded by another Open", async () => {
    let resume!: () => void;
    invokeMock.mockImplementation(async (command, args) => {
      if (command === "open_file") {
        if (args.path === "/busy.ocp") throw { kind: "project_in_use" };
        return snapshot(13, "Other", "/other.ocp");
      }
      if (command === "get_project") return new Promise(resolve => {
        resume = () => resolve({ ...snapshot(20, "Stale"), dirty: true });
      });
      if (command === "get_transport_state") return TRANSPORT_STOPPED();
    });
    const opening = store.openFile("/busy.ocp");
    await vi.waitFor(() => expect(resume).toBeDefined());
    await store.openFile("/other.ocp");
    resume();
    await opening;
    expect(store.project.name).toBe("Other");
    expect(store.filePath()).toBe("/other.ocp");
    expect(store.dirty()).toBe(false);
    expect(store.error()).toBeNull();
  });

  it.each(["success", "edit-first", "save-first", "failure", "different"])("matches a Save As received before the Open reply to its installation (%s)", async outcome => {
    await mount();
    const start = { ...snapshot(10), document_start: 8, save_epoch: 1 };
    const opened = { ...snapshot(11, "Opened", "/B.ocp"), document_start: 11, save_epoch: 1 };
    const saved = { ...opened, file_path: "/C.ocp", save_epoch: 2 };
    const edited = { ...saved, ...snapshot(12, "Edited", "/C.ocp"), dirty: true };
    const other = { ...snapshot(13, "Other", "/D.ocp"), document_start: 13, save_epoch: 2 };
    invokeMock.mockResolvedValueOnce(start);
    await store.initProject();
    const generation = store.documentIdentity().generation;
    let finish!: () => void;
    invokeMock.mockImplementation(async (command, args) => {
      if (command === "get_project") return start;
      if (command === "set_loop_region") return {
        start_beats: args.startBeats, end_beats: args.endBeats, enabled: args.enabled,
      };
      if (command === "open_file") return new Promise((resolve, reject) => {
        finish = () => outcome === "failure" ? reject({ kind: "project_in_use" })
          : resolve(outcome === "different" ? other : opened);
      });
      if (command === "get_transport_state") return TRANSPORT_STOPPED();
      if (command === "get_undo_state") return { can_undo: true, can_redo: false };
    });
    const opening = store.openFile(outcome === "different" ? "/D.ocp" : "/B.ocp");
    await vi.waitFor(() => expect(finish).toBeDefined());
    if (outcome === "edit-first") emit({ snapshot: edited, replaces_document: false });
    emit({ snapshot: saved, replaces_document: false });
    if (outcome === "save-first") emit({ snapshot: edited, replaces_document: false });
    expect(store.filePath()).toBe(start.file_path);
    const region = JSON.stringify({ start: 2, end: 4, enabled: true });
    const loops = new Map([["opencompose.loop:/B.ocp", region]]);
    vi.stubGlobal("localStorage", {
      getItem: (key: string) => loops.get(key),
      setItem: (key: string, value: string) => loops.set(key, value),
      removeItem: (key: string) => loops.delete(key),
    });
    try {
      finish();
      await opening;
    } finally {
      vi.unstubAllGlobals();
    }
    const adopted = outcome !== "failure" && outcome !== "different";
    expect(loops.get(adopted ? "opencompose.loop:/C.ocp" : "opencompose.loop:/B.ocp")).toBe(region);
    if (adopted) expect(invokeMock).toHaveBeenCalledWith("set_loop_region", {
      startBeats: 2, endBeats: 4, enabled: true,
    });
    const expected = outcome === "failure" ? start : outcome === "different" ? other : outcome === "success" ? saved : edited;
    expect(store.documentIdentity()).toEqual({ generation: generation + Number(outcome !== "failure"), path: expected.file_path });
    expect(store.filePath()).toBe(expected.file_path);
    expect(store.projectRevision).toBe(expected.revision);
    expect(store.project.name).toBe(expected.project.name);
    expect(store.dirty()).toBe(expected.dirty);
    if (adopted) {
      invokeMock.mockResolvedValueOnce({ ...makeSavedFile("/C.ocp"), revision: expected.revision, save_epoch: 3 });
      expect(await store.saveFile()).toBe(true);
      expect(invokeMock).toHaveBeenCalledWith("save_file", {
        path: null, expectedPath: "/C.ocp", expectedRevision: expected.revision, expectedSaveEpoch: 2,
      });
    }
  });

  it.each([false, true])("adopts an external Save As with a later edit arriving first: %s", async editFirst => {
    await mount();
    const start = { ...snapshot(10), document_start: 8, save_epoch: 2 };
    invokeMock.mockResolvedValueOnce(start);
    await store.initProject();
    const generation = store.documentIdentity().generation;
    const saved = { ...start, save_epoch: 3, file_path: "/other/copy.ocp" };
    const edited = { ...saved, revision: 11, dirty: true };
    if (editFirst) emit({ snapshot: edited, replaces_document: false });
    emit({ snapshot: saved, replaces_document: false });
    expect(store.documentIdentity()).toEqual({ generation, path: saved.file_path });
    expect(store.dirty()).toBe(editFirst);
    if (!editFirst) emit({ snapshot: edited, replaces_document: false });
    expect(store.projectRevision).toBe(11);
    expect(store.dirty()).toBe(true);
    expect(store.applyAiSnapshot({ ...start, revision: 11 })).toBe(false);
    emit({ snapshot: { ...saved, revision: 15, document_start: 14, save_epoch: 4, file_path: "/wrong.ocp" }, replaces_document: false });
    expect(store.filePath()).toBe(saved.file_path);
    invokeMock.mockResolvedValueOnce({ ...makeSavedFile(saved.file_path), revision: 11, save_epoch: 4 });
    expect(await store.saveFile()).toBe(true);
    expect(invokeMock).toHaveBeenCalledWith("save_file", {
      path: null, expectedPath: saved.file_path, expectedRevision: 11, expectedSaveEpoch: 3,
    });
  });

  it("ignores stale and duplicate snapshots from the same document", async () => {
    await mount();
    emit({ snapshot: snapshot(11, "Newest"), replaces_document: false });
    emit({ snapshot: snapshot(10, "Stale"), replaces_document: false });
    emit({ snapshot: snapshot(11, "Duplicate"), replaces_document: false });
    expect(store.project.name).toBe("Newest");
    expect(calls("get_undo_state")).toHaveLength(1);
  });

  it("refuses ordinary edits for a different document even at a newer revision", async () => {
    await mount();
    emit({ snapshot: snapshot(20, "Other", "/music/other.ocp"), replaces_document: false });
    expect(store.project.name).toBe("Current");
    expect(calls("get_undo_state")).toHaveLength(0);
  });

  it("advances document identity and drops picks for an explicit replacement", async () => {
    await mount();
    const generation = store.documentIdentity().generation;
    store.setBlockSelection([{ kind: "clip", trackIndex: 0, index: 0 }]);
    emit({ snapshot: snapshot(12, "Opened", "/music/other.ocp"), replaces_document: true });
    expect(store.project.name).toBe("Opened");
    expect(store.filePath()).toBe("/music/other.ocp");
    expect(store.documentIdentity().generation).toBe(generation + 1);
    expect(store.blockSelection()).toEqual([]);
  });

  it("leaves an active local document load in control", async () => {
    await mount();
    let finish!: (value: ReturnType<typeof snapshot>) => void;
    invokeMock.mockImplementation(async (command: string) => {
      if (command === "get_project") return new Promise(resolve => { finish = resolve; });
      return undefined;
    });
    const loading = store.initProject();
    emit({ snapshot: snapshot(30, "External", "/music/external.ocp"), replaces_document: true });
    expect(store.project.name).toBe("Current");
    finish(snapshot(15, "Local load"));
    await loading;
    expect(store.project.name).toBe("Local load");
  });

  it("buffers startup events and keeps replacement identity for a subsequent edit", async () => {
    let finish!: () => void;
    await mount(new Promise<void>(resolve => { finish = resolve; }));
    emit({ snapshot: snapshot(12, "Opened", "/music/other.ocp"), replaces_document: true });
    emit({ snapshot: snapshot(13, "Edited", "/music/other.ocp"), replaces_document: false });
    expect(store.project.name).toBe("Current");
    finish();
    await vi.waitFor(() => expect(store.project.name).toBe("Edited"));
    expect(store.filePath()).toBe("/music/other.ocp");
  });

  it("unsubscribes and ignores events after disposal", async () => {
    const release = vi.fn();
    listenMock.mockResolvedValueOnce(release);
    await mount();
    stop!();
    expect(release).toHaveBeenCalledOnce();
    emit({ snapshot: snapshot(12, "Disposed"), replaces_document: false });
    expect(store.project.name).toBe("Current");
  });

  it("releases a subscription that finishes registering after disposal", async () => {
    let register!: (release: () => void) => void;
    const release = vi.fn();
    listenMock.mockImplementationOnce(() => new Promise(resolve => { register = resolve; }));
    await mount();
    stop!(); register(release);
    await vi.waitFor(() => expect(release).toHaveBeenCalledOnce());
  });
});

describe("terminal admission", () => {
  it("drops the attachment badge when another project replaces the document", async () => {
    await mount();
    const attached = listenMock.mock.calls.find(call => call[0] === "terminal_attachment")![1];
    attached({ payload: true });
    expect(terminalAttached()).toBe(true);
    emit({ snapshot: snapshot(12, "Opened", "/music/other.ocp"), replaces_document: true });
    expect(terminalAttached()).toBe(false);
  });

  it("clears the badge after Save As while keeping the same open document", async () => {
    await mount();
    const attached = listenMock.mock.calls.find(call => call[0] === "terminal_attachment")![1];
    attached({ payload: true });
    const generation = store.documentIdentity().generation;
    let epoch = 0;
    const save = async (path: string) => {
      invokeMock.mockImplementation(async (command: string) =>
        command === "save_file" ? { ...makeSavedFile(path), revision: 10, save_epoch: ++epoch } : undefined);
      expect(await store.saveFile(path)).toBe(true);
      expect(store.documentIdentity().generation).toBe(generation);
      expect(store.filePath()).toBe(path);
    };
    await save("/music/current.ocp");
    expect(terminalAttached()).toBe(true);
    await save("/music/new.ocp");
    expect(terminalAttached()).toBe(false);
    await save("/music/current.ocp");
    expect(terminalAttached()).toBe(false);
  });

  it("shows attachment and refuses a stale revision, pending source draft or closed window", async () => {
    await mount();
    const attached = listenMock.mock.calls.find(call => call[0] === "terminal_attachment")![1];
    const check = listenMock.mock.calls.find(call => call[0] === "terminal_edit_check")![1];
    const reply = "terminal-ready-" + "a".repeat(64);
    const probe = (revision: number) => check({ payload: { revision, reply } });
    attached({ payload: true });
    expect(terminalAttached()).toBe(true);
    probe(9);
    expect(emitReply).toHaveBeenLastCalledWith(reply, false);
    probe(10);
    expect(emitReply).toHaveBeenLastCalledWith(reply, true);
    store.editDraft("unfinished");
    probe(10);
    expect(emitReply).toHaveBeenLastCalledWith(reply, false);
    // A keystroke can also land after the check and before the event.
    emit({ snapshot: snapshot(11, "Edited"), replaces_document: false });
    expect(store.dslDraft()?.source).toBe("unfinished");
    expect(store.staleDraft()).toBe(true);
    store.editDraft(store.dslSource());
    attached({ payload: false });
    expect(terminalAttached()).toBe(false);
    stop!();
    vi.mocked(emitReply).mockClear();
    probe(11);
    expect(emitReply).not.toHaveBeenCalled();
  });
});

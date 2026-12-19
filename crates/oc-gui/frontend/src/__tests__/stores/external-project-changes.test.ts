import { beforeEach, afterEach, describe, expect, it, vi } from "vitest";
import { invokeMock, listenMock, makeAuditionTransport, makeSavedFile, makeSnapshot, TRANSPORT_PLAYING, TRANSPORT_STOPPED } from "../setup";
import type { TransportSnapshot } from "../../types/transport";
import type { PlainEditReply } from "../../stores/clipReply";
import { store } from "../../stores/project";
import { recordStore, type RecordState } from "../../stores/record";
import { mountExternalProjectChanges, retryTerminalRefresh, terminalAttached, terminalEditing, terminalRefreshNeeded, type ExternalProjectChange } from "../../stores/externalProjectChanges";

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

const placement = { id: 5, content: { Shared: { id: 3, name: "Lead" } },
  pass: { start: { bar: 1, beat: 1, subdivision: 0 }, end: { bar: 2, beat: 1, subdivision: 0 } } };

function authored(revision: number, name: string, content_epoch = revision, transaction_id: number | null = null) {
  return {
    ...snapshot(revision), document_start: 8, content_epoch, save_epoch: 2, workspace_epoch: 9, transaction_id,
    dsl_source: `@clip Lead\n@track Keys | ${name}`,
    authored: {
      project: {
        tracks: [{ id: 1, name: "Keys", placements: [
          { ...placement, name }, { ...placement, id: 6, name: "Unchanged" },
        ] }],
        clips: [{ id: 3, name: "Lead", content: { Instrument: { instruments: [] } } }],
        buses: [], presets: [],
      },
      playback_gap: null,
    },
  };
}

function trackPatch(before: ReturnType<typeof authored>, after: ReturnType<typeof authored>): PlainEditReply {
  const empty = { length: 0, changed: [] };
  const retain = { length: 1, changed: [] };
  const { document_start, revision, content_epoch, save_epoch, workspace_epoch } = before;
  const row = after.authored.project.tracks[0];
  const project = { ...after.authored.project, tracks: [{ ...row, placements: [row.placements[0]] }], clips: [] };
  return {
    ...after,
    authored: { ...after.authored, project },
    project: { ...after.project, presets: [] },
    edit_patch: {
      base: { document_start, revision, content_epoch, save_epoch, workspace_epoch },
      prefix: 0, suffix: 0, audio: empty, audio_clips: [],
      authored: { tracks: { length: 1, changed: [0] }, definitions: retain, presets: empty, buses: empty },
      placements: [[0, { length: 2, changed: [0] }]],
      score: { tracks: empty, definitions: empty, presets: retain, buses: empty },
    },
  };
}

describe("external project synchronization", () => {
  it("merges a terminal track patch against the current authored revision without reading the project", async () => {
    const before = authored(10, "Intro");
    invokeMock.mockResolvedValueOnce(before);
    await store.initProject();
    await mount();
    const definition = store.authoredClipDefinitions().get(3);
    const unchanged = store.authoredRows()[0].placements[1];
    invokeMock.mockClear();

    emit({ snapshot: trackPatch(before, authored(11, "Theme")), replaces_document: false });

    expect(store.documentRevision()).toBe(11);
    expect(store.authoredRows()[0].placements[0].label).toBe("Theme");
    expect(store.authoredClipDefinitions().get(3)).toBe(definition);
    expect(store.authoredRows()[0].placements[1]).toBe(unchanged);
    expect(calls("get_project")).toHaveLength(0);
  });

  it("merges an agent patch in a score project without reading the entire score", async () => {
    const before = { ...snapshot(10), document_start: 8, content_epoch: 10, save_epoch: 2, workspace_epoch: 9 };
    invokeMock.mockResolvedValueOnce(before);
    await store.initProject();
    await mount();
    const presets = store.project.presets;
    const empty = { length: 0, changed: [] };
    invokeMock.mockClear();
    emit({
      replaces_document: false,
      snapshot: {
        ...before,
        revision: 11, content_epoch: 11,
        dsl_source: "// changed",
        project: { ...before.project, name: "Renamed score", presets: [] },
        edit_patch: {
          base: { document_start: 8, revision: 10, content_epoch: 10, save_epoch: 2, workspace_epoch: 9 },
          prefix: 0, suffix: 0, audio: empty, audio_clips: [], authored: null,
          score: { tracks: empty, definitions: empty, presets: { length: 1, changed: [] }, buses: empty },
        },
      },
    });
    expect(store.project.name).toBe("Renamed score");
    expect(store.project.presets).toBe(presets);
    expect(calls("get_project")).toHaveLength(0);
  });

  it("rejects an agent patch and its recovery read from an older workspace", async () => {
    const before = authored(10, "Intro");
    invokeMock.mockResolvedValueOnce(before);
    await store.initProject();
    await mount();
    const stale = { ...authored(11, "Foreign edit"), workspace_epoch: 8 };
    const patch = trackPatch({ ...before, workspace_epoch: 8 }, stale);
    const fallback = invokeMock.getMockImplementation()!;
    invokeMock.mockClear();
    invokeMock.mockImplementation(async (name, args) => {
      if (name === "get_project") return stale;
      return fallback(name, args);
    });
    emit({ snapshot: patch, replaces_document: false });
    await Promise.resolve();
    await Promise.resolve();
    expect(calls("get_project")).toHaveLength(1);
    expect(store.documentRevision()).toBe(10);
    expect(store.authoredRows()[0].placements[0].label).toBe("Intro");
  });

  it("never applies a stale agent fallback after a different project is installed", async () => {
    const before = authored(10, "Intro");
    invokeMock.mockResolvedValueOnce(before);
    await store.initProject();
    await mount();
    let complete!: (value: ReturnType<typeof authored>) => void;
    invokeMock.mockClear();
    invokeMock.mockImplementation(async name => name === "get_project"
      ? new Promise(resolve => { complete = resolve; })
      : { can_undo: true, can_redo: false });
    const after = authored(12, "Missed edit");
    emit({ snapshot: trackPatch(authored(11, "Unknown"), after), replaces_document: false });
    expect(calls("get_project")).toHaveLength(1);
    emit({ snapshot: { ...snapshot(20, "Replacement", "/music/next.ocp"), document_start: 20 }, replaces_document: true });
    complete(after);
    await Promise.resolve();
    await Promise.resolve();
    expect(store.filePath()).toBe("/music/next.ocp");
    expect(store.projectRevision).toBe(20);
  });

  it("retains a recovered agent edit when a concurrent Open fails", async () => {
    const before = authored(10, "Intro");
    invokeMock.mockResolvedValueOnce(before);
    await store.initProject();
    await mount();
    const committed = authored(12, "Recovered");
    let rejectOpen!: (error: Error) => void;
    invokeMock.mockImplementation(async name => {
      if (name === "clip_project") return new Promise((_, reject) => { rejectOpen = reject; });
      if (name === "get_project") return committed;
      if (name === "get_undo_state") return { can_undo: true, can_redo: false };
    });
    const opening = store.openFile("/music/busy.ocp");
    await vi.waitFor(() => expect(rejectOpen).toBeDefined());
    emit({ snapshot: trackPatch(authored(11, "Missed"), committed), replaces_document: false });
    await Promise.resolve();
    await Promise.resolve();
    rejectOpen(new Error("Open failed"));
    await opening;
    expect(store.filePath()).toBe(before.file_path);
    expect(store.documentRevision()).toBe(12);
    expect(store.authoredRows()[0].placements[0].label).toBe("Recovered");
  });

  it("keeps a newer patch that arrives during a same-document fallback read", async () => {
    const before = authored(10, "Intro");
    invokeMock.mockResolvedValueOnce(before);
    await store.initProject();
    await mount();
    let complete!: (value: ReturnType<typeof authored>) => void;
    invokeMock.mockClear();
    invokeMock.mockImplementation(async name => name === "get_project"
      ? new Promise(resolve => { complete = resolve; })
      : { can_undo: true, can_redo: false });
    const missed = authored(12, "Missed edit");
    emit({ snapshot: trackPatch(authored(11, "Unknown"), missed), replaces_document: false });
    expect(calls("get_project")).toHaveLength(1);
    emit({ snapshot: trackPatch(before, authored(13, "Latest")), replaces_document: false });
    complete(missed);
    await Promise.resolve();
    await Promise.resolve();
    expect(store.documentRevision()).toBe(13);
    expect(store.authoredRows()[0].placements[0].label).toBe("Latest");
  });

  it("adopts a provisional turn and its rollback, then discards a delayed provisional update", async () => {
    const before = authored(10, "Intro");
    const during = authored(10, "Working edit", 11, 4);
    invokeMock.mockResolvedValueOnce(before);
    await store.initProject();
    await mount();
    invokeMock.mockClear();

    emit({ snapshot: trackPatch(before, during), replaces_document: false });
    expect(store.authoredRows()[0].placements[0].label).toBe("Intro");
    expect(store.applyAgentEditReply(trackPatch(before, during), { provisional: true })).toBe(true);
    expect(store.authoredRows()[0].placements[0].label).toBe("Working edit");
    expect(store.applyAgentEditReply(trackPatch(during, authored(11, "Intro", 10)), { provisional: true })).toBe(true);
    expect(store.authoredRows()[0].placements[0].label).toBe("Intro");
    expect(store.applyAgentEditReply(trackPatch(before, during), { provisional: true })).toBe(false);
    expect(calls("get_project")).toHaveLength(0);
  });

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
    if (command === "open_file") await store.openFile("/other.ocp", "score");
    else await store.openFile("/other.ocp");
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
    const opening = store.openFile("/busy.ocp", "score");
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
    await store.openFile("/busy.ocp", "score");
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
    const first = store.openFile("/first.ocp", "score");
    await vi.waitFor(() => expect(release).toBeDefined());
    invokeMock.mockRejectedValueOnce({ kind: "project_in_use" });
    invokeMock.mockResolvedValueOnce({
      ...snapshot(12, "Survivor", "/first.ocp"), document_start: 11, save_epoch: 2, dirty: true,
    });
    await store.openFile("/busy.ocp", "score");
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
    const opening = store.openFile("/busy.ocp", "score");
    await vi.waitFor(() => expect(resume).toBeDefined());
    await store.openFile("/other.ocp", "score");
    resume();
    await opening;
    expect(store.project.name).toBe("Other");
    expect(store.filePath()).toBe("/other.ocp");
    expect(store.dirty()).toBe(false);
    expect(store.error()).toBeNull();
  });

  it.each((["score", "clip"] as const).flatMap(reader =>
    ["success", "edit-first", "save-first", "failure", "different"].map(outcome => ({ reader, outcome })),
  ))("matches a Save As received before the $reader Open reply to its installation ($outcome)", async ({ reader, outcome }) => {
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
      if (command === (reader === "clip" ? "clip_project" : "open_file")) return new Promise((resolve, reject) => {
        finish = () => outcome === "failure" ? reject({ kind: "project_in_use" })
          : resolve(outcome === "different" ? other : opened);
      });
      if (command === "get_transport_state") return TRANSPORT_STOPPED();
      if (command === "get_undo_state") return { can_undo: true, can_redo: false };
    });
    const opening = store.openFile(outcome === "different" ? "/D.ocp" : "/B.ocp", reader);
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

  it("refreshes only the clip edit base after an external inverse at the same revision", async () => {
    const base = { ...snapshot(10), document_start: 8, save_epoch: 2, content_epoch: 4,
      authored: { project: { buses: [], tracks: [{ id: 5, name: "Keys", placements: [{ id: 7 }] }] },
        playback_gap: null } };
    invokeMock.mockResolvedValueOnce(base);
    await store.initProject();
    await mount();
    const before = store.clockTarget();
    expect(before.content_epoch).toBe(4);
    const generation = store.documentIdentity().generation;
    invokeMock.mockClear();
    // The operator can type after terminal_edit_check but before publication.
    store.editDraft("unfinished");
    const next = { ...base, content_epoch: 6 };
    emit({ snapshot: next, replaces_document: false });
    expect(store.dslDraft()?.source).toBe("unfinished");
    expect(store.staleDraft()).toBe(false);
    store.editDraft(store.dslSource());
    expect(store.selectedPlacementId()).toBe(7);
    expect(store.documentIdentity().generation).toBe(generation);
    expect(store.projectRevision).toBe(10);
    expect(store.dirty()).toBe(false);
    expect(calls("get_undo_state")).toHaveLength(0);
    expect(store.clockTarget().content_epoch).toBe(6);

    for (const invalid of [
      base, next, { ...next, content_epoch: 7, document_start: 9 },
      { ...next, content_epoch: 7, save_epoch: -1 }, { ...next, content_epoch: 7, transaction_id: 1 },
      { ...next, content_epoch: 7, dsl_source: "different" },
      { ...next, content_epoch: 7, file_path: "/music/other.ocp" },
    ]) expect(store.applyExternalSnapshot(invalid)).toBe(false);

    // Even a local no-op completed before the inverse can arrive late.
    store.applyPreviewSnapshot(base);
    await store.setTempo(137, before);
    expect(calls("clip_clock")).toHaveLength(0);
    invokeMock.mockResolvedValueOnce({ ...next, revision: 11, content_epoch: 7 });
    await store.setTempo(137);
    expect(calls("clip_clock")[0][1]).toMatchObject({
      request: { document_start: 8, revision: 10, content_epoch: 6, save_epoch: 2 },
    });
  });

  it.each(["/music/current.ocp", "/music/copy.ocp"])("keeps a newer save to %s when the inverse arrives late", async path => {
    const base = { ...snapshot(10), document_start: 8, save_epoch: 2, content_epoch: 4, dirty: true,
      authored: { project: { buses: [], tracks: [] }, playback_gap: null } };
    invokeMock.mockResolvedValueOnce(base);
    await store.initProject();
    await mount();
    invokeMock.mockResolvedValueOnce({ ...makeSavedFile(path), revision: 10, save_epoch: 3 });
    expect(await store.saveFile(path)).toBe(true);
    emit({ snapshot: { ...base, content_epoch: 6 }, replaces_document: false });
    expect(store.clockTarget()).toMatchObject({ document_start: 8, revision: 10, save_epoch: 3, content_epoch: 6 });
    expect(store.filePath()).toBe(path);
    expect(store.dirty()).toBe(false);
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

describe("playback across external document replacement", () => {
  const current = { ...snapshot(10), duration_seconds: 30, document_start: 8, save_epoch: 1 };
  const replacement = { ...snapshot(12, "Opened", "/music/other.ocp"), duration_seconds: 9 };
  const replace = () => emit({ snapshot: replacement, replaces_document: true });
  const playing = { ...TRANSPORT_PLAYING(), position_beats: 8, position_seconds: 3.75 };
  const resumed = { ...playing, position_beats: 4, position_seconds: 1.875, duration_seconds: 9 };
  let hold: string;
  let release: (value: TransportSnapshot) => void;
  let fail: (error: Error) => void;
  let live: TransportSnapshot;

  beforeEach(async () => {
    vi.useFakeTimers();
    hold = "get_transport_state";
    live = playing;
    invokeMock.mockImplementation(async (command, args) => {
      if (command === hold) {
        hold = "";
        return new Promise<TransportSnapshot>((resolve, reject) => { release = resolve; fail = reject; });
      }
      if (command === "get_project") return current;
      if (command === "set_take_solo") return args;
      if (command === "get_undo_state") return { can_undo: true, can_redo: false };
      if (command === "transport_stop" || command === "transport_pause") return TRANSPORT_STOPPED();
      if (command === "transport_seek") return { ...resumed, playing: false, position_beats: args.beat };
      if (command === "resume_audition") return makeAuditionTransport("Old");
      if (command === "preview_track" || command === "transport_play" || command === "get_transport_state") return live;
      return undefined;
    });
    await store.initProject();
    await mount();
  });

  afterEach(async () => {
    hold = "";
    recordStore.dispose();
    await store.stop();
    vi.useRealTimers();
  });

  function expectReset() {
    expect(store.project.name).toBe("Opened");
    expect(store.transport()).toEqual({ ...TRANSPORT_STOPPED(), duration_seconds: 9 });
    expect(store.smoothPositionBeats()).toBe(0);
    expect(store.cursorActive()).toBe(false);
    expect(store.scrubPosition()).toBeNull();
    expect(store.previewCursorBeats()).toBeNull();
    expect(store.previewTrackIndex()).toBeNull();
    expect(store.auditionActive()).toBe(false);
    expect(store.audition()).toBeNull();
    expect(store.playbackPlaying()).toBe(false);
    expect(store.loading()).toBe(false);
    expect(calls("transport_stop")).toHaveLength(0);
    expect(calls("stop_audition")).toHaveLength(0);
  }

  it.each(["arrangement", "track", "preset"])("retires an outstanding %s poll without stopping the new project", async owner => {
    if (owner === "track") await store.previewTrack(0);
    else if (owner === "preset") await store.previewPreset("Old");
    else await store.play();
    await vi.advanceTimersByTimeAsync(50);
    expect(calls("get_transport_state")).toHaveLength(1);
    replace();
    release(owner === "preset" ? makeAuditionTransport("Old") : playing);
    await vi.advanceTimersByTimeAsync(0);
    expectReset();
    await vi.advanceTimersByTimeAsync(200);
    expect(calls("get_transport_state")).toHaveLength(1);
    expectReset();
    live = resumed;
    expect(await store.seek(4)).toBe(true);
    await store.togglePlayPause();
    expect(store.transport()).toEqual(resumed);
    await vi.advanceTimersByTimeAsync(50);
    expect(calls("get_transport_state")).toHaveLength(2);
  });

  it.each(["arrangement", "preset"])("checks the document before adopting a recovered project from the %s poll", async owner => {
    if (owner === "preset") await store.previewPreset("Old");
    else await store.play();
    await vi.advanceTimersByTimeAsync(50);
    replace();
    // An equal revision alone cannot identify a document.
    release({ ...TRANSPORT_STOPPED(), project: snapshot(12, "Old take") });
    await vi.advanceTimersByTimeAsync(0);
    expectReset();
  });

  it.each(["transport_play", "transport_seek", "preview_track", "preview_preset"])("retires an outstanding %s command before the next Play", async command => {
    hold = command;
    const pending = command === "transport_play" ? store.play()
      : command === "transport_seek" ? store.seek(8)
      : command === "preview_track" ? store.previewTrack(0) : store.previewPreset("Old");
    await vi.advanceTimersByTimeAsync(0);
    expect(calls(command)).toHaveLength(1);
    store.setScrubPosition(8);
    replace();
    expectReset();
    live = resumed;
    await store.togglePlayPause();
    release(playing);
    await pending;
    expect(store.transport()).toEqual(resumed);
    expect(calls("transport_pause")).toHaveLength(0);
    expect(calls("stop_audition")).toHaveLength(0);
  });

  it("retires Play loading after a preset preview has parked the transport", async () => {
    hold = "transport_play";
    const pending = store.play();
    expect(store.loading()).toBe(true);
    await store.previewPreset("Old");
    expect(calls("transport_pause")).toHaveLength(1);
    expect(store.transport().playing).toBe(false);
    replace();
    release(playing);
    await pending;
    expectReset();
  });

  it("keeps an unrelated render busy while retiring Play", async () => {
    hold = "transport_play";
    const pending = store.play();
    let finish!: () => void;
    invokeMock.mockImplementationOnce(() => new Promise<void>(resolve => { finish = resolve; }));
    const render = store.renderAudio({ export_id: "export-1", scope: "mix", options: {} });
    replace();
    release(playing);
    await pending;
    expect(store.loading()).toBe(true);
    finish();
    await render;
    expectReset();
  });

  it("does not finish an old Stop against the replacement after releasing a preview", async () => {
    await store.previewPreset("Old");
    hold = "stop_audition";
    const pending = store.stop();
    expect(calls("stop_audition")).toHaveLength(1);
    replace();
    release(TRANSPORT_STOPPED());
    await pending;
    expect(calls("transport_stop")).toHaveLength(0);
    expect(store.transport().duration_seconds).toBe(9);
  });

  it.each(["track", "preset"])("ignores an old %s preview error after replacement", async owner => {
    if (owner === "track") {
      await store.previewTrack(0);
      await store.togglePlayPause();
      invokeMock.mockRejectedValueOnce(new Error("resume"));
      hold = "transport_pause";
    } else {
      await store.previewPreset("Old");
      hold = "stop_audition";
    }
    const pending = owner === "track" ? store.togglePlayPause() : store.stopAudition();
    await vi.advanceTimersByTimeAsync(0);
    expect(hold).toBe("");
    replace();
    fail(new Error("preview"));
    await pending;
    expect(store.error()).toBeNull();
    expect(calls("transport_seek")).toHaveLength(0);
  });

  it.each(["success", "failure"])("ignores a late preview recovery seek on %s", async outcome => {
    hold = "transport_seek";
    invokeMock.mockRejectedValueOnce(new Error("preview"));
    const pending = store.previewTrack(0);
    await vi.advanceTimersByTimeAsync(0);
    expect(calls("transport_seek")).toHaveLength(1);
    replace();
    live = resumed;
    await store.play();
    if (outcome === "failure") fail(new Error("recovery"));
    else release(playing);
    await pending;
    expect(store.transport()).toEqual(resumed);
    expect(store.cursorActive()).toBe(true);
    await vi.advanceTimersByTimeAsync(32);
    expect(store.smoothPositionBeats()).toBeGreaterThan(4);
  });

  it.each(["local", "external"])("clears take solo only on an accepted %s replacement", async origin => {
    await store.auditionTake("vox", 2);
    const solo = { track: "vox", take: 2 };
    await store.stop();
    expect(store.takeSolo()).toEqual(solo);
    emit({ snapshot: { ...current, revision: 11 }, replaces_document: false });
    expect(store.takeSolo()).toEqual(solo);
    invokeMock.mockImplementation(async command => {
      if (command === "open_file") throw new Error("refused");
      if (command === "get_project") return { ...current, revision: 11 };
      if (command === "transport_stop") return TRANSPORT_STOPPED();
    });
    await store.openFile("/music/refused.ocp", "score");
    expect(store.takeSolo()).toEqual(solo);
    if (origin === "external") replace();
    else {
      invokeMock.mockImplementation(async command => {
        if (command === "open_file") return replacement;
        if (command === "transport_stop") return TRANSPORT_STOPPED();
      });
      await store.openFile(replacement.file_path!, "score");
    }
    expect(store.project.name).toBe("Opened");
    expect(store.takeSolo()).toBeNull();
    expect(calls("set_take_solo")).toHaveLength(1);
  });

  it.each(["success", "failure"])("ignores an old take solo %s after a new solo", async outcome => {
    let finish!: () => void;
    invokeMock.mockImplementationOnce(() => new Promise((resolve, reject) => {
      finish = () => outcome === "success" ? resolve({ track: "vox", take: 2 }) : reject(new Error("old"));
    }));
    const pending = store.auditionTake("vox", 2);
    replace();
    await store.auditionTake("vox", 3);
    finish();
    await pending;
    expect(store.takeSolo()).toEqual({ track: "vox", take: 3 });
    expect(store.error()).toBeNull();
  });

  const recorded: RecordState = {
    armed: "Lead", recording: false, seconds: 0, report: "Old take", disabled_reason: null,
    count_in_remaining_frames: 0, mode: "midi", audio_device: null,
    midi: { target: "Old pattern", quantise: "eighth", overdub: true, input: "Keys" },
  };
  const take = { ...TRANSPORT_STOPPED(), duration_seconds: 30, position_beats: 8,
    record: recorded, project: snapshot(12, "Old take") };

  it.each(["local", "external"])("drops a committed take and MIDI selection on %s replacement", async origin => {
    invokeMock.mockResolvedValueOnce({ ...take, project: { ...current, revision: 11 } });
    await recordStore.stop();
    expect(store.selectedPatternName()).toBe("Old pattern");
    expect(store.transport().record).toEqual(recorded);
    if (origin === "external") replace();
    else {
      invokeMock.mockImplementation(async command => command === "open_file" ? replacement : undefined);
      await store.openFile(replacement.file_path!, "score");
    }
    expect(store.project.name).toBe("Opened");
    expect(store.transport().record).toBeUndefined();
    expect(store.selectedPatternName()).toBeNull();
  });

  it("keeps the new playback and selection when the previous take finishes late", async () => {
    hold = "stop_recording";
    const pending = recordStore.stop();
    replace();
    store.setSelectedPatternName("New pattern");
    live = resumed;
    await store.seek(4);
    await store.play();
    release(take);
    await pending;
    expect(store.transport()).toEqual(resumed);
    expect(store.smoothPositionBeats()).toBe(4);
    expect(store.selectedPatternName()).toBe("New pattern");
    expect(store.project.name).toBe("Opened");
    expect(recordStore.report()).toBeNull();
    expect(recordStore.armed()).toBeNull();
  });

  it("clears a recording refusal when replacing the document", async () => {
    invokeMock.mockRejectedValueOnce(new Error("old refusal"));
    await recordStore.arm("Lead");
    expect(recordStore.error()).toContain("old refusal");
    replace();
    expect(recordStore.error()).toBeNull();
  });

  it("drops pending record state and targets while retaining device and MIDI settings", async () => {
    recordStore.adoptRecord(recorded);
    hold = "stop_recording";
    const pending = recordStore.stop();
    expect(recordStore.pending()).toBe(true);
    replace();
    const pendingAtOpen = recordStore.pending();
    fail(new Error("late"));
    await pending;
    expect(pendingAtOpen).toBe(false);
    expect(recordStore.error()).toBeNull();
    expect(recordStore.midi()).toEqual({ ...recorded.midi, target: null });
    expect(recordStore.armed()).toBeNull();
    expect(recordStore.report()).toBeNull();
  });

  it.each(["start", "arm", "quantise", "overdub"])("keeps a new arm request active through a late %s reply", async action => {
    let finish!: () => void;
    const settings = { ...recorded.midi, quantise: action === "quantise" ? "eighth" : "off", overdub: action === "overdub" };
    invokeMock.mockImplementationOnce(() => new Promise(resolve => {
      finish = () => resolve(action === "start" || action === "arm"
        ? { ...playing, record: { ...recorded, recording: true } } : settings);
    }));
    const pending = action === "start" ? recordStore.start() : action === "arm" ? recordStore.arm("Lead")
      : action === "quantise" ? recordStore.setQuantise("eighth") : recordStore.setOverdub(true);
    replace();
    hold = "arm_track";
    const arm = recordStore.arm("Other");
    finish();
    await pending;
    expect(recordStore.recording()).toBe(false);
    expect(recordStore.midi().target).toBeNull();
    if (action === "quantise" || action === "overdub") {
      expect(recordStore.midi()).toEqual({ ...settings, target: null, input: null });
      expect(calls("get_transport_state")).toHaveLength(0);
    }
    expect(recordStore.pending()).toBe(true);
    expectReset();
    release({ ...take, record: { ...recorded, armed: "Other" } });
    await arm;
    expect(recordStore.armed()).toBe("Other");
    expect(recordStore.pending()).toBe(false);
  });

  it.each(["success", "failure"])("respects a newer MIDI setting %s when a confirmation arrives late", async outcome => {
    let finish!: () => void;
    invokeMock.mockImplementationOnce(() => new Promise(resolve => {
      finish = () => resolve({ ...recorded.midi, quantise: "off" });
    }));
    const pending = recordStore.setOverdub(true);
    replace();
    const next = { target: "New pattern", quantise: "off", overdub: false, input: "Other keys" } as const;
    recordStore.adoptRecord({ ...recorded, armed: "Other", midi: next, report: "New take" });
    if (outcome === "success") invokeMock.mockResolvedValueOnce(next);
    else invokeMock.mockRejectedValueOnce(new Error("new refusal"));
    await recordStore.setOverdub(false);
    finish();
    await pending;
    expect(recordStore.midi()).toEqual({ ...next, overdub: outcome === "failure" });
    expect(recordStore.error()).toBe(outcome === "failure" ? "Error: new refusal" : null);
    expect(recordStore.armed()).toBe("Other");
    expect(recordStore.report()).toBe("New take");
  });

  it("accepts a pending recording after a same-document edit", async () => {
    hold = "stop_recording";
    const pending = recordStore.stop();
    emit({ snapshot: { ...current, revision: 11 }, replaces_document: false });
    release(take);
    await pending;
    expect(store.project.name).toBe("Old take");
    expect(recordStore.report()).toBe("Old take");
    expect(store.selectedPatternName()).toBe("Old pattern");
  });

  it("keeps a pending poll through ordinary edits, Save As and rejected replacement events", async () => {
    await store.play();
    await vi.advanceTimersByTimeAsync(50);
    const edited = { ...current, revision: 11 };
    emit({ snapshot: edited, replaces_document: false });
    emit({ snapshot: { ...edited, file_path: "/music/saved.ocp", save_epoch: 2 }, replaces_document: false });
    emit({ snapshot: snapshot(10, "Outdated"), replaces_document: true });
    expect(store.filePath()).toBe("/music/saved.ocp");
    release({ ...playing, position_beats: 9 });
    await vi.advanceTimersByTimeAsync(0);
    expect(store.transport().position_beats).toBe(9);
    expect(store.transport().playing).toBe(true);
  });

  it("still recovers a take after a same-document pause supersedes the poll", async () => {
    await store.play();
    await vi.advanceTimersByTimeAsync(50);
    await store.pause();
    release({ ...playing, project: { ...current, ...snapshot(11, "Recovered") } });
    await vi.advanceTimersByTimeAsync(0);
    expect(store.project.name).toBe("Recovered");
    expect(store.transport().playing).toBe(false);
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

  const stamp = { revision: 10, document_start: 8, content_epoch: 4 };
  const doc = { ...snapshot(10), ...stamp, save_epoch: 2,
    authored: { project: { buses: [], tracks: [{ id: 5, name: "Keys", placements: [{ id: 7 }] }] }, playback_gap: null } };
  const next = { ...doc, revision: 11, content_epoch: 5, dsl_source: "published" };
  const token = (digit: string) => "terminal-ready-" + digit.repeat(64);
  const answers = () => calls("terminal_edit_answer").map(([, args]) => args);

  async function desktop() {
    invokeMock.mockResolvedValueOnce(doc);
    await store.initProject();
    invokeMock.mockClear();
    await mount();
    const check = listenMock.mock.calls.find(call => call[0] === "terminal_edit_check")![1];
    return (digit: string, delta: Partial<typeof stamp> = {}) =>
      check({ payload: { ...stamp, ...delta, reply: token(digit) } });
  }

  function delayAnswer() {
    let finish!: (stamp: typeof doc | null) => void;
    invokeMock.mockImplementationOnce(() => new Promise(resolve => { finish = resolve; }));
    return (value: typeof doc | null) => finish(value);
  }

  it("refuses invalid nonces, stale stamps, pending source drafts and closed windows", async () => {
    const check = await desktop();
    check("!");
    expect(answers()).toEqual([]);
    check("a", { revision: 9 });
    check("b", { document_start: 7 });
    check("c", { content_epoch: 3 });
    store.editDraft("unfinished");
    check("d");
    expect(answers()).toEqual(["a", "b", "c", "d"].map(digit => ({ reply: token(digit), accept: false })));
    expect(terminalEditing()).toBe(false);
    store.editDraft(store.dslSource());
    stop!();
    check("e");
    expect(answers()).toHaveLength(4);
  });

  it("holds a single permission through publication and preserves late source typing", async () => {
    const check = await desktop();
    const release = delayAnswer();
    check("a");
    expect(terminalAttached()).toBe(false);
    expect(terminalEditing()).toBe(true);
    check("a");
    check("b");
    expect(answers()).toEqual([{ reply: token("a"), accept: true }, { reply: token("b"), accept: false }]);
    await Promise.resolve();
    expect(terminalEditing()).toBe(true);
    store.editDraft("unfinished");
    await expect(store.applyDraft()).rejects.toThrow(/current edit/i);
    expect(await store.saveFile()).toBe(false);
    expect(calls("save_file")).toHaveLength(0);
    emit({ snapshot: next, replaces_document: false });
    expect(store.dslDraft()?.source).toBe("unfinished");
    expect(store.staleDraft()).toBe(true);
    expect(terminalEditing()).toBe(true);
    release(next);
    await vi.waitFor(() => expect(terminalEditing()).toBe(false));
    expect(calls("get_project")).toHaveLength(0);
    store.editDraft(store.dslSource());
  });

  it("reconciles a lost publication before enabling editing and ignores a delayed duplicate", async () => {
    const check = await desktop();
    const release = delayAnswer();
    check("a");
    const publish = delayAnswer();
    release(next);
    await vi.waitFor(() => expect(calls("get_project")).toHaveLength(1));
    expect(terminalEditing()).toBe(true);
    publish(next);
    await vi.waitFor(() => expect(terminalEditing()).toBe(false));
    expect(store.dslSource()).toBe(next.dsl_source);
    emit({ snapshot: next, replaces_document: false });
    expect(calls("get_undo_state")).toHaveLength(1);
  });

  it("applies a sparse notification that arrives after release without reading the project", async () => {
    const before = authored(10, "Intro", 4);
    const after = authored(11, "Theme", 5);
    invokeMock.mockResolvedValueOnce(before);
    await store.initProject();
    invokeMock.mockClear();
    await mount();
    const check = listenMock.mock.calls.find(call => call[0] === "terminal_edit_check")![1];
    const unchanged = store.authoredRows()[0].placements[1];
    vi.useFakeTimers();
    try {
      const release = delayAnswer();
      check({ payload: { ...stamp, reply: token("a") } });
      release(after);
      await vi.advanceTimersByTimeAsync(1);
      expect(terminalEditing()).toBe(true);
      expect(calls("get_project")).toHaveLength(0);

      emit({ snapshot: trackPatch(before, after), replaces_document: false });
      expect(terminalEditing()).toBe(false);
      expect(store.authoredRows()[0].placements[0].label).toBe("Theme");
      expect(store.authoredRows()[0].placements[1]).toBe(unchanged);
      await vi.advanceTimersByTimeAsync(100);
      expect(calls("get_project")).toHaveLength(0);
    } finally {
      vi.useRealTimers();
    }
  });

  it("lets the notification win over a delayed project read without replaying it", async () => {
    const check = await desktop();
    const release = delayAnswer();
    check("a");
    const read = delayAnswer();
    release(next);
    await vi.waitFor(() => expect(calls("get_project")).toHaveLength(1));
    emit({ snapshot: next, replaces_document: false });
    expect(terminalEditing()).toBe(false);
    const finish = delayAnswer();
    check("b", next);
    read({ ...next, revision: 12, content_epoch: 6, dsl_source: "unrelated" });
    await Promise.resolve();
    expect(terminalEditing()).toBe(true);
    expect(store.dslSource()).toBe(next.dsl_source);
    finish(next);
    await vi.waitFor(() => expect(terminalEditing()).toBe(false));
  });

  it("holds on a failed or stale read and only retries synchronization", async () => {
    const check = await desktop();
    const end = { ...next, revision: 12, content_epoch: 6, dsl_source: "completed" };
    invokeMock.mockResolvedValueOnce(end).mockRejectedValueOnce(new Error("offline"));
    check("a");
    await vi.waitFor(() => expect(terminalRefreshNeeded()).toBe(true));
    expect(terminalEditing()).toBe(true);
    invokeMock.mockResolvedValueOnce(next);
    retryTerminalRefresh();
    retryTerminalRefresh();
    await vi.waitFor(() => expect(terminalRefreshNeeded()).toBe(true));
    expect(store.dslSource()).toBe(doc.dsl_source);
    expect(terminalEditing()).toBe(true);
    invokeMock.mockResolvedValueOnce(end);
    retryTerminalRefresh();
    await vi.waitFor(() => expect(terminalEditing()).toBe(false));
    expect(calls("get_project")).toHaveLength(3);
    expect(answers()).toHaveLength(1);
    expect(store.dslSource()).toBe(end.dsl_source);
    expect(terminalRefreshNeeded()).toBe(false);
  });

  it("reads after a duplicate yes gets null and keeps a stale or failed read locked", async () => {
    const check = await desktop();
    invokeMock.mockResolvedValueOnce(null).mockRejectedValueOnce(new Error("offline"));
    check("a");
    await vi.waitFor(() => expect(terminalRefreshNeeded()).toBe(true));
    expect(terminalAttached()).toBe(false);
    invokeMock.mockResolvedValueOnce({ ...doc, content_epoch: 3 });
    retryTerminalRefresh();
    await vi.waitFor(() => expect(terminalRefreshNeeded()).toBe(true));
    expect(terminalEditing()).toBe(true);
    invokeMock.mockResolvedValueOnce(next);
    retryTerminalRefresh();
    await vi.waitFor(() => expect(terminalEditing()).toBe(false));
    expect(store.dslSource()).toBe(next.dsl_source);
    expect(calls("get_project")).toHaveLength(3);
    expect(answers()).toEqual([{ reply: token("a"), accept: true }]);
  });

  it("offers recovery for a stalled approval and read without releasing the writer", async () => {
    const check = await desktop();
    vi.useFakeTimers();
    try {
      const stale = delayAnswer();
      check("c");
      await vi.advanceTimersByTimeAsync(4999);
      expect(terminalRefreshNeeded()).toBe(false);
      await vi.advanceTimersByTimeAsync(1);
      expect(terminalRefreshNeeded()).toBe(true);
      expect(terminalEditing()).toBe(true);
      const fence = delayAnswer();
      retryTerminalRefresh();
      retryTerminalRefresh();
      stale(next);
      await vi.advanceTimersByTimeAsync(0);
      expect(answers()).toEqual([true, false].map(accept => ({ reply: token("c"), accept })));
      expect(calls("get_project")).toHaveLength(0);
      expect(terminalRefreshNeeded()).toBe(false);
      const read = delayAnswer();
      fence(next);
      await vi.advanceTimersByTimeAsync(5000);
      expect(terminalRefreshNeeded()).toBe(true);
      expect(terminalEditing()).toBe(true);
      invokeMock.mockResolvedValueOnce(next);
      retryTerminalRefresh();
      await vi.advanceTimersByTimeAsync(0);
      expect(terminalEditing()).toBe(false);
      read(doc);
      await vi.advanceTimersByTimeAsync(5000);
      expect(terminalRefreshNeeded()).toBe(false);
      expect(store.dslSource()).toBe(next.dsl_source);
      expect(answers()).toHaveLength(2);
    } finally {
      vi.useRealTimers();
    }
  });

  it("joins a lost reply with a refusal before reading the committed result", async () => {
    const check = await desktop();
    invokeMock.mockRejectedValueOnce(new Error("disconnected"));
    const fence = delayAnswer();
    check("c");
    await vi.waitFor(() => expect(answers()).toHaveLength(2));
    expect(answers()).toEqual([true, false].map(accept => ({ reply: token("c"), accept })));
    expect(calls("get_project")).toHaveLength(0);
    expect(terminalEditing()).toBe(true);
    expect(terminalAttached()).toBe(false);
    invokeMock.mockResolvedValueOnce(next);
    fence(next);
    await vi.waitFor(() => expect(store.error()).toMatch(/terminal reply/i));
    expect(terminalEditing()).toBe(false);
    expect(store.dslSource()).toBe(next.dsl_source);
    expect(calls("get_project")).toHaveLength(1);
  });

  it("does not report a lost reply over a newer edit after publication wins the recovery read", async () => {
    const check = await desktop();
    invokeMock.mockRejectedValueOnce(new Error("disconnected")).mockResolvedValueOnce(next);
    const read = delayAnswer();
    check("a");
    await vi.waitFor(() => expect(calls("get_project")).toHaveLength(1));
    emit({ snapshot: next, replaces_document: false });
    expect(terminalEditing()).toBe(false);
    const finish = delayAnswer();
    check("b", next);
    store.setError("New edit");
    read(next);
    expect(terminalEditing()).toBe(true);
    finish(next);
    await vi.waitFor(() => expect(terminalEditing()).toBe(false));
    expect(store.error()).toBe("New edit");
  });

  it("retries the refusal before reading if both replies failed, without resending yes", async () => {
    const check = await desktop();
    invokeMock.mockRejectedValueOnce(new Error("disconnected")).mockRejectedValueOnce(new Error("offline"));
    check("e");
    await vi.waitFor(() => expect(terminalRefreshNeeded()).toBe(true));
    expect(calls("get_project")).toHaveLength(0);
    const fence = delayAnswer();
    retryTerminalRefresh();
    retryTerminalRefresh();
    expect(terminalEditing()).toBe(true);
    expect(calls("get_project")).toHaveLength(0);
    expect(answers()).toEqual([true, false, false].map(accept => ({ reply: token("e"), accept })));
    invokeMock.mockResolvedValueOnce(doc);
    fence(null);
    await vi.waitFor(() => expect(terminalEditing()).toBe(false));
    expect(calls("get_project")).toHaveLength(1);
    expect(terminalAttached()).toBe(false);
  });

  const replacement = { ...doc, document_start: 12, revision: 12, content_epoch: 1,
    dsl_source: "opened", file_path: "/music/new.ocp" };

  it("recovers a later installation missed by the listener and preserves a late source draft", async () => {
    const check = await desktop();
    const release = delayAnswer();
    check("a");
    store.editDraft("unfinished");
    invokeMock.mockResolvedValueOnce(next);
    release(replacement);
    await vi.waitFor(() => expect(terminalRefreshNeeded()).toBe(true));
    expect(store.dslSource()).toBe(doc.dsl_source);
    invokeMock.mockResolvedValueOnce(replacement);
    retryTerminalRefresh();
    await vi.waitFor(() => expect(terminalEditing()).toBe(false));
    expect(store.filePath()).toBe(replacement.file_path);
    expect(store.dslSource()).toBe("opened");
    expect(store.dslDraft()?.source).toBe("unfinished");
    expect(store.staleDraft()).toBe(true);
    expect(terminalAttached()).toBe(false);
    store.editDraft(store.dslSource());
  });

  it("never replaces an in-progress Open with a delayed terminal read", async () => {
    const check = await desktop();
    invokeMock.mockResolvedValueOnce(null);
    const read = delayAnswer();
    check("a");
    await vi.waitFor(() => expect(calls("get_project")).toHaveLength(1));
    const opened = delayAnswer();
    const opening = store.openFile("/music/local.ocp", "score");
    await vi.waitFor(() => expect(calls("open_file")).toHaveLength(1));
    read(replacement);
    await Promise.resolve();
    expect(store.filePath()).toBe(doc.file_path);
    expect(terminalEditing()).toBe(true);
    opened({ ...replacement, document_start: 14, revision: 14, file_path: "/music/local.ocp" });
    await opening;
    expect(store.filePath()).toBe("/music/local.ocp");
    expect(terminalEditing()).toBe(false);
  });

  it("holds a writer across a full same-document remount until its reply", async () => {
    const check = await desktop();
    const release = delayAnswer();
    check("a");
    stop!();
    listenMock.mockClear();
    invokeMock.mockResolvedValueOnce(doc);
    const startup = store.initProject();
    await mount(startup);
    await startup;
    expect(terminalEditing()).toBe(true);
    expect(terminalAttached()).toBe(false);
    invokeMock.mockResolvedValueOnce(next);
    release(next);
    await vi.waitFor(() => expect(terminalEditing()).toBe(false));
    expect(store.dslSource()).toBe(next.dsl_source);
    expect(terminalAttached()).toBe(false);
  });

  it("reconciles an inverse at unchanged revision without a new undo entry", async () => {
    const check = await desktop();
    const inverse = { ...doc, content_epoch: 6 };
    invokeMock.mockResolvedValueOnce(inverse).mockResolvedValueOnce(inverse);
    check("b");
    await vi.waitFor(() => expect(store.clockTarget().content_epoch).toBe(6));
    expect(store.selectedPlacementId()).toBe(7);
    expect(terminalEditing()).toBe(false);
    expect(calls("get_undo_state")).toHaveLength(0);
  });

  it("drops an old completion without releasing a newer document with reused IDs", async () => {
    const check = await desktop();
    const old = delayAnswer();
    check("a");
    invokeMock.mockResolvedValueOnce(replacement);
    await store.initProject();
    expect(terminalEditing()).toBe(false);
    const live = delayAnswer();
    check("b", replacement);
    old(next);
    await Promise.resolve();
    expect(terminalEditing()).toBe(true);
    live(replacement);
    await vi.waitFor(() => expect(terminalEditing()).toBe(false));
    expect(store.dslSource()).toBe(replacement.dsl_source);
    expect(calls("get_project")).toHaveLength(1);
  });

  it("preserves the badge across listener remounts and never relights it for a stale vote", async () => {
    const check = await desktop();
    const attach = () => listenMock.mock.calls.find(([name]) => name === "terminal_attachment")![1];
    attach()({ payload: true });
    const release = delayAnswer();
    check("a");
    stop!();
    listenMock.mockClear();
    await mount();
    expect(terminalAttached()).toBe(true);
    attach()({ payload: false });
    invokeMock.mockResolvedValueOnce(doc);
    release(null);
    await vi.waitFor(() => expect(terminalEditing()).toBe(false));
    expect(terminalAttached()).toBe(false);
  });

  it("keeps a grant through listener replacement and permits a retry on cancellation", async () => {
    const check = await desktop();
    const release = delayAnswer();
    check("a");
    stop!();
    listenMock.mockClear();
    await mount();
    expect(terminalEditing()).toBe(true);
    release(doc);
    await vi.waitFor(() => expect(terminalEditing()).toBe(false));
    const retry = listenMock.mock.calls.find(([name]) => name === "terminal_edit_check")![1];
    invokeMock.mockResolvedValueOnce(null).mockResolvedValueOnce(doc);
    retry({ payload: { ...stamp, reply: token("b") } });
    expect(answers().at(-1)).toEqual({ reply: token("b"), accept: true });
    await vi.waitFor(() => expect(terminalEditing()).toBe(false));
    expect(calls("get_project")).toHaveLength(1);
  });
});

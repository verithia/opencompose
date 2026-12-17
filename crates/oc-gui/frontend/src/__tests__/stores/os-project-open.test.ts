import { beforeEach, afterEach, describe, expect, it, onTestFinished, vi } from "vitest";
import { createEffect, createRoot, createSignal } from "solid-js";
import { invokeMock, listenMock, makeSavedFile, makeSnapshot, TRANSPORT_STOPPED } from "../setup";
import { mountOsProjectOpen } from "../../stores/osProjectOpen";
import { store } from "../../stores/project";
import { workspaceStore } from "../../stores/workspace";
import { mountExternalProjectChanges, terminalEditing } from "../../stores/externalProjectChanges";
import { holdDocumentWrite, useDocumentDraft } from "../../stores/documentAdmission";

const stamp = { revision: 0, document_start: 7, content_epoch: 9 };
let pending: { id: number; path: string }[];
let dispose: (() => void) | undefined;
let stop: (() => void) | undefined;
let dirty = false, failOpen = false, failSave = false;
beforeEach(async () => {
  workspaceStore.reset();
  pending = []; dirty = false; failOpen = false; failSave = false;
  invokeMock.mockClear(); listenMock.mockClear();
  invokeMock.mockImplementation(async (command: string, args?: unknown) => {
    if (command === "peek_project_open_request") return pending[0] ?? null;
    if (command === "acknowledge_project_open_request") {
      if ((args as {id:number}).id === pending[0]?.id) pending.shift();
      return true;
    }
    if (command === "get_transport_state") return TRANSPORT_STOPPED();
    if (command === "save_file") { if (failSave) throw new Error("Save failed"); return makeSavedFile("/music/current.ocp"); }
    if (command === "clip_project") {
      if (failOpen) throw new Error("Open failed");
      const { path, restoreWorkspace } = args as { path: string; restoreWorkspace?: boolean };
      const workspace_scope = restoreWorkspace
        ? { path: "/music", chosen: true, detached: false, selection_epoch: 1 }
        : undefined;
      return { ...makeSnapshot({ name: "Opened" }), file_path: path, workspace_scope,
        authored: { project: { tracks: [{ id: 7, name: "Keys", placements: [{ id: 21, name: "First" }] }], buses: [] }, playback_gap: null } };
    }
    if (command === "get_project") return {
      ...makeSnapshot(), file_path: "/music/current.ocp", dirty,
      ...stamp, save_epoch: 0,
    };
    return undefined;
  });
  await store.initProject();
});
afterEach(() => { stop?.(); dispose?.(); stop = undefined; dispose = undefined; store.answerUnsavedPrompt("cancel"); });
function mount(ready: Promise<unknown> = Promise.resolve(), blocked?: () => boolean) {
  createRoot(end => { dispose = end; stop = mountOsProjectOpen(ready, blocked); });
}
function wake() {
  const callback = listenMock.mock.calls.find(call => call[0] === "project_open_requested")?.[1] as (() => void) | undefined;
  callback?.();
}
const opened = () => invokeMock.mock.calls.filter(([command]) => command === "clip_project");
const acked = () => invokeMock.mock.calls.filter(([command]) => command === "acknowledge_project_open_request");

describe("OS project delivery", () => {
  it("keeps cold requests until startup initialization completes", async () => {
    let finish!: () => void;
    pending.push({id:1,path:"/music/cold.ocp"});
    mount(new Promise<void>(resolve => { finish = resolve; }));
    await Promise.resolve(); wake(); expect(opened()).toHaveLength(0); finish();
    await vi.waitFor(() => expect(opened()).toHaveLength(1));
    expect(opened()[0][1]).toEqual({
      path: "/music/cold.ocp", create: false, expectedRevision: 0, restoreWorkspace: true,
      base: { document_start: 7, revision: 0, content_epoch: 9, save_epoch: 0 },
    });
    await vi.waitFor(() => expect(pending).toHaveLength(0));
  });
  it("handles warm notifications once and ignores current-document delivery", async () => {
    mount(); await vi.waitFor(() => expect(listenMock).toHaveBeenCalled());
    pending.push({id:1,path:"/music/warm.ocp"}); wake(); wake();
    await vi.waitFor(() => expect(acked()).toHaveLength(1));
    pending.push({id:2,path:"/music/warm.ocp"}); wake();
    await vi.waitFor(() => expect(acked()).toHaveLength(2)); expect(opened()).toHaveLength(1);
  });
  it("publishes a cold command-line file and workspace together without reading the view twice", async () => {
    const path = "/music/sub/startup.ocp";
    const observed: [string | null, string | null][] = [];
    const original = invokeMock.getMockImplementation()!;
    let finish!: () => void;
    invokeMock.mockImplementation(async (command: string, args?: unknown) => {
      if (command === "get_project") return { ...makeSnapshot(), file_path: null };
      if (command === "take_startup_project") return path;
      if (command === "workspace_current") return new Promise(resolve => {
        finish = () => resolve({ path: "/music", chosen: true, detached: false, projects: [] });
      });
      return original(command, args);
    });
    createRoot(end => {
      dispose = end;
      createEffect(() => { observed.push([store.filePath(), workspaceStore.scopePath()]); });
    });
    const startup = store.initStartupProject(workspaceStore.publishScope);
    await vi.waitFor(() => expect(finish).toBeTypeOf("function"));
    expect(await startup).toBe(true);
    await workspaceStore.init();
    expect(observed.filter(([file]) => file === path)).toEqual([[path, "/music"]]);
    expect(invokeMock.mock.calls.filter(([command]) => command === "workspace_current")).toHaveLength(1);
    finish();
  });
  it("keeps the committed warm scope when its listing fails", async () => {
    const path = "/music/sub/next.ocp";
    const observed: (string | null)[] = [];
    const original = invokeMock.getMockImplementation()!;
    let finish!: () => void;
    invokeMock.mockImplementation(async (command: string, args?: unknown) => {
      if (command === "workspace_current") return new Promise((_resolve, reject) => {
        finish = () => reject(new Error("Listing interrupted"));
      });
      return original(command, args);
    });
    createRoot(end => {
      dispose = end;
      createEffect(() => { observed.push(workspaceStore.scopePath()); });
      stop = mountOsProjectOpen(Promise.resolve());
    });
    pending.push({ id: 1, path });
    wake();
    await vi.waitFor(() => expect(finish).toBeTypeOf("function"));
    await vi.waitFor(() => expect(acked()).toHaveLength(1));
    expect(store.filePath()).toBe(path);
    expect(workspaceStore.scopePath()).toBe("/music");
    finish();
    await vi.waitFor(() => expect(workspaceStore.error()).toBe("Listing interrupted"));
    expect(workspaceStore.scopePath()).toBe("/music");
    expect(observed).toContain("/music");
    expect(observed).not.toContain("/music/sub");
  });
  it("opens a score path as authored when delivered through the OS", async () => {
    expect(store.authored()).toBeFalsy();
    pending.push({ id: 1, path: "/music/current.ocp" });
    mount();
    await vi.waitFor(() => expect(acked()).toHaveLength(1));
    expect(opened()).toHaveLength(1);
    expect(store.authored()).toBeTruthy();
  });
  it("preserves the draft after a malformed replacement and accepts the next good file", async () => {
    pending.push({ id: 1, path: "/music/first.ocp" });
    mount();
    await vi.waitFor(() => expect(acked()).toHaveLength(1));
    const identity = store.documentIdentity();
    store.editDraft("pending edits");
    const draft = store.dslDraft();
    failOpen = true;
    pending.push({ id: 2, path: "/music/invalid.ocp" });
    wake();
    await vi.waitFor(() => expect(store.unsavedPrompt()).toBeTruthy());
    store.answerUnsavedPrompt("discard");
    await vi.waitFor(() => expect(acked()).toHaveLength(2));
    expect(store.documentIdentity()).toEqual(identity);
    expect(store.filePath()).toBe("/music/first.ocp");
    expect(store.selectedPlacementId()).toBe(21);
    expect(store.dslDraft()).toBe(draft);
    expect(store.dirty()).toBe(true);
    expect(invokeMock.mock.calls.some(([cmd]) => cmd === "open_file")).toBe(false);
    failOpen = false;
    pending.push({ id: 3, path: "/music/next.ocp" });
    wake();
    await vi.waitFor(() => expect(store.unsavedPrompt()).toBeTruthy());
    store.answerUnsavedPrompt("discard");
    await vi.waitFor(() => expect(acked()).toHaveLength(3));
    expect(store.documentIdentity().generation).toBeGreaterThan(identity.generation);
    expect(store.filePath()).toBe("/music/next.ocp");
    expect(store.dslDraft()).toBeNull();
  });
  it("acknowledges Cancel without replacing the dirty document", async () => {
    dirty = true; await store.initProject(); pending.push({id:1,path:"/music/other.ocp"}); mount();
    await vi.waitFor(() => expect(store.unsavedPrompt()).toBeTruthy()); store.answerUnsavedPrompt("cancel");
    await vi.waitFor(() => expect(acked()).toHaveLength(1)); expect(opened()).toHaveLength(0);
    expect(store.filePath()).toBe("/music/current.ocp"); expect(store.dirty()).toBe(true);
  });
  it("replaces the document only after an explicit Don't Save answer", async () => {
    dirty = true; await store.initProject(); pending.push({id:1,path:"/music/other.ocp"}); mount();
    await vi.waitFor(() => expect(store.unsavedPrompt()).toBeTruthy());
    expect(opened()).toHaveLength(0);
    store.answerUnsavedPrompt("discard");
    await vi.waitFor(() => expect(opened()).toHaveLength(1));
    expect(store.filePath()).toBe("/music/other.ocp");
  });
  it("waits through a failed Save and opens only after a successful retry", async () => {
    dirty = true; failSave = true; await store.initProject(); pending.push({id:1,path:"/music/other.ocp"}); mount();
    await vi.waitFor(() => expect(store.unsavedPrompt()).toBeTruthy()); await store.saveForUnsavedPrompt();
    expect(store.error()).toContain("Save failed"); expect(opened()).toHaveLength(0); expect(acked()).toHaveLength(0);
    failSave = false; await store.saveForUnsavedPrompt(); await vi.waitFor(() => expect(opened()).toHaveLength(1));
  });
  it("preserves the current document after failed Open and consumes that request", async () => {
    failOpen = true; pending.push({id:1,path:"/music/missing.ocp"}); mount();
    await vi.waitFor(() => expect(acked()).toHaveLength(1)); expect(store.filePath()).toBe("/music/current.ocp");
    expect(store.error()).toContain("Open failed");
    expect(invokeMock.mock.calls.some(([command]) => command === "workspace_current")).toBe(false);
  });
  it("acknowledges a cancelled OS open while keeping a live field on a clean document", async () => {
    const [draft, setDraft] = createSignal<string | undefined>("room");
    createRoot(end => {
      dispose = end;
      useDocumentDraft(draft);
      stop = mountOsProjectOpen(Promise.resolve());
    });
    pending.push({ id: 1, path: "/music/later.ocp" });
    wake();
    await vi.waitFor(() => expect(store.unsavedPrompt()).toBeTruthy());
    expect(store.dirty()).toBe(false);
    store.answerUnsavedPrompt("cancel");
    await vi.waitFor(() => expect(acked()).toHaveLength(1));
    expect(opened()).toHaveLength(0);
    expect(draft()).toBe("room");

    setDraft(undefined);
    pending.push({ id: 2, path: "/music/later.ocp" });
    wake();
    await vi.waitFor(() => expect(acked()).toHaveLength(2));
    expect(opened()).toHaveLength(1);
  });

  it("leaves an OS request queued through a local decision and a project write", async () => {
    const decision = store.beginDocumentDecision()!;
    const releaseWrite = holdDocumentWrite(() => true);
    try {
      pending.push({ id: 1, path: "/music/later.ocp" });
      mount();
      await vi.waitFor(() => expect(listenMock).toHaveBeenCalled());
      expect(acked()).toHaveLength(0);
      expect(opened()).toHaveLength(0);
      decision.release();
      wake();
      expect(acked()).toHaveLength(0);
      expect(opened()).toHaveLength(0);
      releaseWrite();
      await vi.waitFor(() => expect(acked()).toHaveLength(1));
      expect(opened()).toHaveLength(1);
    } finally {
      decision.release();
      releaseWrite();
    }
  });

  it("drains an OS open only after the attached terminal writer settles", async () => {
    onTestFinished(mountExternalProjectChanges(Promise.resolve()));
    await Promise.resolve();
    const check = listenMock.mock.calls.find(([event]) => event === "terminal_edit_check")![1];
    const reply = "terminal-ready-" + "f".repeat(64);
    let complete!: () => void;
    invokeMock.mockImplementationOnce(() => new Promise(resolve => { complete = () => resolve(stamp); }));
    check({ payload: { ...stamp, reply } });
    expect(invokeMock).toHaveBeenCalledWith("terminal_edit_answer", { reply, accept: true });
    expect(terminalEditing()).toBe(true);

    pending.push({ id: 1, path: "/music/later.ocp" });
    mount();
    await vi.waitFor(() => expect(listenMock.mock.calls.some(([event]) => event === "project_open_requested")).toBe(true));
    expect(acked()).toHaveLength(0);
    expect(opened()).toHaveLength(0);
    expect(store.beginDocumentDecision()).toBeNull();
    complete();
    await vi.waitFor(() => expect(acked()).toHaveLength(1));
    expect(opened()).toHaveLength(1);
    expect(terminalEditing()).toBe(false);
  });

  it("defers while another modal owns the document", async () => {
    const [blocked, setBlocked] = createSignal(true); pending.push({id:1,path:"/music/later.ocp"});
    mount(Promise.resolve(), blocked); await Promise.resolve(); expect(opened()).toHaveLength(0);
    setBlocked(false); await vi.waitFor(() => expect(opened()).toHaveLength(1));
  });
  it("rejects malformed bridge data and disposes listeners", async () => {
    const unlisten = vi.fn(); listenMock.mockResolvedValueOnce(unlisten);
    pending.push({id:1,path:"https://example.test/not-local.ocp"}); mount();
    await vi.waitFor(() => expect(listenMock).toHaveBeenCalled()); stop?.();
    expect(unlisten).toHaveBeenCalledOnce(); expect(opened()).toHaveLength(0);
  });
});

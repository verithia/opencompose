import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { invokeMock, makeSnapshot } from "../setup";
import { HISTORY_NOTICE_MS, createUndoStore } from "../../stores/undoStore";

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason: unknown) => void;
  const promise = new Promise<T>((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
}
const state = () => ({ can_undo: true, can_redo: false });
const entries = (track: string) => [{
  index: 1,
  changes: { changes: [{ kind: "track_changed" as const, track }], more: 0 },
  cause: "edit" as const,
  author: { kind: "person" as const },
  scopes: [],
  timestamp: 0,
  applied: true,
}];
const history = (track: string) => ({ entries: entries(track), total: 1, applied: 1, journaled: true });
const calls = (command: string) => invokeMock.mock.calls.filter(([name]) => name === command);

/** A store with the History view open, its first read already answered. */
async function watched(...args: Parameters<typeof createUndoStore>) {
  const store = createUndoStore(...args);
  store.watchHistory();
  await vi.waitFor(() => expect(calls("history_page").length).toBeGreaterThan(0));
  await Promise.resolve();
  invokeMock.mockClear();
  return store;
}

beforeEach(() => { invokeMock.mockReset(); });
afterEach(() => { vi.useRealTimers(); });

describe("undo reply ownership", () => {
  it("reads no history page while no History view is open", async () => {
    invokeMock.mockImplementation(command => Promise.resolve(command === "get_undo_state" ? state() : history("A")));
    const store = createUndoStore(vi.fn(), vi.fn());
    await store.refreshUndoState();
    expect(store.undoState().canUndo).toBe(true);
    expect(calls("history_page")).toHaveLength(0);
    const close = store.watchHistory();
    await vi.waitFor(() => expect(store.historyView().entries).toEqual(entries("A")));
    close();
    invokeMock.mockClear();
    await store.refreshUndoState();
    expect(calls("history_page")).toHaveLength(0);
  });

  it("rejects a prior document's state without starting its history read", async () => {
    let context = "A:1";
    invokeMock.mockImplementation(() => Promise.resolve(history("first")));
    const store = await watched(vi.fn(), vi.fn(), () => context);
    const old = deferred<ReturnType<typeof state>>();
    invokeMock.mockImplementation(command => command === "get_undo_state"
      ? old.promise : Promise.resolve(history("unexpected")));
    const request = store.refreshUndoState();
    context = "B:2";
    old.resolve(state());
    await request;
    expect(store.undoState().canUndo).toBe(false);
    expect(calls("history_page")).toHaveLength(0);
  });

  it("rejects a late history reply after the document or revision changes", async () => {
    let context = "A:1";
    invokeMock.mockImplementation(() => Promise.resolve(history("first")));
    const store = await watched(vi.fn(), vi.fn(), () => context);
    const old = deferred<ReturnType<typeof history>>();
    invokeMock.mockImplementation(command => command === "get_undo_state"
      ? Promise.resolve(state()) : old.promise);
    const pending = store.refreshUndoState();
    await vi.waitFor(() => expect(calls("history_page")).toHaveLength(1));
    context = "B:2";
    invokeMock.mockImplementation(command => Promise.resolve(command === "get_undo_state" ? state() : history("B edit")));
    await store.refreshUndoState();
    old.resolve(history("A edit"));
    await pending;
    expect(store.undoState().canUndo).toBe(true);
    expect(store.historyView().entries).toEqual(entries("B edit"));
  });

  it("keeps the newest refresh when replies arrive in reverse order in one context", async () => {
    invokeMock.mockImplementation(() => Promise.resolve(history("first")));
    const store = await watched(vi.fn(), vi.fn());
    const first = deferred<ReturnType<typeof state>>();
    const second = deferred<ReturnType<typeof state>>();
    invokeMock.mockResolvedValue(history("New"));
    invokeMock.mockImplementationOnce(() => first.promise).mockImplementationOnce(() => second.promise);
    const old = store.refreshUndoState();
    const latest = store.refreshUndoState();
    second.resolve(state());
    await latest;
    first.resolve(state());
    await old;
    expect(store.undoState().canUndo).toBe(true);
    expect(store.historyView().entries).toEqual(entries("New"));
    expect(calls("history_page")).toHaveLength(1);
  });

  it("never reuses a stale page when the replacement read fails", async () => {
    let revision = 12;
    invokeMock.mockResolvedValue(history("A"));
    const store = await watched(vi.fn(), vi.fn(), () => revision, () => revision);
    expect(store.historyView().entries).toEqual(entries("A"));
    revision++;
    invokeMock.mockRejectedValue(new Error("Unreadable history"));
    await store.refreshHistory();
    expect(store.historyView().entries).toEqual([]);
    await store.restoreUndoLevel(0);
    expect(calls("history_jump")).toHaveLength(0);
  });

  it("discards an older page from a pruned history instead of combining levels", async () => {
    const newest = { ...history("old"), total: 3, applied: 3, entries: [{ ...entries("old")[0], index: 3 }] };
    invokeMock.mockResolvedValueOnce(newest);
    const store = await watched(vi.fn(), vi.fn(), () => 6, () => 6);
    invokeMock.mockResolvedValueOnce(history("middle")).mockResolvedValueOnce(state())
      .mockResolvedValueOnce(history("fresh"));
    await store.loadOlderHistory();
    expect(calls("history_page")).toHaveLength(2);
    expect(store.historyView().entries).toEqual(entries("fresh"));
  });

  it("keeps the latest direct history request", async () => {
    invokeMock.mockImplementation(() => Promise.resolve(history("first")));
    const store = await watched(vi.fn(), vi.fn());
    const old = deferred<ReturnType<typeof history>>();
    invokeMock.mockImplementationOnce(() => old.promise).mockResolvedValue(history("New"));
    const pending = store.refreshHistory();
    await store.refreshHistory();
    old.resolve(history("Old"));
    await pending;
    expect(store.historyView().entries).toEqual(entries("New"));
  });

  it("clears old labels immediately and invalidates in-flight reads on document reset", async () => {
    invokeMock.mockImplementation(command => Promise.resolve(command === "get_undo_state" ? state() : history("Old")));
    const store = await watched(vi.fn(), vi.fn());
    await store.refreshUndoState();
    const pendingHistory = deferred<ReturnType<typeof history>>();
    invokeMock.mockReturnValueOnce(pendingHistory.promise);
    const pending = store.refreshHistory();
    invokeMock.mockImplementation(command => Promise.resolve(command === "get_undo_state" ? {
      can_undo: false, can_redo: false,
    } : { entries: [], total: 0, applied: 0, journaled: true }));
    store.clearUndoHistory();
    expect(store.undoState().canUndo).toBe(false);
    expect(store.historyView().entries).toEqual([]);
    pendingHistory.resolve(history("Old"));
    await pending;
    await vi.waitFor(() => expect(store.undoState().canUndo).toBe(false));
    expect(store.historyView().entries).toEqual([]);
  });

  it.each(["undo", "redo", "restoreUndoLevel"] as const)("ignores an obsolete %s error from another document", async action => {
    let context = 1;
    const pending = deferred<unknown>();
    invokeMock.mockReturnValue(pending.promise);
    const error = vi.fn();
    const apply = vi.fn();
    const store = createUndoStore(apply, error, () => context);
    if (action === "restoreUndoLevel") {
      invokeMock.mockResolvedValueOnce(history("A"));
      await store.refreshHistory();
    }
    const request = action === "restoreUndoLevel" ? store.restoreUndoLevel(0) : store[action]();
    const outcome = request.then(() => "ignored", failure => String(failure));
    context = 2;
    pending.reject(new Error("Old document failed"));
    expect(await outcome).toBe("ignored");
    expect(error).not.toHaveBeenCalled();
    expect(apply).not.toHaveBeenCalled();
  });

  it.each(["A:2", "B:1"])("cancels queued steps when the context changes to %s", async next => {
    let context = "A:1";
    const reply = deferred<unknown>();
    const apply = vi.fn();
    const store = createUndoStore(apply, vi.fn(), () => context);
    invokeMock.mockResolvedValueOnce(history("A")).mockReturnValueOnce(reply.promise)
      .mockResolvedValue({ status: "refused", reason: "nothing_to_undo" });
    await store.refreshHistory();
    const first = store.undo();
    const queued = store.restoreUndoLevel(1);
    context = next;
    // The new owner need not wait for a reply that can no longer apply.
    await store.undo();
    expect(calls("history_undo")).toHaveLength(2);
    reply.resolve({ status: "applied", snapshot: makeSnapshot() });
    await Promise.all([first, queued]);
    expect(calls("history_jump")).toHaveLength(0);
    expect(apply).not.toHaveBeenCalled();
  });

  it("stops a queued step when another edit follows an accepted result", async () => {
    let revision = 1;
    invokeMock.mockImplementation(async command => command === "get_undo_state"
      ? state() : { status: "applied", snapshot: { ...makeSnapshot(), revision: 2 } });
    const store = createUndoStore(snapshot => {
      revision = snapshot.revision;
      queueMicrotask(() => { revision = 3; });
    }, vi.fn(), () => revision, () => revision);
    await Promise.all([store.undo(), store.undo()]);
    expect(calls("history_undo")).toHaveLength(1);
    expect(revision).toBe(3);
  });

  it("stops queued mutations after a rejected snapshot, refusal or IPC error", async () => {
    for (const answer of ["rejected", "agent", "error"]) {
      invokeMock.mockReset();
      const apply = vi.fn(() => false);
      const error = vi.fn();
      const store = createUndoStore(apply, error);
      if (answer === "error") invokeMock.mockRejectedValue(new Error("stale"));
      else invokeMock.mockResolvedValue(answer === "agent"
        ? { status: "refused", reason: "agent_editing" }
        : { status: "applied", snapshot: makeSnapshot() });
      await Promise.all([store.undo(), store.redo()]);
      expect(calls("history_redo")).toHaveLength(0);
      expect(calls("get_undo_state")).toHaveLength(0);
      expect(error).toHaveBeenCalledTimes(answer === "error" ? 1 : 0);
    }
  });

  it("does not wait for obsolete status reads before dispatching a later step", async () => {
    const previous = deferred<unknown>();
    invokeMock.mockImplementation(async command => {
      if (command === "get_undo_state") return calls("get_undo_state").length === 1 ? previous.promise : state();
      return { status: "applied", snapshot: makeSnapshot() };
    });
    const store = createUndoStore(vi.fn(), vi.fn());
    const first = store.undo();
    await store.redo();
    previous.resolve({ can_undo: false, can_redo: true });
    await first;
    expect(store.undoState()).toEqual({ canUndo: true, canRedo: false });
  });

  it("does not dispatch while the project is being replaced", async () => {
    const store = createUndoStore(vi.fn(), vi.fn(), () => "loading", () => null);
    await store.undo();
    expect(calls("history_undo")).toHaveLength(0);
  });

  it("does not apply a completed undo snapshot after a document replacement", async () => {
    let context = 1;
    const pending = deferred<unknown>();
    invokeMock.mockReturnValue(pending.promise);
    const apply = vi.fn();
    const store = createUndoStore(apply, vi.fn(), () => context);
    const request = store.undo();
    context = 2;
    pending.resolve({ status: "applied", snapshot: makeSnapshot() });
    await request;
    expect(apply).not.toHaveBeenCalled();
    expect(calls("get_undo_state")).toHaveLength(0);
  });
});

describe("the footer's history line", () => {
  const brief = {
    changes: { changes: [{ kind: "tempo" as const, from: 120, to: 132 }], more: 0 },
    cause: "edit" as const,
    author: { kind: "agent" as const, session: "s1" },
  };

  it("names what an undo and a redo did, then clears", async () => {
    vi.useFakeTimers();
    invokeMock.mockImplementation(command => Promise.resolve(
      command === "history_undo" || command === "history_redo"
        ? { status: "applied", snapshot: makeSnapshot(), brief }
        : state(),
    ));
    const apply = vi.fn();
    const store = createUndoStore(apply, vi.fn());
    await store.undo();
    expect(apply).toHaveBeenCalledTimes(1);
    expect(store.historyNotice()).toEqual({ kind: "undid", brief });
    await store.redo();
    expect(store.historyNotice()).toEqual({ kind: "redid", brief });
    vi.advanceTimersByTime(HISTORY_NOTICE_MS);
    expect(store.historyNotice()).toBeNull();
  });

  it("says the agent is editing when the backend refuses, and changes nothing", async () => {
    invokeMock.mockResolvedValue({ status: "refused", reason: "agent_editing" });
    const apply = vi.fn();
    const error = vi.fn();
    const store = createUndoStore(apply, error);
    await store.undo();
    expect(store.historyNotice()).toEqual({ kind: "agent_editing" });
    expect(apply).not.toHaveBeenCalled();
    expect(error).not.toHaveBeenCalled();
  });

  it("stays quiet when there is nothing to undo", async () => {
    invokeMock.mockResolvedValue({ status: "refused", reason: "nothing_to_undo" });
    const error = vi.fn();
    const store = createUndoStore(vi.fn(), error);
    await store.undo();
    expect(store.historyNotice()).toBeNull();
    expect(error).not.toHaveBeenCalled();
  });
});

describe("history updates after an edit", () => {
  const level = (index: number, id: number, applied = true) => ({
    ...entries(`T${index}`)[0], index, id, applied,
  });
  const view = (total: number, applied: number, ids: number[]) => ({
    entries: ids.map((id, at) => level(total - at, id, total - at <= applied)),
    total, applied, journaled: true,
  });

  /** A store at revision `revision()` of document "A" with levels 1–3 loaded. */
  async function loadedStore(revision: () => number) {
    invokeMock.mockImplementation(async command => command === "get_undo_state" ? state() : view(3, 3, [30, 20, 10]));
    const store = createUndoStore(vi.fn(), vi.fn(), () => `A:${revision()}`, revision, undefined, undefined, () => "A");
    store.watchHistory();
    await vi.waitFor(() => expect(store.historyView().total).toBe(3));
    invokeMock.mockClear();
    return store;
  }

  it("asks only for the levels it does not hold and keeps the held entries", async () => {
    let revision = 1;
    const store = await loadedStore(() => revision);
    const held = store.historyView().entries;
    revision = 2;
    invokeMock.mockImplementation(async command => command === "get_undo_state" ? state()
      : { entries: [level(4, 40)], total: 4, applied: 4, journaled: true, kept: 3 });
    await store.refreshUndoState();
    expect(calls("history_page")).toHaveLength(0);
    expect(calls("history_since")).toEqual([["history_since", { expectedRevision: 2, from: 1, known: [10, 20, 30] }]]);
    expect(store.historyView().entries.map(entry => entry.index)).toEqual([4, 3, 2, 1]);
    held.forEach((entry, at) => expect(store.historyView().entries[at + 1]).toBe(entry));
  });

  it("moves the cursor of held entries after an undo without reading them again", async () => {
    let revision = 1;
    const store = await loadedStore(() => revision);
    revision = 2;
    invokeMock.mockImplementation(async command => command === "get_undo_state" ? state()
      : { entries: [], total: 3, applied: 1, journaled: true, kept: 3 });
    await store.refreshUndoState();
    expect(store.historyView().entries.map(entry => [entry.index, entry.applied]))
      .toEqual([[3, false], [2, false], [1, true]]);
    expect(store.historyView().applied).toBe(1);
  });

  it("drops held levels the backend no longer keeps, and all of them on a full page", async () => {
    let revision = 1;
    const store = await loadedStore(() => revision);
    revision = 2;
    invokeMock.mockImplementation(async command => command === "get_undo_state" ? state()
      : { entries: [level(3, 31), level(2, 21)], total: 3, applied: 3, journaled: true, kept: 1 });
    await store.refreshUndoState();
    expect(store.historyView().entries.map(entry => entry.id)).toEqual([31, 21, 10]);
    revision = 3;
    invokeMock.mockImplementation(async command => command === "get_undo_state" ? state()
      : { entries: [level(70, 700)], total: 70, applied: 70, journaled: true, kept: 0 });
    await store.refreshUndoState();
    expect(store.historyView().entries.map(entry => entry.id)).toEqual([700]);
  });

  it("ignores an update that arrives after a newer revision", async () => {
    let revision = 1;
    const store = await loadedStore(() => revision);
    revision = 2;
    const late = deferred<unknown>();
    invokeMock.mockImplementation(command => command === "get_undo_state" ? Promise.resolve(state()) : late.promise);
    const pending = store.refreshUndoState();
    await vi.waitFor(() => expect(calls("history_since")).toHaveLength(1));
    revision = 3;
    late.resolve({ entries: [level(4, 40)], total: 4, applied: 4, journaled: true, kept: 3 });
    await pending;
    expect(store.historyView()).toEqual({ entries: [], total: 0, applied: 0, journaled: false });
    // The next read still starts from the levels last accepted.
    invokeMock.mockClear();
    invokeMock.mockImplementation(async command => command === "get_undo_state" ? state()
      : { entries: [level(4, 41)], total: 4, applied: 4, journaled: true, kept: 3 });
    await store.refreshUndoState();
    expect(calls("history_since")[0][1]).toEqual({ expectedRevision: 3, from: 1, known: [10, 20, 30] });
    expect(store.historyView().entries.map(entry => entry.id)).toEqual([41, 30, 20, 10]);
  });

  it("reads a full page for another document", async () => {
    let revision = 1;
    let document = "A";
    invokeMock.mockImplementation(async command => command === "get_undo_state" ? state() : view(3, 3, [30, 20, 10]));
    const store = createUndoStore(vi.fn(), vi.fn(), () => `${document}:${revision}`, () => revision,
      undefined, undefined, () => document);
    store.watchHistory();
    await vi.waitFor(() => expect(store.historyView().total).toBe(3));
    invokeMock.mockClear();
    document = "B";
    await store.refreshUndoState();
    expect(calls("history_since")).toHaveLength(0);
    expect(calls("history_page")).toHaveLength(1);
  });
});

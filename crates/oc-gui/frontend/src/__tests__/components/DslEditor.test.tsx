/**
 * DslEditor interaction tests.
 * Tests tab insertion, Ctrl+Enter apply, sync from store.
 */
import { describe, it, expect, beforeEach, vi } from "vitest";
import { render, fireEvent } from "@solidjs/testing-library";
import { askDialogMock, invokeMock, makeSnapshot, makeSavedFile, expectInvoked } from "../setup";
import { i18n } from "../../stores/i18n";
import { store } from "../../stores/project";
import { DslEditor } from "../../components/DslEditor";
import { rememberRetainedSlots } from "../../utils/retainedSlots";

beforeEach(async () => {
  invokeMock.mockClear();
  invokeMock.mockImplementation(async (cmd: string) => {
    if (cmd === "scan_plugins") return [];
    if (cmd === "get_transport_state") return { playing: false, position_beats: 0, position_seconds: 0, duration_seconds: 0 };
    if (cmd === "get_undo_state") return { can_undo: false, can_redo: false,    };
    return makeSnapshot();
  });
  await store.initProject();
});

describe("DslEditor", () => {
  it("bounds large highlights, follows scroll and keeps the full editable text", () => {
    const { container } = render(() => <DslEditor />);
    const input = container.querySelector("textarea")!;
    const pre = container.querySelector("pre")!;
    const source = "@track first\n" + "    @0 C4 q\n".repeat(14000) + "@track last";
    fireEvent.input(input, { target: { value: source } });
    expect(pre.textContent).toContain("first");
    expect(pre.childElementCount).toBeLessThan(100);
    input.scrollTop = 14001 * 20;
    fireEvent.scroll(input);
    expect(pre.textContent).toContain("last");
    expect(input.value).toBe(source);
    fireEvent.input(input, { target: { value: "@track short" } });
    expect(pre.textContent).toBe("@track short\n");
    expect(pre.style.transform).toBe("");
  });

  it("renders textarea and highlight pre", () => {
    const { container } = render(() => <DslEditor />);
    expect(container.querySelector(".dsl-editor-panel")).toBeTruthy();
    expect(container.querySelector("textarea")).toBeTruthy();
    expect(container.querySelector("pre")).toBeTruthy();
  });

  it("textarea contains the DSL source from store", () => {
    const { container } = render(() => <DslEditor />);
    const textarea = container.querySelector("textarea") as HTMLTextAreaElement;
    expect(textarea.value).toContain("@project");
  });

  it("handles text input", () => {
    const { container } = render(() => <DslEditor />);
    const textarea = container.querySelector("textarea") as HTMLTextAreaElement;
    // Simulate typing
    fireEvent.input(textarea, { target: { value: "new text content" } });
    expect(textarea.value).toBe("new text content");
  });

  it("distinguishes clip and preset declarations from references and quoted names", () => {
    const { container } = render(() => <DslEditor />);
    const input = container.querySelector("textarea")!;
    const source = '@preset pad | source: builtin, plugin: "@clip"\n@clip intro\n  - pad | preset: pad // @preset';
    fireEvent.input(input, { target: { value: source } });
    const pre = container.querySelector("pre")!;
    const tokens = (selector: string) => Array.from(pre.querySelectorAll(selector), el => el.textContent);
    expect(tokens(".syn-keyword")).toEqual(["@preset", "@clip"]);
    expect(tokens(".syn-property")).toEqual(["source:", "plugin:", "preset:"]);
    expect(pre.textContent).toBe(input.value + "\n");
  });

  it("highlights file clip declarations and leaves agent shorthand unclassified", () => {
    const { container } = render(() => <DslEditor />);
    const input = container.querySelector("textarea")!;
    const source = [
      "@clip part | step: follow",
      "  - lead | preset: p",
      "    @0 C4 q",
      "@track row",
      "  clip: part [1:1 - 2:1]",
      "  @clip shorthand [2:1 - 3:1]",
    ].join("\n");
    fireEvent.input(input, { target: { value: source } });
    const pre = container.querySelector("pre")!;
    const tokens = (selector: string) => Array.from(pre.querySelectorAll(selector), el => el.textContent);
    expect(tokens(".syn-keyword")).toEqual(["@clip", "@track"]);
    expect(tokens(".syn-property")).toEqual(["preset:", "clip:"]);
    expect(pre.textContent).toBe(source + "\n");
  });

  it("retains highlighted lines around an edit and isolates incomplete quotes", () => {
    const { container } = render(() => <DslEditor />);
    const textarea = container.querySelector("textarea")!;
    const pre = container.querySelector("pre")!;
    fireEvent.input(textarea, { target: { value: '@project "乐谱"\n// comment\n@track "Keys"\n|' } });
    const header = pre.querySelector(".syn-keyword");
    const track = pre.querySelectorAll(".syn-keyword")[1];
    const bar = pre.querySelector(".syn-barline");
    expect(track.textContent).toBe("@track");
    expect(bar?.textContent).toBe("|");

    fireEvent.input(textarea, { target: { value: '@project "乐谱"\nlabel: "<unfinished\n\n@track "Keys"\n|' } });
    expect(pre.querySelector(".syn-keyword")).toBe(header);
    expect(pre.querySelectorAll(".syn-keyword")[1]).toBe(track);
    expect(pre.querySelector(".syn-barline")).toBe(bar);
    expect(pre.querySelectorAll(".syn-string")).toHaveLength(2);
    expect(pre.textContent).toBe(textarea.value + "\n");

    fireEvent.input(textarea, { target: { value: '@track "Keys"\n|' } });
    expect(pre.querySelector(".syn-keyword")).toBe(track);
    expect(pre.querySelector(".syn-barline")).toBe(bar);
    expect(pre.textContent).toBe(textarea.value + "\n");
  });

  it("Tab key inserts two spaces", () => {
    const { container } = render(() => <DslEditor />);
    const textarea = container.querySelector("textarea") as HTMLTextAreaElement;
    // Set initial value and cursor position
    textarea.value = "line1\nline2";
    textarea.selectionStart = 6;
    textarea.selectionEnd = 6;

    expect(fireEvent.keyDown(textarea, { key: "Tab", shiftKey: true })).toBe(true);
    expect(textarea.value).toBe("line1\nline2");
    expect(fireEvent.keyDown(textarea, { key: "Tab", isComposing: true })).toBe(true);
    expect(textarea.value).toBe("line1\nline2");
    expect(fireEvent.keyDown(textarea, { key: "Tab" })).toBe(false);
    expect(textarea.value).toBe("line1\n  line2");
  });

  it("Ctrl+Enter triggers updateDsl", async () => {
    const { container } = render(() => <DslEditor />);
    const textarea = container.querySelector("textarea") as HTMLTextAreaElement;

    fireEvent.input(textarea, { target: { value: '@project "Modified"\n  tempo: 140\n  time_signature: 4/4\n' } });
    expect(fireEvent.keyDown(textarea, { key: "Enter", ctrlKey: true, isComposing: true })).toBe(true);
    expect(invokeMock.mock.calls.some(([command]) => command === "update_dsl")).toBe(false);

    invokeMock.mockResolvedValueOnce(makeSnapshot({ name: "Modified" }));
    fireEvent.keyDown(textarea, { key: "Enter", ctrlKey: true });

    await vi.waitFor(() => {
      expectInvoked("update_dsl");
    });
  });

  it("Cmd+Enter triggers updateDsl (macOS)", async () => {
    const { container } = render(() => <DslEditor />);
    const textarea = container.querySelector("textarea") as HTMLTextAreaElement;

    fireEvent.input(textarea, { target: { value: '@project "MacTest"\n  tempo: 120\n  time_signature: 4/4\n' } });

    invokeMock.mockResolvedValueOnce(makeSnapshot({ name: "MacTest" }));
    fireEvent.keyDown(textarea, { key: "Enter", metaKey: true });

    await vi.waitFor(() => {
      expectInvoked("update_dsl");
    });
  });

  it("shows parse error when updateDsl fails", async () => {
    const { container } = render(() => <DslEditor />);
    const textarea = container.querySelector("textarea") as HTMLTextAreaElement;

    fireEvent.input(textarea, { target: { value: "invalid dsl content {{{}}" } });
    invokeMock.mockRejectedValueOnce(new Error("Parse error at line 1"));
    fireEvent.keyDown(textarea, { key: "Enter", ctrlKey: true });

    // Wait for the error to appear
    await vi.waitFor(() => {
      const alert = container.querySelector<HTMLElement>('[role="alert"]')!;
      expect(alert.textContent).toContain("Parse error at line 1");
      expect(alert.tabIndex).toBe(0);
      expect(alert.closest(".dsl-editor-toolbar")).toBeNull();
    });
  });

  it("shows placeholder when empty", () => {
    const { container } = render(() => <DslEditor />);
    const textarea = container.querySelector("textarea") as HTMLTextAreaElement;
    expect(textarea.getAttribute("placeholder")).toContain("@project");
  });

  it("renders the syntax highlight layer", () => {
    const { container } = render(() => <DslEditor />);
    const pre = container.querySelector(".dsl-highlight-layer");
    expect(pre).toBeTruthy();
    // Pre should have highlighted HTML content
    expect(pre!.innerHTML.length).toBeGreaterThan(0);
  });
});

function clipSnapshot(revision: number) {
  return {
    ...makeSnapshot(), revision,
    authored: {
      project: { tracks: [{ id: 7, name: "Keys", placements: [{ id: 21, name: "First" }] }], buses: [] },
      playback_gap: null,
    },
  };
}

it("keeps a conflicting clip draft across a move, undo and panel switch", async () => {
  const revision = store.projectRevision + 1;
  const snapshot = clipSnapshot(revision);
  store.applyPreviewSnapshot(snapshot);
  const view = render(() => <DslEditor />);
  const draft = snapshot.dsl_source + "\n// keep this";
  fireEvent.input(view.container.querySelector("textarea")!, { target: { value: draft } });
  store.applyPreviewSnapshot({ ...snapshot, revision: revision + 1, dsl_source: "changed" });
  store.applyPreviewSnapshot({ ...snapshot, revision: revision + 2 });
  view.unmount();
  const restored = render(() => <DslEditor />);
  const input = restored.container.querySelector("textarea")!;
  expect(input.value).toBe(draft);
  expect(restored.container.querySelector(".dsl-apply")).toBeDisabled();
  fireEvent.keyDown(input, { key: "Enter", ctrlKey: true });
  expect(await store.saveFile()).toBe(false);
  expect(invokeMock.mock.calls.map(([command]) => command)).not.toContain("update_clip_source");
  expect(invokeMock.mock.calls.map(([command]) => command)).not.toContain("save_file");
  fireEvent.click(restored.container.querySelector('[role="status"] button')!);
  expect(input.value).toBe(snapshot.dsl_source);
});

it("moves only the selected placement and guards the captured revision", async () => {
  const revision = store.projectRevision + 1;
  store.applyPreviewSnapshot(clipSnapshot(revision));
  const view = render(() => <DslEditor />);
  fireEvent.input(view.container.querySelector(".dsl-clip-tools input")!, { target: { value: "3:1" } });
  fireEvent.submit(view.container.querySelector("form")!);
  await vi.waitFor(() => expect(invokeMock).toHaveBeenCalledWith("clip_operation", {
    request: { action: "move", placement_id: 21, track_id: 7, start: "3:1", expected_revision: revision },
  }));
});

function twoUses(revision: number) {
  const snapshot = clipSnapshot(revision);
  snapshot.authored.project.tracks[0].placements.push({ id: 33, name: "Second" });
  return snapshot;
}

function prepareSecondMove() {
  const revision = store.projectRevision + 1;
  store.applyPreviewSnapshot(twoUses(revision));
  const view = render(() => <DslEditor />);
  const form = view.container.querySelector("form")!;
  const select = form.querySelector("select")!;
  const position = form.querySelector("input")!;
  const move = form.querySelector("button")!;
  fireEvent.change(select, { target: { value: "33" } });
  fireEvent.input(position, { target: { value: "4:1" } });
  expect(move).toBeEnabled();
  return { view, form, select, position, move, revision };
}

const moves = () => invokeMock.mock.calls.filter(([command]) => command === "clip_operation");

it("protects a clean project's placement Start across Cancel and admits the field's own move", async () => {
  const { form, position, revision } = prepareSecondMove();
  expect(store.dirty()).toBe(false);
  expect(store.acceptsTerminalEdit(revision)).toBe(false);
  const opening = store.confirmDiscardChanges();
  expect(store.unsavedPrompt()).toBeTypeOf("function");
  store.answerUnsavedPrompt("cancel");
  expect(await opening).toBe(false);
  expect(position).toHaveValue("4:1");

  expect(await store.movePlacement(21, 7, "2:1", revision)).toBe(false);
  expect(moves()).toEqual([]);
  fireEvent.keyDown(position, { key: "Escape" });
  expect(position).toHaveValue("");
  expect(store.hasPendingInput()).toBe(false);
  expect(store.acceptsTerminalEdit(revision)).toBe(true);
  expect(await store.confirmDiscardChanges()).toBe(true);

  fireEvent.input(position, { target: { value: "5:1" } });
  invokeMock.mockResolvedValueOnce(twoUses(revision + 1));
  fireEvent.submit(form);
  await vi.waitFor(() => expect(position).toHaveValue(""));
  expect(moves()).toEqual([[
    "clip_operation", { request: { action: "move", placement_id: 33, track_id: 7, start: "5:1", expected_revision: revision } },
  ]]);
});

it("keeps a placement Start when raw source Apply would replace its form", async () => {
  const { view, position } = prepareSecondMove();
  const source = view.container.querySelector("textarea")!;
  fireEvent.input(source, { target: { value: store.dslSource() + "\n// separately edited" } });
  await expect(store.applyDraft()).rejects.toThrow(i18n.t("project.finishDraft"));
  expect(position).toHaveValue("4:1");
  expect(invokeMock.mock.calls.some(([command]) => command === "update_clip_source")).toBe(false);
  fireEvent.click(view.getByRole("button", { name: i18n.t("dialog.cancel") }));
  expect(position).toHaveValue("");
  expect(source).toHaveFocus();
  expect(store.hasPendingInput()).toBe(false);
});

it("keeps the same placement and keyboard focus across consecutive moves", async () => {
  const { form, select, position, move, revision } = prepareSecondMove();
  invokeMock.mockResolvedValueOnce({ ...twoUses(revision + 1), dsl_source: "moved" });
  move.focus();
  fireEvent.click(move);
  await vi.waitFor(() => expect(position).toBeEnabled());
  expect(position).toHaveValue("");
  expect(move).toBeDisabled();
  expect(select).toHaveValue("33");
  expect(position).toHaveFocus();
  expect(moves()).toHaveLength(1);

  fireEvent.input(position, { target: { value: "5:1" } });
  invokeMock.mockResolvedValueOnce(twoUses(revision + 2));
  fireEvent.submit(form);
  await vi.waitFor(() => expect(position).toBeEnabled());
  expect(position).toHaveFocus();
  expect(position).toHaveValue("");
  expect(select).toHaveValue("33");
  expect(moves()).toEqual([
    ["clip_operation", { request: { action: "move", placement_id: 33, track_id: 7, start: "4:1", expected_revision: revision } }],
    ["clip_operation", { request: { action: "move", placement_id: 33, track_id: 7, start: "5:1", expected_revision: revision + 1 } }],
  ]);
});

it("updates retained placement slots without replacing unaffected options", () => {
  const revision = store.projectRevision + 1;
  const initial = twoUses(revision);
  const first = initial.authored.project.tracks[0];
  const second = { id: 8, name: "Other", placements: [{ id: 45, name: "Third" }] };
  initial.authored.project.tracks.push(second);
  store.applyPreviewSnapshot(initial);
  const view = render(() => <DslEditor />);
  const kept = view.container.querySelector('option[value="45"]')!;
  const retained = view.container.querySelector('option[value="21"]')!;
  expect(kept.textContent).toBe("Other / Third");
  const nextTracks = [{ ...first, placements: [first.placements[0], { id: 33, name: "Renamed" }] }, second];
  rememberRetainedSlots(initial.authored.project.tracks, nextTracks, [0]);
  store.applyPreviewSnapshot({
    ...initial, revision: revision + 1,
    authored: { ...initial.authored, project: { ...initial.authored.project, tracks: nextTracks } },
  });

  expect(view.container.querySelector('option[value="45"]')).toBe(kept);
  expect(view.container.querySelector('option[value="21"]')).toBe(retained);
  expect(view.container.querySelector('option[value="33"]')?.textContent).toContain("Renamed");
});

it("requires a new choice when a source edit deletes the selected placement", async () => {
  const revision = store.projectRevision + 1;
  const initial = twoUses(revision);
  initial.authored.project.tracks[0].placements.push({ id: 45, name: "Third" });
  store.applyPreviewSnapshot(initial);
  const view = render(() => <DslEditor />);
  const form = view.container.querySelector("form")!;
  const select = form.querySelector("select")!;
  const position = form.querySelector("input")!;
  const source = view.container.querySelector("textarea")!;
  fireEvent.change(select, { target: { value: "33" } });
  fireEvent.input(position, { target: { value: "4:1" } });

  const edited = twoUses(revision + 1);
  edited.authored.project.tracks[0].placements[1] = { id: 45, name: "Third" };
  edited.dsl_source = "First and Third";
  fireEvent.input(source, { target: { value: edited.dsl_source } });
  fireEvent.click(view.getByRole("button", { name: i18n.t("dialog.cancel") }));
  invokeMock.mockResolvedValueOnce(edited);
  fireEvent.click(view.container.querySelector(".dsl-apply")!);
  await vi.waitFor(() => expect(select).toBeEnabled());
  expect(invokeMock).toHaveBeenCalledWith("update_clip_source", { source: edited.dsl_source, expectedRevision: revision });
  expect(select).toHaveValue("");
  expect(position).toHaveValue("");
  expect(position).toBeDisabled();
  fireEvent.submit(form);
  expect(moves()).toHaveLength(0);

  fireEvent.change(select, { target: { value: "45" } });
  fireEvent.input(position, { target: { value: "5:1" } });
  invokeMock.mockResolvedValueOnce({ ...edited, revision: revision + 2 });
  fireEvent.submit(form);
  await vi.waitFor(() => expect(position).toBeEnabled());
  expect(moves()).toEqual([["clip_operation", {
    request: { action: "move", placement_id: 45, track_id: 7, start: "5:1", expected_revision: revision + 1 },
  }]]);
});

it.each([false, true])("keeps a surviving placement across panel switches (source changed=%s)", async changed => {
  const { view, revision } = prepareSecondMove();
  view.unmount();
  const snapshot = twoUses(revision + 1);
  if (changed) snapshot.dsl_source = "rewritten";
  store.applyAiSnapshot(snapshot);
  const restored = render(() => <DslEditor />);
  const form = restored.container.querySelector("form")!;
  const position = form.querySelector("input")!;
  expect(position).toHaveValue("");
  expect(form.querySelector("select")).toHaveValue("33");
  expect(position).toBeEnabled();
  fireEvent.input(position, { target: { value: "6:1" } });
  invokeMock.mockResolvedValueOnce(twoUses(revision + 2));
  fireEvent.submit(form);
  await vi.waitFor(() => expect(position).toBeEnabled());
  expect(moves()).toEqual([["clip_operation", {
    request: { action: "move", placement_id: 33, track_id: 7, start: "6:1", expected_revision: revision + 1 },
  }]]);
});

it("keeps the rejected position available for correction without retrying", async () => {
  const { view, move, position, select } = prepareSecondMove();
  invokeMock.mockRejectedValueOnce(new Error("Invalid position"));
  move.focus();
  fireEvent.click(move);
  await view.findByRole("alert");
  expect(position).toHaveFocus();
  expect(position).toHaveValue("4:1");
  expect(select).toHaveValue("33");
  expect(move).toBeEnabled();
  expect(moves()).toHaveLength(1);
});

it.each(["replace", "remove", "revision", "cancel and select"])("clears a pending position on %s", async action => {
  const { form, select, position, move, revision } = prepareSecondMove();
  if (action === "replace") {
    invokeMock.mockImplementation(async command => command === "clip_project" ? twoUses(revision) : makeSnapshot());
    await store.openFile("/new.ocp");
  } else if (action === "cancel and select") {
    expect(select).toBeDisabled();
    fireEvent.keyDown(position, { key: "Escape" });
    expect(select).toBeEnabled();
    fireEvent.change(select, { target: { value: "21" } });
  } else if (action === "revision") {
    const updated = twoUses(revision + 1);
    updated.authored.project.tracks[0].placements.unshift({ id: 42, name: "Second" });
    store.applyPreviewSnapshot(updated);
  } else {
    store.applyPreviewSnapshot(clipSnapshot(revision + 1));
  }
  const target = action === "revision" ? 33 : 21;
  expect(select).toHaveValue(action === "remove" ? "" : String(target));
  expect(position).toHaveValue("");
  expect(move).toBeDisabled();
  fireEvent.submit(form);
  expect(moves()).toHaveLength(0);

  if (action === "remove") {
    expect(position).toBeDisabled();
    fireEvent.change(select, { target: { value: String(target) } });
  }
  const expected = store.documentRevision();
  invokeMock.mockResolvedValueOnce(action === "remove" ? clipSnapshot(expected + 1) : twoUses(expected + 1));
  fireEvent.input(position, { target: { value: "5:1" } });
  fireEvent.submit(form);
  expect(moves()).toEqual([["clip_operation", {
    request: { action: "move", placement_id: target, track_id: 7, start: "5:1", expected_revision: expected },
  }]]);
  await vi.waitFor(() => expect(position).toBeEnabled());
});

function pendingMove() {
  const controls = prepareSecondMove();
  let finish!: (snapshot: ReturnType<typeof twoUses>) => void;
  let fail!: () => void;
  invokeMock.mockImplementationOnce(() => new Promise((resolve, reject) => {
    finish = resolve;
    fail = () => reject(new Error("Invalid position"));
  }));
  controls.move.focus();
  fireEvent.click(controls.move);
  expect(controls.move).toBeDisabled();
  return { ...controls, finish, fail };
}

it.each(["source", "draft", "modal", "panel"])("respects a new action during a move (%s)", async action => {
  const { view, position, form, revision, finish } = pendingMove();
  fireEvent.submit(form);
  const source = view.container.querySelector("textarea")!;
  if (action === "source" || action === "draft") {
    source.focus();
    if (action === "draft") fireEvent.input(source, { target: { value: "new draft" } });
  } else if (action === "modal") {
    render(() => <div role="dialog" aria-modal="true" />);
  } else {
    view.unmount();
  }
  const focused = document.activeElement;
  finish(twoUses(revision + 1));
  await vi.waitFor(() => expect(store.documentRevision()).toBe(revision + 1));
  expect(moves()).toHaveLength(1);
  expect(document.activeElement).toBe(focused);
  expect(position).not.toHaveFocus();
  if (action === "draft") {
    expect(source).toHaveValue("new draft");
    expect(position).toBeDisabled();
    expect(store.staleDraft()).toBe(true);
  }
});

it.each(["move", "error"])("ignores a delayed %s when a replacement reuses the IDs and revision", async reply => {
  const { position, select, revision, view, finish, fail } = pendingMove();
  const replacement = { ...twoUses(revision), dsl_source: "replacement" };
  invokeMock.mockImplementation(async command => command === "clip_project" ? replacement : makeSnapshot());
  expect(await store.openFile("/new.ocp")).toBe(true);
  if (reply === "move") finish(twoUses(revision + 1));
  else fail();
  await vi.waitFor(() => expect(position).toBeEnabled());
  expect(view.queryByRole("alert")).toBeNull();
  expect(store.dslSource()).toBe("replacement");
  expect(store.documentRevision()).toBe(revision);
  expect(select).toHaveValue("21");
  expect(position).toHaveValue("");
  expect(position).not.toHaveFocus();
});

it.each(["move", "rewrite"])("restores only the surviving placement edit after Open fails (%s)", async change => {
  const { position, select, revision, finish } = pendingMove();
  const moved = { ...twoUses(revision + 1), dsl_source: "Second moved" };
  const rewritten = { ...clipSnapshot(revision + 2), dsl_source: "Rewritten" };
  const live = change === "move" ? moved : rewritten;
  let finishOpen!: () => void;
  const waiting = new Promise<void>(resolve => { finishOpen = resolve; });
  invokeMock.mockImplementation(async command => {
    if (command === "get_project") return live;
    if (command !== "clip_project") return makeSnapshot();
    await waiting;
    throw new Error("Open failed");
  });
  const opening = store.openFile("/next.ocp");
  try {
    await vi.waitFor(() => expectInvoked("clip_project"));
    finish(moved);
    await vi.waitFor(() => expect(position).toBeEnabled());
    expect(store.documentRevision()).toBe(revision);
  } finally {
    finishOpen();
    await opening;
  }
  expect(store.documentRevision()).toBe(live.revision);
  expect(store.dslSource()).toBe(live.dsl_source);
  expect(select).toHaveValue(change === "move" ? "33" : "");
  expect(position.disabled).toBe(change === "rewrite");
  expect(position).toHaveValue("");
  expect(position).not.toHaveFocus();
  expect(moves()).toHaveLength(1);
});

it("ignores a move failure while Open owns the next document", async () => {
  const { position, view, revision, fail } = pendingMove();
  let finishOpen!: () => void;
  const waiting = new Promise<void>(resolve => { finishOpen = resolve; });
  invokeMock.mockImplementation(async command => {
    if (command !== "clip_project") return makeSnapshot();
    await waiting;
    return twoUses(revision);
  });
  const opening = store.openFile("/next.ocp");
  try {
    await vi.waitFor(() => expectInvoked("clip_project"));
    fail();
    await vi.waitFor(() => expect(position).toBeEnabled());
    expect(view.queryByRole("alert")).toBeNull();
    expect(position).not.toHaveFocus();
  } finally {
    finishOpen();
    await opening;
  }
});

it("keeps a newer revision in control when a move reply is stale", async () => {
  const { position, revision, finish } = pendingMove();
  store.applyPreviewSnapshot(twoUses(revision + 2));
  finish(twoUses(revision + 1));
  await vi.waitFor(() => expect(position).toBeEnabled());
  expect(store.documentRevision()).toBe(revision + 2);
  expect(position).not.toHaveFocus();
});

it("refuses movement during document replacement and at a stale revision", async () => {
  const { form, revision } = prepareSecondMove();
  expect(await store.movePlacement(33, 7, "4:1", revision - 1)).toBe(false);
  const opening = store.openFile("/new.ocp");
  fireEvent.submit(form);
  await opening;
  expect(moves()).toHaveLength(0);
});

function typeClipDraft() {
  const snapshot = { ...clipSnapshot(store.projectRevision + 1), file_path: "/song.ocp" };
  store.applyPreviewSnapshot(snapshot);
  const editor = render(() => <DslEditor />);
  const input = editor.container.querySelector("textarea")!;
  const source = snapshot.dsl_source + "\n// new text";
  fireEvent.input(input, { target: { value: source } });
  return { snapshot, editor, input, source };
}

it.each([true, false])("guards a draft until discard and successful replacement (mounted=%s)", async mounted => {
  const { editor, input, source } = typeClipDraft();
  if (!mounted) editor.unmount();
  const visibleSource = () => mounted ? input.value : store.dslDraft()?.source;
  expect(store.dirty()).toBe(true);
  const cancelled = store.confirmDiscardChanges();
  expect(store.unsavedPrompt()).toBeTypeOf("function");
  store.answerUnsavedPrompt("cancel");
  expect(await cancelled).toBe(false);
  expect(visibleSource()).toBe(source);

  for (const success of [false, true]) {
    const proceed = store.confirmDiscardChanges();
    store.answerUnsavedPrompt("discard");
    expect(await proceed).toBe(true);
    expect(visibleSource()).toBe(source);
    invokeMock.mockImplementation(async command => {
      if (command !== "clip_project") return makeSnapshot();
      if (!success) throw new Error("Open failed");
      return { ...clipSnapshot(8), file_path: "/next.ocp", dsl_source: "next" };
    });
    expect(await store.openFile("/next.ocp")).toBe(success);
    if (!success) expect(visibleSource()).toBe(source);
  }
  expect(store.dirty()).toBe(false);
  const view = mounted ? editor : render(() => <DslEditor />);
  expect(view.container.querySelector("textarea")!.value).toBe("next");
  expect(invokeMock.mock.calls.map(([command]) => command)).not.toContain("save_file");
});

it("applies a hidden draft at its captured revision before saving and allowing Open", async () => {
  const { editor, snapshot, source } = typeClipDraft();
  editor.unmount();
  invokeMock.mockImplementation(async command => {
    if (command === "update_clip_source") return { ...snapshot, revision: snapshot.revision + 1, dsl_source: source, dirty: true };
    if (command === "save_file") return { ...makeSavedFile(snapshot.file_path), revision: snapshot.revision + 1 };
    return makeSnapshot();
  });
  const proceed = store.confirmDiscardChanges();
  await store.saveForUnsavedPrompt();
  expect(store.unsavedPrompt()).toBeNull();
  expect(await proceed).toBe(true);
  expect(invokeMock).toHaveBeenCalledWith("update_clip_source", { source, expectedRevision: snapshot.revision });
  expect(invokeMock.mock.calls.map(([command]) => command).filter(c => ["update_clip_source", "save_file"].includes(c)))
    .toEqual(["update_clip_source", "save_file"]);
  expect(store.dirty()).toBe(false);
  expect(store.dslSource()).toBe(source);
});

it.each(["append", "revert"])("keeps text entered during Save (%s)", async action => {
  const { input, source, snapshot } = typeClipDraft();
  let finish!: () => void;
  invokeMock.mockImplementation(async command => {
    if (command !== "update_clip_source") return makeSnapshot();
    await new Promise<void>(resolve => { finish = resolve; });
    return { ...snapshot, dsl_source: source, dirty: true, revision: snapshot.revision + 1 };
  });
  const saving = store.saveFile();
  const next = action === "append" ? source + "!" : snapshot.dsl_source;
  fireEvent.input(input, { target: { value: next } });
  finish();
  expect(await saving).toBe(false);
  expect(input.value).toBe(next);
  expect(store.dirty()).toBe(true);
  expect(invokeMock.mock.calls.map(([command]) => command)).not.toContain("save_file");
});

it("keeps an unapproved draft separate from an external replacement", async () => {
  const { editor, snapshot, source } = typeClipDraft();
  editor.unmount();
  expect(store.applyExternalSnapshot({ ...snapshot, revision: snapshot.revision + 1, file_path: "/other.ocp" }, true)).toBe(true);
  const restored = render(() => <DslEditor />);
  expect(restored.container.querySelector("textarea")!.value).toBe(source);
  expect(restored.container.querySelector(".dsl-apply")).toBeDisabled();
  expect(await store.saveFile()).toBe(false);
  expect(invokeMock.mock.calls.map(([command]) => command)).not.toContain("save_file");
});

it("requires explicit draft discard before recovery replaces a project", async () => {
  const { input, source } = typeClipDraft();
  askDialogMock.mockResolvedValueOnce(false).mockResolvedValueOnce(true);
  expect(await store.restoreFromRecovery("/backup.ocp")).toBe(false);
  expect(input.value).toBe(source);
  expect(invokeMock.mock.calls.map(([command]) => command)).not.toContain("restore_recovery");
  expect(await store.restoreFromRecovery("/backup.ocp")).toBe(true);
  expect(input.value).toBe(store.dslSource());
  expect(store.dslDraft()).toBeNull();
});

it("keeps distant highlighted nodes through a validated agent publication", async () => {
  const header = '@project "Demo"\n';
  const gap = '  // retained 🎹\n'.repeat(400);
  const documentSource = header + gap + '  tempo: 120';
  const base = { document_start: 4, revision: 10, save_epoch: 2, content_epoch: 15, workspace_epoch: 9 };
  const before = { ...makeSnapshot(), ...base, file_path: "/music/demo.ocp", dsl_source: documentSource };
  invokeMock.mockImplementation(async command => {
    if (command === "get_project") return before;
    if (command === "get_undo_state") return { can_undo: false, can_redo: false };
    throw new Error(String(command));
  });
  await store.initProject();
  const { container } = render(() => <DslEditor />);
  const pre = container.querySelector("pre")!;
  const kept = pre.querySelectorAll(".syn-comment")[200];
  const oldHeader = pre.querySelector(".syn-keyword");
  expect(kept.textContent).toContain("retained");
  const empty = { length: 0, changed: [] };
  const first = '@project "'.length;
  const second = header.length + gap.length + '  tempo: '.length;
  const patch: import("../../stores/clipReply").PlainEditReply = {
    ...before,
    revision: 11,
    content_epoch: 16,
    dsl_source: "",
    project: { ...before.project, presets: [] },
    edit_patch: {
      base, audio: empty, audio_clips: [], prefix: 0, suffix: 0, authored: null,
      score: { tracks: empty, definitions: empty, presets: { length: 1, changed: [] }, buses: empty },
      text_edits: [[first, 4, 'Changed"\n// added'], [second - first - 4, 3, "96"]],
    },
  };

  expect(store.applyAgentEditReply(patch)).toBe(true);
  expect(pre.textContent).toBe('@project "Changed"\n// added"\n' + gap + '  tempo: 96\n');
  expect(pre.querySelector(".syn-keyword")).not.toBe(oldHeader);
  expect(pre.querySelectorAll(".syn-comment")[201]).toBe(kept);
});

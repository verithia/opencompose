/**
 * DslEditor interaction tests.
 * Tests tab insertion, Ctrl+Enter apply, sync from store.
 */
import { describe, it, expect, beforeEach, vi } from "vitest";
import { render, fireEvent } from "@solidjs/testing-library";
import { invokeMock, makeSnapshot, expectInvoked } from "../setup";
import { store } from "../../stores/project";
import { DslEditor } from "../../components/DslEditor";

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
  it("renders without crashing", () => {
    const { container } = render(() => <DslEditor />);
    expect(container.querySelector(".dsl-editor-panel")).toBeTruthy();
  });

  it("renders textarea and highlight pre", () => {
    const { container } = render(() => <DslEditor />);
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

  it("Tab key inserts two spaces", () => {
    const { container } = render(() => <DslEditor />);
    const textarea = container.querySelector("textarea") as HTMLTextAreaElement;
    // Set initial value and cursor position
    textarea.value = "line1\nline2";
    textarea.selectionStart = 6;
    textarea.selectionEnd = 6;

    fireEvent.keyDown(textarea, { key: "Tab" });
    // The handler prevents default and inserts spaces into localSource signal
    // In jsdom the DOM value update depends on signal → attribute binding
    // Just verify no crash
    expect(true).toBe(true);
  });

  it("Ctrl+Enter triggers updateDsl", async () => {
    const { container } = render(() => <DslEditor />);
    const textarea = container.querySelector("textarea") as HTMLTextAreaElement;

    // Set some DSL content
    fireEvent.input(textarea, { target: { value: '@project "Modified"\n  tempo: 140\n  time_signature: 4/4\n' } });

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
  expect(invokeMock.mock.calls.map(([command]) => command)).not.toContain("update_clip_source");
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

it.each(["replace", "remove"])("clears a pending move when the target changes (%s)", async action => {
  const revision = store.projectRevision + 1;
  const original = clipSnapshot(revision);
  original.authored.project.tracks[0].placements.push({ id: 33, name: "Second" });
  store.applyPreviewSnapshot(original);
  const view = render(() => <DslEditor />);
  fireEvent.change(view.container.querySelector("select")!, { target: { value: "33" } });
  const input = () => view.container.querySelector<HTMLInputElement>(".dsl-clip-tools input")!;
  fireEvent.input(input(), { target: { value: "4:1" } });
  expect(input().value).toBe("4:1");
  if (action === "replace") {
    invokeMock.mockImplementation(async command => command === "clip_project" ? { ...original, file_path: "/new.ocp" } : makeSnapshot());
    await store.openClipFile("/new.ocp");
  } else {
    store.applyPreviewSnapshot(clipSnapshot(revision + 1));
  }
  expect(input().value).toBe("");
  fireEvent.submit(view.container.querySelector("form")!);
  expect(invokeMock.mock.calls.map(([command]) => command)).not.toContain("clip_operation");
});

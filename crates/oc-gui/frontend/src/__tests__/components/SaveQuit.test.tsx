import { beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, waitFor } from "@solidjs/testing-library";
import { invokeMock, listenMock, makeSavedFile, makeSnapshot, saveDialogMock, TRANSPORT_STOPPED } from "../setup";
import { store } from "../../stores/project";
import { i18n } from "../../stores/i18n";
import App from "../../App";
import { DslEditor } from "../../components/DslEditor";
import { RoutingToolbar } from "../../components/RoutingToolbar";

const windowMock = vi.hoisted(() => ({
  destroy: vi.fn(),
  onCloseRequested: vi.fn(),
  setTitle: vi.fn(),
}));
vi.mock("@tauri-apps/api/window", () => ({ getCurrentWindow: () => windowMock }));

/** The commands that decide what happens to the document, in the order sent. */
const order: string[] = [];

/** A dirty open project; `save_file` succeeds unless a case overrides it. */
function mockCommands(overrides: Record<string, () => unknown> = {}) {
  invokeMock.mockImplementation(async (cmd: string) => {
    if (["prepare_quit", "stop_recording", "save_file", "discard_unsaved", "quit_now"].includes(cmd)) {
      order.push(cmd);
    }
    if (cmd === "scan_plugins") return [];
    const override = overrides[cmd];
    if (override) return override();
    if (cmd === "prepare_quit") {
      const project = overrides.get_project?.() as { dirty: boolean } | undefined;
      return { dirty: project?.dirty ?? true, recording: false };
    }
    if (cmd === "save_file") return makeSavedFile("/old/song.ocp");
    if (cmd === "discard_unsaved") {
      return { ...makeSnapshot(), file_path: "/old/song.ocp", dirty: false };
    }
    return { ...makeSnapshot(), file_path: "/old/song.ocp", dirty: true };
  });
}

beforeEach(() => {
  vi.clearAllMocks();
  order.length = 0;
  windowMock.onCloseRequested.mockResolvedValue(() => {});
  windowMock.destroy.mockImplementation(() => { order.push("destroy"); });
  mockCommands();
});

async function requestQuit() {
  const view = render(() => <App />);
  await waitFor(() => expect(windowMock.onCloseRequested).toHaveBeenCalled());
  await waitFor(() => expect(store.dirty()).toBe(true));
  const preventDefault = vi.fn();
  await windowMock.onCloseRequested.mock.calls.at(-1)![0]({ preventDefault });
  expect(preventDefault).toHaveBeenCalled();
  return view;
}

describe("Save and Quit", () => {
  it.each(["open", "quit"])("keeps commands behind the %s guard inactive", async kind => {
    if (kind === "quit") await requestQuit();
    else {
      render(() => <App />);
      await waitFor(() => expect(store.dirty()).toBe(true));
      void store.confirmDiscardChanges();
    }
    const save = await waitFor(() => {
      const button = document.querySelector(".quit-btn-save")!;
      expect(button).toHaveFocus();
      return button;
    });
    fireEvent.keyDown(save, { key: "p", code: "KeyP", shiftKey: true, metaKey: true });
    expect(document.querySelector(".command-palette")).toBeNull();
    expect(save).toHaveFocus();
    fireEvent.keyDown(save, { key: "Escape" });
    expect(document.querySelector(".quit-overlay")).toBeNull();
    expect(invokeMock.mock.calls.some(([cmd]) => cmd === "transport_play")).toBe(false);
    expect(store.dirty()).toBe(true);
  });

  it("explains a refused close during a write and waits for a new close request", async () => {
    const clean = { ...makeSnapshot(), file_path: "/old/song.ocp", dirty: false };
    let finish!: (result: ReturnType<typeof makeSavedFile>) => void;
    mockCommands({ take_startup_project: () => null, get_project: () => clean,
      save_file: () => new Promise(resolve => { finish = resolve; }) });
    const { container } = render(() => <App />);
    await waitFor(() => expect(windowMock.onCloseRequested).toHaveBeenCalled());
    await waitFor(() => expect(store.filePath()).toBe(clean.file_path));
    const saving = store.saveFile();
    const preventDefault = vi.fn();
    const close = () => windowMock.onCloseRequested.mock.calls.at(-1)![0]({ preventDefault });
    try {
      await close();
      expect(preventDefault).toHaveBeenCalledOnce();
      expect(container.querySelector(".status-error")).toHaveTextContent(i18n.t("project.waitForEdit"));
      expect(order).toEqual(["save_file"]);
      expect(container.querySelector(".quit-overlay")).toBeNull();
    } finally {
      finish(makeSavedFile(clean.file_path));
      await saving;
    }
    expect(order).toEqual(["save_file"]);
    await close();
    expect(order).toEqual(["save_file", "prepare_quit", "quit_now"]);
  });

  it("prevents native destruction and exits the app when closing a clean document", async () => {
    mockCommands({
      take_startup_project: () => null,
      get_project: () => ({ ...makeSnapshot(), file_path: "/old/song.ocp", dirty: false }),
    });
    render(() => <App />);
    await waitFor(() => expect(windowMock.onCloseRequested).toHaveBeenCalled());
    await waitFor(() => expect(store.dirty()).toBe(false));
    const preventDefault = vi.fn();
    await windowMock.onCloseRequested.mock.calls.at(-1)![0]({ preventDefault });
    expect(preventDefault).toHaveBeenCalledOnce();
    expect(order).toContain("quit_now");
    expect(windowMock.destroy).not.toHaveBeenCalled();
  });

  it("keeps a clean bus field on Quit Cancel and exits only after explicit discard", async () => {
    const clean = { ...makeSnapshot(), file_path: "/old/song.ocp", dirty: false };
    mockCommands({ take_startup_project: () => null, get_project: () => clean, discard_unsaved: () => clean });
    const view = render(() => <><App /><RoutingToolbar onSelectNode={() => {}} /></>);
    await waitFor(() => expect(windowMock.onCloseRequested).toHaveBeenCalled());
    await waitFor(() => expect(store.filePath()).toBe(clean.file_path));
    const bus = view.getByLabelText("New bus name") as HTMLInputElement;
    bus.focus();
    fireEvent.input(bus, { target: { value: "draft_bus" } });
    const close = () => windowMock.onCloseRequested.mock.calls.at(-1)![0]({ preventDefault: vi.fn() });
    await close();
    expect(view.container.querySelector(".quit-btn-save")).toBeDisabled();
    fireEvent.click(view.container.querySelector(".quit-btn-cancel")!);
    expect(bus).toHaveFocus();
    expect(bus).toHaveValue("draft_bus");
    expect(order).toEqual(["prepare_quit"]);

    await close();
    fireEvent.click(view.container.querySelector(".quit-btn-discard")!);
    await waitFor(() => expect(order).toEqual(["prepare_quit", "prepare_quit", "discard_unsaved", "quit_now"]));
  });

  it("protects an invalid hidden clip draft on a clean document until explicit discard", async () => {
    const clean = { ...makeSnapshot(), file_path: "/old/song.ocp",
      authored: { project: { tracks: [], buses: [] }, playback_gap: null } };
    mockCommands({
      take_startup_project: () => null,
      get_project: () => clean,
      update_clip_source: () => { throw new Error("Invalid clip"); },
      discard_unsaved: () => clean,
    });
    const { container } = render(() => <App />);
    await waitFor(() => expect(windowMock.onCloseRequested).toHaveBeenCalled());
    await waitFor(() => expect(store.authored()).toBe(clean.authored));
    expect(store.dirty()).toBe(false);
    const editor = render(() => <DslEditor />);
    fireEvent.input(editor.container.querySelector("textarea")!, { target: { value: "{{ invalid" } });
    editor.unmount();

    const close = () => windowMock.onCloseRequested.mock.calls.at(-1)![0]({ preventDefault: vi.fn() });
    await close();
    expect(order).toEqual(["prepare_quit"]);
    expect(container.querySelector(".quit-overlay")).toBeInTheDocument();
    fireEvent.click(container.querySelector(".quit-btn-save")!);
    await waitFor(() => expect(container.querySelector(".quit-dialog [role=alert]")).toHaveTextContent("Invalid clip"));
    expect(order).toEqual(["prepare_quit"]);
    await waitFor(() => expect(container.querySelector(".quit-btn-cancel")).toBeEnabled());
    fireEvent.click(container.querySelector(".quit-btn-cancel")!);
    expect(container.querySelector(".quit-overlay")).toBeNull();
    const restored = render(() => <DslEditor />);
    expect(restored.container.querySelector("textarea")!.value).toBe("{{ invalid");
    expect(store.dirty()).toBe(true);

    await close();
    fireEvent.click(container.querySelector(".quit-btn-discard")!);
    await waitFor(() => expect(order).toEqual(["prepare_quit", "prepare_quit", "discard_unsaved", "quit_now"]));
    expect(store.dirty()).toBe(false);
    expect(restored.container.querySelector("textarea")!.value).toBe(clean.dsl_source);
  });

  it("does not exit if a new draft arrives while the file is being written", async () => {
    let finish!: () => void;
    mockCommands({
      take_startup_project: () => null,
      save_file: () => new Promise(resolve => { finish = () => resolve(makeSavedFile("/old/song.ocp")); }),
    });
    const { container } = await requestQuit();
    fireEvent.click(container.querySelector(".quit-btn-save")!);
    await waitFor(() => expect(order).toContain("save_file"));
    store.editDraft("later edit");
    finish();
    await waitFor(() => expect(container.querySelector(".quit-btn-cancel")).toBeEnabled());
    expect(order).not.toContain("quit_now");
    expect(store.dslDraft()?.source).toBe("later edit");
    fireEvent.click(container.querySelector(".quit-btn-cancel")!);
  });

  it("offers to save an active take in a clean document and keeps it running on Cancel", async () => {
    mockCommands({
      take_startup_project: () => null,
      get_project: () => ({ ...makeSnapshot(), file_path: "/old/song.ocp", dirty: false }),
      prepare_quit: () => ({ dirty: false, recording: true }),
      stop_recording: () => ({
        ...TRANSPORT_STOPPED(),
        project: { ...makeSnapshot(), file_path: "/old/song.ocp", dirty: true },
        record: { recording: false },
      }),
    });
    const { container } = render(() => <App />);
    await waitFor(() => expect(windowMock.onCloseRequested).toHaveBeenCalled());
    await waitFor(() => expect(store.dirty()).toBe(false));
    await windowMock.onCloseRequested.mock.calls.at(-1)![0]({ preventDefault: vi.fn() });
    expect(container.querySelector(".quit-overlay")).toBeInTheDocument();
    expect(store.dirty()).toBe(false);
    fireEvent.click(container.querySelector(".quit-btn-cancel")!);
    expect(order).not.toContain("stop_recording");
    expect(order).not.toContain("quit_now");

    await windowMock.onCloseRequested.mock.calls.at(-1)![0]({ preventDefault: vi.fn() });
    fireEvent.click(container.querySelector(".quit-btn-save")!);
    await waitFor(() => expect(order).toEqual(["prepare_quit", "prepare_quit", "stop_recording", "save_file", "quit_now"]));
  });

  it("keeps the window open if preparing or arming Quit fails", async () => {
    mockCommands({ prepare_quit: () => { throw new Error("The take is on disk"); } });
    const { container } = await requestQuit();
    expect(store.error()).toContain("The take is on disk");
    expect(order).not.toContain("quit_now");
    expect(windowMock.destroy).not.toHaveBeenCalled();

    mockCommands({ quit_now: () => { throw new Error("Stop recording before quitting"); } });
    await windowMock.onCloseRequested.mock.calls.at(-1)![0]({ preventDefault: vi.fn() });
    fireEvent.click(container.querySelector(".quit-btn-save")!);
    await waitFor(() => expect(store.error()).toContain("Stop recording before quitting"));
    expect(container.querySelector(".quit-overlay")).toBeInTheDocument();
    expect(windowMock.destroy).not.toHaveBeenCalled();
  });

  it.each(["success", "failure"])("retires the quit decision after a late recording %s from another document", async outcome => {
    let finish!: () => void;
    mockCommands({
      prepare_quit: () => ({ dirty: true, recording: true }),
      stop_recording: () => new Promise((resolve, reject) => {
        finish = () => outcome === "success"
          ? resolve({ ...TRANSPORT_STOPPED(), position_beats: 8, duration_seconds: 30 })
          : reject(new Error("old take"));
      }),
    });
    const { container } = await requestQuit();
    fireEvent.click(container.querySelector(".quit-btn-save")!);
    await waitFor(() => expect(order).toContain("stop_recording"));
    expect(store.applyExternalSnapshot({
      ...makeSnapshot({ name: "New song" }), revision: store.projectRevision + 1, duration_seconds: 9,
    }, true)).toBe(true);
    finish();
    await new Promise(resolve => setTimeout(resolve, 0));
    expect(store.transport().position_beats).toBe(0);
    expect(store.transport().duration_seconds).toBe(9);
    expect(store.error()).toBeNull();
    expect(order).toEqual(["prepare_quit", "stop_recording"]);
    expect(container.querySelector(".quit-overlay")).toBeNull();
  });

  it("keeps the decision open if stopping an active take fails", async () => {
    mockCommands({
      prepare_quit: () => ({ dirty: true, recording: true }),
      stop_recording: () => { throw new Error("Could not finalize the take"); },
    });
    const { container } = await requestQuit();
    fireEvent.click(container.querySelector(".quit-btn-discard")!);
    await waitFor(() => expect(store.error()).toContain("Could not finalize the take"));
    expect(order).toEqual(["prepare_quit", "stop_recording"]);
    expect(container.querySelector(".quit-overlay")).toBeInTheDocument();
    expect(windowMock.destroy).not.toHaveBeenCalled();
  });

  it("releases a window listener that finishes registering after unmount", async () => {
    let finish!: (release: () => void) => void;
    const release = vi.fn();
    windowMock.onCloseRequested.mockImplementationOnce(() => new Promise(resolve => { finish = resolve; }));
    render(() => <App />);
    await waitFor(() => expect(finish).toBeTypeOf("function"));
    cleanup();
    finish(release);
    await waitFor(() => expect(release).toHaveBeenCalledOnce());
  });

  it("keeps the quit guard and window title when only a copy was written", async () => {
    mockCommands({
      take_startup_project: () => null,
      get_project: () => ({ ...makeSnapshot(), file_path: null, dirty: true }),
      save_file: () => ({ ...makeSavedFile("/copy.ocp"), published: false }),
    });
    saveDialogMock.mockResolvedValueOnce("/copy.ocp");
    const { container } = await requestQuit();
    fireEvent.click(container.querySelector(".quit-btn-save")!);
    await waitFor(() => expect(order).toContain("save_file"));
    await waitFor(() => expect(container.querySelector(".quit-btn-cancel")).toBeEnabled());
    expect(order).not.toContain("quit_now");
    expect(invokeMock).toHaveBeenCalledWith("save_file", {
      path: "/copy.ocp", expectedPath: null, expectedRevision: 0, expectedSaveEpoch: 0,
    });
    expect(store.dirty()).toBe(true);
    expect(windowMock.setTitle).not.toHaveBeenCalledWith(expect.stringContaining("copy.ocp"));
    expect(container.querySelector(".quit-overlay")).toBeInTheDocument();
    fireEvent.click(container.querySelector(".quit-btn-cancel")!);
  });

  it("stays open after a rejected save and closes only after a successful retry", async () => {
    mockCommands({ save_file: () => { throw new Error("Save As resource collision"); } });
    const { container } = await requestQuit();
    fireEvent.click(container.querySelector(".quit-btn-save")!);
    await waitFor(() => expect(store.error()).toContain("resource collision"));
    expect(windowMock.destroy).not.toHaveBeenCalled();
    expect(container.querySelector(".quit-overlay")).toBeInTheDocument();
    expect(container.querySelector(".quit-dialog [role=alert]")).toHaveTextContent("resource collision");
    expect(store.dirty()).toBe(true);
    expect(store.filePath()).toBe("/old/song.ocp");
    mockCommands();
    fireEvent.click(container.querySelector(".quit-btn-save")!);
    await waitFor(() => expect(order).toContain("quit_now"));
    expect(store.dirty()).toBe(false);
  });

  it("does not close an unsaved project when the save dialog is cancelled", async () => {
    // A project that has never been saved: Save must ask for a path first.
    const untitled = () => ({ ...makeSnapshot(), file_path: null, dirty: true });
    mockCommands({
      take_startup_project: () => null,
      get_project: untitled,
      open_file: untitled,
    });
    saveDialogMock.mockResolvedValueOnce(null);
    const { container } = await requestQuit();
    fireEvent.click(container.querySelector(".quit-btn-save")!);
    await waitFor(() => expect(saveDialogMock).toHaveBeenCalled());
    expect(windowMock.destroy).not.toHaveBeenCalled();
    expect(order).not.toContain("quit_now");
    expect(store.dirty()).toBe(true);
    expect(container.querySelector(".quit-overlay")).toBeInTheDocument();
  });

  it("writes the file before closing when Save succeeds", async () => {
    const { container } = await requestQuit();
    fireEvent.click(container.querySelector(".quit-btn-save")!);
    await waitFor(() => expect(order).toContain("quit_now"));
    expect(order.indexOf("save_file")).toBeLessThan(order.indexOf("quit_now"));
    expect(order).not.toContain("discard_unsaved");
    expect(store.dirty()).toBe(false);
  });

  it("discards the document before closing when Don't Save is answered", async () => {
    const { container } = await requestQuit();
    fireEvent.click(container.querySelector(".quit-btn-discard")!);
    await waitFor(() => expect(order).toContain("quit_now"));
    expect(order).toContain("discard_unsaved");
    expect(order.indexOf("discard_unsaved")).toBeLessThan(order.indexOf("quit_now"));
    expect(order).not.toContain("save_file");
    expect(store.dirty()).toBe(false);
  });

  it("keeps the document dirty and writes nothing when Cancel is answered", async () => {
    const { container } = await requestQuit();
    fireEvent.click(container.querySelector(".quit-btn-cancel")!);
    await waitFor(() => expect(container.querySelector(".quit-overlay")).not.toBeInTheDocument());
    expect(order).not.toContain("save_file");
    expect(order).not.toContain("discard_unsaved");
    expect(windowMock.destroy).not.toHaveBeenCalled();
    expect(order).not.toContain("quit_now");
    expect(store.dirty()).toBe(true);
  });

  it("cancels on Escape without writing or closing", async () => {
    const { container } = await requestQuit();
    fireEvent.keyDown(document, { key: "Escape" });
    await waitFor(() => expect(container.querySelector(".quit-overlay")).not.toBeInTheDocument());
    expect(order).not.toContain("save_file");
    expect(order).not.toContain("discard_unsaved");
    expect(windowMock.destroy).not.toHaveBeenCalled();
    expect(order).not.toContain("quit_now");
    expect(store.dirty()).toBe(true);
  });

  it("leaves the application instead of the window when the backend asks for a quit", async () => {
    const view = render(() => <App />);
    await waitFor(() => expect(listenMock).toHaveBeenCalledWith("quit_requested", expect.any(Function)));
    const handler = listenMock.mock.calls.find((call) => call[0] === "quit_requested")![1] as () => void;
    await waitFor(() => expect(store.dirty()).toBe(true));
    handler();
    await waitFor(() => expect(view.container.querySelector(".quit-overlay")).toBeInTheDocument());

    fireEvent.click(view.container.querySelector(".quit-btn-discard")!);
    await waitFor(() => expect(order).toContain("quit_now"));
    expect(order.indexOf("discard_unsaved")).toBeLessThan(order.indexOf("quit_now"));
    expect(windowMock.destroy).not.toHaveBeenCalled();
  });
});

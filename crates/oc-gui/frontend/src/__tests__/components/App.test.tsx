/**
 * Component smoke tests — verify the split-view layout renders.
 */
import { describe, it, expect, beforeEach, vi } from "vitest";
import { render, fireEvent, waitFor } from "@solidjs/testing-library";
import { invokeMock, listenMock, makeSnapshot } from "../setup";
import App from "../../App";
import { panelStore } from "../../stores/panels";
import { i18n } from "../../stores/i18n";

beforeEach(() => {
  vi.clearAllMocks();
  invokeMock.mockImplementation(async (cmd: string) => {
    if (cmd === "take_startup_project") return null;
    if (cmd === "scan_plugins") return [];
    return makeSnapshot();
  });
});

describe("App", () => {
  it("renders the toolbar", async () => {
    const { container } = render(() => <App />);
    const toolbar = container.querySelector(".daw-toolbar");
    expect(toolbar).toBeInTheDocument();
    // Primary transport controls plus the compact secondary-settings affordance.
    const transportBtns = container.querySelectorAll(".transport-btn");
    // stop + play + loop + record + click + settings (write automation is in the popover).
    expect(transportBtns.length).toBe(6);
    expect(container.querySelector("[aria-label='Transport settings']")).toBeInTheDocument();
    const loop = container.querySelector<HTMLButtonElement>(".transport-btn.loop");
    expect(loop?.getAttribute("aria-label")).toBe("Loop");
  });

  it("renders Timeline in the top split (always visible)", async () => {
    const { container } = render(() => <App />);
    // Timeline is always rendered inside the split-top area
    const splitTop = container.querySelector(".split-top");
    expect(splitTop).toBeInTheDocument();
    const timelinePanel = container.querySelector(".timeline-panel");
    expect(timelinePanel).toBeInTheDocument();
  });

  it("renders sidebar toggle when sidebar is closed", async () => {
    const { container } = render(() => <App />);
    const toggle = container.querySelector(".sidebar-toggle-strip");
    expect(toggle).toBeInTheDocument();
  });

  it("shows status bar with track count", async () => {
    const { findByText } = render(() => <App />);
    expect(await findByText("0 tracks")).toBeInTheDocument();
  });

  it("reports writing, synchronization and retry while retaining the attached agent", async () => {
    const stamp = { revision: 3, document_start: 1, content_epoch: 4 };
    let finish!: (value: typeof stamp) => void;
    let project = { ...makeSnapshot(), ...stamp, file_path: "/music/song.ocp" };
    let retrySnapshot: Promise<typeof project> | undefined;
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === "terminal_edit_answer") return new Promise(resolve => { finish = resolve; });
      if (cmd === "get_project") return retrySnapshot ?? project;
      if (cmd === "take_startup_project") return null;
      if (cmd === "scan_plugins") return [];
      return makeSnapshot();
    });
    const { container } = render(() => <App />);
    await vi.waitFor(() => expect(invokeMock.mock.calls.some(([cmd]) => cmd === "workspaces_list")).toBe(true));
    const check = listenMock.mock.calls.find(([event]) => event === "terminal_edit_check")![1];
    const attachment = listenMock.mock.calls.find(([event]) => event === "terminal_attachment")![1];
    attachment({ payload: true });
    const status = container.querySelector(".status-external-agent")!;
    const state = status.querySelector(".status-external-state")!;
    expect(state).toHaveTextContent(i18n.t("status.externalConnected"));
    vi.useFakeTimers();
    try {
      check({ payload: { ...stamp, reply: "terminal-ready-" + "a".repeat(64) } });
      expect(state).toHaveTextContent(i18n.t("status.externalEditing"));
      expect(container.querySelector(".daw-root")).not.toHaveAttribute("data-clip-write");
      expect(container.querySelector(".transport-btn.stop")?.closest("[inert]")).toBeNull();
      const end = { ...stamp, revision: 4, content_epoch: 5 };
      finish(end);
      await vi.advanceTimersByTimeAsync(0);
      expect(state).toHaveTextContent(i18n.t("status.externalSyncing"));
      await vi.advanceTimersByTimeAsync(100);
      expect(state).toHaveTextContent(i18n.t("status.terminalRetry"));
      expect(status).toHaveTextContent("External agent (ocp)");
      project = { ...project, ...end, project: { ...project.project, name: "Edited" } };
      let publish!: (value: typeof project) => void;
      retrySnapshot = new Promise(resolve => { publish = resolve; });
      fireEvent.click(status.querySelector("button")!);
      expect(state).toHaveTextContent(i18n.t("status.externalSyncing"));
      publish(project);
      await vi.advanceTimersByTimeAsync(0);
      expect(container.querySelector(".status-project")).toHaveTextContent("Edited");
      expect(state).toHaveTextContent(i18n.t("status.externalConnected"));
      expect(state.querySelector("button")).toBeNull();
      expect(invokeMock.mock.calls.filter(([cmd]) => cmd === "terminal_edit_answer")).toHaveLength(1);
    } finally {
      attachment({ payload: false });
      vi.useRealTimers();
    }
  });

  it("keeps the shell and other track controls mounted during a local mute write", async () => {
    const tracks = [{ id: 5, name: "Keys", placements: [] }, { id: 6, name: "Bass", placements: [] }];
    const snapshot = {
      ...makeSnapshot(), revision: 4, document_start: 4, content_epoch: 4, save_epoch: 0,
      authored: { project: { tracks, buses: [] }, playback_gap: null },
    };
    let finish!: (value: unknown) => void;
    invokeMock.mockImplementation(async cmd => {
      if (cmd === "take_startup_project") return null;
      if (cmd === "scan_plugins") return [];
      if (cmd === "clip_label") return new Promise(resolve => { finish = resolve; });
      return snapshot;
    });
    const view = render(() => <App />);
    const mute = await view.findByRole("button", { name: "Keys · Mute" });
    const other = view.getByRole("button", { name: "Bass · Mute" });
    const shell = view.container.querySelector(".daw-root")!;
    const toolbar = view.container.querySelector(".daw-toolbar")!;
    expect(shell).not.toHaveAttribute("data-clip-write");
    expect(other).toBeEnabled();
    fireEvent.click(mute);
    expect(mute).toHaveAttribute("aria-busy", "true");
    expect(other).toBeDisabled();
    expect(shell).toHaveAttribute("data-clip-write", "true");
    other.click();
    expect(invokeMock.mock.calls.filter(([cmd]) => cmd === "clip_label")).toHaveLength(1);
    finish({
      ...snapshot, revision: 5, content_epoch: 5,
      authored: { ...snapshot.authored, project: { ...snapshot.authored.project,
        tracks: [{ ...tracks[0], muted: true }, tracks[1]],
      } },
    });
    await waitFor(() => expect(mute).toHaveAttribute("aria-pressed", "true"));
    expect(other).toBeEnabled();
    expect(shell).not.toHaveAttribute("data-clip-write");
    expect(view.container.querySelector(".daw-root")).toBe(shell);
    expect(view.container.querySelector(".daw-toolbar")).toBe(toolbar);
    expect(view.getByRole("button", { name: "Bass · Mute" })).toBe(other);
  });

  it("keeps status information but no longer renders the project path", async () => {
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === "take_startup_project") return null;
    if (cmd === "scan_plugins") return [];
      return { ...makeSnapshot(), file_path: "/tmp/hidden/project.ocp" };
    });
    const { container, findByText } = render(() => <App />);
    expect(await findByText("0 tracks")).toBeInTheDocument();
    expect(container.querySelector(".status-bar")).toBeTruthy();
    expect(container.querySelector(".status-path")).toBeFalsy();
    expect(container.textContent).not.toContain("/tmp/hidden/project.ocp");
  });
  it("renders a line icon for every sidebar tab", () => {
    panelStore.openSidebar("dsl");
    try {
      const { container } = render(() => <App />);
      const tabs = [...container.querySelectorAll(".sidebar-tab")];
      expect(tabs).toHaveLength(4);
      // Emoji and bare text are gone: each tab is exactly one decorative svg.
      for (const tab of tabs) {
        expect(tab.querySelector("svg")).toBeTruthy();
        expect(tab.textContent?.trim()).toBe("");
      }
    } finally {
      panelStore.closeSidebar();
    }
  });

  it("puts the sidebar tabs in one row above the panel and names the open one", () => {
    panelStore.openSidebar("plugins");
    try {
      const { container } = render(() => <App />);
      const sidebar = container.querySelector(".right-sidebar")!;
      const topbar = sidebar.querySelector(".sidebar-topbar")!;
      // The strip is the sidebar's first child, above the panel content: the
      // full-height column is gone.
      expect(sidebar.firstElementChild).toBe(topbar);
      expect(topbar.querySelectorAll(".sidebar-tabs")).toHaveLength(1);
      const tabs = [...topbar.querySelectorAll(".sidebar-tab")];
      expect(tabs).toHaveLength(4);
      // One row: every tab is a child of the same strip, and the open panel is
      // named after them.
      expect(tabs.map((tab) => tab.getAttribute("aria-label"))).toEqual([
        i18n.t("panel.dsl"),
        i18n.t("panel.plugins"),
        i18n.t("panel.store"),
        i18n.t("panel.ai"),
      ]);
      expect(topbar.querySelector(".sidebar-tab-name")!.textContent).toBe(i18n.t("panel.plugins"));
      const content = sidebar.querySelector(".sidebar-content")!;
      expect(topbar.compareDocumentPosition(content) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    } finally {
      panelStore.closeSidebar();
    }
  });

  it("names the panel the row switches to", () => {
    panelStore.openSidebar("plugins");
    try {
      const { container } = render(() => <App />);
      const name = () => container.querySelector(".sidebar-tab-name")!.textContent;
      const storeTab = [...container.querySelectorAll(".sidebar-tab")]
        .find((tab) => tab.getAttribute("aria-label") === i18n.t("panel.store"))!;
      fireEvent.click(storeTab);
      expect(name()).toBe(i18n.t("panel.store"));
      expect(storeTab.classList.contains("active")).toBe(true);
      // The row still carries one name, not one per tab.
      expect(container.querySelectorAll(".sidebar-tab-name")).toHaveLength(1);
    } finally {
      panelStore.closeSidebar();
    }
  });

  it("keeps the collapse control at the end of the tab row", () => {
    panelStore.openSidebar("plugins");
    try {
      const { container } = render(() => <App />);
      const collapse = container.querySelector(".sidebar-topbar .sidebar-collapse")!;
      expect(collapse).toBeTruthy();
      expect(collapse.getAttribute("aria-label")).toBe(i18n.t("panel.collapseSidebar"));
      fireEvent.click(collapse);
      expect(panelStore.sidebarOpen()).toBe(false);
      expect(container.querySelector(".right-sidebar")).toBeNull();
      // The collapsed strip is still the way back.
      const strip = container.querySelector(".sidebar-toggle-strip")!;
      expect(strip).toBeTruthy();
      fireEvent.click(strip);
      expect(panelStore.sidebarOpen()).toBe(true);
      expect(container.querySelector(".right-sidebar")).toBeTruthy();
    } finally {
      panelStore.closeSidebar();
    }
  });

  it("resizes immediately from the CSS-constrained visible sidebar width", () => {    panelStore.setSidebarWidth(320);
    panelStore.openSidebar("dsl");
    try {
      const { container } = render(() => <App />);
      const sidebar = container.querySelector(".right-sidebar")!;
      vi.spyOn(sidebar, "getBoundingClientRect").mockReturnValue({ width: 440 } as DOMRect);
      fireEvent.pointerDown(container.querySelector(".sidebar-resize-handle")!, { button: 0, pointerId: 1, clientX: 600 });
      fireEvent.pointerMove(document, { pointerId: 1, clientX: 590 });
      fireEvent.pointerUp(window, { pointerId: 1 });
      expect(panelStore.sidebarWidth()).toBe(450);
    } finally {
      panelStore.closeSidebar();
      panelStore.setSidebarWidth(320);
    }
  });

});

describe("project rename", () => {
  it("renames the project from the status bar", async () => {
    const { container } = render(() => <App />);
    const name = await waitFor(() => {
      const element = container.querySelector(".status-project");
      expect(element).toBeTruthy();
      return element as HTMLElement;
    });
    fireEvent.dblClick(name);
    const input = document.querySelector<HTMLInputElement>(".text-prompt input")!;
    expect(input).toBeTruthy();
    fireEvent.input(input, { target: { value: "Night Drive" } });
    fireEvent.submit(input.closest("form")!);
    await waitFor(() => {
      expect(invokeMock.mock.calls.some(([cmd]) => cmd === "set_project_name")).toBe(true);
    });
  });
});

it("uses authored counts and keeps playback limitations visible beside an editable source", async () => {
  const document = {
    ...makeSnapshot(), authored: {
      project: {
        tracks: [{ id: 5, name: "Author row", placements: [] }],
        buses: [{ id: 7, name: "Room" }],
      },
      playback_gap: { code: "unsupported", message: "Unavailable sample processing" },
    },
  };
  invokeMock.mockImplementation(async cmd => {
    if (cmd === "take_startup_project") return null;
    if (cmd === "scan_plugins") return [];
    return document;
  });
  const root = render(() => <App />);
  expect(await root.findByText("Author row")).toBeVisible();
  expect(root.getByText("1 tracks")).toBeVisible();
  expect(root.getByText("1 buses")).toBeVisible();
  const gap = root.container.querySelector(".clip-warning")!;
  expect(gap).toHaveTextContent("Unavailable sample processing");
  fireEvent.click(gap.querySelector("button")!);
  expect(root.container.querySelector(".dsl-textarea")).toBeVisible();
  panelStore.closeSidebar();
});

it("opens one authored clip editor from the timeline and restores a minimized floating editor", async () => {
  const snapshot = {
    ...makeSnapshot(), authored: {
      project: {
        tracks: [{ id: 12, name: "Keyboard", placements: [{
          id: 7, pass: { start: { bar: 1, beat: 1, subdivision: 0 }, end: { bar: 2, beat: 1, subdivision: 0 } },
          content: { Inline: { id: 14, name: "Solo", content: { Instrument: { instruments: [{
            id: 5, name: "Upper", preset: "Bells", events: [],
          }] } } } },
        }] }],
        buses: [],
      },
      playback_gap: null,
    },
  };
  invokeMock.mockImplementation(async cmd => {
    if (cmd === "take_startup_project") return null;
    if (cmd === "scan_plugins") return [];
    return snapshot;
  });
  const root = render(() => <App />);
  try {
    const placement = await root.findByRole("button", { name: "Solo" });
    fireEvent.dblClick(placement);
    const editor = root.getByRole("region", { name: i18n.t("clipEditor.title") });
    expect(editor.closest(".split-bottom")).not.toBeNull();
    expect(editor).toHaveFocus();
    expect(editor).toHaveTextContent("Upper");
    const space = () => root.container.querySelector(".space-target");
    expect(space()).toHaveTextContent(i18n.t("status.spaceClip", { clip: "Solo" }));
    panelStore.detachPanel("clips");
    panelStore.toggleMinimize("clips");
    fireEvent.keyDown(placement, { key: "Enter" });
    expect(root.getAllByRole("region", { name: i18n.t("clipEditor.title") })).toHaveLength(1);
    expect(root.container.querySelector(".floating-panel-content .clip-editor")).toHaveFocus();
    expect(panelStore.bottomMode()).toBeNull();
    expect(space()).toHaveTextContent(i18n.t("status.spaceClip", { clip: "Solo" }));
    placement.focus();
    expect(space()).toHaveTextContent(i18n.t("status.spaceTimeline"));
  } finally {
    panelStore.closePanel("clips");
    panelStore.closeBottom();
    panelStore.setActiveRegion("timeline");
  }
});

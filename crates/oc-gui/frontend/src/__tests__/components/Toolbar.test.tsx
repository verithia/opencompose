/**
 * Toolbar interaction tests.
 * Tests transport controls, tempo input, and button rendering.
 */
import { describe, it, expect, beforeEach, onTestFinished, vi } from "vitest";
import { render, fireEvent, within } from "@solidjs/testing-library";
import { invokeMock, listenMock, makeSnapshot, makeSavedFile, expectInvoked, TRANSPORT_PLAYING, TRANSPORT_STOPPED, saveDialogMock } from "../setup";
import { mountExternalProjectChanges, terminalEditing } from "../../stores/externalProjectChanges";
import { store } from "../../stores/project";
import { i18n } from "../../stores/i18n";
import { preferencesUi } from "../../stores/preferencesUi";
import { themeStore } from "../../stores/theme";
import { log } from "../../stores/log";
import { Toolbar, saveAsFileDialog } from "../../components/Toolbar";
import {
  automationWriteArmed,
  resetAutomationWriteForTests,
} from "../../stores/automationWrite";

const windowMock = vi.hoisted(() => ({
  setTitle: vi.fn(),
  close: vi.fn(),
  destroy: vi.fn(),
  onCloseRequested: vi.fn(async () => () => {}),
}));
vi.mock("@tauri-apps/api/window", () => ({ getCurrentWindow: () => windowMock }));

beforeEach(async () => {
  preferencesUi.close();
  i18n.setLocale("en");
  themeStore.setTheme("default", "dark");
  resetAutomationWriteForTests();
  invokeMock.mockClear();
  windowMock.setTitle.mockClear();
  invokeMock.mockImplementation(async (cmd: string) => {
    if (cmd === "scan_plugins") return [];
    if (cmd === "get_transport_state") return TRANSPORT_STOPPED();
    if (cmd === "get_undo_state") return { can_undo: false, can_redo: false,    };
    if (cmd === "transport_play") return TRANSPORT_PLAYING();
    if (cmd === "transport_stop") return TRANSPORT_STOPPED();
    if (cmd === "transport_pause") return TRANSPORT_STOPPED();
    return makeSnapshot();
  });
  await store.initProject();
});

describe("Toolbar", () => {
  it("keeps secondary transport controls in a dismissible accessible popover", () => {
    const view = render(() => <Toolbar />);
    expect(view.queryByLabelText(i18n.t("toolbar.countIn"))).toBeNull();
    expect(view.container.querySelector(".record-reason")).toBeNull();
    const trigger = view.getByRole("button", {name:i18n.t("toolbar.transportSettings")});
    fireEvent.click(trigger);
    expect(trigger).toHaveAttribute("aria-expanded", "true");
    // The popover is portalled into the body so the scrolling strip cannot clip it.
    expect(document.body.querySelector(".transport-options-popover")).toBeTruthy();
    expect(within(document.body).getByLabelText(i18n.t("toolbar.clickLevel"))).toBeTruthy();
    fireEvent.keyDown(window, {key:"Escape"});
    expect(document.body.querySelector(".transport-options-popover")).toBeNull();
    expect(document.activeElement).toBe(trigger);
    fireEvent.click(trigger);
    fireEvent.pointerDown(document.body);
    expect(trigger).toHaveAttribute("aria-expanded", "false");
  });
  it("localizes transport options and keeps the primary icon controls visible", () => {
    const view = render(() => <Toolbar />);
    for (const locale of ["en", "zh-Hans", "zh-Hant", "ja", "es"] as const) {
      i18n.setLocale(locale);
      const trigger = view.getByRole("button", {name:i18n.t("toolbar.transportSettings")});
      fireEvent.click(trigger);
      expect(within(document.body).getByLabelText(i18n.t("toolbar.countIn"))).toBeTruthy();
      expect(within(document.body).getByLabelText(i18n.t("toolbar.clickLevel"))).toBeTruthy();
      // stop + play + loop + record + click; automation write moved into the popover.
      expect(view.container.querySelectorAll(".transport-group > button.transport-btn")).toHaveLength(5);
      expect(view.container.querySelector(".transport-btn.loop svg")).toBeTruthy();
      fireEvent.click(trigger);
    }
  });

  it("leaves the wordmark to the timeline gutter", () => {
    const view = render(() => <Toolbar />);
    expect(view.container.querySelector(".brand")).toBeFalsy();
    expect(view.container.querySelector(".daw-toolbar .project-title")).toBeFalsy();
    expect(
      view.container.querySelector(".daw-toolbar")!.hasAttribute("data-tauri-drag-region"),
    ).toBe(true);
  });

  it("blocks the toolbar drag region on the Preferences overlay", () => {
    const view = render(() => <Toolbar />);
    fireEvent.click(view.getByRole("button", { name: i18n.t("toolbar.preferences") }));
    expect(document.querySelector(".preferences-overlay"))
      .toHaveAttribute("data-tauri-drag-region", "false");
  });

  it("offers Save As for an existing project and uses the selected directory", async () => {
    invokeMock.mockResolvedValueOnce({ ...makeSnapshot(), file_path: "/old/project.ocp", dirty: true });
    await store.initProject();
    saveDialogMock.mockResolvedValueOnce("/new/project.ocp");
    invokeMock.mockImplementation(async (cmd: string) => cmd === "save_file" ? makeSavedFile("/new/project.ocp") : makeSnapshot());
    const view = render(() => <Toolbar />);
    fireEvent.click(view.container.querySelector('[aria-label="More file actions"]')!);
    fireEvent.click(within(document.body).getByRole("menuitem", { name: /Save As/ }));
    await vi.waitFor(() => expectInvoked("save_file", { path: "/new/project.ocp" }));
    await vi.waitFor(() => expect(store.filePath()).toBe("/new/project.ocp"));
    expect(saveDialogMock).toHaveBeenLastCalledWith(expect.objectContaining({ defaultPath: "/old/project.ocp" }));
  });

  it("ignores a Save As dialog that belongs to a replaced document", async () => {
    let finish!: (path: string) => void;
    saveDialogMock.mockImplementationOnce(() => new Promise(resolve => { finish = resolve; }));
    const picking = saveAsFileDialog();
    await vi.waitFor(() => expect(finish).toBeDefined());
    invokeMock.mockResolvedValueOnce({ ...makeSnapshot(), file_path: "/new.ocp" });
    await store.initProject();
    finish("/wrong.ocp");
    expect(await picking).toBe(false);
    expect(invokeMock.mock.calls.some(([cmd]) => cmd === "save_file")).toBe(false);
    expect(store.error()).toBeNull();
  });

  it("ignores an older picker even if a second Save As is cancelled", async () => {
    let finish!: (path: string) => void;
    saveDialogMock.mockImplementationOnce(() => new Promise(resolve => { finish = resolve; }));
    const picking = saveAsFileDialog();
    await vi.waitFor(() => expect(finish).toBeDefined());
    saveDialogMock.mockResolvedValueOnce(null);
    expect(await saveAsFileDialog()).toBe(false);
    finish("/wrong.ocp");
    expect(await picking).toBe(false);
    expect(invokeMock.mock.calls.some(([cmd]) => cmd === "save_file")).toBe(false);
  });

  it("cancelling Save As or failing its dialog does not write", async () => {
    saveDialogMock.mockResolvedValueOnce(null);
    expect(await saveAsFileDialog()).toBe(false);
    saveDialogMock.mockRejectedValueOnce(new Error("dialog unavailable"));
    expect(await saveAsFileDialog()).toBe(false);
    expect(store.error()).toContain("dialog unavailable");
    expect(invokeMock.mock.calls.filter(([cmd]) => cmd === "save_file")).toHaveLength(0);
  });

  it("updates the path and window title after Save As", async () => {
    invokeMock.mockResolvedValueOnce({ ...makeSnapshot(), file_path: "/old/project.ocp", dirty: true });
    await store.initProject();
    saveDialogMock.mockResolvedValueOnce("/new/project");
    invokeMock.mockImplementation(async (cmd: string) => cmd === "save_file" ? makeSavedFile("/new/project.ocp") : makeSnapshot());

    expect(await saveAsFileDialog()).toBe(true);

    expectInvoked("save_file", { path: "/new/project.ocp" });
    await vi.waitFor(() => expect(store.filePath()).toBe("/new/project.ocp"));
    expect(store.dirty()).toBe(false);
    await vi.waitFor(() => {
      expect(windowMock.setTitle).toHaveBeenLastCalledWith(expect.stringContaining("project.ocp"));
    });
    expect(windowMock.setTitle).toHaveBeenLastCalledWith(expect.stringContaining("Test Project"));
  });

  it("surfaces a failed Save As write and keeps the project dirty", async () => {
    invokeMock.mockResolvedValueOnce({ ...makeSnapshot(), file_path: "/old/project.ocp", dirty: true });
    await store.initProject();
    saveDialogMock.mockResolvedValueOnce("/new/project.ocp");
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === "save_file") throw new Error("disk full");
      return makeSnapshot();
    });

    expect(await saveAsFileDialog()).toBe(false);

    expect(store.error()).toContain("disk full");
    expect(store.dirty()).toBe(true);
    expect(store.filePath()).toBe("/old/project.ocp");
  });

  it("changes the project time signature from the toolbar editor", async () => {
    const { container } = render(() => <Toolbar />);
    fireEvent.click(container.querySelector(".time-sig-display")!);

    const numerator = container.querySelector(".time-sig-popover input[type='number']") as HTMLInputElement;
    fireEvent.input(numerator, { target: { value: "7" } });
    fireEvent.change(container.querySelector(".time-sig-popover select")!, { target: { value: "8" } });

    const snapshot = makeSnapshot();
    snapshot.project.properties.time_signature = { numerator: 7, denominator: 8 };
    invokeMock.mockResolvedValueOnce(snapshot);
    fireEvent.submit(container.querySelector(".time-sig-popover")!);

    await vi.waitFor(() => {
      expectInvoked("set_time_signature", { numerator: 7, denominator: 8 });
    });
    await vi.waitFor(() => {
      expect(container.querySelector(".time-sig-display")?.textContent).toContain("7/8");
    });
    expect(container.querySelector(".time-sig-popover")).toBeFalsy();
  });

  it("rejects an invalid time signature without invoking the backend", async () => {
    const { container } = render(() => <Toolbar />);
    fireEvent.click(container.querySelector(".time-sig-display")!);

    const numerator = container.querySelector(".time-sig-popover input[type='number']") as HTMLInputElement;
    fireEvent.input(numerator, { target: { value: "0" } });
    fireEvent.submit(container.querySelector(".time-sig-popover")!);

    expect(invokeMock.mock.calls.filter(([cmd]) => cmd === "set_time_signature")).toHaveLength(0);
    expect(container.querySelector(".time-sig-popover")).toBeTruthy();
  });

  it("renders transport buttons (stop + play/pause)", () => {
    const { container } = render(() => <Toolbar />);
    expect(container.querySelector(".daw-toolbar")).toBeTruthy();
    const transportBtns = container.querySelectorAll(".transport-btn");
    expect(transportBtns.length).toBe(6); // stop + play + loop + record + click + settings
  });

  it("arms automation write from the transport settings", () => {
    const { container } = render(() => <Toolbar />);
    fireEvent.click(container.querySelector(".transport-options-toggle")!);
    const arm = document.body.querySelector<HTMLButtonElement>(".automation-write");
    expect(arm).toBeTruthy();
    expect(arm!.getAttribute("aria-label")).toBe(i18n.t("automation.write.arm"));
    expect(arm!.getAttribute("aria-pressed")).toBe("false");

    fireEvent.click(arm!);
    expect(automationWriteArmed()).toBe(true);
    expect(arm!.getAttribute("aria-pressed")).toBe("true");
    expect(arm!.classList.contains("active")).toBe(true);

    fireEvent.click(arm!);
    expect(automationWriteArmed()).toBe(false);
  });

  it("shows play icon when stopped", () => {
    const { container } = render(() => <Toolbar />);
    const playBtn = container.querySelector(".transport-btn.play");
    // Play button contains an SVG icon (triangle path)
    expect(playBtn?.querySelector("svg")).toBeTruthy();
  });

  it("clicking play triggers transport_play", async () => {
    const { container } = render(() => <Toolbar />);
    const playBtn = container.querySelector(".transport-btn.play") as HTMLElement;
    fireEvent.click(playBtn);

    await vi.waitFor(() => {
      expectInvoked("transport_play");
    });
  });

  it("clicking stop triggers transport_stop", async () => {
    const { container } = render(() => <Toolbar />);
    const stopBtn = container.querySelector(".transport-btn.stop") as HTMLElement;
    fireEvent.click(stopBtn);

    await vi.waitFor(() => {
      expectInvoked("transport_stop");
    });
  });

  it("renders tempo input with current value", () => {
    const { container } = render(() => <Toolbar />);
    const tempoInput = container.querySelector(".tempo-input") as HTMLInputElement;
    expect(tempoInput).toBeTruthy();
    expect(parseFloat(tempoInput.value)).toBe(128); // from makeSnapshot
  });

  it("changing tempo triggers set_tempo", async () => {
    const { container } = render(() => <Toolbar />);
    const tempoInput = container.querySelector(".tempo-input") as HTMLInputElement;

    invokeMock.mockResolvedValueOnce(makeSnapshot());
    fireEvent.change(tempoInput, { target: { value: "140" } });

    await vi.waitFor(() => {
      expectInvoked("set_tempo", { tempo: 140 });
    });
  });

  it("displays time signature", () => {
    const { container } = render(() => <Toolbar />);
    const timeSig = container.querySelector(".time-sig-display");
    expect(timeSig?.textContent).toContain("4/4");
  });

  it("displays position in bar:beat:sub format", () => {
    const { container } = render(() => <Toolbar />);
    const posDisplay = container.querySelector(".position-display");
    const musical = posDisplay!.textContent;
    expect(musical).toMatch(/\d+:\d+:\d+/);
    fireEvent.click(posDisplay!);
    expect(posDisplay).toHaveTextContent("00:00");
    fireEvent.click(posDisplay!);
    expect(posDisplay!.textContent).toBe(musical);
  });

  it("leaves the project title to the status bar", () => {
    const { container } = render(() => <Toolbar />);
    expect(container.querySelector(".project-title")).toBeFalsy();
  });

  it("leaves the dirty indicator to the status bar", async () => {
    // Make the project dirty via an operation
    invokeMock.mockResolvedValueOnce({ ...makeSnapshot(), dirty: true });
    await store.addTrack("X", "piano", "grand");

    const { container } = render(() => <Toolbar />);
    expect(container.querySelector(".dirty-indicator")).toBeFalsy();
  });

  it("renders AI toggle button", () => {
    const { container } = render(() => <Toolbar />);
    const text = container.textContent;
    expect(text).toContain("AI");
  });

  it("switches toolbar labels to Simplified Chinese", () => {
    const { baseElement: container } = render(() => <Toolbar />);
    const preferencesBtn = container.querySelector(".preferences-btn") as HTMLButtonElement;

    fireEvent.click(preferencesBtn);
    const localeSelect = container.querySelector(".locale-select") as HTMLSelectElement;

    fireEvent.change(localeSelect, { target: { value: "zh-Hans" } });

    expect(container.querySelector(".preferences-modal")).toBeTruthy();
    expect(container.textContent).toContain("主题");
    expect(container.textContent).toContain("变体");
    expect(container.textContent).toContain("语言");
    expect(container.querySelector('[aria-label="导出混音"]')).toBeTruthy();
  });

  it("keeps theme family, variant, and language controls in preferences", () => {
    const { baseElement: container } = render(() => <Toolbar />);

    expect(container.querySelector(".theme-select")).toBeFalsy();
    expect(container.querySelector(".locale-select")).toBeFalsy();

    const preferencesBtn = container.querySelector(".preferences-btn") as HTMLButtonElement;
    fireEvent.click(preferencesBtn);

    expect(container.querySelector(".preferences-modal .theme-family-select")).toBeTruthy();
    expect(container.querySelector(".preferences-modal .theme-variant-select")).toBeTruthy();
    expect(container.querySelector(".preferences-modal .locale-select")).toBeTruthy();
  });

  it("scopes the preview grid to the selected theme family", async () => {
    const { baseElement: container } = render(() => <Toolbar />);
    const preferencesBtn = container.querySelector(".preferences-btn") as HTMLButtonElement;

    fireEvent.click(preferencesBtn);

    expect(container.querySelectorAll(".theme-preview-card")).toHaveLength(2);
    const card = (label: string) => [...container.querySelectorAll<HTMLButtonElement>(".theme-preview-card")]
      .find((entry) => entry.textContent?.includes(label));
    expect(card("Dark")?.querySelector(".theme-preview-mini")).toBeTruthy();
    expect(card("Prism")).toBeFalsy();

    const familySelect = container.querySelector(".theme-family-select") as HTMLSelectElement;
    fireEvent.change(familySelect, { target: { value: "classic" } });

    await vi.waitFor(() => {
      expect(container.querySelectorAll(".theme-preview-card")).toHaveLength(9);
    });
    expect(card("Prism")?.querySelector(".theme-preview-mini")).toBeTruthy();
  });

  it("updates variant options when the family changes and applies the variant", async () => {
    const { baseElement: container } = render(() => <Toolbar />);
    const preferencesBtn = container.querySelector(".preferences-btn") as HTMLButtonElement;
    fireEvent.click(preferencesBtn);

    const familySelect = container.querySelector(".theme-family-select") as HTMLSelectElement;
    fireEvent.change(familySelect, { target: { value: "catppuccin" } });

    const variantSelect = container.querySelector(".theme-variant-select") as HTMLSelectElement;
    await vi.waitFor(() => {
      expect(Array.from(variantSelect.options).map((option) => option.value)).toEqual([
        "latte",
        "frappe",
        "macchiato",
        "mocha",
      ]);
    });
    expect(themeStore.id()).toBe("catppuccin/latte");

    fireEvent.change(variantSelect, { target: { value: "mocha" } });

    expect(themeStore.id()).toBe("catppuccin/mocha");
    expect(themeStore.cssTheme()).toBe("catppuccin-mocha");
    expect(document.documentElement.dataset.theme).toBe("catppuccin-mocha");
    expect([...container.querySelectorAll(".theme-preview-card")].find((entry) => entry.textContent?.includes("Mocha"))?.classList.contains("active")).toBe(true);
    expect([...container.querySelectorAll(".theme-preview-card")].find((entry) => entry.textContent?.includes("Latte"))?.classList.contains("active")).toBe(false);
  });

  it("selection from the preview grid updates the active variant", async () => {
    const { baseElement: container } = render(() => <Toolbar />);
    const preferencesBtn = container.querySelector(".preferences-btn") as HTMLButtonElement;
    fireEvent.click(preferencesBtn);

    const familySelect = container.querySelector(".theme-family-select") as HTMLSelectElement;
    fireEvent.change(familySelect, { target: { value: "classic" } });

    const prism = await vi.waitFor(() => {
      const card = [...container.querySelectorAll<HTMLButtonElement>(".theme-preview-card")]
        .find((entry) => entry.textContent?.includes("Prism"));
      expect(card).toBeTruthy();
      return card!;
    });
    fireEvent.click(prism);

    expect(themeStore.id()).toBe("classic/prism");
    expect(document.documentElement.dataset.theme).toBe("prism");
    expect(prism.classList.contains("active")).toBe(true);
  });

  it("shows shortcut keymapping in preferences", () => {
    const { baseElement: container } = render(() => <Toolbar />);
    const preferencesBtn = container.querySelector(".preferences-btn") as HTMLButtonElement;

    fireEvent.click(preferencesBtn);
    fireEvent.click(container.querySelector('[data-page="keymap"]') as HTMLElement);

    expect(container.querySelector(".shortcut-table")).toBeTruthy();
    expect(container.textContent).toContain("Space");
    expect(container.textContent).toContain("Cmd/Ctrl+S");
    expect(container.textContent).toContain("Piano Roll");
  });

  it("renders new/open/save file buttons", () => {
    const { baseElement: container } = render(() => <Toolbar />);
    const toolbarBtns = container.querySelectorAll(".toolbar-btn");
    // Should have at least: new, open, save, render, AI = 5+
    expect(toolbarBtns.length).toBeGreaterThanOrEqual(5);
  });

  it("dismisses preferences on an outside pointerdown", () => {
    const { baseElement: container } = render(() => <Toolbar />);
    fireEvent.click(container.querySelector(".preferences-btn") as HTMLElement);
    expect(container.querySelector(".preferences-modal")).toBeTruthy();

    fireEvent.pointerDown(container.querySelector(".preferences-overlay") as HTMLElement);
    expect(container.querySelector(".preferences-modal")).toBeFalsy();
  });

  it("keeps preferences open for clicks inside it and on the tooltip layer", () => {
    const { baseElement: container } = render(() => <Toolbar />);
    fireEvent.click(container.querySelector(".preferences-btn") as HTMLElement);
    const modal = container.querySelector(".preferences-modal") as HTMLElement;
    expect(modal).toBeTruthy();

    fireEvent.pointerDown(modal.querySelector("select") as HTMLElement);
    expect(container.querySelector(".preferences-modal")).toBeTruthy();

    const tooltip = document.createElement("div");
    tooltip.className = "oc-tooltip";
    document.body.appendChild(tooltip);
    fireEvent.pointerDown(tooltip);
    expect(container.querySelector(".preferences-modal")).toBeTruthy();
    tooltip.remove();
  });

  it("keeps the export and MIDI actions as compact icon buttons", () => {
    const { baseElement: container } = render(() => <Toolbar />);
    for (const selector of [".render-btn", ".midi-toolbar-import", ".midi-toolbar-export"]) {
      expect(container.querySelector(selector)).toBeTruthy();
    }
    // The compact icon actions carry no text label; their names come from
    // aria-label and tooltips. Preferences and Browse name themselves.
    for (const selector of [".render-btn", ".playthrough-btn", ".midi-toolbar-import", ".midi-toolbar-export", ".dsl-btn"]) {
      expect(container.querySelector(`${selector} .toolbar-btn-label`)).toBeFalsy();
    }
    expect(container.querySelector(".preferences-btn .toolbar-btn-label")).toBeTruthy();
    expect(container.querySelector(".browse-btn .toolbar-btn-label")).toBeTruthy();
  });

  it("keeps the workspace switch, Save As, recovery and the MIDI import/export in the file menu", () => {
    const { baseElement: container } = render(() => <Toolbar />);
    const trigger = container.querySelector<HTMLButtonElement>('[aria-label="More file actions"]')!;
    fireEvent.click(trigger);
    const menu = within(container).getByRole("menu");
    expect(menu.closest(".toolbar-scroll")).toBeNull();
    expect(document.activeElement).toBe(menu.querySelector('[role="menuitem"]'));
    fireEvent.keyDown(window, { key: "Escape" });
    expect(document.activeElement).toBe(trigger);
    expect(trigger).toHaveAttribute("aria-expanded", "false");
    fireEvent.click(trigger);
    const items = [...container.querySelectorAll(".toolbar-menu-item")].map((item) => item.textContent?.trim());
    expect(items).toEqual([
      "Switch workspace…",
      "Save As…Cmd/Ctrl+Shift+S",
      "Move Project…",
      "Recover autosave…",
      "Import MIDI…",
      "Import Aligned Stems…",
      "Export MIDI…",
      "Export audio…Cmd/Ctrl+E",
      "Record project playthrough…",
    ]);
  });

  it("gives every icon action a distinct accessible name", () => {
    const { baseElement: container } = render(() => <Toolbar />);
    const names = [
      ".render-btn",
      ".playthrough-btn",
      ".midi-toolbar-import",
      ".midi-toolbar-export",
      ".dsl-btn",
      ".ai-btn",
      ".preferences-btn",
    ].map((selector) => container.querySelector(selector)!.getAttribute("aria-label"));
    expect(new Set(names).size).toBe(names.length);
  });

  it("exports diagnostics through the save dialog and reports the archive path", async () => {
    log.error("render", "boom");
    saveDialogMock.mockResolvedValueOnce("/tmp/opencompose-diagnostics-test.tar.gz");
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === "export_diagnostics") return "/tmp/opencompose-diagnostics-test.tar.gz";
      if (cmd === "scan_plugins") return [];
      return makeSnapshot();
    });
    const { baseElement: container } = render(() => <Toolbar />);
    fireEvent.click(container.querySelector(".preferences-btn") as HTMLElement);
    fireEvent.click(container.querySelector('[data-page="help"]') as HTMLElement);
    fireEvent.click(container.querySelector(".diagnostics-btn") as HTMLElement);

    await vi.waitFor(() => expectInvoked("export_diagnostics"));
    const call = invokeMock.mock.calls.filter(([cmd]) => cmd === "export_diagnostics").at(-1)!;
    const args = call[1] as { dest: string; logs: { level: string; message: string }[] };
    expect(args.dest).toBe("/tmp/opencompose-diagnostics-test.tar.gz");
    expect(args.logs.some((entry) => entry.level === "error" && entry.message === "boom")).toBe(true);
    expect(await within(container).findByText(/Diagnostics saved to \/tmp\/opencompose-diagnostics-test\.tar\.gz/)).toBeTruthy();
    await vi.waitFor(() =>
      expectInvoked("reveal_diagnostics", { path: "/tmp/opencompose-diagnostics-test.tar.gz" }),
    );
  });

  it("closes preferences on Escape and restores focus to its button", async () => {
    const { baseElement: container } = render(() => <Toolbar />);
    const button = container.querySelector(".preferences-btn") as HTMLButtonElement;
    fireEvent.click(button);
    const select = container.querySelector(".preferences-modal select") as HTMLSelectElement;
    select.focus();
    expect(container.querySelector(".preferences-modal")).toBeTruthy();

    fireEvent.keyDown(document.body, { key: "Escape" });
    expect(container.querySelector(".preferences-modal")).toBeFalsy();
    await vi.waitFor(() => expect(document.activeElement).toBe(button));
  });
});

describe("authored transport clock", () => {
  function clips(revision = 7, tempo = 128) {
    const snap = makeSnapshot();
    snap.project.properties.tempo = tempo;
    return {
      ...snap, revision, document_start: 4, content_epoch: revision + 3, save_epoch: 2,
      dsl_source: '@project "Set" | tempo: ' + tempo + ' // keep',
      authored: {
        project: { tracks: [{ id: 1, name: "Keys", placements: [{ id: 10 }, { id: 11 }] }],
          buses: [], clips: [], presets: [] },
        playback_gap: null,
      },
    };
  }

  async function open(snap = clips()) {
    invokeMock.mockResolvedValueOnce(snap);
    await store.initProject();
    const { container } = render(() => <Toolbar />);
    return {
      tempo: container.querySelector<HTMLInputElement>(".tempo-input")!,
      meter: container.querySelector<HTMLButtonElement>(".time-sig-display")!,
      form: () => container.querySelector<HTMLFormElement>(".time-sig-popover"),
    };
  }

  const edits = () => invokeMock.mock.calls.filter(([cmd]) =>
    ["clip_clock", "set_tempo", "set_time_signature"].includes(cmd));

  async function admission() {
    listenMock.mockClear();
    onTestFinished(mountExternalProjectChanges(Promise.resolve()));
    await Promise.resolve();
    const check = listenMock.mock.calls.find(([event]) => event === "terminal_edit_check")![1];
    let id = 0;
    return (accept: boolean) => {
      const { revision, content_epoch, document_start } = store.clockTarget();
      const stamp = { revision, content_epoch, document_start };
      const reply = "terminal-ready-" + (++id).toString(16).padStart(64, "0");
      let finish!: () => void;
      if (accept) invokeMock.mockImplementationOnce(() => new Promise(resolve => { finish = () => resolve(stamp); }));
      else invokeMock.mockResolvedValueOnce(null);
      check({ payload: { ...stamp, reply } });
      expect(invokeMock).toHaveBeenCalledWith("terminal_edit_answer", { reply, accept });
      return async () => {
        finish();
        await vi.waitFor(() => expect(terminalEditing()).toBe(false));
      };
    };
  }

  it("keeps an authored clock draft until Escape or blur, then locks only editing for the writer", async () => {
    const { tempo, meter, form } = await open();
    const check = await admission();
    tempo.focus();
    check(false);
    tempo.blur();
    await check(true)();
    tempo.focus();
    fireEvent.input(tempo, { target: { value: "123" } });
    check(false);
    expect(tempo).toHaveValue(123);
    fireEvent.keyDown(tempo, { key: "Escape" });
    fireEvent.click(meter);
    check(false);
    fireEvent.keyDown(form()!, { key: "Escape" });
    const release = check(true);
    expect(tempo.readOnly).toBe(true);
    fireEvent.input(tempo, { target: { value: "122" } });
    expect(tempo).toHaveValue(128);
    expect(meter).toHaveAttribute("aria-disabled", "true");
    fireEvent.click(meter);
    expect(form()).toBeNull();
    expect(document.querySelector(".transport-btn.stop")).toBeEnabled();
    await release();
    expect(tempo.readOnly).toBe(false);
    expect(meter).toHaveAttribute("aria-disabled", "false");
  });

  it.each([true, false])("reserves fresh tempo input after a focused publication (replace=%s)", async replace => {
    const { tempo } = await open();
    const check = await admission();
    tempo.focus();
    fireEvent.input(tempo, { target: { value: "117" } });
    const document_start = replace ? 8 : 4;
    expect(store.applyExternalSnapshot({ ...clips(8), document_start }, replace)).toBe(true);
    expect(tempo).toHaveFocus();
    expect(tempo).toHaveValue(128);
    fireEvent.input(tempo, { target: { value: "999" } });
    check(false);
    invokeMock.mockResolvedValueOnce({ ...clips(9, 999), document_start });
    fireEvent.keyDown(tempo, { key: "Enter" });
    expect(edits()).toEqual([["clip_clock", { request: {
      document_start, revision: 8, content_epoch: 11, save_epoch: 2, edit: { kind: "tempo", tempo: 999 },
    } }]]);
    await vi.waitFor(() => expect(tempo).toHaveValue(999));
    await check(true)();
  });

  it.each([true, false])("keeps a delayed tempo blur on its original target (replace=%s)", async replace => {
    const { tempo } = await open();
    tempo.focus();
    fireEvent.input(tempo, { target: { value: "117" } });
    expect(store.applyExternalSnapshot({ ...clips(8), document_start: replace ? 8 : 4 }, replace)).toBe(true);
    // A late browser commit without another input event cannot own the new score.
    tempo.value = "117";
    tempo.blur();
    expect(edits()).toEqual([]);
    expect(tempo).toHaveValue(128);
  });

  it("protects local clock submissions until they finish or fail", async () => {
    const { tempo, meter, form } = await open();
    const check = await admission();
    let publish!: () => void;
    invokeMock.mockImplementationOnce(() => new Promise(resolve => { publish = () => resolve(clips(8, 131)); }));
    tempo.focus();
    fireEvent.input(tempo, { target: { value: "131" } });
    fireEvent.keyDown(tempo, { key: "Enter" });
    check(false);
    publish();
    await vi.waitFor(() => expect(tempo.readOnly).toBe(false));
    await check(true)();
    fireEvent.click(meter);
    fireEvent.input(form()!.querySelector("input")!, { target: { value: "7" } });
    check(false);
    invokeMock.mockRejectedValueOnce({ message: "unavailable" });
    fireEvent.submit(form()!);
    check(false);
    await vi.waitFor(() => expect(store.error()).toContain("unavailable"));
    await check(true)();
    expect(edits()).toHaveLength(2);
  });

  it("leaves score clock controls alone during a terminal edit", async () => {
    invokeMock.mockResolvedValueOnce({ ...clips(), authored: null });
    await store.initProject();
    const { container } = render(() => <Toolbar />);
    const check = await admission();
    const tempo = container.querySelector<HTMLInputElement>(".tempo-input")!;
    tempo.focus();
    const release = check(true);
    expect(tempo.readOnly).toBe(false);
    fireEvent.click(container.querySelector(".time-sig-display")!);
    expect(container.querySelector(".time-sig-popover")).toBeVisible();
    await release();
  });

  it("submits one stamped edit on Enter, then uses the next revision for the meter", async () => {
    const { tempo, meter, form } = await open();
    store.setSelectedPlacementId(11);
    const selected = { clip: 2, placement: 11, part: 3, name: "Hats", output: "out2" };
    store.setSelectedClipPart(selected);
    tempo.focus();
    fireEvent.input(tempo, { target: { value: "135.5" } });
    const nextTempo = clips(8, 135.5);
    const before = store.dslSource();
    const unchanged = (length: number) => ({ length, changed: [] });
    const empty = unchanged(0);
    invokeMock.mockResolvedValueOnce({
      ...nextTempo,
      dsl_source: "135.5",
      project: { ...nextTempo.project, presets: [] },
      authored: { ...nextTempo.authored, project: { ...nextTempo.authored.project, tracks: [] } },
      edit_patch: {
        base: { document_start: 4, revision: 7, content_epoch: 10, save_epoch: 2 },
        prefix: before.indexOf("128"), suffix: " // keep".length, audio: empty, audio_clips: [],
        authored: { tracks: unchanged(1), definitions: empty, presets: empty, buses: empty },
        score: { tracks: empty, definitions: empty, presets: unchanged(1), buses: empty },
      },
    });
    fireEvent.keyDown(tempo, { key: "Enter" });
    await vi.waitFor(() => expect(tempo.value).toBe("135.5"));
    expect(store.dslSource()).toContain("135.5 // keep");
    fireEvent.click(meter);
    const numerator = form()!.querySelector("input")!;
    expect(document.activeElement).toBe(numerator);
    fireEvent.input(numerator, { target: { value: "3.5" } });
    expect(form()!.querySelector("button")).toBeDisabled();
    fireEvent.input(numerator, { target: { value: "3" } });
    const next = clips(9, 135.5);
    next.project.properties.time_signature = { numerator: 3, denominator: 4 };
    next.dsl_source += "\n  time_signature: 3/4";
    invokeMock.mockResolvedValueOnce(next);
    fireEvent.submit(form()!);
    await vi.waitFor(() => expect(meter.textContent).toBe("3/4"));
    expect(store.selectedPlacementId()).toBe(11);
    expect(store.selectedClipPart()).toEqual(selected);
    expect(edits()).toEqual([
      ["clip_clock", { request: { document_start: 4, revision: 7, content_epoch: 10, save_epoch: 2,
        edit: { kind: "tempo", tempo: 135.5 } } }],
      ["clip_clock", { request: { document_start: 4, revision: 8, content_epoch: 11, save_epoch: 2,
        edit: { kind: "meter", numerator: 3, denominator: 4 } } }],
    ]);
  });

  it("keeps a surviving placement selected when a source rewrite reorders the row", async () => {
    await open();
    store.setSelectedPlacementId(11);
    const reordered = clips(8);
    reordered.dsl_source += "\n// reordered";
    reordered.authored.project.tracks[0].placements.reverse();
    expect(store.applyExternalSnapshot(reordered)).toBe(true);
    expect(store.selectedPlacementId()).toBe(11);

    const removed = clips(9);
    removed.dsl_source += "\n// removed";
    removed.authored.project.tracks[0].placements.pop();
    expect(store.applyExternalSnapshot(removed)).toBe(true);
    expect(store.selectedPlacementId()).toBe(null);
  });

  it("shows the effective mapped values and explains why they must be changed in source", async () => {
    const snap = clips();
    const position = { bar: 1, beat: 1, subdivision: 0 };
    snap.project.properties.tempo_map = [{ position, bpm: 91 }];
    snap.project.properties.time_sig_map = [{ position, numerator: 3, denominator: 8 }];
    const { tempo, meter, form } = await open(snap);
    expect(tempo.value).toBe("91");
    expect(tempo.readOnly).toBe(true);
    expect(meter.textContent).toBe("3/8");
    expect(meter).toHaveAttribute("aria-disabled", "true");
    for (const locale of ["en", "zh-Hans", "zh-Hant", "es", "ja"] as const) {
      i18n.setLocale(locale);
      expect(tempo.title).toBe(i18n.t("toolbar.clockMapped"));
      expect(meter.title).toBe(i18n.t("toolbar.clockMapped"));
    }
    fireEvent.click(meter);
    expect(form()).toBeNull();
    fireEvent.change(tempo, { target: { value: "100" } });
    expect(tempo.value).toBe("91");
    expect(edits()).toEqual([]);
  });

  it("cancels keyboard drafts and restores committed values after invalid or refused input", async () => {
    const { tempo, meter, form } = await open();
    fireEvent.click(meter);
    fireEvent.keyDown(form()!.querySelector("input")!, { key: "Escape" });
    expect(document.activeElement).toBe(meter);
    tempo.focus();
    fireEvent.input(tempo, { target: { value: "121" } });
    fireEvent.keyDown(tempo, { key: "Escape" });
    expect(tempo.value).toBe("128");
    fireEvent.change(tempo, { target: { value: "1000" } });
    expect(tempo.value).toBe("128");
    expect(store.error()).toContain("999");
    expect(edits()).toEqual([]);
    invokeMock.mockRejectedValueOnce({ code: "invalid", message: "Invalid beat" });
    fireEvent.change(tempo, { target: { value: "120" } });
    await vi.waitFor(() => expect(store.error()).toContain("Invalid beat"));
    expect(tempo.value).toBe("128");
    expect(store.dslSource()).toBe(clips().dsl_source);
    expect(edits()).toHaveLength(1);
  });

  it("closes drafts on document changes and refuses a target captured before a save", async () => {
    const { tempo, meter, form } = await open();
    fireEvent.click(meter);
    store.editDraft("pending");
    expect(form()).toBeNull();
    expect(tempo.title).toBe(i18n.t("toolbar.clockDraft"));
    store.editDraft(store.dslSource());
    expect(tempo.readOnly).toBe(false);
    const target = store.clockTarget();
    store.applyExternalSnapshot({ ...clips(), save_epoch: 3 });
    await store.setTempo(100, target);
    expect(store.error()).toBe(i18n.t("toolbar.clockStale"));
    expect(edits()).toEqual([]);
  });

  it("ignores a reply for a replaced document even at the same revision", async () => {
    const { tempo, meter } = await open();
    let resolve!: (snap: ReturnType<typeof clips>) => void;
    const reply = new Promise<ReturnType<typeof clips>>(done => { resolve = done; });
    invokeMock.mockReturnValueOnce(reply);
    fireEvent.change(tempo, { target: { value: "130" } });
    expect(meter).toHaveAttribute("aria-disabled", "true");
    invokeMock.mockResolvedValueOnce({ ...clips(7, 90), document_start: 6 });
    await store.initProject();
    resolve(clips(8, 130));
    await reply;
    expect(tempo.value).toBe("90");
    expect(tempo.readOnly).toBe(false);
    expect(store.error()).toBeNull();
  });
});

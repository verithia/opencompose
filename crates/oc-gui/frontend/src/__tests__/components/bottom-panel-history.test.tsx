/**
 * History opened over the clip editor covers it instead of remounting it, and
 * repeated switches read the history and its size once.
 */
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { render, waitFor } from "@solidjs/testing-library";
import { onCleanup } from "solid-js";
import { invokeMock, makeSnapshot } from "../setup";
import App from "../../App";
import { panelStore } from "../../stores/panels";
import { i18n } from "../../stores/i18n";

const editor = vi.hoisted(() => ({ mounts: 0, cleanups: 0 }));
vi.mock("../../components/ClipEditor", () => ({
  ClipEditor: () => {
    editor.mounts += 1;
    onCleanup(() => { editor.cleanups += 1; });
    return <section class="clip-editor" aria-label="Clip editor stub" />;
  },
}));

const snapshot = {
  ...makeSnapshot(),
  authored: { project: { tracks: [], buses: [] }, playback_gap: null },
};
const page = {
  entries: [{
    index: 1, id: 11, changes: { changes: [{ kind: "tempo", from: 120, to: 128 }], more: 0 },
    cause: "edit", author: { kind: "person" }, scopes: ["transport"], timestamp: 1, applied: true,
  }],
  total: 1, applied: 1, journaled: true,
};
const calls = (command: string) => invokeMock.mock.calls.filter(([name]) => name === command).length;

beforeEach(() => {
  vi.clearAllMocks();
  editor.mounts = 0;
  editor.cleanups = 0;
  invokeMock.mockImplementation(async (cmd: string) => {
    if (cmd === "take_startup_project") return null;
    if (cmd === "scan_plugins") return [];
    if (cmd === "get_undo_state") return { can_undo: true, can_redo: false };
    if (cmd === "history_page") return page;
    if (cmd === "history_info") return { total: 1, applied: 1, journaled: true, bytes: 4096 };
    return snapshot;
  });
});

afterEach(() => { panelStore.closeBottom(); });

it("keeps the clip editor mounted under History and reads the history once", async () => {
  const root = render(() => <App />);
  await waitFor(() => expect(root.container.querySelector(".clip-empty, .timeline-panel")).not.toBeNull());
  panelStore.openBottom("clips");
  await waitFor(() => expect(editor.mounts).toBe(1));
  const stub = root.getByLabelText("Clip editor stub");
  await waitFor(() => expect(calls("history_info")).toBeGreaterThan(0));
  const infoBefore = calls("history_info");

  for (let round = 0; round < 3; round++) {
    panelStore.openBottom("history");
    const history = await root.findByRole("region", { name: i18n.t("history.title") });
    await waitFor(() => expect(history.querySelector("[data-level='1']")).not.toBeNull());
    // The editor is still the same element, covered and out of reach.
    expect(root.getByLabelText("Clip editor stub")).toBe(stub);
    const kept = stub.closest(".bottom-kept-editor")!;
    expect(kept).toHaveClass("covered");
    expect((kept as HTMLElement & { inert?: boolean }).inert).toBe(true);
    panelStore.openBottom("clips");
    await waitFor(() => expect(root.queryByRole("region", { name: i18n.t("history.title") })).toBeNull());
    expect(stub.closest(".bottom-kept-editor")).not.toHaveClass("covered");
    expect((kept as HTMLElement & { inert?: boolean }).inert).toBe(false);
  }

  expect(editor.mounts).toBe(1);
  expect(editor.cleanups).toBe(0);
  expect(calls("history_page")).toBe(1);
  expect(calls("history_info")).toBe(infoBefore);
});

it("opens History from another panel without mounting the clip editor", async () => {
  const root = render(() => <App />);
  await waitFor(() => expect(root.container.querySelector(".timeline-panel")).not.toBeNull());
  panelStore.openBottom("mixer");
  panelStore.openBottom("history");
  await root.findByRole("region", { name: i18n.t("history.title") });
  expect(editor.mounts).toBe(0);
  panelStore.openBottom("clips");
  await waitFor(() => expect(editor.mounts).toBe(1));
  panelStore.openBottom("mixer");
  await waitFor(() => expect(editor.cleanups).toBe(1));
});

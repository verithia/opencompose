import { cleanup, fireEvent, render, screen, waitFor, within } from "@solidjs/testing-library";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { OpenedClips } from "../../components/OpenedClips";
import { ContextMenuLayer, closeContextMenu } from "../../components/ContextMenu";
import { holdDocumentWrite } from "../../stores/documentAdmission";
import { i18n } from "../../stores/i18n";
import { store } from "../../stores/project";
import { projectClock } from "../../utils/projectClock";
import { invokeMock, makeSnapshot } from "../setup";

const clip = (id: number, name: string) => ({ id, name, authored_length: { num: 4, den: 1 },
  content: { Instrument: { instruments: [] } } });
const clips = [clip(3, "Dawn"), clip(4, "Wind"), clip(5, "Moss")];
const at = (bar: number) => ({ bar, beat: 1, subdivision: 0 });
const placements = clips.map((entry, index) => ({ id: 10 + index,
  pass: { start: at(index + 1), end: at(index + 2) }, content: { Shared: { id: entry.id, name: entry.name } } }));

beforeEach(async () => {
  i18n.setLocale("en");
  invokeMock.mockReset();
  invokeMock.mockImplementation(async command => {
    if (command === "get_project") return { ...makeSnapshot(), revision: 1, document_start: 1, save_epoch: 1, content_epoch: 1,
      authored: { project: { tracks: [{ id: 9, name: "Keys", placements }], clips, buses: [], presets: [] }, playback_gap: null } };
    if (command === "get_undo_state") return { can_undo: true, can_redo: false };
    if (command === "list_recoveries") return [];
    throw new Error(`Unexpected command ${command}`);
  });
  await store.initProject();
});

afterEach(() => { closeContextMenu(); cleanup(); });

it("closes entries without a backend call or history change and focuses the most recently used survivor", () => {
  // Open in tab order Dawn, Wind, Moss, then return to Dawn: recency is Dawn, Moss, Wind.
  for (const id of [10, 11, 12, 10]) expect(store.selectPlacement(id)).toBe(true);
  const reveal = vi.fn();
  render(() => <div class="clip-editor" tabIndex={-1}>
    <OpenedClips clock={projectClock(store.project.properties)} reveal={reveal} showInEditor={vi.fn()} />
  </div>);
  const tabs = within(screen.getByRole("region", { name: "Opened clips" }));
  const entry = (name: string) => tabs.getByRole("button", { name });
  const order = () => [...document.querySelectorAll("[data-clip-id]")].map(button => button.getAttribute("aria-label"));
  expect(order()).toEqual(["Dawn", "Wind", "Moss"]);
  invokeMock.mockClear();
  const history = store.undoState();
  const revision = store.documentRevision();
  const source = store.dslSource();

  entry("Dawn").focus();
  fireEvent.click(tabs.getByRole("button", { name: "Close Dawn" }));
  // Moss was used after Wind, so focus skips the neighbouring entry.
  expect(entry("Moss")).toHaveFocus();
  expect(store.activeOpenedClip()).toBe(5);
  expect(store.selectedPlacementId()).toBe(12);
  expect(reveal).toHaveBeenLastCalledWith(12);

  fireEvent.click(tabs.getByRole("button", { name: "Close Wind" }));
  expect(entry("Moss")).toHaveFocus();
  expect(store.activeOpenedClip()).toBe(5);
  expect(order()).toEqual(["Moss"]);

  fireEvent.click(tabs.getByRole("button", { name: "Close Moss" }));
  expect(document.activeElement).toBe(document.querySelector(".clip-editor"));
  expect(store.openedClips()).toEqual([]);
  expect(store.selectedPlacementId()).toBeNull();

  expect(invokeMock).not.toHaveBeenCalled();
  expect(store.undoState()).toEqual(history);
  expect(store.documentRevision()).toBe(revision);
  expect(store.dslSource()).toBe(source);
  expect(store.authoredRows()[0].placements.map(use => use.id)).toEqual([10, 11, 12]);
});

it("targets the exact tab on right-click, restores keyboard focus, and closes tabs without editing", async () => {
  for (const id of [10, 11, 12, 10]) expect(store.selectPlacement(id)).toBe(true);
  const reveal = vi.fn(), showInEditor = vi.fn();
  render(() => <><OpenedClips clock={projectClock(store.project.properties)} reveal={reveal} showInEditor={showInEditor} /><ContextMenuLayer /></>);
  const wind = screen.getByRole("button", { name: "Wind" });
  const moss = screen.getByRole("button", { name: "Moss" });
  const revision = store.documentRevision();
  invokeMock.mockClear();

  fireEvent.contextMenu(wind.closest(".ce-open-row")!, { button: 2 });
  expect(store.activeOpenedClip()).toBe(3);
  await waitFor(() => expect(screen.getByRole("menu", { name: "Options for Wind" })).toHaveFocus());
  fireEvent.keyDown(screen.getByRole("menu"), { key: "Escape" });
  expect(wind).toHaveFocus();

  fireEvent.keyDown(wind, { key: "ContextMenu" });
  fireEvent.click(screen.getByRole("menuitem", { name: "Show in Clip Editor" }));
  expect(store.selectedPlacementId()).toBe(11);
  expect(reveal).toHaveBeenLastCalledWith(11);
  expect(showInEditor).toHaveBeenCalledOnce();

  const closeMoss = screen.getByRole("button", { name: "Close Moss" });
  const platform = vi.spyOn(navigator, "userAgent", "get").mockReturnValue("Macintosh");
  try {
    fireEvent.click(within(moss).getByText("Moss"), { button: 0, ctrlKey: true });
    fireEvent.click(closeMoss, { button: 0, ctrlKey: true });
    expect(store.activeOpenedClip()).toBe(4);
    expect(moss).toBeVisible();
    fireEvent.contextMenu(closeMoss.querySelector("path")!, { button: 0, ctrlKey: true });
  } finally { platform.mockRestore(); }
  fireEvent.click(screen.getByRole("menuitem", { name: "Close Moss" }));
  expect(store.activeOpenedClip()).toBe(4);
  expect(screen.queryByRole("button", { name: "Moss" })).toBeNull();

  expect(store.documentRevision()).toBe(revision);
  expect(invokeMock).not.toHaveBeenCalled();
});

it("keeps opened-clip keyboard navigation on the active tab while a write disables its siblings", () => {
  for (const id of [10, 11, 12, 10]) expect(store.selectPlacement(id)).toBe(true);
  const reveal = vi.fn();
  render(() => <OpenedClips clock={projectClock(store.project.properties)} reveal={reveal} />);
  const dawn = screen.getByRole("button", { name: "Dawn" });
  const wind = screen.getByRole("button", { name: "Wind" });
  dawn.focus();
  const release = holdDocumentWrite(() => true, "clip");
  try {
    expect(wind).toBeDisabled();
    for (const key of ["ArrowDown", "ArrowUp", "End"]) fireEvent.keyDown(dawn, { key });
    expect(store.activeOpenedClip()).toBe(3);
    expect(store.selectedPlacementId()).toBe(10);
    expect(dawn).toHaveFocus();
    expect(reveal).not.toHaveBeenCalled();
  } finally { release(); }

  expect(wind).toBeEnabled();
  fireEvent.keyDown(dawn, { key: "ArrowDown" });
  expect(store.selectedPlacementId()).toBe(11);
  expect(wind).toHaveFocus();
  expect(reveal).toHaveBeenCalledExactlyOnceWith(11);
});

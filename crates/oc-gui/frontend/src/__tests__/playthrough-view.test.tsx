import { afterEach, expect, it, vi } from "vitest";
import { invokeMock, makeSnapshot, TRANSPORT_STOPPED } from "./setup";
import { store } from "../stores/project";
import { mountPlaythrough } from "../PlaythroughView";
import { recordingOrigin, recordingScale } from "../utils/playheadFollow";
import { loadPeaks, resetPeaks } from "../stores/audioPeaks";

afterEach(() => {
  delete window.__ocPresent;
  store.adoptTransport(TRANSPORT_STOPPED());
  resetPeaks();
  vi.restoreAllMocks();
});

it("holds the arrangement, follows at two thirds, then shows the end, independent of seek order", () => {
  expect(recordingScale(900, 120, 60)).toBe(7.5);
  expect(recordingScale(900, 240, 120)).toBe(15);
  for (const fps of [15, 24, 30, 60]) {
    for (const second of [120, 0, 20, 35, 110, 90, 15, 115]) {
      const frame = Math.round(fps * second);
      const cursor = frame / fps * 30;
      const left = recordingOrigin(cursor, 3600, 900);
      expect(cursor - left).toBe(second <= 20 ? cursor : second >= 110 ? cursor - 2700 : 600);
    }
  }
  expect(recordingOrigin(350, 350, 900)).toBe(0);
});

it("does not mix a newer arrangement with earlier audio", async () => {
  invokeMock.mockResolvedValueOnce({ ...makeSnapshot(), content_epoch: 3 });
  const root = document.createElement("div");
  await mountPlaythrough(root, { duration: 100, content_epoch: 2, tracks: 0 });
  expect(window.__ocPresent?.(0)).toBe("changed");
  expect(root.childElementCount).toBe(0);
});

it("captures the editor rows and clock without starting the audio device or seeking the editor", async () => {
  const root = document.createElement("div");
  document.body.append(root);
  const snapshot = makeSnapshot();
  const position = { bar: 2, beat: 1, subdivision: 0 };
  Object.assign(snapshot.project.properties, {
    tempo: 120, tempo_map: [{ position, bpm: 60 }],
    time_sig_map: [{ position, numerator: 3, denominator: 4 }],
  });
  const doc = { tracks: [{ id: 1, name: "海潮", placements: [] }], clips: [], buses: [] };
  let finish!: () => void;
  const waiting = new Promise<null>(resolve => { finish = () => resolve(null); });
  invokeMock.mockClear();
  invokeMock.mockImplementation(async cmd => {
    if (cmd === "get_project") return { ...snapshot, content_epoch: 1, authored: { project: doc, playback_gap: null } };
    if (cmd === "get_undo_state") return { can_undo: false, can_redo: false };
    if (cmd === "audio_clip_peaks") return waiting;
    throw new Error("Unexpected command " + cmd);
  });
  const fonts = Object.getOwnPropertyDescriptor(document, "fonts");
  Object.defineProperty(document, "fonts", { configurable: true, value: { ready: Promise.resolve(), status: "loaded" } });
  vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(700);
  vi.spyOn(HTMLElement.prototype, "clientWidth", "get").mockReturnValue(1280);
  let dispose;
  try {
    dispose = await mountPlaythrough(root, { duration: 90, content_epoch: 1, tracks: 1 });
    expect(root.querySelector(".clip-row")?.textContent).toContain("海潮");
    const frame = window.__ocPresent!;
    expect(frame(0)).toBe("ready");
    expect(frame(-1)).toBe("failed");
    expect(frame(91)).toBe("failed");
    // No usable layout in a hidden/zero-size viewport: capture the whole view.
    expect(frame(0, true)).toBe("ready");
    const viewport = root.querySelector<HTMLElement>(".clip-scroll")!;
    const bounds = (selector: string, box: Partial<DOMRect>) => {
      vi.spyOn(root.querySelector(selector)!, "getBoundingClientRect").mockReturnValue(box as DOMRect);
    };
    bounds(".clip-scroll", { right: innerWidth, bottom: 600 });
    bounds(".clip-axis .clip-gutter", { right: 170 });
    bounds(".clip-lines b", { left: 184.25, width: 1.5, top: 80, bottom: 655 });
    const surface = { width: innerWidth, height: innerHeight, left: 170, top: 80,
      bottom: 600, scroll: 0, cursor: 185, revision: expect.any(Number) };
    expect(frame(0, true)).toEqual({ surface });
    viewport.scrollTop = 2;
    expect(frame(0, true)).toBe("ready");
    viewport.scrollTop = 0;
    const pending = loadPeaks("sample.wav");
    expect(frame(3, true)).toBe("pending");
    finish();
    await pending;
    expect(frame(3)).toBe("ready");
    expect(store.smoothPositionBeats()).toBe(5);
    expect(root.querySelector<HTMLInputElement>(".tempo-input")?.value).toBe("60");
    expect(root.querySelector(".tempo-group")?.textContent).toContain("3/4");
    expect(frame(0.5)).toBe("ready");
    expect(store.smoothPositionBeats()).toBe(1);
    expect(root.querySelector<HTMLInputElement>(".tempo-input")?.value).toBe("120");
    expect(invokeMock.mock.calls.filter(([cmd]) => cmd === "get_project")).toHaveLength(1);
    expect(invokeMock.mock.calls.map(([cmd]) => cmd)).not.toContainEqual(expect.stringMatching(/^transport_/));
  } finally {
    dispose?.();
    root.remove();
    if (fonts) Object.defineProperty(document, "fonts", fonts);
    else Reflect.deleteProperty(document, "fonts");
  }
});

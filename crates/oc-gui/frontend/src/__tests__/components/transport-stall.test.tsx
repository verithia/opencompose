/**
 * While a plug-in start holds the app's main thread, transport requests wait
 * unanswered. The status time keeps following the playhead, and the poll
 * keeps one request outstanding instead of a queue answered all at once.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, waitFor } from "@solidjs/testing-library";
import { invokeMock, makePattern, makeSnapshot, TRANSPORT_PLAYING, TRANSPORT_STOPPED } from "../setup";
import type { TransportSnapshot } from "../../types/transport";
import App from "../../App";
import { panelStore } from "../../stores/panels";
import { onTransportSnapshot, store } from "../../stores/project";

let held = false;
let transportRequests = 0;

beforeEach(() => {
  held = false;
  transportRequests = 0;
  invokeMock.mockReset();
  invokeMock.mockImplementation(async (cmd: string) => {
    if (cmd === "take_startup_project") return null;
    if (cmd === "scan_plugins") return [];
    if (cmd === "project_build_progress") return null;
    if (cmd === "transport_play") return TRANSPORT_PLAYING();
    if (cmd === "transport_stop") return TRANSPORT_STOPPED();
    if (cmd === "get_transport_state") {
      transportRequests += 1;
      // The main thread is busy: the request is never answered.
      if (held) return new Promise(() => {});
      return TRANSPORT_PLAYING();
    }
    return makeSnapshot();
  });
});

afterEach(async () => {
  await store.stop().catch(() => {});
  cleanup();
  vi.useRealTimers();
});

const seconds = (text: string) => {
  const [minutes, rest] = text.split(":");
  return Number(minutes) * 60 + Number(rest);
};

describe("transport during a main-thread hold", () => {
  it("keeps the time moving and one request outstanding", async () => {
    const view = render(() => <App />);
    await store.play();
    const time = () => view.container.querySelector(".status-transport-time")!.textContent!.split(" / ")[0];
    await waitFor(() => expect(transportRequests).toBeGreaterThan(0));
    held = true;
    const before = transportRequests;
    await new Promise((resolve) => setTimeout(resolve, 600));
    // 2.1 s at the last answer, and the playhead ran on for about 0.6 s.
    expect(seconds(time())).toBeGreaterThan(2.4);
    expect(transportRequests - before).toBeLessThanOrEqual(1);
  });
});

describe("arrangement display clock", () => {
  const at = (seconds: number) => ({
    ...TRANSPORT_PLAYING(), position_seconds: seconds, position_beats: seconds * 2,
  });
  const trace = (since_start_ms: number, seq = 1, path = "play") => ({
    path, seq, since_start_ms, delivered: true, latency_ms: 2,
    block_frames: 512, frames_computed: 1024, blocks_computed: 2,
    queued_frames: 512, splice_ms: null,
  });
  let sample: TransportSnapshot;
  let read: () => Promise<typeof sample>;
  let container: HTMLElement;
  const display = () => ({
    beats: store.smoothPositionBeats(),
    pixels: parseFloat(container.querySelector<HTMLElement>(".playback-cursor")!.style.left),
    time: container.querySelector(".status-transport-time")!.textContent!.split(" / ")[0],
    position: container.querySelector(".position-display")!.textContent,
  });

  beforeEach(async () => {
    vi.useFakeTimers();
    const snapshot = makeSnapshot({ patterns: [makePattern("melody")] });
    snapshot.project.properties.tempo = 120;
    snapshot.duration_seconds = 30;
    sample = at(0.92);
    read = async () => sample;
    invokeMock.mockImplementation(async (cmd, args) => {
      if (cmd === "take_startup_project" || cmd === "project_build_progress") return null;
      if (cmd === "scan_plugins") return [];
      if (cmd === "transport_play") return sample;
      if (cmd === "transport_pause") return { ...sample, playing: false };
      if (cmd === "transport_stop") return TRANSPORT_STOPPED();
      if (cmd === "transport_seek") {
        sample = at(args.beat / 2);
        return sample;
      }
      if (cmd === "set_loop_region") {
        return { start_beats: args.startBeats, end_beats: args.endBeats, enabled: args.enabled };
      }
      if (cmd === "get_transport_state") { ++transportRequests; return read(); }
      return snapshot;
    });
    container = render(() => <App />).container;
    await vi.advanceTimersByTimeAsync(0);
  });

  it("shows the Play control and status as waiting before the play request returns", async () => {
    const invoke = invokeMock.getMockImplementation()!;
    let reply!: (state: TransportSnapshot) => void;
    invokeMock.mockImplementation((cmd, args) => cmd === "transport_play"
      ? new Promise(resolve => { reply = resolve; })
      : invoke(cmd, args));
    const button = container.querySelector<HTMLButtonElement>(".transport-btn.play")!;
    fireEvent.click(button);
    expect(button.getAttribute("aria-busy")).toBe("true");
    expect(container.querySelector(".status-chip.loading")?.textContent).toContain("Starting playback");
    expect(transportRequests).toBe(0);
    await vi.advanceTimersByTimeAsync(0);
    reply({ ...sample, first_block: trace(1) });
    await vi.advanceTimersByTimeAsync(0);
    expect(button.getAttribute("aria-busy")).toBe("false");
    expect(container.querySelector(".status-chip.loading")).toBeNull();
  });

  it("uses the project position and time for a placed preview through pause and resume", async () => {
    const origin = 12;
    const mock = invokeMock.getMockImplementation()!;
    const preview = (paused: boolean): TransportSnapshot => ({
      ...TRANSPORT_STOPPED(),
      audition_active: true,
      audition: { status: "ready", preset: "Clip", ready_ms: 0, instances: 1, loads: 1, error: null,
        position_seconds: 1, paused },
    });
    read = async () => preview(false);
    invokeMock.mockImplementation(async (cmd, args) => {
      if (cmd === "get_project") return {
        ...makeSnapshot({ properties: { ...store.project.properties,
          tempo_map: [{ position: { bar: 3, beat: 1, subdivision: 0 }, bpm: 60 }],
        } }),
        document_start: 1, revision: 1, save_epoch: 1, content_epoch: 1, duration_seconds: 30,
        authored: { playback_gap: null, project: { clips: [], buses: [], tracks: [] } },
      };
      if (cmd === "preview_authored" || cmd === "stop_audition") return;
      if (cmd === "resume_audition") return preview(false);
      if (cmd === "pause_audition") return preview(true);
      return mock(cmd, args);
    });
    await store.initProject();
    await store.previewAuthored({ kind: "placement", id: 5 }, origin, "Clip");
    await vi.advanceTimersByTimeAsync(50);
    const check = () => {
      expect(store.auditionArrangementBeats()).toBe(13);
      expect(container.querySelector(".status-transport-time")!.textContent).toBe("0:09.0 / 0:30.0");
      expect(container.querySelector(".position-display")!.textContent).toBe("4:2:0");
    };
    check();
    await store.toggleAudition();
    expect(store.audition()?.paused).toBe(true);
    check();
    await store.toggleAudition();
    expect(store.audition()?.paused).toBe(false);
    check();

    await store.previewAuthored({ kind: "clip", id: 5 }, origin, "Unplaced");
    await vi.advanceTimersByTimeAsync(50);
    expect(store.auditionArrangementBeats()).toBeNull();
    expect(container.querySelector(".status-transport-time")!.textContent).toBe("Preview 0:01.0");
  });

  it("holds a delayed sample until the raw clock catches the displayed playhead", async () => {
    await store.play();
    store.setSelectedPatternName("melody");
    panelStore.openBottom("pianoroll");
    const roll = () => parseFloat(container.querySelector<HTMLElement>(".pianoroll-scroll .playback-cursor")!.style.left);
    const observed = vi.fn();
    const unsubscribe = onTransportSnapshot(observed);
    try {
      let answer!: (value: typeof sample) => void;
      read = () => new Promise(resolve => { answer = resolve; });
      await vi.advanceTimersByTimeAsync(1000);
      const before = display();
      expect(transportRequests).toBe(1);
      expect(before.time).toBe("0:01.9");
      expect(before.beats).toBeCloseTo(3.824);
      expect(before.pixels).toBeCloseTo(before.beats * 24);

      sample = at(0.97);
      answer(sample);
      read = async () => sample;
      await vi.advanceTimersByTimeAsync(0);
      expect(observed).toHaveBeenCalledWith(sample);
      expect(store.transport()).toEqual(sample);
      expect(display()).toEqual(before);
      expect(before.position).toBe("1:4:3");
      expect(roll()).toBeCloseTo(before.beats * 40);
      // Frames and repeated replies alike must wait for the actual clock.
      await vi.advanceTimersByTimeAsync(300);
      expect(display()).toEqual(before);
      sample = at(2.1);
      await vi.advanceTimersByTimeAsync(50);
      expect(display().beats).toBeCloseTo(4.2);
      expect(display().pixels).toBeCloseTo(4.2 * 24);
    } finally {
      unsubscribe();
      panelStore.closeBottom();
    }
  });

  it("follows the piano roll during a hold without measuring its viewport on every frame", async () => {
    store.setSelectedPatternName("melody");
    panelStore.openBottom("pianoroll");
    try {
      const grid = container.querySelector<HTMLElement>(".pianoroll-scroll")!;
      const width = vi.fn(() => 210);
      Object.defineProperty(grid, "clientWidth", { configurable: true, get: width });
      read = () => new Promise(() => {});
      await store.play();
      width.mockClear();
      await vi.advanceTimersByTimeAsync(250);
      expect(grid.scrollLeft).toBe(0);
      expect(width.mock.calls.length).toBeLessThanOrEqual(1);
      await vi.advanceTimersByTimeAsync(300);
      expect(grid.scrollLeft).toBeGreaterThan(0);
      expect(width.mock.calls.length).toBeLessThanOrEqual(2);
      grid.scrollLeft = 0;
      fireEvent.scroll(grid);
      await vi.advanceTimersByTimeAsync(16);
      expect(grid.scrollLeft).toBeGreaterThan(0);
    } finally {
      panelStore.closeBottom();
    }
  });

  it("remeasures a narrowed piano roll during a hold and disconnects on close", async () => {
    const observers = new Map<() => void, Element>();
    vi.stubGlobal("ResizeObserver", class {
      readonly notify: () => void;
      constructor(notify: () => void) { this.notify = notify; }
      observe(target: Element) { observers.set(this.notify, target); }
      disconnect() { observers.delete(this.notify); }
    });
    try {
      store.setSelectedPatternName("melody");
      panelStore.openBottom("pianoroll");
      const grid = container.querySelector<HTMLElement>(".pianoroll-scroll")!;
      const width = vi.fn(() => 600);
      Object.defineProperty(grid, "clientWidth", { configurable: true, get: width });
      sample = at(2);
      read = () => new Promise(() => {});
      await store.play();
      // The initial centering observer has retired and prediction has stopped.
      await vi.advanceTimersByTimeAsync(1200);
      expect(grid.scrollLeft).toBe(0);
      width.mockReturnValue(210);
      const listeners = [...observers].filter(([, target]) => target === grid);
      for (const [notify] of listeners) notify();
      expect(grid.scrollLeft).toBeGreaterThan(0);
      expect(listeners).toHaveLength(1);
      panelStore.closeBottom();
      expect([...observers.values()]).not.toContain(grid);
    } finally {
      panelStore.closeBottom();
      vi.unstubAllGlobals();
    }
  });

  it("does not retreat or accumulate lead across a live edit and stationary polls", async () => {
    sample = at(8.4);
    await store.play();
    await vi.advanceTimersByTimeAsync(48);
    const before = display();
    expect(before.time).toBe("0:08.4");
    store.applyPreviewSnapshot({ ...makeSnapshot({ properties: store.project.properties }), duration_seconds: 20 });
    for (const seconds of [8.385, 8.385, 8.43]) {
      sample = { ...at(seconds), warming: true };
      await vi.advanceTimersByTimeAsync(50);
      expect(store.transport().position_seconds).toBe(seconds);
      expect(display().beats).toBeGreaterThanOrEqual(before.beats);
      expect(display().time).toBe("0:08.4");
      expect(display().pixels).toBeGreaterThanOrEqual(before.pixels);
    }
    await vi.advanceTimersByTimeAsync(2000);
    expect(display().beats).toBeLessThan(17);
    sample = at(8.6);
    await vi.advanceTimersByTimeAsync(2);
    expect(display().beats).toBeCloseTo(17.2);
  });

  it("bounds unanswered extrapolation and accepts a new position beyond its horizon", async () => {
    sample = at(4);
    await store.play();
    read = () => new Promise(() => {});
    await vi.advanceTimersByTimeAsync(5000);
    expect(display().beats).toBe(10);
    expect(display().time).toBe("0:05.0");
    await store.seek(8);
    sample = at(1);
    read = async () => sample;
    await vi.advanceTimersByTimeAsync(50);
    expect(display().beats).toBe(2);
  });

  it("reanchors after successive small corrections leave the prediction window", async () => {
    sample = at(4);
    await store.play();
    sample = at(3.4);
    await vi.advanceTimersByTimeAsync(50);
    expect(display().beats).toBeGreaterThanOrEqual(8);
    sample = at(2.8);
    await vi.advanceTimersByTimeAsync(50);
    expect(display().beats).toBe(5.6);
  });

  it.each([{ starting: true }, { count_in_remaining_frames: 12000 }])("waits for the arrangement clock during %o", async pending => {
    sample = { ...at(1), ...pending };
    await store.play();
    await vi.advanceTimersByTimeAsync(348);
    expect(display().beats).toBe(2);
    sample = at(1);
    await vi.advanceTimersByTimeAsync(48);
    expect(display().beats).toBeGreaterThan(2);
  });

  it("keeps an armed loop steady between boundaries and follows the actual wrap", async () => {
    expect(await store.setLoopRegion(2, 4)).toBe(true);
    expect(await store.toggleLoop()).toBe(true);
    sample = at(1.5);
    await store.play();
    await vi.advanceTimersByTimeAsync(48);
    const before = display();
    sample = at(1.49);
    await vi.advanceTimersByTimeAsync(2);
    expect(display()).toEqual(before);
    sample = at(1.98);
    await vi.advanceTimersByTimeAsync(99);
    expect(display().beats).toBe(4);
    sample = at(1.03);
    await vi.advanceTimersByTimeAsync(1);
    expect(display().beats).toBe(2.06);
    expect(display().time).toBe("0:01.0");
    await store.clearLoopRegion();
  });

  it.each([
    { replyAt: 950, captured: false },
    { replyAt: 950, captured: true },
    { replyAt: 1100, captured: true },
  ])("follows the wrap after a delayed pre-wrap sample at $replyAt ms (capture clock $captured)", async ({ replyAt, captured }) => {
    await store.setLoopRegion(0, 2);
    await store.toggleLoop();
    const snapshot = (seconds: number, capturedAt: number) => ({
      ...at(seconds), first_block: captured ? trace(100 + capturedAt) : undefined,
    });
    sample = snapshot(0.1, 0);
    await store.play();
    let answer!: (value: TransportSnapshot) => void;
    read = () => new Promise(resolve => { answer = resolve; });
    await vi.advanceTimersByTimeAsync(replyAt);
    expect(display().beats).toBe(2);
    answer(snapshot(0.15, 50));
    await vi.advanceTimersByTimeAsync(0);
    expect(display().beats).toBe(2);
    const next = (replyAt + 50 - 900) / 1000;
    read = async () => snapshot(next, replyAt + 50);
    await vi.advanceTimersByTimeAsync(50);
    expect(display().beats).toBeCloseTo(next * 2);
    expect(display().pixels).toBeCloseTo(next * 48);
    await store.clearLoopRegion();
  });

  it("resumes inside a loop when a delayed poll spans an entire pass", async () => {
    await store.setLoopRegion(0, 1);
    await store.toggleLoop();
    sample = at(0.1);
    await store.play();
    let answer!: (value: TransportSnapshot) => void;
    read = () => new Promise(resolve => { answer = resolve; });
    await vi.advanceTimersByTimeAsync(575);
    expect(display().beats).toBe(1);
    answer(at(0.175));
    await vi.advanceTimersByTimeAsync(0);
    expect(display().beats).toBe(0.35);
    await store.clearLoopRegion();
  });

  it.each([0, 3.9])("honors a shortened arrangement end at %s while the old rendition still plays", async end => {
    sample = at(4);
    await store.play();
    await vi.advanceTimersByTimeAsync(48);
    store.applyPreviewSnapshot({ ...makeSnapshot({ properties: store.project.properties }), duration_seconds: end });
    sample = { ...at(4), warming: true };
    await vi.advanceTimersByTimeAsync(50);
    expect(store.transport().position_seconds).toBe(end);
    expect(display().beats).toBe(end * 2);
    expect(display().pixels).toBeCloseTo(end * 48);
  });

  it("adopts each external seek once, including the origin and consecutive seeks", async () => {
    sample = { ...at(0.8), first_block: trace(800) };
    await store.play();
    sample = { ...at(0), first_block: trace(0, 2, "seek") };
    await vi.advanceTimersByTimeAsync(50);
    expect(display()).toEqual({ beats: 0, pixels: 0, time: "0:00.0", position: "1:1:0" });
    sample = { ...at(0.7), first_block: trace(5, 3, "seek") };
    await vi.advanceTimersByTimeAsync(50);
    expect(display().beats).toBe(1.4);
    sample = { ...at(0.6), first_block: trace(1, 4, "seek") };
    await vi.advanceTimersByTimeAsync(50);
    expect(display().beats).toBe(1.2);
    await vi.advanceTimersByTimeAsync(42);
    const before = display();
    sample = { ...at(0.59), first_block: trace(51, 4, "seek") };
    await vi.advanceTimersByTimeAsync(8);
    expect(display()).toEqual(before);
    sample = { ...at(0.59), first_block: trace(2, 5, "lane_unmute") };
    await vi.advanceTimersByTimeAsync(50);
    expect(display()).toEqual(before);
  });

  it("honors commands immediately even with an older poll outstanding", async () => {
    sample = at(4);
    await store.play();
    let answer!: (value: typeof sample) => void;
    read = () => new Promise(resolve => { answer = resolve; });
    await vi.advanceTimersByTimeAsync(300);
    for (const beat of [7.9, 12, 0]) {
      expect(await store.seek(beat)).toBe(true);
      expect(display().beats).toBe(beat);
      expect(display().pixels).toBeCloseTo(beat * 24);
    }
    answer(at(4.05));
    await vi.advanceTimersByTimeAsync(16);
    expect(display().time).toBe("0:00.0");
    expect(display().beats).toBeLessThan(0.04);
    await store.pause();
    expect(display().beats).toBe(0);
    await store.stop();
    expect(container.querySelector(".playback-cursor")).toBeNull();
  });
});

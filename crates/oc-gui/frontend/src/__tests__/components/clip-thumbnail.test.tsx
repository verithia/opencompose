import { cleanup, render } from "@solidjs/testing-library";
import { afterEach, expect, it, vi } from "vitest";
import { ClipThumbnail } from "../../components/ClipThumbnail";
import * as peaks from "../../stores/audioPeaks";
import { createProjectClock } from "../../utils/projectClock";
import { makeSnapshot } from "../setup";

const clock = createProjectClock({ ...makeSnapshot().project.properties, tempo: 120 });
const placement = { clock, pass: 2, duration: 2, offset: 0, start: 4 };
const at = (num: number) => ({ exact: { musical: { num, den: 1 } } });

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

it("clips a slipped chord to one pass and tiles partial repeats without duplicating events", () => {
  const data = { instruments: [{ events: [
    { position: at(0), kind: { Notes: {
      pitches: ["C", "E"].map(note => ({ note, accidental: "Natural", octave: 4 })),
      performance: { duration: { num: 2, den: 1 } },
    } } },
    { kind: { Rest: {} } },
    { kind: { Hits: { pads: ["kick"], performance: {} } } },
  ] }] };
  const { container } = render(() => <ClipThumbnail {...placement} offset={1} duration={5} kind="notes" data={data} />);
  const d = container.querySelector("pattern path")!.getAttribute("d")!;
  expect(d.match(/M0\.00 [\d.]+H96\.00/g)).toHaveLength(2);
  expect(container.querySelector("svg")!.getAttribute("viewBox")).toBe("0 0 480 32");
});

it("holds stepped values until the next anchor and shows a single-point reset", () => {
  const points = [
    { position: at(0), value: { Number: 1 }, curve: "stairs" },
    { position: at(1), value: { Number: 0 } },
  ];
  const { container } = render(() => <>
    <ClipThumbnail {...placement} kind="automation" data={{ points }} />
    <ClipThumbnail {...placement} kind="automation" data={{ points: points.slice(0, 1) }} />
  </>);
  const [step, reset] = Array.from(container.querySelectorAll("path"), p => p.getAttribute("d"));
  expect(step).toMatch(/96\.00,2\.21 96\.00,29\.79/);
  expect(reset).toMatch(/0\.00,2\.21H192$/);
});

it("draws the actual slipped sample window from shared peaks, without fetching cached media", () => {
  const min = Float32Array.from([-1, -0.5]);
  const max = Float32Array.from([1, 0.5]);
  vi.spyOn(peaks, "peaksFor").mockReturnValue({
    frames: 96_000, sample_rate: 48_000, levels: [{ bucket_frames: 48_000, min, max, rms: max }],
  });
  const load = vi.spyOn(peaks, "loadPeaks");
  const { container } = render(() => <ClipThumbnail {...placement} offset={2} kind="sample" file="clip.wav" data={{}} />);
  expect(container.querySelector("path")!.getAttribute("d")).toBe("M0 8H192V24H0Z");
  expect(load).not.toHaveBeenCalled();
});

it("bounds outstanding requests and discards queued files after scrolling away", async () => {
  const pending = Promise.resolve(null);
  const load = vi.spyOn(peaks, "loadPeaks").mockReturnValue(pending);
  const { unmount } = render(() => ["a", "a", "b", "c", "d", "e"].map(file =>
    <ClipThumbnail {...placement} kind="sample" file={file} data={{}} />));
  expect(load.mock.calls.flat()).toEqual(["a", "b", "c", "d"]);
  unmount();
  await pending;
  expect(load).toHaveBeenCalledTimes(4);
});

function note(num: number, den: number, octave: number) {
  return {
    position: { exact: { musical: { num, den } } },
    kind: { Notes: { pitches: [{ note: "C", accidental: "Natural", octave }], performance: {} } },
  };
}

it("retains short instrumental entries between dense parts and colors each part separately", () => {
  const dense = Array.from({ length: 1024 }, (_, i) => note(i, 1024, 3));
  const data = { instruments: [
    { events: dense }, { events: [note(1, 4, 4)] }, { events: dense }, { events: [note(3, 4, 5)] },
  ] };
  const { container } = render(() => <ClipThumbnail {...placement} kind="notes" data={data} />);
  const paths = [...container.querySelectorAll("path:not([stroke-dasharray])")];
  // Coincident dense lines merge to one continuous span. They do not take
  // marks from the note budget or add a path per note.
  const shared = container.querySelectorAll("path[stroke-dasharray]");
  expect(shared).toHaveLength(1);
  expect(shared[0].getAttribute("d")!.match(/M/g)).toHaveLength(1);
  expect(new Set(paths.map(p => p.getAttribute("stroke"))).size).toBe(4);
  const lines = paths.map(p => p.getAttribute("d")!);
  expect(lines.join("").match(/M/g)).toHaveLength(512);
  expect(lines).toEqual(expect.arrayContaining([expect.stringMatching(/^M24\.00 [\d.]+H120\.00$/),
    expect.stringMatching(/^M72\.00 [\d.]+H168\.00$/)]));
});

it("distinguishes simultaneous pads from pitches and advances the cursor over controllers", () => {
  const data = { step: { Fixed: { num: 1, den: 2 } }, instruments: [
    { events: [{ kind: { Controller: {} } }, { kind: { Hits: { pads: ["kick", "hat"], performance: {} } } }] },
    { events: [note(0, 1, 4)] },
  ] };
  const { container } = render(() => <ClipThumbnail {...placement} kind="notes" data={data} />);
  const [drums, keys] = [...container.querySelectorAll("path")].map(p => p.getAttribute("d"));
  expect(drums).toBe("M48.00 2.5H144.00M48.00 7.5H144.00");
  expect(keys).toBe("M0.00 21.0H96.00");
});

it("draws same-name hits from simultaneous drum parts on separate rows", () => {
  const events = [{ kind: { Hits: { pads: ["kick"], performance: {} } } }];
  const data = { instruments: [{ events }, { events }] };
  const { container } = render(() => <ClipThumbnail {...placement} kind="notes" data={data} />);
  const paths = [...container.querySelectorAll("path")];
  expect(paths.map(path => path.getAttribute("d")).sort())
    .toEqual(["M0.00 24.0H96.00", "M0.00 8.0H96.00"]);
  expect(new Set(paths.map(path => path.getAttribute("stroke"))).size).toBe(2);
});

it("crops raw frames before reverse, slip and stretch and keeps only the crop during bypass", () => {
  const max = Float32Array.from([1, 1, .125, .25, .5, .75, 1, 1]);
  vi.spyOn(peaks, "peaksFor").mockReturnValue({
    frames: 96_000, sample_rate: 48_000,
    levels: [{ bucket_frames: 12_000, min: max.map(v => -v), max, rms: max }],
  });
  const source_range = { start: { mantissa: 5, scale: 1 }, end: { mantissa: 15, scale: 1 } };
  const data = { source_range, reverse: true, stretch: 2 };
  const { container } = render(() => <>
    <ClipThumbnail {...placement} kind="sample" file="wave.wav" data={data} offset={1} />
    <ClipThumbnail {...placement} kind="sample" file="wave.wav" data={{ ...data, bypass_processing: true }} />
    <ClipThumbnail {...placement} kind="sample" file="wave.wav" data={{ source_range, speed: 2 }} />
  </>);
  const [reverse, bypass, fast] = [...container.querySelectorAll("path")].map(p => p.getAttribute("d"));
  expect(reverse).toBe("M0 8H96V12H192V20H96V24H0Z");
  expect(bypass).toMatch(/^M0 14H48V12H96V8H144V4H192V28/);
  expect(fast).toMatch(/^M0 14H24V12H48V8H72V4H96V16H192V16/);
});

it("does not approximate warped, tempo-following or split-stereo windows with linear peaks", () => {
  const load = vi.spyOn(peaks, "loadPeaks");
  const { container } = render(() => <>
    <ClipThumbnail {...placement} kind="sample" file="warp.wav" data={{ warp: [{}, {}] }} />
    <ClipThumbnail {...placement} kind="sample" file="sync.wav" data={{ tempo_follow: true }} />
    <ClipThumbnail {...placement} kind="sample" file="split.wav" data={{}} stereoOffset={0.1} />
  </>);
  expect(load).not.toHaveBeenCalled();
  expect(container.querySelector("path")).toBeNull();
});

it("does not tile a waveform across tempo changes that alter later passes", () => {
  const clock = createProjectClock({ ...makeSnapshot().project.properties, tempo: 120,
    tempo_map: [{ position: { bar: 2, beat: 1, subdivision: 0 }, bpm: 60 }] });
  const load = vi.spyOn(peaks, "loadPeaks");
  const { container } = render(() => <ClipThumbnail {...placement} clock={clock} start={2} duration={4}
    kind="sample" file="repeat.wav" data={{}} />);
  expect(load).not.toHaveBeenCalled();
  expect(container.querySelector("path")).toBeNull();
});

it("stripes exact unison on the original pitch and time after transposition and slip", () => {
  const data = { instruments: [
    { events: [note(0, 1, 4)] },
    { transpose: { semitones: 12 }, events: [note(0, 1, 3)] },
  ] };
  const { container } = render(() => <ClipThumbnail {...placement} kind="notes" data={data} offset={.25} duration={4} />);
  const paths = [...container.querySelectorAll("pattern path")];
  expect(paths).toHaveLength(3);
  expect(paths.map(p => p.getAttribute("d"))).toEqual(Array(3).fill("M0.00 16.0H72.00"));
  expect(paths[0].getAttribute("stroke")).not.toBe(paths[1].getAttribute("stroke"));
  expect(paths[2]).toHaveAttribute("stroke-dasharray", "2 2");
  expect(paths[2]).toHaveAttribute("stroke-linecap", "butt");
  expect(paths[2]).toHaveAttribute("stroke-width", "1");
  expect(paths[2].getAttribute("stroke")).toContain("var(--bg-primary");
});

it("limits the stripe to the shared interval across retriggers and changing parts", () => {
  const data = { instruments: [
    { events: [note(0, 1, 4), note(1, 4, 4)] },
    { events: [note(1, 2, 4)] },
    { events: [note(3, 4, 4)] },
  ] };
  const { container } = render(() => <ClipThumbnail {...placement} kind="notes" data={data} />);
  expect(container.querySelector("path[stroke-dasharray]")).toHaveAttribute("d", "M48.00 16.0H144.00");
});

it("keeps distinct chord tones and simultaneous pads while marking only the doubled tone", () => {
  const chord = note(0, 1, 4);
  chord.kind.Notes.pitches.push({ note: "E", accidental: "Natural", octave: 4 });
  const data = { instruments: [
    { events: [chord] }, { events: [note(0, 1, 4)] },
    { events: [{ kind: { Hits: { pads: ["kick", "hat"], performance: {} } } }] },
  ] };
  const { container } = render(() => <ClipThumbnail {...placement} kind="notes" data={data} />);
  const lines = [...container.querySelectorAll("path:not([stroke-dasharray])")].map(p => p.getAttribute("d"));
  expect(lines.sort()).toEqual([
    "M0.00 2.5H96.00M0.00 7.5H96.00",
    "M0.00 26.7H96.00M0.00 15.3H96.00",
    "M0.00 26.7H96.00",
  ].sort());
  expect(container.querySelector("path[stroke-dasharray]")).toHaveAttribute("d", "M0.00 26.7H96.00");
});

it("does not stripe a self-overlap, a touching boundary, or a different octave", () => {
  const data = { instruments: [
    { events: [note(0, 1, 4), note(0, 1, 4)] },
    { events: [note(1, 1, 4), note(0, 1, 5)] },
  ] };
  const { container } = render(() => <ClipThumbnail {...placement} kind="notes" data={data} />);
  expect(container.querySelectorAll("path")).toHaveLength(2);
  expect(container.querySelector("path[stroke-dasharray]")).toBeNull();
});

it("keeps one shared mark budget across many dense parts", () => {
  const dense = Array.from({ length: 4096 }, (_, i) => note(i, 4096, 3));
  const data = { instruments: Array.from({ length: 8 }, () => ({ events: dense })) };
  const { container } = render(() => <ClipThumbnail {...placement} kind="notes" data={data} />);
  const paths = [...container.querySelectorAll("path:not([stroke-dasharray])")];
  expect(paths).toHaveLength(8);
  expect(paths.map(path => path.getAttribute("d")!).join("").match(/M/g)).toHaveLength(512);
});

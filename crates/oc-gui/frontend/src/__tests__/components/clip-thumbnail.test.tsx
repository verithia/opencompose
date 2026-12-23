import { cleanup, render } from "@solidjs/testing-library";
import { createSignal } from "solid-js";
import { afterEach, expect, it, vi } from "vitest";
import { ClipThumbnail } from "../../components/ClipThumbnail";
import * as peaks from "../../stores/audioPeaks";
import * as clipMusic from "../../utils/clipMusic";
import * as automationRow from "../../utils/automationRow";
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

it("times each slipped thumbnail once at its own placement origin", () => {
  const clock = createProjectClock({ ...makeSnapshot().project.properties, tempo: 120,
    tempo_map: [{ position: { bar: 2, beat: 1, subdivision: 0 }, bpm: 60 }] });
  const event = note(0, 1, 4);
  const data = { instruments: [{ events: [{ ...event, position: {
    exact: { ...event.position.exact, has_time: true, time: { mantissa: 1, scale: 0 } },
  } }] }] };
  const timing = vi.spyOn(clipMusic, "timedSounds");
  const { container } = render(() => <>
    <ClipThumbnail {...placement} clock={clock} start={4} offset={1} duration={5} kind="notes" data={data} />
    <ClipThumbnail {...placement} clock={clock} start={8} offset={1} duration={5} kind="notes" data={data} />
  </>);
  expect(timing.mock.calls.map(call => call[3])).toEqual([3, 7]);
  expect([...container.querySelectorAll("pattern path")].map(path => path.getAttribute("d")))
    .toEqual(["M48.00 16.0H144.00", "M0.00 16.0H96.00"]);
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
  const [step, reset] = Array.from(container.querySelectorAll("path:not(.clip-automation-anchors)"), p => p.getAttribute("d"));
  expect(step).toMatch(/96\.00,2\.21 96\.00,29\.79/);
  expect(reset).toMatch(/0\.00,2\.21H192$/);
});

it("bounds dense automation geometry at the per-pass zoom and keeps ordered pixel extrema", () => {
  const points = [
    { position: at(0), value: { Number: 0.5 } },
    ...Array.from({ length: 4_000 }, (_, i) => ({
      position: at(1 + i / 4_000),
      value: { Number: i === 1 ? 0 : i === 2 ? 1 : 0.5 },
    })),
    { position: at(2), value: { Number: 0.5 } },
  ];
  const [pixelsPerQuarter, setPixelsPerQuarter] = createSignal(8);
  const data = { points };
  const thumbnail = {
    id: 4, clipId: 2, shared: true, kind: "automation" as const, clipName: "lane", label: "lane",
    start: 4, end: 9, offset: 0.75, pass: 2, muted: false, data,
  };
  const { container } = render(() => <ClipThumbnail {...placement}
    placement={thumbnail} offset={thumbnail.offset} duration={5}
    pixelsPerQuarter={pixelsPerQuarter()} kind="automation" data={data} />);
  for (const zoom of [8, 120, 8]) {
    setPixelsPerQuarter(zoom);
    const path = container.querySelector("pattern path")!;
    const d = path.getAttribute("d")!;
    const vertices = Array.from(d.matchAll(/(-?[\d.]+),([\d.]+)/g),
      ([, x, y]) => [Number(x), Number(y)]).slice(1);
    const resolution = Number(d.match(/H([\d.]+)$/)?.[1]);
    expect(resolution).toBeGreaterThanOrEqual(2 * zoom);
    expect(resolution).toBeLessThan(4 * zoom);
    expect(vertices.length).toBeLessThanOrEqual(4 * (resolution + 1));
    expect(vertices).toEqual([...vertices].sort((a, b) => a[0] - b[0]));
    const low = vertices.findIndex(([, y]) => y === 29.79);
    const high = vertices.findIndex(([, y]) => y === 2.21);
    expect(low).toBeGreaterThan(0);
    expect(high).toBeGreaterThan(low);
    const toPixels = (x: number) => x * 2 * zoom / resolution;
    expect(toPixels(vertices[low][0])).toBeCloseTo((0.25 + 1 / 4_000) * zoom, 2);
    expect(toPixels(vertices[high][0])).toBeCloseTo((0.25 + 2 / 4_000) * zoom, 2);
    expect(path).toHaveAttribute("transform", `scale(${192 / resolution} 1)`);
  }
});

it("prepares dense geometry once and only replaces its curve at resolution tiers over ten wheel ticks", () => {
  const prepare = vi.spyOn(automationRow, "prepareLanePolyline");
  const [zoom, setZoom] = createSignal(8);
  const data = { points: Array.from({ length: 65_536 }, (_, i) =>
    ({ position: at(i / 32_768), value: { Number: (i % 17) / 16 } })) };
  const thumbnail = {
    id: 4, clipId: 2, shared: true, kind: "automation" as const, clipName: "lane", label: "lane",
    start: 4, end: 6, offset: 0, pass: 2, muted: false, data,
  };
  const draw = () => <ClipThumbnail {...placement} placement={thumbnail}
    pixelsPerQuarter={zoom()} kind="automation" data={data} />;
  const { container, unmount } = render(draw);
  const path = () => container.querySelector("path:not(.clip-automation-anchors)")!;
  let previous = path();
  let updates = 0;
  for (let tick = 0; tick < 10; tick++) {
    setZoom(value => value * 1.2);
    const next = path();
    if (next !== previous) updates++;
    previous = next;
  }
  expect(prepare).toHaveBeenCalledTimes(1);
  expect(updates).toBe(3);

  // Crossing back just below the last tier threshold does not recreate it.
  setZoom(value => value / 1.2);
  expect(path()).toBe(previous);
  expect(prepare).toHaveBeenCalledTimes(1);

  // Scrolling away unmounts the thumbnail. Returning to the same placement
  // prepares a fresh curve instead of retaining each visited curve.
  unmount();
  const remounted = render(draw);
  expect(prepare).toHaveBeenCalledTimes(2);
  expect(remounted.container.querySelector("path:not(.clip-automation-anchors)")).toBeTruthy();
});

it("keeps the exact segments crossing either edge of a slipped pass", () => {
  const points = [0, 1, 4, 5].map((q, i) => ({ position: at(q), value: { Number: [0.5, 1, 0, 0.5][i] } }));
  const { container } = render(() => <ClipThumbnail {...placement}
    offset={2} pixelsPerQuarter={20} kind="automation" data={{ points }} />);
  const path = container.querySelector("path:not(.clip-automation-anchors)")!;
  expect(path.getAttribute("d")).toContain("L-32.00,2.21 64.00,29.79 96.00,16.00H64");
  expect(path).toHaveAttribute("transform", "scale(3 1)");
  expect(container.querySelector(".clip-automation-anchors")).toHaveAttribute("d", "M40.000,29.793h0");
});

it("marks only authored automation points in the slipped pass and tiles them with the curve", () => {
  const points = [
    { position: at(0), value: { Number: 0.9 } },
    { position: at(1.25), value: { Number: 1 }, curve: "stairs" },
    { position: at(2.25), value: { Number: 0 }, curve: "smooth" },
    { position: at(2.75), value: { Number: 0.7 } },
    { position: at(4), value: { Number: 0.5 } },
  ];
  const { container } = render(() => <ClipThumbnail {...placement} offset={1} duration={4.6}
    kind="automation" data={{ points }} />);
  const path = container.querySelector("pattern path:not(.clip-automation-anchors)")!;
  expect(path.getAttribute("d")).toContain("120.00,2.21 120.00,29.79");
  const dots = container.querySelector(".clip-automation-anchors")!;
  expect(dots.getAttribute("d")).toBe(
    "M24.000,2.207h0M120.000,29.793h0M168.000,10.483h0" +
    "M216.000,2.207h0M312.000,29.793h0M360.000,10.483h0M408.000,2.207h0",
  );
  expect(dots).toHaveAttribute("stroke-width", "2.8");
  expect(dots).toHaveAttribute("stroke-linecap", "round");
  expect(dots.parentElement).not.toHaveAttribute("viewBox");
  expect(dots.parentElement).toHaveStyle({ overflow: "visible" });
  expect(container.querySelector("svg")?.getAttribute("viewBox")).toBe(`0 0 ${192 * (4.6 / 2)} 32`);
  expect(container.querySelector("rect")?.getAttribute("fill")).toBe(`url(#${container.querySelector("pattern")!.id})`);
});

it("centers round markers on the minimum and maximum anchors at exact clip boundaries", () => {
  const points = [
    { position: at(0), value: { Number: 1 }, curve: "smooth" },
    { position: at(2), value: { Number: 0 } },
  ];
  for (const zoom of [4, 96, 4000]) {
    const { container, unmount } = render(() => <ClipThumbnail {...placement}
      pixelsPerQuarter={zoom} kind="automation" data={{ points }} />);
    const dots = container.querySelector(".clip-automation-anchors")!;
    expect(dots).toHaveAttribute("d", `M0.000,2.207h0M${(zoom * 2).toFixed(3)},29.793h0`);
    expect(dots).toHaveAttribute("stroke-width", "2.8");
    expect(dots.parentElement).not.toHaveAttribute("viewBox");
    unmount();
  }

  const { container } = render(() => <ClipThumbnail {...placement} duration={5}
    pixelsPerQuarter={96} kind="automation" data={{ points: points.slice(0, 1) }} />);
  expect(container.querySelector(".clip-automation-anchors"))
    .toHaveAttribute("d", "M0.000,2.207h0M192.000,2.207h0M384.000,2.207h0");
});

it("preserves vertically separated authored anchors at the same time and at a repeat seam", () => {
  const point = (q: number, value: number) => ({ position: at(q), value: { Number: value } });
  const points = [point(0, 1), point(0, 0), point(0.25, 1), point(2, 0)];
  const { container } = render(() => <ClipThumbnail {...placement} duration={4}
    pixelsPerQuarter={4} kind="automation" data={{ points }} />);
  const dots = container.querySelector(".clip-automation-anchors");
  expect(dots).toHaveAttribute("d", [
    "M0.000,2.207h0", "M0.000,29.793h0", "M1.000,2.207h0", "M8.000,29.793h0",
    "M8.000,2.207h0", "M8.000,29.793h0", "M9.000,2.207h0", "M16.000,29.793h0",
  ].join(""));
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
  const paths = [...container.querySelectorAll("path")];
  expect(paths).toHaveLength(4);
  expect(new Set(paths.map(p => p.getAttribute("stroke"))).size).toBe(4);
  const lines = paths.map(p => p.getAttribute("d")!);
  expect(lines.join("").match(/M/g)).toHaveLength(512);
  expect(lines).toEqual(expect.arrayContaining([expect.stringMatching(/^M24\.00 [\d.]+H120\.00$/),
    expect.stringMatching(/^M72\.00 [\d.]+H168\.00$/)]));
});

it("replays timing for oversized scratch without changing the thumbnail mark budget", () => {
  const dense = Array.from({ length: 1025 }, (_, i) => note(i, 1025, 3));
  const data = { instruments: [{ events: dense }, { events: [note(1, 4, 4)] }] };
  const timing = vi.spyOn(clipMusic, "timedSounds");
  const { container } = render(() => <ClipThumbnail {...placement} kind="notes" data={data} />);
  expect(timing.mock.calls.map(([part]) => part.events.length)).toEqual([1025, 1, 1025]);
  const lines = [...container.querySelectorAll("path")].map(path => path.getAttribute("d")!);
  expect(lines.join("").match(/M/g)).toHaveLength(512);
  expect(lines).toContain("M24.00 2.5H120.00");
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

it("blends exact unison on the original pitch and time after transposition and slip", () => {
  const data = { instruments: [
    { events: [note(0, 1, 4)] },
    { transpose: { semitones: 12 }, events: [note(0, 1, 3)] },
  ] };
  const { container } = render(() => <ClipThumbnail {...placement} kind="notes" data={data} offset={.25} duration={4} />);
  const paths = [...container.querySelectorAll("pattern path")];
  expect(paths).toHaveLength(2);
  expect(paths.map(p => p.getAttribute("d"))).toEqual(Array(2).fill("M0.00 16.0H72.00"));
  expect(paths[0].getAttribute("stroke")).not.toBe(paths[1].getAttribute("stroke"));
  for (const path of paths) {
    expect(path).not.toHaveAttribute("stroke-dasharray");
    expect(path).toHaveAttribute("stroke-linecap", "round");
    expect(path).toHaveAttribute("vector-effect", "non-scaling-stroke");
    const opacity = Number(path.getAttribute("stroke-opacity"));
    expect(opacity).toBeGreaterThan(0);
    expect(opacity).toBeLessThan(1);
  }
});

it("keeps partial overlaps on each part's original time range", () => {
  const data = { instruments: [
    { events: [note(0, 1, 4), note(1, 4, 4)] },
    { events: [note(1, 2, 4)] },
    { events: [note(3, 4, 4)] },
  ] };
  const { container } = render(() => <ClipThumbnail {...placement} kind="notes" data={data} />);
  expect([...container.querySelectorAll("path")].map(p => p.getAttribute("d")).sort()).toEqual([
    "M0.00 16.0H96.00M24.00 16.0H120.00", "M48.00 16.0H144.00", "M72.00 16.0H168.00",
  ]);
});

it("keeps distinct chord tones and simultaneous pads when one tone is doubled", () => {
  const chord = note(0, 1, 4);
  chord.kind.Notes.pitches.push({ note: "E", accidental: "Natural", octave: 4 });
  const data = { instruments: [
    { events: [chord] }, { events: [note(0, 1, 4)] },
    { events: [{ kind: { Hits: { pads: ["kick", "hat"], performance: {} } } }] },
  ] };
  const { container } = render(() => <ClipThumbnail {...placement} kind="notes" data={data} />);
  const lines = [...container.querySelectorAll("path")].map(p => p.getAttribute("d"));
  expect(lines.sort()).toEqual([
    "M0.00 2.5H96.00M0.00 7.5H96.00",
    "M0.00 26.7H96.00M0.00 15.3H96.00",
    "M0.00 26.7H96.00",
  ].sort());
});

it("keeps a single part opaque across self-overlap and octave changes", () => {
  const data = { instruments: [{ events: [note(0, 1, 4), note(0, 1, 4), note(1, 1, 5)] }] };
  const { container } = render(() => <ClipThumbnail {...placement} kind="notes" data={data} />);
  expect(container.querySelectorAll("path")).toHaveLength(1);
  expect(container.querySelector("path")).not.toHaveAttribute("stroke-opacity");
});

it("samples through the last part when there are more parts than marks", () => {
  const data = { instruments: Array.from({ length: 520 }, (_, i) => ({ events: [note(i, 1000, 4)] })) };
  const { container } = render(() => <ClipThumbnail {...placement} kind="notes" data={data} />);
  const lines = [...container.querySelectorAll("path")].map(path => path.getAttribute("d")!);
  expect(lines).toHaveLength(512);
  expect(lines.join("").match(/M/g)).toHaveLength(512);
  expect(lines[0]).toBe("M49.82 16.0H145.82");
  expect(lines.at(-1)).toBe("M0.00 16.0H96.00");
});

it("keeps one shared mark budget across many dense parts", () => {
  const dense = Array.from({ length: 4096 }, (_, i) => note(i, 4096, 3));
  const data = { instruments: Array.from({ length: 8 }, () => ({ events: dense })) };
  const { container } = render(() => <ClipThumbnail {...placement} kind="notes" data={data} />);
  const paths = [...container.querySelectorAll("path")];
  expect(paths).toHaveLength(8);
  expect(paths.map(path => path.getAttribute("d")!).join("").match(/M/g)).toHaveLength(512);
});

it("thins authored dots closer than four screen pixels and bounds their count at any zoom", () => {
  const dense = Array.from({ length: 400 }, (_, i) => ({ position: at(i / 200), value: { Number: (i % 2) * 0.001 } }));
  const dots = (pixelsPerQuarter?: number) => {
    const { container, unmount } = render(() => <ClipThumbnail {...placement} kind="automation"
      data={{ points: dense }} pixelsPerQuarter={pixelsPerQuarter} />);
    const d = container.querySelector(".clip-automation-anchors")?.getAttribute("d") ?? "";
    unmount();
    return [...d.matchAll(/M([\d.]+),([\d.]+)h0/g)].map(([, x, y]) => ({ x: Number(x), y: Number(y) }));
  };
  for (const zoom of [2, 12, 96, 4000]) {
    const drawn = dots(zoom);
    expect(drawn.length).toBeGreaterThan(0);
    expect(drawn.length).toBeLessThanOrEqual(Math.min(128, Math.floor(2 * zoom / 4) + 1));
    for (let i = 1; i < drawn.length; i++) {
      expect(drawn[i].x - drawn[i - 1].x).toBeGreaterThanOrEqual(4);
    }
  }
  expect(dots(2).length).toBeLessThan(dots(96).length);
  const { container } = render(() => <ClipThumbnail {...placement} duration={100_001}
    pixelsPerQuarter={4} kind="automation" data={{ points: dense }} />);
  const markers = container.querySelector(".clip-automation-anchors")?.getAttribute("d") ?? "";
  expect(markers.match(/h0/g)?.length).toBeLessThanOrEqual(128);
  expect(container.querySelectorAll(".clip-automation-anchors")).toHaveLength(1);
  // Every dot is an authored anchor: x positions fall on the authored grid.
  for (const { x } of dots(96)) expect(Math.abs(x / 0.48 - Math.round(x / 0.48))).toBeLessThan(0.02);
});

it("draws a trimmed pitch envelope with the tempo seam of each placement", () => {
  const clock = createProjectClock({ ...makeSnapshot().project.properties, tempo: 120,
    tempo_map: [{ position: { bar: 1, beat: 3, subdivision: 0 }, bpm: 60 }] });
  const data = {
    target: { ClipParameter: { parameter: { SchemaPath: ["pitch_bend"] } } },
    points: [
      { position: at(0), value: { Cents: 0 }, curve: "linear" },
      { position: at(4), value: { Semitones: 6 } },
    ],
  };
  const { container } = render(() => <>
    <ClipThumbnail {...placement} clock={clock} start={1} offset={1} pass={3} duration={3} kind="automation" data={data} />
    <ClipThumbnail {...placement} clock={clock} start={5} offset={1} pass={3} duration={3} kind="automation" data={data} />
    <ClipThumbnail {...placement} clock={clock} start={1} offset={1} pass={3} duration={300} kind="automation" data={data} />
  </>);
  const [early, late] = Array.from(container.querySelectorAll("svg > path:not(.clip-automation-anchors)"), p => p.getAttribute("d"));
  expect(early).toContain("64.00,20.60");
  expect(late).not.toMatch(/(?:^| )64\.00,/);
  expect(early).toContain("192.00,2.21");
  expect(late).toContain("192.00,2.21");
  const patterns = Array.from(container.querySelectorAll("pattern path"), p => p.getAttribute("d"));
  expect(patterns).toEqual([early, late]);
  const regions = [...container.querySelectorAll('rect[fill^="url"]')];
  expect(regions.map(region => [region.getAttribute("x"), region.getAttribute("width")]))
    .toEqual([["0", "192"], ["192", String(99 * 192)]]);
  expect(container.querySelectorAll("pattern")).toHaveLength(2);
});

it("re-resolves an elapsed-time slip for every pitch-bend run", () => {
  const clock = createProjectClock({ ...makeSnapshot().project.properties, tempo: 120,
    tempo_map: [{ position: { bar: 2, beat: 2, subdivision: 0 }, bpm: 60 }] });
  const data = {
    target: { ClipParameter: { parameter: { SchemaPath: ["pitch_bend"] } } },
    points: [
      { position: at(0), value: { Cents: 0 }, curve: "linear" },
      { position: at(2), value: { Cents: 600 } },
    ],
  };
  const { container } = render(() =>
    <ClipThumbnail {...placement} clock={clock} start={2} offset={1} offsetSeconds={0.5}
      pass={1} duration={100} kind="automation" data={data} />);
  const patterns = [...container.querySelectorAll("pattern")];
  expect(patterns.length).toBeGreaterThan(2);
  expect(patterns.length).toBeLessThan(16);
  expect(patterns[0].querySelector("path")?.getAttribute("d")).toContain("-192.00,29.79");
  expect(patterns.at(-1)?.querySelector("path")?.getAttribute("d")).toContain("-96.00,29.79");
});

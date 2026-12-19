import { describe, it, expect, vi } from "vitest";
import { createProjectClock, firstAfter } from "../utils/projectClock";
import type { ProjectProperties } from "../types/project";

const properties = (): ProjectProperties => ({ tempo: 120, time_signature: {numerator:7,denominator:8}, key:null,swing:null,key_map:[],
  tempo_map:[{position:{bar:1,beat:5,subdivision:0},bpm:60}],
  time_sig_map:[{position:{bar:3,beat:1,subdivision:0},numerator:3,denominator:4}] });
describe("project clock contract", () => {
  it("integrates 522 and 999 BPM and rejects 1000 in either position", () => {
    const p = properties();
    p.tempo = 522;
    p.time_signature = { numerator: 4, denominator: 4 };
    p.time_sig_map = [];
    p.tempo_map = [{ position: { bar: 1, beat: 2, subdivision: 0 }, bpm: 999 }];
    const clock = createProjectClock(p);
    expect(clock.tempoAt(0)).toBe(522);
    expect(clock.tempoAt(1)).toBe(999);
    expect(clock.secondsAt(2)).toBeCloseTo(60 / 522 + 60 / 999, 12);
    expect(() => createProjectClock({ ...p, tempo: 1000 })).toThrow("Invalid project clock");
    p.tempo_map[0].bpm = 1000;
    expect(() => createProjectClock(p)).toThrow("Invalid tempo map");
  });

  it("matches Rust fine tempo residual integration", () => {
    const p = properties();
    p.time_signature = { numerator:4, denominator:4 }; p.time_sig_map=[];
    p.tempo_map=[{position:{bar:1,beat:1,subdivision:0},offset_quarters:0.125,bpm:60}];
    const clock = createProjectClock(p);
    expect(clock.secondsAt(0.125)).toBe(0.0625);
    expect(clock.secondsAt(1)).toBe(0.9375);
    expect(clock.quarterAtSeconds(0.9375)).toBe(1);
    p.tempo_map[0].offset_quarters=0.25;
    expect(() => createProjectClock(p)).toThrow("Invalid tempo residual");
  });
  it("matches Rust mapped transport fixture and integrates across a change", () => {
    const clock = createProjectClock(properties());
    expect(clock.quarterAt({bar:2,beat:1,subdivision:0})).toBe(3.5);
    expect(clock.quarterAt({bar:3,beat:2,subdivision:0})).toBe(8);
    expect(clock.barBeatAt(3.625)).toEqual({bar:2,beat:1,subdivision:1});
    expect(clock.barBeatAt(7.5)).toEqual({bar:3,beat:1,subdivision:2});
    for (const quarter of [0, 3.5, 3.625, 7, 7.5, 10]) {
      expect(clock.quarterAt(clock.barBeatAt(quarter))).toBe(quarter);
    }
    expect(clock.quarterAtSeconds(6.5)).toBe(7.5);
    expect(clock.secondsAt(7.5)).toBe(6.5);
    expect(clock.quarterAtSeconds(clock.secondsAt(1.5)+1)).toBe(2.75);
  });
  it("retains constant tempo and rejects invalid maps", () => {
    const p = properties(); p.tempo_map=[]; p.time_sig_map=[];
    expect(createProjectClock(p).secondsAt(8)).toBe(4);
    p.tempo_map=[{position:{bar:1,beat:1,subdivision:0},bpm:60}];
    expect(createProjectClock(p).secondsAt(8)).toBe(8);
    p.tempo_map.push(p.tempo_map[0]);
    expect(() => createProjectClock(p)).toThrow("Invalid tempo map");
  });
  it("exposes map lookups for the tempo lane", () => {
    const clock = createProjectClock(properties());
    expect(clock.barStartQuarter(2)).toBe(3.5);
    expect(clock.barStartQuarter(4)).toBe(10);
    expect(clock.meterAtBar(2)).toEqual({ numerator: 7, denominator: 8 });
    expect(clock.meterAtBar(3)).toEqual({ numerator: 3, denominator: 4 });
    expect(clock.tempoAt(1.9)).toBe(120);
    expect(clock.tempoAt(2)).toBe(60);
    expect(clock.tempoAt(12)).toBe(60);
    expect(() => clock.meterAtBar(0)).toThrow("Invalid bar");
  });

  it("finds the strict next segment with bounded reads across a dense clock map", () => {
    const segments = Array.from({ length: 4096 }, (_, i) => i * 4);
    const key = vi.fn((value: number) => value);
    for (const [quarter, expected] of [[-1, 0], [0, 1], [3.5, 1], [4, 2], [8192, 2049], [16380, 4096]]) {
      key.mockClear();
      expect(firstAfter(segments, key, quarter)).toBe(expected);
      expect(key.mock.calls.length).toBeLessThanOrEqual(13);
    }
    const p = properties();
    p.time_signature = { numerator: 4, denominator: 4 };
    p.time_sig_map = [];
    p.tempo_map = segments.map((_, index) => ({
      position: { bar: index + 1, beat: 1, subdivision: 0 },
      bpm: index % 2 === 0 ? 120 : 60,
    }));
    const clock = createProjectClock(p);
    expect(clock.tempoAt(4 - 1e-6)).toBe(120);
    expect(clock.tempoAt(4)).toBe(60);
    expect(clock.tempoAt(16380)).toBe(60);
    expect(clock.tempoChangesBetween(0, 4)).toBe(false);
    expect(clock.tempoChangesBetween(0, 4.000001)).toBe(true);
    expect(clock.tempoChangesBetween(4, 8)).toBe(false);
    expect(clock.tempoChangesBetween(-1, 1)).toBe(false);
    expect(clock.tempoChangesBetween(Number.NaN, 8)).toBe(false);
    for (const quarter of [0, 3.5, 4, 8192, 16380, 16384]) {
      expect(clock.quarterAtSeconds(clock.secondsAt(quarter))).toBe(quarter);
    }
  });
});

describe("automation PPQ clock positions", () => {
  it("uses quarter-note ticks across a mixed-meter boundary while ordinary subdivisions stay strict", () => {
    const clock = createProjectClock(properties());
    expect(clock.quarterAt({bar:2,beat:7,subdivision:47999},96000)).toBeCloseTo(7-1/96000,12);
    expect(clock.quarterAt({bar:3,beat:1,subdivision:48001},96000)).toBeCloseTo(7.500010416666667,12);
    expect(clock.quarterAt({bar:2,beat:7,subdivision:3})).toBe(6.875);
    expect(() => clock.quarterAt({bar:2,beat:7,subdivision:48000},96000)).toThrow("Invalid beat/subdivision");
    expect(() => clock.quarterAt({bar:3,beat:1,subdivision:96000},96000)).toThrow("Invalid beat/subdivision");
    expect(() => clock.quarterAt({bar:3,beat:1,subdivision:4})).toThrow("Invalid beat/subdivision");
    for (const ppq of [-1,0.5,96001,Number.NaN,Number.POSITIVE_INFINITY]) {
      expect(() => clock.quarterAt({bar:1,beat:1,subdivision:0},ppq)).toThrow("Invalid PPQ");
    }
  });
});

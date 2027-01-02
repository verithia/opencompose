import { describe, expect, it } from "vitest";
import { exponentialShape } from "../../utils/automationRow";
import {
  CURVE_PRESETS,
  bendToMidRatio,
  buildBreakpointSvgPaths,
  buildPathSvgPaths,
  curvatureToMidRatio,
  evaluateBentSegment,
  evaluateLfoCurve,
  evaluateLfoPath,
  formatLfoArrayParam,
  generateAutomationShape,
  midRatioToBend,
  midRatioToCurvature,
  presetLfoShape,
  resolveLfoPointCount,
} from "../../utils/curveShapes";

function parseRationalQuarters(pos: string): number {
  const clean = pos.replace(/q$/, "");
  if (clean.includes("/")) {
    const [n, d] = clean.split("/").map(Number);
    return n / d;
  }
  return Number(clean);
}

describe("curveShapes shared math", () => {
  it("matches oc-synth-core bent segment law and inverts bendToMidRatio exactly", () => {
    expect(evaluateBentSegment(0.5, 0.5)).toBe(0.5);
    // Exact engine check: q=0.25 => x=4*(0.25)^3=0.0625 => u(0.5)=1-x=0.9375.
    expect(evaluateBentSegment(0.5, 0.25)).toBeCloseTo(0.9375, 6);
    expect(evaluateBentSegment(0.5, 0.75)).toBeCloseTo(0.0625, 6);

    for (const bend of [0.1, 0.25, 0.4, 0.5, 0.65, 0.75, 0.9]) {
      const mid = bendToMidRatio(bend);
      expect(mid).toBeCloseTo(evaluateBentSegment(0.5, bend), 6);
      expect(midRatioToBend(mid)).toBeCloseTo(bend, 5);
    }
  });

  it("matches exponentialShape(0.5, k) and inverts curvatureToMidRatio exactly", () => {
    for (const curvature of [-12, -4, -1.5, 0, 1.5, 4, 12]) {
      const mid = curvatureToMidRatio(curvature);
      expect(mid).toBeCloseTo(exponentialShape(0.5, curvature), 6);
      expect(midRatioToCurvature(mid)).toBeCloseTo(curvature, 5);
    }
    expect(midRatioToCurvature(0.999999)).toBeLessThan(-10);
    expect(midRatioToCurvature(0.999999)).toBeGreaterThanOrEqual(-64);
    expect(midRatioToCurvature(0.000001)).toBeGreaterThan(10);
    expect(midRatioToCurvature(0.000001)).toBeLessThanOrEqual(64);
  });

  it("generates valid sorted OpenSynth LFO presets and smooth 5-point sine", () => {
    for (const preset of CURVE_PRESETS) {
      const shape = presetLfoShape(preset);
      expect(shape.x.length).toBeGreaterThanOrEqual(2);
      expect(shape.y.length).toBe(shape.x.length);
      expect(shape.curve.length).toBe(shape.x.length);
      for (let i = 1; i < shape.x.length; i += 1) {
        expect(shape.x[i]).toBeGreaterThanOrEqual(shape.x[i - 1]);
      }
      expect(formatLfoArrayParam(shape.x)).toMatch(/^\[[0-9., ]+\]$/);
    }
    const sine = presetLfoShape("sine");
    for (const phase of [0, 0.125, 0.25, 0.375, 0.5, 0.625, 0.75, 0.875]) {
      const expected = 0.5 + 0.5 * Math.sin(2 * Math.PI * phase);
      const actual = evaluateLfoCurve(sine.x, sine.y, sine.curve, sine.x.length, phase);
      expect(actual).toBeCloseTo(expected, 2);
    }
  });

  it("generates strictly increasing bounded native automation clip shapes for every preset", () => {
    const encode = (v: number) => ({ Number: v });
    for (const preset of CURVE_PRESETS) {
      for (const cycles of [1, 3, 16]) {
        const points = generateAutomationShape({
          preset,
          cycles,
          lengthQuarters: 4,
          min: 0.1,
          max: 0.9,
          encode,
        });
        expect(points.length).toBeGreaterThanOrEqual(2);
        expect(points.length).toBeLessThanOrEqual(512);
        let prev = -1;
        for (const pt of points) {
          const q = parseRationalQuarters(pt.position);
          expect(Number.isFinite(q)).toBe(true);
          expect(q).toBeGreaterThan(prev);
          expect(q).toBeLessThanOrEqual(4 + 1e-9);
          prev = q;
        }
      }
    }

    const sine = generateAutomationShape({
      preset: "sine",
      cycles: 2,
      lengthQuarters: 4,
      min: -12,
      max: 0,
      encode: (db) => ({ Level: { Db: db } }),
    });
    expect(sine.map((p) => p.position)).toEqual(["0q", "1q", "2q", "3q", "4q"]);
    expect(sine[0].shape).toEqual({ curve: "half_sine" });
    expect(sine[0].value).toEqual({ Level: { Db: -12 } });
    expect(sine[1].value).toEqual({ Level: { Db: 0 } });

    const inverted = generateAutomationShape({
      preset: "sine",
      cycles: 1,
      lengthQuarters: 4,
      min: 0,
      max: 1,
      invert: true,
      encode,
    });
    expect(inverted[0].value).toEqual({ Number: 1 });
    expect(inverted[1].value).toEqual({ Number: 0 });
  });

  it("infers LFO point counts, evaluates Path mode, samples bent wrap-around, and bounds short/triplet clips", () => {
    // Point count inference matches oc-synth-core (explicit > array pair > default 3, up to 480).
    expect(resolveLfoPointCount(undefined, [0, 0.2, 0.5, 0.8, 1], [0, 1, 0.2, 0.8, 0])).toBe(5);
    expect(resolveLfoPointCount(3, [0, 0.2, 0.5, 0.8, 1], [0, 1, 0.2, 0.8, 0])).toBe(3);
    expect(resolveLfoPointCount(undefined, Array(80).fill(0), Array(80).fill(0))).toBe(80);
    expect(resolveLfoPointCount(undefined, [], [])).toBe(3);

    // Path mode (<4 points is linear; >=4 points is cyclic Catmull-Rom, ignoring shape.curve).
    expect(evaluateLfoPath([0, 0.5, 1], [0, 1, 0], 3, 0.25)).toBeCloseTo(0.5, 6);
    const xs4 = [0, 0.25, 0.5, 0.75];
    const ys4 = [0, 1, 0.2, 0.8];
    const pathMid = evaluateLfoPath(xs4, ys4, 4, 0.125);
    // Catmull-Rom at u=0.5 between y[0]=0 and y[1]=1 with prev=y[3]=0.8, next=y[2]=0.2:
    // 0.5 * (0 + 0.2*0.5 + (1.6 - 0 + 4 - 0.2)*0.25 + (0 - 0.8 - 3 + 0.2)*0.125) = 0.5
    expect(pathMid).toBeCloseTo(0.5, 6);
    const pts4 = xs4.map((x, i) => ({ x, y: ys4[i], bend: 0.2 }));
    const curvePaths = buildBreakpointSvgPaths(pts4);
    const pathPaths = buildPathSvgPaths(pts4);
    expect(pathPaths.line).not.toBe(curvePaths.line);
    // Bent wrap-around tail (x=0.75..1.0) produces curved intermediate samples (>2 vertices after 75.00).
    expect(curvePaths.line.split("L").length).toBeGreaterThan(10);

    // Short (<0.25q), triplet (2/3q), and irrational-divisor (1/7q) clips never exceed authored_length.
    const encode = (v: number) => ({ Number: v });
    for (const lengthQuarters of [0.125, 2 / 3, 1 / 7]) {
      for (const preset of CURVE_PRESETS) {
        const points = generateAutomationShape({
          preset,
          cycles: 2,
          lengthQuarters,
          min: 0,
          max: 1,
          encode,
        });
        let prev = -1;
        for (const pt of points) {
          const q = parseRationalQuarters(pt.position);
          expect(q).toBeGreaterThan(prev);
          expect(q).toBeLessThanOrEqual(lengthQuarters + 1e-9);
          prev = q;
        }
      }
    }

    // Unsorted breakpoints sort by phase before Curve/Path evaluation, matching Rust.
    expect(evaluateLfoCurve([0.5, 0, 1], [1, 0, 0], [0.5, 0.5, 0.5], 3, 0.25)).toBeCloseTo(0.5, 6);
    expect(evaluateLfoPath([0.75, 0, 0.5, 0.25], [0.8, 0, 0.2, 1], 4, 0.125)).toBeCloseTo(pathMid, 6);

    // Degenerate 1-point input never produces a trailing bare "L" command in SVG paths.
    const single = [{ x: 0.5, y: 0.5, bend: 0.5 }];
    expect(buildBreakpointSvgPaths(single).line).not.toMatch(/\bL\s*$/);
    expect(buildPathSvgPaths(single).line).not.toMatch(/\bL\s*$/);

    // Multi-cycle shapes on a 4q clip keep every rational denominator <= 128.
    for (const preset of ["ramp_up", "ramp_down", "pluck", "square", "pulse"] as const) {
      for (const cycles of [1, 3, 5, 16]) {
        const pts = generateAutomationShape({
          preset,
          cycles,
          lengthQuarters: 4,
          min: 0,
          max: 1,
          encode,
        });
        for (const pt of pts) {
          const match = /\/(\d+)q$/.exec(pt.position);
          if (match) {
            expect(Number(match[1])).toBeLessThanOrEqual(128);
          }
        }
      }
    }
  });
});

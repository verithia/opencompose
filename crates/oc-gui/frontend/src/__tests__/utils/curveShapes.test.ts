import { describe, expect, it } from "vitest";
import { exponentialShape } from "../../utils/automationRow";
import {
  CURVE_PRESETS,
  bendToMidRatio,
  curvatureToMidRatio,
  evaluateBentSegment,
  evaluateLfoCurve,
  formatLfoArrayParam,
  generateAutomationShape,
  midRatioToBend,
  midRatioToCurvature,
  presetLfoShape,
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
});

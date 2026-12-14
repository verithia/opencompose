import { describe, expect, it } from "vitest";
import fixtureData from "../../devices/__fixtures__/eqResponseTable.json";
import {
  SPECTRUM_BANDS,
  parseShape,
  responseDb,
  spectrumBandCenter,
  spectrumDisplayDb,
  type ParametricBand,
} from "../../devices/parametricEq";

interface FixtureBand {
  slot: string;
  shape: string;
  freq: number;
  q: number;
  gain_db: number;
}

interface FixtureCase {
  name: string;
  bands: FixtureBand[];
  analytic_db: number[];
  measured_db: number[];
}

interface Fixture {
  sample_rate: number;
  frequencies: number[];
  cases: FixtureCase[];
}

const fixture = fixtureData as Fixture;

function toBand(entry: FixtureBand): ParametricBand {
  return {
    id: entry.slot,
    cut: entry.slot.endsWith("_cut"),
    shape: parseShape(entry.shape) ?? "bell",
    freq: entry.freq,
    q: entry.q,
    gainDb: entry.gain_db,
    enabled: true,
    solo: false,
    dynamic: false,
    rangeDb: 0,
    target: "stereo",
  };
}

describe("analyser axis mapping", () => {
  it("places display bands on the same log axis as the curve", () => {
    expect(spectrumBandCenter(0)).toBeGreaterThan(20);
    expect(spectrumBandCenter(SPECTRUM_BANDS - 1)).toBeLessThan(20_000);
    for (let index = 1; index < SPECTRUM_BANDS; index += 1) {
      expect(spectrumBandCenter(index)).toBeGreaterThan(spectrumBandCenter(index - 1));
    }
    let previousX = -1;
    for (let index = 0; index < SPECTRUM_BANDS; index += 1) {
      const x = Math.log(spectrumBandCenter(index) / 20) / Math.log(1000);
      expect(x).toBeGreaterThan(previousX);
      previousX = x;
    }
  });

  it("maps dBFS onto the curve's ±24 dB axis with a +24 dB offset", () => {
    expect(spectrumDisplayDb(0)).toBe(24);
    expect(spectrumDisplayDb(-48)).toBe(-24);
    expect(spectrumDisplayDb(-96)).toBe(-24);
    expect(spectrumDisplayDb(Number.NaN)).toBe(-24);
  });
});

describe("parametric EQ response vs the Rust table", () => {
  it("draws the octave bandwidth with the Q for the actual curve sample rate", () => {
    const band = toBand({ slot: "band1", shape: "bell", freq: 13_000, q: 1, gain_db: 6 });
    const width = { ...band, widthOctaves: 1.25 };
    for (const [rate, q] of [
      [44_100, 0.5342964621640308],
      [48_000, 0.614248865803904],
      [88_200, 0.9554795896665197],
      [96_000, 0.9801154533937425],
    ]) {
      const atShoulder = responseDb([width], 9_000, rate);
      expect(atShoulder).toBeCloseTo(responseDb([{ ...band, q }], 9_000, rate), 10);
      expect(Math.abs(atShoulder - responseDb([band], 9_000, rate))).toBeGreaterThan(0.01);
    }
  });

  it("draws the 20 kHz cutoff at its authored frequency at 44.1 kHz", () => {
    const band = toBand({
      slot: "band7",
      shape: "high_cut",
      freq: 20_000,
      q: Math.SQRT1_2,
      gain_db: 0,
    });
    expect(responseDb([band], 20_000, 44_100)).toBeCloseTo(-10 * Math.log10(2), 8);
  });

  it("draws the selected Butterworth cutoff slope for both cut shapes", () => {
    const corner = 1000;
    const rate = fixture.sample_rate;
    for (const [shape, stop] of [["low_cut", 500], ["high_cut", 2000]] as const) {
      for (const cutSections of [1, 2, 3, 4]) {
        const band = { ...toBand({ slot: "band7", shape, freq: corner, q: Math.SQRT1_2, gain_db: 0 }), cutSections };
        const factor = (frequency: number) => Math.tan(Math.PI * frequency / rate);
        const ratio = shape === "low_cut" ? factor(corner) / factor(stop) : factor(stop) / factor(corner);
        const expected = -10 * Math.log10(1 + Math.pow(ratio, 4 * cutSections));
        expect(responseDb([band], stop, rate)).toBeCloseTo(expected, 2);
        expect(responseDb([band], corner, rate)).toBeCloseTo(-10 * Math.log10(2), 2);
      }
    }
  });

  it("covers 32 points from 20 Hz to 20 kHz", () => {
    expect(fixture.sample_rate).toBe(48000);
    expect(fixture.frequencies).toHaveLength(32);
    expect(fixture.frequencies[0]).toBeCloseTo(20, 6);
    expect(fixture.frequencies[31]).toBeCloseTo(20000, 6);
  });

  it("matches the measured Rust device within 0.1 dB at every point", () => {
    let worst = 0;
    for (const entry of fixture.cases) {
      const bands = entry.bands.map(toBand);
      fixture.frequencies.forEach((freq, index) => {
        const drawn = responseDb(bands, freq, fixture.sample_rate);
        const rust = entry.analytic_db[index];
        const measured = entry.measured_db[index];
        worst = Math.max(worst, Math.abs(drawn - measured));
        expect(
          Math.abs(drawn - rust),
          `${entry.name} at ${freq.toFixed(1)} Hz: drawn ${drawn.toFixed(4)}, rust ${rust.toFixed(4)}`,
        ).toBeLessThan(0.1);
        expect(
          Math.abs(drawn - measured),
          `${entry.name} at ${freq.toFixed(1)} Hz: drawn ${drawn.toFixed(4)}, measured ${measured.toFixed(4)}`,
        ).toBeLessThan(0.1);
      });
    }
    expect(worst).toBeLessThan(0.01);
  });

  it("keeps the Rust device measurement within 0.1 dB of the same table", () => {
    for (const entry of fixture.cases) {
      fixture.frequencies.forEach((freq, index) => {
        expect(
          Math.abs(entry.measured_db[index] - entry.analytic_db[index]),
          `${entry.name} at ${freq.toFixed(1)} Hz`,
        ).toBeLessThan(0.1);
      });
    }
  });

  it("matches the fixture across every filter shape", () => {
    const shapes = new Set<string>();
    for (const entry of fixture.cases) {
      for (const band of entry.bands) shapes.add(band.shape);
    }
    expect([...shapes].sort()).toEqual([
      "band_pass",
      "bell",
      "high_cut",
      "high_shelf",
      "low_cut",
      "low_shelf",
      "notch",
    ]);
  });
});

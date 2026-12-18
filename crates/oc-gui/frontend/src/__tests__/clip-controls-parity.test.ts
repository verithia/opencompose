import { expect, it } from "vitest";
import { CLIP_CONTROLS } from "../data/clipControls.gen";
import { PROJECT_TEMPO_MAX_BPM, PROJECT_TEMPO_MIN_BPM } from "../data/deviceCatalog.gen";
import { controlAccepts, knobKeyValue } from "../components/ParameterKnob";
import { CLIP_GAIN_MAX_DB, CLIP_GAIN_MIN_DB } from "../utils/waveform";

it("takes every clip control range from the generated schema module", () => {
  expect([CLIP_GAIN_MIN_DB, CLIP_GAIN_MAX_DB]).toEqual([CLIP_CONTROLS.sampleGainDb.min, CLIP_CONTROLS.sampleGainDb.max]);
  const tempo = CLIP_CONTROLS.sampleSourceTempoBpm;
  expect([tempo.min, tempo.max]).toEqual([PROJECT_TEMPO_MIN_BPM, PROJECT_TEMPO_MAX_BPM]);
  for (const range of Object.values(CLIP_CONTROLS)) {
    expect(range.min).toBeLessThan(range.max);
    expect(controlAccepts(range, range.default)).toBe(true);
    expect(controlAccepts(range, Number.NaN)).toBe(false);
  }
});

it("accepts writes by the document domain, not by the dial span", () => {
  const stretch = CLIP_CONTROLS.sampleStretch;
  expect(controlAccepts(stretch, stretch.max * 2)).toBe(true);
  expect(controlAccepts(stretch, 0)).toBe(false);
  const send = CLIP_CONTROLS.sendLevelDb;
  expect(controlAccepts(send, send.max + send.step)).toBe(false);
  expect(controlAccepts(send, send.min - send.step)).toBe(true);
  expect(controlAccepts(CLIP_CONTROLS.samplePitchSt, CLIP_CONTROLS.samplePitchSt.max + 1)).toBe(false);
});

it("never steps an authored value further outside the dial", () => {
  const stretch = CLIP_CONTROLS.sampleStretch;
  expect(knobKeyValue(stretch, 8, "ArrowUp")).toBeNull();
  expect(knobKeyValue(stretch, 8, "ArrowDown")).toBe(stretch.max);
  expect(knobKeyValue(stretch, 0.1, "ArrowLeft")).toBeNull();
  expect(knobKeyValue(stretch, 0.1, "ArrowRight")).toBe(stretch.min);
  const gain = CLIP_CONTROLS.outputGainDb;
  expect(knobKeyValue(gain, -Infinity, "ArrowDown")).toBeNull();
  expect(knobKeyValue(gain, -Infinity, "ArrowUp")).toBe(gain.min);
  expect(knobKeyValue(gain, 0, "Home")).toBe(gain.min);
  expect(knobKeyValue(gain, 0, "End")).toBe(gain.max);
  expect(knobKeyValue(gain, 0, "x")).toBeNull();
});

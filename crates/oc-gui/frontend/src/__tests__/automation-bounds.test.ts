import { expect, it } from "vitest";
import { CLIP_CONTROLS } from "../data/clipControls.gen";
import { automationValueBounds, clampToBounds } from "../utils/automationBounds";

it("bounds automation values by the schema range of their target", () => {
  const db = { Level: { Db: -3 } } as const;
  const send = { BusMix: { bus: "Room", control: { To: { destination: "Hall" } } } };
  expect(automationValueBounds({ MasterMix: { control: "Vol" } }, db))
    .toEqual({ min: CLIP_CONTROLS.outputGainDb.min, max: CLIP_CONTROLS.outputGainDb.max });
  expect(automationValueBounds(send, db))
    .toEqual({ min: CLIP_CONTROLS.sendLevelDb.min, max: CLIP_CONTROLS.sendLevelDb.max });
  expect(automationValueBounds({ ClipMix: { clip: "a", control: "Pan" } }, { Number: 0 })).toEqual({ min: -1, max: 1 });
  expect(automationValueBounds({ ClipMix: { clip: "a", control: "Vol" } }, { Level: { Percent: 50 } }))
    .toEqual({ min: 0, max: Infinity });
  const hosted = { BusEffect: { bus: "Room", effect: { Position: 1 }, parameter: { Hosted: { label: "Mix", id: 4 } } } };
  expect(automationValueBounds(hosted, { Number: 0.5 })).toEqual({ min: 0, max: 1 });
  expect(automationValueBounds(hosted, { Level: { Percent: 5 } })).toEqual({ min: 0, max: 100 });
  expect(automationValueBounds(hosted, db)).toBeUndefined();
  // A built-in parameter's range belongs to its device; the editor keeps its values.
  const builtin = { BusEffect: { bus: "Room", effect: { Position: 1 }, parameter: { SchemaPath: ["mix"] } } };
  expect(automationValueBounds(builtin, { Number: 0.5 })).toBeUndefined();
  expect(automationValueBounds(undefined, db)).toBeUndefined();
});

it("clamps a chosen value without moving an authored outlier", () => {
  const bounds = { min: -1, max: 1 };
  expect(clampToBounds(3, bounds)).toBe(1);
  expect(clampToBounds(-3, bounds)).toBe(-1);
  expect(clampToBounds(1.5, bounds, 2)).toBe(1.5);
  expect(clampToBounds(3, bounds, 2)).toBe(2);
  expect(clampToBounds(3, undefined)).toBe(3);
});

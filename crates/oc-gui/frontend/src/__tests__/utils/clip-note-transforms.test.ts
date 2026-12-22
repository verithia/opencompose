import { describe, expect, it } from "vitest";
import {
  compressVelocityChanges,
  humaniseNoteChanges,
  legatoNoteChanges,
  quantiseNoteChanges,
  rampVelocityChanges,
  scaleVelocityChanges,
  type RollNoteRef,
} from "../../utils/clipNoteTransforms";

const notes: RollNoteRef[] = [
  { event: 1, member: 0, start: 0.08, duration: 0.5, velocity: 40, lane: 60 },
  { event: 2, member: 0, start: 1.0, duration: 0.5, velocity: 80, lane: 64 },
  { event: 3, member: 0, start: 2.12, duration: 0.5, velocity: 120, lane: 67 },
];

describe("clipNoteTransforms", () => {
  it("quantises off-grid starts to the grid division and skips on-grid notes", () => {
    const changes = quantiseNoteChanges(notes, 4, 1);
    expect(changes).toHaveLength(2);
    expect(changes[0]).toMatchObject({ action: "update", event_id: 1, start: "0q" });
    expect(changes[1]).toMatchObject({ action: "update", event_id: 3, start: "2q" });
  });

  it("humanises deterministically for a given seed and stays within valid bounds", () => {
    const a = humaniseNoteChanges(notes, 1 / 32, 10, 7);
    const b = humaniseNoteChanges(notes, 1 / 32, 10, 7);
    expect(a).toEqual(b);
    expect(a.length).toBeGreaterThan(0);
    for (const c of a) {
      if (c.action === "update" && c.velocity !== undefined) {
        expect(c.velocity).toBeGreaterThanOrEqual(1);
        expect(c.velocity).toBeLessThanOrEqual(127);
      }
    }
  });

  it("extends note durations to meet the next onset for legato", () => {
    const clean: RollNoteRef[] = [
      { event: 1, member: 0, start: 0, duration: 0.25, velocity: 96, lane: 60 },
      { event: 2, member: 0, start: 1, duration: 0.5, velocity: 96, lane: 64 },
      { event: 3, member: 0, start: 2, duration: 0.5, velocity: 96, lane: 67 },
    ];
    const changes = legatoNoteChanges(clean, 0);
    expect(changes).toEqual([
      { action: "update", event_id: 1, member: 0, duration: "1q" },
      { action: "update", event_id: 2, member: 0, duration: "1q" },
    ]);
  });

  it("ramps, scales, and compresses velocities within MIDI 1..127", () => {
    const flat: RollNoteRef[] = [
      { event: 1, member: 0, start: 0, duration: 0.5, velocity: 40, lane: 60 },
      { event: 2, member: 0, start: 1, duration: 0.5, velocity: 40, lane: 64 },
      { event: 3, member: 0, start: 2, duration: 0.5, velocity: 120, lane: 67 },
    ];
    expect(rampVelocityChanges(flat)).toEqual([
      { action: "update", event_id: 2, member: 0, velocity: 80 },
    ]);

    const scaled = scaleVelocityChanges(notes, 150);
    expect(scaled).toEqual([
      { action: "update", event_id: 1, member: 0, velocity: 60 },
      { action: "update", event_id: 2, member: 0, velocity: 120 },
      { action: "update", event_id: 3, member: 0, velocity: 127 },
    ]);

    const compressed = compressVelocityChanges(notes, 80, 0.5);
    expect(compressed).toEqual([
      { action: "update", event_id: 1, member: 0, velocity: 60 },
      { action: "update", event_id: 3, member: 0, velocity: 100 },
    ]);
  });
});

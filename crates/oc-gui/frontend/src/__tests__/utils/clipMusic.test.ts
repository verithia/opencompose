import { expect, it } from "vitest";
import { applyChange } from "../../stores/editSubtree";
import { rollTiming, timedSounds, type Part, type Step } from "../../utils/clipMusic";
import { createProjectClock } from "../../utils/projectClock";

const clock = createProjectClock({
  tempo: 120, time_signature: { numerator: 4, denominator: 4 },
  tempo_map: [], time_sig_map: [], key: null, key_map: [], swing: null,
});
type Event = Part["events"][number];
const note = (id: number, duration = { num: 1, den: 3 }): Event => ({
  id, kind: { Notes: { pitches: [{ note: "C", accidental: "Natural", octave: 4 }], performance: { duration } } },
});
const replace = (before: Event[], ...put: [index: number, event: Event][]): Event[] =>
  applyChange(before, { Items: { len: before.length, put: put.map(([i, event]) => [i, { Set: event }]) } }) as Event[];

it("reuses timing entries around a chord edit in a long clip", () => {
  const events = Array.from({ length: 590 }, (_, i) => note(i + 1));
  const prior = rollTiming(events, "Follow", clock, 0);
  const changed = note(events[587].id);
  changed.kind.Notes!.pitches.push({ note: "E", accidental: "Flat", octave: 4 });
  const next = replace(events, [587, changed]);
  const updated = rollTiming(next, "Follow", clock, 0, prior);

  expect(updated.entries.filter((entry, i) => entry !== prior.entries[i])).toEqual([updated.entries[587]]);
  expect(updated.entries[587].sound).toMatchObject({ pitches: changed.kind.Notes!.pitches });
  expect(updated.entries).toEqual([...timedSounds({ events: next }, "Follow", clock, 0, true)]);

  const detached = rollTiming([...next], "Follow", clock, 0, updated);
  expect(detached.entries[0]).not.toBe(updated.entries[0]);
  expect(detached.entries).toEqual(updated.entries);
});

it.each(["Follow", { Fixed: { num: 1, den: 4 } }] as Step[])(
  "propagates a trim only until its cursor converges in %j mode", mode => {
    const events = [
      note(1), note(2), { id: 3, kind: { Rest: { duration: { num: 1, den: 6 } } } },
      note(4), { ...note(5), position: { bar: 2, beat: 1, subdivision: 0 } },
      note(6), note(7), note(8),
    ];
    const before = rollTiming(events, mode, clock, 0);
    const next = replace(events, [1, note(2, { num: 1, den: 2 })], [6, note(70)]);
    const after = rollTiming(next, mode, clock, 0, before);

    expect(after.entries.map((entry, i) => entry !== before.entries[i] ? i : -1).filter(i => i >= 0))
      .toEqual(mode === "Follow" ? [1, 2, 3, 4, 6] : [1, 6]);
    expect(after.entries).toEqual(rollTiming(next, mode, clock, 0).entries);
    expect(after.entries[4].start).toBe(4);

    const movedOrigin = rollTiming(next, mode, clock, 8, after);
    expect(movedOrigin.entries[0]).not.toBe(after.entries[0]);
    expect(movedOrigin.entries).toEqual(rollTiming(next, mode, clock, 8).entries);
  },
);

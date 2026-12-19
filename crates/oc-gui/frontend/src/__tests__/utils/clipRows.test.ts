import { describe, expect, it, vi } from "vitest";
import { clipPosition, clipRows, reusableClips } from "../../utils/clipRows";
import { createProjectClock } from "../../utils/projectClock";
import { expand } from "../../stores/editSubtree";
import { indexClipUses } from "../../utils/clipUses";
import { changedSlots } from "../../utils/retainedSlots";

const at = (bar: number, beat: number, subdivision = 0) => ({ bar, beat, subdivision });
const clock = createProjectClock({
  tempo: 120, time_signature: { numerator: 4, denominator: 4 },
  tempo_map: [{ position: at(2, 1), bpm: 60 }],
  time_sig_map: [{ position: at(3, 1), numerator: 7, denominator: 8 }],
  key: null, key_map: [], swing: null,
});
const point = (num: number, den: number, millis = 0, anchor?: ReturnType<typeof at>) => ({
  ...(anchor ?? at(1, 1)),
  exact: {
    anchored: !!anchor, musical: { num, den }, has_musical: true,
    time: { mantissa: millis, scale: 3 }, has_time: millis !== 0,
  },
});

describe("authored timeline rows", () => {
  it("resolves shared clips once per placement, keeping source rows and instrument groups", () => {
    const notes = { instruments: [{ name: "Upper" }, { name: "Lower" }] };
    const clip = { id: 4, name: "Duet", color: "#abcdef", content: { Instrument: notes } };
    const placement = {
      id: 5, name: "Theme", content: { Shared: { id: 4, name: "Duet" } }, muted: false,
      pass: { start: point(1, 96), end: point(385, 96) },
      offset: { Quarters: { num: 1, den: 8 } }, loop_length: { Quarters: { num: 17, den: 2 } },
    };
    const again = {
      ...placement, id: 6, name: null, muted: true, content: { Shared: { id: null, name: "Duet" } },
      pass: { start: at(3, 2, 1), end: at(4, 1) }, offset: null, loop_length: null,
    };
    const project = {
      buses: [], clips: [clip], tracks: [
        { id: 1, name: "Keys", color: "#123456", muted: true, placements: [placement, again] },
        { id: 2, name: "Spare", muted: false, placements: [] },
      ],
    };
    const rows = clipRows(project, clock);
    expect(rows.map(row => row.name)).toEqual(["Keys", "Spare"]);
    expect(rows[0]).toMatchObject({ id: 1, color: "#123456", muted: true });
    expect(rows[1].placements).toEqual([]);
    const [first, second] = rows[0].placements;
    expect(rows[0].placements).toHaveLength(2);
    expect(first).toMatchObject({
      id: 5, label: "Theme", clipName: "Duet", kind: "notes", color: "#abcdef", muted: false,
      start: 1 / 96, end: 1 / 96 + 8.5, offset: 0.125,
    });
    expect(first.pass).toBeCloseTo(4);
    expect(second).toMatchObject({ id: 6, label: "Duet", start: 8.625, end: 11.5, offset: 0, muted: true });
    expect(first.data).toBe(notes);
    expect(second.data).toBe(notes);
  });

  it("resolves positions only on the edited track in a large project", () => {
    const quarterAt = vi.fn(clock.quarterAt);
    const countedClock = { ...clock, quarterAt };
    const clips = [{ id: 1, name: "Theme", content: { Instrument: { instruments: [] } } }];
    const tracks = Array.from({ length: 64 }, (_, row) => ({
      id: row + 2, name: `Track ${row}`, muted: false,
      placements: Array.from({ length: 64 }, (_, index) => ({
        id: 100 + row * 64 + index,
        content: { Shared: { id: 1, name: "Theme" } },
        pass: { start: at(1, 1), end: at(2, 1) },
      })),
    }));
    const project = { buses: [], clips, tracks };
    const before = clipRows(project, countedClock);
    expect(quarterAt).toHaveBeenCalledTimes(8192);
    quarterAt.mockClear();

    const changed = tracks.map((row, index) => index === 20 ? { ...structuredClone(row), muted: true } : row);
    const after = clipRows({ ...project, tracks: changed }, countedClock, before);
    expect(quarterAt).toHaveBeenCalledTimes(128);
    expect(after.filter((row, index) => row !== before[index])).toEqual([after[20]]);
    expect(after[20].placements).toBe(before[20].placements);
    expect(after[20].muted).toBe(true);
    expect(clipRows({ ...project, tracks: changed }, countedClock, after)).toBe(after);
  });

  it("projects only the changed slot on a same-row move or mute and shares placements on a row mute", () => {
    const quarterAt = vi.fn(clock.quarterAt);
    const counted = { ...clock, quarterAt };
    const pass = { start: at(1, 1), end: at(2, 1) };
    const clips = [{ id: 3, name: "Theme", content: { Instrument: {} } }];
    const placements = Array.from({ length: 128 }, (_, i) => ({
      id: 10 + i, muted: false, pass, content: { Shared: { id: 3, name: "Theme" } },
    }));
    const tracks = [{ id: 1, name: "Lead", muted: false, placements }, { id: 2, name: "Empty", muted: false, placements: [] }];
    const project = { tracks, clips, buses: [] };
    const before = clipRows(project, counted);
    quarterAt.mockClear();
    const mutedTrack = { ...tracks[0], muted: true };
    const mutedTracks = expand(tracks, [mutedTrack], { length: 2, changed: [0] })!;
    const mutedRow = clipRows({ ...project, tracks: mutedTracks }, counted, before);
    expect(mutedRow[0].muted).toBe(true);
    expect(mutedRow[0].placements).toBe(before[0].placements);
    expect(quarterAt).not.toHaveBeenCalled();

    let currentTracks = mutedTracks;
    let currentRows = mutedRow;
    for (const item of [
      { ...placements[14], pass: { ...pass, start: at(1, 2) } },
      { ...placements[14], pass: { ...pass, start: at(1, 2) }, muted: true },
    ]) {
      const current = currentTracks[0];
      const nextPlacements = expand(current.placements, [item], { length: placements.length, changed: [14] })!;
      const after = expand(currentTracks, [{ ...current, placements: nextPlacements }], { length: 2, changed: [0] })!;
      quarterAt.mockClear();
      const rows = clipRows({ ...project, tracks: after }, counted, currentRows);
      expect(quarterAt).toHaveBeenCalledTimes(2);
      expect(rows).toEqual(clipRows({ ...project, tracks: after }, clock));
      expect(rows[0].placements[14]).toMatchObject({ id: 24, start: 1, muted: item.muted });
      expect(rows[0].placements[15]).toBe(currentRows[0].placements[15]);
      expect(rows[1]).toBe(before[1]);
      expect(changedSlots(currentRows[0].placements, rows[0].placements)).toEqual([14]);
      currentRows = rows;
      currentTracks = after;
    }
  });

  it("falls back if raw and projected slots differ or a slot changes its definition binding", () => {
    const pass = { start: at(1, 1), end: at(2, 1) };
    const theme = { id: 1, name: "Theme", content: { Instrument: {} } };
    const spare = { id: 2, name: "Spare", content: { Instrument: {} } };
    const plays = (id: number, clip: number, name: string) => ({
      id, name, pass, content: { Shared: { id: clip, name } },
    });
    const placements = [plays(10, 3, "Missing"), plays(11, 1, "Theme"), plays(12, 2, "Spare")];
    const track = { id: 4, name: "Lead", placements };
    const project = { tracks: [track], clips: [theme, spare], buses: [] };
    const before = clipRows(project, clock);
    expect(before[0].placements.map(item => item.id)).toEqual([11, 12]);
    const updated = { ...placements[1], name: "Updated" };
    const sparse = expand(placements, [updated], { length: 3, changed: [1] })!;
    const unresolved = { ...project, tracks: [{ ...track, placements: sparse }] };
    const after = clipRows(unresolved, clock, before);
    expect(after).toEqual(clipRows(unresolved, clock));
    expect(after[0].placements.map(item => item.label)).toEqual(["Updated", "Spare"]);
    expect(after[0].placements[1]).toBe(before[0].placements[1]);

    const resolved = expand(sparse, [plays(10, 1, "Theme")], { length: 3, changed: [0] })!;
    const all = { ...project, tracks: [{ ...track, placements: resolved }] };
    const present = clipRows(all, clock, after);
    const rebound = expand(resolved, [plays(10, 2, "Spare")], { length: 3, changed: [0] })!;
    const reboundProject = { ...project, tracks: [{ ...track, placements: rebound }] };
    const next = clipRows(reboundProject, clock, present);
    expect(next).toEqual(clipRows(reboundProject, clock));
    expect(next[0].placements.map(item => item.clipId)).toEqual([2, 1, 2]);
    expect(next[0].placements[2]).toBe(present[0].placements[2]);
  });

  it("refreshes renamed and missing bindings while retaining unrelated definition and row identities", () => {
    const theme = { id: 3, name: "Theme", content: { Instrument: {} } };
    const spare = { id: 4, name: "Spare", content: { Instrument: {} } };
    const pass = { start: at(1, 1), end: at(2, 1) };
    const tracks = [
      { id: 1, name: "Referenced", placements: [
        { id: 10, content: { Shared: { id: null, name: "Renamed" } }, pass },
        { id: 11, content: { Shared: { id: 3, name: "Theme" } }, pass },
      ] },
      { id: 2, name: "Other", placements: [{ id: 12, content: { Shared: { id: 4, name: "Spare" } }, pass }] },
    ];
    const initial = { tracks, clips: [theme, spare], buses: [] };
    const changed = { ...initial, clips: [{ ...theme, name: "Renamed" }, spare] };
    const before = clipRows(initial, clock);
    const after = clipRows(changed, clock, before);
    expect(before[0].placements.map(item => item.id)).toEqual([11]);
    expect(after[0].placements.map(item => [item.id, item.clipName])).toEqual([[10, "Renamed"], [11, "Renamed"]]);
    expect(after[1]).toBe(before[1]);
    expect(reusableClips(changed).get(4)).toBe(reusableClips(initial).get(4));
    expect(clipRows(initial, clock, after)[0].placements.map(item => item.id)).toEqual([11]);
  });

  it("keeps the catalogue index for a sparse clip replacement and reprojects only its uses", () => {
    const inspected = vi.fn();
    const notes = { Instrument: { instruments: [{ name: "Lead" }] } };
    const theme = { id: 1, name: "Theme", content: notes };
    const clips = [theme, ...Array.from({ length: 512 }, (_, i) => new Proxy({
      id: i + 2, name: `Spare ${i}`, content: notes,
    }, {
      get(target, key) {
        if (key === "id" || key === "name") inspected();
        return Reflect.get(target, key);
      },
    }))];
    const pass = { start: at(1, 1), end: at(2, 1) };
    const tracks = [
      { id: 1000, name: "Lead", placements: [{ id: 5000, content: { Shared: { id: 1, name: "Theme" } }, pass }] },
      { id: 1001, name: "Spare", placements: [{ id: 5001, content: { Shared: { id: 512, name: "Spare 510" } }, pass }] },
    ];
    const initial = { buses: [], tracks, clips };
    const before = clipRows(initial, clock);
    const beforeDefinitions = reusableClips(initial);
    const spare = beforeDefinitions.get(512);
    expect(inspected).toHaveBeenCalled();
    inspected.mockClear();

    const edited = { ...theme, content: { Instrument: { instruments: [{ name: "Harmony" }] } } };
    const nextClips = expand(clips, [edited], { length: clips.length, changed: [0] })!;
    const next = { ...initial, clips: nextClips };
    const after = clipRows(next, clock, before);
    const definitions = reusableClips(next);
    expect(inspected).not.toHaveBeenCalled();
    expect(after[0].placements[0].data).toBe(edited.content.Instrument);
    expect(after[1]).toBe(before[1]);
    expect(definitions.get(512)).toBe(spare);
    expect(definitions.get(1)?.data).toBe(edited.content.Instrument);
    expect(beforeDefinitions.get(1)?.data).toBe(notes.Instrument);
    expect([...definitions.values()].map(clip => clip.id)).toEqual(clips.map(clip => clip.id));
  });

  it("keeps other placement bindings untouched when a row receives one retained slot", () => {
    const pass = { start: at(1, 1), end: at(2, 1) };
    const project = { buses: [], tracks: [{
      id: 1, name: "Many inline clips",
      placements: Array.from({ length: 128 }, (_, index) => ({
        id: index + 1, pass,
        content: { Inline: { id: index + 1000, name: `Clip ${index}`, content: { Instrument: {} } } },
      })),
    }, { id: 2, name: "Other row", placements: [] }] };
    const [firstRow, otherRow] = clipRows(project, clock);
    const inspected = vi.fn();
    const coldItem = new Proxy(firstRow.placements[127], {
      get(target, key) {
        inspected();
        return Reflect.get(target, key);
      },
    });
    const initial = { ...firstRow, placements: [...firstRow.placements.slice(0, -1), coldItem] };
    const before = [initial, otherRow];
    const index = indexClipUses();
    const first = index(before);
    const oldUses = first.byClip.get(1127)!;
    const oldChanged = first.byPlacement.get(1)!;
    const item = { ...oldChanged.item, muted: true };
    const placements = expand(initial.placements, [item], { length: 128, changed: [0] })!;
    const row = { ...initial, name: "Edited row", placements };
    const after = expand(before, [row], { length: before.length, changed: [0] })!;
    inspected.mockClear();

    const current = index(after);
    expect(current.byClip.count(1127)).toBe(1);
    expect(current.byPlacement.has(128)).toBe(true);
    expect(inspected).not.toHaveBeenCalled();
    expect(current.byPlacement.get(1)).toEqual({ row, rowIndex: 0, item });
    expect(current.byPlacement.get(128)?.row).toBe(row);
    expect(current.byPlacement.get(128)?.item).toBe(coldItem);
    expect(oldChanged.row).toBe(initial);
    expect(oldChanged.item.muted).not.toBe(true);
    expect(oldUses[0].row).toBe(initial);
    expect(oldUses[0].rowIndex).toBe(0);

    const sort = vi.spyOn(Array.prototype, "sort");
    const nextUses = current.byClip.get(1127);
    const sorts = sort.mock.calls.length;
    sort.mockRestore();
    expect(sorts).toBe(0);
    expect(nextUses).not.toBe(oldUses);
    expect(nextUses?.[0].row).toBe(row);
    expect(nextUses?.[0]).toBe(current.byPlacement.get(128));
    expect(current.byClip.get(1127)).toBe(nextUses);
    expect(oldUses[0].row).toBe(initial);

    const rebound = { ...item, clipId: 1127 };
    const reboundPlacements = expand(placements, [rebound], { length: 128, changed: [0] })!;
    const reboundRows = expand(after, [{ ...row, placements: reboundPlacements }], {
      length: after.length, changed: [0],
    })!;
    const changed = index(reboundRows);
    expect(changed.byClip.count(1000)).toBeUndefined();
    expect(changed.byClip.count(1127)).toBe(2);
    expect(changed.byClip.first(1127)?.item).toBe(rebound);
  });

  it("updates both sparse move rows without ordering requested clip uses during publication", () => {
    const pass = { start: at(1, 1), end: at(2, 1) };
    const tracks = Array.from({ length: 128 }, (_, i) => ({
      id: i + 1, name: `Row ${i}`, placements: [
        { id: i + 10, content: { Shared: { id: 1, name: "Common" } }, pass },
        { id: i + 1000, content: { Shared: { id: 2, name: "Other" } }, pass },
      ],
    }));
    const clips = [
      { id: 1, name: "Common", content: { Instrument: {} } },
      { id: 2, name: "Other", content: { Instrument: {} } },
    ];
    const inspected = vi.fn();
    const project = { buses: [], tracks, clips };
    const before = clipRows(project, clock).map((row, index) =>
      index === 63 ? new Proxy(row, {
        get(target, key) {
          inspected();
          return Reflect.get(target, key);
        },
      }) : row);
    const index = indexClipUses();
    const retained = index(before).byPlacement.get(73);
    inspected.mockClear();
    const first = before[0];
    const last = before[127];
    const moved = first.placements[0];
    const after = expand(before, [
      { ...first, placements: first.placements.slice(1) },
      { ...last, placements: [...last.placements, moved] },
    ], { length: before.length, changed: [0, 127] })!;
    const { uses, count, firstUse, sorts } = (() => {
      const sort = vi.spyOn(Array.prototype, "sort");
      try {
        const uses = index(after);
        const count = uses.byClip.count(1);
        const firstUse = uses.byClip.first(1);
        return { uses, count, firstUse, sorts: sort.mock.calls.length };
      } finally {
        sort.mockRestore();
      }
    })();
    expect(sorts).toBe(0);
    expect(inspected).not.toHaveBeenCalled();
    expect(count).toBe(128);
    expect(firstUse?.item.id).toBe(11);
    expect(uses.row(1)).toBe(after[0]);
    expect(uses.row(64)).toBe(before[63]);
    expect(uses.row(128)).toBe(after[127]);
    expect(uses.byPlacement.get(73)).toBe(retained);
    expect(uses.byPlacement.get(10)?.rowIndex).toBe(127);
    expect(uses.byClip.get(1)?.at(-1)?.item).toBe(moved);

    const reordered = index([after[127], ...after.slice(0, 127)]);
    expect(reordered.byClip.first(1)?.rowIndex).toBe(0);
    expect(reordered.byClip.get(1)?.slice(0, 2).map(use => use.item.id)).toEqual([137, 10]);
    expect(reordered.row(128)).toBe(after[127]);

    const removed = index([after[127], ...after.slice(1, 127)]);
    expect(removed.row(1)).toBeUndefined();
    expect(removed.byPlacement.has(1000)).toBe(false);
    expect(removed.byClip.count(1)).toBe(128);
  });

  it("moves shared clip invalidation to the new row without changing an earlier snapshot", () => {
    const clip = { id: 3, name: "Line", color: "#aaaaaa", content: { Instrument: {} } };
    const pass = { start: at(1, 1), end: at(2, 1) };
    const placement = { id: 4, content: { Shared: { id: 3, name: "Line" } }, pass };
    const tracks = [
      { id: 1, name: "A", placements: [placement] },
      { id: 2, name: "B", placements: [] },
    ];
    const project = { tracks, clips: [clip], buses: [] };
    const before = clipRows(project, clock);
    const clips = expand(project.clips, [{ ...clip, color: "#bbbbbb" }], { length: 1, changed: [0] })!;
    const revision = { ...project, clips };
    const edited = clipRows(revision, clock, before);
    const moved = expand(tracks, [
      { ...tracks[0], placements: [] }, { ...tracks[1], placements: [placement] },
    ], { length: 2, changed: [0, 1] })!;
    const after = clipRows({ ...revision, tracks: moved }, clock, edited);
    const recolored = expand(clips, [{ ...clip, color: "#cccccc" }], { length: 1, changed: [0] })!;
    const alternative = { ...project, clips: recolored };
    const latest = clipRows({ ...alternative, tracks: moved }, clock, after);
    expect(latest[1].placements[0].color).toBe("#cccccc");
    expect(latest[0]).toBe(after[0]);
    expect(clipRows(alternative, clock, edited)[0].placements[0].color).toBe("#cccccc");
    expect(edited[0].placements[0].color).toBe("#bbbbbb");
  });

  it("projects inline sample offsets backwards and total loop time forwards across tempo changes", () => {
    const sample = { sample: "media/hit.wav" };
    const placement = {
      id: 2, content: { Inline: { id: 3, name: "Pickup", content: { Sample: sample } } },
      pass: { start: point(-1, 2, 125, at(2, 1)), end: at(3, 1) },
      offset: { Seconds: { mantissa: 25, scale: 2 } },
      loop_length: { Seconds: { mantissa: 5125, scale: 3 } },
    };
    const next = { ...placement, id: 4, pass: { start: point(4, 1, 125), end: at(3, 1) } };
    const project = { buses: [], tracks: [{ id: 1, name: "Audio", placements: [placement, next] }] };
    const [a, b] = clipRows(project, clock)[0].placements;
    expect(a).toMatchObject({
      start: 3.75, end: 9, pass: 4.25, offset: 0.5, kind: "sample", file: "media/hit.wav", label: "Pickup",
    });
    expect(a.data).toBe(sample);
    expect(b.start).toBe(4.125);
    expect(b.offset).toBe(0.375);
    expect(b.end).toBe(9.25);
  });

  it("resolves elapsed event time after musical time, including before the project origin", () => {
    expect(clipPosition(point(1, 2, 750), clock, 3)).toBe(1.5);
    expect(clipPosition(point(0, 1, 250), clock, -1)).toBe(0.5);
    expect(clipPosition(point(1, 2, -500, at(2, 1)), clock)).toBe(4);
    expect(clipPosition(point(0, 1, 2250), clock)).toBe(4.25);
  });

  it.each([
    [{ ClipParameter: { clip: "kit", instrument: "kick", parameter: { SchemaPath: ["named_plugin_61752e78_4761696e"] } } },
      "clip(kit).kick.Gain"],
    [{ BusMix: { bus: "room", control: "Vol" } }, "bus(room).vol"],
    [{ PresetParameter: { preset: "keys", parameter: { Hosted: { label: "Cutoff", id: 7 } } } }, 'preset(keys)."Cutoff"#7'],
    [{ BusEffect: { bus: "Side bus", effect: { Label: "tone" }, parameter: { SchemaPath: ["eq", "gain"] } } },
      'bus("Side bus").fx(tone).eq.gain'],
    [{ ClipMix: { clip: "kit", instrument: "kick", output: "Main", control: "Pan" } }, "clip(kit).kick.out(main).mix.pan"],
  ] as const)("identifies automation targets without flattening their point data (%s)", (target, address) => {
    const automation = { target, points: [{ position: point(1, 3) }] };
    const inline = { id: 1, name: "Sweep", content: { Automation: automation } };
    const placement = { id: 2, content: { Inline: inline }, pass: { start: at(1, 1), end: at(2, 1) } };
    const project = { buses: [], tracks: [{ id: 3, name: "Control", placements: [placement] }] };
    const [item] = clipRows(project, clock)[0].placements;
    expect(item).toMatchObject({ label: "Sweep", kind: "automation", target: address });
    expect(item.data).toBe(automation);
  });
});

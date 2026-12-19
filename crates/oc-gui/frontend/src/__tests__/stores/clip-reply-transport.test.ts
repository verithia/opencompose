import { gzipSync, strToU8 } from "fflate";
import { expect, it, vi } from "vitest";
import { associateEditAuthored, expandClipReply, type PlainEditReply } from "../../stores/clipReply";
import { unpackEditReply, type PackedEditReply } from "../../stores/clipReplyTransport";
import { applyChange, expand, type Change, type Slots } from "../../stores/editSubtree";
import { store } from "../../stores/project";
import { changedSlots } from "../../utils/retainedSlots";
import { invokeMock, makeSnapshot } from "../setup";

const empty = { length: 0, changed: [] };
const retain = { length: 1, changed: [] };
const source = '@project "Demo"\n';
const addition = "// Preserve ♪ while decoding the history payload.\n".repeat(1_024);
const base = { document_start: 4, revision: 10, save_epoch: 2, content_epoch: 15, workspace_epoch: 9 };

function old() {
  return { ...makeSnapshot(), ...base, file_path: "/music/demo.ocp", dsl_source: source };
}

function reply(): PlainEditReply {
  const before = old();
  return {
    ...before,
    revision: 11, content_epoch: 16, dsl_source: addition,
    project: { ...before.project, name: "Edited", presets: [] },
    edit_patch: {
      base, audio: empty, audio_clips: [], prefix: source.length, suffix: 0, authored: null,
      score: { tracks: empty, definitions: empty, presets: retain, buses: empty },
    },
  };
}

function pack(reply: PlainEditReply): PackedEditReply {
  const { project, authored, dsl_source, edit_patch, clip_solo_tracks, packed_edit: _, ...header } = reply;
  const raw = strToU8(JSON.stringify({ project, authored, dsl_source, edit_patch, clip_solo_tracks }));
  const bytes = gzipSync(raw);
  return {
    ...header,
    packed_edit: {
      codec: "gzip",
      raw_bytes: raw.length,
      data: btoa(String.fromCharCode(...bytes)),
    },
  };
}

it("decodes the compressed body before expanding score slots and preserves the outer stamps", () => {
  const before = old();
  const patch = reply();
  const packed = pack(patch);
  expect(unpackEditReply(packed)).toEqual(patch);
  const decoded = expandClipReply(packed, base, undefined, before.project, before.dsl_source);
  expect(decoded?.project.presets).toBe(before.project.presets);
  expect(decoded?.project.name).toBe("Edited");
  expect(decoded?.workspace_epoch).toBe(base.workspace_epoch);
  expect(decoded?.dsl_source).toBe(source + addition);
});

it("refuses inconsistent declared lengths, corrupt gzip trailers, and bytes beyond the cap", () => {
  const packed = pack(reply());
  const zip = packed.packed_edit;
  expect(unpackEditReply({ ...packed, packed_edit: { ...zip, raw_bytes: zip.raw_bytes + 1 } })).toBeUndefined();
  expect(unpackEditReply({ ...packed, packed_edit: { ...zip, raw_bytes: 32 * 1024 * 1024 + 1 } })).toBeUndefined();

  const bad = Uint8Array.from(atob(zip.data), byte => byte.charCodeAt(0));
  bad[bad.length - 8] ^= 1;
  expect(unpackEditReply({ ...packed, packed_edit: { ...zip, data: btoa(String.fromCharCode(...bad)) } })).toBeUndefined();
  expect(unpackEditReply({ ...packed, packed_edit: { ...zip, data: "AAAA." } })).toBeUndefined();
});

it("associates an authored receipt after expansion against its exact base", () => {
  const before = { ...old(), authored: { playback_gap: null, project: { tracks: [], buses: [], clips: [], presets: [] } } };
  const changed = reply();
  changed.authored = { ...before.authored, project: { ...before.authored.project } };
  const scoreOnly = changed.edit_patch!;
  const ids = [23, 31];
  Object.assign(before.authored, { dormant_hosted_automation: ids });
  changed.clip_solo_tracks = [42];
  changed.edit_patch = { ...scoreOnly, reuse_dormant: true, authored: { tracks: empty, definitions: empty, presets: empty, buses: empty } };
  const packed = pack(changed);
  let marked: PlainEditReply["authored"];
  associateEditAuthored(packed, authored => { marked = authored; });

  expect(expandClipReply(packed, { ...base, revision: 9 }, before.authored, before.project, source)).toBeUndefined();
  expect(marked).toBeUndefined();
  // A refused packet cannot annotate a future recovery snapshot.
  const accepted = pack(changed);
  associateEditAuthored(accepted, authored => { marked = authored; });
  const decoded = expandClipReply(accepted, base, before.authored, before.project, source);
  expect(decoded?.authored).toBeDefined();
  expect(marked).toBe(decoded?.authored);
  expect(decoded?.authored?.dormant_hosted_automation).toBe(ids);
  expect(decoded?.clip_solo_tracks).toEqual([42]);
});

it.each(["undo", "agent"] as const)("adopts a compressed %s reply without a project read", async delivery => {
  const before = old();
  const packed = pack(reply());
  invokeMock.mockReset();
  invokeMock.mockImplementation(async command => {
    if (command === "get_project") return before;
    if (command === "history_undo") return { status: "applied", snapshot: packed };
    if (command === "get_undo_state") return { can_undo: true, can_redo: false };
    throw new Error(String(command));
  });
  await store.initProject();
  invokeMock.mockClear();
  if (delivery === "undo") await store.undo();
  else expect(store.applyAgentEditReply(packed)).toBe(true);
  expect(store.dslSource()).toBe(source + addition);
  expect(store.project.name).toBe("Edited");
  expect(invokeMock.mock.calls.filter(([command]) => command === "get_project")).toHaveLength(0);
  expect(invokeMock.mock.calls.filter(([command]) => command === "history_undo"))
    .toHaveLength(delivery === "undo" ? 1 : 0);
});

it("reads once after receiving an invalid packed agent edit", async () => {
  const before = old();
  const after = { ...before, revision: 11, content_epoch: 16, dsl_source: source + addition };
  const broken = pack(reply());
  broken.packed_edit.raw_bytes += 1;
  let current = before;
  invokeMock.mockReset();
  invokeMock.mockImplementation(async command => {
    if (command === "get_project") return current;
    if (command === "get_undo_state") return { can_undo: true, can_redo: false };
    throw new Error(String(command));
  });
  await store.initProject();
  invokeMock.mockClear();
  current = after;
  expect(await store.applyAgentEditReply(broken)).toBe(true);
  expect(store.dslSource()).toBe(after.dsl_source);
  expect(invokeMock.mock.calls.filter(([command]) => command === "get_project")).toHaveLength(1);
});

it.each([true, false])("applies only edited descendants and disjoint text spans, packed=%s", compressed => {
  const prev = old().project;
  const untouched = { pitch: 64 };
  Object.assign(prev.presets[0], { name: "one", test: [{ pitch: 60 }, untouched], color: "red" });
  const patch = reply();
  patch.dsl_source = "";
  if (compressed) patch.project.name = addition;
  Object.assign(patch.edit_patch!, { prefix: 0, text_edits: [[2, 1, "a"], [3, 1, "b"]] });
  patch.edit_patch!.score.presets = { ...retain, edits: [[0, { Fields: {
    remove: ["color"], put: [["test", { Items: { len: 2, put: [[0, { Fields: {
      remove: [], put: [["pitch", { Set: 61 }]],
    } }]] } }]],
  } }]] };
  const result = expandClipReply(compressed ? pack(patch) : patch, base, undefined, prev, "🎹0123456");
  expect(result?.dsl_source).toBe("🎹a123b56");
  const next = result!.project.presets[0];
  expect(next).not.toHaveProperty("color");
  expect(next).toHaveProperty("test.0.pitch", 61);
  expect(Reflect.get(next, "test")[1]).toBe(untouched);
  expect(prev.presets[0]).toHaveProperty("test.0.pitch", 60);
});

it("rejects malformed plain and packed subtrees and UTF-16 splits", () => {
  const prev = old().project;
  const patch = reply();
  patch.edit_patch!.score.presets = { ...retain, edits: [[0, { Splice: { len: 1, start: 0, remove: 1, insert: [] } }]] };
  for (const receipt of [patch, pack(patch)]) {
    expect(expandClipReply(receipt, base, undefined, prev, source)).toBeUndefined();
  }
  const broken = reply();
  broken.edit_patch!.prefix = 1;
  expect(expandClipReply(broken, base, undefined, prev, "🎹")).toBeUndefined();
});

it("deletes and restores distant events by base index and retains intervening events", () => {
  const prev = old().project;
  const events = Array.from({ length: 4_000 }, (_, at) => ({ at, pitch: 60 }));
  Object.assign(prev.presets[0], { events });
  const packet = (len: number, ranges: [number, number, unknown[]][]) => {
    const patch = reply();
    patch.edit_patch!.score.presets = { ...retain, edits: [[0, { Fields: {
      remove: [], put: [["events", { SpliceRanges: { len, ranges } }]],
    } }]] };
    return patch;
  };
  const receipt = packet(events.length, [[200, 1, []], [3_600, 1, []]]);
  const decoded = expandClipReply(receipt, base, undefined, prev, source);
  const result = Reflect.get(decoded!.project.presets[0], "events");
  expect(result).toEqual(events.filter(({ at }) => at !== 200 && at !== 3_600));
  expect(result[200]).toBe(events[201]);
  expect(result[3_599]).toBe(events[3_601]);
  const undo = packet(result.length, [[200, 0, [events[200]]], [3_599, 0, [events[3_600]]]]);
  const restored = expandClipReply(undo, base, undefined, decoded!.project, source);
  const restoredEvents = Reflect.get(restored!.project.presets[0], "events");
  expect(restoredEvents).toEqual(events);
  expect(restoredEvents[201]).toBe(result[200]);
  expect(restoredEvents[3_601]).toBe(result[3_599]);
  const malformed = packet(events.length, [[200, 2, []], [201, 1, []]]);
  expect(expandClipReply(malformed, base, undefined, prev, source)).toBeUndefined();
  expect(Reflect.get(prev.presets[0], "events")).toBe(events);
});

it("resolves a tempo leaf without replacing other properties or the separate audio column", () => {
  const prev = old().project;
  const audio = [{ name: "keep" }];
  Object.assign(prev.properties, { tempo: 131, audio_clips: audio });
  const frame = reply();
  frame.edit_patch!.score.headers = [["properties", { Fields: { remove: [], put: [["tempo", { Set: 132 }]] } }]];
  frame.edit_patch!.audio = retain;
  const result = expandClipReply(frame, base, undefined, prev, source);
  expect(result?.project.properties.tempo).toBe(132);
  expect(result?.project.properties.audio_clips).toBe(audio);
  expect(prev.properties.tempo).toBe(131);
  const invalid = reply();
  invalid.edit_patch!.score.headers = [["tracks", null]];
  expect(expandClipReply(invalid, base, undefined, prev, source)).toBeUndefined();
});

it("accepts an agent rollback to an earlier audio epoch only at a newer revision", async () => {
  const initial = old();
  invokeMock.mockReset();
  invokeMock.mockImplementation(async cmd => cmd === "get_project" ? initial : {});
  await store.initProject();
  const temporary = { ...reply(), transaction_id: 17 };
  expect(store.applyAgentEditReply(temporary, { provisional: true })).toBe(true);
  expect(store.project.name).toBe("Edited");
  const rollback = reply();
  rollback.edit_patch!.base = { ...base, revision: 11, content_epoch: 16 };
  rollback.edit_patch!.prefix = source.length;
  rollback.project.name = initial.project.name;
  rollback.dsl_source = "";
  rollback.content_epoch = 15;
  rollback.revision = 12;
  invokeMock.mockClear();
  expect(store.applyAgentEditReply(rollback)).toBe(true);
  expect(store.dslSource()).toBe(source);
  expect(store.project.name).toBe(initial.project.name);
  expect(store.applyAgentEditReply({ ...initial, revision: 12, content_epoch: 14 }, { provisional: true })).toBe(false);
  expect(invokeMock.mock.calls.some(([cmd]) => cmd === "get_project")).toBe(false);
});

it.each([false, true])("moves and edits descendants against their original slots, packed=%s", compressed => {
  const prev = old().project;
  const notes = [{ pitch: 64 }];
  const keep = { id: 2 };
  Object.assign(prev.presets[0], { events: [{ notes, gain: 1 }, keep, 3] });
  const packet = (from: number) => {
    const p = reply();
    p.edit_patch!.score.presets = { ...retain, edits: [[0, { Fields: {
      remove: [], put: [["events", { Order: { len: 3, values: [5], slots: {
        length: 4, shifted: [[1, 0, 1], [2, 3, 1]], changed: [1],
        edits: [[2, { Fields: { remove: [], put: [["gain", { Set: 2 }]] } }, from]],
      } } }]],
    } }]] };
    return compressed ? pack(p) : p;
  };
  const result = expandClipReply(packet(0), base, undefined, prev, source);
  const events = Reflect.get(result!.project.presets[0], "events");
  expect(events).toEqual([keep, 5, { notes, gain: 2 }, 3]);
  expect(events[0]).toBe(keep);
  expect(events[2].notes).toBe(notes);
  for (const from of [-1, 0.5, 3]) {
    expect(expandClipReply(packet(from), base, undefined, prev, source)).toBeUndefined();
  }
  expect(prev.presets[0]).toHaveProperty("events.0.gain", 1);
});

it("copies a fixed-layout array once after checking all replacement slots", () => {
  const before = Array.from({ length: 128 }, (_, value) => ({ value }));
  const replacement = { value: 900 };
  const slice = vi.spyOn(before, "slice");
  try {
    const valid: Slots = {
      length: before.length, changed: [8],
      edits: [[11, { Fields: { remove: [], put: [["value", { Set: 901 }]] } }, 11]],
    };
    const after = expand(before, [replacement], valid)!;
    expect(slice).toHaveBeenCalledTimes(1);
    expect(after[8]).toBe(replacement);
    expect(after[11]).toEqual({ value: 901 });
    expect(after[127]).toBe(before[127]);
    expect(before[8].value).toBe(8);
    expect(changedSlots(before, after)).toEqual([8, 11]);
    expect(changedSlots([...before], after)).toBeUndefined();

    slice.mockClear();
    for (const edits of [
      [[8, { Set: replacement }]],
      [[-1, { Set: replacement }]],
      [[128, { Set: replacement }]],
      [[12, { Set: replacement }], [11, { Set: replacement }]],
      [[11, { Set: replacement }], [11, { Set: replacement }]],
    ] satisfies NonNullable<Slots["edits"]>[]) {
      expect(expand(before, [replacement], { ...valid, edits })).toBeUndefined();
    }
    expect(expand(before, [replacement, replacement], { ...valid, changed: [8, 8] })).toBeUndefined();
    const missingEdit = new Array<NonNullable<Slots["edits"]>[number]>(1);
    expect(expand(before, [replacement], { ...valid, edits: missingEdit })).toBeUndefined();
    expect(slice).not.toHaveBeenCalled();
    const shifted = expand(before, [], { length: before.length, changed: [], edits: [[0, { Fields: {
      remove: [], put: [["value", { Set: 901 }]],
    } }, 8]] })!;
    expect(shifted[0]).toEqual({ value: 901 });
    expect(changedSlots(before, shifted)).toBeUndefined();
  } finally {
    slice.mockRestore();
  }
});

it("records the sole changed index of a singleton fixed replacement", () => {
  const before = [{ name: "Owner", value: 1 }];
  const edited: Change = { Fields: { remove: [], put: [["value", { Set: 2 }]] } };
  const expanded = expand(before, [], { length: 1, changed: [], edits: [[0, edited]] })!;
  const nested = applyChange(before, { Items: { len: 1, put: [[0, edited]] } }) as typeof before;
  expect(expanded).toEqual([{ name: "Owner", value: 2 }]);
  expect(nested).toEqual(expanded);
  expect(changedSlots(before, expanded)).toEqual([0]);
  expect(changedSlots(before, nested)).toEqual([0]);
  expect(changedSlots([...before], expanded)).toBeUndefined();
});

it("records nested item replacements against their exact array base", () => {
  const before = [{ value: 1 }, { value: 2 }, { value: 3 }];
  const result = applyChange(before, { Items: { len: 3, put: [[1, { Set: { value: 20 } }]] } });
  expect(Array.isArray(result)).toBe(true);
  if (!Array.isArray(result)) throw new Error("Expected the edited array");
  expect(result[0]).toBe(before[0]);
  expect(result[1]).toEqual({ value: 20 });
  expect(result[2]).toBe(before[2]);
  expect(changedSlots(before, result)).toEqual([1]);
  expect(changedSlots([...before], result)).toBeUndefined();
  expect(() => applyChange(before, { Items: { len: 3, put: [[1, { Set: null }], [1, { Set: true }]] } }))
    .toThrow("Invalid edit subtree");
  expect(before[1]).toEqual({ value: 2 });
});

it("applies a moved track's placement changes to the original track ID", () => {
  const first = { id: 1, name: "First", placements: [{ id: 11 }] };
  const moved = { id: 2, name: "Second", placements: [{ id: 21 }, { id: 22 }] };
  const project = { tracks: [first, moved], presets: [], clips: [], buses: [] };
  const doc = { playback_gap: null, project };
  const frame = reply();
  const next = { ...project, tracks: [{ ...moved, placements: [] }] };
  frame.authored = { ...doc, project: next };
  frame.edit_patch!.authored = { tracks: { length: 2, changed: [0], shifted: [[0, 1, 1]] },
    definitions: empty, presets: empty, buses: empty };
  frame.edit_patch!.placements = [[0, { length: 1, changed: [], shifted: [[1, 0, 1]] }]];
  const result = expandClipReply(frame, base, doc, old().project, source);
  expect(result?.authored?.project.tracks[0].placements[0]).toBe(moved.placements[1]);
  expect(result?.authored?.project.tracks[1]).toBe(first);
  expect(moved.placements).toHaveLength(2);
});

it("packs only the changed text for a large source submission and leaves small edits plain", async () => {
  const { updateClipSource, updateDsl } = await import("../../stores/projectApi");
  const { editText, sourceSplices } = await import("../../stores/editSubtree");
  const { gunzipSync, strFromU8 } = await import("fflate");
  const before = ("// 🎹 " + "a".repeat(60) + "x\n").repeat(65536);
  const after = before.replaceAll("x\n", "y\n");
  const edits = sourceSplices(before, after);
  const patch = { base, source_units: before.length, edits };
  invokeMock.mockResolvedValue(reply());
  for (const submit of [() => updateClipSource(patch, base.revision), () => updateDsl(patch)]) {
    await submit();
    const args = invokeMock.mock.lastCall![1] as {
      sourcePatch: { base: typeof base; source_units: number; edits: {codec: string; data: string; raw_bytes: number} };
    };
    expect(args.sourcePatch.base).toEqual(base);
    expect(args.sourcePatch.source_units).toBe(before.length);
    const packed = args.sourcePatch.edits;
    expect(packed.codec).toBe("gzip");
    expect(packed.data.length).toBeLessThan(64 * 1024);
    const raw = gunzipSync(Uint8Array.from(atob(packed.data), c => c.charCodeAt(0)));
    expect(raw.length).toBe(packed.raw_bytes);
    expect(editText(before, 0, 0, "", JSON.parse(strFromU8(raw)))).toBe(after);
  }
  const small = { ...patch, edits: edits.slice(0, 1) };
  await updateDsl(small);
  expect(invokeMock.mock.lastCall![1]).toEqual({sourcePatch: small});
});

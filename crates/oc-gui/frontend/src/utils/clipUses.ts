import type { ClipRow, ClipRowPlacement } from "./clipRows";
import { changedSlots } from "./retainedSlots";

type ClipUse = { row: ClipRow; rowIndex: number; item: ClipRowPlacement };
type PlacementSlot = { id: number; rowId: number; rowIndex: number; slot: number };
type IndexedRow = { row: ClipRow; index: number; clips: Map<number, PlacementSlot[]> };
type ClipGroup = {
  rows: Map<number, PlacementSlot[]>;
  count: number;
  first?: PlacementSlot;
  ordered?: PlacementSlot[];
};

export function indexClipUses() {
  let indexed = new Map<number, IndexedRow>();
  let previous: ClipRow[] = [];
  const row = (id: number) => indexed.get(id)?.row;
  // Placement IDs are document-wide. Group membership and order belong to
  // slots, while a returned use describes one immutable row publication.
  const placements = new Map<number, PlacementSlot>();
  const groups = new Map<number, ClipGroup>();

  // A held view is immutable. The weak row key lets old publications
  // collect even when their placement bindings remain indexed.
  const rowViews = new WeakMap<IndexedRow, Map<PlacementSlot, ClipUse>>();
  let groupViews = new Map<ClipGroup, ClipUse[]>();

  function read(slot: PlacementSlot): ClipUse {
    const current = indexed.get(slot.rowId)!;
    let views = rowViews.get(current);
    if (!views) {
      views = new Map();
      rowViews.set(current, views);
    }
    const view = views.get(slot);
    if (view) return view;
    const next = { row: current.row, rowIndex: current.index, item: current.row.placements[slot.slot] };
    views.set(slot, next);
    return next;
  }

  const byPlacement = {
    has: (id: number) => placements.has(id),
    get(id: number) {
      const slot = placements.get(id);
      return slot && read(slot);
    },
  };
  const byClip = {
    get size() { return groups.size; },
    has: (clip: number) => groups.has(clip),
    count: (clip: number) => groups.get(clip)?.count,
    first(clip: number) {
      const group = groups.get(clip);
      if (!group) return;
      if (!group.first) {
        for (const [first] of group.rows.values()) {
          if (!group.first || first.rowIndex < group.first.rowIndex) group.first = first;
        }
      }
      return group.first && read(group.first);
    },
    get(clip: number) {
      const group = groups.get(clip);
      if (!group) return;
      const view = groupViews.get(group);
      if (view) return view;
      const ordered = group.ordered ??=
        [...group.rows.values()].sort((a, b) => a[0].rowIndex - b[0].rowIndex).flat();
      const next = ordered.map(read);
      groupViews.set(group, next);
      return next;
    },
  };

  function retire({ row, clips }: IndexedRow) {
    for (const [clip, uses] of clips) {
      for (const slot of uses) placements.delete(slot.id);
      const group = groups.get(clip)!;
      group.count -= uses.length;
      group.rows.delete(row.id);
      if (!group.count) groups.delete(clip);
      else {
        if (group.first?.rowId === row.id) group.first = undefined;
        group.ordered = undefined;
      }
    }
  }

  function add(row: ClipRow, rowIndex: number): IndexedRow {
    const clips = new Map<number, PlacementSlot[]>();
    row.placements.forEach((item, slot) => {
      const use = { id: item.id, rowId: row.id, rowIndex, slot };
      placements.set(item.id, use);
      const uses = clips.get(item.clipId);
      if (uses) uses.push(use);
      else clips.set(item.clipId, [use]);
    });
    for (const [clipId, uses] of clips) {
      let group = groups.get(clipId);
      if (!group) {
        group = { rows: new Map(), count: 0, first: uses[0] };
        groups.set(clipId, group);
      }
      group.rows.set(row.id, uses);
      group.count += uses.length;
      if (group.first && rowIndex < group.first.rowIndex) group.first = uses[0];
      group.ordered = undefined;
    }
    return { row, index: rowIndex, clips };
  }

  function retainsBindings(before: ClipRow, after: ClipRow) {
    if (before.id !== after.id) return false;
    const slots = changedSlots(before.placements, after.placements);
    return slots?.every(slot => {
      const prior = before.placements[slot], next = after.placements[slot];
      return prior.id === next.id && prior.clipId === next.clipId;
    });
  }

  return (rows: ClipRow[]) => {
    // A group view can own several rows. Drop it as a unit on publication,
    // leaving the ordered slots available for the next requested view.
    if (previous !== rows) groupViews = new Map();
    const changed = changedSlots(previous, rows);
    if (changed) {
      const rebuild: number[] = [];
      // Remove changed bindings before adding their replacements, including
      // when a placement is transferred between rows.
      for (const index of changed) {
        const old = indexed.get(previous[index].id)!;
        const row = rows[index];
        if (retainsBindings(old.row, row)) {
          indexed.set(row.id, { ...old, row });
        } else {
          retire(old);
          indexed.delete(old.row.id);
          rebuild.push(index);
        }
      }
      for (const index of rebuild) {
        const row = rows[index];
        indexed.set(row.id, add(row, index));
      }
    } else {
      const next = new Map<number, IndexedRow>();
      for (const row of indexed.values()) {
        if (rows[row.index] !== row.row) retire(row);
      }
      rows.forEach((row, rowIndex) => {
        const old = indexed.get(row.id);
        next.set(row.id, old?.row === row && old.index === rowIndex ? old : add(row, rowIndex));
      });
      indexed = next;
    }
    previous = rows;
    return { row, byPlacement, byClip };
  };
}

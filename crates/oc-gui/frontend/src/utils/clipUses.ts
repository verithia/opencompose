import type { ClipRow, ClipRowPlacement } from "./clipRows";
import { changedSlots } from "./retainedSlots";

type ClipUse = { row: ClipRow; rowIndex: number; item: ClipRowPlacement };
type IndexedRow = { row: ClipRow; index: number; clips: Map<number, ClipUse[]> };
type ClipGroup = {
  rows: Map<number, ClipUse[]>;
  count: number;
  first?: ClipUse;
  ordered?: ClipUse[];
};

export function indexClipUses() {
  let indexed = new Map<number, IndexedRow>();
  let previous: ClipRow[] = [];
  const row = (id: number) => indexed.get(id)?.row;
  // Placement IDs are document-wide. A shared clip still has a separate ID
  // for each use of it.
  const byPlacement = new Map<number, ClipUse>();
  const groups = new Map<number, ClipGroup>();
  const byClip = {
    get size() { return groups.size; },
    has: (clip: number) => groups.has(clip),
    count: (clip: number) => groups.get(clip)?.count,
    first(clip: number) {
      const group = groups.get(clip);
      if (group && !group.first) {
        for (const [first] of group.rows.values()) {
          if (!group.first || first.rowIndex < group.first.rowIndex) group.first = first;
        }
      }
      return group?.first;
    },
    get(clip: number) {
      const group = groups.get(clip);
      if (group && !group.ordered) {
        group.ordered = [...group.rows.values()].sort((a, b) => a[0].rowIndex - b[0].rowIndex).flat();
      }
      return group?.ordered;
    },
  };

  function retire({ row, clips }: IndexedRow) {
    for (const item of row.placements) byPlacement.delete(item.id);
    for (const [clip, uses] of clips) {
      const group = groups.get(clip)!;
      group.count -= uses.length;
      group.rows.delete(row.id);
      if (!group.count) groups.delete(clip);
      else {
        if (group.first?.row === row) group.first = undefined;
        group.ordered = undefined;
      }
    }
  }

  function add(row: ClipRow, rowIndex: number): IndexedRow {
    const clips = new Map<number, ClipUse[]>();
    for (const item of row.placements) {
      const use = { row, rowIndex, item };
      byPlacement.set(item.id, use);
      const uses = clips.get(item.clipId);
      if (uses) uses.push(use);
      else clips.set(item.clipId, [use]);
    }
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

  return (rows: ClipRow[]) => {
    const changed = changedSlots(previous, rows);
    if (changed) {
      // Remove every old slot first so a placement can safely move between rows.
      for (const index of changed) {
        const row = indexed.get(previous[index].id)!;
        retire(row);
        indexed.delete(row.row.id);
      }
      for (const index of changed) {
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

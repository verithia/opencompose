import { batch, createSignal } from "solid-js";
import type { ProjectSnapshot } from "../types/project";
import { changedSlots } from "../utils/retainedSlots";

type Track = NonNullable<ProjectSnapshot["authored"]>["project"]["tracks"][number];
type Option = { id: number; track: number; label: string };
const emptyTracks: Track[] = [];

function createRow(track: Track) {
  const [options, setOptions] = createSignal<Option[]>([]);
  return { id: track.id, options, setOptions };
}

function needsRefresh(before: Track, after: Track) {
  if (before.name !== after.name) return true;
  const slots = changedSlots(before.placements, after.placements);
  return !slots || slots.some(index => {
    const old = before.placements[index];
    const next = after.placements[index];
    return old.id !== next.id || old.name !== next.name;
  });
}

export function createPlacementOptions() {
  let previous = emptyTracks;
  const [rows, setRows] = createSignal<ReturnType<typeof createRow>[]>([]);
  const [count, setCount] = createSignal(0);
  const byId = new Map<number, Option>();
  let size = 0;

  function update(tracks = emptyTracks) {
    const slots = changedSlots(previous, tracks);
    if (slots?.length === 0) return;
    const oldRows = rows();
    const fixed = slots?.every(index => previous[index].id === tracks[index].id);
    batch(() => {
      if (fixed && slots) {
        // Retire all changed slots before inserting, since a placement can change tracks.
        const changed = slots.filter(index => needsRefresh(previous[index], tracks[index]));
        for (const index of changed) {
          const options = oldRows[index].options();
          size -= options.length;
          for (const option of options) byId.delete(option.id);
        }
        for (const index of changed) refresh(oldRows[index], tracks[index]);
      } else {
        const prior = new Map(oldRows.map(row => [row.id, row]));
        byId.clear();
        size = 0;
        const next = tracks.map(track => {
          const row = prior.get(track.id) ?? createRow(track);
          refresh(row, track);
          return row;
        });
        if (next.length !== oldRows.length || next.some((row, index) => row !== oldRows[index])) setRows(next);
      }
      previous = tracks;
      setCount(size);
    });
  }

  function refresh(row: ReturnType<typeof createRow>, track: Track) {
    const old = row.options();
    const prior = new Map(old.map(option => [option.id, option]));
    const next = track.placements.map(placement => {
      const label = track.name + " / " + (placement.name || "#" + placement.id);
      const before = prior.get(placement.id);
      const option = before?.label === label ? before : { id: placement.id, track: track.id, label };
      byId.set(option.id, option);
      return option;
    });
    size += next.length;
    if (old.length !== next.length || next.some((option, index) => option !== old[index])) row.setOptions(next);
  }

  return { update, rows, count, get: (id: number | null) => id === null ? undefined : byId.get(id) };
}

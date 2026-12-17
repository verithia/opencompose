import { createSignal } from "solid-js";
import { isSecondaryClick } from "../stores/gesture";
import { gridDivision, snapQuarterToGrid } from "../stores/grid";
import { beginPointerDrag } from "../utils/pointerDrag";
import { holdDocumentWrite } from "../stores/documentAdmission";
import type { ClipNoteChange, ClipNoteUpdate } from "../stores/projectApi";
import { boundedQuarterText, combineQuarters, type QuarterFraction } from "../utils/clipMusic";

export type Lane = string | number;
type Key = { event: number; member: number };
type Block = { lane: Lane; start: number; duration: number };
type Sound = Key & Block & { count: number; exactStart: QuarterFraction; exactDuration: QuarterFraction };
type Hit = { lane: Lane; q: number };
type Move = Block & { patch: ClipNoteUpdate };
export const fraction = (n: number, d: number) => n % d ? n + "/" + d + "q" : n / d + "q";

function quarterText(time: QuarterFraction, division: bigint) {
  const bounded = boundedQuarterText(time);
  if (bounded !== undefined) return bounded;
  const ticks = time.num * division;
  if (ticks % time.den) return time.num + "/" + time.den + "q";
  const units = ticks / time.den;
  return units % division ? units + "/" + division + "q" : units / division + "q";
}

// The editor owns selection and publication. A gesture holds only local geometry
// until release, and always settles with at most one document operation.
export function createRollGestures<N extends Sound>(editor: {
  grid: () => HTMLElement;
  cell: (x: number, y: number) => Hit | undefined;
  roll: () => { notes: N[]; indices: Map<Lane, number>; lanes: Lane[]; end: number };
  context: () => { generation: number };
  blocked: () => boolean;
  stale: () => boolean;
  highlight: (notes: N[]) => void;
  chosen: () => N[];
  moveKey: (note: N, lane: Lane) => ClipNoteUpdate | undefined;
  insert: (at: Hit, length: number) => ClipNoteChange;
  submit: (change: ClipNoteChange) => Promise<void>;
}) {
  const [tool, setTool] = createSignal<"draw" | "select">("draw");
  const [ghosts, preview] = createSignal<Block[]>([]);
  const [dragging, setDragging] = createSignal(false);
  const [erasing, erase] = createSignal(new Set<N>());
  const [box, marquee] = createSignal<{ left: string; width: string; top: string; height: string }>();
  let cancel: (() => void) | undefined;
  let pending = 0;

  function remove(notes: N[]) {
    if (!notes.length || editor.blocked()) return;
    if (notes.length === 1 && notes[0].count === 1) {
      void editor.submit({ action: "delete", event_id: notes[0].event });
    } else {
      void editor.submit({ action: "batch", changes: notes.map(n => ({
        action: "delete", event_id: n.event, member: n.member,
      })) });
    }
  }

  function start(e: PointerEvent, cursor: string, move: (hit: Hit, x: number, y: number) => void,
    finish: () => ClipNoteChange | undefined) {
    const owner = editor.context();
    const unlock = holdDocumentWrite(() => owner.generation === editor.context().generation);
    setDragging(true);
    const current = () => owner === editor.context() && !editor.stale();
    cancel = beginPointerDrag({
      element: e.currentTarget as Element, pointerId: e.pointerId, cursor,
      onMove(x, y) {
        if (!current()) { cancel?.(); return; }
        const hit = editor.cell(x, y);
        if (hit) move(hit, x, y);
        else preview([]);
      },
      onEnd(ok, release) {
        cancel = undefined;
        const hit = ok && release && current() && editor.cell(release.clientX, release.clientY);
        if (hit && release) move(hit, release.clientX, release.clientY);
        setDragging(false);
        const epoch = ++pending;
        try {
          const change = hit && finish();
          if (change) {
            void editor.submit(change).finally(() => { if (epoch === pending) preview([]); });
          } else preview([]);
        } finally { erase(new Set<N>()); marquee(undefined); unlock(); }
      },
    });
  }

  function down(e: PointerEvent, note?: N) {
    if (e.button !== 0 && e.button !== 2 || editor.blocked() || editor.stale() || dragging()) return;
    const from = editor.cell(e.clientX, e.clientY);
    if (!from) return;
    e.preventDefault();
    e.stopPropagation();
    const { notes, indices, lanes, end } = editor.roll();
    const row = (lane: Lane) => indices.get(lane)!;
    const target = e.currentTarget as HTMLElement;
    target.focus({ preventScroll: true });
    if (isSecondaryClick(e)) {
      const marked = new Set<N>(note ? [note] : []);
      erase(new Set(marked));
      const mark = ({ lane, q }: Hit) => {
        const n = notes.find(n => n.lane === lane && n.start <= q && n.start + n.duration > q);
        if (n && !marked.has(n)) { marked.add(n); erase(new Set(marked)); }
      };
      start(e, "not-allowed", mark, () => { remove([...marked]); return undefined; });
      return;
    }
    const selected = editor.chosen();
    if (note && (e.shiftKey || e.metaKey || e.ctrlKey)) {
      editor.highlight(selected.includes(note) ? selected.filter(n => n !== note) : [note, ...selected]);
      return;
    }
    if (!note && (tool() === "select" || e.shiftKey || e.metaKey || e.ctrlKey)) {
      const rect = editor.grid().getBoundingClientRect();
      const additive = e.shiftKey;
      let bounds = { left: from.q, right: from.q, lo: row(from.lane), hi: row(from.lane) };
      start(e, "crosshair", (hit, x, y) => {
        const left = Math.min(from.q, hit.q), right = Math.max(from.q, hit.q);
        const lo = Math.min(row(from.lane), row(hit.lane)), hi = Math.max(row(from.lane), row(hit.lane));
        bounds = { left, right, lo, hi };
        marquee({ left: left * 100 / end + "%", width: Math.abs(e.clientX - x) * 100 / rect.width + "%",
          top: (Math.min(e.clientY, y) - rect.top) * 100 / rect.height + "%", height: Math.abs(e.clientY - y) * 100 / rect.height + "%" });
      }, () => {
        const { left, right, lo, hi } = bounds;
        const hits = notes.filter(n => row(n.lane) >= lo && row(n.lane) <= hi && n.start < right && n.start + n.duration > left);
        editor.highlight(additive ? [...new Set([...selected, ...hits])] : hits);
        return undefined;
      });
      return;
    }
    const division = gridDivision();
    const snap = (q: number) => snapQuarterToGrid(q, division);
    if (!note) {
      const length = 1 / division;
      const draw = (hit: Hit) => preview([{ lane: hit.lane, start: Math.min(snap(hit.q), Math.max(0, end - length)), duration: length }]);
      draw(from);
      start(e, "crosshair", draw, () => {
        const block = ghosts()[0];
        return editor.insert({ lane: block.lane, q: block.start }, length);
      });
      return;
    }
    const group = selected.includes(note) ? [note, ...selected.filter(n => n !== note)] : [note];
    editor.highlight(group);
    const resize = (e.target as Element).classList.contains("ce-resize");
    let moves: Move[] = [];
    let timing: { target: number; anchor: QuarterFraction } | undefined;
    const measurement = (n: N) => resize ? n.duration : n.start;
    const exact = (n: N) => resize ? n.exactDuration : n.exactStart;
    const first = group.reduce((min, n) => measurement(n) < measurement(min) ? n : min);
    const floor = resize ? 1 / division : 0;
    start(e, resize ? "ew-resize" : "move", (hit, x, y) => {
      moves = [];
      timing = undefined;
      if (Math.hypot(e.clientX - x, e.clientY - y) < 4) { preview([]); return; }
      const dx = Math.abs(e.clientX - x) < 3 ? 0 : hit.q - from.q;
      const target = snap(measurement(note) + dx);
      const snappedDelta = target - measurement(note);
      const limit = floor - measurement(first);
      const delta = !dx ? 0 : Math.max(limit, snappedDelta);
      const dy = resize ? 0 : row(hit.lane) - row(from.lane);
      if (!delta && !dy) { preview([]); return; }
      if (delta) timing = snappedDelta < limit
        ? { target: Math.round(floor * division), anchor: exact(first) }
        : { target: Math.round(target * division), anchor: exact(note) };
      for (const n of group) {
        const lane = lanes[row(n.lane) + dy];
        const patch = lane != null ? editor.moveKey(n, lane) : undefined;
        if (!patch) { moves = []; preview([]); return; }
        const start = n.start + (resize ? 0 : delta), duration = n.duration + (resize ? delta : 0);
        moves.push({ lane, start, duration, patch });
      }
      preview(moves);
    }, () => {
      if (!moves.length) return;
      const den = BigInt(division);
      const delta = timing ? combineQuarters({ num: BigInt(timing.target), den }, timing.anchor, -1n) : undefined;
      const changes = moves.map(({ patch }, index) => {
        const member = group[index];
        if (delta) {
          const value = quarterText(combineQuarters(exact(member), delta), den);
          if (resize) patch.duration = value;
          else patch.start = value;
        }
        return { action: "update" as const, event_id: member.event, member: member.member, ...patch };
      });
      return changes.length === 1 && (note.count === 1 || (!changes[0].start && !changes[0].duration))
        ? changes[0] : { action: "batch", changes };
    });
  }
  return { down, dragging, ghosts, box, erasing, remove, tool, setTool,
    cancel() { cancel?.(); pending++; preview([]); } };
}

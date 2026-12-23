import { createSignal } from "solid-js";
import { isSecondaryClick } from "../stores/gesture";
import { gridDivision, snapQuarterToGrid } from "../stores/grid";
import { beginPointerDrag } from "../utils/pointerDrag";
import { holdDocumentWrite } from "../stores/documentAdmission";
import { store } from "../stores/project";
import type { ClipNoteChange, ClipNoteMemberChange, ClipNoteUpdate } from "../stores/projectApi";
import { boundedQuarterText, combineQuarters, type QuarterFraction } from "../utils/clipMusic";

export type Lane = string | number;
type Key = { event: number; member: number; count: number };
type Block = { lane: Lane; start: number; duration: number };
type Sound = Key & Block & { exactStart: QuarterFraction; exactDuration: QuarterFraction };
type Hit = { lane: Lane; q: number };
/** A preview block. `source` names the note it replaces so the roll can dim it. */
export type Ghost = Block & { source?: Key };
/** Builds a change from the roll as it is when the edit is actually sent. */
export type Build = () => ClipNoteChange | undefined;
export const fraction = (n: number, d: number) => n % d ? n + "/" + d + "q" : n / d + "q";
// Losing a chord member can put a different note at the same ordinal.
export const soundKey = (note: Key) => note.event + ":" + note.member + ":" + note.count;
const zero: QuarterFraction = { num: 0n, den: 1n };
const compare = (a: QuarterFraction, b: QuarterFraction) => a.num * b.den - b.num * a.den;
export const quarters = (value: QuarterFraction) => Number(value.num) / Number(value.den);

export function quarterText(time: QuarterFraction, division: bigint) {
  const bounded = boundedQuarterText(time);
  if (bounded !== undefined) return bounded;
  const ticks = time.num * division;
  if (ticks % time.den) return time.num + "/" + time.den + "q";
  const units = ticks / time.den;
  return units % division ? units + "/" + division + "q" : units / division + "q";
}

/** One note edit stays a plain update only when it cannot split a chord. A
 * position, gate or velocity belongs to the whole event, so an edited chord
 * member moves into its own event through a batch. */
export function settle(edits: { note: Sound; patch: ClipNoteUpdate }[]): ClipNoteChange | undefined {
  const real = edits.filter(({ patch }) => Object.keys(patch).length);
  if (!real.length) return;
  const changes = real.map(({ note, patch }) =>
    ({ action: "update" as const, event_id: note.event, member: note.member, ...patch }));
  const [{ note, patch }] = real;
  const shared = patch.start !== undefined || patch.duration !== undefined || patch.velocity !== undefined;
  return real.length === 1 && (note.count === 1 || !shared) ? changes[0] : { action: "batch", changes };
}

export function removal(notes: Sound[]): ClipNoteChange | undefined {
  if (!notes.length) return;
  if (notes.length === 1 && notes[0].count === 1) return { action: "delete", event_id: notes[0].event };
  return { action: "batch", changes: notes.map((n): ClipNoteMemberChange => ({
    action: "delete", event_id: n.event, member: n.member,
  })) };
}

// The editor owns selection and publication. A gesture holds only local
// geometry until release. It then hands one build to the editor's queue, which
// sends it after any earlier write and settles it as one document operation.
export function createRollGestures<N extends Sound>(editor: {
  grid: () => HTMLElement;
  eraseHitTest: () => {
    hit: (x: number, y: number) => N | undefined;
    resolve: (notes: N[]) => () => N[] | undefined;
  };
  cell: (x: number, y: number) => Hit | undefined;
  roll: () => { notes: N[]; indices: Map<Lane, number>; lanes: Lane[]; end: number };
  /** Changes when a running gesture no longer describes the visible part. */
  scope: () => string;
  blocked: () => boolean;
  stale: () => boolean;
  highlight: (notes: N[]) => void;
  chosen: () => N[];
  moveKey: (note: N, lane: Lane) => ClipNoteUpdate | undefined;
  insert: (lane: Lane, start: string, duration: string) => ClipNoteChange;
  /** Maps notes captured now to the notes present when their edit is sent. */
  resolve: (notes: N[]) => () => N[] | undefined;
  submit: (build: Build) => Promise<boolean>;
}) {
  const [tool, setTool] = createSignal<"draw" | "select">("draw");
  const [ghosts, preview] = createSignal<Ghost[]>([]);
  const [hover, setHover] = createSignal<Block>();
  const [dragging, setDragging] = createSignal(false);
  const [erasing, erase] = createSignal(new Set<N>());
  const [box, marquee] = createSignal<{ left: string; width: string; top: string; height: string }>();
  // The last drawn, resized or pressed length, reused by the next drawn note.
  const [brush, setBrush] = createSignal<QuarterFraction>();
  let cancel: (() => void) | undefined;
  let pending = 0;
  let gestureVersion = 0;

  function remove(notes: N[]) {
    if (!notes.length || editor.blocked()) return;
    const later = editor.resolve(notes);
    void editor.submit(() => { const current = later(); return current && removal(current); });
  }

  function start(e: PointerEvent, cursor: string | (() => string), move: (hit: Hit, x: number, y: number) => void,
    finish: () => Build | undefined) {
    gestureVersion++;
    const owner = editor.scope();
    const generation = store.documentIdentity().generation;
    const unlock = holdDocumentWrite(() => generation === store.documentIdentity().generation);
    setDragging(true);
    setHover(undefined);
    const current = () => owner === editor.scope() && !editor.stale();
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
          const build = hit ? finish() : undefined;
          // The ghost stays until the queued edit settles, so the result
          // never flickers back to the old position before publication.
          if (build) void editor.submit(build).then(() => { if (epoch === pending) preview([]); });
          else preview([]);
        } finally { erase(new Set<N>()); marquee(undefined); unlock(); }
      },
    });
  }

  function cellStart(q: number, end: number, division: number) {
    return Math.max(0, Math.min(Math.floor(q * division + 1e-9), Math.ceil(end * division - 1e-9) - 1));
  }

  function track(e: PointerEvent) {
    if (tool() !== "draw" || dragging() || e.buttons || editor.blocked() || e.target !== editor.grid()) {
      setHover(undefined);
      return;
    }
    const hit = editor.cell(e.clientX, e.clientY);
    if (!hit) { setHover(undefined); return; }
    const division = gridDivision();
    const length = brush() ?? { num: 1n, den: BigInt(division) };
    setHover({ lane: hit.lane, start: cellStart(hit.q, editor.roll().end, division) / division, duration: quarters(length) });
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
      const captured = editor.eraseHitTest();
      let lastX = e.clientX, lastY = e.clientY;
      const mark = (_hit: Hit, x: number, y: number) => {
        if (x === lastX && y === lastY) return;
        lastX = x;
        lastY = y;
        const n = captured.hit(x, y);
        if (n && !marked.has(n)) { marked.add(n); erase(new Set(marked)); }
      };
      start(e, "not-allowed", mark, () => {
        if (!marked.size) return;
        const later = captured.resolve([...marked]);
        return () => { const current = later(); return current && removal(current); };
      });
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
    const den = BigInt(division);
    const step: QuarterFraction = { num: 1n, den };
    if (!note) {
      // A press writes one note at the grid cell under the pointer with the
      // last length. Dragging sideways sets the length; vertically, the key.
      const units = cellStart(from.q, end, division);
      let lane = from.lane;
      let length = brush() ?? step;
      let stretched = false;
      const show = () => preview([{ lane, start: units / division, duration: quarters(length) }]);
      show();
      start(e, "crosshair", (hit, x) => {
        lane = hit.lane;
        if (stretched || Math.abs(x - e.clientX) >= 3) {
          stretched = true;
          const last = Math.max(units + 1, Math.ceil(hit.q * division - 1e-9));
          length = { num: BigInt(last - units), den };
        }
        show();
      }, () => {
        if (stretched) setBrush(length);
        const change = editor.insert(lane, fraction(units, division), quarterText(length, den));
        return () => change;
      });
      return;
    }
    const group = selected.includes(note) ? [note, ...selected.filter(n => n !== note)] : [note];
    editor.highlight(group);
    const classes = (e.target as Element).classList;
    let edge = classes.contains("ce-resize") ? "end" : classes.contains("ce-resize-start") ? "start" : undefined;
    const noteWidth = (e.currentTarget as HTMLElement).getBoundingClientRect().width;
    let decideDirection = !!edge && noteWidth > 0 && noteWidth <= 16;
    if (!edge) setBrush(note.exactDuration);
    const later = editor.resolve(group);
    const measured = (n: N) => edge === "end" ? n.duration : n.start;
    const exact = (n: N) => edge === "end" ? n.exactDuration : n.exactStart;
    function limit(delta: QuarterFraction, notes: N[]) {
      const first = notes.reduce((min, n) => measured(n) < measured(min) ? n : min);
      const low = combineQuarters(edge === "end" ? step : zero, exact(first), -1n);
      let result = compare(delta, low) < 0 ? low : delta;
      if (edge === "start") {
        const shortest = notes.reduce((min, n) => n.duration < min.duration ? n : min);
        // An authored sub-grid note can grow, but it never has to cross
        // the clip start to satisfy a newly selected grid.
        const slack = combineQuarters(shortest.exactDuration, step, -1n);
        const high = slack.num < 0n ? zero : slack;
        if (compare(result, high) > 0) result = high;
      }
      return result.num ? result : undefined;
    }
    let plan: { delta?: QuarterFraction; dy: number } | undefined;
    start(e, () => edge ? "ew-resize" : "move", (hit, x, y) => {
      plan = undefined;
      const horizontal = Math.abs(e.clientX - x), vertical = Math.abs(e.clientY - y);
      if (Math.hypot(horizontal, vertical) < 4) { preview([]); return; }
      // On short notes an edge press can still be a pitch gesture. Latch
      // the first deliberate direction so later drift cannot change the edit.
      if (decideDirection) {
        decideDirection = false;
        if (vertical > horizontal) {
          edge = undefined;
          setBrush(note.exactDuration);
        }
      }
      const dx = horizontal < 3 ? 0 : hit.q - from.q;
      const dy = edge ? 0 : row(hit.lane) - row(from.lane);
      let delta: QuarterFraction | undefined;
      if (dx) {
        const target = snapQuarterToGrid(measured(note) + dx, division);
        delta = limit(combineQuarters({ num: BigInt(Math.round(target * division)), den }, exact(note), -1n), group);
      }
      if (!delta && !dy) { preview([]); return; }
      const shift = delta ? quarters(delta) : 0;
      const blocks: Ghost[] = [];
      for (const n of group) {
        const lane = lanes[row(n.lane) + dy];
        if (lane == null || !editor.moveKey(n, lane)) { preview([]); return; }
        blocks.push({ lane, source: n,
          start: n.start + (edge === "end" ? 0 : shift),
          duration: n.duration + (edge === "end" ? shift : edge === "start" ? -shift : 0) });
      }
      plan = { delta, dy };
      preview(blocks);
    }, () => {
      if (!plan) return;
      const { delta, dy } = plan;
      return () => {
        const current = later();
        if (!current) return;
        // A queued edit may have changed the legal range before this write.
        const bounded = delta && limit(delta, current);
        if (edge && bounded) setBrush(combineQuarters(current[0].exactDuration, bounded, edge === "end" ? 1n : -1n));
        const { lanes: rows, indices: index } = editor.roll();
        const edits: { note: N; patch: ClipNoteUpdate }[] = [];
        for (const n of current) {
          const lane = rows[index.get(n.lane)! + dy];
          const patch = lane == null ? undefined : editor.moveKey(n, lane);
          if (!patch) return;
          if (bounded && edge !== "end") patch.start = quarterText(combineQuarters(n.exactStart, bounded), den);
          if (bounded && edge) patch.duration = quarterText(combineQuarters(n.exactDuration, bounded, edge === "end" ? 1n : -1n), den);
          edits.push({ note: n, patch });
        }
        return settle(edits);
      };
    });
  }
  return { down, track, leave: () => setHover(undefined), hover, dragging, ghosts, box, erasing, remove, tool, setTool,
    brush, setBrush, gestureVersion: () => gestureVersion,
    cancel() { cancel?.(); pending++; preview([]); setHover(undefined); } };
}

/**
 * Pure note-transform functions for the authored ClipRoll editor.
 * Every transform computes minimal `ClipNoteMemberChange` updates so
 * callers commit them atomically via `clip_edit_note` (`action: "batch"`).
 */
import type { ClipNoteMemberChange } from "../stores/projectApi";
import { fraction } from "../components/ClipRollGestures";

export interface RollNoteRef {
  event: number;
  member: number;
  count?: number;
  start: number;
  duration: number;
  velocity?: number;
  lane: string | number;
}

const DEFAULT_VELOCITY = 96;
const MIN_DURATION_Q = 1 / 64;

function clampVelocity(value: number): number {
  return Math.max(1, Math.min(127, Math.round(value)));
}

/** Format a positive or nonnegative quarter-note value into a clean rational token. */
export function quarterToken(quarters: number, maxDen = 480): string {
  const safe = Math.max(0, quarters);
  const ticks = Math.round(safe * maxDen);
  return fraction(ticks, maxDen);
}

/** Snap note starts toward the active grid division with optional strength (0..1). */
export function quantiseNoteChanges(
  notes: readonly RollNoteRef[],
  division: number,
  strength = 1,
): ClipNoteMemberChange[] {
  const clamped = Math.max(0, Math.min(1, strength));
  if (clamped <= 0 || division <= 0) return [];
  const changes: ClipNoteMemberChange[] = [];
  for (const note of notes) {
    const snapped = Math.round(note.start * division) / division;
    const next = note.start + (snapped - note.start) * clamped;
    if (Math.abs(next - note.start) < 1e-6) continue;
    changes.push({
      action: "update",
      event_id: note.event,
      member: note.member,
      start: quarterToken(next),
    });
  }
  return changes;
}

/** Deterministic PRNG (Mulberry32) so humanise is reproducible for a given seed. */
function mulberry32(seed: number): () => number {
  let state = seed >>> 0;
  return () => {
    state = (state + 0x6d2b79f5) >>> 0;
    let t = Math.imul(state ^ (state >>> 15), 1 | state);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

/** Apply subtle deterministic timing & velocity variation to notes. */
export function humaniseNoteChanges(
  notes: readonly RollNoteRef[],
  timingQuarters: number,
  velocitySpread: number,
  seed: number,
): ClipNoteMemberChange[] {
  const rand = mulberry32(seed);
  const changes: ClipNoteMemberChange[] = [];
  for (const note of notes) {
    const dt = (rand() * 2 - 1) * timingQuarters;
    const dv = (rand() * 2 - 1) * velocitySpread;
    const nextStart = Math.max(0, note.start + dt);
    const prevVel = note.velocity ?? DEFAULT_VELOCITY;
    const nextVel = clampVelocity(prevVel + dv);
    const startChanged = Math.abs(nextStart - note.start) >= 1 / 960;
    const velChanged = nextVel !== prevVel;
    if (!startChanged && !velChanged) continue;
    changes.push({
      action: "update",
      event_id: note.event,
      member: note.member,
      ...(startChanged ? { start: quarterToken(nextStart) } : {}),
      ...(velChanged ? { velocity: nextVel } : {}),
    });
  }
  return changes;
}

/** Extend each note's duration to meet the next onset (leaving chords intact). */
export function legatoNoteChanges(
  notes: readonly RollNoteRef[],
  gapQuarters = 0,
): ClipNoteMemberChange[] {
  if (notes.length < 2) return [];
  const ordered = [...notes].sort((a, b) => a.start - b.start);
  const distinctOnsets: number[] = [];
  for (const n of ordered) {
    if (!distinctOnsets.length || n.start - distinctOnsets[distinctOnsets.length - 1] > 1e-6) {
      distinctOnsets.push(n.start);
    }
  }
  if (distinctOnsets.length < 2) return [];
  const changes: ClipNoteMemberChange[] = [];
  for (const note of ordered) {
    const nextOnset = distinctOnsets.find(t => t > note.start + 1e-6);
    if (nextOnset === undefined) continue;
    const targetDur = Math.max(MIN_DURATION_Q, nextOnset - note.start - Math.max(0, gapQuarters));
    if (Math.abs(targetDur - note.duration) < 1e-6) continue;
    changes.push({
      action: "update",
      event_id: note.event,
      member: note.member,
      duration: quarterToken(targetDur),
    });
  }
  return changes;
}

/** Linearly interpolate velocities from the earliest to latest note's velocity. */
export function rampVelocityChanges(notes: readonly RollNoteRef[]): ClipNoteMemberChange[] {
  if (notes.length < 2) return [];
  const ordered = [...notes].sort((a, b) => a.start - b.start);
  const first = ordered[0].velocity ?? DEFAULT_VELOCITY;
  const last = ordered[ordered.length - 1].velocity ?? DEFAULT_VELOCITY;
  const firstStart = ordered[0].start;
  const span = ordered[ordered.length - 1].start - firstStart;
  const changes: ClipNoteMemberChange[] = [];
  for (let i = 0; i < ordered.length; i++) {
    const note = ordered[i];
    const t = span > 1e-6 ? (note.start - firstStart) / span : i / (ordered.length - 1);
    const next = clampVelocity(first + (last - first) * t);
    if (next === (note.velocity ?? DEFAULT_VELOCITY)) continue;
    changes.push({
      action: "update",
      event_id: note.event,
      member: note.member,
      velocity: next,
    });
  }
  return changes;
}

/** Scale selected note velocities by a percentage (e.g. 115 -> +15%). */
export function scaleVelocityChanges(
  notes: readonly RollNoteRef[],
  percent: number,
): ClipNoteMemberChange[] {
  if (!notes.length || !Number.isFinite(percent) || percent <= 0) return [];
  const factor = percent / 100;
  const changes: ClipNoteMemberChange[] = [];
  for (const note of notes) {
    const prev = note.velocity ?? DEFAULT_VELOCITY;
    const next = clampVelocity(prev * factor);
    if (next === prev) continue;
    changes.push({
      action: "update",
      event_id: note.event,
      member: note.member,
      velocity: next,
    });
  }
  return changes;
}

/** Pull selected note velocities halfway toward a target velocity. */
export function compressVelocityChanges(
  notes: readonly RollNoteRef[],
  target: number,
  ratio = 0.5,
): ClipNoteMemberChange[] {
  if (!notes.length || !Number.isFinite(target)) return [];
  const changes: ClipNoteMemberChange[] = [];
  for (const note of notes) {
    const prev = note.velocity ?? DEFAULT_VELOCITY;
    const next = clampVelocity(prev + (target - prev) * ratio);
    if (next === prev) continue;
    changes.push({
      action: "update",
      event_id: note.event,
      member: note.member,
      velocity: next,
    });
  }
  return changes;
}

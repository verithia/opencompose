import { rememberRetainedSlots } from "../utils/retainedSlots";

// These tags mirror commands/clip_reply/children.rs. Only the path being
// replaced loses its identity. A bad path invalidates the entire receipt.
export type Change =
  | { Set: unknown }
  | { Fields: { remove: string[]; put: [string, Change][] } }
  | { Items: { len: number; put: [number, Change][] } }
  | { Order: { len: number; slots: Slots; values: unknown[] } }
  | { Splice: { len: number; start: number; remove: number; insert: unknown[] } }
  | { SpliceRanges: { len: number; ranges: [start: number, remove: number, insert: unknown[]][] } };

export interface Slots {
  length: number;
  changed: number[];
  edits?: [index: number, change: Change, from?: number][];
  shifted?: [from: number, to: number, count: number][];
}
// The caller has established that all edits read their own positions.
function replaceFixed<T>(
  before: T[], edits: NonNullable<Slots["edits"]>, depth: number,
  changed: readonly number[] = [], values: readonly T[] = [],
): T[] | undefined {
  const length = before.length;
  let last = -1;
  for (const index of changed) {
    if (!Number.isSafeInteger(index) || index <= last || index >= length) return;
    last = index;
  }
  last = -1;
  let replacement = 0;
  for (const entry of edits) {
    if (!entry) return;
    const [index] = entry;
    if (!Number.isSafeInteger(index) || index <= last || index >= length) return;
    while (changed[replacement] < index) replacement++;
    if (changed[replacement] === index) return;
    last = index;
  }
  const patched = edits.map(([index, edit]) => applyChange(before[index], edit, depth) as T);
  const result = before.slice();
  changed.forEach((index, slot) => { result[index] = values[slot]; });
  edits.forEach(([index], slot) => { result[index] = patched[slot]; });
  // A singleton still proves the exact base for its changed child.
  if (length === 1 || changed.length + edits.length < length) {
    rememberRetainedSlots(before, result, [...changed, ...edits.map(([index]) => index)]);
  }
  return result;
}

/** Read retained and shifted slots from the immutable base, never from a partially patched array. */
export function expand<T>(before: T[], values: T[], slots: Slots, depth = 0): T[] | undefined {
  const { length, changed, edits = [], shifted = [] } = slots;
  if (!Array.isArray(before) || !Array.isArray(values) || !Array.isArray(edits) || !Array.isArray(changed) || !Array.isArray(shifted) ||
      values.length !== changed.length || !Number.isSafeInteger(length) ||
      length < 0 || length > before.length + values.length) return;
  if (!edits.length && !changed.length && !shifted.length && length === before.length) return before;
  if (length === before.length && (length === 1 || changed.length + edits.length < length) && !shifted.length &&
      edits.every(entry => Array.isArray(entry) &&
        (entry.length === 2 || (entry.length === 3 && entry[0] === entry[2])))) {
    return replaceFixed(before, edits, depth, changed, values);
  }
  const result: T[] = [];
  let change = 0, run = 0, edit = 0;
  while (result.length < length) {
    const at = result.length;
    if (changed[change] === at) {
      result.push(values[change++]);
    } else if (shifted[run]?.[1] === at) {
      const [from, , count] = shifted[run++];
      if (!Number.isSafeInteger(from) || !Number.isSafeInteger(count) || from < 0 || count <= 0 ||
          from + count > before.length || at + count > length || changed[change] < at + count) return;
      for (let j = 0; j < count; j++) result.push(before[from + j]);
    } else if (edits[edit]?.[0] === at) {
      const entry = edits[edit++];
      if (!Array.isArray(entry) || (entry.length !== 2 && entry.length !== 3)) return;
      const from = entry.length === 3 ? entry[2] : at;
      if (typeof from !== "number" || !Number.isSafeInteger(from) || from < 0 || from >= before.length) return;
      result.push(applyChange(before[from], entry[1], depth) as T);
    } else if (at < before.length) {
      result.push(before[at]);
    } else return;
  }
  if (edit !== edits.length || change !== changed.length || run !== shifted.length) return;
  return result;
}

const MAX_SPLICE_RANGES = 4096;

function check(ok: unknown): asserts ok {
  if (!ok) throw new Error("Invalid edit subtree");
}

export function applyChange(before: unknown, change: Change, depth = 0): unknown {
  check(depth < 128 && Object.keys(change).length === 1);
  if ("Set" in change) return change.Set;
  if ("Fields" in change) {
    check(before && typeof before === "object" && !Array.isArray(before));
    const result: Record<string, unknown> = { ...before };
    const { remove, put } = change.Fields;
    check(Array.isArray(remove) && Array.isArray(put));
    const seen = new Set<string>();
    for (const key of remove) {
      check(typeof key === "string" && Object.hasOwn(result, key));
      delete result[key];
      seen.add(key);
    }
    for (const [key, edit] of put) {
      check(typeof key === "string" && !seen.has(key));
      seen.add(key);
      const exists = Object.hasOwn(result, key);
      check(exists || "Set" in edit);
      Object.defineProperty(result, key, {
        value: applyChange(exists ? result[key] : undefined, edit, depth + 1),
        enumerable: true, writable: true, configurable: true,
      });
    }
    return result;
  }
  check(Array.isArray(before));
  if ("Order" in change) {
    const { len, slots, values } = change.Order;
    check(len === before.length);
    const result = expand(before, values, slots, depth + 1);
    check(result);
    return result;
  }
  if ("SpliceRanges" in change) {
    const { len, ranges } = change.SpliceRanges;
    check(len === before.length && Array.isArray(ranges) && ranges.length > 0 && ranges.length <= MAX_SPLICE_RANGES);
    let cursor = 0;
    let last = -1;
    const result: unknown[] = [];
    for (const range of ranges) {
      check(Array.isArray(range) && range.length === 3);
      const [start, remove, insert] = range;
      check(Number.isSafeInteger(start) && start > last && start >= cursor && start <= len &&
        Number.isSafeInteger(remove) && remove >= 0 && remove <= len - start &&
        Array.isArray(insert) && (remove > 0 || insert.length > 0));
      while (cursor < start) result.push(before[cursor++]);
      for (const value of insert) result.push(value);
      cursor = start + remove;
      last = start;
    }
    while (cursor < len) result.push(before[cursor++]);
    return result;
  }
  if ("Items" in change) {
    const { len, put } = change.Items;
    check(len === before.length && Array.isArray(put));
    const result = replaceFixed(before, put, depth + 1);
    check(result);
    return result;
  }
  const { len, start, remove, insert } = change.Splice;
  check(len === before.length && Array.isArray(insert) && Number.isSafeInteger(start) &&
    Number.isSafeInteger(remove) && start >= 0 && remove >= 0 && start + remove <= len);
  return before.slice(0, start).concat(insert, before.slice(start + remove));
}

export type TextEdit = [retain: number, remove: number, insert: string];

function boundary(text: string, pos: number) {
  const code = text.charCodeAt(pos);
  return !(code >= 0xdc00 && code <= 0xdfff);
}

export function changedSpan(before: string, after: string, wholeLines = false): [start: number, oldEnd: number, newEnd: number] {
  let start = 0;
  while (start < Math.min(before.length, after.length) && before.charCodeAt(start) === after.charCodeAt(start)) start++;
  if (wholeLines && start > 0) start = before.lastIndexOf("\n", start - 1) + 1;
  if (start > 0 && (!boundary(before, start) || !boundary(after, start))) start--;
  let oldEnd = before.length, newEnd = after.length;
  while (oldEnd > start && newEnd > start && before.charCodeAt(oldEnd - 1) === after.charCodeAt(newEnd - 1)) {
    oldEnd--;
    newEnd--;
  }
  if (!boundary(before, oldEnd) || !boundary(after, newEnd)) {
    oldEnd++;
    newEnd++;
  }
  return [start, oldEnd, newEnd];
}

function lineEnd(text: string, from: number, limit: number) {
  if (from >= limit) return limit;
  const end = text.indexOf("\n", from);
  return end === -1 ? limit : Math.min(end + 1, limit);
}

function matchingLine(text: string, from: number, limit: number, line: string) {
  if (!line) return 0;
  let cursor = lineEnd(text, from, limit);
  for (let skipped = 0; skipped < 16 && cursor < limit; skipped++) {
    const end = lineEnd(text, cursor, limit);
    if (end - cursor === line.length && text.startsWith(line, cursor)) return cursor - from;
    cursor = end;
  }
  return 0;
}

// Use only after both local probes miss. Overlapping windows keep anchors
// available when an edit crosses the previous window end.
// A line can recur thousands of times, so locate its next occurrence by
// binary search rather than scanning the same suffix for each mismatch.
function lineIndex(text: string, from: number, limit: number) {
  const offsets = new Map<string, number[]>();
  const maxIndexedLines = 65_536;
  let refreshAt = limit;
  for (let n = 0; n < maxIndexedLines && from < limit; n++) {
    if (n === maxIndexedLines / 2) refreshAt = from;
    const end = lineEnd(text, from, limit);
    const line = text.slice(from, end);
    const positions = offsets.get(line);
    if (positions) positions.push(from);
    else offsets.set(line, [from]);
    from = end;
  }
  function skipTo(line: string, start: number) {
    const positions = offsets.get(line);
    if (!positions) return 0;
    let lo = 0, hi = positions.length;
    while (lo < hi) {
      const mid = (lo + hi) >>> 1;
      if (positions[mid] <= start) lo = mid + 1;
      else hi = mid;
    }
    return lo < positions.length ? positions[lo] - start : 0;
  }
  return { refreshAt: from < limit ? refreshAt : limit, skipTo };
}

// Match the native source and history projector's bounded offset table.
const MAX_TEXT_EDITS = 32_768;
const MIN_RETAIN = 12;
type Span = { oldStart: number; oldEnd: number; newStart: number; newEnd: number };

/** Compact edits for a source publication, expressed in the editor's UTF-16 offsets. */
export function sourceSplices(before: string, after: string): TextEdit[] {
  const [start, oldEnd, newEnd] = changedSpan(before, after);
  const broadCost = oldEnd + newEnd - 2 * start;
  if (!broadCost) return [];
  const broad = (): TextEdit[] => [[start, oldEnd - start, after.slice(start, newEnd)]];
  if (broadCost <= 64 || oldEnd === start || newEnd === start) return broad();
  const sharedEnd = lineEnd(before, oldEnd, before.length) - oldEnd;
  const oldLimit = oldEnd + sharedEnd, newLimit = newEnd + sharedEnd;
  let from = start === 0 ? 0 : before.lastIndexOf("\n", start - 1) + 1;
  let to = from;
  const origin = from;
  const extent = oldLimit + newLimit - 2 * origin + 1;
  const bin = (span: Span) => Math.floor((span.oldStart + span.newStart - 2 * origin) * MAX_TEXT_EDITS / extent);
  const spans: Span[] = [];
  let compact = false;
  function append(next: Span) {
    // Once full, compact in place. Ordered starts keep every later
    // insertion in the current bin or a new one. Slice text only at the end.
    if (!compact && spans.length === MAX_TEXT_EDITS) {
      compact = true;
      let used = 0;
      for (const span of spans) {
        const previous = spans[used - 1];
        if (previous && bin(previous) === bin(span)) {
          previous.oldEnd = span.oldEnd;
          previous.newEnd = span.newEnd;
        } else spans[used++] = span;
      }
      spans.length = used;
    }
    const last = spans[spans.length - 1];
    if (last && (next.oldStart - last.oldEnd <= MIN_RETAIN || (compact && bin(last) === bin(next)))) {
      last.oldEnd = next.oldEnd;
      last.newEnd = next.newEnd;
    } else {
      spans.push(next);
    }
  }
  let oldIndex: ReturnType<typeof lineIndex> | undefined;
  let newIndex: ReturnType<typeof lineIndex> | undefined;
  while (from < oldLimit || to < newLimit) {
    let a = before.slice(from, lineEnd(before, from, oldLimit));
    let b = after.slice(to, lineEnd(after, to, newLimit));
    if (a === b) {
      from += a.length;
      to += b.length;
      continue;
    }
    let skipOld = matchingLine(before, from, oldLimit, b);
    let skipNew = skipOld ? 0 : matchingLine(after, to, newLimit, a);
    if (!skipOld && !skipNew && a && b) {
      if (!oldIndex || from >= oldIndex.refreshAt) oldIndex = lineIndex(before, from, oldLimit);
      if (!newIndex || to >= newIndex.refreshAt) newIndex = lineIndex(after, to, newLimit);
      skipOld = oldIndex.skipTo(b, from);
      skipNew = newIndex.skipTo(a, to);
      if (skipNew && skipNew < skipOld) skipOld = 0;
    }
    if (skipOld) { a = before.slice(from, from + skipOld); b = ""; }
    else if (skipNew) { a = ""; b = after.slice(to, to + skipNew); }
    else if (!a || !b) { a = before.slice(from, oldLimit); b = after.slice(to, newLimit); }
    const [shared, removeEnd, insertEnd] = changedSpan(a, b);
    if (removeEnd === insertEnd && removeEnd - shared > 64) {
      // Equal-width changes can retain interior runs within a long line.
      let changed = shared;
      let at = shared;
      while (at < removeEnd) {
        if (a.charCodeAt(at) !== b.charCodeAt(at)) {
          at++;
          continue;
        }
        let retained = at;
        while (at < removeEnd && a.charCodeAt(at) === b.charCodeAt(at)) at++;
        while (retained < at && (!boundary(a, retained) || !boundary(b, retained))) retained++;
        let end = at;
        while (end > retained && (!boundary(a, end) || !boundary(b, end))) end--;
        if (end - retained > MIN_RETAIN) {
          append({ oldStart: from + changed, oldEnd: from + retained, newStart: to + changed, newEnd: to + retained });
          changed = end;
        }
      }
      if (changed < removeEnd) {
        append({ oldStart: from + changed, oldEnd: from + removeEnd, newStart: to + changed, newEnd: to + insertEnd });
      }
    } else {
      append({ oldStart: from + shared, oldEnd: from + removeEnd, newStart: to + shared, newEnd: to + insertEnd });
    }
    from += a.length;
    to += b.length;
  }
  let previous = 0;
  return spans.map(({ oldStart, oldEnd, newStart, newEnd }): TextEdit => {
    const retain = oldStart - previous;
    previous = oldEnd;
    return [retain, oldEnd - oldStart, after.slice(newStart, newEnd)];
  });
}

export function editText(text: string, prefix: number, suffix: number, body: string, edits?: TextEdit[]) {
  if (!edits) {
    check(boundary(text, prefix) && boundary(text, text.length - suffix));
    return text.slice(0, prefix) + body + text.slice(text.length - suffix);
  }
  check(!prefix && !suffix && body === "" && Array.isArray(edits) && edits.length >= 2 && edits.length <= MAX_TEXT_EDITS);
  let cursor = 0, result = "";
  for (const [retain, remove, insert] of edits) {
    const start = cursor + retain, end = start + remove;
    check(Number.isSafeInteger(retain) && retain >= 0 && Number.isSafeInteger(remove) && remove >= 0 &&
      typeof insert === "string" && end <= text.length && boundary(text, start) && boundary(text, end));
    result += text.slice(cursor, start) + insert;
    cursor = end;
  }
  return result + text.slice(cursor);
}

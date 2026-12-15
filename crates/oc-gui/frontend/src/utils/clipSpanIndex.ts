export interface ClipSpan {
  start: number;
  end: number;
}

/**
 * A read-only interval index for one row snapshot. Scrolling asks for a score
 * window; it must not walk placements outside that window or read their
 * current start/end again. The constructor captures the span values, so a
 * query is a pure tree walk.
 */
export class ClipSpanIndex {
  private readonly byStart: number[];
  private readonly starts: number[];
  private readonly maxEnd: Float64Array;
  private readonly size: number;

  constructor(ordered: readonly ClipSpan[]) {
    const starts = ordered.map(item => item.start);
    const indices = ordered.map((_, index) => index).sort((a, b) => starts[a] - starts[b] || a - b);
    this.byStart = indices;
    this.starts = indices.map(index => starts[index]);
    let size = 1;
    while (size < indices.length) size *= 2;
    this.size = size;
    const maxEnd = new Float64Array(size * 2).fill(-Infinity);
    for (let i = 0; i < indices.length; i++) maxEnd[size + i] = ordered[indices[i]].end;
    for (let i = size - 1; i > 0; i--) maxEnd[i] = Math.max(maxEnd[i * 2], maxEnd[i * 2 + 1]);
    this.maxEnd = maxEnd;
  }

  /** Snapshot indexes of intervals intersecting [left, right], in start order. */
  query(left: number, right: number): number[] {
    if (!(right >= left) || !this.byStart.length) return [];
    const found: number[] = [];
    this.walk(1, 0, this.size, left, right, found);
    return found;
  }

  private walk(node: number, low: number, high: number, left: number, right: number, found: number[]) {
    // The node's intervals are sorted by start, and maxEnd is the largest end
    // below it. Either fact can exclude the whole subtree before visiting it.
    if (low >= this.byStart.length || this.starts[low] > right || this.maxEnd[node] < left) return;
    if (high - low === 1) {
      found.push(this.byStart[low]);
      return;
    }
    const middle = Math.floor((low + high) / 2);
    this.walk(node * 2, low, middle, left, right, found);
    this.walk(node * 2 + 1, middle, high, left, right, found);
  }
}

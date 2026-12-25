import { createMemo, createSignal, onCleanup, onMount, untrack, type Accessor } from "solid-js";

const overscan = 4;

/** CSS owns the common row height. A hidden probe tracks changes in font size and scale. */
export function createRowWindow<T>(
  order: Accessor<readonly T[]>,
  pinned: (positions: ReadonlyMap<T, number>) => readonly (T | undefined)[],
  list: Accessor<HTMLElement>,
  probe: Accessor<HTMLElement>,
  estimatedRowHeight: number,
) {
  const [scrollTop, setScrollTop] = createSignal(0);
  const [height, setHeight] = createSignal(240);
  const [rowHeight, setRowHeight] = createSignal(estimatedRowHeight);
  const indices = createMemo(() => new Map(order().map((id, index) => [id, index])));
  const firstVisible = createMemo(() => Math.max(0, Math.floor(scrollTop() / rowHeight()) - overscan));
  const afterVisible = createMemo(() => Math.ceil((scrollTop() + height()) / rowHeight()) + overscan);
  const visible = createMemo(() => {
    const rows = order();
    const end = Math.min(rows.length, afterVisible());
    const indicesToRender = new Set<number>();
    for (let index = firstVisible(); index < end; index++) indicesToRender.add(index);
    // Keep focus, keyboard targets and drag sources mounted across scrolls.
    for (const id of pinned(indices())) {
      const index = id === undefined ? undefined : indices().get(id);
      if (index !== undefined) indicesToRender.add(index);
    }
    return [...indicesToRender].sort((a, b) => a - b).map(index => rows[index]);
  });

  function scrollTo(top: number) {
    list().scrollTop = top;
    setScrollTop(top);
  }
  function reveal(index: number, viewport: number) {
    if (!viewport) return;
    const row = untrack(rowHeight);
    const top = index * row, bottom = top + row, from = untrack(scrollTop);
    if (top < from) scrollTo(top);
    else if (bottom > from + viewport) scrollTo(bottom - viewport);
  }
  onMount(() => {
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(entries => {
      for (const entry of entries) {
        const size = entry.contentRect.height;
        if (entry.target === probe()) { if (size > 0) setRowHeight(size); }
        else setHeight(size);
      }
    });
    observer.observe(list());
    observer.observe(probe());
    onCleanup(() => observer.disconnect());
  });
  return { indices, visible, height, reveal, scrollTo, setScrollTop };
}

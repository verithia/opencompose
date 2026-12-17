import { batch, createEffect, createMemo, createSelector, createSignal, For, on, onCleanup, onMount, Show, untrack } from "solid-js";
import { i18n } from "../stores/i18n";
import { store } from "../stores/project";
import { positionLabel } from "../utils/clipInfo";
import type { ProjectClock } from "../utils/projectClock";
import { useTooltip } from "./Tooltip";
import "./PlacedClips.css";

const t = i18n.t;
const rowHeight = 24;
const overscan = 4;

export function PlacedClips(props: { clock: ProjectClock; select: (id: number) => boolean }) {
  const [query, setQuery] = createSignal("");
  const [scrollTop, setScrollTop] = createSignal(0);
  const [height, setHeight] = createSignal(240);
  const [focusedId, setFocusedId] = createSignal<number>();
  // Keep arrow traversal in visual order during a keyboard visit. The store
  // records each selection immediately, and the display catches up on exit.
  const [traversal, setTraversal] = createSignal<{ order: number[]; target: number }>();
  let list!: HTMLDivElement;
  const catalogue = () => store.authoredClipUses();
  const definitions = createMemo(() => {
    const clips = (store.authored()?.project as { clips?: { id: number }[] } | undefined)?.clips;
    const ids = new Set([...(clips ?? []).map(clip => clip.id), ...catalogue().byClip.keys()]);
    return [...ids].filter(id => catalogue().byClip.has(id));
  });
  const activeClip = createMemo(() => catalogue().byPlacement.get(store.selectedPlacementId()!)?.item.clipId);
  const selected = createSelector(activeClip);
  const canSwitch = createMemo(() => store.canSelectPlacement());
  const recent = createMemo(() => new Map(store.recentClipUses().map(use => [use.clipId, use.placement])));
  const matches = createMemo(() => {
    const terms = query().trim().toLocaleLowerCase().split(/\s+/).filter(Boolean);
    return definitions().filter(id => {
      const name = catalogue().byClip.get(id)![0].item.clipName.toLocaleLowerCase();
      return terms.every(term => name.includes(term));
    });
  });
  const order = createMemo(() => {
    const remaining = new Set(matches());
    const ids = (traversal()?.order ?? recent().keys());
    return [...Array.from(ids).filter(id => remaining.delete(id)), ...remaining];
  });
  const indices = createMemo(() => new Map(order().map((id, index) => [id, index])));
  const activeIndex = createMemo(() => indices().get(activeClip()!));
  const tabStop = createMemo(() => activeIndex() === undefined ? order()[0] : activeClip());
  const firstVisible = createMemo(() => Math.max(0, Math.floor(scrollTop() / rowHeight) - overscan));
  const afterVisible = createMemo(() => Math.ceil((scrollTop() + height()) / rowHeight) + overscan);
  const visible = createMemo(() => {
    const rows = order();
    const end = Math.min(rows.length, afterVisible());
    const indicesToRender = new Set<number>();
    for (let index = firstVisible(); index < end; index++) indicesToRender.add(index);
    // A focused row and the tab target stay mounted while the viewport scrolls.
    for (const id of [tabStop(), focusedId()]) {
      const index = indices().get(id!);
      if (index !== undefined) indicesToRender.add(index);
    }
    return [...indicesToRender].sort((a, b) => a - b).map(index => rows[index]);
  });

  function scrollTo(top: number) {
    list.scrollTop = top;
    setScrollTop(top);
  }
  function reveal(index: number, viewport: number) {
    if (!viewport) return;
    const top = index * rowHeight, bottom = top + rowHeight, from = untrack(scrollTop);
    if (top < from) scrollTo(top);
    else if (bottom > from + viewport) scrollTo(bottom - viewport);
  }
  onMount(() => {
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(([entry]) => setHeight(entry.contentRect.height));
    observer.observe(list);
    onCleanup(() => observer.disconnect());
  });
  createEffect(on([activeIndex, height], ([index, viewport]) => {
    if (index !== undefined) reveal(index, viewport);
  }));
  createEffect(on(store.documentIdentity, () => {
    setQuery("");
    setTraversal(undefined);
    setFocusedId(undefined);
    scrollTo(0);
  }, { defer: true }));
  createEffect(on(store.selectedPlacementId, placement => {
    if (traversal() && traversal()?.target !== placement) setTraversal(undefined);
  }));

  function useFor(id: number) {
    const uses = catalogue().byClip.get(id);
    const placement = selected(id) ? store.selectedPlacementId()! : recent().get(id);
    const use = placement === undefined ? undefined : catalogue().byPlacement.get(placement);
    return use?.item.clipId === id ? use : uses?.[0];
  }

  function navigate(event: KeyboardEvent) {
    if (event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return;
    const id = Number((event.target as HTMLButtonElement).dataset.clipId);
    const index = indices().get(id), rows = order();
    if (index === undefined) return;
    const next = event.key === "ArrowDown" ? index + 1 : event.key === "ArrowUp" ? index - 1
      : event.key === "Home" ? 0 : event.key === "End" ? rows.length - 1 : undefined;
    if (next === undefined) return;
    event.preventDefault();
    event.stopPropagation();
    const nextIndex = (next + rows.length) % rows.length, target = rows[nextIndex];
    const placement = useFor(target)!.item.id;
    if (!store.canSelectPlacement(placement)) return;
    setTraversal({ order: rows, target: placement });
    reveal(nextIndex, height());
    if (props.select(placement)) list.querySelector<HTMLButtonElement>(`[data-clip-id="${target}"]`)?.focus({ preventScroll: true });
  }

  return <section class="ce-clips" aria-label={t("clipEditor.placed")}>
    <header>{t("clipEditor.placed")} · {definitions().length}</header>
    <div class="ce-clip-search">
      <input type="search" aria-label={t("clipEditor.searchClips")} placeholder={t("clipEditor.searchClips")}
        value={query()} onInput={event => {
          setTraversal(undefined);
          setQuery(event.currentTarget.value);
          scrollTo(0);
        }} />
    </div>
    <div ref={list} class="ce-list ce-placed-list" onScroll={event => setScrollTop(event.currentTarget.scrollTop)}
      onFocusOut={event => {
        if (event.relatedTarget instanceof Node && list.contains(event.relatedTarget)) return;
        setFocusedId(undefined);
        setTraversal(undefined);
      }} onKeyDown={navigate}>
      <Show when={order().length} fallback={<p role="status">{t(definitions().length ? "sample.noResults" : "clipEditor.empty")}</p>}>
        <div class="ce-placed-rows" style={{ height: `${order().length * rowHeight}px` }}>
          <For each={visible()}>{id => {
            const initial = untrack(() => useFor(id)!);
            const use = () => useFor(id) ?? initial;
            const name = () => use().item.clipName;
            const suffix = createMemo(() => name().match(/\d+$/)?.[0] ?? "");
            return <button type="button" data-clip-id={id} aria-pressed={selected(id)} aria-label={name()}
              disabled={!selected(id) && !canSwitch()} tabIndex={tabStop() === id ? 0 : -1}
              style={{ top: `${(indices().get(id) ?? 0) * rowHeight}px`, height: `${rowHeight}px`,
                "--ce-ink": use().item.color ?? use().row.color ?? `var(--track-color-${use().rowIndex % 8})` }}
              onFocus={() => setFocusedId(id)} onClick={event => {
                const button = event.currentTarget;
                const hadFocus = document.activeElement === button;
                const placement = use().item.id;
                const accepted = batch(() => {
                  setTraversal(undefined);
                  return props.select(placement);
                });
                if (accepted && hadFocus && document.activeElement === document.body)
                  button.focus({ preventScroll: true });
              }}
              {...useTooltip(() => {
                const { item, row } = use();
                return [item.clipName, row.name, item.label, positionLabel(props.clock, item.start)].join(" · ");
              })}>
              <span>{name().slice(0, name().length - suffix().length)}</span>
              <Show when={suffix()}><span class="ce-clip-suffix">{suffix()}</span></Show>
            </button>;
          }}</For>
        </div>
      </Show>
    </div>
  </section>;
}

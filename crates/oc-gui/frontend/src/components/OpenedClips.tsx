import { createEffect, createMemo, createSelector, createSignal, For, on, onCleanup, onMount, Show, untrack } from "solid-js";
import { i18n } from "../stores/i18n";
import { store } from "../stores/project";
import { positionLabel } from "../utils/clipInfo";
import type { ProjectClock } from "../utils/projectClock";
import { useTooltip } from "./Tooltip";
import { ClipKindIcon } from "./ClipKindIcon";
import "./OpenedClips.css";

const t = i18n.t;
const rowHeight = 23;
const overscan = 4;

export function OpenedClips(props: { clock: ProjectClock; reveal: (id: number) => void }) {
  const [scrollTop, setScrollTop] = createSignal(0);
  const [height, setHeight] = createSignal(240);
  const [focusedId, setFocusedId] = createSignal<number>();
  let list!: HTMLDivElement;
  const catalogue = () => store.authoredClipUses();
  const opened = createMemo(() => new Map(store.openedClips().map(entry => [entry.clipId, entry.placement])));
  const order = createMemo(() => [...opened().keys()]);
  const activeClip = store.activeOpenedClip;
  const selected = createSelector(activeClip);
  const canSwitch = createMemo(() => store.canSelectPlacement() && !store.clipEditBlocked());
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
    setFocusedId(undefined);
    scrollTo(0);
  }, { defer: true }));

  function useFor(id: number) {
    const use = catalogue().byPlacement.get(opened().get(id)!);
    return use?.item.clipId === id ? use : catalogue().byClip.get(id)?.[0];
  }

  function close(id: number) {
    const wasActive = selected(id);
    if (!store.closeOpenedClip(id)) return;
    const active = activeClip();
    if (active == null) {
      list.closest<HTMLElement>(".clip-editor")?.focus({ preventScroll: true });
      return;
    }
    if (wasActive) props.reveal(useFor(active)!.item.id);
    list.querySelector<HTMLButtonElement>(`[data-clip-id="${active}"]`)?.focus({ preventScroll: true });
  }

  function activate(id: number) {
    if (!store.focusOpenedClip(id)) return false;
    props.reveal(useFor(id)!.item.id);
    return true;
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
    reveal(nextIndex, height());
    if (activate(target)) list.querySelector<HTMLButtonElement>(`[data-clip-id="${target}"]`)?.focus({ preventScroll: true });
  }

  return <section class="ce-clips" aria-label={t("clipEditor.opened")}>
    <div ref={list} class="ce-open-list" onScroll={event => setScrollTop(event.currentTarget.scrollTop)}
      onFocusOut={event => {
        if (event.relatedTarget instanceof Node && list.contains(event.relatedTarget)) return;
        setFocusedId(undefined);
      }} onKeyDown={navigate}>
      <div class="ce-open-rows" style={{ height: `${order().length * rowHeight}px` }}>
        <For each={visible()}>{id => {
          const initial = untrack(() => useFor(id)!);
          const use = () => useFor(id) ?? initial;
          const name = () => use().item.clipName;
          const suffix = createMemo(() => name().match(/\d+$/)?.[0] ?? "");
          const closeLabel = () => t("clipEditor.closeClip", { name: name() });
          return <div class="ce-open-row" classList={{ "is-active": selected(id) }}
            style={{ top: `${(indices().get(id) ?? 0) * rowHeight}px`, height: `${rowHeight}px`,
              "--ce-ink": use().item.color ?? use().row.color ?? `var(--track-color-${use().rowIndex % 8})` }}>
            <button type="button" data-clip-id={id} aria-pressed={selected(id)} aria-label={name()}
              disabled={!selected(id) && !canSwitch()} tabIndex={tabStop() === id ? 0 : -1}
              onFocus={() => setFocusedId(id)} onClick={() => activate(id)}
              {...useTooltip(() => {
                const { item, row } = use();
                return [item.clipName, row.name, item.label, positionLabel(props.clock, item.start)].join(" · ");
              })}>
              <ClipKindIcon kind={use().item.kind} size={13} />
              <span>{name().slice(0, name().length - suffix().length)}</span>
              <Show when={suffix()}><span class="ce-clip-suffix">{suffix()}</span></Show>
            </button>
            <button class="ce-close-clip" type="button" aria-label={closeLabel()} title={closeLabel()}
              disabled={selected(id) && store.clipEditBlocked()} tabIndex={selected(id) ? 0 : -1}
              onFocus={() => setFocusedId(id)} onClick={() => close(id)}>
              <svg aria-hidden="true" width="12" height="12" viewBox="0 0 12 12" stroke="currentColor" stroke-width="1.4" stroke-linecap="round">
                <path d="M3 3l6 6m0-6L3 9" />
              </svg>
            </button>
          </div>;
        }}</For>
      </div>
    </div>
  </section>;
}

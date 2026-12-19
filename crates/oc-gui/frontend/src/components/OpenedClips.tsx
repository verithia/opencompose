import { createEffect, createMemo, createSelector, createSignal, For, on, onCleanup, onMount, Show, untrack } from "solid-js";
import { i18n } from "../stores/i18n";
import { isSecondaryClick } from "../stores/gesture";
import { store } from "../stores/project";
import { terminalEditing } from "../stores/externalProjectChanges";
import { dragResource, endResourceDrag, resourcesBlocked } from "../stores/clipResources";
import { clipInk } from "../utils/clipRows";
import { positionLabel } from "../utils/clipInfo";
import type { ProjectClock } from "../utils/projectClock";
import { useTooltip } from "./Tooltip";
import { ClipKindIcon } from "./ClipKindIcon";
import { useContextMenuTrigger } from "./ContextMenu";
import "./OpenedClips.css";

const t = i18n.t;
// CSS owns the row height so it follows the interface font; this is only
// the estimate the window uses until the probe reports a measurement.
const estimatedRowHeight = 23;
const overscan = 4;

export function OpenedClips(props: { clock: ProjectClock; reveal: (id: number) => void; showInEditor?: () => void }) {
  const [scrollTop, setScrollTop] = createSignal(0);
  const [height, setHeight] = createSignal(240);
  const [rowHeight, setRowHeight] = createSignal(estimatedRowHeight);
  const [focusedId, setFocusedId] = createSignal<number>();
  let list!: HTMLDivElement;
  let probe!: HTMLDivElement;
  const catalogue = () => store.authoredClipUses();
  const opened = createMemo(() => new Map(store.openedClips().map(entry => [entry.clipId, entry.placement])));
  const order = createMemo(() => [...opened().keys()]);
  const activeClip = store.activeOpenedClip;
  const selected = createSelector(activeClip);
  const canSwitch = createMemo(() => !store.clipEditBlocked());
  const indices = createMemo(() => new Map(order().map((id, index) => [id, index])));
  const activeIndex = createMemo(() => indices().get(activeClip()!));
  const tabStop = createMemo(() => activeIndex() === undefined ? order()[0] : activeClip());
  const firstVisible = createMemo(() => Math.max(0, Math.floor(scrollTop() / rowHeight()) - overscan));
  const afterVisible = createMemo(() => Math.ceil((scrollTop() + height()) / rowHeight()) + overscan);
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
        if (entry.target === probe) { if (size > 0) setRowHeight(size); }
        else setHeight(size);
      }
    });
    observer.observe(list);
    observer.observe(probe);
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
    const placement = opened().get(id);
    if (placement === null) return;
    const use = placement != null ? catalogue().byPlacement.get(placement) : undefined;
    return use?.item.clipId === id ? use : catalogue().byClip.first(id);
  }

  function close(id: number) {
    const wasActive = selected(id);
    if (!store.closeOpenedClip(id)) return;
    const active = activeClip();
    if (active == null) {
      list.closest<HTMLElement>(".clip-editor")?.focus({ preventScroll: true });
      return;
    }
    const use = useFor(active);
    if (wasActive && use) props.reveal(use.item.id);
    list.querySelector<HTMLButtonElement>(`[data-clip-id="${active}"]`)?.focus({ preventScroll: true });
  }

  function activate(id: number) {
    if (!store.focusOpenedClip(id)) return false;
    const use = useFor(id);
    if (use) props.reveal(use.item.id);
    return true;
  }

  function clipMenu(id: number, name: () => string) {
    return useContextMenuTrigger(() => {
      const blocked = () => terminalEditing() || store.documentLoadPending || store.clipEditBlocked();
      if (blocked()) return;
      const generation = store.documentIdentity().generation;
      const revision = store.documentRevision();
      const placement = opened().get(id);
      const title = name();
      const available = () => !blocked() &&
        generation === store.documentIdentity().generation && revision === store.documentRevision() &&
        placement !== undefined && opened().get(id) === placement;
      return {
        ariaLabel: t("clipEditor.openedClipMenu", { name: title }),
        available,
        items: opener => [
          { label: t("clipEditor.showInEditor"), onSelect: () => {
            if (opener.isConnected && available() && activate(id)) props.showInEditor?.();
          } },
          { type: "separator" },
          { label: t("clipEditor.closeClip", { name: title }), onSelect: () => {
            if (opener.isConnected && available()) close(id);
          } },
        ],
      };
    });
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
    if (!activate(target)) return;
    reveal(nextIndex, height());
    list.querySelector<HTMLButtonElement>(`[data-clip-id="${target}"]`)?.focus({ preventScroll: true });
  }

  return <section class="ce-clips" aria-label={t("clipEditor.opened")}>
    <div ref={list} class="ce-open-list" onScroll={event => setScrollTop(event.currentTarget.scrollTop)}
      onFocusOut={event => {
        if (event.relatedTarget instanceof Node && list.contains(event.relatedTarget)) return;
        setFocusedId(undefined);
      }} onKeyDown={navigate}>
      <div class="ce-open-rows" style={{ "--ce-open-count": order().length }}>
        <div ref={probe} class="ce-open-probe" aria-hidden="true" />
        <For each={visible()}>{id => {
          const initial = untrack(() => useFor(id));
          const use = () => opened().get(id) === null ? undefined : useFor(id) ?? initial;
          const definition = () => store.authoredClipDefinitions().get(id);
          const name = () => use()?.item.clipName ?? definition()?.name ?? "";
          const kind = () => use()?.item.kind ?? definition()?.kind;
          const draggable = () => opened().get(id) === null && !!definition() && !resourcesBlocked();
          const suffix = createMemo(() => name().match(/\d+$/)?.[0] ?? "");
          const closeLabel = () => t("clipEditor.closeClip", { name: name() });
          return <div class="ce-open-row" classList={{ "is-active": selected(id) }} {...clipMenu(id, name)}
            style={{ "--ce-open-index": indices().get(id) ?? 0,
              "--ce-ink": clipInk(use() ?? store.preferredClipUse(id), definition()?.color) }}>
            <button type="button" data-clip-id={id} aria-pressed={selected(id)} aria-label={name()}
              aria-haspopup="menu" aria-keyshortcuts="Shift+F10 ContextMenu"
              draggable={draggable()}
              disabled={!selected(id) && !canSwitch()} tabIndex={tabStop() === id ? 0 : -1}
              onFocus={() => setFocusedId(id)} onClick={event => { if (!isSecondaryClick(event)) activate(id); }}
              onDragStart={event => {
                const clip = definition();
                if (!draggable() || !clip) { event.preventDefault(); return; }
                dragResource(event, { kind: "clip", clipId: id, label: clip.name, duration: clip.duration });
              }} onDragEnd={endResourceDrag}
              {...useTooltip(() => {
                const entry = use();
                if (!entry) return name();
                const { item, row } = entry;
                return [item.clipName, row.name, item.label, positionLabel(props.clock, item.start)].join(" · ");
              })}>
              <Show when={kind()}>{value => <ClipKindIcon kind={value()} size={13} />}</Show>
              <span>{name().slice(0, name().length - suffix().length)}</span>
              <Show when={suffix()}><span class="ce-clip-suffix">{suffix()}</span></Show>
            </button>
            <button class="ce-close-clip" type="button" aria-label={closeLabel()} title={closeLabel()}
              aria-haspopup="menu" aria-keyshortcuts="Shift+F10 ContextMenu"
              disabled={selected(id) && store.clipEditBlocked()} tabIndex={selected(id) ? 0 : -1}
              onFocus={() => setFocusedId(id)} onClick={event => { if (!isSecondaryClick(event)) close(id); }}>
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

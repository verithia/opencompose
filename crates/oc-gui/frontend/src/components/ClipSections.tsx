import { For, Show, createEffect, on, createMemo, createSignal, onCleanup } from "solid-js";
import { clipEditSections, type ClipSectionAction } from "../stores/api";
import { gridDivision, snappedQuarterText, snapQuarterToGrid } from "../stores/grid";
import { isSecondaryClick } from "../stores/gesture";
import { timelineEditError } from "./PlacementSelection";
import { i18n } from "../stores/i18n";
import { store } from "../stores/project";
import type { BarBeat } from "../types/project";
import { positionLabel } from "../utils/clipInfo";
import { clipPosition } from "../utils/clipRows";
import { ClipSpanIndex, type ClipSpan } from "../utils/clipSpanIndex";
import { beginPointerDrag } from "../utils/pointerDrag";
import type { ProjectClock } from "../utils/projectClock";
import { openContextMenu, type ContextMenuItem } from "./ContextMenu";
import { TextPromptDialog } from "./TextPromptDialog";
import { useTooltip } from "./Tooltip";
import "./ClipSections.css";

const t = i18n.t;
type Section = { name: string; label?: string | null; pass: { start: BarBeat; end: BarBeat } };
type Span = ClipSpan & { index: number; name: string; label?: string | null; row: number };
type Edge = "start" | "end";
type Prompt = { revision: number } & (
  | { kind: "rename"; section: Span }
  | { kind: "add"; start: string; end: string }
);

export function createClipSections(options: {
  clock: () => ProjectClock;
  scale: () => number;
  bounds: () => {left: number; right: number};
  blocked: () => boolean;
  takeFocus: () => void;
  at: (clientX: number) => number;
}) {
  const { clock, scale, bounds, blocked, at } = options;
  const [prompt, setPrompt] = createSignal<Prompt>();
  const [draft, setDraft] = createSignal<{ section: Span; edge: Edge; value: number }>();
  let stop: (() => void) | undefined;
  onCleanup(() => stop?.());
  createEffect(on([store.documentRevision, () => store.documentIdentity().generation], () => {
    setPrompt(undefined);
    stop?.();
  }, { defer: true }));
  const sections = createMemo(() => (store.authored()?.project as {sections?: Section[]} | undefined)?.sections);
  const layout = createMemo(() => {
    const spans: Span[] = (sections() ?? []).map(({ name, label, pass }, index) => ({
      name, label, index, start: clipPosition(pass.start, clock()), end: clipPosition(pass.end, clock()), row: 0,
    }));
    spans.sort((a, b) => a.start - b.start || b.end - a.end);
    let end = 0;
    // A bounded second level keeps overlapping cues accessible without changing track heights.
    const ends = [0, 0];
    for (const span of spans) {
      span.row = span.start >= ends[0] ? 0 : 1;
      ends[span.row] = Math.max(ends[span.row], span.end);
      end = Math.max(end, span.end);
    }
    return { spans, end, rows: ends[1] ? 2 : spans.length ? 1 : 0, index: new ClipSpanIndex(spans) };
  });
  const keys = createMemo(() => store.project.properties.key_map ?? []);
  function current(revision: number) {
    return revision === store.documentRevision() && !blocked();
  }
  async function edit(revision: number, action: ClipSectionAction) {
    if (!current(revision)) return;
    if ("name" in action && sections()?.some((s, i) => s.name === action.name && (action.kind === "add" || i !== action.index))) {
      store.setError(t("section.duplicate"));
      return;
    }
    try {
      await store.scopedEdit(revision, base => clipEditSections(base, action));
    } catch (e) {
      if (revision === store.documentRevision())
        store.setError(timelineEditError(e));
    }
  }
  function addItems(q: number): ContextMenuItem[] {
    const revision = store.documentRevision();
    const region = store.loopRegion();
    const items: ContextMenuItem[] = [];
    const division = gridDivision();
    const text = (q: number) => !Number.isInteger(q) && Math.abs(snapQuarterToGrid(q, division) - q) < 1e-9
      ? snappedQuarterText(q, division) : q + "q";
    const add = (start: number, end: number) => {
      if (current(revision)) setPrompt({ kind: "add", revision, start: text(start), end: text(end) });
    };
    if (region) items.push({ label: t("section.fromRange"), onSelect: () => add(region.start, region.end) });
    const bar = clock().barBeatAt(q).bar;
    items.push({ label: t("section.add"), onSelect: () => add(q, clock().barStartQuarter(bar + 1)) });
    return items;
  }
  function select(span: Span) {
    options.takeFocus();
    if (!store.loopPending()) void store.setLoopRegion(span.start, span.end);
  }
  function menu(e: MouseEvent, section: Span) {
    e.preventDefault();
    e.stopPropagation();
    const revision = store.documentRevision();
    const generation = store.documentIdentity().generation;
    const actions = (section: Span): ContextMenuItem[] => [
      { label: t("section.rename"), disabled: blocked(), onSelect: () => {
        if (current(revision)) setPrompt({ kind: "rename", section, revision });
      } },
      { label: t("section.remove"), disabled: blocked(), danger: true,
        onSelect: () => void edit(revision, { kind: "remove", index: section.index }) },
    ];
    const items: ContextMenuItem[] = [{ type: "heading", label: section.name }, ...actions(section)];
    const { spans, index } = layout();
    for (const i of index.query(section.start, section.end)) {
      const other = spans[i];
      if (other === section || other.start >= section.end || section.start >= other.end) continue;
      items.push({ type: "group", label: other.name, items: [
        {label: other.name, onSelect: () => { if (current(revision)) select(other); }},
        ...actions(other),
      ] });
    }
    openContextMenu({ x: e.clientX, y: e.clientY, items,
      available: () => generation === store.documentIdentity().generation && revision === store.documentRevision(),
    });
  }
  function resize(e: PointerEvent & { currentTarget: HTMLElement }, section: Span, edge: Edge) {
    if (e.button !== 0 || isSecondaryClick(e) || blocked()) return;
    e.preventDefault();
    const revision = store.documentRevision(), zoom = scale(), division = gridDivision();
    const valid = (value: number) => edge === "start" ? value < section.end : value > section.start;
    stop = beginPointerDrag({
      element: e.currentTarget, pointerId: e.pointerId, cursor: "ew-resize",
      onMove(x) {
        const value = snapQuarterToGrid(at(x), division);
        setDraft(valid(value) ? { section, edge, value } : undefined);
      },
      onEnd(committed) {
        stop = undefined;
        const change = draft();
        setDraft(undefined);
        if (committed && change && change.value !== section[edge] && scale() === zoom && current(revision))
          void edit(revision, { kind: "resize", edge, index: section.index, position: snappedQuarterText(change.value, division) });
      },
    });
  }
  function Cue(props: { section: Span }) {
    const s = props.section;
    const point = (edge: Edge) => {
      const d = draft();
      return d?.section === s && d.edge === edge ? d.value : s[edge];
    };
    const selected = () => {
      const region = store.loopRegion();
      return region?.start === s.start && region.end === s.end;
    };
    const rename = () => {
      if (!blocked()) setPrompt({ kind: "rename", revision: store.documentRevision(), section: s });
    };
    const width = () => (point("end") - point("start")) * scale();
    const range = () => positionLabel(clock(), point("start")) + " – " + positionLabel(clock(), point("end"));
    return <div class="clip-section" classList={{ selected: selected() }} onContextMenu={e => menu(e, s)}
      style={{ left: point("start") * scale() + "px", width: width() + "px", top: s.row * 22 + "px",
        "--cue-color": `var(--track-color-${s.index % 8})` }}>
      <button type="button" class="clip-cue-name" aria-pressed={selected()} aria-label={s.name + " " + range()}
        onClick={e => { if (e.detail < 2) select(s); }} onDblClick={rename}
        onKeyDown={e => { if (e.key === "F2") { e.preventDefault(); rename(); } }}
        {...useTooltip(() => ({title: s.name, subtitle: s.label ?? t("section.hint"),
          rows: [{ label: t("clip.info.position"), value: range() }]}))}>
        {s.name}<Show when={s.label}><small>{s.label}</small></Show>
      </button>
      <For each={["start","end"] as const}>{edge =>
        <button type="button" class={"clip-cue-edge " + edge} aria-label={t(edge === "start" ? "section.start" : "section.end", { name: s.name })}
          disabled={blocked()} onPointerDown={e => resize(e, s, edge)}
          onKeyDown={e => {
            if (e.key !== "ArrowLeft" && e.key !== "ArrowRight") return;
            e.preventDefault(); e.stopPropagation();
            const value = snapQuarterToGrid(s[edge] + (e.key === "ArrowLeft" ? -1 : 1) / gridDivision(), gridDivision());
            if (value >= 0 && (edge === "start" ? value < s.end : value > s.start))
              void edit(store.documentRevision(), { kind: "resize", edge, index: s.index, position: snappedQuarterText(value, gridDivision()) });
          }} />
      }</For>
    </div>;
  }
  const height = () => 22 * layout().rows + (keys().length ? 18 : 0);
  function Lane() {
    const activeDrag = createMemo(() => draft()?.section);
    const visible = createMemo(() => {
      const { spans, index } = layout();
      const { left, right } = bounds();
      const items = index.query(left / scale(), right / scale()).map(i => spans[i]);
      const active = activeDrag();
      if (active && !items.includes(active)) items.push(active);
      return items;
    });
    return <Show when={height()}>
      <div class="clip-form-lane" onFocusIn={options.takeFocus} onPointerDown={options.takeFocus} style={{height: height() + "px"}}>
        <div class="clip-gutter">
          <Show when={layout().rows}><span>{t("section.lane")}</span></Show>
          <Show when={keys().length}><small>{t("section.key")}</small></Show>
        </div>
        <div class="clip-cues">
          <For each={visible()}>{section => <Cue section={section} />}</For>
          <For each={keys()}>{key => <span class="clip-key-change"
            style={{ left: clipPosition(key.position, clock()) * scale() + "px" }}>
            {key.root}{key.accidental === "Sharp" ? "♯" : key.accidental === "Flat" ? "♭" : ""}{key.mode === "Minor" ? "m" : ""}
          </span>}</For>
        </div>
      </div>
    </Show>;
  }
  function Dialog() {
    return <Show when={prompt()} keyed>{p =>
      <TextPromptDialog title={t(p.kind === "rename" ? "section.rename" : "section.add")}
        initial={p.kind === "rename" ? p.section.name : ""} onCancel={() => setPrompt(undefined)}
        onConfirm={name => {
          setPrompt(undefined);
          void edit(p.revision, p.kind === "rename" ? { kind: "rename", index: p.section.index, name }
            : { kind: "add", name, start: p.start, end: p.end });
        }} />
    }</Show>;
  }
  const end = createMemo(() => keys().reduce((q, k) => Math.max(q, clipPosition(k.position, clock()) + 1), layout().end));
  return { Lane, Dialog, addItems, height, end };
}

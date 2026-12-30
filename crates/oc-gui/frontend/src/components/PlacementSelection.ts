import { batch, createEffect, createMemo, createSelector, createSignal, on, onCleanup } from "solid-js";
import { editPlacementSelection, type PlacementAction } from "../stores/api";
import { registerCommand } from "../stores/commands";
import { panelStore } from "../stores/panels";
import { store } from "../stores/project";
import { gridDivision, snappedQuarterText, snapQuarterToGrid } from "../stores/grid";
import { i18n } from "../stores/i18n";
import { isSecondaryClick } from "../stores/gesture";
import { beginPointerDrag } from "../utils/pointerDrag";
import type { ContextMenuItem } from "./ContextMenu";

type Link = "Selection" | "Move" | "Duplicate" | "Range";
type Group = { name: string; members: number[]; linked_operations: Link[] };
type Pick = { ids: number[]; single: boolean };
const commands = {
  "edit.copy": "copy", "edit.cut": "cut", "edit.paste": "paste", "edit.delete": "delete",
  "edit.deleteBackspace": "delete", "edit.duplicate": "duplicate", "edit.split": "split",
  "edit.groupClips": "group", "edit.ungroupClips": "ungroup",
} as const;

type Kind = typeof commands[keyof typeof commands];
const t = i18n.t;

export function timelineEditError(error: unknown): string {
  if (!error || typeof error !== "object") return String(error);
  if ("code" in error && error.code === "clip.partial_group") return t("arrangement.partialGroup");
  return "message" in error ? String(error.message) : t("arrangement.labelError");
}

/** Keep explicit picks separate from highlighted members. A selection link does
 * not imply that Move, Range or Duplicate is linked. Rust resolves the write. */
export function createPlacementSelection(options: {
  blocked: () => boolean;
  cursor: () => number;
  viewport: () => HTMLElement;
  focus: (id: number) => void;
  edit: (id: number, submit: () => Promise<boolean>) => Promise<boolean>;
  at: (x: number) => number;
  scale: () => number;
  intersect: (row: number, left: number, right: number) => number[];
}) {
  const [pick, setPick] = createSignal<Pick>();
  const [clipboard, setClipboard] = createSignal<number>();
  const [pasteRow, setPasteRow] = createSignal<number>();
  const [copying, setCopying] = createSignal(false);
  const generation = () => store.documentIdentity().generation;
  const use = (id: number) => store.authoredClipUses().byPlacement.get(id);
  const groups = createMemo(() => (store.authored()?.project as {placement_groups?: Group[]} | undefined)?.placement_groups);
  const memberships = createMemo(() => {
    const index = new Map<number, Group[]>();
    for (const group of groups() ?? []) for (const id of group.members) {
      let entries = index.get(id);
      if (!entries) index.set(id, entries = []);
      entries.push(group);
    }
    return index;
  });
  const belongs = (id: number) => memberships().get(id);
  function expand(ids: number[], link: Link) {
    const result = new Set(ids);
    const seen = new Set<Group>();
    for (const id of result) for (const g of belongs(id) ?? []) {
      if (seen.has(g) || !g.linked_operations.includes(link)) continue;
      seen.add(g);
      for (const other of g.members) result.add(other);
    }
    return result;
  }
  const picks = createMemo<Pick>(() => {
    const current = pick();
    if (current) return { ...current, ids: current.ids.filter(id => use(id)) };
    const id = store.selectedPlacementId();
    return { ids: id == null || !use(id) ? [] : [id], single: false };
  });
  const selected = createMemo(() => picks().single ? new Set(picks().ids) : expand(picks().ids, "Selection"));
  const marked = createSelector(selected, (id: number, ids) => ids.has(id));
  const clear = () => setPick({ ids: [], single: false });
  let selecting = false;
  function choose(ids: number[], single = false, anchor = ids[0]) {
    selecting = true;
    try {
      batch(() => {
        if (anchor != null && store.selectedPlacementId() !== anchor && !store.selectPlacement(anchor)) return;
        setPick({ids, single});
        setPasteRow(undefined);
      });
    } finally { selecting = false; }
  }
  createEffect(on(store.selectedPlacementId, id => {
    if (!selecting && (id == null || !selected().has(id))) setPick(undefined);
  }, { defer: true }));
  createEffect(on(generation, () => {
    setPick(undefined);
    setClipboard(undefined);
    setPasteRow(undefined);
    cancel?.();
  }, { defer: true }));
  function press(e: MouseEvent | KeyboardEvent, id: number, context = false) {
    if (!context && (e.shiftKey || e.metaKey || e.ctrlKey)) {
      const related = expand([id], "Selection");
      const ids = selected().has(id)
        ? picks().ids.filter(i => !related.has(i))
        : [...picks().ids, id];
      choose(ids, false, ids.includes(id) ? id : ids[0]);
      return false;
    }
    if (!e.altKey && (context || picks().ids.length > 1) && selected().has(id)) {
      choose(picks().ids, picks().single, id);
    } else choose([id], e.altKey);
    return store.selectedPlacementId() === id;
  }
  const active = () => panelStore.activeRegion() === "timeline" && !options.blocked() && !copying();
  const canSplit = () => {
    const q = snapQuarterToGrid(options.cursor(), gridDivision());
    return [...selected()].some(id => {
      const p = use(id)?.item;
      return p && p.start < q && q < p.end;
    });
  };
  function enabled(kind: Kind) {
    if (!active()) return false;
    if (kind === "paste") return clipboard() === generation();
    if (!selected().size) return false;
    if (kind === "split") return canSplit();
    if (kind === "group") return selected().size > 1 && !(groups() ?? []).some(g =>
      g.members.length === selected().size && g.members.every(id => selected().has(id)));
    if (kind === "ungroup") return (groups() ?? []).some(g => g.members.length && g.members.every(id => selected().has(id)));
    return true;
  }
  const same = (gen: number, revision: number) => generation() === gen && store.documentRevision() === revision;
  async function submit(action: PlacementAction, id: number, ids: number[], single: boolean, revision: number) {
    const gen = generation();
    if (action.kind === "copy") {
      const base = store.documentBase(revision);
      if (!base) return false;
      setCopying(true);
      try {
        await editPlacementSelection(base, ids, action, single);
        if (same(gen, revision)) setClipboard(gen);
        return true;
      } finally { setCopying(false); }
    }
    let next: number[] = [];
    const ok = await store.scopedEdit(revision, async base => {
      const result = await editPlacementSelection(base, ids, action, single);
      if (!result.edit) throw new Error(t("dsl.stale"));
      next = result.selected;
      return result.edit;
    });
    if (!ok || generation() !== gen) return false;
    if (action.kind === "cut") setClipboard(gen);
    if (action.kind === "cut" || action.kind === "delete") {
      clear();
      options.viewport().focus({preventScroll:true});
    } else if (action.kind === "duplicate" || action.kind === "paste") {
      choose(next);
      if (next.length) options.focus(next[0]);
    } else choose(next, single, next.includes(id) ? id : next[0]);
    return true;
  }
  function run(kind: Kind) {
    if (!enabled(kind)) return false;
    const { ids, single } = picks();
    const id = store.selectedPlacementId() ?? ids[0] ?? -1;
    const rev = store.documentRevision();
    const q = snappedQuarterText(options.cursor(), gridDivision());
    const action: PlacementAction = kind === "paste" ? {kind, track:pasteRow(), start:q}
      : kind === "split" ? {kind, position:q} : {kind};
    void options.edit(id, () => {
      if (kind === "duplicate" && ids.length === 1 && !belongs(id)) return store.duplicatePlacement(id, rev);
      if (kind === "split" && ids.length === 1 && !belongs(id)) return store.splitPlacement(id, q, rev);
      return submit(action,id,kind === "paste" ? [] : ids,single,rev);
    });
    return true;
  }
  function register() {
    return Object.entries(commands).map(([command, kind]) => registerCommand(command, () => run(kind), {
      enabled: () => enabled(kind),
      disabledReason: () => t(kind === "paste" ? "command.needsClipboard" : "command.needsSelection"),
    }));
  }
  function menu(current: () => boolean): ContextMenuItem[] {
    return (["edit.copy","edit.cut","edit.paste","edit.delete","edit.groupClips","edit.ungroupClips"] as const).map(key => ({
      label: t(`command.${key}`), disabled: !enabled(commands[key]), danger: key === "edit.delete",
      onSelect: () => { if (current()) run(commands[key]); },
    }));
  }
  function dragMembers(id: number, trim: boolean) {
    if (picks().single) return [id];
    return [...expand(trim ? [id] : [...picks().ids, id], trim ? "Range" : "Move")];
  }
  function move(id: number, track: number, start: string | undefined, revision: number) {
    const {ids,single} = picks();
    if (start != null && (single || (ids.length <= 1 && !belongs(id)))) return store.movePlacement(id,track,start,revision);
    return submit({kind:"move",anchor:id,track,start},id,[...new Set([...ids,id])],single,revision);
  }
  function trim(id:number, edge:"start"|"end", position:string, revision:number) {
    if (picks().single || !belongs(id)?.some(g => g.linked_operations.includes("Range")))
      return store.trimPlacement(id,edge,position,revision);
    return submit({kind:"trim",anchor:id,edge,position},id,[id],false,revision);
  }

  type Box = { left:number; top:number; width:number; height:number };
  const [box,setBox] = createSignal<Box>();
  let cancel: (()=>void) | undefined;
  onCleanup(() => cancel?.());
  function background(e: PointerEvent & {currentTarget:HTMLElement}, row: number) {
    if (e.button !== 0 || isSecondaryClick(e) || options.blocked()) return false;
    setPasteRow(row);
    if (!(e.shiftKey || e.metaKey || e.ctrlKey)) { clear(); return false; }
    e.preventDefault();
    options.viewport().focus({preventScroll:true});
    const gen = generation(), revision = store.documentRevision(), zoom = options.scale();
    const origin = e.currentTarget.closest<HTMLElement>(".clip-sheet")!;
    const left = e.clientX - origin.getBoundingClientRect().left, top = e.clientY - origin.getBoundingClientRect().top;
    const start = options.at(e.clientX);
    const add = e.metaKey || e.ctrlKey;
    const valid = () => same(gen, revision) && zoom === options.scale() && !options.blocked();
    const draw = (x: number,y: number) => {
      const sheet = origin.getBoundingClientRect();
      const right = x - sheet.left, bottom = y - sheet.top;
      setBox({left:Math.min(left,right),top:Math.min(top,bottom),width:Math.abs(right-left),height:Math.abs(bottom-top)});
    };
    cancel = beginPointerDrag({
      element:e.currentTarget, pointerId:e.pointerId, cursor:"crosshair",
      onMove:draw,
      onEnd(commit, release) {
        cancel = undefined;
        const drawn = box();
        setBox(undefined);
        if (!commit || !release || !drawn || !valid()) return;
        const end = options.at(release.clientX);
        const bottom = release.clientY - origin.getBoundingClientRect().top;
        const ids = new Set(add ? picks().ids : []);
        for (const el of origin.querySelectorAll<HTMLElement>("[data-clip-row]")) {
          if (el.offsetTop >= Math.max(top,bottom) || el.offsetTop + el.offsetHeight <= Math.min(top,bottom)) continue;
          for (const id of options.intersect(Number(el.dataset.clipRow), Math.min(start,end), Math.max(start,end))) ids.add(id);
        }
        choose([...ids]);
      },
    });
    return true;
  }
  return { press, marked, belongs, menu, move, trim, dragMembers, run, register, enabled, background, box, clear };
}

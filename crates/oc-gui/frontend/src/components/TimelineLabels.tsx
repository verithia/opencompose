import { createSignal, onCleanup, onMount } from "solid-js";
import { Portal } from "solid-js/web";
import { i18n } from "../stores/i18n";
import { store } from "../stores/project";
import { type DraftReader, useDocumentDraft } from "../stores/documentAdmission";
import type { LabelEdit } from "../stores/projectApi";
import type { ClipRow, ClipRowPlacement } from "../utils/clipRows";
import { COLOUR_PALETTE } from "../utils/colourPalette";
import { closeContextMenu, type ContextMenuItem } from "./ContextMenu";

const t = i18n.t;

export interface RenameTarget {
  anchor: HTMLElement;
  title: string;
  initial: string;
  apply: (name: string, owner: DraftReader) => Promise<boolean>;
}

/** The field stays legible even when the selected use spans only a few pixels. */
export function InlineTimelineName(props: { target: RenameTarget; close: () => void }) {
  let input!: HTMLInputElement;
  const [draft, setDraft] = createSignal(props.target.initial);
  const [pending, setPending] = createSignal(false);
  const changed = () => draft() !== props.target.initial;
  const owner = useDocumentDraft(() => changed() ? draft() : undefined, "clip");
  const readOnly = () => pending() || store.documentLoadPending || store.clipEditBlocked(owner) || !!store.dslDraft();
  function cancel(restore: boolean) {
    const anchor = props.target.anchor;
    props.close();
    if (restore && anchor.isConnected) anchor.focus({ preventScroll: true });
  }
  async function apply(name: string) {
    const target = props.target;
    // The timeline can restore focus to a replacement button after publication.
    const handoff = document.activeElement === input && target.anchor.isConnected;
    if (handoff) target.anchor.focus({ preventScroll: true });
    setPending(true);
    try {
      if (await target.apply(name, owner)) cancel(false);
      else if (handoff && input.isConnected && document.activeElement === target.anchor) input.focus({ preventScroll: true });
    } finally { setPending(false); }
  }
  onMount(() => {
    const anchor = props.target.anchor;
    const viewport = anchor.closest(".clip-scroll")!;
    // Follow may move the block offscreen while the user is typing. Keep
    // the editor visible and bound to its original placement until commit.
    const position = () => {
      const rect = anchor.getBoundingClientRect();
      const bounds = viewport.getBoundingClientRect();
      const width = Math.max(1, Math.min(280, (bounds.width || window.innerWidth) - 8));
      const left = Math.max(bounds.left + 4, Math.min(rect.left, bounds.right - width - 4));
      const bottom = Math.min(bounds.bottom, window.innerHeight) - input.offsetHeight;
      const top = Math.max(bounds.top, Math.min(rect.top, bottom));
      input.style.width = width + "px";
      input.style.left = left + "px";
      input.style.top = top + "px";
    };
    position();
    input.focus({ preventScroll: true });
    input.select();
    window.addEventListener("resize", position);
    viewport.addEventListener("scroll", position, { passive: true });
    onCleanup(() => {
      window.removeEventListener("resize", position);
      viewport.removeEventListener("scroll", position);
    });
  });
  return <Portal>
    <input ref={input} class="timeline-label-input" aria-label={props.target.title}
      required value={props.target.initial} readOnly={readOnly()} onInput={() => {
        setDraft(input.value);
        input.removeAttribute("aria-invalid");
        input.setCustomValidity("");
      }}
      onBlur={() => {
        if (!store.documentDecisionActive() && !changed()) cancel(false);
      }} onKeyDown={e => {
        e.stopPropagation();
        if (e.isComposing || pending() || store.documentDecisionActive()) return;
        if (e.key === "Escape") {
          e.preventDefault();
          cancel(true);
        } else if (e.key === "Enter") {
          e.preventDefault();
          if (readOnly()) return;
          const name = input.value.trim();
          if (!name) {
            input.setAttribute("aria-invalid", "true");
            input.setCustomValidity(t("arrangement.nameRequired"));
            input.reportValidity();
            return;
          }
          if (name === props.target.initial) cancel(true);
          else void apply(name);
        }
      }} />
  </Portal>;
}

export function labelActions(options: {
  row: ClipRow;
  placement?: ClipRowPlacement;
  uses: number;
  anchor: HTMLElement;
  current: (owner?: DraftReader) => boolean;
  disabled: boolean;
  rename: (target: RenameTarget) => void;
  edit: (submit: () => Promise<boolean>, owner?: DraftReader) => Promise<boolean>;
}): ContextMenuItem[] {
  const { row, placement: p, anchor, current, disabled } = options;
  const submit = store.captureLabelEdit();
  async function apply(edit: LabelEdit, owner?: DraftReader) {
    if (!current(owner) || disabled || !anchor.isConnected) return false;
    return options.edit(async () => {
      try {
        const applied = await submit(edit, owner);
        if (!applied && current(owner)) store.setError(t("arrangement.labelError"));
        return applied;
      } catch (error) {
        const code = (error as { code?: string } | null)?.code;
        throw t(code === "clip.duplicate" ? "arrangement.duplicateName" : "arrangement.labelError");
      }
    }, owner);
  }
  function rename(title: string, initial: string, edit: (name: string) => LabelEdit): ContextMenuItem {
    return { label: title, disabled, onSelect: () => {
      if (!disabled && current() && anchor.isConnected) {
        options.rename({ title, anchor, initial, apply: (name, owner) => apply(edit(name), owner) });
      }
    } };
  }
  const items: ContextMenuItem[] = [];
  if (p) {
    items.push(rename(t("arrangement.placementLabel"), p.label,
      name => ({ action: "placement_name", id: p.id, name })));
    items.push({ label: t(p.muted ? "arrangement.unmuteUse" : "arrangement.muteUse"), disabled,
      onSelect: () => { void apply({ action: "placement_mute", id: p.id, muted: !p.muted }); } });
    items.push({ type: "heading", label: t("arrangement.definition", { name: p.clipName, n: options.uses }) });
    items.push(rename(t("arrangement.renameClip"), p.clipName,
      name => ({ action: "clip_name", id: p.clipId, name })));
  } else {
    items.push(rename(t("menu.track.rename"), row.name,
      name => ({ action: "track_name", id: row.id, name })));
    items.push({ label: t(row.muted ? "menu.track.unmute" : "menu.track.mute"), disabled,
      onSelect: () => { void apply({ action: "track_mute", id: row.id, muted: !row.muted }); } });
  }
  if (!disabled) items.push({
    type: "palette", label: t("menu.track.colour"),
    colours: COLOUR_PALETTE.map(c => ({ hex: c.hex, label: t(c.key) })),
    value: (p ? p.color : row.color)?.toLowerCase(),
    onPick: color => {
      closeContextMenu();
      void apply(p ? { action: "clip_color", id: p.clipId, color } : { action: "track_color", id: row.id, color });
    },
  });
  return items;
}

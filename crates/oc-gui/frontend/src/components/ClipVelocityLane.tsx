/**
 * Interactive velocity lane for the authored ClipRoll editor.
 * Displays vertical velocity stems (1–127) aligned to note onsets and commits
 * drag adjustments or Ramp / Scale / Compress transforms atomically in one
 * `clip_edit_note` batch.
 */
import { For, createSignal } from "solid-js";
import { i18n } from "../stores/i18n";
import { beginPointerDrag } from "../utils/pointerDrag";
import type { RollNoteRef } from "../utils/clipNoteTransforms";
import "./ClipVelocityLane.css";

const t = i18n.t;
const DEFAULT_VELOCITY = 96;

interface Props {
  notes: readonly RollNoteRef[];
  selectedKeys: ReadonlySet<string>;
  noteKey: (note: RollNoteRef) => string;
  rollEnd: number;
  disabled: boolean;
  onCommitVelocity: (note: RollNoteRef, velocity: number) => void;
  onRamp: () => void;
  onScale: (percent: number) => void;
  onCompress: (target: number) => void;
}

export function ClipVelocityLane(props: Props) {
  const [preview, setPreview] = createSignal<{ key: string; velocity: number } | null>(null);
  const selectedCount = () => props.selectedKeys.size;

  function startDrag(e: PointerEvent, note: RollNoteRef, track: HTMLElement) {
    if (e.button !== 0 || props.disabled) return;
    e.preventDefault();
    const key = props.noteKey(note);
    const compute = (clientY: number) => {
      const rect = track.getBoundingClientRect();
      const frac = 1 - (clientY - rect.top) / Math.max(1, rect.height);
      return Math.max(1, Math.min(127, Math.round(frac * 126 + 1)));
    };
    const initial = compute(e.clientY);
    setPreview({ key, velocity: initial });
    let latest = initial;
    beginPointerDrag({
      element: e.currentTarget as Element,
      pointerId: e.pointerId,
      cursor: "ns-resize",
      onMove(_x, y) {
        latest = compute(y);
        setPreview({ key, velocity: latest });
      },
      onEnd(committed) {
        setPreview(null);
        if (committed && latest !== (note.velocity ?? DEFAULT_VELOCITY)) {
          props.onCommitVelocity(note, latest);
        }
      },
    });
  }

  let fieldEl!: HTMLDivElement;

  return (
    <div class="ce-velocity-lane" role="region" aria-label={t("menu.note.velocity")}>
      <div class="ce-velocity-header">
        <span class="ce-velocity-title">{t("menu.note.velocity")}</span>
        <div class="ce-velocity-tools">
          <button
            type="button"
            disabled={props.disabled || selectedCount() < 2}
            onClick={() => props.onRamp()}
          >
            {t("command.pattern.ramp")}
          </button>
          <button
            type="button"
            disabled={props.disabled || selectedCount() < 1}
            onClick={() => props.onScale(115)}
          >
            +15%
          </button>
          <button
            type="button"
            disabled={props.disabled || selectedCount() < 1}
            onClick={() => props.onScale(85)}
          >
            −15%
          </button>
          <button
            type="button"
            disabled={props.disabled || selectedCount() < 1}
            onClick={() => props.onCompress(96)}
          >
            {t("command.pattern.compress")}
          </button>
        </div>
      </div>
      <div class="ce-velocity-field" ref={fieldEl}>
        <For each={props.notes}>
          {(note) => {
            const key = props.noteKey(note);
            const velocity = () => {
              const live = preview();
              if (live && live.key === key) return live.velocity;
              return note.velocity ?? DEFAULT_VELOCITY;
            };
            const selected = () => props.selectedKeys.has(key);
            return (
              <button
                type="button"
                class="ce-velocity-stem"
                classList={{ selected: selected() }}
                disabled={props.disabled}
                aria-label={`${t("menu.note.velocity")} ${velocity()}`}
                title={`${t("menu.note.velocity")}: ${velocity()}`}
                style={{
                  left: `${(note.start / Math.max(1, props.rollEnd)) * 100}%`,
                  height: `${(velocity() / 127) * 100}%`,
                }}
                onPointerDown={(e) => startDrag(e, note, fieldEl)}
              />
            );
          }}
        </For>
      </div>
    </div>
  );
}

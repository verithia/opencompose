import { For, type JSX } from "solid-js";
import { i18n } from "../stores/i18n";
import { useTooltip } from "./Tooltip";

export function ExportHeader(props: {
  title: string;
  detail: string;
  onClose: () => void;
  disabled?: boolean;
}) {
  return (
    <header class="midi-dialog-header">
      <div class="export-heading">
        <div class="midi-dialog-title">{props.title}</div>
        <div class="midi-dialog-subtitle">{props.detail}</div>
      </div>
      <button
        type="button"
        class="midi-icon-btn export-audio-close"
        disabled={props.disabled}
        aria-label={i18n.t("export.audio.close")}
        onClick={props.onClose}
        {...useTooltip(() => i18n.t("export.audio.close"))}
      >
        ×
      </button>
    </header>
  );
}

export function ExportDestination(props: {
  path: string | null;
  placeholder: string;
  missing?: boolean;
  choose: () => void;
  buttonClass?: string;
}) {
  return (
    <div class="export-field">
      <span class="midi-field-label">{i18n.t("export.destination")}</span>
      <div class="export-audio-path-row">
        <span
          class="export-audio-path selectable"
          classList={{ "midi-muted": !props.path, "export-audio-validation": !props.path && props.missing }}
          {...useTooltip(() => props.path ?? props.placeholder)}
        >
          {props.path ?? props.placeholder}
        </span>
        <button class={`midi-btn ${props.buttonClass ?? "export-audio-choose"}`} onClick={props.choose}>
          {i18n.t("export.audio.choose")}
        </button>
      </div>
    </div>
  );
}

/** Keep the active radio in the tab order and leave number fields to the browser. */
export const exportChoiceKeys: JSX.EventHandler<HTMLElement, KeyboardEvent> = (event) => {
  if (!(event.target instanceof HTMLButtonElement) || event.altKey || event.metaKey || event.ctrlKey) return;
  const group = event.target.closest('[role="radiogroup"]');
  if (!group) return;
  const buttons = [...group.querySelectorAll<HTMLButtonElement>('button[role="radio"]:enabled')];
  const current = buttons.indexOf(event.target);
  if (current < 0) return;
  let next: number;
  switch (event.key) {
    case "ArrowRight": case "ArrowDown": next = (current + 1) % buttons.length; break;
    case "ArrowLeft": case "ArrowUp": next = (current + buttons.length - 1) % buttons.length; break;
    case "Home": next = 0; break;
    case "End": next = buttons.length - 1; break;
    default: return;
  }
  event.preventDefault();
  event.stopPropagation();
  buttons[next].focus();
  buttons[next].click();
};

export function ExportChoices<T extends string | number>(props: {
  label: string;
  values: readonly T[];
  selected: T;
  onSelect: (value: T) => void;
  text?: (value: T) => string;
  unit?: string;
  buttonProps?: (value: T) => JSX.ButtonHTMLAttributes<HTMLButtonElement>;
  children?: JSX.Element;
}) {
  return (
    <div class="export-field">
      <span class="midi-field-label">{props.label}</span>
      <div class="export-choice-line">
        <div class="midi-segmented" role="radiogroup" aria-label={props.label}>
          <For each={props.values}>
            {(value) => (
              <button
                {...props.buttonProps?.(value)}
                type="button"
                classList={{ "midi-segment": true, active: props.selected === value }}
                role="radio"
                tabIndex={props.selected === value ? 0 : -1}
                aria-checked={props.selected === value}
                onClick={() => props.onSelect(value)}
              >
                {props.text ? props.text(value) : value}
              </button>
            )}
          </For>
        </div>
        {props.unit}
      </div>
      {props.children}
    </div>
  );
}

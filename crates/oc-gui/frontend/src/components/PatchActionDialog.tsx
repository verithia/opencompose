import { Show, createSignal, onMount, type JSX } from "solid-js";
import { i18n } from "../stores/i18n";

/**
 * Confirmation for patch lifecycle actions, with an optional name field.
 * The confirm handler
 * returns an error message, or null when the action succeeded.
 */
export function PatchActionDialog(props: {
  title: string;
  /** Prefilled name; selected so typing replaces it. */
  initial?: string;
  children?: JSX.Element;
  confirmLabel: string;
  onConfirm: (name: string) => Promise<string | null>;
  onClose: () => void;
}) {
  const [value, setValue] = createSignal(props.initial ?? "");
  const [error, setError] = createSignal("");
  const [busy, setBusy] = createSignal(false);
  let input: HTMLInputElement | undefined;
  let cancel: HTMLButtonElement | undefined;

  onMount(() => {
    (input ?? cancel)?.focus();
    input?.select();
  });

  const submit = async () => {
    if (busy()) return;
    const name = value().trim();
    if (props.initial !== undefined && !name) {
      setError(i18n.t("synth.ui.nameRequired"));
      return;
    }
    setBusy(true);
    const message = await props.onConfirm(name);
    setBusy(false);
    if (message) {
      setError(message);
      return;
    }
    props.onClose();
  };

  return (
    <div
      class="patch-action-dialog"
      classList={{ "patch-action-review": props.initial === undefined }}
      role="dialog"
      aria-label={props.title}
      onKeyDown={(event) => {
        event.stopPropagation();
        if (event.key === "Escape" && !busy()) {
          event.preventDefault();
          props.onClose();
        }
        if (event.key === "Enter" && props.initial !== undefined) {
          event.preventDefault();
          void submit();
        }
      }}
    >
      <Show when={props.initial !== undefined} fallback={<div class="patch-action-field">{props.title}</div>}>
        <label class="patch-action-field">
          <span>{props.title}</span>
          <input
            ref={(element) => { input = element; }}
            type="text"
            value={value()}
            onInput={(event) => { setValue(event.currentTarget.value); setError(""); }}
          />
        </label>
      </Show>
      {props.children}
      <Show when={error()}>
        <p class="patch-action-error" role="alert">{error()}</p>
      </Show>
      <div class="patch-action-buttons">
        <button ref={(element) => { cancel = element; }} type="button" disabled={busy()} onClick={props.onClose}>
          {i18n.t("dialog.cancel")}
        </button>
        <button type="button" class="primary" disabled={busy()} onClick={() => void submit()}>
          {props.confirmLabel}
        </button>
      </div>
    </div>
  );
}

import { copyToClipboard } from "../ai/export";
import { createSignal, For, Match, Show, Switch } from "solid-js";
import { i18n } from "../stores/i18n";
import { commandBindingLabel } from "../stores/keymap";
import type { GuidePage } from "../stores/onboarding";
import piano from "./guide-piano.ocp?raw";
import room from "./guide-room.ocp?raw";
import duck from "./guide-duck.ocp?raw";

const shortcuts = [
  ["panel.clips", "view.toggleClips"],
  ["panel.pianoroll", "view.togglePianoRoll"],
  ["panel.presets", "view.togglePresets"],
  ["panel.mixer", "view.toggleMixer"],
] as const;

const start = `ocp session start --workspace "$work" --project "$work/song.ocp" --title Sketch --clips`;
const binding = `ocp session --host "$host" --session "$conversation" --workspace "$work" --project "$project"`;

/** Read-only examples. Only the project editor applies text to a document. */
function Example(props: { text: string; project?: boolean }) {
  const [copyState, setCopyState] = createSignal<"pending" | "failed" | "done">();
  const copy = async () => {
    if (copyState() === "pending") return;
    setCopyState("pending");
    try {
      await copyToClipboard(props.text);
      setCopyState("done");
    } catch {
      setCopyState("failed");
    }
  };
  return (
    <div class="guide-example">
      <pre tabIndex={0} class="selectable"><code>{props.text.trim()}</code></pre>
      <Show when={props.project}>
        <div class="guide-copy">
          <button type="button" class="onboarding-secondary" aria-disabled={copyState() === "pending"}
            onClick={() => void copy()}>{i18n.t("guide.copy")}</button>
          <Show when={copyState() === "done"}><span role="status">{i18n.t("guide.copied")}</span></Show>
          <Show when={copyState() === "failed"}><span role="alert">{i18n.t("guide.copyFailed")}</span></Show>
        </div>
      </Show>
    </div>
  );
}

export function OnboardingLessons(props: { page: GuidePage }) {
  const label = i18n.t;
  const editor = () => label("panel.dsl");
  const apply = () => label("dsl.apply");
  const newClip = () => label("workspace.newClipProject");
  return (
    <div class="guide-lesson">
      <Switch>
        <Match when={props.page === "welcome"}>
          <p>{label("guide.welcome.body")}</p>
          <p>{label("guide.welcome.clip")}</p>
          <div class="guide-score" aria-hidden="true">
            <For each={[1, 2]}>{bar =>
              <div><b>{bar}</b><span /><span /><span /></div>
            }</For>
          </div>
          <p>{label("guide.welcome.assistant")}</p>
          <div class="guide-shortcuts">
          <h2>{label("guide.welcome.score")}</h2>
          <ul class="guide-keys">
            <For each={shortcuts}>{([key, command]) =>
              <li><Show when={commandBindingLabel(command)}>{binding =>
                <kbd class="onboarding-key">{binding()}</kbd>
              }</Show>{label(key)}</li>
            }</For>
          </ul>
          </div>
        </Match>
        <Match when={props.page === "preset"}>
          <p>{label("guide.preset.start", { menu: label("toolbar.fileMenu"), newClip: newClip(), editor: editor() })}</p>
          <Show when={commandBindingLabel("view.toggleDsl")}>{binding =>
            <div class="guide-keys"><kbd class="onboarding-key">{binding()}</kbd>{editor()}</div>
          }</Show>
          <p>{label("guide.preset.body")}</p>
          <Example text={piano.split("@clip")[0]} />
          <p>{label("guide.preset.next", { apply: apply() })}</p>
        </Match>
        <Match when={props.page === "clip"}>
          <p>{label("guide.clip.body", { newClip: newClip(), editor: editor(), apply: apply() })}</p>
          <Example project text={piano} />
          <p>{label("guide.clip.result")}</p>
        </Match>
        <Match when={props.page === "move"}>
          <p>{label("guide.move.shared", { apply: apply() })}</p>
          <p>{label("guide.move.body", {
            placement: label("dsl.placement"), start: label("dsl.start"), move: label("dsl.move"),
          })}</p>
          <div class="guide-score moved" aria-hidden="true">
            <For each={[1, 3]}>{bar =>
              <div><b>{bar}</b><span /><span /><span /></div>
            }</For>
          </div>
          <p>{label("guide.move.result")}</p>
        </Match>
        <Match when={props.page === "mix" || props.page === "sidechain"}>
          <p>{label("guide.mix.start", { newClip: newClip(), editor: editor(), apply: apply() })}</p>
          <Show when={props.page === "mix"} fallback={
            <>
              <Example project text={duck} />
              <p>{label("guide.sidechain.body")}</p>
            </>
          }>
            <Example project text={room} />
            <p>{label("guide.mix.body")}</p>
          </Show>
        </Match>
        <Match when={props.page === "ask"}>
          <p>{label("guide.ask.body", { ask: label("ai.permission.require_approval") })}</p>
          <blockquote class="selectable">{label("guide.ask.prompt")}</blockquote>
          <p>{label("guide.ask.listen", { approve: label("ai.approval.approve"), undo: label("command.edit.undo") })}</p>
        </Match>
        <Match when={props.page === "start"}>
          <p>{label("guide.start.body")}</p>
          <Example text={start} />
          <p>{label("guide.start.policy")}</p>
          <Example text={binding + " status\n" + binding + " shutdown"} />
        </Match>
        <Match when={props.page === "attach"}>
          <p>{label("guide.attach.body", { create: label("ai.sessions.new") })}</p>
          <Example text="ocp session discover" />
          <p>{label("guide.attach.verify")}</p>
          <Example text={binding + " attach\n" + binding + " detach"} />
          <p>{label("guide.attach.policy")}</p>
        </Match>
      </Switch>
    </div>
  );
}

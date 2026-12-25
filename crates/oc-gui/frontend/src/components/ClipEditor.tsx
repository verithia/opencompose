import { ClipAutomationEditor } from "./ClipAutomationEditor";
import { createEffect, createMemo, createSignal, For, on, onCleanup, onMount, Show } from "solid-js";
import { pluginFormatLabel } from "../devices/labels";
import { i18n } from "../stores/i18n";
import { panelStore } from "../stores/panels";
import { isSecondaryClick } from "../stores/gesture";
import { clipEditTarget, type ClipScope } from "../stores/projectApi";
import { store } from "../stores/project";
import { terminalEditing } from "../stores/externalProjectChanges";
import { hasClipDraft, hasSampleDraft, workspaceEpoch } from "../stores/documentAdmission";
import { clipContentInfo, clipInfo, level, port, positionLabel, routes, type Sample } from "../utils/clipInfo";
import { clipEffectName, effectChainLookup, effectPortNeedsProof, indexEffectPorts, isNamedPort, outputs, portKey, type NamedPort, type Output, type Part, type Preset, type Score } from "../utils/clipMusic";
import { projectClock } from "../utils/projectClock";
import { createInstrumentPicker } from "./InstrumentPicker";
import { ClipHostedControls } from "./ClipHostedControls";
import { outputPortRequests, useOutputPorts } from "../stores/clipOutputPorts";
import { ClipRoutes, clipOutputMenuItems, type ClipOutputActions } from "./ClipRoutes";
import { ClipSampleSettings } from "./ClipSampleSettings";
import { ClipRoll } from "./ClipRoll";
import { OpenedClips } from "./OpenedClips";
import { showClipSource } from "./ClipTimeline";
import { useTooltip } from "./Tooltip";
import { useContextMenuTrigger } from "./ContextMenu";
import { dialogOpen } from "./modalEscape";
import "./ClipEditor.css";

const t = i18n.t;

function sourceName(preset?: Preset) {
  if (preset?.source.Kit) return t("preset.drumkit");
  const device = preset?.source.Device;
  if (!device) return "";
  const format = device.kind === "Builtin" ? t("preset.builtin") : device.kind === "Sample" ? t("preset.sample")
    : device.kind === "Soundfont" ? "SoundFont" : pluginFormatLabel(device.kind);
  const source = device.plugin ?? device.file;
  const name = source === "builtin.open_synth" ? "OpenSynth" : source === "builtin.drumkit" ? t("preset.drumkit") : source;
  return [format, name, device.program == null ? "" : "#" + device.program].filter(Boolean).join(" · ");
}

const portName = (output: Output) => portKey(output.selector) === "out1" ? t("clipEditor.main") : port(output.selector);

function navigate(event: KeyboardEvent & { currentTarget: HTMLElement }) {
  if (event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return;
  const buttons = Array.from(event.currentTarget.querySelectorAll<HTMLButtonElement>("button"));
  const index = buttons.indexOf(event.target as HTMLButtonElement);
  const next = event.key === "ArrowDown" ? index + 1 : event.key === "ArrowUp" ? index - 1
    : event.key === "Home" ? 0 : event.key === "End" ? buttons.length - 1 : undefined;
  if (index < 0 || next == null) return;
  event.preventDefault();
  event.stopPropagation();
  const target = buttons[(next + buttons.length) % buttons.length];
  target.focus();
  target.click();
}

export function ClipEditor(props: { visible?: boolean }) {
  const rollScroll = new Map<string, { left: number; top: number }>();
  createEffect(on(() => store.documentIdentity().generation, () => rollScroll.clear(), { defer: true }));
  createEffect(on([() => store.documentIdentity().generation, () => store.documentLoadPending],
    () => store.initializeOpenedClips()));
  const clock = createMemo(() => projectClock(store.project.properties));
  const project = () => store.authored()?.project as { presets?: Preset[] } | undefined;
  const presets = createMemo(() => new Map(project()?.presets?.map((preset, slot) => [preset.name, { preset, slot }])));
  const current = createMemo(() => store.authoredClipUses().byPlacement.get(store.selectedPlacementId()!));
  const item = () => current()?.item;
  const definition = createMemo(() => store.selectedPlacementId() === null
    ? store.authoredClipDefinitions().get(store.activeOpenedClip()!) : undefined);
  const content = () => item() ?? definition();
  const hasContent = () => !!content();
  const clipId = () => item()?.clipId ?? definition()?.id;
  const placementId = () => item()?.id ?? null;
  const clipName = () => item()?.clipName ?? definition()?.name ?? "";
  const uses = createMemo(() => store.authoredClipUses().byClip.get(clipId()!) ?? []);
  const kind = () => content()?.kind;
  const score = createMemo(() => kind() === "notes" ? content()!.data as Score : undefined);
  // A definition can borrow a real placement's clock and hosted instance.
  // Its edit target is still the shared clip, independent of either context.
  const placementContext = createMemo(() => {
    const clip = definition();
    return item() ?? (clip && store.preferredClipUse(clip.id)?.item);
  });
  const preview = createMemo(() => {
    const id = clipId();
    return id === undefined ? undefined : store.clipPreviewTarget(id);
  });
  const auditionOwner = Symbol();
  const focusedAuditionClipId = createMemo(() => props.visible === false ? null : preview()?.target.id ?? null);
  createEffect(on([focusedAuditionClipId, () => store.documentIdentity().generation, workspaceEpoch, () => store.documentLoadPending],
    ([id, , , pending]) => {
      if (!pending) store.setClipAuditionFocus(auditionOwner, id);
    }));
  onCleanup(() => store.setClipAuditionFocus(auditionOwner, null));
  const previewAction = () => {
    const target = preview()?.target;
    return target && store.authoredPreviewAction(target);
  };
  const previewLabel = () => t(previewAction() === "pause" ? "tooltip.previewPause"
    : previewAction() === "resume" ? "tooltip.previewResume" : "menu.clip.preview");
  const origin = () => {
    const placement = placementContext();
    return placement ? placement.start - placement.offset : 0;
  };
  const length = () => {
    const placement = placementContext();
    return placement ? placement.sourceLength ?? placement.pass + placement.offset : definition()?.duration ?? 0;
  };
  const sourceKey = createMemo(() => `${store.documentIdentity().generation}/${placementId() ?? `clip-${clipId()}`}`);
  const instruments = createMemo(() => (score()?.instruments ?? []).map(part => ({
    part, preset: presets().get(part.preset)?.preset, ports: outputs(score()!, part),
  })));
  const saved = store.selectedClipPart;
  const selected = createMemo(() => {
    const pick = saved(), parts = instruments();
    if (!pick) return parts[0];
    if (pick.clip === clipId()) return parts.find(p => p.part.id === pick.part) ?? parts[0];
    // Make unique preserves the placement and local instrument names but allocates new IDs.
    if (pick.placement === item()?.id) return parts.find(p => p.part.name === pick.name) ?? parts[0];
    return parts[0];
  });
  const output = createMemo(() => {
    const pick = saved(), voice = selected();
    if (!voice) return;
    const same = (pick?.clip === clipId() && pick?.part === voice.part.id) ||
      (pick?.placement === item()?.id && pick?.name === voice.part.name);
    return (same && voice.ports.find(p => portKey(p.selector) === pick?.output)) || voice.ports[0];
  });
  const hosted = () => {
    const source = selected()?.preset?.source.Device;
    return !!source && ["Vst3", "Clap", "Vst2", "Lv2", "Au"].includes(source.kind);
  };
  const routeTarget = createMemo(() => {
    const voice = selected(), out = output(), name = clipName();
    return voice && out && { clipName: name, part: voice.part, preset: voice.preset, output: out };
  });
  const selectedPreset = createMemo(() => selected()?.preset);
  const effectPorts = createMemo(() => indexEffectPorts(selectedPreset()));
  const portFacts = useOutputPorts(() => {
    const requests = outputPortRequests();
    const voice = selected();
    const indexed = voice && presets().get(voice.part.preset);
    const ports = effectPorts();
    if (!voice || !indexed || !ports.groups.length) return requests.list();
    let named = ports.named;
    for (const { selector } of voice.ports) if (effectPortNeedsProof(ports, selector)) {
      if (isNamedPort(selector)) requests.add(indexed.slot, indexed.preset.id, [selector]);
      requests.add(indexed.slot, indexed.preset.id, named);
      named = [];
    }
    return requests.list();
  });
  const effectChain = createMemo(() => effectChainLookup(effectPorts(), portFacts.number()));
  const fx = createMemo(() => {
    const port = output()?.selector;
    const ports = effectPorts();
    const chain = port && effectChain()(port);
    const number = portFacts.number();
    const missing = (selector: NamedPort) => ports.presetId == null || number?.(ports.presetId, selector) === undefined;
    const unverified = !!port && !chain && effectPortNeedsProof(ports, port)
      && ((isNamedPort(port) && missing(port)) || ports.named.some(missing));
    return { chain: chain || [], namedGroups: ports.named.length > 0, unverified };
  });
  // A named reference edits its definition by default. The local override
  // belongs to one placement and survives inspection of other parts or ports.
  const defaultScope = (): ClipScope => item()?.shared ? "linked" : "occurrence";
  const [scope, setScope] = createSignal<ClipScope>(defaultScope());
  createEffect(on(createMemo(() =>
    [item()?.id, item()?.clipId, item()?.shared, uses().length > 1, store.documentIdentity().generation].join("/")),
    () => setScope(defaultScope())));
  const editTarget = createMemo(() => {
    const clip = clipId();
    return clip === undefined ? undefined : clipEditTarget(clip, placementId(), scope());
  });
  const [fxScope, setFxScope] = createSignal<ClipScope>("linked");
  const fxSelection = createMemo(() => ({
    source: sourceKey(),
    part: selected()?.part.name,
    preset: selected()?.preset?.id,
  }));
  createEffect(on(fxSelection, (next, previous) => {
    const isolated = store.outputOccurrence(store.authored()) === placementId();
    if (!previous || next.source !== previous.source || next.part !== previous.part ||
      (next.preset !== previous.preset && !isolated)) setFxScope("linked");
  }));
  const sampleKey = createMemo(() => kind() === "sample" && `${sourceKey()}/${store.documentRevision()}`);
  const sampleRouteTarget = createMemo(() =>
    kind() === "sample" ? { clipName: clipName(), sample: content()!.data as Sample } : undefined);
  const [column, setColumn] = createSignal<"clips" | "parts" | "outputs" | "roll">("roll");
  const [compactOutputs, setCompactOutputs] = createSignal(false);
  let editor!: HTMLDivElement;
  let outputToggle: HTMLButtonElement | undefined;
  createEffect(() => {
    if (!hasClipDraft()) return;
    const guard = (event: PointerEvent) => {
      if (!(event.target instanceof Node) || !outputToggle?.contains(event.target)) return;
      // Leave the draft focused. Its ordinary outside-pointer listener is on document.
      event.preventDefault();
      event.stopPropagation();
    };
    window.addEventListener("pointerdown", guard, true);
    onCleanup(() => window.removeEventListener("pointerdown", guard, true));
  });
  let rollToolbar!: HTMLDivElement;
  // WebKit can focus the panel on mouse down before delivering a button
  // click. Switching columns then hides the very button being activated.
  onMount(() => {
    const reveal = () => { if (hasContent()) setColumn("roll"); };
    editor.addEventListener("oc:show-clip-roll", reveal);
    onCleanup(() => editor.removeEventListener("oc:show-clip-roll", reveal));
  });
  const focusRoll = () => {
    setColumn("roll");
    editor.focus({ preventScroll: true });
  };
  const picker = createInstrumentPicker(focusRoll, focusRoll);
  function selectPart(part: Part, output?: Output) {
    store.setSelectedClipPart({ clip: clipId()!, placement: placementId(),
      part: part.id, name: part.name, output: output && portKey(output.selector) });
  }
  function reveal(id: number) {
    window.dispatchEvent(new CustomEvent("oc:reveal-placement", { detail: { id } }));
  }
  function editVoicePreset(preset?: Preset) {
    if (!preset) return;
    store.focusPresetInEditor(preset.name);
    panelStore.openBottom(preset.source.Kit ? "drumpads" : "presets");
  }
  function openInstrumentPicker(opener: HTMLElement, part?: Part) {
    // WebKit does not focus a button on pointer activation.
    opener.focus({ preventScroll: true });
    if (part && selected()?.part.id !== part.id) selectPart(part);
    const placement = placementId();
    if (placement === null) picker.openDefinition(clipId()!, part);
    else picker.open(placement, scope(), part);
  }
  function instrumentMenu(voice: () => ReturnType<typeof instruments>[number]) {
    return useContextMenuTrigger(() => {
      if (picker.blocked()) return;
      const { part, preset } = voice();
      const source = store.authored();
      const path = store.filePath();
      const stamp = store.clockTarget();
      const target = editTarget();
      const currentVoice = () => {
        if (picker.blocked() || store.authored() !== source || store.filePath() !== path || editTarget() !== target) return;
        const live = store.clockTarget();
        if (live.generation !== stamp.generation || live.document_start !== stamp.document_start ||
          live.revision !== stamp.revision || live.content_epoch !== stamp.content_epoch || live.save_epoch !== stamp.save_epoch) return;
        return instruments().find(entry => entry.part.id === part.id);
      };
      return {
        ariaLabel: t("clipEditor.instrumentMenu", { name: part.name }),
        available: () => !!currentVoice(),
        items: opener => [
          { label: t("clipEditor.editPreset"), disabled: preset == null, onSelect: () => {
            const entry = currentVoice();
            if (opener.isConnected && entry?.preset) editVoicePreset(entry.preset);
          } },
          { label: t("clipEditor.changePreset"), disabled: preset?.id == null, onSelect: () => {
            const entry = currentVoice();
            if (opener.isConnected && entry?.preset?.id != null) openInstrumentPicker(opener, entry.part);
          } },
          { label: t("clipEditor.showOutputs"), onSelect: () => {
            const entry = currentVoice();
            if (!opener.isConnected || !entry) return;
            if (selected()?.part.id !== entry.part.id) selectPart(entry.part);
            setCompactOutputs(false);
            setColumn("outputs");
            outputToggle?.focus({ preventScroll: true });
          } },
        ],
      };
    });
  }
  let outputActions: ClipOutputActions | undefined;
  function registerOutputActions(actions: ClipOutputActions) {
    outputActions = actions;
    return () => { if (outputActions === actions) outputActions = undefined; };
  }
  function outputMenu(candidate: () => Output) {
    return useContextMenuTrigger(() => {
      const part = selected()?.part;
      if (!part || picker.blocked() || store.documentDecisionActive() || dialogOpen()) return;
      const out = candidate();
      const activeOutput = output();
      const target = editTarget();
      const authority = store.captureDocumentAuthority();
      const available = () => authority() && editTarget() === target && selected()?.part === part &&
        candidate() === out && output() === activeOutput && !picker.blocked() && !store.documentDecisionActive() && !dialogOpen();
      const label = [clipName(), part.name, port(out.selector)].join(" / ");
      function run(action: (commands: ClipOutputActions) => void) {
        if (!available()) return;
        if (out !== output()) selectPart(part, out);
        const commands = outputActions;
        if (commands?.output === out) action(commands);
      }
      return { ariaLabel: label, available, items: opener => clipOutputMenuItems(out, label, {
        addSend: () => run(commands => commands.addSend(opener)),
        resetGain: () => run(commands => commands.resetGain()),
      }, opener) };
    });
  }
  const useLabel = (use: NonNullable<ReturnType<typeof current>>) =>
    [use.item.label === use.item.clipName ? "" : use.item.label, use.row.name,
      positionLabel(clock(), use.item.start)].filter(Boolean).join(" · ");
  createEffect(() => {
    const pick = saved(), voice = selected(), out = output();
    if (voice && out && (pick?.placement !== placementId() || pick?.clip !== clipId() ||
      pick?.part !== voice.part.id || pick?.name !== voice.part.name || pick?.output !== portKey(out.selector)))
      selectPart(voice.part, out);
  });
  createEffect(on(hasContent, present => { if (present) setColumn("roll"); }));
  createEffect(on(() => definition()?.id, id => { if (id !== undefined) setColumn("roll"); }));
  createEffect(() => {
    if (!hasContent()) setColumn("clips");
    else if (!score() && column() !== "clips") setColumn("roll");
  });
  function revealList(section: "ce-parts" | "ce-outputs") {
    const button = editor.querySelector<HTMLElement>(`.${section} .ce-list button[aria-pressed=true]`);
    const list = button?.closest<HTMLElement>(".ce-list");
    if (!list?.clientHeight || !button) return;
    const y = button.getBoundingClientRect().top - list.getBoundingClientRect().top;
    if (y < 0 || y + button.offsetHeight > list.clientHeight) list.scrollTop += y - list.clientHeight / 2;
  }
  createEffect(on([column, selected, output, compactOutputs], ([tab, part, port, compact], before) => {
    const changedTab = tab !== before?.[0];
    const changedCompact = compact !== before?.[3];
    const showPart = part !== before?.[1] || (changedTab && !changedCompact);
    const showOutput = port !== before?.[2] || changedTab || changedCompact;
    // Wait for the active layout and keep the other column's scroll position.
    const frame = requestAnimationFrame(() => {
      if (showPart) revealList("ce-parts");
      if (showOutput) revealList("ce-outputs");
    });
    onCleanup(() => cancelAnimationFrame(frame));
  }));

  return <div ref={editor} class="clip-editor" inert={terminalEditing()} aria-busy={terminalEditing()}
    data-column={column()} tabIndex={-1} role="region" aria-label={t("clipEditor.title")}>
    <picker.View />
    <div class="ce-workspace">
    <OpenedClips clock={clock()} reveal={reveal} showInEditor={focusRoll} />
    <div class="ce-heading">
      <div class="ce-identity">
        <Show when={hasContent()} fallback={<span>{t("clipEditor.empty")}</span>}>
          <Show when={preview()}>{selection =>
            <button type="button" title={previewLabel()} aria-label={previewLabel()} aria-pressed={previewAction() === "pause"}
              disabled={!!store.documentLoadPending || store.documentDecisionActive()}
              onClick={e => {
                e.currentTarget.blur();
                const { target, start, label } = selection();
                void store.previewAuthored(target, start, label);
              }}>{previewAction() === "pause" ? "Ⅱ" : "▶"}</button>
          }</Show>
          <strong title={clipName()}>{clipName()}</strong>
        </Show>
        <Show when={item()}>{p => <>
          <Show when={uses().length > 1 && (selected() || kind() === "sample" || kind() === "automation")}>
            <select aria-label={t("clipEditor.scope")} value={scope()} disabled={hasSampleDraft()}
              onChange={e => { if (!hasSampleDraft()) setScope(e.currentTarget.value === "linked" ? "linked" : "occurrence"); }}>
              <option value="occurrence">{t("clipEditor.single")}</option>
              <option value="linked">{t("clipEditor.linked", { n: uses().length })}</option>
            </select>
          </Show>
          <Show when={uses().length > 1}>
            <select class="ce-occurrence" aria-label={t("dsl.placement")} title={current() ? useLabel(current()!) : undefined}
              ref={select => createEffect(() => {
                // Rebuilt options need the selected ID even when it stays the same.
                uses();
                select.value = String(p().id);
              })}
              disabled={!store.canSelectPlacement()}
              onChange={e => {
                const id = Number(e.currentTarget.value);
                if (store.selectPlacement(id)) reveal(id);
                else e.currentTarget.value = String(p().id);
              }}>
              <For each={uses()}>{(use, index) => <option value={use.item.id}>{index() + 1} · {useLabel(use)}</option>}
              </For>
            </select>
          </Show>
        </>}</Show>
        <Show when={sampleRouteTarget()}>{target =>
          <span class="ce-sample-dest" title={t("mixer.routesTo") + ": " + routes(target().sample.mix)}>
            {t("clipEditor.output")}: {routes(target().sample.mix)}
          </span>
        }</Show>
      </div>
      <div class="ce-roll-toolbar-host" ref={rollToolbar} />
      <Show when={hasContent() && !selected()}>
        <button class="ce-edit-source" type="button" onClick={showClipSource}>{t("arrangement.editSource")}</button>
      </Show>
    </div>
    <div class="ce-switch">
      <button aria-pressed={column() === "clips"} onClick={() => setColumn("clips")}>{t("clipEditor.opened")}</button>
      <Show when={score()}>
        <button aria-pressed={column() === "parts"} onClick={() => setColumn("parts")}>{t("clipEditor.instrument")}</button>
        <button aria-pressed={column() === "outputs"} onClick={() => setColumn("outputs")}>{t("clipEditor.output")}</button>
      </Show>
      <Show when={hasContent()}><button aria-pressed={column() === "roll"} onClick={() => setColumn("roll")}>{t("clipEditor.source")}</button></Show>
      <Show when={selected()}>{voice => <span class="ce-active" title={voice().part.name}>{voice().part.name}</span>}</Show>
    </div>
    <div class="ce-body" classList={{ "ce-media": !score() }}>
      <Show when={score()} fallback={
        <div class="ce-details">
          <Show when={store.authored()?.dormant_hosted_automation?.includes(clipId() ?? 0)}>
            <p role="status">{t("clipEditor.hostedReceiverChanged")}</p>
          </Show>
          <Show when={kind() === "automation" && sourceKey()} keyed>{_key =>
            <ClipAutomationEditor data={content()!.data} target={editTarget()!} origin={origin()} length={length()}
              timingPlacement={definition() ? placementContext()?.id : undefined}
              revision={store.documentRevision()} clock={clock()} />
          }</Show>
          <Show when={kind() === "sample"}>
            <div class="ce-sample-workspace">
              <Show when={sampleRouteTarget()} keyed>{target =>
                <section class="ce-sample-output" aria-label={t("clipEditor.output")}>
                  <header class="ce-sample-section-header">{t("clipEditor.output")}</header>
                  <ClipRoutes sample={target.sample} clipName={target.clipName} target={editTarget()!} uses={uses().length} />
                </section>
              }</Show>
              <Show when={sampleKey()} keyed>{_key =>
                <section class="ce-sample-playback" aria-label={t("clipEditor.sampleSettings")}>
                  <ClipSampleSettings sample={content()!.data as Sample} target={editTarget()!} revision={store.documentRevision()} />
                </section>
              }</Show>
            </div>
          </Show>
          <div classList={{ "ce-sample-meta": kind() === "sample" }}>
            <For each={current() ? clipInfo(current()!.row, item()!, clock(), uses().length, { omitSampleControls: kind() === "sample" })
              : definition() ? clipContentInfo(definition()!, { omitSampleControls: kind() === "sample" }) : []}>{detail =>
              <div><strong>{detail.label}</strong> {detail.value}</div>
            }</For>
          </div>
        </div>
      }>
        <section class="ce-parts" aria-label={t("clipEditor.instrumentCount", { n: instruments().length })}>
          <header>
            <button type="button" aria-label={t("clipEditor.addInstrument")} title={t("clipEditor.addInstrument")}
              disabled={picker.blocked()} onClick={e => openInstrumentPicker(e.currentTarget)}>+</button>
            <Show when={selected()}>{voice =>
              <button type="button" aria-haspopup="dialog" disabled={picker.blocked() || voice().preset?.id == null}
                title={t("clipEditor.changePreset")} aria-label={t("clipEditor.changePreset") + " · " + voice().part.name}
                onClick={e => openInstrumentPicker(e.currentTarget, voice().part)}>
                <svg aria-hidden="true" width="15" height="15" viewBox="0 0 16 16" fill="none"
                  stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round">
                  <path d="M2 5h12l-3-3m3 9H2l3 3" />
                </svg>
              </button>
            }</Show>
            <span class="ce-part-count" aria-hidden="true" title={t("clipEditor.instrumentCount", { n: instruments().length })}>
              <span>{t("clipEditor.instruments")}</span><b>{instruments().length}</b>
            </span>
          </header>
          <div class="ce-list" onKeyDown={navigate}>
            {/* Local names survive isolation. Preserve focused buttons across refreshed snapshots. */}
            <For each={instruments().map(v => v.part.name)}>{(name, index) => {
              const voice = () => instruments()[index()];
              const active = () => selected() === voice();
              const source = () => sourceName(voice().preset);
              return <button type="button" aria-pressed={active()} tabIndex={active() ? 0 : -1}
                aria-haspopup="menu" aria-keyshortcuts="Shift+F10 ContextMenu" {...instrumentMenu(voice)}
                onClick={event => { if (!active() && !isSecondaryClick(event)) selectPart(voice().part); }}
                onDblClick={() => editVoicePreset(voice().preset)}
                {...useTooltip(() => {
                  const lookup = active() ? effectChain() : effectChainLookup(indexEffectPorts(voice().preset), portFacts.number());
                  const preset = voice().part.preset;
                  return { title: name, subtitle: [preset === name ? "" : preset, source()].filter(Boolean).join(" · "),
                    rows: voice().ports.map(out => ({ label: portName(out), value: [level(out.mix.gain),
                      lookup(out.selector)?.map(clipEffectName).join(" → "), "→ " + routes(out.mix)].filter(Boolean).join(" · ") })) };
                })}>
                <strong>{name}</strong>
                <Show when={voice().part.preset !== name}><span>{voice().part.preset}</span></Show>
                <Show when={voice().ports.length > 1}><small>{t("clipEditor.outputs", { n: voice().ports.length })}</small></Show>
              </button>;
            }}</For>
          </div>
          <Show when={selected()?.preset}>{preset =>
            <button type="button" class="ce-edit-preset" disabled={picker.blocked()}
              title={t("clipEditor.editPreset") + " · " + preset().name}
              aria-label={t("clipEditor.editPreset") + " · " + preset().name}
              onClick={() => editVoicePreset(preset())}>
              {t("clipEditor.editPreset")}
            </button>
          }</Show>
          <Show when={hosted() && placementContext()}>{placement =>
            <ClipHostedControls placement={placement().id} clip={placement().clipId} instrument={selected()!.part.id} />
          }</Show>
        </section>
        <section class="ce-outputs" aria-label={t("clipEditor.output")} data-compact={compactOutputs() ? "" : undefined}>
          <header class="ce-output-heading">
            <button ref={outputToggle} type="button" class="ce-output-toggle" aria-label={t("clipEditor.compactOutput")}
              aria-pressed={compactOutputs()} aria-disabled={hasClipDraft()}
              title={t(hasClipDraft() ? "project.finishDraft" : compactOutputs() ? "clipEditor.expandOutput" : "clipEditor.compactOutput")}
              onClick={() => {
                if (hasClipDraft()) return;
                // Keep the disclosure visible when the narrow layout returns to a single column.
                if (compactOutputs()) setColumn("outputs");
                setCompactOutputs(value => !value);
              }}>
              <span>{t(compactOutputs() ? "clipEditor.outputShort" : "clipEditor.output")}</span>
              <span aria-hidden="true" class="ce-output-chevron" />
            </button>
          </header>
          <Show when={(selected()?.ports.length ?? 0) > 1} fallback={
            <Show when={output()}>{out => {
              const menu = outputMenu(out);
              return <button type="button" class="ce-single ce-single-menu" title={portName(out())}
                aria-haspopup="menu" aria-keyshortcuts="Shift+F10 ContextMenu"
                {...menu} onClick={event => { if (!isSecondaryClick(event)) menu.onContextMenu(event); }}>
                <span>{portName(out())}</span><span> · {level(out().mix.gain)}</span>
              </button>;
            }}</Show>
          }>
            <div class="ce-list" onKeyDown={navigate}>
              <For each={selected()?.ports.map(out => portKey(out.selector))}>{(key, index) => {
                const out = () => selected()!.ports[index()];
                const active = () => portKey(output()!.selector) === key;
                return <button type="button" aria-pressed={active()} tabIndex={active() ? 0 : -1}
                  aria-haspopup="menu" aria-keyshortcuts="Shift+F10 ContextMenu" {...outputMenu(out)}
                  {...useTooltip(() => portName(out()))} onClick={event => {
                    if (!isSecondaryClick(event)) selectPart(selected()!.part, out());
                  }}>
                  <span>{portName(out())}</span><span>{level(out().mix.gain)}</span>
                </button>;
              }}</For>
            </div>
          </Show>
          <Show when={routeTarget()} keyed>{target =>
            <ClipRoutes {...target} target={editTarget()!} hostPlacement={placementContext()?.id} uses={uses().length}
              registerOutputActions={registerOutputActions}
              fxScope={fxScope()} setFxScope={setFxScope} fx={fx()} invalidatePorts={portFacts.invalidate} refreshPorts={portFacts.canRefresh() ? portFacts.refresh : undefined} />
          }</Show>
        </section>
        <Show when={!selected()}>
          <div class="ce-performance">
            <button type="button" disabled={picker.blocked()} onClick={e => openInstrumentPicker(e.currentTarget)}>
              + {t("clipEditor.addInstrument")}
            </button>
          </div>
        </Show>
        <Show when={selected()}>{voice => <ClipRoll toolbarHost={rollToolbar} scrollPositions={rollScroll} showSource={showClipSource} target={editTarget()!} part={voice().part} preset={voice().preset} step={score()?.step}
          clock={clock()} origin={origin()} length={length()} placement={item() && { id: item()!.id, start: item()!.start, end: item()!.end }} />}</Show>
      </Show>
    </div>
    </div>
  </div>;
}

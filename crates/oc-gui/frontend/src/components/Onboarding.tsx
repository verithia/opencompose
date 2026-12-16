/** First-run configuration and resumable, read-only lessons. */
import { guidePages, guideSections, onboardingStore, type GuidePage } from "../stores/onboarding";
import { guideInstall } from "../stores/onboardingInstall";
import { OnboardingLessons } from "./OnboardingLessons";
import { aiConfig } from "../ai/config";
import { preferencesUi } from "../stores/preferencesUi";
import { useDialogFocus } from "./dialogFocus";
import { useTopmostEscape } from "./modalEscape";
import { For, Show, createMemo, createSignal } from "solid-js";
import { LOGO_MARK } from "../stores/branding";
import { i18n } from "../stores/i18n";
import {
  entryInstallable,
  entryLicense,
  hostInstall,
  isEntryInstalled,
  pluginStore,
} from "../stores/pluginStore";
import * as api from "../stores/api";
import type { PluginCatalogEntry, SoundPackItem, SoundPackPhase } from "../stores/api";
import { pickRecommendations } from "../stores/onboardingPicks";
import { localScan } from "../stores/localScan";
import { soundPacks } from "../stores/soundPacks";
import { needsPluginPicks, needsSoundPicks, pickStarterSounds } from "../stores/starterSounds";
import { FolderIcon, KeyboardIcon, PlugIcon, WaveIcon } from "./icons";
import { OnboardingScan } from "./OnboardingScan";
import { useFolderEditing } from "./LocalFolders";
import { ConnectionHelp } from "./ConnectionHelp";

export function SetupInstallNotice() {
  const active = guideInstall.active;
  const result = guideInstall.notice;
  return (
    <Show when={active() || result()}>
      <aside class="guide-install-notice">
        <Show when={active()}>{job => <>
          <span role="status">{job().name} · {i18n.t("onboarding.plugins.installing")}</span>
          <button class="onboarding-secondary" type="button" onClick={() => void guideInstall.cancel()}>
            {i18n.t("onboarding.starters.cancel")}
          </button>
          <Show when={guideInstall.cancelError()}>{error =>
            <span role="alert">{i18n.t("onboarding.starters.cancelFailed", { error: error() })}</span>
          }</Show>
        </>}</Show>
        <Show when={result()}>{message => <>
          <span role={message().error ? "alert" : "status"}>{message().name} · {guideInstall.describe(message())}</span>
          <button class="onboarding-secondary" type="button" onClick={guideInstall.dismiss}>
            {i18n.t("guide.dismiss")}
          </button>
        </>}</Show>
      </aside>
    </Show>
  );
}

export function Splash() {
  return (
    <div class="onboarding-splash" role="status" aria-label={i18n.t("onboarding.splash")}>
      <div class="onboarding-splash-lockup">
        <div class="onboarding-splash-symbol">
          <svg class="onboarding-splash-wave" viewBox="0 0 600 120" aria-hidden="true">
            <For each={[-3, -2, -1, 0, 1, 2, 3]}>{i => (
              <path d={`M0 60 C90 60 94 ${90 + i * 9} 154 60 S213 ${20 + i * 14} 231 60
                       M369 60 C413 ${118 - i * 15} 443 ${27 + i * 12} 484 60 S555 60 600 60`} />
            )}</For>
          </svg>
          <span
            class="onboarding-splash-mark"
            role="img"
            aria-label="OpenCompose"
            style={{
              "mask-image": `url(${LOGO_MARK})`,
              "-webkit-mask-image": `url(${LOGO_MARK})`,
            }}
          />
        </div>
        <span class="onboarding-splash-name">OpenCompose</span>
        <span class="onboarding-splash-hint">{i18n.t("onboarding.splashHint")}</span>
      </div>
    </div>
  );
}


const PHASES: readonly SoundPackPhase[] = ["download", "verify", "extract"];

/** Sizes in binary units, with one decimal only where it carries information. */
export function formatBytes(bytes: number | undefined): string {
  if (!bytes || bytes <= 0) return "";
  const KB = 1024;
  const MB = KB * 1024;
  const GB = MB * 1024;
  if (bytes < MB) return `${Math.max(1, Math.round(bytes / KB))} KB`;
  if (bytes < GB) {
    const mb = bytes / MB;
    return `${mb < 10 ? mb.toFixed(1) : Math.round(mb)} MB`;
  }
  return `${(bytes / GB).toFixed(1)} GB`;
}

export function Onboarding(props: { onDone: () => void }) {
  let dialog: HTMLDivElement | undefined;
  let catalogButton: HTMLButtonElement | undefined;
  let titleElement: HTMLHeadingElement | undefined;
  let content: HTMLDivElement | undefined;
  const current = onboardingStore.page;
  const { busy, locked: installLocked, indexBusy, listFailed, attempted, hasEntries: hasCatalogEntries } = guideInstall;
  const [folderBusy, setFolderBusy] = createSignal(false);
  const folder = useFolderEditing({ busy: folderBusy, onBusy: setFolderBusy });

  const [diagnose, setDiagnose] = createSignal(false);
  const [messages, setMessages] = createSignal<Record<string, { text: string; error: boolean }>>({});

  const isTopmost = useTopmostEscape(props.onDone, () => !busy());
  useDialogFocus(() => dialog, isTopmost);

  const platform = () => pluginStore.catalog()?.platform ?? "macos-aarch64";

  const isInstalled = (entry: PluginCatalogEntry): boolean =>
    entry.installed ?? isEntryInstalled(entry, pluginStore.catalog()?.installed ?? []);

  const recommended = createMemo(() =>
    pickRecommendations(
      pluginStore.catalog()?.entries ?? [],
      isInstalled,
      (entry) => entryInstallable(entry, platform()),
    ),
  );

  // Keep a result arriving mid-install from removing the focused card or Cancel.
  const [picksSeen, setPicksSeen] = createSignal(current() === "picks");
  const counts = () => localScan.running() || localScan.summary()?.scanning ? null : localScan.summary();
  const initial = counts();
  const [picksSummary, setPicksSummary] = createSignal(
    initial && (needsPluginPicks(initial) || needsSoundPicks(initial)) ? initial : null,
  );
  const summary = () => picksSeen() ? picksSummary() : counts();
  const showPluginPicks = () => {
    const found = summary();
    return !found || needsPluginPicks(found);
  };
  const showSoundPicks = () => {
    const found = summary();
    return !found || needsSoundPicks(found);
  };
  /**
   * Catalog packs for this machine, plus every pack the user acted on here:
   * an install's own rescan may raise the counts, and its card keeps showing
   * the result instead of vanishing.
   */
  const starters = createMemo<SoundPackItem[]>(() => {
    const all = soundPacks.items();
    const picked = new Set(pickStarterSounds(summary(), all).map((item) => item.id));
    return all.filter((item) => picked.has(item.id) || soundPacks.stateOf(item.id) !== undefined);
  });
  /** Index SoundFonts the sound-pack catalog does not already offer. */
  const extraPacks = createMemo(() => {
    const offered = new Set(soundPacks.items().map((item) => item.id));
    return guideInstall.fonts().filter((item) => !offered.has(item.id));
  });

  /** Once shown, the suggestions page stays, so a rescan never pulls it from under the user. */
  const steps = createMemo(() => guidePages.filter(page =>
    page !== "picks" || picksSeen() || showPluginPicks() || showSoundPicks()));
  const position = () => steps().indexOf(current());
  const isLast = () => position() === steps().length - 1;
  const pageLabel = (page: GuidePage) => {
    switch (page) {
      case "picks": return i18n.t("onboarding.picks.title");
      case "ai": return i18n.t("onboarding.ai.title");
      default: return i18n.t(`guide.${page}.title`);
    }
  };
  const title = () => {
    if (current() === "scan") {
      if (localScan.running()) return i18n.t("onboarding.scan.title");
      if (counts()) return i18n.t("onboarding.scan.titleDone");
    }
    return pageLabel(current());
  };
  const go = (page: GuidePage | undefined, focus = true) => {
    if (!page || busy()) return;
    if (page === "picks" && !picksSeen()) {
      setPicksSummary(counts());
      setPicksSeen(true);
    }
    setDiagnose(false);
    onboardingStore.bookmark(page);
    if (content) content.scrollTop = 0;
    if (focus) titleElement?.focus({ preventScroll: true });
  };

  const remaining = pluginStore.useCooldownMinutes();
  const cooldown = () => attempted() && !hasCatalogEntries() && !listFailed() ? remaining() : 0;
  const showOffline = () => attempted() && !indexBusy() && !hasCatalogEntries() && !listFailed();
  const retryIndex = async () => {
    if (indexBusy() || folderBusy() || cooldown() > 0) return;
    setDiagnose(false);
    await guideInstall.loadCatalog();
  };

  const retryFromProxy = async () => {
    if (!dialog?.isConnected || current() !== "picks") return;
    setDiagnose(false);
    // Applying a route removes its button. Keep focus on the stable retry
    // action unless the user has already moved to another control.
    if (isTopmost() && document.activeElement === document.body) catalogButton?.focus();
    await retryIndex();
  };

  /** Opens a license or publisher page; a failure is reported on that card. */
  const openLink = async (id: string, url: string) => {
    setMessages((previous) => ({ ...previous, [`link:${id}`]: { text: "", error: false } }));
    try {
      await api.openUrl(url);
    } catch (cause) {
      setMessages((previous) => ({
        ...previous,
        [`link:${id}`]: { text: i18n.t("onboarding.starters.failed", { error: String(cause) }), error: true },
      }));
    }
  };

  const bytesOf = (entry: PluginCatalogEntry): number | undefined =>
    hostInstall(entry, platform())?.bytes;

  const messageFor = (id: string) => {
    if (id === "folder" && folder.message()) return { text: folder.message()!, error: true };
    if (busy() === id && guideInstall.cancelError()) {
      return { text: i18n.t("onboarding.starters.cancelFailed", { error: guideInstall.cancelError()! }), error: true };
    }
    const result = guideInstall.result(id);
    if (result && result.key !== "onboarding.plugins.installed") {
      return { text: guideInstall.describe(result), error: !!result.error };
    }
    return messages()[id];
  };

  const next = () => {
    if (busy()) return;
    if (isLast()) props.onDone();
    else go(steps()[position() + 1]);
  };

  const primaryLabel = () => {
    if (isLast()) return i18n.t("guide.finish");
    if (current() === "picks") return i18n.t("onboarding.plugins.defer");
    return i18n.t("onboarding.next");
  };

  /** Content labels for the kinds this build knows; anything else shows no label. */
  const contentLabel = (item: SoundPackItem): string =>
    item.content === "soundfont" || item.content === "sfz" || item.content === "samples"
      ? i18n.t(`onboarding.starters.kind.${item.content}`)
      : "";

  const packSize = (item: SoundPackItem): string => {
    const download = formatBytes(item.bytes);
    return item.unpacked_bytes > item.bytes && download
      ? i18n.t("onboarding.starters.size", { download, unpacked: formatBytes(item.unpacked_bytes) })
      : download;
  };

  return (
    <div ref={dialog} tabIndex={-1} class="onboarding-backdrop" role="dialog" aria-modal="true" aria-labelledby="onboarding-title">
      <div class="onboarding-card">
        <header class="onboarding-head">
          <div class="onboarding-brand">
            <span
              class="onboarding-brand-mark"
              role="img"
              aria-label="OpenCompose"
              style={{
                "mask-image": `url(${LOGO_MARK})`,
                "-webkit-mask-image": `url(${LOGO_MARK})`,
              }}
            />
            <span class="onboarding-brand-name">OpenCompose</span>
          </div>
          <button type="button" class="onboarding-skip" onClick={() => props.onDone()}>
            {i18n.t("onboarding.skip")}
          </button>
        </header>

        <div class="onboarding-step-meta">
          <select aria-label={i18n.t("guide.jump")} disabled={!!busy()}
            onChange={event => go(steps().find(page => page === event.currentTarget.value), false)}>
            <For each={guideSections}>{section =>
              <optgroup label={i18n.t(section.label)}>
                <For each={section.pages.filter(page => steps().includes(page))}>{page =>
                  <option value={page} selected={current() === page}>{steps().indexOf(page) + 1} · {pageLabel(page)}</option>
                }</For>
              </optgroup>
            }</For>
          </select>
          <span class="onboarding-kicker" role="status">{i18n.t("onboarding.step", { current: position() + 1, total: steps().length })}</span>
          <div class="onboarding-dots" aria-hidden="true">
            <For each={steps()}>
              {(_, index) => <span class="onboarding-dot" classList={{ active: index() === position(), done: index() < position() }} />}
            </For>
          </div>
        </div>

        <div class="guide-content" ref={content} tabIndex={0} role="region" aria-labelledby="onboarding-title">
        <h1 ref={titleElement} tabIndex={-1} class="onboarding-title" id="onboarding-title">{title()}</h1>
        <Show when={current() === "scan"}>
          <p class="onboarding-body">{i18n.t("guide.scan.body")}</p>
          <OnboardingScan busy={folderBusy() || !!busy()} onBusy={setFolderBusy} />
        </Show>
        <Show when={current() !== "scan" && current() !== "picks" && current() !== "ai"}>
          <OnboardingLessons page={current()} />
        </Show>

        <Show when={current() === "ai"}>
          <p class="onboarding-body">{i18n.t("guide.ai.body")}</p>
          <div class="onboarding-providers" role="group" aria-label={i18n.t("onboarding.ai.title")}>
            <For each={aiConfig.config.providers}>
              {(provider) => {
                const active = () => aiConfig.getActiveProvider().id === provider.id;
                return (
                  <button
                    type="button"
                    aria-pressed={active()}
                    class="onboarding-provider"
                    classList={{ active: active() }}
                    onClick={() => aiConfig.setActiveProvider(provider.id)}
                  >
                    <span class="onboarding-provider-name">{provider.name}</span>
                    <span class="onboarding-provider-model">{provider.model}</span>
                  </button>
                );
              }}
            </For>
          </div>
          <Show when={aiConfig.config.providers.length === 0}>
            <p class="onboarding-body">{i18n.t("onboarding.ai.empty")}</p>
          </Show>
          <div class="onboarding-ai-actions">
            <button
              type="button"
              class="onboarding-secondary"
              onClick={(event) => preferencesUi.openOn("ai", "connection", event.currentTarget)}
            >
              {i18n.t("onboarding.ai.setup")}
            </button>
            <span class="onboarding-ai-path">{i18n.t("onboarding.ai.status")}</span>
          </div>
          <p class="onboarding-footnote">{i18n.t("onboarding.ai.later")}</p>
        </Show>

        <Show when={current() === "picks"}>
          <p class="onboarding-body">
            {i18n.t(summary() ? "onboarding.picks.bodyFew" : "onboarding.picks.body")}
          </p>
          <p class="onboarding-body">{i18n.t("guide.picks.body")}</p>
          <Show when={guideInstall.reading() || !hasCatalogEntries() || !soundPacks.loaded() || listFailed()}>
            <button ref={catalogButton} type="button" class="onboarding-secondary guide-load"
              aria-describedby={cooldown() > 0 ? "guide-retry-time" : undefined}
              aria-disabled={indexBusy() || folderBusy() || cooldown() > 0} onClick={() => void retryIndex()}>
              {i18n.t(listFailed() || (attempted() && !hasCatalogEntries()) ? "onboarding.picks.tryAgain" : "guide.load")}
            </button>
          </Show>
          <Show when={cooldown() > 0}>
            <p id="guide-retry-time" role="status" class="onboarding-tools-loading">
              {i18n.t("store.plugins.refreshCooldown", { minutes: cooldown() })}
            </p>
          </Show>
          <Show when={!indexBusy() && pluginStore.error()}>{error =>
            <p class="onboarding-tools-error" role="alert">{i18n.t("onboarding.plugins.error", { error: error() })}</p>
          }</Show>
          <Show when={!indexBusy() && guideInstall.fontError()}>{error =>
            <p class="onboarding-tools-error" role="alert">{i18n.t("soundfont.listFailed", { error: error() })}</p>
          }</Show>
          <Show when={!indexBusy() && soundPacks.listError()}>{error =>
            <p class="onboarding-tools-error" role="alert">{i18n.t("guide.packsFailed", { error: error() })}</p>
          }</Show>
          <Show when={indexBusy() && !hasCatalogEntries()}>
            <p class="onboarding-tools-loading" role="status">{i18n.t("onboarding.plugins.loading")}</p>
          </Show>
          <Show when={showOffline()}>
            <section class="onboarding-picks onboarding-picks-offline" aria-labelledby="onboarding-picks-offline">
              <p class="onboarding-tools-loading" id="onboarding-picks-offline">
                {i18n.t("onboarding.picks.offline")}
              </p>
              <Show when={messageFor("folder")?.error}>
                <p class="onboarding-tools-error" role="alert">{messageFor("folder")!.text}</p>
              </Show>
              <Show when={pluginStore.refreshError()}>
                {(error) => (
                  <p class="onboarding-tools-error" role="alert">
                    {i18n.t("store.plugins.refreshFailed", { error: error() })}
                  </p>
                )}
              </Show>
              <Show when={pluginStore.refreshError()}>
                <Show when={diagnose()} fallback={
                  <button type="button" class="onboarding-secondary" onClick={() => setDiagnose(true)}>
                    {i18n.t("network.findProxy")}
                  </button>
                }>
                  <ConnectionHelp onRetry={retryFromProxy} />
                </Show>
              </Show>
              <div class="onboarding-scan-actions">
                <button
                  type="button"
                  class="onboarding-secondary"
                  disabled={folderBusy()}
                  onClick={() => void folder.add("sounds")}
                >
                  <FolderIcon />
                  {i18n.t("onboarding.local.add.sounds")}
                </button>
              </div>
            </section>
          </Show>
          <Show when={hasCatalogEntries()}>
          <Show when={showPluginPicks() || guideInstall.active()?.kind === "plugin"}>
          <section class="onboarding-picks" aria-labelledby="onboarding-picks-title">
            <h2 class="onboarding-section-title" id="onboarding-picks-title">{i18n.t("onboarding.picks.plugins")}</h2>
            <div class="onboarding-tools">
              <Show when={pluginStore.loading()}>
                <p class="onboarding-tools-loading">{i18n.t("onboarding.plugins.loading")}</p>
              </Show>
              <Show when={!pluginStore.loading() && !pluginStore.error() && recommended().length === 0 && guideInstall.fonts().length === 0}>
                <p class="onboarding-tools-loading">
                  {i18n.t("onboarding.plugins.empty")} {i18n.t("onboarding.plugins.emptyHint")}
                </p>
              </Show>
              <For each={recommended()}>
                {({ role, entry }) => {
                  const running = () => busy() === entry.id;
                  const installed = () => isInstalled(entry) || guideInstall.installedPlugin(entry.id);
                  return (
                    <article class="onboarding-tool" classList={{ installed: installed() }}>
                      <span class="onboarding-tool-icon" aria-hidden="true"><PlugIcon /></span>
                      <div class="onboarding-tool-copy">
                        <div class="onboarding-tool-head">
                          <span class="onboarding-tool-role">{i18n.t(`onboarding.picks.${role}`)}</span>
                          <h2>{entry.name}</h2>
                          <span class="onboarding-tool-size">{formatBytes(bytesOf(entry))}</span>
                          <span class="onboarding-tool-license">{entryLicense(entry)}</span>
                        </div>
                        <p>{entry.description || entry.vendor}</p>
                        <Show when={!installed() && entry.install_mode === "installer"}>
                          <p class="onboarding-tool-reason">{i18n.t("onboarding.plugins.installer")}</p>
                        </Show>
                        <Show when={running()}>
                          <div class="onboarding-progress" role="status" aria-label={i18n.t("onboarding.plugins.installing")}>
                            <span class="onboarding-progress-bar indeterminate" />
                          </div>
                          <p class="onboarding-tool-message">{i18n.t("onboarding.plugins.installing")}</p>
                        </Show>
                        <Show when={messageFor(entry.id)}>
                          {(message) => (
                            <p class="onboarding-tool-message" classList={{ error: message().error }} role={message().error ? "alert" : "status"}>
                              {message().text}
                            </p>
                          )}
                        </Show>
                      </div>
                      <div class="onboarding-tool-action">
                        <Show
                          when={!installed()}
                          fallback={<span class="onboarding-badge">{i18n.t("onboarding.plugins.installed")}</span>}
                        >
                          <Show
                            when={running()}
                            fallback={
                              <button
                                type="button"
                                class="onboarding-secondary onboarding-install"
                                disabled={installLocked()}
                                onClick={() => void guideInstall.install(entry)}
                              >
                                {i18n.t("onboarding.plugins.install")}
                              </button>
                            }
                          >
                            <button
                              type="button"
                              class="onboarding-secondary"
                              onClick={() => void guideInstall.cancel()}
                            >
                              {i18n.t("onboarding.starters.cancel")}
                            </button>
                          </Show>
                        </Show>
                      </div>
                    </article>
                  );
                }}
              </For>
            </div>
          </section>
          </Show>

          <Show when={showSoundPicks() || extraPacks().length > 0 || starters().length > 0}>
          <section class="onboarding-picks" aria-labelledby="onboarding-starters-title">
            <div class="onboarding-section-head">
              <h2 class="onboarding-section-title" id="onboarding-starters-title">{i18n.t("onboarding.starters.title")}</h2>
              <button type="button" class="onboarding-secondary onboarding-local-add" disabled={folderBusy()} onClick={() => void folder.add("sounds")}>
                <FolderIcon />
                {i18n.t("onboarding.local.add.sounds")}
              </button>
            </div>
            <Show when={messageFor("folder")?.error}>
              <p class="onboarding-tools-error" role="alert">{messageFor("folder")!.text}</p>
            </Show>
            <Show when={starters().length > 0 || extraPacks().length > 0}>
            <div class="onboarding-tools">
              <For each={starters()}>
                {(item) => {
                  const state = () => soundPacks.stateOf(item.id);
                  const installing = () => state()?.status === "installing";
                  const installed = () => item.installed || state()?.status === "installed";
                  const progress = () => {
                    const current = state();
                    return current?.status === "installing" ? current.progress : null;
                  };
                  const percent = () => {
                    const current = progress();
                    if (!current || current.total <= 0) return null;
                    return Math.min(100, Math.round((current.done / current.total) * 100));
                  };
                  const phase = () => {
                    const current = progress()?.phase;
                    return current && PHASES.includes(current) ? current : "download";
                  };
                  const phaseLabel = () => i18n.t(`onboarding.starters.phase.${phase()}`);
                  const linkMessage = () => messageFor(`link:${item.id}`);
                  return (
                    <article class="onboarding-tool onboarding-starter" classList={{ installed: installed() }} data-starter={item.id}>
                      <span class="onboarding-tool-icon" aria-hidden="true">
                        {item.content === "samples" ? <WaveIcon /> : <KeyboardIcon />}
                      </span>
                      <div class="onboarding-tool-copy">
                        <div class="onboarding-tool-head">
                          <Show when={contentLabel(item)}>
                            {(label) => <span class="onboarding-tool-role">{label()}</span>}
                          </Show>
                          <h2>{item.name}</h2>
                          <span class="onboarding-tool-size">{packSize(item)}</span>
                          <Show
                            when={item.license.url}
                            fallback={<span class="onboarding-tool-license">{item.license.name}</span>}
                          >
                            {(url) => (
                              <button
                                type="button"
                                class="onboarding-link onboarding-tool-license"
                                title={i18n.t("onboarding.starters.licenseLink", { name: item.license.name })}
                                aria-label={i18n.t("onboarding.starters.licenseLink", { name: item.license.name })}
                                onClick={() => void openLink(item.id, url())}
                              >
                                {item.license.name}
                              </button>
                            )}
                          </Show>
                        </div>
                        <p>
                          <Show when={item.description}>{item.description} · </Show>
                          <Show when={item.homepage} fallback={item.publisher}>
                            {(homepage) => (
                              <button
                                type="button"
                                class="onboarding-link"
                                title={i18n.t("onboarding.starters.publisherLink", { publisher: item.publisher })}
                                aria-label={i18n.t("onboarding.starters.publisherLink", { publisher: item.publisher })}
                                onClick={() => void openLink(item.id, homepage())}
                              >
                                {item.publisher}
                              </button>
                            )}
                          </Show>
                        </p>
                        <Show when={item.license.text}>
                          {(text) => <p class="onboarding-tool-attribution">{text()}</p>}
                        </Show>
                        <Show when={installing()}>
                          <div
                            class="onboarding-progress"
                            role="progressbar"
                            aria-label={i18n.t("onboarding.starters.progress", { name: item.name, phase: phaseLabel() })}
                            aria-valuemin={0}
                            aria-valuemax={100}
                            aria-valuenow={percent() ?? undefined}
                          >
                            <span
                              class="onboarding-progress-bar"
                              classList={{ indeterminate: percent() === null }}
                              style={{ width: percent() === null ? undefined : `${percent()}%` }}
                            />
                          </div>
                          <p class="onboarding-tool-message onboarding-starter-phase" role="status">
                            <span>{phaseLabel()}</span>
                            <Show when={percent() !== null}>
                              <span class="onboarding-starter-percent">{percent()}%</span>
                            </Show>
                          </p>
                        </Show>
                        <Show when={(() => { const current = state(); return current?.status === "installing" ? current.cancelError : null; })()}>
                          {(error) => (
                            <p class="onboarding-tool-message error" role="alert">
                              {i18n.t("onboarding.starters.cancelFailed", { error: error() })}
                            </p>
                          )}
                        </Show>
                        <Show when={state()?.status === "installed"}>
                          <p class="onboarding-tool-message" role="status">{i18n.t("onboarding.starters.done")}</p>
                        </Show>
                        <Show when={state()?.status === "cancelled"}>
                          <p class="onboarding-tool-message" role="status">{i18n.t("onboarding.starters.cancelled")}</p>
                        </Show>
                        <Show when={(() => { const current = state(); return current?.status === "failed" ? current.error : null; })()}>
                          {(error) => (
                            <p class="onboarding-tool-message error" role="alert">
                              {i18n.t("onboarding.starters.installFailed", { error: error() })}
                            </p>
                          )}
                        </Show>
                        <Show when={linkMessage()?.error}>
                          <p class="onboarding-tool-message error" role="alert">{linkMessage()!.text}</p>
                        </Show>
                      </div>
                      <div class="onboarding-tool-action">
                        <Show
                          when={!installed()}
                          fallback={<span class="onboarding-badge">{i18n.t("onboarding.plugins.installed")}</span>}
                        >
                          <Show
                            when={installing()}
                            fallback={
                              <button
                                type="button"
                                class="onboarding-secondary onboarding-install"
                                disabled={installLocked()}
                                onClick={() => void guideInstall.installStarter(item)}
                              >
                                {i18n.t("onboarding.plugins.install")}
                              </button>
                            }
                          >
                            <button
                              type="button"
                              class="onboarding-secondary"
                              onClick={() => void guideInstall.cancel()}
                            >
                              {i18n.t("onboarding.starters.cancel")}
                            </button>
                          </Show>
                        </Show>
                      </div>
                    </article>
                  );
                }}
              </For>
              <For each={extraPacks()}>
                {(item) => {
                  const running = () => busy() === item.id;
                  const progress = guideInstall.fontProgress;
                  const phase = (): "download" | "verify" => {
                    const current = progress();
                    return current && current.total > 0 && current.received >= current.total ? "verify" : "download";
                  };
                  const percent = () => {
                    const current = progress();
                    if (!current || current.total <= 0) return null;
                    return Math.min(100, Math.round((current.received / current.total) * 100));
                  };
                  const phaseLabel = () => i18n.t(`onboarding.starters.phase.${phase()}`);
                  return (
                    <article class="onboarding-tool" classList={{ installed: item.installed }}>
                      <span class="onboarding-tool-icon" aria-hidden="true"><WaveIcon /></span>
                      <div class="onboarding-tool-copy">
                        <div class="onboarding-tool-head">
                          <span class="onboarding-tool-role">{i18n.t("onboarding.picks.pack")}</span>
                          <h2>{item.name}</h2>
                          <span class="onboarding-tool-size">{formatBytes(item.bytes)}</span>
                          <span class="onboarding-tool-license">{item.license.name}</span>
                        </div>
                        <p>{item.description}</p>
                        <Show when={running()}>
                          <div
                            class="onboarding-progress"
                            role="progressbar"
                            aria-label={i18n.t("onboarding.starters.progress", { name: item.name, phase: phaseLabel() })}
                            aria-valuemin={0}
                            aria-valuemax={100}
                            aria-valuenow={percent() ?? undefined}
                          >
                            <span
                              class="onboarding-progress-bar"
                              classList={{ indeterminate: percent() === null }}
                              style={{ width: percent() === null ? undefined : `${percent()}%` }}
                            />
                          </div>
                          <p class="onboarding-tool-message onboarding-starter-phase" role="status">
                            <span>{phaseLabel()}</span>
                            <Show when={percent() !== null}>
                              <span class="onboarding-starter-percent">{percent()}%</span>
                            </Show>
                          </p>
                        </Show>
                        <Show when={messageFor(item.id)}>
                          {(message) => (
                            <p class="onboarding-tool-message" classList={{ error: message().error }} role={message().error ? "alert" : "status"}>
                              {message().text}
                            </p>
                          )}
                        </Show>
                      </div>
                      <div class="onboarding-tool-action">
                        <Show when={!item.installed} fallback={
                          <span class="onboarding-badge">{i18n.t("onboarding.plugins.installed")}</span>
                        }>
                          <Show
                            when={running()}
                            fallback={
                              <button
                                type="button"
                                class="onboarding-secondary onboarding-install"
                                disabled={installLocked()}
                                onClick={() => void guideInstall.installFont(item)}
                              >
                                {i18n.t("onboarding.plugins.install")}
                              </button>
                            }
                          >
                            <button
                              type="button"
                              class="onboarding-secondary"
                              onClick={() => void guideInstall.cancel()}
                            >
                              {i18n.t("onboarding.starters.cancel")}
                            </button>
                          </Show>
                        </Show>
                      </div>
                    </article>
                  );
                }}
              </For>
            </div>
            </Show>
          </section>
          </Show>
          </Show>
        </Show>

        </div>
        <footer class="onboarding-actions">
          <button
            type="button"
            class="onboarding-ghost"
            disabled={position() === 0 || busy() !== null}
            onClick={() => go(steps()[position() - 1])}
          >
            {i18n.t("onboarding.back")}
          </button>
          <span class="guide-resume">{i18n.t("preferences.title")} › {i18n.t("preferences.page.help")} › {i18n.t("preferences.help.gettingStarted")}</span>
          <div class="onboarding-actions-right">
            <button
              type="button"
              class="onboarding-primary"
              disabled={busy() !== null}
              onClick={next}
            >
              {primaryLabel()}
            </button>
          </div>
        </footer>
      </div>
    </div>
  );
}

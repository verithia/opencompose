/**
 * The status-bar notice for plugin folders macOS keeps closed.
 *
 * A plugin folder in Documents, Desktop, Downloads or on another drive is
 * read only after the user allows it. Until then its plugins are missing from
 * the browser, and this chip says why; it opens the Folders page, where each
 * folder shows its state and the button to the privacy settings.
 */
import { Show, onMount } from "solid-js";
import { folderAccess } from "../stores/folderAccess";
import { i18n, type I18nKey } from "../stores/i18n";
import type { GuardedArea } from "../stores/pluginApi";
import { preferencesUi } from "../stores/preferencesUi";

const NOTICE: Record<GuardedArea, I18nKey> = {
  documents: "folders.access.notice.documents",
  desktop: "folders.access.notice.desktop",
  downloads: "folders.access.notice.downloads",
  volume: "folders.access.notice.volume",
};

export function PluginAccessChip() {
  onMount(() => folderAccess.start());
  const text = () => {
    const area = folderAccess.area();
    return i18n.t(area ? NOTICE[area] : "folders.access.notice.several");
  };
  return (
    <Show when={folderAccess.blocked().length > 0}>
      <button
        type="button"
        class="status-chip plugin-access-notice"
        data-plugin-access={folderAccess.area() ?? "several"}
        title={i18n.t("folders.access.hint")}
        onClick={(event) => preferencesUi.openOn("folders", undefined, event.currentTarget)}
      >
        {text()}
      </button>
    </Show>
  );
}

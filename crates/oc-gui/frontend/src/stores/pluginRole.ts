import type { PluginInfo } from "./pluginApi";

/** Shell discovery supplies no role. Offer explicit destinations without
 * starting native code when a picker opens. */
export function pluginMatchesRole(plugin: Pick<PluginInfo, "category">, role: string): boolean {
  return plugin.category === role ||
    (plugin.category === "ShellChild" && (role === "Instrument" || role === "Effect"));
}

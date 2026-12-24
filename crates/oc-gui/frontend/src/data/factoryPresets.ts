import bank from "./openSynthFactory.json";

export type PresetCategory = "bass" | "lead" | "pad" | "pluck" | "keys" | "brass" | "fx";
type PatchParams = [string, string | null][];

interface FactoryPatch {
  id: string;
  name: string;
  category?: PresetCategory;
  description?: string;
  params: PatchParams;
}

export interface FactoryPreset extends FactoryPatch {
  category: PresetCategory;
  description: string;
}

export const FACTORY_PRESETS = bank.patches as FactoryPatch[];
export const FACTORY_INIT = bank.init as PatchParams;
export const FACTORY_RESET = bank.reset as PatchParams;
export const EXTRA_PRESETS = FACTORY_PRESETS.filter(
  (preset): preset is FactoryPreset => preset.category !== undefined && preset.description !== undefined,
);

export function factoryParams(name: string): PatchParams {
  const patch = FACTORY_PRESETS.find((preset) => preset.name === name);
  const merged = new Map([...FACTORY_INIT, ...FACTORY_RESET, ...(patch?.params ?? [])]);
  return [...merged];
}

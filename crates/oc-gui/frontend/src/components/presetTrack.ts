import { store, type DocumentIdentity } from "../stores/project";
import type { InstrumentPath, PresetDef, Track } from "../types/project";
import { isDrumKitPreset } from "../utils/drumkit";
import { uniqueName } from "../utils/naming";
import { resolvePresetForDisplay } from "../utils/presetInheritance";

export const PRESET_DOCUMENT_TYPE = "application/x-preset-document";

/** A shared SoundFont program is only a kit when every assignment uses the drum channel. */
function usedOnlyForDrums(name: string): boolean {
  let used = false;
  const matches = (part: Pick<Track, "preset" | "instrument">) => {
    if (part.preset !== name) return true;
    used = true;
    // Match the drum families in oc_dsl::instruments::is_drum_instrument.
    return ["drums", "drumkit", "kit"].includes(part.instrument.category.trim().toLowerCase());
  };
  return store.project.tracks.every(track => matches(track) && track.inline_patterns.every(matches))
    && store.project.patterns.every(matches) && used;
}

/** Interpret the effective source, retaining the authored preset name for its assignments. */
export function presetInstrument(preset: PresetDef): InstrumentPath {
  if (isDrumKitPreset(preset)) return { category: "drums", name: "drumkit" };
  if (preset.source === "soundfont") {
    if (usedOnlyForDrums(preset.name)) return { category: "drums", name: "acoustic_kit" };
    if (preset.program === 0) return { category: "piano", name: "acoustic_grand" };
  }
  if (preset.source === "clap") {
    // The instrument path is an unquoted identifier. The preset reference retains the full name.
    return { category: "synth", name: `clap_${preset.name.replace(/[^A-Za-z0-9_]+/g, "_")}` };
  }
  return { category: "keys", name: "piano" };
}

// Two gestures can arrive before the first track appears in the document snapshot.
const pendingTrackNames = new WeakMap<DocumentIdentity, Set<string>>();

export function addPresetTrack(name: string): void {
  // A drag may outlive its preset. Never submit an unbound track as a fallback.
  if (store.documentLoadPending || !name.trim()) return;
  const presets = store.project.presets;
  const preset = presets.find(candidate => candidate.name === name);
  if (!preset) return;
  const effective = resolvePresetForDisplay(preset, presets);
  if (!effective) return;
  const instrument = presetInstrument(effective);
  const document = store.documentIdentity();
  const pending = pendingTrackNames.get(document) ?? new Set<string>();
  pendingTrackNames.set(document, pending);
  const taken = store.project.tracks.map(track => track.name);
  const trackName = uniqueName(name.replace(/\s+\d+$/, ""), [...taken, ...pending]);
  pending.add(trackName);
  void store.addTrack(trackName, instrument.category, instrument.name, name)
    .finally(() => pending.delete(trackName));
}

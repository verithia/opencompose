import { createSignal } from "solid-js";
import { i18n, type I18nKey } from "./i18n";

export interface ThemePreviewColors {
  bg: string;
  surface: string;
  accent: string;
  rail: string;
}

export interface ThemeVariant {
  id: string;
  label: string;
  /** `data-theme` key consumed by the CSS token blocks. */
  css: string;
  colors: ThemePreviewColors;
}

export interface ThemeFamily {
  id: string;
  label: string;
  variants: readonly ThemeVariant[];
}

export const THEME_CATALOG: readonly ThemeFamily[] = [
  {
    id: "default",
    label: "Default",
    variants: [
      { id: "light", label: "Light", css: "ivory", colors: { bg: "#F6F5F0", surface: "#E9E8E2", accent: "#A14821", rail: "#32675D" } },
      { id: "dark", label: "Dark", css: "graphite", colors: { bg: "#1C1D1C", surface: "#2C2D2A", accent: "#EFAC7A", rail: "#8CC9B5" } },
    ],
  },
  {
    id: "catppuccin",
    label: "Catppuccin",
    variants: [
      { id: "latte", label: "Latte", css: "catppuccin-latte", colors: { bg: "#eff1f5", surface: "#e1e5ed", accent: "#7437be", rail: "#235db6" } },
      { id: "frappe", label: "Frappé", css: "catppuccin-frappe", colors: { bg: "#303446", surface: "#363b50", accent: "#ca9ee6", rail: "#9cbef3" } },
      { id: "macchiato", label: "Macchiato", css: "catppuccin-macchiato", colors: { bg: "#24273a", surface: "#32364a", accent: "#c6a0f6", rail: "#8aadf4" } },
      { id: "mocha", label: "Mocha", css: "catppuccin-mocha", colors: { bg: "#1e1e2e", surface: "#2c2c40", accent: "#cba6f7", rail: "#89b4fa" } },
    ],
  },
  {
    id: "classic",
    label: "Classic",
    variants: [
      { id: "midnight", label: "Midnight", css: "midnight", colors: { bg: "#1e151f", surface: "#322329", accent: "#e4ac52", rail: "#91b2d1" } },
      { id: "signal", label: "Signal", css: "signal", colors: { bg: "#050505", surface: "#141414", accent: "#ffd15c", rail: "#8fc7ff" } },
      { id: "linen", label: "Linen", css: "linen", colors: { bg: "#f5f3eb", surface: "#e8e4d9", accent: "#506938", rail: "#43667a" } },
      { id: "draft", label: "Draft", css: "draft", colors: { bg: "#f2f7f9", surface: "#e1ebf0", accent: "#006681", rail: "#365e9e" } },
      { id: "quartz", label: "Quartz", css: "quartz", colors: { bg: "#f6f8fb", surface: "#e7ebf1", accent: "#3456b7", rail: "#09697e" } },
      { id: "prism", label: "Prism", css: "prism", colors: { bg: "#f9fbff", surface: "#e5eaf4", accent: "#7138ce", rail: "#006881" } },
      { id: "carbon", label: "Carbon", css: "carbon", colors: { bg: "#131717", surface: "#272c2c", accent: "#85d697", rail: "#94b7db" } },
      { id: "ember", label: "Ember", css: "ember", colors: { bg: "#21130e", surface: "#3a241b", accent: "#f7a359", rail: "#82cabf" } },
      { id: "vector", label: "Vector", css: "vector", colors: { bg: "#091815", surface: "#18332d", accent: "#7ce58b", rail: "#70d9e9" } },
    ],
  },
];

const THEME_STORAGE_KEY = "opencompose.theme";

/** Flat ids kept for projects that persisted a pre-catalog theme. */
const LEGACY_THEME_IDS: Record<string, string> = {
  graphite: "default/dark",
  ivory: "default/light",
  "high-contrast": "classic/signal",
};

interface ResolvedTheme {
  family: ThemeFamily;
  variant: ThemeVariant;
}

function findTheme(id: string): ResolvedTheme | undefined {
  const [familyId, variantId] = id.split("/");
  const family = THEME_CATALOG.find((entry) => entry.id === familyId);
  const variant = family?.variants.find((entry) => entry.id === variantId);
  return family && variant ? { family, variant } : undefined;
}

/** Accepts `family/variant` ids and legacy flat ids; returns `null` when unknown. */
function resolveThemeId(value: string | null | undefined): string | null {
  if (!value) return null;
  if (findTheme(value)) return value;

  const legacy = LEGACY_THEME_IDS[value];
  if (legacy && findTheme(legacy)) return legacy;

  for (const family of THEME_CATALOG) {
    const variant = family.variants.find((entry) => entry.id === value);
    if (variant) return `${family.id}/${variant.id}`;
  }
  return null;
}

function systemThemeId(): string {
  try {
    if (typeof window !== "undefined" && typeof window.matchMedia === "function" && window.matchMedia("(prefers-color-scheme: dark)").matches) {
      return "default/dark";
    }
  } catch (_) {}
  return "default/light";
}

function readStoredTheme(): string | null {
  try {
    return typeof window === "undefined" ? null : resolveThemeId(window.localStorage.getItem(THEME_STORAGE_KEY));
  } catch { return null; }
}

const storedTheme = readStoredTheme();
const [themeId, setThemeId] = createSignal<string>(storedTheme ?? systemThemeId());
const [followsSystem, setFollowsSystem] = createSignal(storedTheme === null);

const currentTheme = (): ResolvedTheme => findTheme(themeId()) ?? findTheme("default/light")!;

function currentFamily(): ThemeFamily {
  return currentTheme().family;
}

function currentVariant(): ThemeVariant {
  return currentTheme().variant;
}

function applyTheme(id: string) {
  if (typeof document === "undefined") return;
  const theme = findTheme(id);
  if (theme) document.documentElement.dataset.theme = theme.variant.css;
}

function persistTheme(id: string) {
  try {
    window.localStorage.setItem(THEME_STORAGE_KEY, id);
  } catch (_) {}
}

function setTheme(familyOrId: string, variantId?: string) {
  const resolved = resolveThemeId(variantId ? `${familyOrId}/${variantId}` : familyOrId);
  if (!resolved) return;
  // Apply the DOM attribute before the signal: effects that read theme tokens
  // (canvas colours, for example) must see the new theme's computed values.
  setFollowsSystem(false);
  applyTheme(resolved);
  setThemeId(resolved);
  persistTheme(resolved);
}

function useSystemTheme() {
  setFollowsSystem(true);
  const id = systemThemeId();
  applyTheme(id);
  setThemeId(id);
  persistTheme("system");
}

let observingSystemTheme = false;
function initTheme() {
  applyTheme(themeId());
  if (observingSystemTheme) return;
  try {
    const media = window.matchMedia("(prefers-color-scheme: dark)");
    const update = () => {
      if (!followsSystem()) return;
      const id = systemThemeId();
      applyTheme(id);
      setThemeId(id);
    };
    if (media.addEventListener) media.addEventListener("change", update);
    else media.addListener(update);
    observingSystemTheme = true;
  } catch { /* A WebView without matchMedia keeps the light fallback. */ }
}

const familyLabelKeys: Readonly<Record<string, I18nKey>> = {
  default: "theme.family.default", classic: "theme.family.classic",
};
const variantLabelKeys: Readonly<Record<string, I18nKey>> = {
  light: "startup.light", dark: "startup.dark",
  midnight: "theme.variant.midnight", signal: "theme.variant.signal", linen: "theme.variant.linen",
  draft: "theme.variant.draft", quartz: "theme.variant.quartz", prism: "theme.variant.prism",
  carbon: "theme.variant.carbon", ember: "theme.variant.ember", vector: "theme.variant.vector",
  latte: "theme.variant.latte", frappe: "theme.variant.frappe",
  macchiato: "theme.variant.macchiato", mocha: "theme.variant.mocha",
};

export function themeFamilyLabel(family: ThemeFamily): string {
  return Object.hasOwn(familyLabelKeys, family.id) ? i18n.t(familyLabelKeys[family.id]) : family.label;
}

export function themeVariantLabel(variant: ThemeVariant): string {
  return Object.hasOwn(variantLabelKeys, variant.id) ? i18n.t(variantLabelKeys[variant.id]) : variant.label;
}

export const themeStore = {
  id: themeId,
  family: currentFamily,
  variant: currentVariant,
  cssTheme: () => currentVariant().css,
  catalog: THEME_CATALOG,
  setTheme,
  followsSystem,
  useSystemTheme,
  initTheme,
};

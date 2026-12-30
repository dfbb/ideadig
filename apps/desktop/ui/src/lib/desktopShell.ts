// Desktop shell helpers enforcing desktop-native, desktop-keyboard, and window-chrome rules.
import { defaultZhTranslator, type TranslateFn } from "../i18n/core";

type HostPlatform = "macos" | "windows" | "linux";
export type ThemePreference =
  | "light"
  | "dark"
  | "system"
  | "catppuccin_mocha"
  | "catppuccin_latte"
  | "tokyo_night"
  | "tokyo_night_day"
  | "dracula"
  | "gruvbox_dark"
  | "nord"
  | "rose_pine"
  | "solarized_dark"
  | "solarized_light";

interface ThemeOptionMeta {
  value: ThemePreference;
  label: string;
  group: "default" | "ropad";
  mode: "light" | "dark" | "system";
  swatches: readonly [string, string, string, string];
}

interface WidgetThemePalette {
  isDark: boolean;
  cardBg: string;
  cardBorder: string;
  dividerColor: string;
  titleColor: string;
  readTitleColor: string;
  metaColor: string;
  readDotColor: string;
  rowHoverBg: string;
  gripStroke: string;
  gripHoverStroke: string;
}

const THEME_OPTIONS: ReadonlyArray<ThemeOptionMeta> = [
  {
    value: "light",
    label: defaultZhTranslator("desktop.theme.light"),
    group: "default",
    mode: "light",
    swatches: ["#F7F6F2", "#FFFFFF", "#17191C", "#B45309"],
  },
  {
    value: "dark",
    label: defaultZhTranslator("desktop.theme.dark"),
    group: "default",
    mode: "dark",
    swatches: ["#141517", "#1B1D20", "#EDEBE6", "#F59E42"],
  },
  {
    value: "system",
    label: defaultZhTranslator("desktop.theme.system"),
    group: "default",
    mode: "system",
    swatches: ["#F7F6F2", "#141517", "#525864", "#D97706"],
  },
  {
    value: "catppuccin_mocha",
    label: defaultZhTranslator("desktop.theme.catppuccin_mocha"),
    group: "ropad",
    mode: "dark",
    swatches: ["#1E1E2E", "#252638", "#CDD6F4", "#89B4FA"],
  },
  {
    value: "catppuccin_latte",
    label: defaultZhTranslator("desktop.theme.catppuccin_latte"),
    group: "ropad",
    mode: "light",
    swatches: ["#EFF1F5", "#FAFBFD", "#4C4F69", "#1E66F5"],
  },
  {
    value: "tokyo_night",
    label: defaultZhTranslator("desktop.theme.tokyo_night"),
    group: "ropad",
    mode: "dark",
    swatches: ["#1A1B26", "#222434", "#C0CAF5", "#7AA2F7"],
  },
  {
    value: "tokyo_night_day",
    label: defaultZhTranslator("desktop.theme.tokyo_night_day"),
    group: "ropad",
    mode: "light",
    swatches: ["#E1E2E7", "#F0F1F5", "#29468E", "#1E66D0"],
  },
  {
    value: "dracula",
    label: defaultZhTranslator("desktop.theme.dracula"),
    group: "ropad",
    mode: "dark",
    swatches: ["#282A36", "#303341", "#F8F8F2", "#BD93F9"],
  },
  {
    value: "gruvbox_dark",
    label: defaultZhTranslator("desktop.theme.gruvbox_dark"),
    group: "ropad",
    mode: "dark",
    swatches: ["#282828", "#32302F", "#EBDBB2", "#83A598"],
  },
  {
    value: "nord",
    label: defaultZhTranslator("desktop.theme.nord"),
    group: "ropad",
    mode: "dark",
    swatches: ["#2E3440", "#383F4E", "#ECEFF4", "#88C0D0"],
  },
  {
    value: "rose_pine",
    label: defaultZhTranslator("desktop.theme.rose_pine"),
    group: "ropad",
    mode: "dark",
    swatches: ["#191724", "#211E30", "#E0DEF4", "#9CCFD8"],
  },
  {
    value: "solarized_dark",
    label: defaultZhTranslator("desktop.theme.solarized_dark"),
    group: "ropad",
    mode: "dark",
    swatches: ["#002B36", "#073642", "#D6E0E0", "#4DA3E8"],
  },
  {
    value: "solarized_light",
    label: defaultZhTranslator("desktop.theme.solarized_light"),
    group: "ropad",
    mode: "light",
    swatches: ["#FDF6E3", "#FFFBF0", "#44585F", "#1E72B5"],
  },
];

function getThemeLabel(
  preference: ThemePreference,
  t: TranslateFn = defaultZhTranslator
): string {
  switch (preference) {
    case "light":
      return t("desktop.theme.light");
    case "dark":
      return t("desktop.theme.dark");
    case "system":
      return t("desktop.theme.system");
    case "catppuccin_mocha":
      return t("desktop.theme.catppuccin_mocha");
    case "catppuccin_latte":
      return t("desktop.theme.catppuccin_latte");
    case "tokyo_night":
      return t("desktop.theme.tokyo_night");
    case "tokyo_night_day":
      return t("desktop.theme.tokyo_night_day");
    case "dracula":
      return t("desktop.theme.dracula");
    case "gruvbox_dark":
      return t("desktop.theme.gruvbox_dark");
    case "nord":
      return t("desktop.theme.nord");
    case "rose_pine":
      return t("desktop.theme.rose_pine");
    case "solarized_dark":
      return t("desktop.theme.solarized_dark");
    case "solarized_light":
      return t("desktop.theme.solarized_light");
  }
}

export function getLocalizedThemeOptions(
  t: TranslateFn = defaultZhTranslator
): ReadonlyArray<ThemeOptionMeta> {
  return THEME_OPTIONS.map((opt) => ({
    ...opt,
    label: getThemeLabel(opt.value, t),
  }));
}

const THEME_BY_VALUE = new Map<string, ThemeOptionMeta>(
  THEME_OPTIONS.map((opt) => [opt.value, opt])
);

export function normalizeThemePreference(
  raw: string | null | undefined,
  fallback: ThemePreference = "light"
): ThemePreference {
  if (!raw) return fallback;
  const key = raw
    .trim()
    .toLowerCase()
    .replace(/[\s-]+/g, "_");
  if (key === "tokyonight") return "tokyo_night";
  if (key === "tokyonight_day") return "tokyo_night_day";
  return THEME_BY_VALUE.get(key)?.value ?? fallback;
}

export function isThemeDark(preference: ThemePreference, systemDark?: boolean): boolean {
  const meta = THEME_BY_VALUE.get(preference);
  if (!meta || meta.mode === "system") {
    if (typeof systemDark === "boolean") return systemDark;
    return (
      typeof window !== "undefined" &&
      Boolean(window.matchMedia && window.matchMedia("(prefers-color-scheme: dark)").matches)
    );
  }
  return meta.mode === "dark";
}

export function toggleThemePreference(
  current: ThemePreference,
  currentlyDark: boolean
): ThemePreference {
  switch (current) {
    case "catppuccin_mocha":
      return "catppuccin_latte";
    case "catppuccin_latte":
      return "catppuccin_mocha";
    case "tokyo_night":
      return "tokyo_night_day";
    case "tokyo_night_day":
      return "tokyo_night";
    case "solarized_dark":
      return "solarized_light";
    case "solarized_light":
      return "solarized_dark";
    default:
      return currentlyDark ? "light" : "dark";
  }
}

function hexToRgbTuple(hex: string): [number, number, number] {
  const clean = hex.replace("#", "");
  return [
    Number.parseInt(clean.slice(0, 2), 16),
    Number.parseInt(clean.slice(2, 4), 16),
    Number.parseInt(clean.slice(4, 6), 16),
  ];
}

const ROPAD_WIDGET_TOKENS: Record<
  Exclude<ThemePreference, "light" | "dark" | "system">,
  { surfaceHex: string; title: string; readTitle: string; meta: string }
> = {
  catppuccin_mocha: {
    surfaceHex: "#1E1E2E",
    title: "#CDD6F4",
    readTitle: "#9399B2",
    meta: "#A6ADC8",
  },
  catppuccin_latte: {
    surfaceHex: "#EFF1F5",
    title: "#4C4F69",
    readTitle: "#7C7F93",
    meta: "#6C6F85",
  },
  tokyo_night: {
    surfaceHex: "#1A1B26",
    title: "#C0CAF5",
    readTitle: "#828BB8",
    meta: "#9AA5CE",
  },
  tokyo_night_day: {
    surfaceHex: "#E1E2E7",
    title: "#29468E",
    readTitle: "#6172B0",
    meta: "#53607E",
  },
  dracula: {
    surfaceHex: "#282A36",
    title: "#F8F8F2",
    readTitle: "#9EA4C7",
    meta: "#A6ACCD",
  },
  gruvbox_dark: {
    surfaceHex: "#282828",
    title: "#EBDBB2",
    readTitle: "#A89984",
    meta: "#BDAE93",
  },
  nord: {
    surfaceHex: "#2E3440",
    title: "#ECEFF4",
    readTitle: "#9AA5B8",
    meta: "#AAB4C6",
  },
  rose_pine: {
    surfaceHex: "#191724",
    title: "#E0DEF4",
    readTitle: "#908CAA",
    meta: "#9E9AB8",
  },
  solarized_dark: {
    surfaceHex: "#002B36",
    title: "#D6E0E0",
    readTitle: "#7F9496",
    meta: "#93A1A1",
  },
  solarized_light: {
    surfaceHex: "#FDF6E3",
    title: "#44585F",
    readTitle: "#7A8B90",
    meta: "#657B83",
  },
};

export function resolveWidgetThemePalette(
  preference: ThemePreference,
  systemDark: boolean
): WidgetThemePalette {
  const normalized = normalizeThemePreference(preference, "system");
  const isDark = isThemeDark(normalized, systemDark);
  if (normalized === "light" || normalized === "dark" || normalized === "system") {
    return {
      isDark,
      cardBg: isDark ? "rgba(26, 28, 32, 0.94)" : "rgba(255, 255, 255, 0.94)",
      cardBorder: isDark ? "rgba(255, 255, 255, 0.11)" : "rgba(23, 25, 28, 0.08)",
      dividerColor: isDark ? "rgba(255, 255, 255, 0.08)" : "rgba(23, 25, 28, 0.07)",
      titleColor: isDark ? "#EDEBE6" : "#17191C",
      readTitleColor: isDark ? "#9CA3AF" : "#5F6673",
      metaColor: isDark ? "#969CA9" : "#7A808C",
      readDotColor: isDark ? "rgba(150, 156, 169, 0.45)" : "rgba(122, 128, 140, 0.35)",
      rowHoverBg: isDark ? "rgba(255, 255, 255, 0.06)" : "rgba(23, 25, 28, 0.04)",
      gripStroke: isDark ? "rgba(150, 156, 169, 0.28)" : "rgba(122, 128, 140, 0.26)",
      gripHoverStroke: isDark ? "rgba(237, 235, 230, 0.52)" : "rgba(23, 25, 28, 0.42)",
    };
  }
  const tok = ROPAD_WIDGET_TOKENS[normalized];
  const [sr, sg, sb] = hexToRgbTuple(tok.surfaceHex);
  const [tr, tg, tb] = hexToRgbTuple(tok.title);
  const [mr, mg, mb] = hexToRgbTuple(tok.meta);
  return {
    isDark,
    cardBg: `rgba(${sr}, ${sg}, ${sb}, 0.94)`,
    cardBorder: isDark
      ? `rgba(${tr}, ${tg}, ${tb}, 0.13)`
      : `rgba(${tr}, ${tg}, ${tb}, 0.14)`,
    dividerColor: isDark
      ? `rgba(${tr}, ${tg}, ${tb}, 0.09)`
      : `rgba(${tr}, ${tg}, ${tb}, 0.10)`,
    titleColor: tok.title,
    readTitleColor: tok.readTitle,
    metaColor: tok.meta,
    readDotColor: `rgba(${mr}, ${mg}, ${mb}, 0.42)`,
    rowHoverBg: isDark
      ? `rgba(${tr}, ${tg}, ${tb}, 0.07)`
      : `rgba(${tr}, ${tg}, ${tb}, 0.055)`,
    gripStroke: `rgba(${mr}, ${mg}, ${mb}, 0.32)`,
    gripHoverStroke: `rgba(${tr}, ${tg}, ${tb}, 0.52)`,
  };
}

export const FONT_FAMILY_PRESETS: ReadonlyArray<{ label: string; value: string }> = [
  { label: defaultZhTranslator("desktop.font.system"), value: "" },
  { label: defaultZhTranslator("desktop.font.pingfang_sc"), value: "PingFang SC" },
  { label: defaultZhTranslator("desktop.font.noto_sans_sc"), value: "Noto Sans SC" },
  { label: defaultZhTranslator("desktop.font.songti_sc"), value: "Songti SC" },
  { label: defaultZhTranslator("desktop.font.kaiti_sc"), value: "Kaiti SC" },
  { label: defaultZhTranslator("desktop.font.lxgw_wenkai"), value: "LXGW WenKai" },
  { label: defaultZhTranslator("desktop.font.microsoft_yahei"), value: "Microsoft YaHei" },
];

export function isPresetFontFamily(value: string): boolean {
  return FONT_FAMILY_PRESETS.some((p) => p.value === value);
}

export function getLocalizedFontFamilyPresets(
  t: TranslateFn = defaultZhTranslator
): ReadonlyArray<{ label: string; value: string }> {
  return [
    { label: t("desktop.font.system"), value: "" },
    { label: t("desktop.font.pingfang_sc"), value: "PingFang SC" },
    { label: t("desktop.font.noto_sans_sc"), value: "Noto Sans SC" },
    { label: t("desktop.font.songti_sc"), value: "Songti SC" },
    { label: t("desktop.font.kaiti_sc"), value: "Kaiti SC" },
    { label: t("desktop.font.lxgw_wenkai"), value: "LXGW WenKai" },
    { label: t("desktop.font.microsoft_yahei"), value: "Microsoft YaHei" },
  ];
}

export function resolveCssFontStack(fontFamily: string): string {
  const sanitized = fontFamily
    .replace(/[\u0000-\u001F\u007F"'\\;]/g, "")
    .trim();
  if (!sanitized) return "var(--font-sans)";
  return `"${sanitized}", var(--font-sans)`;
}

export function applyUiTypography(fontFamily: string, fontSize: number): void {
  if (typeof document === "undefined") return;
  const root = document.documentElement;
  if (root.dataset.windowKind === "widget") return;
  const clamped = Number.isFinite(fontSize)
    ? Math.min(18, Math.max(11, fontSize))
    : 13;
  if (fontFamily.trim()) {
    root.style.setProperty("--ui-font-family", resolveCssFontStack(fontFamily));
  } else {
    root.style.removeProperty("--ui-font-family");
  }
  root.style.setProperty("--ui-font-scale", String(clamped / 13));
}

export function computeWidgetMinSize(fontSize: number): {
  minWidth: number;
  minHeight: number;
  topInset: number;
  footerHeight: number;
  rowSlotHeight: number;
} {
  const f = Number.isFinite(fontSize) ? Math.min(24, Math.max(11, fontSize)) : 14;
  const minWidth = Math.ceil(20 * f + 46);
  const cardBorderV = 2;
  const topInset = 8;
  const footerHeight = Math.max(28, Math.round(2 * f));
  const rowSlotHeight = Math.ceil(3.21 * f + 14);
  const minHeight = cardBorderV + topInset + 2 * rowSlotHeight + footerHeight;
  return { minWidth, minHeight, topInset, footerHeight, rowSlotHeight };
}

export function computeWidgetItemsPerPage(height: number, fontSize: number): number {
  const { topInset, footerHeight, rowSlotHeight } = computeWidgetMinSize(fontSize);
  const available = Number.isFinite(height) ? height - 2 - topInset - footerHeight : 0;
  return Math.max(2, Math.floor(available / rowSlotHeight));
}

export function formatLocalDate(d: Date): string {
  const yyyy = d.getFullYear();
  const mm = String(d.getMonth() + 1).padStart(2, "0");
  const dd = String(d.getDate()).padStart(2, "0");
  return `${yyyy}-${mm}-${dd}`;
}

export function getTodayLocalDate(): string {
  return formatLocalDate(new Date());
}

export function shiftLocalDate(ymd: string, deltaDays: number): string {
  const parts = ymd.split("-").map(Number);
  if (parts.length !== 3 || parts.some((n) => Number.isNaN(n))) {
    return getTodayLocalDate();
  }
  const dt = new Date(parts[0], parts[1] - 1, parts[2]);
  dt.setDate(dt.getDate() + deltaDays);
  return formatLocalDate(dt);
}

function extractTimestampLocalYmd(raw: string | null | undefined): string | null {
  const trimmed = raw?.trim();
  if (!trimmed) return null;

  const dateOnly = /^(\d{4})(?:[-/年])(\d{1,2})(?:[-/月])(\d{1,2})日?$/.exec(trimmed);
  if (dateOnly) {
    return `${dateOnly[1]}-${dateOnly[2].padStart(2, "0")}-${dateOnly[3].padStart(2, "0")}`;
  }

  if (/^\d{10,13}$/.test(trimmed)) {
    const num = Number(trimmed);
    const ms = trimmed.length <= 10 ? num * 1000 : num;
    const dt = new Date(ms);
    return Number.isNaN(dt.getTime()) ? null : formatLocalDate(dt);
  }

  let normalized = trimmed
    .replace(/^(\d{4}-\d{2}-\d{2})\s+(\d{2}:\d{2})/, "$1T$2")
    .replace(/(\.\d{3})\d+/, "$1");
  if (/^\d{4}-\d{2}-\d{2}T/.test(normalized)) {
    normalized = normalized
      .replace(/\s+(?:UTC|GMT)$/i, "Z")
      .replace(/\s*([+-]\d{2}):?(\d{2})$/, "$1:$2");
  }
  const dt = new Date(normalized);
  return Number.isNaN(dt.getTime()) ? null : formatLocalDate(dt);
}

export function isWidgetRssPublishedOnDate(
  publishedAt: string | null | undefined,
  fetchedAt: string | null | undefined,
  targetLocalYmd: string
): boolean {
  if (publishedAt && publishedAt.trim().length > 0) {
    return extractTimestampLocalYmd(publishedAt) === targetLocalYmd;
  }
  return extractTimestampLocalYmd(fetchedAt) === targetLocalYmd;
}

export function isWidgetActiveSearchOnDate(
  feedDate: string | null | undefined,
  fetchedAt: string | null | undefined,
  todayYmd: string
): boolean {
  const trimmedDate = feedDate?.trim();
  if (trimmedDate) {
    return trimmedDate === todayYmd;
  }
  return extractTimestampLocalYmd(fetchedAt) === todayYmd;
}

export function formatWidgetItemSourceTitle(
  platform: string,
  rssSourceTitle: string | null | undefined,
  author: string | null | undefined,
  t: TranslateFn = defaultZhTranslator
): string {
  const normalized = platform.trim().toLowerCase();
  const cleanAuthor = author?.replace(/<\/?[^>]+>/g, "").trim() || "";
  if (normalized === "rss") {
    return rssSourceTitle?.trim() || cleanAuthor || t("desktop.source.rss");
  }
  let platformLabel: string;
  switch (normalized) {
    case "twitter":
      platformLabel = "Twitter / X";
      break;
    case "reddit":
      platformLabel = "Reddit";
      break;
    case "hackernews":
    case "hn":
      platformLabel = "Hacker News";
      break;
    case "youtube":
      platformLabel = "YouTube";
      break;
    case "arxiv":
      platformLabel = "arXiv";
      break;
    case "zhihu":
      platformLabel = t("desktop.source.zhihu");
      break;
    default:
      platformLabel = platform.trim();
      break;
  }
  if (!platformLabel) {
    return cleanAuthor || t("desktop.source.activeSearch");
  }
  return cleanAuthor ? `${platformLabel} · ${cleanAuthor}` : platformLabel;
}

export interface WidgetPageAdvanceResolution {
  delta: 1 | -1;
  anchorId: string | null;
  prevVisibleIds: ReadonlySet<string>;
}

export function resolveNextWidgetPageAfterFlush(
  nextItems: ReadonlyArray<{ id: string }>,
  pages: ReadonlyArray<ReadonlyArray<{ index: number }>>,
  resolution: WidgetPageAdvanceResolution
): number {
  const pageCount = pages.length;
  if (pageCount <= 1) return 0;

  if (resolution.anchorId === null) {
    return resolution.delta < 0 ? pageCount - 1 : 0;
  }

  const itemIdx = nextItems.findIndex((it) => it.id === resolution.anchorId);
  if (itemIdx < 0) return 0;

  const anchorPage = pages.findIndex((p) => p.some((slot) => slot.index === itemIdx));
  if (anchorPage < 0) return 0;

  if (resolution.delta < 0) {
    return anchorPage;
  }

  const slots = pages[anchorPage];
  let seenCount = 0;
  for (const slot of slots) {
    const id = nextItems[slot.index]?.id;
    if (id && resolution.prevVisibleIds.has(id)) {
      seenCount += 1;
    }
  }
  const unseenCount = slots.length - seenCount;
  if (seenCount > 0 && unseenCount < seenCount) {
    return (anchorPage + 1) % pageCount;
  }
  return anchorPage;
}

export function isTauriRuntime(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

function detectHostPlatform(): HostPlatform {
  if (typeof navigator === "undefined") return "macos";
  const plat = (navigator.platform || "").toLowerCase();
  if (plat.includes("mac")) return "macos";
  if (plat.includes("win")) return "windows";
  return "linux";
}

let cachedPlatform: HostPlatform = detectHostPlatform();

// DK-01: Strictly one platform modifier (Command on macOS, Ctrl on Windows/Linux).
export function isPlatformMod(e: KeyboardEvent): boolean {
  if (cachedPlatform === "macos") {
    return e.metaKey && !e.ctrlKey;
  }
  return e.ctrlKey && !e.metaKey;
}

// DK-02: Platform-appropriate shortcut labels
export function formatShortcut(combo: string): string {
  if (cachedPlatform === "macos") {
    return combo
      .replace("Mod", "⌘")
      .replace("Shift", "⇧")
      .replace("Alt", "⌥")
      .replace(/\+/g, "");
  }
  return combo.replace("Mod", "Ctrl");
}

// DK-06: Skip plain-key shortcuts when typing inside inputs/textareas/contenteditable
export function isEditableTarget(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return false;
  if (target.isContentEditable) return true;
  return target.closest("input, textarea, select, [contenteditable='true']") !== null;
}

export function applyTheme(preference: ThemePreference): void {
  const root = document.documentElement;
  const normalized = normalizeThemePreference(preference);
  try {
    localStorage.setItem("ideadig-theme", normalized);
  } catch {
    // ignore storage errors
  }
  const prefersDark =
    typeof window !== "undefined" &&
    window.matchMedia &&
    window.matchMedia("(prefers-color-scheme: dark)").matches;
  const useDark = isThemeDark(normalized, prefersDark);
  const isWidget = root.dataset.windowKind === "widget";
  root.dataset.theme = normalized;
  root.classList.toggle("dark", useDark);
  root.style.backgroundColor = isWidget ? "transparent" : "";

  if (isTauriRuntime() && !isWidget) {
    import("@tauri-apps/api/window")
      .then(({ getCurrentWindow }) =>
        getCurrentWindow().setTheme(normalized === "system" ? null : useDark ? "dark" : "light")
      )
      .catch(() => {
        // Ignore if window theme capability is unavailable
      });
  }
}

// Initializes desktop-native & window-chrome listeners once at boot.
export function initDesktopShell(): () => void {
  cachedPlatform = detectHostPlatform();
  const root = document.documentElement;
  root.dataset.platform = cachedPlatform;
  root.dataset.windowFocused = "true";
  root.dataset.fullscreen = "false";

  const cleanups: Array<() => void> = [];
  let disposed = false;
  const register = (fn: () => void) => {
    if (disposed) fn();
    else cleanups.push(fn);
  };
  const scheme = window.matchMedia("(prefers-color-scheme: dark)");
  const syncAppearance = () => {
    if (root.dataset.theme === "system") root.classList.toggle("dark", scheme.matches);
  };
  scheme.addEventListener("change", syncAppearance);
  register(() => scheme.removeEventListener("change", syncAppearance));

  // DN-18: Window focus state (Tauri window API with DOM fallback)
  const onFocus = () => {
    root.dataset.windowFocused = "true";
  };
  const onBlur = () => {
    root.dataset.windowFocused = "false";
  };
  window.addEventListener("focus", onFocus);
  window.addEventListener("blur", onBlur);
  cleanups.push(() => {
    window.removeEventListener("focus", onFocus);
    window.removeEventListener("blur", onBlur);
  });

  // Track Tauri native window focus & fullscreen state when inside Tauri
  if (isTauriRuntime()) {
    import("@tauri-apps/api/window")
      .then(async ({ getCurrentWindow }) => {
        const win = getCurrentWindow();
        try {
          const focused = await win.isFocused();
          root.dataset.windowFocused = focused ? "true" : "false";
          const fs = await win.isFullscreen();
          root.dataset.fullscreen = fs ? "true" : "false";
        } catch {
          // Ignore if capability not granted in preview
        }
        const unlistenFocus = await win.onFocusChanged(({ payload }) => {
          root.dataset.windowFocused = payload ? "true" : "false";
        });
        register(unlistenFocus);
        const unlistenResize = await win.onResized(async () => {
          try {
            const fs = await win.isFullscreen();
            root.dataset.fullscreen = fs ? "true" : "false";
          } catch {
            // ignore
          }
        });
        register(unlistenResize);
      })
      .catch(() => {
        // Not inside Tauri window context
      });
  }

  // DN-06: Block browser context menu on app chrome inside Tauri, keep native copy/paste in inputs/selection
  const onContextMenu = (e: MouseEvent) => {
    if (!isTauriRuntime()) return;
    if (isEditableTarget(e.target)) return;
    if (window.getSelection()?.toString()) return;
    e.preventDefault();
  };
  document.addEventListener("contextmenu", onContextMenu);
  cleanups.push(() => document.removeEventListener("contextmenu", onContextMenu));

  // DN-08: Guard accidental browser reload/print/zoom keys inside Tauri
  const onKeyDown = (e: KeyboardEvent) => {
    if (e.isComposing || e.keyCode === 229) return;
    if (e.target instanceof HTMLElement && !e.altKey && !e.ctrlKey && !e.metaKey && !e.shiftKey &&
        e.target.matches('[role="tab"]') && ["ArrowLeft", "ArrowRight", "Home", "End"].includes(e.key)) {
      const tabs = Array.from(e.target.closest('[role="tablist"]')?.querySelectorAll<HTMLButtonElement>('[role="tab"]:enabled') ?? []);
      if (!tabs.length) return;
      const index = tabs.indexOf(e.target as HTMLButtonElement);
      const next = e.key === "Home" ? 0 : e.key === "End" ? tabs.length - 1
        : (index + (e.key === "ArrowRight" ? 1 : -1) + tabs.length) % tabs.length;
      e.preventDefault();
      tabs[next].focus();
      tabs[next].click();
      return;
    }
    if (!isTauriRuntime()) return;
    if (e.key === "F5") {
      e.preventDefault();
      return;
    }
    if (isPlatformMod(e) && !e.defaultPrevented) {
      const k = e.key.toLowerCase();
      if (k === "r" || k === "p" || k === "u" || k === "+" || k === "-" || k === "=") {
        e.preventDefault();
      }
    }
  };
  window.addEventListener("keydown", onKeyDown, { capture: false });
  cleanups.push(() => window.removeEventListener("keydown", onKeyDown));

  // DN-23: Document-level file drop guard so dropping a file never navigates the window
  const onDragOrDrop = (e: DragEvent) => {
    if (e.dataTransfer?.types.includes("Files") && !e.defaultPrevented) {
      e.preventDefault();
    }
  };
  document.addEventListener("dragover", onDragOrDrop);
  document.addEventListener("drop", onDragOrDrop);
  cleanups.push(() => {
    document.removeEventListener("dragover", onDragOrDrop);
    document.removeEventListener("drop", onDragOrDrop);
  });

  return () => {
    disposed = true;
    for (const fn of cleanups) {
      try {
        fn();
      } catch {
        // ignore cleanup errors
      }
    }
  };
}

import zhCnShell from "../locales/zh-CN/shell.json";
import zhCnChrome from "../locales/zh-CN/chrome.json";
import zhCnReader from "../locales/zh-CN/reader.json";
import zhCnViewsMain from "../locales/zh-CN/views-main.json";
import zhCnViewsAi from "../locales/zh-CN/views-ai.json";
import zhCnSettingsCore from "../locales/zh-CN/settings-core.json";
import zhCnSettingsSub from "../locales/zh-CN/settings-sub.json";

import zhTwShell from "../locales/zh-TW/shell.json";
import zhTwChrome from "../locales/zh-TW/chrome.json";
import zhTwReader from "../locales/zh-TW/reader.json";
import zhTwViewsMain from "../locales/zh-TW/views-main.json";
import zhTwViewsAi from "../locales/zh-TW/views-ai.json";
import zhTwSettingsCore from "../locales/zh-TW/settings-core.json";
import zhTwSettingsSub from "../locales/zh-TW/settings-sub.json";

import jaShell from "../locales/ja/shell.json";
import jaChrome from "../locales/ja/chrome.json";
import jaReader from "../locales/ja/reader.json";
import jaViewsMain from "../locales/ja/views-main.json";
import jaViewsAi from "../locales/ja/views-ai.json";
import jaSettingsCore from "../locales/ja/settings-core.json";
import jaSettingsSub from "../locales/ja/settings-sub.json";

import koShell from "../locales/ko/shell.json";
import koChrome from "../locales/ko/chrome.json";
import koReader from "../locales/ko/reader.json";
import koViewsMain from "../locales/ko/views-main.json";
import koViewsAi from "../locales/ko/views-ai.json";
import koSettingsCore from "../locales/ko/settings-core.json";
import koSettingsSub from "../locales/ko/settings-sub.json";

import enShell from "../locales/en/shell.json";
import enChrome from "../locales/en/chrome.json";
import enReader from "../locales/en/reader.json";
import enViewsMain from "../locales/en/views-main.json";
import enViewsAi from "../locales/en/views-ai.json";
import enSettingsCore from "../locales/en/settings-core.json";
import enSettingsSub from "../locales/en/settings-sub.json";

export const LOCALE_STORAGE_KEY = "ideadig-locale";

export const LOCALE_REGISTRY = [
  { code: "zh-CN", autonym: "简体中文" },
  { code: "zh-TW", autonym: "繁體中文" },
  { code: "ja", autonym: "日本語" },
  { code: "ko", autonym: "한국어" },
  { code: "en", autonym: "English" },
] as const;

export type SupportedLocale = (typeof LOCALE_REGISTRY)[number]["code"];
export type LocalePreference = "auto" | SupportedLocale;

const zhCatalog = {
  ...zhCnShell,
  ...zhCnChrome,
  ...zhCnReader,
  ...zhCnViewsMain,
  ...zhCnViewsAi,
  ...zhCnSettingsCore,
  ...zhCnSettingsSub,
};

export type TranslationKey = keyof typeof zhCatalog;
export type TranslateParams = Record<string, string | number>;
export type TranslateFn = (key: TranslationKey, params?: TranslateParams) => string;

type PartialCatalog = Partial<Record<TranslationKey, string>>;

const catalogs: Record<SupportedLocale, PartialCatalog> = {
  "zh-CN": zhCatalog,
  "zh-TW": {
    ...zhTwShell,
    ...zhTwChrome,
    ...zhTwReader,
    ...zhTwViewsMain,
    ...zhTwViewsAi,
    ...zhTwSettingsCore,
    ...zhTwSettingsSub,
  } as PartialCatalog,
  ja: {
    ...jaShell,
    ...jaChrome,
    ...jaReader,
    ...jaViewsMain,
    ...jaViewsAi,
    ...jaSettingsCore,
    ...jaSettingsSub,
  } as PartialCatalog,
  ko: {
    ...koShell,
    ...koChrome,
    ...koReader,
    ...koViewsMain,
    ...koViewsAi,
    ...koSettingsCore,
    ...koSettingsSub,
  } as PartialCatalog,
  en: {
    ...enShell,
    ...enChrome,
    ...enReader,
    ...enViewsMain,
    ...enViewsAi,
    ...enSettingsCore,
    ...enSettingsSub,
  } as PartialCatalog,
};

const SUPPORTED_SET = new Set<string>(LOCALE_REGISTRY.map((entry) => entry.code));
const pluralRulesCache = new Map<SupportedLocale, Intl.PluralRules>();
const numberFormatCache = new Map<string, Intl.NumberFormat>();
const dateTimeFormatCache = new Map<string, Intl.DateTimeFormat>();

function getPluralRules(locale: SupportedLocale): Intl.PluralRules {
  let cached = pluralRulesCache.get(locale);
  if (!cached) {
    cached = new Intl.PluralRules(locale);
    pluralRulesCache.set(locale, cached);
  }
  return cached;
}

export function normalizeLocalePreference(raw: string | null | undefined): LocalePreference {
  if (!raw) return "auto";
  const trimmed = raw.trim();
  if (trimmed === "auto") return "auto";
  if (SUPPORTED_SET.has(trimmed)) return trimmed as SupportedLocale;
  return "auto";
}

function normalizeTag(raw: string): string {
  return raw
    .trim()
    .split("@")[0]
    .split(".")[0]
    .replace(/_/g, "-")
    .toLowerCase();
}

export function resolveSystemLocale(tags: ReadonlyArray<string>): SupportedLocale {
  for (const raw of tags) {
    const tag = normalizeTag(raw);
    if (!tag || tag === "c" || tag === "posix") continue;
    if (tag === "zh" || tag.startsWith("zh-")) {
      if (
        tag.includes("-hant") ||
        tag.includes("-tw") ||
        tag.includes("-hk") ||
        tag.includes("-mo")
      ) {
        return "zh-TW";
      }
      return "zh-CN";
    }
    if (tag === "ja" || tag.startsWith("ja-")) return "ja";
    if (tag === "ko" || tag.startsWith("ko-")) return "ko";
    if (tag === "en" || tag.startsWith("en-")) return "en";
  }
  return "en";
}

export function detectBrowserLocale(): SupportedLocale {
  if (typeof navigator === "undefined") return "en";
  const tags: string[] = [];
  if (Array.isArray(navigator.languages)) {
    tags.push(...navigator.languages);
  }
  if (navigator.language) {
    tags.push(navigator.language);
  }
  return resolveSystemLocale(tags);
}

export function resolveEffectiveLocale(preference: LocalePreference): SupportedLocale {
  return preference === "auto" ? detectBrowserLocale() : preference;
}

export function formatNumber(
  locale: SupportedLocale,
  value: number,
  options?: Intl.NumberFormatOptions
): string {
  const key = options ? `${locale}:${JSON.stringify(options)}` : locale;
  let fmt = numberFormatCache.get(key);
  if (!fmt) {
    fmt = new Intl.NumberFormat(locale, options);
    numberFormatCache.set(key, fmt);
  }
  return fmt.format(value);
}

export function formatDateTime(
  locale: SupportedLocale,
  value: Date | number | string,
  options?: Intl.DateTimeFormatOptions
): string {
  const date = value instanceof Date ? value : new Date(value);
  if (Number.isNaN(date.getTime())) return String(value);
  const key = options ? `${locale}:${JSON.stringify(options)}` : locale;
  let fmt = dateTimeFormatCache.get(key);
  if (!fmt) {
    fmt = new Intl.DateTimeFormat(locale, options);
    dateTimeFormatCache.set(key, fmt);
  }
  return fmt.format(date);
}

function findMatchingBrace(text: string, openIdx: number): number {
  let depth = 0;
  for (let i = openIdx; i < text.length; i += 1) {
    const ch = text[i];
    if (ch === "{") depth += 1;
    else if (ch === "}") {
      depth -= 1;
      if (depth === 0) return i;
    }
  }
  return -1;
}

function parsePluralCases(body: string): Map<string, string> {
  const cases = new Map<string, string>();
  let i = 0;
  while (i < body.length) {
    while (i < body.length && /\s/.test(body[i])) i += 1;
    if (i >= body.length) break;
    const keyStart = i;
    while (i < body.length && !/[\s{]/.test(body[i])) i += 1;
    const selector = body.slice(keyStart, i);
    while (i < body.length && /\s/.test(body[i])) i += 1;
    if (body[i] !== "{") break;
    const closeIdx = findMatchingBrace(body, i);
    if (closeIdx < 0) break;
    cases.set(selector, body.slice(i + 1, closeIdx));
    i = closeIdx + 1;
  }
  return cases;
}

export function formatMessage(
  locale: SupportedLocale,
  template: string,
  params?: TranslateParams
): string {
  if (!params || !template.includes("{")) return template;
  let out = "";
  let i = 0;
  while (i < template.length) {
    const ch = template[i];
    if (ch !== "{") {
      out += ch;
      i += 1;
      continue;
    }
    const closeIdx = findMatchingBrace(template, i);
    if (closeIdx < 0) {
      out += template.slice(i);
      break;
    }
    const expr = template.slice(i + 1, closeIdx);
    const pluralMatch = /^\s*([a-zA-Z0-9_]+)\s*,\s*plural\s*,([\s\S]*)$/.exec(expr);
    if (pluralMatch) {
      const varName = pluralMatch[1];
      const rawVal = params[varName];
      const count = Number(rawVal);
      const cases = parsePluralCases(pluralMatch[2]);
      const category = Number.isFinite(count) ? getPluralRules(locale).select(count) : "other";
      const chosen = cases.get(category) ?? cases.get("other");
      if (chosen !== undefined) {
        const formattedCount = Number.isFinite(count)
          ? formatNumber(locale, count)
          : String(rawVal ?? "");
        const withHash = chosen.replace(/#/g, formattedCount);
        out += formatMessage(locale, withHash, params);
      } else {
        out += template.slice(i, closeIdx + 1);
      }
      i = closeIdx + 1;
      continue;
    }
    const key = expr.trim();
    if (Object.prototype.hasOwnProperty.call(params, key)) {
      out += String(params[key]);
    } else {
      out += template.slice(i, closeIdx + 1);
    }
    i = closeIdx + 1;
  }
  return out;
}

export function createTranslator(locale: SupportedLocale): TranslateFn {
  const active = catalogs[locale];
  const en = catalogs.en;
  const zh = catalogs["zh-CN"];
  return (key, params) => {
    const raw =
      (active[key] && active[key]!.length > 0 ? active[key] : undefined) ??
      (en[key] && en[key]!.length > 0 ? en[key] : undefined) ??
      (zh[key] && zh[key]!.length > 0 ? zh[key] : undefined) ??
      key;
    return formatMessage(locale, raw, params);
  };
}

export const defaultZhTranslator: TranslateFn = createTranslator("zh-CN");

const KNOWN_BACKEND_ERRORS: ReadonlyArray<[string, TranslationKey]> = [
  [
    "尚未生成关注点，请先选择本地个人文档目录、上传写作内容或抓取社媒收藏，待关注点生成后再开始抓取",
    "errors.noInterests",
  ],
  [
    "正在生成关注点，请等待关注点生成就绪后再开始抓取",
    "errors.noInterestsRunning",
  ],
  [
    "存储目录正在切换中，请等待切换完成后再开始采集",
    "errors.storageMigrationRunning",
  ],
];

export function localizeBackendMessage(message: string, t: TranslateFn): string {
  const trimmed = message.trim();
  for (const [needle, key] of KNOWN_BACKEND_ERRORS) {
    if (trimmed === needle) return t(key);
  }
  return message;
}

export function formatBackendError(err: unknown, t: TranslateFn): string {
  return localizeBackendMessage(err instanceof Error ? err.message : String(err), t);
}

const STAGE_LABEL_KEYS: Record<string, TranslationKey> = {
  rss: "shell.stage.rss",
  active_search: "shell.translationTier.active_search",
  bookmarks: "shell.stage.bookmarks",
  dedupe: "shell.stage.dedupe",
  dedupe_cluster: "shell.pipeline.stage.dedupe_cluster",
  prefilter: "shell.stage.prefilter",
  vector_prefilter: "shell.pipeline.stage.vector_prefilter",
  understand: "shell.pipeline.stage.understand_score",
  understand_score: "shell.pipeline.stage.understand_score",
  coarse_rank: "shell.pipeline.stage.coarse_rank",
  rerank: "shell.pipeline.stage.llm_rerank",
  llm_rerank: "shell.pipeline.stage.llm_rerank",
  select_pool: "shell.stage.select_pool",
  select_quota_mmr: "shell.pipeline.stage.select_quota_mmr",
  enrich: "shell.pipeline.stage.deep_analysis",
  deep_analysis: "shell.pipeline.stage.deep_analysis",
  bookmark_ingest: "shell.pipeline.stage.bookmark_ingest",
  bookmark_positive_sample: "shell.pipeline.stage.bookmark_positive_sample",
  persona_evolve: "shell.stage.persona_evolve",
  hydrate: "shell.stage.hydrate",
  translate: "shell.stage.translate",
  summarize: "shell.stage.summarize",
  rank: "shell.stage.rank",
  wiki: "shell.stage.wiki",
  completed: "shell.stage.completed",
  cancelled: "shell.stage.cancelled",
  同步完成: "shell.stage.syncCompleted",
  corpus_scan: "shell.stage.corpus_scan",
  bookmark_cluster: "shell.stage.bookmark_cluster",
  doc_map: "shell.stage.doc_map",
  profile_reduce: "shell.stage.profile_reduce",
  wiki_seed: "shell.stage.wiki_seed",
  finalize: "shell.stage.finalize",
};

export function hasStageLabel(stage: string): boolean {
  return Object.prototype.hasOwnProperty.call(STAGE_LABEL_KEYS, stage.trim());
}

export function resolveStageLabel(stage: string, t: TranslateFn = defaultZhTranslator): string {
  const key = STAGE_LABEL_KEYS[stage.trim()];
  return key ? t(key) : stage;
}

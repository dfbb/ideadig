import assert from "node:assert/strict";
import { registerHooks } from "node:module";
import path from "node:path";
import { test } from "node:test";
import { fileURLToPath, pathToFileURL } from "node:url";
import * as tsJsonHook from "../../lib/__tests__/ts-json-hook.mjs";

registerHooks(tsJsonHook);

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const i18n = await import(pathToFileURL(path.resolve(__dirname, "..", "index.ts")).href);

test("LOCALE_REGISTRY exposes the 5 supported locales with exact autonyms", () => {
  assert.deepEqual(
    i18n.LOCALE_REGISTRY.map((entry) => [entry.code, entry.autonym]),
    [
      ["zh-CN", "简体中文"],
      ["zh-TW", "繁體中文"],
      ["ja", "日本語"],
      ["ko", "한국어"],
      ["en", "English"],
    ]
  );
});

test("resolveSystemLocale maps variants deterministically and falls back to en", () => {
  const cases = [
    [["zh-TW"], "zh-TW"],
    [["zh-HK"], "zh-TW"],
    [["zh-MO"], "zh-TW"],
    [["zh-Hant"], "zh-TW"],
    [["zh-Hant-TW"], "zh-TW"],
    [["zh_TW.UTF-8@posix"], "zh-TW"],
    [["zh"], "zh-CN"],
    [["zh-CN"], "zh-CN"],
    [["zh-SG"], "zh-CN"],
    [["zh-Hans"], "zh-CN"],
    [["zh-Hans-CN"], "zh-CN"],
    [["zh_CN.UTF-8"], "zh-CN"],
    [["ja"], "ja"],
    [["ja-JP"], "ja"],
    [["ja_JP.UTF-8"], "ja"],
    [["ko"], "ko"],
    [["ko-KR"], "ko"],
    [["ko_KR.UTF-8"], "ko"],
    [["en"], "en"],
    [["en-US"], "en"],
    [["en-GB"], "en"],
    [["fr-FR", "ja-JP"], "ja"],
    [["fr-FR", "de-DE"], "en"],
    [["C", "POSIX"], "en"],
    [[], "en"],
  ];

  for (const [tags, expected] of cases) {
    assert.equal(
      i18n.resolveSystemLocale(tags),
      expected,
      `expected ${JSON.stringify(tags)} -> ${expected}`
    );
  }
});

test("normalizeLocalePreference accepts auto and 5 locales and falls back to auto", () => {
  assert.equal(i18n.normalizeLocalePreference("auto"), "auto");
  assert.equal(i18n.normalizeLocalePreference("zh-CN"), "zh-CN");
  assert.equal(i18n.normalizeLocalePreference("zh-TW"), "zh-TW");
  assert.equal(i18n.normalizeLocalePreference("ja"), "ja");
  assert.equal(i18n.normalizeLocalePreference("ko"), "ko");
  assert.equal(i18n.normalizeLocalePreference("en"), "en");
  assert.equal(i18n.normalizeLocalePreference("fr-FR"), "auto");
  assert.equal(i18n.normalizeLocalePreference(null), "auto");
});

test("createTranslator interpolates named params and formats ICU-lite plurals with Intl.PluralRules", () => {
  const enFmt = i18n.formatMessage(
    "en",
    "{count, plural, one {# article from {src}} other {# articles from {src}}}",
    { count: 1, src: "RSS" }
  );
  assert.equal(enFmt, "1 article from RSS");

  const enPlural = i18n.formatMessage(
    "en",
    "{count, plural, one {# article from {src}} other {# articles from {src}}}",
    { count: 42, src: "RSS" }
  );
  assert.equal(enPlural, "42 articles from RSS");

  const enZero = i18n.formatMessage(
    "en",
    "{count, plural, one {# item} other {# items}}",
    { count: 0 }
  );
  assert.equal(enZero, "0 items");

  const zhT = i18n.createTranslator("zh-CN");
  assert.equal(zhT("app.loadAppearanceFailed", { error: "boom" }), "读取外观失败：boom");
  assert.equal(zhT("common.itemCount", { count: 3 }), "3 条");
});

test("createTranslator resolves localized ja entries and falls back unknown keys cleanly", () => {
  const jaT = i18n.createTranslator("ja");
  assert.equal(jaT("shell.menu.edit"), "編集");
  // Unknown key at runtime returns the key itself.
  assert.equal(jaT("nonexistent.sample.key"), "nonexistent.sample.key");
});

test("resolveStageLabel maps raw backend pipeline stage tokens across locales", () => {
  const zhT = i18n.createTranslator("zh-CN");
  assert.equal(i18n.resolveStageLabel("prefilter", zhT), "向量初筛");
  assert.equal(i18n.resolveStageLabel("understand", zhT), "理解与评分");
  assert.equal(i18n.resolveStageLabel("deep_analysis", zhT), "深度分析");
  assert.equal(i18n.resolveStageLabel("同步完成", zhT), "同步完成");
  assert.equal(i18n.resolveStageLabel("unknown_stage_xyz", zhT), "unknown_stage_xyz");
});

test("localizeBackendMessage translates canonical core errors and passes unknown text through", () => {
  const zhT = i18n.defaultZhTranslator;
  const rawNoInterests =
    "尚未生成关注点，请先选择本地个人文档目录、上传写作内容或抓取社媒收藏，待关注点生成后再开始抓取";
  assert.equal(i18n.localizeBackendMessage(rawNoInterests, zhT), zhT("errors.noInterests"));
  assert.equal(
    i18n.localizeBackendMessage("Custom provider error 502", zhT),
    "Custom provider error 502"
  );
  assert.equal(i18n.formatBackendError(new Error(rawNoInterests), zhT), zhT("errors.noInterests"));
  assert.equal(i18n.formatBackendError("Custom provider error 502", zhT), "Custom provider error 502");
});

test("formatNumber and formatDateTime format using the requested locale", () => {
  assert.equal(i18n.formatNumber("en", 1234567), "1,234,567");
  const dt = new Date(2026, 0, 5, 9, 7, 0);
  const formatted = i18n.formatDateTime("en", dt, {
    hour: "2-digit",
    minute: "2-digit",
    hour12: false,
  });
  assert.match(formatted, /09:07/);
});

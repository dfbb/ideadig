/**
 * Permanent compile-time TypeScript i18n parity gate.
 *
 * Included automatically by `apps/desktop/ui/tsconfig.json` (`"include": ["src"]`)
 * using `import type` so it adds zero bytes to the runtime bundle while making
 * `tsc --noEmit` fail immediately if ANY of the 5 locales drifts from `zh-CN`
 * by even 1 missing or extra key in ANY of the 7 shards, if any value is not a
 * `string`, or if any two shards collide on the same translation key.
 */

import type zhCnShell from "../locales/zh-CN/shell.json";
import type zhCnChrome from "../locales/zh-CN/chrome.json";
import type zhCnReader from "../locales/zh-CN/reader.json";
import type zhCnViewsMain from "../locales/zh-CN/views-main.json";
import type zhCnViewsAi from "../locales/zh-CN/views-ai.json";
import type zhCnSettingsCore from "../locales/zh-CN/settings-core.json";
import type zhCnSettingsSub from "../locales/zh-CN/settings-sub.json";

import type zhTwShell from "../locales/zh-TW/shell.json";
import type zhTwChrome from "../locales/zh-TW/chrome.json";
import type zhTwReader from "../locales/zh-TW/reader.json";
import type zhTwViewsMain from "../locales/zh-TW/views-main.json";
import type zhTwViewsAi from "../locales/zh-TW/views-ai.json";
import type zhTwSettingsCore from "../locales/zh-TW/settings-core.json";
import type zhTwSettingsSub from "../locales/zh-TW/settings-sub.json";

import type jaShell from "../locales/ja/shell.json";
import type jaChrome from "../locales/ja/chrome.json";
import type jaReader from "../locales/ja/reader.json";
import type jaViewsMain from "../locales/ja/views-main.json";
import type jaViewsAi from "../locales/ja/views-ai.json";
import type jaSettingsCore from "../locales/ja/settings-core.json";
import type jaSettingsSub from "../locales/ja/settings-sub.json";

import type koShell from "../locales/ko/shell.json";
import type koChrome from "../locales/ko/chrome.json";
import type koReader from "../locales/ko/reader.json";
import type koViewsMain from "../locales/ko/views-main.json";
import type koViewsAi from "../locales/ko/views-ai.json";
import type koSettingsCore from "../locales/ko/settings-core.json";
import type koSettingsSub from "../locales/ko/settings-sub.json";

import type enShell from "../locales/en/shell.json";
import type enChrome from "../locales/en/chrome.json";
import type enReader from "../locales/en/reader.json";
import type enViewsMain from "../locales/en/views-main.json";
import type enViewsAi from "../locales/en/views-ai.json";
import type enSettingsCore from "../locales/en/settings-core.json";
import type enSettingsSub from "../locales/en/settings-sub.json";

type AssertTrue<T extends true> = T;

type ExactKeyParity<Expected, Actual> = [
  Exclude<keyof Expected, keyof Actual>,
  Exclude<keyof Actual, keyof Expected>,
] extends [never, never]
  ? true
  : {
      missing: Exclude<keyof Expected, keyof Actual>;
      extra: Exclude<keyof Actual, keyof Expected>;
    };

type AllStringValues<T> = {
  [K in keyof T]: T[K] extends string ? true : K;
}[keyof T] extends true
  ? true
  : false;

type DisjointKeys<A, B> = Extract<keyof A, keyof B> extends never
  ? true
  : { duplicateCrossShardKeys: Extract<keyof A, keyof B> };

export type I18nCompileTimeParityGate = {
  "zh-CN": [
    AssertTrue<AllStringValues<typeof zhCnShell>>,
    AssertTrue<AllStringValues<typeof zhCnChrome>>,
    AssertTrue<AllStringValues<typeof zhCnReader>>,
    AssertTrue<AllStringValues<typeof zhCnViewsMain>>,
    AssertTrue<AllStringValues<typeof zhCnViewsAi>>,
    AssertTrue<AllStringValues<typeof zhCnSettingsCore>>,
    AssertTrue<AllStringValues<typeof zhCnSettingsSub>>,
  ];
  "zh-TW": [
    AssertTrue<ExactKeyParity<typeof zhCnShell, typeof zhTwShell>>,
    AssertTrue<ExactKeyParity<typeof zhCnChrome, typeof zhTwChrome>>,
    AssertTrue<ExactKeyParity<typeof zhCnReader, typeof zhTwReader>>,
    AssertTrue<ExactKeyParity<typeof zhCnViewsMain, typeof zhTwViewsMain>>,
    AssertTrue<ExactKeyParity<typeof zhCnViewsAi, typeof zhTwViewsAi>>,
    AssertTrue<ExactKeyParity<typeof zhCnSettingsCore, typeof zhTwSettingsCore>>,
    AssertTrue<ExactKeyParity<typeof zhCnSettingsSub, typeof zhTwSettingsSub>>,
    AssertTrue<AllStringValues<typeof zhTwShell>>,
    AssertTrue<AllStringValues<typeof zhTwChrome>>,
    AssertTrue<AllStringValues<typeof zhTwReader>>,
    AssertTrue<AllStringValues<typeof zhTwViewsMain>>,
    AssertTrue<AllStringValues<typeof zhTwViewsAi>>,
    AssertTrue<AllStringValues<typeof zhTwSettingsCore>>,
    AssertTrue<AllStringValues<typeof zhTwSettingsSub>>,
  ];
  ja: [
    AssertTrue<ExactKeyParity<typeof zhCnShell, typeof jaShell>>,
    AssertTrue<ExactKeyParity<typeof zhCnChrome, typeof jaChrome>>,
    AssertTrue<ExactKeyParity<typeof zhCnReader, typeof jaReader>>,
    AssertTrue<ExactKeyParity<typeof zhCnViewsMain, typeof jaViewsMain>>,
    AssertTrue<ExactKeyParity<typeof zhCnViewsAi, typeof jaViewsAi>>,
    AssertTrue<ExactKeyParity<typeof zhCnSettingsCore, typeof jaSettingsCore>>,
    AssertTrue<ExactKeyParity<typeof zhCnSettingsSub, typeof jaSettingsSub>>,
    AssertTrue<AllStringValues<typeof jaShell>>,
    AssertTrue<AllStringValues<typeof jaChrome>>,
    AssertTrue<AllStringValues<typeof jaReader>>,
    AssertTrue<AllStringValues<typeof jaViewsMain>>,
    AssertTrue<AllStringValues<typeof jaViewsAi>>,
    AssertTrue<AllStringValues<typeof jaSettingsCore>>,
    AssertTrue<AllStringValues<typeof jaSettingsSub>>,
  ];
  ko: [
    AssertTrue<ExactKeyParity<typeof zhCnShell, typeof koShell>>,
    AssertTrue<ExactKeyParity<typeof zhCnChrome, typeof koChrome>>,
    AssertTrue<ExactKeyParity<typeof zhCnReader, typeof koReader>>,
    AssertTrue<ExactKeyParity<typeof zhCnViewsMain, typeof koViewsMain>>,
    AssertTrue<ExactKeyParity<typeof zhCnViewsAi, typeof koViewsAi>>,
    AssertTrue<ExactKeyParity<typeof zhCnSettingsCore, typeof koSettingsCore>>,
    AssertTrue<ExactKeyParity<typeof zhCnSettingsSub, typeof koSettingsSub>>,
    AssertTrue<AllStringValues<typeof koShell>>,
    AssertTrue<AllStringValues<typeof koChrome>>,
    AssertTrue<AllStringValues<typeof koReader>>,
    AssertTrue<AllStringValues<typeof koViewsMain>>,
    AssertTrue<AllStringValues<typeof koViewsAi>>,
    AssertTrue<AllStringValues<typeof koSettingsCore>>,
    AssertTrue<AllStringValues<typeof koSettingsSub>>,
  ];
  en: [
    AssertTrue<ExactKeyParity<typeof zhCnShell, typeof enShell>>,
    AssertTrue<ExactKeyParity<typeof zhCnChrome, typeof enChrome>>,
    AssertTrue<ExactKeyParity<typeof zhCnReader, typeof enReader>>,
    AssertTrue<ExactKeyParity<typeof zhCnViewsMain, typeof enViewsMain>>,
    AssertTrue<ExactKeyParity<typeof zhCnViewsAi, typeof enViewsAi>>,
    AssertTrue<ExactKeyParity<typeof zhCnSettingsCore, typeof enSettingsCore>>,
    AssertTrue<ExactKeyParity<typeof zhCnSettingsSub, typeof enSettingsSub>>,
    AssertTrue<AllStringValues<typeof enShell>>,
    AssertTrue<AllStringValues<typeof enChrome>>,
    AssertTrue<AllStringValues<typeof enReader>>,
    AssertTrue<AllStringValues<typeof enViewsMain>>,
    AssertTrue<AllStringValues<typeof enViewsAi>>,
    AssertTrue<AllStringValues<typeof enSettingsCore>>,
    AssertTrue<AllStringValues<typeof enSettingsSub>>,
  ];
  crossShardDisjointness: [
    AssertTrue<DisjointKeys<typeof zhCnShell, typeof zhCnChrome>>,
    AssertTrue<DisjointKeys<typeof zhCnShell, typeof zhCnReader>>,
    AssertTrue<DisjointKeys<typeof zhCnShell, typeof zhCnViewsMain>>,
    AssertTrue<DisjointKeys<typeof zhCnShell, typeof zhCnViewsAi>>,
    AssertTrue<DisjointKeys<typeof zhCnShell, typeof zhCnSettingsCore>>,
    AssertTrue<DisjointKeys<typeof zhCnShell, typeof zhCnSettingsSub>>,
    AssertTrue<DisjointKeys<typeof zhCnChrome, typeof zhCnReader>>,
    AssertTrue<DisjointKeys<typeof zhCnChrome, typeof zhCnViewsMain>>,
    AssertTrue<DisjointKeys<typeof zhCnChrome, typeof zhCnViewsAi>>,
    AssertTrue<DisjointKeys<typeof zhCnChrome, typeof zhCnSettingsCore>>,
    AssertTrue<DisjointKeys<typeof zhCnChrome, typeof zhCnSettingsSub>>,
    AssertTrue<DisjointKeys<typeof zhCnReader, typeof zhCnViewsMain>>,
    AssertTrue<DisjointKeys<typeof zhCnReader, typeof zhCnViewsAi>>,
    AssertTrue<DisjointKeys<typeof zhCnReader, typeof zhCnSettingsCore>>,
    AssertTrue<DisjointKeys<typeof zhCnReader, typeof zhCnSettingsSub>>,
    AssertTrue<DisjointKeys<typeof zhCnViewsMain, typeof zhCnViewsAi>>,
    AssertTrue<DisjointKeys<typeof zhCnViewsMain, typeof zhCnSettingsCore>>,
    AssertTrue<DisjointKeys<typeof zhCnViewsMain, typeof zhCnSettingsSub>>,
    AssertTrue<DisjointKeys<typeof zhCnViewsAi, typeof zhCnSettingsCore>>,
    AssertTrue<DisjointKeys<typeof zhCnViewsAi, typeof zhCnSettingsSub>>,
    AssertTrue<DisjointKeys<typeof zhCnSettingsCore, typeof zhCnSettingsSub>>,
  ];
};

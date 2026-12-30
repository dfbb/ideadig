import { useEffect, useMemo, useState } from "react";
import { RotateCcw } from "lucide-react";
import { detectBrowserLocale, LOCALE_REGISTRY, useI18n, type LocalePreference } from "../../../i18n";
import {
  computeWidgetMinSize,
  getLocalizedFontFamilyPresets,
  getLocalizedThemeOptions,
  isPresetFontFamily,
  type ThemePreference,
} from "../../../lib/desktopShell";
import type { UiAppearanceUpdateRequest, UiPrefsConfig } from "../../../lib/types";

const CUSTOM_FONT_OPTION = "__custom__";

function formatFontSizeLabel(size: number): string {
  return `${Number.isInteger(size) ? size : size.toFixed(1)}px`;
}

export interface AppearanceTabProps {
  appearance: UiPrefsConfig | null;
  uiFontCustomOpen: boolean;
  uiFontCustomDraft: string;
  widgetFontCustomOpen: boolean;
  widgetFontCustomDraft: string;
  widgetIntervalDraft: string;
  onApplyAppearancePatch: (
    patch: UiAppearanceUpdateRequest,
    successMessage?: string
  ) => Promise<void>;
  onChangeUiFontCustom: (open: boolean, draft: string) => void;
  onChangeWidgetFontCustom: (open: boolean, draft: string) => void;
  onChangeWidgetIntervalDraft: (raw: string) => void;
  onBlurWidgetIntervalDraft: () => void;
  onNotify?: (msg: string) => void;
}

export function AppearanceTab({
  appearance,
  uiFontCustomOpen,
  uiFontCustomDraft,
  widgetFontCustomOpen,
  widgetFontCustomDraft,
  widgetIntervalDraft,
  onApplyAppearancePatch,
  onChangeUiFontCustom,
  onChangeWidgetFontCustom,
  onChangeWidgetIntervalDraft,
  onBlurWidgetIntervalDraft,
  onNotify,
}: AppearanceTabProps) {
  const { t, preference, setPreference } = useI18n();
  const [systemLocale, setSystemLocale] = useState(() => detectBrowserLocale());
  useEffect(() => {
    if (typeof window === "undefined") return;
    const onLanguageChange = () => setSystemLocale(detectBrowserLocale());
    window.addEventListener("languagechange", onLanguageChange);
    return () => window.removeEventListener("languagechange", onLanguageChange);
  }, []);
  const systemAutonym =
    LOCALE_REGISTRY.find((entry) => entry.code === systemLocale)?.autonym ?? systemLocale;
  const themeOptions = useMemo(() => getLocalizedThemeOptions(t), [t]);
  const fontPresets = useMemo(() => getLocalizedFontFamilyPresets(t), [t]);

  return (
        <div className="space-y-5">
          {!appearance ? (
            <div className="py-4 text-[13px]" style={{ color: "var(--ink-muted)" }}>
              {t("settingsCore.appearance.loading")}
            </div>
          ) : (() => {
            const widgetMetrics = computeWidgetMinSize(appearance.widget_font_size ?? 14);
            return (
              <>
                <section
                  className="space-y-3 rounded-[6px] border p-4"
                  style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
                >
                  <div>
                    <h2 className="text-[14px] font-semibold">
                      {t("settingsCore.appearance.title")}
                    </h2>
                    <p className="mt-0.5 text-[12px]" style={{ color: "var(--ink-secondary)" }}>
                      {t("settingsCore.appearance.desc")}
                    </p>
                  </div>
                  <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
                    <label className="block text-[12px]">
                      {t("settingsCore.appearance.language")}
                      <select
                        aria-label={t("settingsCore.appearance.languageAria")}
                        value={preference}
                        onChange={(e) => {
                          const next = e.target.value as LocalePreference;
                          void setPreference(next).catch((err) => {
                            onNotify?.(
                              t("settingsCore.appearance.languageUpdateFailed", {
                                error: String(err),
                              })
                            );
                          });
                        }}
                        className="input-desktop mt-1 w-full"
                      >
                        <option value="auto">
                          {t("settingsCore.appearance.languageAuto", {
                            systemLocale: systemAutonym,
                          })}
                        </option>
                        {LOCALE_REGISTRY.map((entry) => (
                          <option key={entry.code} value={entry.code}>
                            {entry.autonym}
                          </option>
                        ))}
                      </select>
                    </label>
                  </div>
                  <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
                    <label className="block text-[12px]">
                      {t("settingsCore.appearance.themeMode")}
                      <select
                        value={appearance.theme}
                        onChange={(e) => {
                          void onApplyAppearancePatch({ theme: e.target.value as ThemePreference });
                        }}
                        className="input-desktop mt-1 w-full"
                      >
                        <optgroup label={t("settingsCore.appearance.themeGroupDefault")}>
                          {themeOptions.filter((opt) => opt.group === "default").map((opt) => (
                            <option key={opt.value} value={opt.value}>
                              {opt.label}
                            </option>
                          ))}
                        </optgroup>
                        <optgroup label={t("settingsCore.appearance.themeGroupRopad")}>
                          {themeOptions.filter((opt) => opt.group === "ropad").map((opt) => (
                            <option key={opt.value} value={opt.value}>
                              {opt.label}
                            </option>
                          ))}
                        </optgroup>
                      </select>
                    </label>
                    {(() => {
                      const activeMeta =
                        themeOptions.find((opt) => opt.value === appearance.theme) ??
                        themeOptions[0];
                      return (
                        <div className="flex flex-col justify-end text-[12px]">
                          <span style={{ color: "var(--ink-secondary)" }}>
                            {t("settingsCore.appearance.palettePreview")}
                          </span>
                          <div
                            className="mt-1 flex h-[28px] items-center justify-between rounded-[6px] border px-2.5"
                            style={{
                              borderColor: "var(--border-strong)",
                              backgroundColor: "var(--bg-surface)",
                            }}
                          >
                            <span className="truncate font-medium" style={{ color: "var(--ink)" }}>
                              {activeMeta.label}
                            </span>
                            <span className="flex shrink-0 items-center gap-1.5" aria-hidden="true">
                              {activeMeta.swatches.map((hex, idx) => (
                                <span
                                  key={`${activeMeta.value}-${idx}`}
                                  className="inline-block size-3 rounded-full border"
                                  style={{
                                    backgroundColor: hex,
                                    borderColor: "var(--border-strong)",
                                  }}
                                />
                              ))}
                            </span>
                          </div>
                        </div>
                      );
                    })()}
                  </div>
                  <label className="flex items-center gap-2 pt-1 text-[12.5px]">
                    <input
                      type="checkbox"
                      checked={appearance.tray_enabled}
                      onChange={(e) =>
                        void onApplyAppearancePatch({ tray_enabled: e.target.checked })
                      }
                    />
                    <span>{t("settingsCore.appearance.minimizeToTray")}</span>
                  </label>
                </section>

                <section
                  className="space-y-3 rounded-[6px] border p-4"
                  style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
                >
                  <div className="flex items-center justify-between gap-3">
                    <div>
                      <h2 className="text-[14px] font-semibold">
                        {t("settingsCore.appearance.uiFontTitle")}
                      </h2>
                      <p className="mt-0.5 text-[12px]" style={{ color: "var(--ink-secondary)" }}>
                        {t("settingsCore.appearance.uiFontDesc")}
                      </p>
                    </div>
                    <button
                      type="button"
                      onClick={() => {
                        onChangeUiFontCustom(false, "");
                        void onApplyAppearancePatch(
                          { ui_font_family: "", ui_font_size: 13 },
                          t("settingsCore.appearance.uiFontResetDone")
                        );
                      }}
                      className="btn-base btn-secondary btn-sm shrink-0"
                    >
                      <RotateCcw size={12} />
                      <span>{t("settingsCore.storage.restoreDefault")}</span>
                    </button>
                  </div>

                  <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
                    <label className="block text-[12px]">
                      {t("settingsCore.appearance.uiFontLabel")}
                      <select
                        value={
                          uiFontCustomOpen || !isPresetFontFamily(appearance.ui_font_family)
                            ? CUSTOM_FONT_OPTION
                            : appearance.ui_font_family
                        }
                        onChange={(e) => {
                          const val = e.target.value;
                          if (val === CUSTOM_FONT_OPTION) {
                            onChangeUiFontCustom(true, appearance.ui_font_family);
                          } else {
                            onChangeUiFontCustom(false, val);
                            void onApplyAppearancePatch({ ui_font_family: val });
                          }
                        }}
                        className="input-desktop mt-1 w-full"
                      >
                        {fontPresets.map((p) => (
                          <option key={p.value} value={p.value}>
                            {p.label}
                          </option>
                        ))}
                        <option value={CUSTOM_FONT_OPTION}>
                          {t("settingsCore.appearance.customFontOption")}
                        </option>
                      </select>
                    </label>

                    <div className="block text-[12px]">
                      <div className="flex items-center justify-between">
                        <span>{t("settingsCore.appearance.baseFontSize")}</span>
                        <span className="font-medium tabular-nums" style={{ color: "var(--ink)" }}>
                          {formatFontSizeLabel(appearance.ui_font_size ?? 13)}
                        </span>
                      </div>
                      <input
                        type="range"
                        aria-label={t("settingsCore.appearance.baseFontSizeAria")}
                        min={11}
                        max={18}
                        step={0.5}
                        value={appearance.ui_font_size ?? 13}
                        onChange={(e) => {
                          void onApplyAppearancePatch({ ui_font_size: Number(e.target.value) });
                        }}
                        className="mt-2.5 w-full accent-[var(--accent)]"
                      />
                    </div>
                  </div>

                  {uiFontCustomOpen && (
                    <div className="flex items-center gap-2 pt-0.5">
                      <input
                        type="text"
                        aria-label={t("settingsCore.appearance.customUiFontAria")}
                        value={uiFontCustomDraft}
                        onChange={(e) => onChangeUiFontCustom(true, e.target.value)}
                        onKeyDown={(e) => {
                          if (e.key === "Enter") {
                            void onApplyAppearancePatch({
                              ui_font_family: uiFontCustomDraft.trim(),
                            });
                          }
                        }}
                        placeholder={t("settingsCore.appearance.customUiFontPlaceholder")}
                        spellCheck={false}
                        className="input-desktop min-w-0 flex-1 text-[12.5px]"
                      />
                      <button
                        type="button"
                        onClick={() =>
                          void onApplyAppearancePatch({
                            ui_font_family: uiFontCustomDraft.trim(),
                          })
                        }
                        className="btn-base btn-secondary btn-sm shrink-0"
                      >
                        {t("settingsCore.appearance.applyFont")}
                      </button>
                    </div>
                  )}
                </section>

                <section
                  className="space-y-3 rounded-[6px] border p-4"
                  style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
                >
                  <div className="flex items-start justify-between gap-3">
                    <div>
                      <h2 className="text-[14px] font-semibold">
                        {t("settingsCore.appearance.widgetTitle")}
                      </h2>
                      <p className="mt-0.5 text-[12px]" style={{ color: "var(--ink-secondary)" }}>
                        {t("settingsCore.appearance.widgetDesc")}
                      </p>
                    </div>
                    <button
                      type="button"
                      onClick={() =>
                        void onApplyAppearancePatch(
                          { reset_widget_bounds: true },
                          t("settingsCore.appearance.widgetResetDone")
                        )
                      }
                      className="btn-base btn-secondary btn-sm shrink-0"
                    >
                      <RotateCcw size={12} />
                      <span>{t("settingsCore.appearance.widgetResetBounds")}</span>
                    </button>
                  </div>

                  <label className="flex items-center gap-2 text-[12.5px] font-medium">
                    <input
                      type="checkbox"
                      checked={appearance.desktop_widget_enabled}
                      onChange={(e) =>
                        void onApplyAppearancePatch({
                          desktop_widget_enabled: e.target.checked,
                        })
                      }
                    />
                    <span>{t("settingsCore.appearance.widgetShow")}</span>
                  </label>

                  <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
                    <label className="block text-[12px]">
                      {t("settingsCore.appearance.widgetFeedMode")}
                      <select
                        aria-label={t("settingsCore.appearance.widgetFeedModeAria")}
                        value={appearance.widget_feed_mode}
                        onChange={(e) => {
                          const nextMode =
                            e.target.value === "recommended" ? "recommended" : "all";
                          void onApplyAppearancePatch({ widget_feed_mode: nextMode });
                        }}
                        className="input-desktop mt-1 w-full"
                      >
                        <option value="all">{t("settingsCore.appearance.widgetFeedAll")}</option>
                        <option value="recommended">
                          {t("settingsCore.appearance.widgetFeedRecommended")}
                        </option>
                      </select>
                    </label>

                    <label className="block text-[12px]">
                      {t("settingsCore.appearance.widgetInterval")}
                      <div className="mt-1 flex items-center gap-1.5">
                        <input
                          type="number"
                          aria-label={t("settingsCore.appearance.widgetIntervalAria")}
                          min={2}
                          max={300}
                          step={1}
                          value={widgetIntervalDraft}
                          onChange={(e) => onChangeWidgetIntervalDraft(e.target.value)}
                          onBlur={onBlurWidgetIntervalDraft}
                          onKeyDown={(e) => {
                            if (e.key === "Enter") e.currentTarget.blur();
                          }}
                          className="input-desktop w-full tabular-nums"
                        />
                        <span className="shrink-0 text-[11.5px]" style={{ color: "var(--ink-muted)" }}>
                          {t("settingsCore.appearance.secondsUnit")}
                        </span>
                      </div>
                    </label>
                  </div>

                  <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
                    <label className="block text-[12px]">
                      {t("settingsCore.appearance.widgetFontLabel")}
                      <select
                        value={
                          widgetFontCustomOpen ||
                          !isPresetFontFamily(appearance.widget_font_family)
                            ? CUSTOM_FONT_OPTION
                            : appearance.widget_font_family
                        }
                        onChange={(e) => {
                          const val = e.target.value;
                          if (val === CUSTOM_FONT_OPTION) {
                            onChangeWidgetFontCustom(true, appearance.widget_font_family);
                          } else {
                            onChangeWidgetFontCustom(false, val);
                            void onApplyAppearancePatch({ widget_font_family: val });
                          }
                        }}
                        className="input-desktop mt-1 w-full"
                      >
                        {fontPresets.map((p) => (
                          <option key={p.value} value={p.value}>
                            {p.label}
                          </option>
                        ))}
                        <option value={CUSTOM_FONT_OPTION}>
                          {t("settingsCore.appearance.customFontOption")}
                        </option>
                      </select>
                    </label>

                    <div className="block text-[12px]">
                      <div className="flex items-center justify-between">
                        <span>{t("settingsCore.appearance.widgetFontSize")}</span>
                        <span className="font-medium tabular-nums" style={{ color: "var(--ink)" }}>
                          {formatFontSizeLabel(appearance.widget_font_size ?? 14)}
                        </span>
                      </div>
                      <input
                        type="range"
                        aria-label={t("settingsCore.appearance.widgetFontSizeAria")}
                        min={11}
                        max={24}
                        step={0.5}
                        value={appearance.widget_font_size ?? 14}
                        onChange={(e) => {
                          void onApplyAppearancePatch({
                            widget_font_size: Number(e.target.value),
                          });
                        }}
                        className="mt-2.5 w-full accent-[var(--accent)]"
                      />
                      <div className="mt-1 text-[11px] tabular-nums" style={{ color: "var(--ink-muted)" }}>
                        {t("settingsCore.appearance.widgetMinSizeHint", {
                          width: widgetMetrics.minWidth,
                          height: widgetMetrics.minHeight,
                        })}
                      </div>
                    </div>
                  </div>

                  {widgetFontCustomOpen && (
                    <div className="flex items-center gap-2 pt-0.5">
                      <input
                        type="text"
                        aria-label={t("settingsCore.appearance.customWidgetFontAria")}
                        value={widgetFontCustomDraft}
                        onChange={(e) => onChangeWidgetFontCustom(true, e.target.value)}
                        onKeyDown={(e) => {
                          if (e.key === "Enter") {
                            void onApplyAppearancePatch({
                              widget_font_family: widgetFontCustomDraft.trim(),
                            });
                          }
                        }}
                        placeholder={t("settingsCore.appearance.customWidgetFontPlaceholder")}
                        spellCheck={false}
                        className="input-desktop min-w-0 flex-1 text-[12.5px]"
                      />
                      <button
                        type="button"
                        onClick={() =>
                          void onApplyAppearancePatch({
                            widget_font_family: widgetFontCustomDraft.trim(),
                          })
                        }
                        className="btn-base btn-secondary btn-sm shrink-0"
                      >
                        {t("settingsCore.appearance.applyFont")}
                      </button>
                    </div>
                  )}
                </section>
              </>
            );
          })()}
        </div>
  );
}

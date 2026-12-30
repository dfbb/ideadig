import { Activity, KeyRound, Languages, Pencil, RefreshCw, RotateCcw } from "lucide-react";
import { localizeBackendMessage, useI18n } from "../../../i18n";
import type { FreeServiceHealthSummary, FreeServicesTestResult, SettingsConfig } from "../../../lib/types";

export interface FreeServicesCardProps {
  settings: SettingsConfig;
  deeplxUrls: string[];
  deeplxTokenConfigured: boolean;
  freeHealth: FreeServiceHealthSummary;
  freeBusy: boolean;
  testingFree: boolean;
  discoveringFree: boolean;
  resettingFree: boolean;
  freeActionMessage: string | null;
  freeTestResult: FreeServicesTestResult | null;
  onCommitSettings: (
    next: SettingsConfig,
    opts?: { successMessage?: string; errorMessage?: string }
  ) => Promise<boolean>;
  onEditDeeplx: () => void;
  onDiscoverFreeLlm: () => void;
  onTestFreeServices: () => void;
  onResetFreeCooldowns: () => void;
}

export function FreeServicesCard({
  settings,
  deeplxUrls,
  deeplxTokenConfigured,
  freeHealth,
  freeBusy,
  testingFree,
  discoveringFree,
  resettingFree,
  freeActionMessage,
  freeTestResult,
  onCommitSettings,
  onEditDeeplx,
  onDiscoverFreeLlm,
  onTestFreeServices,
  onResetFreeCooldowns,
}: FreeServicesCardProps) {
  const { t, formatNumber } = useI18n();
  return (
      <section
        className="space-y-2.5 rounded-[6px] border p-3.5"
        style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
      >
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div className="flex items-center gap-1.5">
            <Languages size={14} style={{ color: "var(--accent)" }} />
            <h3 className="text-[13px] font-semibold">{t("settingsSub.models.free.title")}</h3>
          </div>
          <div className="flex flex-wrap items-center gap-1.5 text-[11px] font-medium tabular-nums">
            <span
              className="inline-flex items-center gap-1 rounded-[4px] border px-1.5 py-0.5"
              style={{
                borderColor: "var(--border)",
                backgroundColor: "var(--bg-surface)",
                color: "var(--ink-secondary)",
              }}
            >
              {freeHealth.free_translate_cooling_count > 0
                ? t("settingsSub.models.free.badge.translateWithCooling", {
                    available: formatNumber(freeHealth.free_translate_available_count),
                    cooling: formatNumber(freeHealth.free_translate_cooling_count),
                  })
                : t("settingsSub.models.free.badge.translate", {
                    available: formatNumber(freeHealth.free_translate_available_count),
                  })}
            </span>
            <span
              className="inline-flex items-center gap-1 rounded-[4px] border px-1.5 py-0.5"
              style={{
                borderColor: "var(--border)",
                backgroundColor: "var(--bg-surface)",
                color: "var(--ink-secondary)",
              }}
            >
              {freeHealth.free_llm_cooling_count > 0
                ? t("settingsSub.models.free.badge.llmWithCooling", {
                    available: formatNumber(freeHealth.free_llm_available_count),
                    cooling: formatNumber(freeHealth.free_llm_cooling_count),
                  })
                : t("settingsSub.models.free.badge.llm", {
                    available: formatNumber(freeHealth.free_llm_available_count),
                  })}
            </span>
            <span
              className="inline-flex items-center gap-1 rounded-[4px] border px-1.5 py-0.5"
              style={{
                borderColor: "var(--border)",
                backgroundColor: "var(--bg-surface)",
                color: "var(--ink-secondary)",
              }}
            >
              {t("settingsSub.models.free.badge.discovered", {
                count: formatNumber(freeHealth.free_llm_discovered_count),
              })}
            </span>
            {freeHealth.deeplx_active && (
              <span
                className="inline-flex items-center gap-1 rounded-[4px] border px-1.5 py-0.5"
                style={{
                  borderColor: "var(--success)",
                  backgroundColor: "var(--success-soft)",
                  color: "var(--success)",
                }}
              >
                {t("settingsSub.models.free.badge.deeplxActive")}
              </span>
            )}
          </div>
        </div>

        <p className="text-[12px] leading-snug" style={{ color: "var(--ink-secondary)" }}>
          {t("settingsSub.models.free.desc")}
        </p>

        <div className="space-y-1.5 text-[12px]">
          <label className="flex items-center gap-2">
            <input
              type="checkbox"
              checked={settings.free_llm_fallback_enabled}
              onChange={(e) =>
                void onCommitSettings({
                  ...settings,
                  free_llm_fallback_enabled: e.target.checked,
                })
              }
            />
            <span>{t("settingsSub.models.free.toggle.fallback")}</span>
          </label>
          <label className="flex items-center gap-2">
            <input
              type="checkbox"
              checked={settings.free_llm_auto_discover}
              onChange={(e) =>
                void onCommitSettings({
                  ...settings,
                  free_llm_auto_discover: e.target.checked,
                })
              }
            />
            <span>{t("settingsSub.models.free.toggle.autoDiscover")}</span>
          </label>
        </div>

        <div
          className="rounded-[5px] border px-3 py-2.5 text-[12px]"
          style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-surface)" }}
        >
          <div className="flex flex-wrap items-center justify-between gap-2">
            <span className="font-medium">{t("settingsSub.models.free.deeplx.title")}</span>
            <button
              type="button"
              onClick={() => onEditDeeplx()}
              className="btn-base btn-secondary btn-sm"
            >
              <Pencil size={11} />
              <span>{t("settingsSub.models.free.deeplx.configure")}</span>
            </button>
          </div>
          <div className="mt-1.5 grid grid-cols-1 gap-2 sm:grid-cols-2">
            <div className="min-w-0">
              <div className="text-[11px]" style={{ color: "var(--ink-muted)" }}>
                {t("settingsSub.models.free.deeplx.urlsLabel")}
              </div>
              <div className="selectable mt-0.5 truncate font-mono" title={deeplxUrls.join(", ")}>
                {deeplxUrls.length > 0
                  ? deeplxUrls.join(" , ")
                  : t("settingsSub.models.free.deeplx.unconfigured")}
              </div>
            </div>
            <div className="min-w-0">
              <div className="text-[11px]" style={{ color: "var(--ink-muted)" }}>DeepLX Token</div>
              <div
                className="mt-0.5 inline-flex items-center gap-1"
                style={{ color: deeplxTokenConfigured ? "var(--success)" : "var(--ink-muted)" }}
              >
                <KeyRound size={11} />
                <span>
                  {deeplxTokenConfigured
                    ? t("settingsSub.models.card.encryptedSaved")
                    : t("settingsSub.models.card.unconfigured")}
                </span>
              </div>
            </div>
          </div>
        </div>

        <div className="flex flex-wrap items-center gap-2 pt-0.5">
          <button
            type="button"
            disabled={freeBusy}
            onClick={() => void onTestFreeServices()}
            className="btn-base btn-secondary btn-sm"
          >
            <Activity size={12} />
            <span>
              {testingFree
                ? t("settingsSub.models.action.testing")
                : t("settingsSub.models.free.action.test")}
            </span>
          </button>
          <button
            type="button"
            disabled={freeBusy}
            onClick={() => void onDiscoverFreeLlm()}
            className="btn-base btn-secondary btn-sm"
          >
            <RefreshCw size={12} className={discoveringFree ? "animate-spin" : ""} />
            <span>
              {discoveringFree
                ? t("settingsSub.models.free.action.discovering")
                : t("settingsSub.models.free.action.discover")}
            </span>
          </button>
          <button
            type="button"
            disabled={freeBusy}
            onClick={() => void onResetFreeCooldowns()}
            className="btn-base btn-secondary btn-sm"
          >
            <RotateCcw size={12} />
            <span>
              {resettingFree
                ? t("settingsSub.models.free.action.resetting")
                : t("settingsSub.models.free.action.resetCooldowns")}
            </span>
          </button>
          {freeActionMessage && (
            <span className="text-[11.5px]" style={{ color: "var(--ink-muted)" }}>
              {freeActionMessage}
            </span>
          )}
        </div>

        {freeTestResult && (
          <div
            className="selectable grid grid-cols-1 gap-2 rounded-[4px] border px-2.5 py-2 text-[12px] sm:grid-cols-2"
            style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-surface)" }}
          >
            <div>
              <span
                className="font-semibold"
                style={{ color: freeTestResult.translate_ok ? "var(--success)" : "var(--danger)" }}
              >
                {freeTestResult.translate_ok
                  ? t("settingsSub.models.free.result.translateOk")
                  : t("settingsSub.models.free.result.translateFail")}
              </span>
              {(freeTestResult.translate_tier || freeTestResult.translate_provider) && (
                <span className="ml-1.5 font-mono text-[11px]" style={{ color: "var(--ink-muted)" }}>
                  {[freeTestResult.translate_tier, freeTestResult.translate_provider]
                    .filter(Boolean)
                    .join("/")}
                </span>
              )}
              {freeTestResult.translate_latency_ms !== null && (
                <span className="ml-1.5 tabular-nums">
                  ({freeTestResult.translate_latency_ms}ms)
                </span>
              )}
              <div style={{ color: "var(--ink-secondary)" }}>
                {localizeBackendMessage(freeTestResult.translate_message, t)}
              </div>
            </div>
            <div>
              <span
                className="font-semibold"
                style={{ color: freeTestResult.llm_ok ? "var(--success)" : "var(--warning)" }}
              >
                {freeTestResult.llm_ok
                  ? t("settingsSub.models.free.result.llmOk")
                  : t("settingsSub.models.free.result.llmNotReady")}
              </span>
              {(freeTestResult.llm_tier || freeTestResult.llm_provider) && (
                <span className="ml-1.5 font-mono text-[11px]" style={{ color: "var(--ink-muted)" }}>
                  {[freeTestResult.llm_tier, freeTestResult.llm_provider]
                    .filter(Boolean)
                    .join("/")}
                </span>
              )}
              {freeTestResult.llm_latency_ms !== null && (
                <span className="ml-1.5 tabular-nums">({freeTestResult.llm_latency_ms}ms)</span>
              )}
              <div style={{ color: "var(--ink-secondary)" }}>
                {localizeBackendMessage(freeTestResult.llm_message, t)}
              </div>
            </div>
          </div>
        )}
      </section>
  );
}

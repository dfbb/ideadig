import { useState } from "react";
import {
  Activity,
  AlertTriangle,
  CheckCircle2,
  KeyRound,
  Pencil,
} from "lucide-react";
import { localizeBackendMessage, type TranslateFn, useI18n } from "../../i18n";
import {
  discoverFreeLlmEndpoints,
  resetFreeServiceCooldowns,
  testApiConnectivity,
  testFreeServices,
} from "../../lib/ipc";
import type {
  ApiConnectivityResult,
  FreeServicesTestResult,
  SettingsConfig,
} from "../../lib/types";
import {
  buildTestFreeServicesDraft,
  parseDeeplxUrlsText,
} from "./settingsState";

const DEFAULT_OPENROUTER_BASE_URL = "https://openrouter.ai/api/v1";
const DEFAULT_OPENROUTER_LLM_MODEL = "qwen/qwen4-35b-a3b:floor";
const DEFAULT_OPENROUTER_ASR_MODEL = "cohere/transcribe-2-nano:floor";

import {
  EndpointEditModals,
  getEndpointMeta,
  type DeeplxEditDraft,
  type EndpointEditDraft,
  type EndpointSlot,
} from "./models/EndpointEditModals";
import { FreeServicesCard } from "./models/FreeServicesCard";
import { LocalEncoderCard } from "./models/LocalEncoderCard";

interface ModelsConnectionSubviewProps {
  settings: SettingsConfig | null;
  loadingSettings: boolean;
  onCommitSettings: (
    next: SettingsConfig,
    opts?: { successMessage?: string; errorMessage?: string }
  ) => Promise<boolean>;
  onPatchSettings: (updater: (prev: SettingsConfig) => SettingsConfig) => void;
  onNotify: (msg: string) => void;
}

function renderLocalModelStatusBadge(
  configured: boolean,
  available: boolean,
  t: TranslateFn,
  lastError?: string | null
) {
  if (!configured) {
    return (
      <span
        className="inline-flex shrink-0 items-center gap-1 rounded-[4px] border px-2 py-0.5 text-[11px] font-medium"
        style={{
          borderColor: "var(--border)",
          backgroundColor: "var(--bg-surface)",
          color: "var(--ink-muted)",
        }}
      >
        {t("settingsSub.models.localStatus.unconfigured")}
      </span>
    );
  }
  if (available) {
    return (
      <span
        className="inline-flex shrink-0 items-center gap-1 rounded-[4px] border px-2 py-0.5 text-[11px] font-medium"
        style={{
          borderColor: "var(--success)",
          backgroundColor: "var(--success-soft)",
          color: "var(--success)",
        }}
      >
        <CheckCircle2 size={11} />
        <span>{t("settingsSub.models.localStatus.available")}</span>
      </span>
    );
  }
  const localizedError = lastError ? localizeBackendMessage(lastError, t) : undefined;
  return (
    <span
      className="inline-flex shrink-0 items-center gap-1 rounded-[4px] border px-2 py-0.5 text-[11px] font-medium"
      title={localizedError}
      style={{
        borderColor: "var(--warning)",
        backgroundColor: "var(--warning-soft)",
        color: "var(--warning)",
      }}
    >
      <AlertTriangle size={11} />
      <span>{t("settingsSub.models.localStatus.unavailable")}</span>
    </span>
  );
}

function renderLocalModelError(
  configured: boolean,
  available: boolean,
  t: TranslateFn,
  lastError?: string | null
) {
  if (!configured || available || !lastError?.trim()) return null;
  return (
    <div
      className="selectable rounded-[4px] border px-2.5 py-1.5 font-mono text-[11px]"
      style={{
        borderColor: "var(--warning)",
        backgroundColor: "var(--warning-soft)",
        color: "var(--warning)",
      }}
    >
      {t("settingsSub.models.localStatus.lastError", {
        error: localizeBackendMessage(lastError, t),
      })}
    </div>
  );
}

export function ModelsConnectionSubview({
  settings,
  loadingSettings,
  onCommitSettings,
  onPatchSettings,
  onNotify,
}: ModelsConnectionSubviewProps) {
  const { t, formatNumber } = useI18n();
  const endpointMeta = getEndpointMeta(t);
  const [modelTierTab, setModelTierTab] = useState<"external" | "local">("external");
  const [testingApi, setTestingApi] = useState(false);
  const [connectivityByTier, setConnectivityByTier] = useState<{
    external: ApiConnectivityResult | null;
    local: ApiConnectivityResult | null;
  }>({ external: null, local: null });
  const [testingFree, setTestingFree] = useState(false);
  const [discoveringFree, setDiscoveringFree] = useState(false);
  const [resettingFree, setResettingFree] = useState(false);
  const [freeTestResult, setFreeTestResult] = useState<FreeServicesTestResult | null>(null);
  const [freeActionMessage, setFreeActionMessage] = useState<string | null>(null);
  const [editingEndpoint, setEditingEndpoint] = useState<EndpointEditDraft | null>(null);
  const [editingDeeplx, setEditingDeeplx] = useState<DeeplxEditDraft | null>(null);
  const [savingModal, setSavingModal] = useState(false);

  if (!settings) {
    return (
      <div className="py-4 text-[13px]" style={{ color: "var(--ink-muted)" }}>
        {loadingSettings ? t("settingsSub.models.loading") : t("settingsSub.models.empty")}
      </div>
    );
  }

  const connectivity = connectivityByTier[modelTierTab];
  const localLlmConfigured = Boolean(
    settings.local_llm_base_url.trim() && settings.local_llm_model.trim()
  );
  const localAsrConfigured = Boolean(
    settings.local_asr_base_url.trim() && settings.local_asr_model.trim()
  );
  const freeHealth = settings.free_service_health;
  const freeBusy = testingFree || discoveringFree || resettingFree;

  const openEndpointModal = (slot: EndpointSlot) => {
    if (slot === "external_llm") {
      setEditingEndpoint({
        slot,
        baseUrl: settings.llm_base_url,
        model: settings.llm_model,
        apiKeyInput: "",
      });
    } else if (slot === "external_asr") {
      setEditingEndpoint({
        slot,
        baseUrl: settings.asr_base_url,
        model: settings.asr_model,
        apiKeyInput: "",
      });
    } else if (slot === "local_llm") {
      setEditingEndpoint({
        slot,
        baseUrl: settings.local_llm_base_url,
        model: settings.local_llm_model,
        apiKeyInput: "",
      });
    } else {
      setEditingEndpoint({
        slot,
        baseUrl: settings.local_asr_base_url,
        model: settings.local_asr_model,
        apiKeyInput: "",
      });
    }
  };

  const getSlotSavedState = (slot: EndpointSlot) => {
    switch (slot) {
      case "external_llm":
        return {
          baseUrl: settings.llm_base_url,
          model: settings.llm_model,
          keyConfigured: settings.llm_api_key_configured,
        };
      case "external_asr":
        return {
          baseUrl: settings.asr_base_url,
          model: settings.asr_model,
          keyConfigured: settings.asr_api_key_configured,
        };
      case "local_llm":
        return {
          baseUrl: settings.local_llm_base_url,
          model: settings.local_llm_model,
          keyConfigured: settings.local_llm_api_key_configured,
        };
      case "local_asr":
        return {
          baseUrl: settings.local_asr_base_url,
          model: settings.local_asr_model,
          keyConfigured: settings.local_asr_api_key_configured,
        };
    }
  };

  const submitEndpointModal = async () => {
    if (!editingEndpoint || savingModal) return;
    const { slot, baseUrl, model, apiKeyInput } = editingEndpoint;
    const meta = endpointMeta[slot];
    let next: SettingsConfig = settings;
    if (slot === "external_llm") {
      next = {
        ...settings,
        llm_base_url: baseUrl.trim(),
        llm_model: model.trim(),
        llm_api_key_input: apiKeyInput.trim() || undefined,
      };
    } else if (slot === "external_asr") {
      next = {
        ...settings,
        asr_base_url: baseUrl.trim(),
        asr_model: model.trim(),
        asr_api_key_input: apiKeyInput.trim() || undefined,
      };
    } else if (slot === "local_llm") {
      next = {
        ...settings,
        local_llm_base_url: baseUrl.trim(),
        local_llm_model: model.trim(),
        local_llm_api_key_input: apiKeyInput.trim() || undefined,
      };
    } else {
      next = {
        ...settings,
        local_asr_base_url: baseUrl.trim(),
        local_asr_model: model.trim(),
        local_asr_api_key_input: apiKeyInput.trim() || undefined,
      };
    }
    setSavingModal(true);
    try {
      const ok = await onCommitSettings(next, {
        successMessage: meta.savedMessage,
        errorMessage: t("settingsSub.models.modal.saveError", { title: meta.title }),
      });
      if (ok) setEditingEndpoint(null);
    } finally {
      setSavingModal(false);
    }
  };

  const submitDeeplxModal = async () => {
    if (!editingDeeplx || savingModal) return;
    const urls = parseDeeplxUrlsText(editingDeeplx.urlsText);
    const next: SettingsConfig = {
      ...settings,
      deeplx_urls: urls,
      deeplx_token_input: editingDeeplx.tokenInput.trim() || undefined,
    };
    setSavingModal(true);
    try {
      const ok = await onCommitSettings(next, {
        successMessage: t("settingsSub.models.free.deeplx.savedNotify"),
        errorMessage: t("settingsSub.models.free.deeplx.saveError"),
      });
      if (ok) setEditingDeeplx(null);
    } finally {
      setSavingModal(false);
    }
  };

  const handleTestConnectivity = async () => {
    const tier = modelTierTab;
    setTestingApi(true);
    try {
      const isLocal = tier === "local";
      const res = await testApiConnectivity({
        target_tier: tier,
        llm_base_url: isLocal ? settings.local_llm_base_url : settings.llm_base_url,
        llm_model: isLocal ? settings.local_llm_model : settings.llm_model,
        llm_api_key_input: null,
        asr_base_url: isLocal ? settings.local_asr_base_url : settings.asr_base_url,
        asr_model: isLocal ? settings.local_asr_model : settings.asr_model,
        asr_api_key_input: null,
      });
      setConnectivityByTier((prev) => ({ ...prev, [tier]: res }));
      if (isLocal) {
        if ((localLlmConfigured && res.llm_ok) || (localAsrConfigured && res.asr_ok)) {
          onPatchSettings((prev) => ({
            ...prev,
            ...(localLlmConfigured && res.llm_ok
              ? { local_llm_available: true, local_llm_last_error: undefined }
              : {}),
            ...(localAsrConfigured && res.asr_ok
              ? { local_asr_available: true, local_asr_last_error: undefined }
              : {}),
          }));
        }
      }
    } catch (err) {
      onNotify(
        t("settingsSub.models.connectivity.testFailed", {
          error: localizeBackendMessage(String(err), t),
        })
      );
    } finally {
      setTestingApi(false);
    }
  };

  const handleTestFreeServices = async () => {
    setTestingFree(true);
    try {
      const draft = buildTestFreeServicesDraft({
        deeplx_urls: settings.deeplx_urls,
        deeplx_token_input: undefined,
      });
      const res = await testFreeServices(draft);
      setFreeTestResult(res);
    } catch (err) {
      onNotify(
        t("settingsSub.models.free.testFailed", {
          error: localizeBackendMessage(String(err), t),
        })
      );
    } finally {
      setTestingFree(false);
    }
  };

  const handleDiscoverFreeLlm = async () => {
    setDiscoveringFree(true);
    try {
      const res = await discoverFreeLlmEndpoints();
      onPatchSettings((prev) => ({ ...prev, free_service_health: res.health }));
      const msg = res.not_modified
        ? t("settingsSub.models.free.discoverNotModified", {
            active: formatNumber(res.active_count),
          })
        : t("settingsSub.models.free.discoverResult", {
            candidates: formatNumber(res.candidates_found),
            probed: formatNumber(res.probed_count),
            active: formatNumber(res.active_count),
          });
      setFreeActionMessage(msg);
      onNotify(msg);
    } catch (err) {
      onNotify(
        t("settingsSub.models.free.discoverFailed", {
          error: localizeBackendMessage(String(err), t),
        })
      );
    } finally {
      setDiscoveringFree(false);
    }
  };

  const handleResetFreeCooldowns = async () => {
    setResettingFree(true);
    try {
      const health = await resetFreeServiceCooldowns();
      onPatchSettings((prev) => ({ ...prev, free_service_health: health }));
      const msg = t("settingsSub.models.free.resetSuccess");
      setFreeActionMessage(msg);
      onNotify(msg);
    } catch (err) {
      onNotify(
        t("settingsSub.models.free.resetFailed", {
          error: localizeBackendMessage(String(err), t),
        })
      );
    } finally {
      setResettingFree(false);
    }
  };

  return (
    <div className="space-y-5">
      <div className="flex flex-wrap items-start justify-between gap-3">
        <div className="min-w-0 flex-1">
          <h2 className="text-[14px] font-semibold">{t("settingsSub.models.title")}</h2>
          <p className="mt-0.5 text-[12px]" style={{ color: "var(--ink-secondary)" }}>
            {t("settingsSub.models.subtitle")}
          </p>
        </div>
        <button
          type="button"
          disabled={testingApi}
          onClick={() => void handleTestConnectivity()}
          className="btn-base btn-secondary shrink-0"
        >
          <Activity size={12} />
          <span>
            {testingApi
              ? t("settingsSub.models.action.testing")
              : modelTierTab === "local"
                ? t("settingsSub.models.action.testLocal")
                : t("settingsSub.models.action.testConnectivity")}
          </span>
        </button>
      </div>

      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="segmented" role="tablist" aria-label={t("settingsSub.models.tier.ariaLabel")}>
          <button
            type="button"
            role="tab"
            aria-selected={modelTierTab === "external"}
            onClick={() => setModelTierTab("external")}
            className="segmented-item"
          >
            {t("settingsSub.models.tier.external")}
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={modelTierTab === "local"}
            onClick={() => setModelTierTab("local")}
            className="segmented-item"
          >
            {t("settingsSub.models.tier.local")}
          </button>
        </div>
        <span className="text-[11.5px]" style={{ color: "var(--ink-muted)" }}>
          {modelTierTab === "external"
            ? t("settingsSub.models.tier.externalHint")
            : t("settingsSub.models.tier.localHint")}
        </span>
      </div>

      {connectivity && (
        <div
          className="selectable grid grid-cols-1 gap-2 rounded-[6px] border p-3 text-[12px] sm:grid-cols-3"
          style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
        >
          <div>
            <span
              className="font-semibold"
              style={{ color: connectivity.llm_ok ? "var(--success)" : "var(--danger)" }}
            >
              {modelTierTab === "local"
                ? connectivity.llm_ok
                  ? t("settingsSub.models.connectivity.localLlmOk")
                  : t("settingsSub.models.connectivity.localLlmFail")
                : connectivity.llm_ok
                  ? t("settingsSub.models.connectivity.llmOk")
                  : t("settingsSub.models.connectivity.llmFail")}
            </span>
            {connectivity.llm_latency_ms !== null && (
              <span className="ml-1.5 tabular-nums">({connectivity.llm_latency_ms}ms)</span>
            )}
            <div style={{ color: "var(--ink-secondary)" }}>
              {localizeBackendMessage(connectivity.llm_message, t)}
            </div>
          </div>

          <div>
            <span
              className="font-semibold"
              style={{ color: connectivity.asr_ok ? "var(--success)" : "var(--warning)" }}
            >
              {modelTierTab === "local"
                ? connectivity.asr_ok
                  ? t("settingsSub.models.connectivity.localAsrOk")
                  : t("settingsSub.models.connectivity.localAsrNotReady")
                : connectivity.asr_ok
                  ? t("settingsSub.models.connectivity.asrOk")
                  : t("settingsSub.models.connectivity.asrNotReady")}
            </span>
            {connectivity.asr_latency_ms !== null && (
              <span className="ml-1.5 tabular-nums">({connectivity.asr_latency_ms}ms)</span>
            )}
            <div style={{ color: "var(--ink-secondary)" }}>
              {localizeBackendMessage(connectivity.asr_message, t)}
            </div>
          </div>

          <div>
            <span
              className="font-semibold"
              style={{ color: connectivity.embedder_ok ? "var(--success)" : "var(--danger)" }}
            >
              {connectivity.embedder_ok
                ? t("settingsSub.models.connectivity.embedderOk")
                : t("settingsSub.models.connectivity.embedderError")}
            </span>
            {connectivity.embedder_latency_ms !== null && (
              <span className="ml-1.5 tabular-nums">({connectivity.embedder_latency_ms}ms)</span>
            )}
            <div style={{ color: "var(--ink-secondary)" }}>
              {localizeBackendMessage(connectivity.embedder_message, t)}
            </div>
          </div>
        </div>
      )}

      {modelTierTab === "external" ? (
        <>
          <section
            className="space-y-2.5 rounded-[6px] border p-4"
            style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
          >
            <div className="flex flex-wrap items-center justify-between gap-2">
              <h3 className="text-[13px] font-semibold">{t("settingsSub.models.card.llmTitle")}</h3>
              <button
                type="button"
                onClick={() => openEndpointModal("external_llm")}
                className="btn-base btn-secondary btn-sm"
              >
                <Pencil size={11} />
                <span>{t("settingsSub.models.card.edit")}</span>
              </button>
            </div>
            <div className="grid grid-cols-1 gap-2 text-[12px] sm:grid-cols-3">
              <div className="min-w-0">
                <div className="text-[11px]" style={{ color: "var(--ink-muted)" }}>Base URL</div>
                <div className="selectable mt-0.5 truncate font-mono" title={settings.llm_base_url}>
                  {settings.llm_base_url || t("settingsSub.models.card.unconfigured")}
                </div>
              </div>
              <div className="min-w-0">
                <div className="text-[11px]" style={{ color: "var(--ink-muted)" }}>
                  {t("settingsSub.models.endpoint.modelLabel")}
                </div>
                <div className="selectable mt-0.5 truncate font-mono" title={settings.llm_model}>
                  {settings.llm_model || DEFAULT_OPENROUTER_LLM_MODEL}
                </div>
              </div>
              <div className="min-w-0">
                <div className="text-[11px]" style={{ color: "var(--ink-muted)" }}>LLM API Key</div>
                <div
                  className="mt-0.5 inline-flex items-center gap-1"
                  style={{ color: settings.llm_api_key_configured ? "var(--success)" : "var(--ink-muted)" }}
                >
                  <KeyRound size={11} />
                  <span>
                    {settings.llm_api_key_configured
                      ? t("settingsSub.models.card.encryptedSaved")
                      : t("settingsSub.models.card.unconfigured")}
                  </span>
                </div>
              </div>
            </div>
          </section>

          <section
            className="space-y-2.5 rounded-[6px] border p-4"
            style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
          >
            <div className="flex flex-wrap items-center justify-between gap-2">
              <h3 className="text-[13px] font-semibold">{t("settingsSub.models.card.asrTitle")}</h3>
              <button
                type="button"
                onClick={() => openEndpointModal("external_asr")}
                className="btn-base btn-secondary btn-sm"
              >
                <Pencil size={11} />
                <span>{t("settingsSub.models.card.edit")}</span>
              </button>
            </div>
            <div className="grid grid-cols-1 gap-2 text-[12px] sm:grid-cols-3">
              <div className="min-w-0">
                <div className="text-[11px]" style={{ color: "var(--ink-muted)" }}>ASR Base URL</div>
                <div className="selectable mt-0.5 truncate font-mono" title={settings.asr_base_url}>
                  {settings.asr_base_url || DEFAULT_OPENROUTER_BASE_URL}
                </div>
              </div>
              <div className="min-w-0">
                <div className="text-[11px]" style={{ color: "var(--ink-muted)" }}>
                  {t("settingsSub.models.endpoint.asrModelLabel")}
                </div>
                <div className="selectable mt-0.5 truncate font-mono" title={settings.asr_model}>
                  {settings.asr_model || DEFAULT_OPENROUTER_ASR_MODEL}
                </div>
              </div>
              <div className="min-w-0">
                <div className="text-[11px]" style={{ color: "var(--ink-muted)" }}>OpenRouter ASR Key</div>
                <div
                  className="mt-0.5 inline-flex items-center gap-1"
                  style={{ color: settings.asr_api_key_configured ? "var(--success)" : "var(--ink-muted)" }}
                >
                  <KeyRound size={11} />
                  <span>
                    {settings.asr_api_key_configured
                      ? t("settingsSub.models.card.encryptedSaved")
                      : t("settingsSub.models.card.asrKeyAutoReuse")}
                  </span>
                </div>
              </div>
            </div>
          </section>
        </>
      ) : (
        <>
          <section
            className="space-y-2.5 rounded-[6px] border p-4"
            style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
          >
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div className="flex flex-wrap items-center gap-2">
                <h3 className="text-[13px] font-semibold">{t("settingsSub.models.card.llmTitle")}</h3>
                {renderLocalModelStatusBadge(
                  localLlmConfigured,
                  settings.local_llm_available,
                  t,
                  settings.local_llm_last_error
                )}
              </div>
              <button
                type="button"
                onClick={() => openEndpointModal("local_llm")}
                className="btn-base btn-secondary btn-sm"
              >
                <Pencil size={11} />
                <span>{t("settingsSub.models.card.edit")}</span>
              </button>
            </div>
            <div className="grid grid-cols-1 gap-2 text-[12px] sm:grid-cols-3">
              <div className="min-w-0">
                <div className="text-[11px]" style={{ color: "var(--ink-muted)" }}>Base URL</div>
                <div className="selectable mt-0.5 truncate font-mono" title={settings.local_llm_base_url}>
                  {settings.local_llm_base_url || t("settingsSub.models.localStatus.unconfigured")}
                </div>
              </div>
              <div className="min-w-0">
                <div className="text-[11px]" style={{ color: "var(--ink-muted)" }}>
                  {t("settingsSub.models.endpoint.modelLabel")}
                </div>
                <div className="selectable mt-0.5 truncate font-mono" title={settings.local_llm_model}>
                  {settings.local_llm_model || t("settingsSub.models.card.unconfigured")}
                </div>
              </div>
              <div className="min-w-0">
                <div className="text-[11px]" style={{ color: "var(--ink-muted)" }}>
                  {t("settingsSub.models.endpoint.localLlmKeyLabel")}
                </div>
                <div
                  className="mt-0.5 inline-flex items-center gap-1"
                  style={{ color: settings.local_llm_api_key_configured ? "var(--success)" : "var(--ink-muted)" }}
                >
                  <KeyRound size={11} />
                  <span>
                    {settings.local_llm_api_key_configured
                      ? t("settingsSub.models.card.encryptedSaved")
                      : t("settingsSub.models.card.localKeyOptional")}
                  </span>
                </div>
              </div>
            </div>
            {renderLocalModelError(
              localLlmConfigured,
              settings.local_llm_available,
              t,
              settings.local_llm_last_error
            )}
          </section>

          <section
            className="space-y-2.5 rounded-[6px] border p-4"
            style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
          >
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div className="flex flex-wrap items-center gap-2">
                <h3 className="text-[13px] font-semibold">{t("settingsSub.models.card.asrTitle")}</h3>
                {renderLocalModelStatusBadge(
                  localAsrConfigured,
                  settings.local_asr_available,
                  t,
                  settings.local_asr_last_error
                )}
              </div>
              <button
                type="button"
                onClick={() => openEndpointModal("local_asr")}
                className="btn-base btn-secondary btn-sm"
              >
                <Pencil size={11} />
                <span>{t("settingsSub.models.card.edit")}</span>
              </button>
            </div>
            <div className="grid grid-cols-1 gap-2 text-[12px] sm:grid-cols-3">
              <div className="min-w-0">
                <div className="text-[11px]" style={{ color: "var(--ink-muted)" }}>ASR Base URL</div>
                <div className="selectable mt-0.5 truncate font-mono" title={settings.local_asr_base_url}>
                  {settings.local_asr_base_url || t("settingsSub.models.localStatus.unconfigured")}
                </div>
              </div>
              <div className="min-w-0">
                <div className="text-[11px]" style={{ color: "var(--ink-muted)" }}>
                  {t("settingsSub.models.endpoint.asrModelLabel")}
                </div>
                <div className="selectable mt-0.5 truncate font-mono" title={settings.local_asr_model}>
                  {settings.local_asr_model || t("settingsSub.models.card.unconfigured")}
                </div>
              </div>
              <div className="min-w-0">
                <div className="text-[11px]" style={{ color: "var(--ink-muted)" }}>
                  {t("settingsSub.models.endpoint.localAsrKeyLabel")}
                </div>
                <div
                  className="mt-0.5 inline-flex items-center gap-1"
                  style={{ color: settings.local_asr_api_key_configured ? "var(--success)" : "var(--ink-muted)" }}
                >
                  <KeyRound size={11} />
                  <span>
                    {settings.local_asr_api_key_configured
                      ? t("settingsSub.models.card.encryptedSaved")
                      : t("settingsSub.models.card.localKeyOptional")}
                  </span>
                </div>
              </div>
            </div>
            {renderLocalModelError(
              localAsrConfigured,
              settings.local_asr_available,
              t,
              settings.local_asr_last_error
            )}
          </section>
        </>
      )}


      <LocalEncoderCard connectivity={connectivity} />

      <FreeServicesCard
        settings={settings}
        deeplxUrls={settings.deeplx_urls}
        deeplxTokenConfigured={settings.deeplx_token_configured}
        freeHealth={freeHealth}
        freeBusy={freeBusy}
        testingFree={testingFree}
        discoveringFree={discoveringFree}
        resettingFree={resettingFree}
        freeActionMessage={freeActionMessage}
        freeTestResult={freeTestResult}
        onCommitSettings={onCommitSettings}
        onEditDeeplx={() =>
          setEditingDeeplx({
            urlsText: settings.deeplx_urls.join("\n"),
            tokenInput: "",
          })
        }
        onDiscoverFreeLlm={() => void handleDiscoverFreeLlm()}
        onTestFreeServices={() => void handleTestFreeServices()}
        onResetFreeCooldowns={() => void handleResetFreeCooldowns()}
      />

      <EndpointEditModals
        editingEndpoint={editingEndpoint}
        editingDeeplx={editingDeeplx}
        deeplxTokenConfigured={settings.deeplx_token_configured}
        savingModal={savingModal}
        getSlotSavedState={getSlotSavedState}
        onChangeEndpoint={setEditingEndpoint}
        onChangeDeeplx={setEditingDeeplx}
        onSubmitEndpoint={() => void submitEndpointModal()}
        onSubmitDeeplx={() => void submitDeeplxModal()}
      />
    </div>
  );
}

import { useState } from "react";
import {
  Activity,
  AlertTriangle,
  CheckCircle2,
  Cpu,
  KeyRound,
  Languages,
  Pencil,
  RefreshCw,
  RotateCcw,
} from "lucide-react";
import { localizeBackendMessage, type TranslateFn, useI18n } from "../../i18n";
import { Modal } from "../../components/Modal";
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
  hasUrlOriginChanged,
  parseDeeplxUrlsText,
} from "./settingsState";

const DEFAULT_OPENROUTER_BASE_URL = "https://openrouter.ai/api/v1";
const DEFAULT_OPENROUTER_LLM_MODEL = "qwen/qwen4-35b-a3b:floor";
const DEFAULT_OPENROUTER_ASR_MODEL = "cohere/transcribe-2-nano:floor";

type EndpointSlot = "external_llm" | "external_asr" | "local_llm" | "local_asr";

interface EndpointEditDraft {
  slot: EndpointSlot;
  baseUrl: string;
  model: string;
  apiKeyInput: string;
}

interface DeeplxEditDraft {
  urlsText: string;
  tokenInput: string;
}

function getEndpointMeta(t: TranslateFn): Record<
  EndpointSlot,
  {
    title: string;
    urlLabel: string;
    modelLabel: string;
    keyLabel: string;
    urlPlaceholder: string;
    modelPlaceholder: string;
    keyPlaceholder: string;
    unconfiguredKeyHint: string;
    savedMessage: string;
  }
> {
  return {
    external_llm: {
      title: t("settingsSub.models.endpoint.externalLlm.title"),
      urlLabel: "Base URL",
      modelLabel: t("settingsSub.models.endpoint.modelLabel"),
      keyLabel: "LLM API Key",
      urlPlaceholder: DEFAULT_OPENROUTER_BASE_URL,
      modelPlaceholder: DEFAULT_OPENROUTER_LLM_MODEL,
      keyPlaceholder: t("settingsSub.models.endpoint.externalLlm.keyPlaceholder"),
      unconfiguredKeyHint: t("settingsSub.models.card.unconfigured"),
      savedMessage: t("settingsSub.models.endpoint.externalLlm.savedMessage"),
    },
    external_asr: {
      title: t("settingsSub.models.endpoint.externalAsr.title"),
      urlLabel: "ASR Base URL",
      modelLabel: t("settingsSub.models.endpoint.asrModelLabel"),
      keyLabel: "OpenRouter ASR API Key",
      urlPlaceholder: DEFAULT_OPENROUTER_BASE_URL,
      modelPlaceholder: DEFAULT_OPENROUTER_ASR_MODEL,
      keyPlaceholder: t("settingsSub.models.endpoint.externalAsr.keyPlaceholder"),
      unconfiguredKeyHint: t("settingsSub.models.endpoint.externalAsr.unconfiguredKeyHint"),
      savedMessage: t("settingsSub.models.endpoint.externalAsr.savedMessage"),
    },
    local_llm: {
      title: t("settingsSub.models.endpoint.localLlm.title"),
      urlLabel: "Base URL",
      modelLabel: t("settingsSub.models.endpoint.modelLabel"),
      keyLabel: t("settingsSub.models.endpoint.localLlmKeyLabel"),
      urlPlaceholder: t("settingsSub.models.endpoint.localLlm.urlPlaceholder"),
      modelPlaceholder: t("settingsSub.models.endpoint.localLlm.modelPlaceholder"),
      keyPlaceholder: t("settingsSub.models.endpoint.localLlm.keyPlaceholder"),
      unconfiguredKeyHint: t("settingsSub.models.endpoint.localLlm.unconfiguredKeyHint"),
      savedMessage: t("settingsSub.models.endpoint.localLlm.savedMessage"),
    },
    local_asr: {
      title: t("settingsSub.models.endpoint.localAsr.title"),
      urlLabel: "ASR Base URL",
      modelLabel: t("settingsSub.models.endpoint.asrModelLabel"),
      keyLabel: t("settingsSub.models.endpoint.localAsrKeyLabel"),
      urlPlaceholder: t("settingsSub.models.endpoint.localAsr.urlPlaceholder"),
      modelPlaceholder: t("settingsSub.models.endpoint.localAsr.modelPlaceholder"),
      keyPlaceholder: t("settingsSub.models.endpoint.localAsr.keyPlaceholder"),
      unconfiguredKeyHint: t("settingsSub.models.endpoint.localAsr.unconfiguredKeyHint"),
      savedMessage: t("settingsSub.models.endpoint.localAsr.savedMessage"),
    },
  };
}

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

      {/* Built-in local blink vector encoder health card */}
      <section
        className="space-y-2 rounded-[6px] border p-4"
        style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
      >
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div className="flex items-center gap-1.5">
            <Cpu size={14} style={{ color: "var(--accent)" }} />
            <h3 className="text-[13px] font-semibold">
              {t("settingsSub.models.embedder.title")}
            </h3>
          </div>
          {connectivity && (
            <span
              className="inline-flex items-center gap-1 rounded-[4px] border px-2 py-0.5 text-[11px] font-medium tabular-nums"
              style={{
                borderColor: connectivity.embedder_ok ? "var(--success)" : "var(--danger)",
                backgroundColor: connectivity.embedder_ok
                  ? "var(--success-soft)"
                  : "var(--danger-soft)",
                color: connectivity.embedder_ok ? "var(--success)" : "var(--danger)",
              }}
            >
              {connectivity.embedder_ok ? <CheckCircle2 size={11} /> : <AlertTriangle size={11} />}
              <span>
                {connectivity.embedder_ok
                  ? t("settingsSub.models.embedder.ready")
                  : t("settingsSub.models.embedder.error")}
                {connectivity.embedder_latency_ms !== null
                  ? ` · ${connectivity.embedder_latency_ms}ms`
                  : ""}
              </span>
            </span>
          )}
        </div>
        <p className="text-[12px] leading-relaxed" style={{ color: "var(--ink-secondary)" }}>
          {t("settingsSub.models.embedder.descPrefix")}
          <code className="font-mono text-[11.5px]">blink-multilingual-64M-int8</code>
          {t("settingsSub.models.embedder.descMid")}
          <strong>{t("shell.pipeline.stage.vector_prefilter")}</strong>
          {t("settingsSub.models.embedder.descSuffix")}
        </p>
        {connectivity && (
          <div
            className="selectable rounded-[4px] border px-2.5 py-1.5 font-mono text-[11.5px]"
            style={{
              borderColor: "var(--border)",
              backgroundColor: "var(--bg-surface)",
              color: "var(--ink-secondary)",
            }}
          >
            {localizeBackendMessage(connectivity.embedder_message, t)}
          </div>
        )}
      </section>

      {/* Built-in free translation & free LLM fallback card */}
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
              onClick={() =>
                setEditingDeeplx({
                  urlsText: settings.deeplx_urls.join("\n"),
                  tokenInput: "",
                })
              }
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
              <div className="selectable mt-0.5 truncate font-mono" title={settings.deeplx_urls.join(", ")}>
                {settings.deeplx_urls.length > 0
                  ? settings.deeplx_urls.join(" , ")
                  : t("settingsSub.models.free.deeplx.unconfigured")}
              </div>
            </div>
            <div className="min-w-0">
              <div className="text-[11px]" style={{ color: "var(--ink-muted)" }}>DeepLX Token</div>
              <div
                className="mt-0.5 inline-flex items-center gap-1"
                style={{ color: settings.deeplx_token_configured ? "var(--success)" : "var(--ink-muted)" }}
              >
                <KeyRound size={11} />
                <span>
                  {settings.deeplx_token_configured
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
            onClick={() => void handleTestFreeServices()}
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
            onClick={() => void handleDiscoverFreeLlm()}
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
            onClick={() => void handleResetFreeCooldowns()}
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

      {/* Model Endpoint Edit Confirmation Modal */}
      {editingEndpoint && (() => {
        const meta = endpointMeta[editingEndpoint.slot];
        const savedSlot = getSlotSavedState(editingEndpoint.slot);
        const willDropKey =
          savedSlot.keyConfigured &&
          !editingEndpoint.apiKeyInput.trim() &&
          hasUrlOriginChanged(savedSlot.baseUrl, editingEndpoint.baseUrl);
        return (
          <Modal
            labelledBy="endpoint-config-modal-title"
            dismissOnBackdrop
            onDismiss={() => {
              if (!savingModal) setEditingEndpoint(null);
            }}
          >
            <form
              onSubmit={(e) => {
                e.preventDefault();
                void submitEndpointModal();
              }}
              className="w-full max-w-[500px] rounded-[8px] border p-4 shadow-lg"
              style={{ backgroundColor: "var(--bg-surface)", borderColor: "var(--border-strong)" }}
            >
              <h2 id="endpoint-config-modal-title" className="mb-3 text-[14px] font-semibold">
                {t("settingsSub.models.modal.editTitle", { title: meta.title })}
              </h2>
              <div className="space-y-3 text-[12px]">
                <label className="block">
                  {meta.urlLabel}
                  <input
                    type="text"
                    autoFocus
                    disabled={savingModal}
                    value={editingEndpoint.baseUrl}
                    onChange={(e) =>
                      setEditingEndpoint((prev) =>
                        prev ? { ...prev, baseUrl: e.target.value } : prev
                      )
                    }
                    spellCheck={false}
                    placeholder={meta.urlPlaceholder}
                    className="input-desktop mt-1 w-full font-mono text-[12px]"
                  />
                </label>
                <label className="block">
                  {meta.modelLabel}
                  <input
                    type="text"
                    disabled={savingModal}
                    value={editingEndpoint.model}
                    onChange={(e) =>
                      setEditingEndpoint((prev) =>
                        prev ? { ...prev, model: e.target.value } : prev
                      )
                    }
                    spellCheck={false}
                    placeholder={meta.modelPlaceholder}
                    className="input-desktop mt-1 w-full font-mono text-[12px]"
                  />
                </label>
                <label className="block">
                  <span className="flex items-center gap-1.5">
                    <KeyRound size={12} />
                    <span>
                      {t("settingsSub.models.modal.keyLabelWithHint", {
                        label: meta.keyLabel,
                        hint: savedSlot.keyConfigured
                          ? t("settingsSub.models.modal.keySavedHint")
                          : meta.unconfiguredKeyHint,
                      })}
                    </span>
                  </span>
                  <input
                    type="password"
                    disabled={savingModal}
                    value={editingEndpoint.apiKeyInput}
                    onChange={(e) =>
                      setEditingEndpoint((prev) =>
                        prev ? { ...prev, apiKeyInput: e.target.value } : prev
                      )
                    }
                    autoComplete="off"
                    placeholder={meta.keyPlaceholder}
                    className="input-desktop mt-1 w-full font-mono text-[12px]"
                  />
                </label>
                {willDropKey && (
                  <div
                    className="flex items-start gap-2 rounded-[5px] border px-2.5 py-2 text-[11.5px]"
                    style={{
                      borderColor: "var(--warning)",
                      backgroundColor: "var(--warning-soft)",
                      color: "var(--warning)",
                    }}
                  >
                    <AlertTriangle size={13} className="mt-0.5 shrink-0" />
                    <span>{t("settingsSub.models.modal.originChangedWarning")}</span>
                  </div>
                )}
              </div>
              <div className="mt-4 flex items-center justify-end gap-2">
                <button
                  type="button"
                  disabled={savingModal}
                  onClick={() => setEditingEndpoint(null)}
                  className="btn-base btn-secondary btn-sm"
                >
                  {t("common.cancel")}
                </button>
                <button
                  type="submit"
                  disabled={savingModal}
                  className="btn-base btn-primary btn-sm"
                >
                  {savingModal
                    ? t("settingsSub.models.modal.saving")
                    : t("settingsSub.models.modal.confirmSave")}
                </button>
              </div>
            </form>
          </Modal>
        );
      })()}

      {/* DeepLX Edit Confirmation Modal */}
      {editingDeeplx && (
        <Modal
          labelledBy="deeplx-config-modal-title"
          dismissOnBackdrop
          onDismiss={() => {
            if (!savingModal) setEditingDeeplx(null);
          }}
        >
          <form
            onSubmit={(e) => {
              e.preventDefault();
              void submitDeeplxModal();
            }}
            className="w-full max-w-[500px] rounded-[8px] border p-4 shadow-lg"
            style={{ backgroundColor: "var(--bg-surface)", borderColor: "var(--border-strong)" }}
          >
            <h2 id="deeplx-config-modal-title" className="mb-3 text-[14px] font-semibold">
              {t("settingsSub.models.deeplxModal.title")}
            </h2>
            <div className="space-y-3 text-[12px]">
              <label className="block">
                {t("settingsSub.models.deeplxModal.urlsLabel")}
                <textarea
                  rows={3}
                  autoFocus
                  disabled={savingModal}
                  value={editingDeeplx.urlsText}
                  onChange={(e) =>
                    setEditingDeeplx((prev) =>
                      prev ? { ...prev, urlsText: e.target.value } : prev
                    )
                  }
                  spellCheck={false}
                  placeholder="https://deeplx.example.com/translate"
                  className="textarea-desktop mt-1 w-full font-mono text-[12px]"
                />
              </label>
              <label className="block">
                <span className="flex items-center gap-1.5">
                  <KeyRound size={12} />
                  <span>
                    {t("settingsSub.models.modal.keyLabelWithHint", {
                      label: "DeepLX Token",
                      hint: settings.deeplx_token_configured
                        ? t("settingsSub.models.modal.keySavedHint")
                        : t("settingsSub.models.deeplxModal.tokenHintUnconfigured"),
                    })}
                  </span>
                </span>
                <input
                  type="password"
                  disabled={savingModal}
                  value={editingDeeplx.tokenInput}
                  onChange={(e) =>
                    setEditingDeeplx((prev) =>
                      prev ? { ...prev, tokenInput: e.target.value } : prev
                    )
                  }
                  autoComplete="off"
                  placeholder={t("settingsSub.models.deeplxModal.tokenPlaceholder")}
                  className="input-desktop mt-1 w-full font-mono text-[12px]"
                />
              </label>
            </div>
            <div className="mt-4 flex items-center justify-end gap-2">
              <button
                type="button"
                disabled={savingModal}
                onClick={() => setEditingDeeplx(null)}
                className="btn-base btn-secondary btn-sm"
              >
                {t("common.cancel")}
              </button>
              <button
                type="submit"
                disabled={savingModal}
                className="btn-base btn-primary btn-sm"
              >
                {savingModal
                  ? t("settingsSub.models.modal.saving")
                  : t("settingsSub.models.modal.confirmSave")}
              </button>
            </div>
          </form>
        </Modal>
      )}
    </div>
  );
}

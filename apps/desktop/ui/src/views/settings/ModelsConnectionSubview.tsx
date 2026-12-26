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

const ENDPOINT_META: Record<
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
> = {
  external_llm: {
    title: "外部主推理模型（LLM）",
    urlLabel: "Base URL",
    modelLabel: "模型 ID",
    keyLabel: "LLM API Key",
    urlPlaceholder: DEFAULT_OPENROUTER_BASE_URL,
    modelPlaceholder: DEFAULT_OPENROUTER_LLM_MODEL,
    keyPlaceholder: "输入 LLM 独立密钥以更新本地加密配置…",
    unconfiguredKeyHint: "未配置",
    savedMessage: "已保存外部主推理模型配置",
  },
  external_asr: {
    title: "外部语音转写（ASR）",
    urlLabel: "ASR Base URL",
    modelLabel: "ASR 模型 ID",
    keyLabel: "OpenRouter ASR API Key",
    urlPlaceholder: DEFAULT_OPENROUTER_BASE_URL,
    modelPlaceholder: DEFAULT_OPENROUTER_ASR_MODEL,
    keyPlaceholder: "输入 OpenRouter ASR 密钥以更新本地加密配置…",
    unconfiguredKeyHint: "未配置，主模型使用 OpenRouter 时自动复用",
    savedMessage: "已保存外部语音转写配置",
  },
  local_llm: {
    title: "本地主推理模型（LLM）",
    urlLabel: "Base URL",
    modelLabel: "模型 ID",
    keyLabel: "本地 LLM API Key",
    urlPlaceholder: "http://127.0.0.1:11434/v1（留空使用外部模型）",
    modelPlaceholder: "例如 qwen3:14b（留空使用外部模型）",
    keyPlaceholder: "输入本地 LLM 密钥以更新本地加密配置…",
    unconfiguredKeyHint: "未配置，本地服务无需鉴权时可留空",
    savedMessage: "已保存本地主推理模型配置",
  },
  local_asr: {
    title: "本地语音转写（ASR）",
    urlLabel: "ASR Base URL",
    modelLabel: "ASR 模型 ID",
    keyLabel: "本地 ASR API Key",
    urlPlaceholder: "http://127.0.0.1:8080/v1（留空使用外部模型）",
    modelPlaceholder: "例如 whisper-large-v3-turbo（留空使用外部模型）",
    keyPlaceholder: "输入本地 ASR 密钥以更新本地加密配置…",
    unconfiguredKeyHint: "未配置，本地服务无需鉴权时可留空",
    savedMessage: "已保存本地语音转写配置",
  },
};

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
        未配置（使用外部模型）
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
        <span>优先服务中</span>
      </span>
    );
  }
  return (
    <span
      className="inline-flex shrink-0 items-center gap-1 rounded-[4px] border px-2 py-0.5 text-[11px] font-medium"
      title={lastError ?? undefined}
      style={{
        borderColor: "var(--warning)",
        backgroundColor: "var(--warning-soft)",
        color: "var(--warning)",
      }}
    >
      <AlertTriangle size={11} />
      <span>不可用（已回退外部模型 · 每 5 分钟自动重连）</span>
    </span>
  );
}

function renderLocalModelError(
  configured: boolean,
  available: boolean,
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
      最近失败原因：{lastError}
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
        {loadingSettings ? "正在读取模型接口配置…" : "暂未读取到配置"}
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
    const meta = ENDPOINT_META[slot];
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
        errorMessage: `保存${meta.title}失败`,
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
        successMessage: "已保存自建 DeepLX 配置",
        errorMessage: "保存自建 DeepLX 配置失败",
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
      onNotify(`连通性测试失败：${String(err)}`);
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
      onNotify(`免费服务探测失败：${String(err)}`);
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
        ? `端点清单未变更（活跃 ${res.active_count} 个）`
        : `发现 ${res.candidates_found} 个候选，探针 ${res.probed_count} 个，活跃 ${res.active_count} 个`;
      setFreeActionMessage(msg);
      onNotify(msg);
    } catch (err) {
      onNotify(`发现免费端点失败：${String(err)}`);
    } finally {
      setDiscoveringFree(false);
    }
  };

  const handleResetFreeCooldowns = async () => {
    setResettingFree(true);
    try {
      const health = await resetFreeServiceCooldowns();
      onPatchSettings((prev) => ({ ...prev, free_service_health: health }));
      const msg = "已重置免费服务冷却状态";
      setFreeActionMessage(msg);
      onNotify(msg);
    } catch (err) {
      onNotify(`重置冷却失败：${String(err)}`);
    } finally {
      setResettingFree(false);
    }
  };

  return (
    <div className="space-y-5">
      <div className="flex flex-wrap items-start justify-between gap-3">
        <div className="min-w-0 flex-1">
          <h2 className="text-[14px] font-semibold">模型与连接</h2>
          <p className="mt-0.5 text-[12px]" style={{ color: "var(--ink-secondary)" }}>
            优先调用已配置的本地模型；未配置或不可用时自动无缝回退至外部模型，后台每 5 分钟独立探测（API Key 以 AES-256-GCM 加密保存在本地 config/secrets.enc）。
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
            {testingApi ? "探测中…" : modelTierTab === "local" ? "测试本地模型" : "测试连通性"}
          </span>
        </button>
      </div>

      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="segmented" role="tablist" aria-label="模型配置层级">
          <button
            type="button"
            role="tab"
            aria-selected={modelTierTab === "external"}
            onClick={() => setModelTierTab("external")}
            className="segmented-item"
          >
            外部模型
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={modelTierTab === "local"}
            onClick={() => setModelTierTab("local")}
            className="segmented-item"
          >
            本地模型
          </button>
        </div>
        <span className="text-[11.5px]" style={{ color: "var(--ink-muted)" }}>
          {modelTierTab === "external"
            ? "Fallback 兜底：本地模型未配置或不可用时自动启用"
            : "优先调用：留空的类别将自动使用「外部模型」对应配置"}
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
              {modelTierTab === "local" ? "本地主推理模型" : "主推理模型"}{" "}
              {connectivity.llm_ok ? "正常" : "失败"}
            </span>
            {connectivity.llm_latency_ms !== null && (
              <span className="ml-1.5 tabular-nums">({connectivity.llm_latency_ms}ms)</span>
            )}
            <div style={{ color: "var(--ink-secondary)" }}>{connectivity.llm_message}</div>
          </div>

          <div>
            <span
              className="font-semibold"
              style={{ color: connectivity.asr_ok ? "var(--success)" : "var(--warning)" }}
            >
              {modelTierTab === "local" ? "本地 ASR" : "语音转写 ASR"}{" "}
              {connectivity.asr_ok ? "正常" : "未就绪"}
            </span>
            {connectivity.asr_latency_ms !== null && (
              <span className="ml-1.5 tabular-nums">({connectivity.asr_latency_ms}ms)</span>
            )}
            <div style={{ color: "var(--ink-secondary)" }}>{connectivity.asr_message}</div>
          </div>

          <div>
            <span
              className="font-semibold"
              style={{ color: connectivity.embedder_ok ? "var(--success)" : "var(--danger)" }}
            >
              本地 blink 向量编码器 {connectivity.embedder_ok ? "正常" : "异常"}
            </span>
            {connectivity.embedder_latency_ms !== null && (
              <span className="ml-1.5 tabular-nums">({connectivity.embedder_latency_ms}ms)</span>
            )}
            <div style={{ color: "var(--ink-secondary)" }}>{connectivity.embedder_message}</div>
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
              <h3 className="text-[13px] font-semibold">主推理模型（LLM）</h3>
              <button
                type="button"
                onClick={() => openEndpointModal("external_llm")}
                className="btn-base btn-secondary btn-sm"
              >
                <Pencil size={11} />
                <span>修改配置</span>
              </button>
            </div>
            <div className="grid grid-cols-1 gap-2 text-[12px] sm:grid-cols-3">
              <div className="min-w-0">
                <div className="text-[11px]" style={{ color: "var(--ink-muted)" }}>Base URL</div>
                <div className="selectable mt-0.5 truncate font-mono" title={settings.llm_base_url}>
                  {settings.llm_base_url || "未配置"}
                </div>
              </div>
              <div className="min-w-0">
                <div className="text-[11px]" style={{ color: "var(--ink-muted)" }}>模型 ID</div>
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
                  <span>{settings.llm_api_key_configured ? "已加密保存" : "未配置"}</span>
                </div>
              </div>
            </div>
          </section>

          <section
            className="space-y-2.5 rounded-[6px] border p-4"
            style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
          >
            <div className="flex flex-wrap items-center justify-between gap-2">
              <h3 className="text-[13px] font-semibold">语音转写（ASR · YouTube 无字幕兜底）</h3>
              <button
                type="button"
                onClick={() => openEndpointModal("external_asr")}
                className="btn-base btn-secondary btn-sm"
              >
                <Pencil size={11} />
                <span>修改配置</span>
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
                <div className="text-[11px]" style={{ color: "var(--ink-muted)" }}>ASR 模型 ID</div>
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
                    {settings.asr_api_key_configured ? "已加密保存" : "未配置（主模型同源自动复用）"}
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
                <h3 className="text-[13px] font-semibold">主推理模型（LLM）</h3>
                {renderLocalModelStatusBadge(
                  localLlmConfigured,
                  settings.local_llm_available,
                  settings.local_llm_last_error
                )}
              </div>
              <button
                type="button"
                onClick={() => openEndpointModal("local_llm")}
                className="btn-base btn-secondary btn-sm"
              >
                <Pencil size={11} />
                <span>修改配置</span>
              </button>
            </div>
            <div className="grid grid-cols-1 gap-2 text-[12px] sm:grid-cols-3">
              <div className="min-w-0">
                <div className="text-[11px]" style={{ color: "var(--ink-muted)" }}>Base URL</div>
                <div className="selectable mt-0.5 truncate font-mono" title={settings.local_llm_base_url}>
                  {settings.local_llm_base_url || "未配置（使用外部模型）"}
                </div>
              </div>
              <div className="min-w-0">
                <div className="text-[11px]" style={{ color: "var(--ink-muted)" }}>模型 ID</div>
                <div className="selectable mt-0.5 truncate font-mono" title={settings.local_llm_model}>
                  {settings.local_llm_model || "未配置"}
                </div>
              </div>
              <div className="min-w-0">
                <div className="text-[11px]" style={{ color: "var(--ink-muted)" }}>本地 LLM API Key</div>
                <div
                  className="mt-0.5 inline-flex items-center gap-1"
                  style={{ color: settings.local_llm_api_key_configured ? "var(--success)" : "var(--ink-muted)" }}
                >
                  <KeyRound size={11} />
                  <span>{settings.local_llm_api_key_configured ? "已加密保存" : "未配置（无需鉴权可留空）"}</span>
                </div>
              </div>
            </div>
            {renderLocalModelError(
              localLlmConfigured,
              settings.local_llm_available,
              settings.local_llm_last_error
            )}
          </section>

          <section
            className="space-y-2.5 rounded-[6px] border p-4"
            style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
          >
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div className="flex flex-wrap items-center gap-2">
                <h3 className="text-[13px] font-semibold">语音转写（ASR · YouTube 无字幕兜底）</h3>
                {renderLocalModelStatusBadge(
                  localAsrConfigured,
                  settings.local_asr_available,
                  settings.local_asr_last_error
                )}
              </div>
              <button
                type="button"
                onClick={() => openEndpointModal("local_asr")}
                className="btn-base btn-secondary btn-sm"
              >
                <Pencil size={11} />
                <span>修改配置</span>
              </button>
            </div>
            <div className="grid grid-cols-1 gap-2 text-[12px] sm:grid-cols-3">
              <div className="min-w-0">
                <div className="text-[11px]" style={{ color: "var(--ink-muted)" }}>ASR Base URL</div>
                <div className="selectable mt-0.5 truncate font-mono" title={settings.local_asr_base_url}>
                  {settings.local_asr_base_url || "未配置（使用外部模型）"}
                </div>
              </div>
              <div className="min-w-0">
                <div className="text-[11px]" style={{ color: "var(--ink-muted)" }}>ASR 模型 ID</div>
                <div className="selectable mt-0.5 truncate font-mono" title={settings.local_asr_model}>
                  {settings.local_asr_model || "未配置"}
                </div>
              </div>
              <div className="min-w-0">
                <div className="text-[11px]" style={{ color: "var(--ink-muted)" }}>本地 ASR API Key</div>
                <div
                  className="mt-0.5 inline-flex items-center gap-1"
                  style={{ color: settings.local_asr_api_key_configured ? "var(--success)" : "var(--ink-muted)" }}
                >
                  <KeyRound size={11} />
                  <span>{settings.local_asr_api_key_configured ? "已加密保存" : "未配置（无需鉴权可留空）"}</span>
                </div>
              </div>
            </div>
            {renderLocalModelError(
              localAsrConfigured,
              settings.local_asr_available,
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
              本地 blink 向量编码器（内置 · 零外部配置）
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
                {connectivity.embedder_ok ? "就绪" : "异常"}
                {connectivity.embedder_latency_ms !== null
                  ? ` · ${connectivity.embedder_latency_ms}ms`
                  : ""}
              </span>
            </span>
          )}
        </div>
        <p className="text-[12px] leading-relaxed" style={{ color: "var(--ink-secondary)" }}>
          推荐系统统一使用内置{" "}
          <code className="font-mono text-[11.5px]">blink-multilingual-64M-int8</code>（256 维单位向量）常驻内存执行三层去重、
          <strong>向量初筛</strong>与本地兴趣模型训练，不再依赖任何外部 Embedding 或相关性评估端点。点击右上角「测试连通性」可探测加载状态与延迟。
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
            {connectivity.embedder_message}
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
            <h3 className="text-[13px] font-semibold">免费翻译与免费 LLM 兜底</h3>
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
              翻译 {freeHealth.free_translate_available_count} 可用
              {freeHealth.free_translate_cooling_count > 0
                ? ` · ${freeHealth.free_translate_cooling_count} 冷却`
                : ""}
            </span>
            <span
              className="inline-flex items-center gap-1 rounded-[4px] border px-1.5 py-0.5"
              style={{
                borderColor: "var(--border)",
                backgroundColor: "var(--bg-surface)",
                color: "var(--ink-secondary)",
              }}
            >
              LLM {freeHealth.free_llm_available_count} 可用
              {freeHealth.free_llm_cooling_count > 0
                ? ` · ${freeHealth.free_llm_cooling_count} 冷却`
                : ""}
            </span>
            <span
              className="inline-flex items-center gap-1 rounded-[4px] border px-1.5 py-0.5"
              style={{
                borderColor: "var(--border)",
                backgroundColor: "var(--bg-surface)",
                color: "var(--ink-secondary)",
              }}
            >
              已发现 {freeHealth.free_llm_discovered_count}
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
                DeepLX 已激活
              </span>
            )}
          </div>
        </div>

        <p className="text-[12px] leading-snug" style={{ color: "var(--ink-secondary)" }}>
          外文内容翻译默认优先走免注册免费翻译通道（仅在单块失败时回退主模型补译）。开启免费 LLM
          兜底后，未配置主模型或主模型故障时会将请求发送至第三方免注册供应商；自动发现端点仅用于公开外文翻译，不接收私有语料。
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
            <span>启用免费 LLM 兜底（未配置主模型或主模型故障时自动接管）</span>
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
            <span>启用端点自动发现（周期性探针验活公开免注册端点，仅用于公开外文翻译）</span>
          </label>
        </div>

        <div
          className="rounded-[5px] border px-3 py-2.5 text-[12px]"
          style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-surface)" }}
        >
          <div className="flex flex-wrap items-center justify-between gap-2">
            <span className="font-medium">自建 DeepLX（可选首层）</span>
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
              <span>配置 DeepLX</span>
            </button>
          </div>
          <div className="mt-1.5 grid grid-cols-1 gap-2 sm:grid-cols-2">
            <div className="min-w-0">
              <div className="text-[11px]" style={{ color: "var(--ink-muted)" }}>地址列表</div>
              <div className="selectable mt-0.5 truncate font-mono" title={settings.deeplx_urls.join(", ")}>
                {settings.deeplx_urls.length > 0
                  ? settings.deeplx_urls.join(" , ")
                  : "未配置（跳过首层）"}
              </div>
            </div>
            <div className="min-w-0">
              <div className="text-[11px]" style={{ color: "var(--ink-muted)" }}>DeepLX Token</div>
              <div
                className="mt-0.5 inline-flex items-center gap-1"
                style={{ color: settings.deeplx_token_configured ? "var(--success)" : "var(--ink-muted)" }}
              >
                <KeyRound size={11} />
                <span>{settings.deeplx_token_configured ? "已加密保存" : "未配置"}</span>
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
            <span>{testingFree ? "探测中…" : "测试免费服务"}</span>
          </button>
          <button
            type="button"
            disabled={freeBusy}
            onClick={() => void handleDiscoverFreeLlm()}
            className="btn-base btn-secondary btn-sm"
          >
            <RefreshCw size={12} className={discoveringFree ? "animate-spin" : ""} />
            <span>{discoveringFree ? "发现中…" : "立即发现端点"}</span>
          </button>
          <button
            type="button"
            disabled={freeBusy}
            onClick={() => void handleResetFreeCooldowns()}
            className="btn-base btn-secondary btn-sm"
          >
            <RotateCcw size={12} />
            <span>{resettingFree ? "重置中…" : "重置冷却"}</span>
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
                免费翻译 {freeTestResult.translate_ok ? "正常" : "失败"}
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
              <div style={{ color: "var(--ink-secondary)" }}>{freeTestResult.translate_message}</div>
            </div>
            <div>
              <span
                className="font-semibold"
                style={{ color: freeTestResult.llm_ok ? "var(--success)" : "var(--warning)" }}
              >
                免费 LLM {freeTestResult.llm_ok ? "正常" : "未就绪"}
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
              <div style={{ color: "var(--ink-secondary)" }}>{freeTestResult.llm_message}</div>
            </div>
          </div>
        )}
      </section>

      {/* Model Endpoint Edit Confirmation Modal */}
      {editingEndpoint && (() => {
        const meta = ENDPOINT_META[editingEndpoint.slot];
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
                修改 {meta.title}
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
                      {meta.keyLabel}（
                      {savedSlot.keyConfigured
                        ? "已加密保存，留空保持不变"
                        : meta.unconfiguredKeyHint}
                      ）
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
                    <span>检测到 Base URL 跨源变更且未填写新密钥，确认保存后将自动清除旧密钥。</span>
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
                  取消
                </button>
                <button
                  type="submit"
                  disabled={savingModal}
                  className="btn-base btn-primary btn-sm"
                >
                  {savingModal ? "保存中…" : "确认并保存"}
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
              配置自建 DeepLX
            </h2>
            <div className="space-y-3 text-[12px]">
              <label className="block">
                自建 DeepLX 地址（逗号或换行分隔，留空跳过首层）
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
                    DeepLX Token（
                    {settings.deeplx_token_configured
                      ? "已加密保存，留空保持不变"
                      : "可选，跨源变更地址时自动清除旧 Token"}
                    ）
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
                  placeholder="输入自建 DeepLX 访问令牌…"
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
                取消
              </button>
              <button
                type="submit"
                disabled={savingModal}
                className="btn-base btn-primary btn-sm"
              >
                {savingModal ? "保存中…" : "确认并保存"}
              </button>
            </div>
          </form>
        </Modal>
      )}
    </div>
  );
}

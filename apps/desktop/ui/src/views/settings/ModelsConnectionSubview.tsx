import { useState } from "react";
import { Activity, AlertTriangle, CheckCircle2, Cpu, KeyRound } from "lucide-react";
import { testApiConnectivity } from "../../lib/ipc";
import type { ApiConnectivityResult, SettingsConfig } from "../../lib/types";

const DEFAULT_OPENROUTER_BASE_URL = "https://openrouter.ai/api/v1";
const DEFAULT_OPENROUTER_LLM_MODEL = "qwen/qwen4-35b-a3b:floor";
const DEFAULT_OPENROUTER_ASR_MODEL = "cohere/transcribe-2-nano:floor";

interface ModelsConnectionSubviewProps {
  settings: SettingsConfig | null;
  loadingSettings: boolean;
  onEditSettings: (next: SettingsConfig) => void;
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
  onEditSettings,
  onPatchSettings,
  onNotify,
}: ModelsConnectionSubviewProps) {
  const [modelTierTab, setModelTierTab] = useState<"external" | "local">("external");
  const [testingApi, setTestingApi] = useState(false);
  const [connectivityByTier, setConnectivityByTier] = useState<{
    external: ApiConnectivityResult | null;
    local: ApiConnectivityResult | null;
  }>({ external: null, local: null });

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
  const localTranslateConfigured = Boolean(
    settings.local_translate_base_url.trim() && settings.local_translate_model.trim()
  );
  const localAsrConfigured = Boolean(
    settings.local_asr_base_url.trim() && settings.local_asr_model.trim()
  );

  const handleTestConnectivity = async () => {
    const tier = modelTierTab;
    setTestingApi(true);
    try {
      const isLocal = tier === "local";
      const res = await testApiConnectivity({
        target_tier: tier,
        llm_base_url: isLocal ? settings.local_llm_base_url : settings.llm_base_url,
        llm_model: isLocal ? settings.local_llm_model : settings.llm_model,
        llm_api_key_input: isLocal ? settings.local_llm_api_key_input : settings.llm_api_key_input,
        translate_base_url: isLocal
          ? settings.local_translate_base_url
          : settings.translate_base_url,
        translate_model: isLocal ? settings.local_translate_model : settings.translate_model,
        translate_api_key_input: isLocal
          ? settings.local_translate_api_key_input
          : settings.translate_api_key_input,
        asr_base_url: isLocal ? settings.local_asr_base_url : settings.asr_base_url,
        asr_model: isLocal ? settings.local_asr_model : settings.asr_model,
        asr_api_key_input: isLocal ? settings.local_asr_api_key_input : settings.asr_api_key_input,
      });
      setConnectivityByTier((prev) => ({ ...prev, [tier]: res }));
      if (isLocal) {
        if (
          (localLlmConfigured && res.llm_ok) ||
          (localTranslateConfigured && res.translate_ok) ||
          (localAsrConfigured && res.asr_ok)
        ) {
          onPatchSettings((prev) => ({
            ...prev,
            ...(localLlmConfigured && res.llm_ok
              ? { local_llm_available: true, local_llm_last_error: undefined }
              : {}),
            ...(localTranslateConfigured && res.translate_ok
              ? { local_translate_available: true, local_translate_last_error: undefined }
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
          className="selectable grid grid-cols-1 gap-2 rounded-[6px] border p-3 text-[12px] sm:grid-cols-2"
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
              style={{ color: connectivity.translate_ok ? "var(--success)" : "var(--danger)" }}
            >
              {modelTierTab === "local" ? "本地翻译模型" : "翻译模型"}{" "}
              {connectivity.translate_ok ? "正常" : "失败"}
            </span>
            {connectivity.translate_latency_ms !== null && (
              <span className="ml-1.5 tabular-nums">({connectivity.translate_latency_ms}ms)</span>
            )}
            <div style={{ color: "var(--ink-secondary)" }}>{connectivity.translate_message}</div>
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
            <h3 className="text-[13px] font-semibold">主推理模型（LLM）</h3>
            <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
              <label className="block text-[12px]">
                Base URL
                <input
                  type="text"
                  value={settings.llm_base_url}
                  onChange={(e) => onEditSettings({ ...settings, llm_base_url: e.target.value })}
                  spellCheck={false}
                  className="input-desktop mt-1 w-full font-mono text-[12px]"
                />
              </label>
              <label className="block text-[12px]">
                模型 ID
                <input
                  type="text"
                  value={settings.llm_model}
                  onChange={(e) => onEditSettings({ ...settings, llm_model: e.target.value })}
                  spellCheck={false}
                  placeholder={DEFAULT_OPENROUTER_LLM_MODEL}
                  className="input-desktop mt-1 w-full font-mono text-[12px]"
                />
              </label>
            </div>
            <label className="block text-[12px]">
              <span className="flex items-center gap-1.5">
                <KeyRound size={12} />
                <span>
                  LLM API Key（
                  {settings.llm_api_key_configured ? "已加密保存，留空保持不变" : "未配置"}）
                </span>
              </span>
              <input
                type="password"
                value={settings.llm_api_key_input ?? ""}
                onChange={(e) =>
                  onEditSettings({ ...settings, llm_api_key_input: e.target.value })
                }
                autoComplete="off"
                placeholder="输入 LLM 独立密钥以更新本地加密配置…"
                className="input-desktop mt-1 w-full font-mono text-[12px]"
              />
            </label>
          </section>

          <section
            className="space-y-2.5 rounded-[6px] border p-4"
            style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
          >
            <h3 className="text-[13px] font-semibold">翻译模型</h3>
            <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
              <label className="block text-[12px]">
                Base URL
                <input
                  type="text"
                  value={settings.translate_base_url}
                  onChange={(e) =>
                    onEditSettings({ ...settings, translate_base_url: e.target.value })
                  }
                  spellCheck={false}
                  className="input-desktop mt-1 w-full font-mono text-[12px]"
                />
              </label>
              <label className="block text-[12px]">
                模型 ID
                <input
                  type="text"
                  value={settings.translate_model}
                  onChange={(e) =>
                    onEditSettings({ ...settings, translate_model: e.target.value })
                  }
                  spellCheck={false}
                  placeholder={DEFAULT_OPENROUTER_LLM_MODEL}
                  className="input-desktop mt-1 w-full font-mono text-[12px]"
                />
              </label>
            </div>
            <label className="block text-[12px]">
              <span className="flex items-center gap-1.5">
                <KeyRound size={12} />
                <span>
                  翻译模型 API Key（
                  {settings.translate_api_key_configured
                    ? "已加密保存，留空保持不变"
                    : "未配置，与主模型同 Base URL 时默认复用主模型密钥"}
                  ）
                </span>
              </span>
              <input
                type="password"
                value={settings.translate_api_key_input ?? ""}
                onChange={(e) =>
                  onEditSettings({ ...settings, translate_api_key_input: e.target.value })
                }
                autoComplete="off"
                placeholder="输入翻译模型独立密钥以更新本地加密配置…"
                className="input-desktop mt-1 w-full font-mono text-[12px]"
              />
            </label>
          </section>

          <section
            className="space-y-2.5 rounded-[6px] border p-4"
            style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
          >
            <h3 className="text-[13px] font-semibold">语音转写（ASR · YouTube 无字幕兜底）</h3>
            <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
              <label className="block text-[12px]">
                ASR Base URL
                <input
                  type="text"
                  value={settings.asr_base_url}
                  onChange={(e) => onEditSettings({ ...settings, asr_base_url: e.target.value })}
                  spellCheck={false}
                  placeholder={DEFAULT_OPENROUTER_BASE_URL}
                  className="input-desktop mt-1 w-full font-mono text-[12px]"
                />
              </label>
              <label className="block text-[12px]">
                ASR 模型 ID
                <input
                  type="text"
                  value={settings.asr_model}
                  onChange={(e) => onEditSettings({ ...settings, asr_model: e.target.value })}
                  spellCheck={false}
                  placeholder={DEFAULT_OPENROUTER_ASR_MODEL}
                  className="input-desktop mt-1 w-full font-mono text-[12px]"
                />
              </label>
            </div>
            <label className="block text-[12px]">
              <span className="flex items-center gap-1.5">
                <KeyRound size={12} />
                <span>
                  OpenRouter ASR API Key（
                  {settings.asr_api_key_configured
                    ? "已加密保存，留空保持不变"
                    : "未配置，主模型或翻译模型使用 OpenRouter 时自动复用"}
                  ）
                </span>
              </span>
              <input
                type="password"
                value={settings.asr_api_key_input ?? ""}
                onChange={(e) =>
                  onEditSettings({ ...settings, asr_api_key_input: e.target.value })
                }
                autoComplete="off"
                placeholder="输入 OpenRouter ASR 密钥以更新本地加密配置…"
                className="input-desktop mt-1 w-full font-mono text-[12px]"
              />
            </label>
          </section>
        </>
      ) : (
        <>
          <section
            className="space-y-2.5 rounded-[6px] border p-4"
            style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
          >
            <div className="flex flex-wrap items-center justify-between gap-2">
              <h3 className="text-[13px] font-semibold">主推理模型（LLM）</h3>
              {renderLocalModelStatusBadge(
                localLlmConfigured,
                settings.local_llm_available,
                settings.local_llm_last_error
              )}
            </div>
            <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
              <label className="block text-[12px]">
                Base URL
                <input
                  type="text"
                  value={settings.local_llm_base_url}
                  onChange={(e) =>
                    onEditSettings({ ...settings, local_llm_base_url: e.target.value })
                  }
                  spellCheck={false}
                  placeholder="http://127.0.0.1:11434/v1（留空使用外部模型）"
                  className="input-desktop mt-1 w-full font-mono text-[12px]"
                />
              </label>
              <label className="block text-[12px]">
                模型 ID
                <input
                  type="text"
                  value={settings.local_llm_model}
                  onChange={(e) =>
                    onEditSettings({ ...settings, local_llm_model: e.target.value })
                  }
                  spellCheck={false}
                  placeholder="例如 qwen3:14b（留空使用外部模型）"
                  className="input-desktop mt-1 w-full font-mono text-[12px]"
                />
              </label>
            </div>
            <label className="block text-[12px]">
              <span className="flex items-center gap-1.5">
                <KeyRound size={12} />
                <span>
                  本地 LLM API Key（
                  {settings.local_llm_api_key_configured
                    ? "已加密保存，留空保持不变"
                    : "未配置，本地服务无需鉴权时可留空"}
                  ）
                </span>
              </span>
              <input
                type="password"
                value={settings.local_llm_api_key_input ?? ""}
                onChange={(e) =>
                  onEditSettings({ ...settings, local_llm_api_key_input: e.target.value })
                }
                autoComplete="off"
                placeholder="输入本地 LLM 密钥以更新本地加密配置…"
                className="input-desktop mt-1 w-full font-mono text-[12px]"
              />
            </label>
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
              <h3 className="text-[13px] font-semibold">翻译模型</h3>
              {renderLocalModelStatusBadge(
                localTranslateConfigured,
                settings.local_translate_available,
                settings.local_translate_last_error
              )}
            </div>
            <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
              <label className="block text-[12px]">
                Base URL
                <input
                  type="text"
                  value={settings.local_translate_base_url}
                  onChange={(e) =>
                    onEditSettings({ ...settings, local_translate_base_url: e.target.value })
                  }
                  spellCheck={false}
                  placeholder="http://127.0.0.1:11434/v1（留空使用外部模型）"
                  className="input-desktop mt-1 w-full font-mono text-[12px]"
                />
              </label>
              <label className="block text-[12px]">
                模型 ID
                <input
                  type="text"
                  value={settings.local_translate_model}
                  onChange={(e) =>
                    onEditSettings({ ...settings, local_translate_model: e.target.value })
                  }
                  spellCheck={false}
                  placeholder="例如 qwen3:8b（留空使用外部模型）"
                  className="input-desktop mt-1 w-full font-mono text-[12px]"
                />
              </label>
            </div>
            <label className="block text-[12px]">
              <span className="flex items-center gap-1.5">
                <KeyRound size={12} />
                <span>
                  本地翻译模型 API Key（
                  {settings.local_translate_api_key_configured
                    ? "已加密保存，留空保持不变"
                    : "未配置，与本地主模型同 Base URL 时默认复用或留空"}
                  ）
                </span>
              </span>
              <input
                type="password"
                value={settings.local_translate_api_key_input ?? ""}
                onChange={(e) =>
                  onEditSettings({ ...settings, local_translate_api_key_input: e.target.value })
                }
                autoComplete="off"
                placeholder="输入本地翻译模型密钥以更新本地加密配置…"
                className="input-desktop mt-1 w-full font-mono text-[12px]"
              />
            </label>
            {renderLocalModelError(
              localTranslateConfigured,
              settings.local_translate_available,
              settings.local_translate_last_error
            )}
          </section>

          <section
            className="space-y-2.5 rounded-[6px] border p-4"
            style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
          >
            <div className="flex flex-wrap items-center justify-between gap-2">
              <h3 className="text-[13px] font-semibold">语音转写（ASR · YouTube 无字幕兜底）</h3>
              {renderLocalModelStatusBadge(
                localAsrConfigured,
                settings.local_asr_available,
                settings.local_asr_last_error
              )}
            </div>
            <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
              <label className="block text-[12px]">
                ASR Base URL
                <input
                  type="text"
                  value={settings.local_asr_base_url}
                  onChange={(e) =>
                    onEditSettings({ ...settings, local_asr_base_url: e.target.value })
                  }
                  spellCheck={false}
                  placeholder="http://127.0.0.1:8080/v1（留空使用外部模型）"
                  className="input-desktop mt-1 w-full font-mono text-[12px]"
                />
              </label>
              <label className="block text-[12px]">
                ASR 模型 ID
                <input
                  type="text"
                  value={settings.local_asr_model}
                  onChange={(e) =>
                    onEditSettings({ ...settings, local_asr_model: e.target.value })
                  }
                  spellCheck={false}
                  placeholder="例如 whisper-large-v3-turbo（留空使用外部模型）"
                  className="input-desktop mt-1 w-full font-mono text-[12px]"
                />
              </label>
            </div>
            <label className="block text-[12px]">
              <span className="flex items-center gap-1.5">
                <KeyRound size={12} />
                <span>
                  本地 ASR API Key（
                  {settings.local_asr_api_key_configured
                    ? "已加密保存，留空保持不变"
                    : "未配置，本地服务无需鉴权时可留空"}
                  ）
                </span>
              </span>
              <input
                type="password"
                value={settings.local_asr_api_key_input ?? ""}
                onChange={(e) =>
                  onEditSettings({ ...settings, local_asr_api_key_input: e.target.value })
                }
                autoComplete="off"
                placeholder="输入本地 ASR 密钥以更新本地加密配置…"
                className="input-desktop mt-1 w-full font-mono text-[12px]"
              />
            </label>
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
    </div>
  );
}

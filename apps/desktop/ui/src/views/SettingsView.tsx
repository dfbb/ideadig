import { useEffect, useState } from "react";
import {
  Activity,
  CheckCircle2,
  Chrome,
  FolderPlus,
  KeyRound,
  Play,
  RefreshCw,
  Rss,
  Save,
  Trash2,
  Upload,
  XCircle,
} from "lucide-react";
import type { ThemePreference } from "../lib/desktopShell";
import {
  checkChromeBridge,
  getSettings,
  importOpml,
  listJobRuns,
  runColdStart,
  saveSettings,
  testApiConnectivity,
  triggerPlatformLogin,
} from "../lib/ipc";
import type {
  ApiConnectivityResult,
  ChromeBridgeDiagnostics,
  JobRunRecord,
  SettingsConfig,
} from "../lib/types";

interface SettingsViewProps {
  onThemeChange: (theme: ThemePreference) => void;
  onNotify: (msg: string) => void;
}

type SettingsSection = "sources" | "chrome" | "corpus" | "models" | "schedule";

const SECTIONS: Array<{ id: SettingsSection; label: string }> = [
  { id: "sources", label: "RSS / OPML 与平台采集" },
  { id: "chrome", label: "Chrome 19825 诊断" },
  { id: "corpus", label: "语料目录、Skills 与冷启动" },
  { id: "models", label: "LLM 与 JEV 接口" },
  { id: "schedule", label: "托盘调度与任务日志" },
];

export function SettingsView({ onThemeChange, onNotify }: SettingsViewProps) {
  const [section, setSection] = useState<SettingsSection>("sources");
  const [settings, setSettings] = useState<SettingsConfig | null>(null);
  const [chromeDiag, setChromeDiag] = useState<ChromeBridgeDiagnostics | null>(null);
  const [connectivity, setConnectivity] = useState<ApiConnectivityResult | null>(null);
  const [jobRuns, setJobRuns] = useState<JobRunRecord[]>([]);

  const [newCorpusDir, setNewCorpusDir] = useState("");
  const [newSkillDir, setNewSkillDir] = useState("");
  const [saving, setSaving] = useState(false);
  const [testingApi, setTestingApi] = useState(false);
  const [checkingChrome, setCheckingChrome] = useState(false);
  const [coldStarting, setColdStarting] = useState(false);

  useEffect(() => {
    Promise.all([getSettings(), checkChromeBridge(), listJobRuns(25)])
      .then(([cfg, diag, runs]) => {
        setSettings(cfg);
        setChromeDiag(diag);
        setJobRuns(runs);
      })
      .catch((err) => onNotify(`加载设置失败：${String(err)}`));
  }, [onNotify]);

  const handleSave = async () => {
    if (!settings) return;
    setSaving(true);
    try {
      const clamped: SettingsConfig = {
        ...settings,
        max_bookmarks_per_platform: Math.max(1, Math.min(500, settings.max_bookmarks_per_platform)),
      };
      const saved = await saveSettings(clamped);
      setSettings(saved);
      onThemeChange(saved.theme);
      onNotify("已保存配置（密钥已安全存入系统钥匙串）");
    } catch (err) {
      onNotify(`保存设置失败：${String(err)}`);
    } finally {
      setSaving(false);
    }
  };

  const handleOpmlFile = async (file: File) => {
    try {
      const xml = await file.text();
      const res = await importOpml({ opml_xml: xml });
      const fresh = await getSettings();
      setSettings(fresh);
      onNotify(`OPML 导入完成：新增 ${res.imported_count} 个源，共 ${res.total_feeds} 个订阅源`);
    } catch (err) {
      onNotify(`导入 OPML 失败：${String(err)}`);
    }
  };

  const handleRefreshChrome = async () => {
    setCheckingChrome(true);
    try {
      const diag = await checkChromeBridge();
      setChromeDiag(diag);
    } catch (err) {
      onNotify(`检测 Chrome 扩展桥失败：${String(err)}`);
    } finally {
      setCheckingChrome(false);
    }
  };

  const handlePlatformLogin = async (platform: string) => {
    try {
      const res = await triggerPlatformLogin({ platform });
      onNotify(res.message);
      const diag = await checkChromeBridge();
      setChromeDiag(diag);
    } catch (err) {
      onNotify(`唤起登录失败：${String(err)}`);
    }
  };

  const handleTestConnectivity = async () => {
    setTestingApi(true);
    try {
      const res = await testApiConnectivity();
      setConnectivity(res);
    } catch (err) {
      onNotify(`连通性测试失败：${String(err)}`);
    } finally {
      setTestingApi(false);
    }
  };

  const handleColdStart = async () => {
    if (!settings || coldStarting) return;
    setColdStarting(true);
    try {
      const res = await runColdStart({
        corpus_dirs: settings.corpus_dirs,
        include_bookmarks: true,
        bookmark_platforms: settings.bookmark_platforms.filter((p) => p.enabled).map((p) => p.platform),
        max_bookmarks_per_platform: Math.min(500, settings.max_bookmarks_per_platform),
      });
      onNotify(
        `冷启动完成：摄取 ${res.ingested_docs} 篇本地文档、${res.bookmark_items} 条收藏，生成 ${res.wiki_pages_created} 篇初始 Wiki`
      );
      const runs = await listJobRuns(25);
      setJobRuns(runs);
    } catch (err) {
      onNotify(`冷启动失败：${String(err)}`);
    } finally {
      setColdStarting(false);
    }
  };

  if (!settings) {
    return (
      <div className="p-5 text-[13px]" style={{ color: "var(--ink-muted)" }}>
        正在读取配置…
      </div>
    );
  }

  return (
    <div className="flex h-full min-h-0 overflow-hidden">
      {/* Left section nav */}
      <div
        className="chrome flex w-[210px] shrink-0 flex-col justify-between border-r p-2.5"
        style={{
          borderColor: "var(--border)",
          backgroundColor: "var(--bg-canvas)",
        }}
      >
        <div className="space-y-0.5">
          {SECTIONS.map((s) => (
            <button
              key={s.id}
              type="button"
              aria-selected={section === s.id}
              onClick={() => setSection(s.id)}
              className="list-row block w-full rounded-[5px] px-2.5 py-1.5 text-left text-[12.5px]"
              style={{
                fontWeight: section === s.id ? 600 : 400,
                color: section === s.id ? "var(--ink)" : "var(--ink-secondary)",
              }}
            >
              {s.label}
            </button>
          ))}
        </div>

        <button
          type="button"
          disabled={saving}
          onClick={() => void handleSave()}
          className="btn-base btn-primary w-full"
        >
          <Save size={13} />
          <span>{saving ? "保存中…" : "保存全部设置"}</span>
        </button>
      </div>

      {/* Right panel */}
      <div
        className="scroll-region flex-1 px-6 py-5"
        style={{ backgroundColor: "var(--bg-surface)" }}
      >
        <div className="mx-auto max-w-[820px] space-y-6">
          {/* 1. Sources & OPML */}
          {section === "sources" && (
            <>
              <section className="space-y-3">
                <div className="flex items-center justify-between">
                  <div>
                    <h2 className="text-[14px] font-semibold">RSS 订阅源与 OPML 导入</h2>
                    <p className="text-[12px]" style={{ color: "var(--ink-secondary)" }}>
                      当前共 {settings.rss_feeds.length} 个订阅源，支持条件请求（ETag / Last-Modified）。
                    </p>
                  </div>
                  <label className="btn-base btn-secondary">
                    <Upload size={12} />
                    <span>导入 OPML 文件</span>
                    <input
                      type="file"
                      accept=".opml,.xml"
                      className="hidden"
                      onChange={(e) => {
                        const file = e.target.files?.[0];
                        if (file) void handleOpmlFile(file);
                      }}
                    />
                  </label>
                </div>

                <div
                  className="max-h-[220px] overflow-auto rounded-[6px] border"
                  style={{ borderColor: "var(--border)" }}
                >
                  {settings.rss_feeds.map((feed, idx) => (
                    <div
                      key={feed.id}
                      className="flex items-center justify-between border-b px-3 py-1.5 text-[12.5px] last:border-b-0"
                      style={{ borderColor: "var(--border)" }}
                    >
                      <label className="flex min-w-0 flex-1 items-center gap-2">
                        <input
                          type="checkbox"
                          checked={feed.enabled}
                          onChange={(e) => {
                            const next = [...settings.rss_feeds];
                            next[idx] = { ...feed, enabled: e.target.checked };
                            setSettings({ ...settings, rss_feeds: next });
                          }}
                        />
                        <Rss size={12} style={{ color: "var(--accent)", flexShrink: 0 }} />
                        <span className="truncate font-medium">{feed.title}</span>
                        <span className="selectable truncate font-mono text-[11px]" style={{ color: "var(--ink-muted)" }}>
                          {feed.xml_url}
                        </span>
                      </label>
                      <button
                        type="button"
                        onClick={() =>
                          setSettings({
                            ...settings,
                            rss_feeds: settings.rss_feeds.filter((_, i) => i !== idx),
                          })
                        }
                        className="btn-base btn-ghost btn-sm px-1"
                        aria-label="删除订阅源"
                      >
                        <Trash2 size={12} />
                      </button>
                    </div>
                  ))}
                </div>
              </section>

              <section className="grid grid-cols-1 gap-5 border-t pt-5 md:grid-cols-2" style={{ borderColor: "var(--border)" }}>
                <div>
                  <h3 className="mb-2 text-[13px] font-semibold">6 平台主动搜索开关</h3>
                  <div className="space-y-1.5">
                    {settings.active_search_platforms.map((p, idx) => (
                      <label
                        key={p.platform}
                        className="flex items-center justify-between rounded-[5px] border px-3 py-1.5 text-[12.5px]"
                        style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
                      >
                        <span className="uppercase font-medium">{p.platform}</span>
                        <input
                          type="checkbox"
                          checked={p.enabled}
                          onChange={(e) => {
                            const next = [...settings.active_search_platforms];
                            next[idx] = { ...p, enabled: e.target.checked };
                            setSettings({ ...settings, active_search_platforms: next });
                          }}
                        />
                      </label>
                    ))}
                  </div>
                </div>

                <div>
                  <h3 className="mb-2 text-[13px] font-semibold">4 平台外部收藏同步与硬上限</h3>
                  <div className="space-y-1.5">
                    {settings.bookmark_platforms.map((p, idx) => (
                      <label
                        key={p.platform}
                        className="flex items-center justify-between rounded-[5px] border px-3 py-1.5 text-[12.5px]"
                        style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
                      >
                        <span className="uppercase font-medium">{p.platform}</span>
                        <input
                          type="checkbox"
                          checked={p.enabled}
                          onChange={(e) => {
                            const next = [...settings.bookmark_platforms];
                            next[idx] = { ...p, enabled: e.target.checked };
                            setSettings({ ...settings, bookmark_platforms: next });
                          }}
                        />
                      </label>
                    ))}
                  </div>

                  <div className="mt-3 rounded-[5px] border p-3" style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}>
                    <label className="flex items-center justify-between text-[12.5px]">
                      <span>每平台收藏拉取上限（硬上限 ≤ 500）</span>
                      <input
                        type="number"
                        min={1}
                        max={500}
                        value={settings.max_bookmarks_per_platform}
                        onChange={(e) => {
                          const v = Math.max(1, Math.min(500, Number(e.target.value) || 1));
                          setSettings({ ...settings, max_bookmarks_per_platform: v });
                        }}
                        className="input-desktop w-[84px] text-right tabular-nums"
                      />
                    </label>
                  </div>
                </div>
              </section>
            </>
          )}

          {/* 2. Chrome 19825 Bridge Diagnostics */}
          {section === "chrome" && (
            <section className="space-y-4">
              <div className="flex items-center justify-between">
                <div>
                  <h2 className="text-[14px] font-semibold">Chrome Extension（127.0.0.1:19825）实时诊断</h2>
                  <p className="text-[12px]" style={{ color: "var(--ink-secondary)" }}>
                    通过本地 Chrome 登录态读取只读检索与 4 平台收藏，未登录平台支持一键唤起登录且不阻断其他平台。
                  </p>
                </div>
                <button
                  type="button"
                  disabled={checkingChrome}
                  onClick={() => void handleRefreshChrome()}
                  className="btn-base btn-secondary"
                >
                  <RefreshCw size={12} className={checkingChrome ? "animate-spin" : ""} />
                  <span>重新检测</span>
                </button>
              </div>

              {chromeDiag && (
                <>
                  <div
                    className="flex items-center justify-between rounded-[6px] border px-4 py-3"
                    style={{
                      borderColor: chromeDiag.connected ? "var(--success)" : "var(--danger)",
                      backgroundColor: chromeDiag.connected ? "var(--success-soft)" : "var(--danger-soft)",
                    }}
                  >
                    <div className="flex items-center gap-2 text-[13px] font-medium">
                      <Chrome size={15} />
                      <span>
                        {chromeDiag.connected
                          ? `已连接本地 Chrome 桥（${chromeDiag.endpoint} · 扩展 v${chromeDiag.extension_version ?? "unknown"}）`
                          : `未检测到本地 Chrome 扩展桥（${chromeDiag.endpoint}）`}
                      </span>
                    </div>
                  </div>

                  <div className="space-y-2">
                    {chromeDiag.platforms.map((p) => (
                      <div
                        key={p.platform}
                        className="flex items-center justify-between rounded-[6px] border px-3.5 py-2.5"
                        style={{
                          borderColor: "var(--border)",
                          backgroundColor: "var(--bg-canvas)",
                        }}
                      >
                        <div className="flex items-center gap-2.5">
                          {p.logged_in ? (
                            <CheckCircle2 size={15} style={{ color: "var(--success)" }} />
                          ) : (
                            <XCircle size={15} style={{ color: "var(--danger)" }} />
                          )}
                          <div>
                            <div className="text-[13px] font-semibold uppercase">{p.platform}</div>
                            <div className="text-[12px]" style={{ color: "var(--ink-secondary)" }}>
                              {p.account_hint ? `${p.account_hint} · ` : ""}
                              {p.message}
                            </div>
                          </div>
                        </div>

                        <button
                          type="button"
                          onClick={() => void handlePlatformLogin(p.platform)}
                          className={`btn-base btn-sm ${p.logged_in ? "btn-secondary" : "btn-primary"}`}
                        >
                          {p.logged_in ? "刷新会话" : "一键登录"}
                        </button>
                      </div>
                    ))}
                  </div>
                </>
              )}
            </section>
          )}

          {/* 3. Local Corpus Dirs, Skills Dirs & Cold Start */}
          {section === "corpus" && (
            <div className="space-y-6">
              <section className="space-y-3">
                <div className="flex items-center justify-between">
                  <div>
                    <h2 className="text-[14px] font-semibold">本地个人文档目录（.md / .txt / .docx / .pdf）</h2>
                    <p className="text-[12px]" style={{ color: "var(--ink-secondary)" }}>
                      自动忽略 .DS_Store 等隐藏文件，文件删除时保留已有 Wiki 页面仅标记 source_missing。
                    </p>
                  </div>
                  <button
                    type="button"
                    disabled={coldStarting}
                    onClick={() => void handleColdStart()}
                    className="btn-base btn-primary"
                  >
                    <Play size={12} />
                    <span>{coldStarting ? "冷启动运行中…" : "执行分阶段认知冷启动"}</span>
                  </button>
                </div>

                <div className="flex items-center gap-2">
                  <input
                    type="text"
                    value={newCorpusDir}
                    onChange={(e) => setNewCorpusDir(e.target.value)}
                    placeholder="添加本地文档目录绝对路径…"
                    spellCheck={false}
                    className="input-desktop flex-1 font-mono text-[12px]"
                  />
                  <button
                    type="button"
                    onClick={() => {
                      if (!newCorpusDir.trim()) return;
                      setSettings({
                        ...settings,
                        corpus_dirs: [...settings.corpus_dirs, newCorpusDir.trim()],
                      });
                      setNewCorpusDir("");
                    }}
                    className="btn-base btn-secondary"
                  >
                    <FolderPlus size={13} />
                    <span>添加目录</span>
                  </button>
                </div>

                <div className="space-y-1.5">
                  {settings.corpus_dirs.map((dir, i) => (
                    <div
                      key={i}
                      className="flex items-center justify-between rounded-[5px] border px-3 py-1.5 text-[12px]"
                      style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
                    >
                      <span className="selectable truncate font-mono">{dir}</span>
                      <button
                        type="button"
                        onClick={() =>
                          setSettings({
                            ...settings,
                            corpus_dirs: settings.corpus_dirs.filter((_, idx) => idx !== i),
                          })
                        }
                        className="btn-base btn-ghost btn-sm px-1"
                      >
                        <Trash2 size={12} />
                      </button>
                    </div>
                  ))}
                </div>
              </section>

              <section className="space-y-3 border-t pt-5" style={{ borderColor: "var(--border)" }}>
                <h2 className="text-[14px] font-semibold">Pi Agent Skills 目录管理</h2>
                <div className="flex items-center gap-2">
                  <input
                    type="text"
                    value={newSkillDir}
                    onChange={(e) => setNewSkillDir(e.target.value)}
                    placeholder="挂载额外自定义 SKILL.md 目录…"
                    spellCheck={false}
                    className="input-desktop flex-1 font-mono text-[12px]"
                  />
                  <button
                    type="button"
                    onClick={() => {
                      if (!newSkillDir.trim()) return;
                      setSettings({
                        ...settings,
                        skill_dirs: [...settings.skill_dirs, newSkillDir.trim()],
                      });
                      setNewSkillDir("");
                    }}
                    className="btn-base btn-secondary"
                  >
                    <FolderPlus size={13} />
                    <span>挂载目录</span>
                  </button>
                </div>
                <div className="space-y-1.5">
                  {settings.skill_dirs.map((dir, i) => (
                    <div
                      key={i}
                      className="flex items-center justify-between rounded-[5px] border px-3 py-1.5 text-[12px]"
                      style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
                    >
                      <span className="selectable truncate font-mono">{dir}</span>
                      <button
                        type="button"
                        onClick={() =>
                          setSettings({
                            ...settings,
                            skill_dirs: settings.skill_dirs.filter((_, idx) => idx !== i),
                          })
                        }
                        className="btn-base btn-ghost btn-sm px-1"
                      >
                        <Trash2 size={12} />
                      </button>
                    </div>
                  ))}
                </div>
              </section>
            </div>
          )}

          {/* 4. LLM & JEV API Config */}
          {section === "models" && (
            <div className="space-y-5">
              <div className="flex items-center justify-between">
                <div>
                  <h2 className="text-[14px] font-semibold">LLM 与 JEV 接口配置</h2>
                  <p className="text-[12px]" style={{ color: "var(--ink-secondary)" }}>
                    API Key 经系统钥匙串安全保存，绝不写入 settings.toml、wiki/ 或 pi-agent/models.json。
                  </p>
                </div>
                <button
                  type="button"
                  disabled={testingApi}
                  onClick={() => void handleTestConnectivity()}
                  className="btn-base btn-secondary"
                >
                  <Activity size={12} />
                  <span>{testingApi ? "测试中…" : "测试连通性"}</span>
                </button>
              </div>

              {connectivity && (
                <div
                  className="selectable grid grid-cols-1 gap-2 rounded-[6px] border p-3 text-[12px] sm:grid-cols-2"
                  style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
                >
                  <div>
                    <span className="font-semibold" style={{ color: connectivity.llm_ok ? "var(--success)" : "var(--danger)" }}>
                      LLM {connectivity.llm_ok ? "正常" : "失败"}
                    </span>
                    {connectivity.llm_latency_ms !== null && (
                      <span className="ml-1.5 tabular-nums">({connectivity.llm_latency_ms}ms)</span>
                    )}
                    <div style={{ color: "var(--ink-secondary)" }}>{connectivity.llm_message}</div>
                  </div>
                  <div>
                    <span className="font-semibold" style={{ color: connectivity.jev_ok ? "var(--success)" : "var(--warning)" }}>
                      JEV {connectivity.jev_ok ? "正常" : "降级"}
                    </span>
                    {connectivity.jev_latency_ms !== null && (
                      <span className="ml-1.5 tabular-nums">({connectivity.jev_latency_ms}ms)</span>
                    )}
                    <div style={{ color: "var(--ink-secondary)" }}>{connectivity.jev_message}</div>
                  </div>
                </div>
              )}

              {/* Primary LLM */}
              <section className="space-y-2.5 rounded-[6px] border p-4" style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}>
                <h3 className="text-[13px] font-semibold">主推理模型（LLM）</h3>
                <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
                  <label className="block text-[12px]">
                    Base URL
                    <input
                      type="text"
                      value={settings.llm_base_url}
                      onChange={(e) => setSettings({ ...settings, llm_base_url: e.target.value })}
                      spellCheck={false}
                      className="input-desktop mt-1 w-full font-mono text-[12px]"
                    />
                  </label>
                  <label className="block text-[12px]">
                    模型 ID
                    <input
                      type="text"
                      value={settings.llm_model}
                      onChange={(e) => setSettings({ ...settings, llm_model: e.target.value })}
                      spellCheck={false}
                      className="input-desktop mt-1 w-full font-mono text-[12px]"
                    />
                  </label>
                </div>
                <label className="block text-[12px]">
                  <span className="flex items-center gap-1.5">
                    <KeyRound size={12} />
                    <span>OpenRouter / LLM API Key（{settings.llm_api_key_configured ? "已配置于钥匙串，留空保持不变" : "未配置"}）</span>
                  </span>
                  <input
                    type="password"
                    value={settings.llm_api_key_input ?? ""}
                    onChange={(e) => setSettings({ ...settings, llm_api_key_input: e.target.value })}
                    autoComplete="off"
                    placeholder="输入新密钥以更新钥匙串…"
                    className="input-desktop mt-1 w-full font-mono text-[12px]"
                  />
                </label>
              </section>

              {/* JEV */}
              <section className="space-y-2.5 rounded-[6px] border p-4" style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}>
                <div className="flex items-center justify-between">
                  <h3 className="text-[13px] font-semibold">结构化决策筛选（JEV）</h3>
                  <div className="segmented" role="radiogroup">
                    <button
                      type="button"
                      aria-pressed={settings.jev_mode === "openrouter_decisions"}
                      onClick={() =>
                        setSettings({
                          ...settings,
                          jev_mode: "openrouter_decisions",
                          jev_model: "cloudflare/clef-flash",
                        })
                      }
                      className="segmented-item"
                    >
                      OpenRouter /decisions
                    </button>
                    <button
                      type="button"
                      aria-pressed={settings.jev_mode === "typesafe_direct"}
                      onClick={() =>
                        setSettings({
                          ...settings,
                          jev_mode: "typesafe_direct",
                        })
                      }
                      className="segmented-item"
                    >
                      TypeSafe 直连
                    </button>
                  </div>
                </div>
                <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
                  <label className="block text-[12px]">
                    JEV Base URL
                    <input
                      type="text"
                      value={settings.jev_base_url}
                      onChange={(e) => setSettings({ ...settings, jev_base_url: e.target.value })}
                      spellCheck={false}
                      className="input-desktop mt-1 w-full font-mono text-[12px]"
                    />
                  </label>
                  <label className="block text-[12px]">
                    JEV 模型
                    <input
                      type="text"
                      value={settings.jev_model}
                      onChange={(e) => setSettings({ ...settings, jev_model: e.target.value })}
                      spellCheck={false}
                      className="input-desktop mt-1 w-full font-mono text-[12px]"
                    />
                  </label>
                </div>
                <label className="block text-[12px]">
                  JEV 独立 API Key（{settings.jev_api_key_configured ? "已配置，留空复用主密钥或保持不变" : "留空复用 OpenRouter 密钥"}）
                  <input
                    type="password"
                    value={settings.jev_api_key_input ?? ""}
                    onChange={(e) => setSettings({ ...settings, jev_api_key_input: e.target.value })}
                    autoComplete="off"
                    placeholder="仅 TypeSafe 直连或独立账号需要填写…"
                    className="input-desktop mt-1 w-full font-mono text-[12px]"
                  />
                </label>
              </section>
            </div>
          )}

          {/* 5. Tray Schedule & Job Logs */}
          {section === "schedule" && (
            <div className="space-y-5">
              <section className="space-y-3 rounded-[6px] border p-4" style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}>
                <h2 className="text-[14px] font-semibold">托盘定时同步与外观</h2>
                <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
                  <label className="block text-[12px]">
                    Cron 表达式（默认每日 07:00）
                    <input
                      type="text"
                      value={settings.schedule_cron}
                      onChange={(e) => setSettings({ ...settings, schedule_cron: e.target.value })}
                      spellCheck={false}
                      className="input-desktop mt-1 w-full font-mono text-[12px]"
                    />
                  </label>
                  <label className="block text-[12px]">
                    外观主题
                    <select
                      value={settings.theme}
                      onChange={(e) => {
                        const t = e.target.value as ThemePreference;
                        setSettings({ ...settings, theme: t });
                        onThemeChange(t);
                      }}
                      className="input-desktop mt-1 w-full"
                    >
                      <option value="light">暖纸浅色（默认）</option>
                      <option value="dark">深炭暗色</option>
                      <option value="system">跟随系统</option>
                    </select>
                  </label>
                </div>

                <div className="flex flex-wrap gap-5 pt-1 text-[12.5px]">
                  <label className="flex items-center gap-2">
                    <input
                      type="checkbox"
                      checked={settings.tray_enabled}
                      onChange={(e) => setSettings({ ...settings, tray_enabled: e.target.checked })}
                    />
                    <span>关闭主窗口时最小化到系统托盘常驻</span>
                  </label>
                  <label className="flex items-center gap-2">
                    <input
                      type="checkbox"
                      checked={settings.catch_up_on_start}
                      onChange={(e) => setSettings({ ...settings, catch_up_on_start: e.target.checked })}
                    />
                    <span>启动时若错过定时窗口自动补跑每日同步</span>
                  </label>
                </div>
              </section>

              <section className="space-y-2">
                <div className="flex items-center justify-between">
                  <h3 className="text-[13.5px] font-semibold">后台任务运行日志</h3>
                  <button
                    type="button"
                    onClick={() => listJobRuns(25).then(setJobRuns).catch(() => {})}
                    className="btn-base btn-secondary btn-sm"
                  >
                    <RefreshCw size={12} />
                    <span>刷新日志</span>
                  </button>
                </div>

                <div className="overflow-hidden rounded-[6px] border" style={{ borderColor: "var(--border)" }}>
                  <table className="w-full border-collapse text-[12px]">
                    <thead>
                      <tr style={{ backgroundColor: "var(--bg-canvas)", color: "var(--ink-secondary)" }}>
                        <th className="border-b px-3 py-1.5 text-left font-medium" style={{ borderColor: "var(--border)" }}>任务类型</th>
                        <th className="border-b px-3 py-1.5 text-left font-medium" style={{ borderColor: "var(--border)" }}>状态</th>
                        <th className="border-b px-3 py-1.5 text-left font-medium" style={{ borderColor: "var(--border)" }}>时间</th>
                        <th className="border-b px-3 py-1.5 text-left font-medium" style={{ borderColor: "var(--border)" }}>摘要 / 错误</th>
                      </tr>
                    </thead>
                    <tbody>
                      {jobRuns.map((job) => (
                        <tr key={job.id} className="border-b last:border-b-0" style={{ borderColor: "var(--border)" }}>
                          <td className="px-3 py-2 font-mono">{job.job_kind}</td>
                          <td className="px-3 py-2">
                            <span
                              style={{
                                color:
                                  job.status === "succeeded"
                                    ? "var(--success)"
                                    : job.status === "failed"
                                      ? "var(--danger)"
                                      : "var(--accent)",
                              }}
                            >
                              {job.status}
                            </span>
                          </td>
                          <td className="px-3 py-2 tabular-nums" style={{ color: "var(--ink-muted)" }}>
                            {job.started_at.slice(5, 16).replace("T", " ")}
                          </td>
                          <td className="selectable px-3 py-2">
                            <div>{job.stats_summary}</div>
                            {job.error_summary && (
                              <div role="alert" style={{ color: "var(--danger)" }}>
                                {job.error_summary}
                              </div>
                            )}
                          </td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </div>
              </section>
            </div>
          )}
        </div>
      </div>
    </div>
  );
}

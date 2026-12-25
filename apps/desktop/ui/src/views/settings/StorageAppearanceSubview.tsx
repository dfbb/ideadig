import {
  AlertTriangle,
  FolderOpen,
  FolderPlus,
  HardDrive,
  Pencil,
  RefreshCw,
  RotateCcw,
  Sparkles,
  Trash2,
} from "lucide-react";
import {
  computeWidgetMinSize,
  FONT_FAMILY_PRESETS,
  THEME_OPTIONS,
  type ThemePreference,
} from "../../lib/desktopShell";
import type {
  AppStatus,
  SettingsConfig,
  StorageDirectoriesStatus,
  UiAppearanceUpdateRequest,
  UiPrefsConfig,
} from "../../lib/types";
import type { StorageAppearanceTab } from "./settingsState";

const CUSTOM_FONT_OPTION = "__custom__";

function isPresetFontFamily(value: string): boolean {
  return FONT_FAMILY_PRESETS.some((p) => p.value === value);
}

function formatFontSizeLabel(size: number): string {
  return `${Number.isInteger(size) ? size : size.toFixed(1)}px`;
}

interface StorageAppearanceSubviewProps {
  activeTab: StorageAppearanceTab;
  onTabChange: (tab: StorageAppearanceTab) => void;
  settings: SettingsConfig | null;
  loadingSettings: boolean;
  status?: AppStatus | null;
  storageDirs: StorageDirectoriesStatus | null;
  loadingStorageDirs: boolean;
  pickingStorageDir: boolean;
  editingStoragePathOpen: boolean;
  editingStoragePath: string;
  switchingDir: boolean;
  pendingRestartNotice: string | null;
  restartingApp: boolean;
  newCorpusDir: string;
  newSkillDir: string;
  pickingCorpusDir: boolean;
  pickingSkillDir: boolean;
  saving: boolean;
  appearance: UiPrefsConfig | null;
  uiFontCustomOpen: boolean;
  uiFontCustomDraft: string;
  widgetFontCustomOpen: boolean;
  widgetFontCustomDraft: string;
  widgetIntervalDraft: string;
  onRefreshStorageDirs: () => void;
  onPickStorageDir: () => void;
  onToggleEditStoragePath: (open: boolean, initialValue?: string) => void;
  onChangeEditingStoragePath: (value: string) => void;
  onOpenStorageSwitchModal: (rawTargetPath: string | null) => void;
  onRestartApp: () => void;
  onChangeNewCorpusDir: (value: string) => void;
  onPickCorpusDir: () => void;
  onAddCorpusDir: (rawPath: string) => void;
  onRemoveCorpusDir: (idx: number) => void;
  onChangeNewSkillDir: (value: string) => void;
  onPickSkillDir: () => void;
  onAddSkillDir: (rawPath: string) => void;
  onRemoveSkillDir: (idx: number) => void;
  onApplyAppearancePatch: (
    patch: UiAppearanceUpdateRequest,
    successMessage?: string
  ) => Promise<void>;
  onChangeUiFontCustom: (open: boolean, draft: string) => void;
  onChangeWidgetFontCustom: (open: boolean, draft: string) => void;
  onChangeWidgetIntervalDraft: (raw: string) => void;
  onBlurWidgetIntervalDraft: () => void;
}

export function StorageAppearanceSubview({
  activeTab,
  onTabChange,
  settings,
  loadingSettings,
  status = null,
  storageDirs,
  loadingStorageDirs,
  pickingStorageDir,
  editingStoragePathOpen,
  editingStoragePath,
  switchingDir,
  pendingRestartNotice,
  restartingApp,
  newCorpusDir,
  newSkillDir,
  pickingCorpusDir,
  pickingSkillDir,
  saving,
  appearance,
  uiFontCustomOpen,
  uiFontCustomDraft,
  widgetFontCustomOpen,
  widgetFontCustomDraft,
  widgetIntervalDraft,
  onRefreshStorageDirs,
  onPickStorageDir,
  onToggleEditStoragePath,
  onChangeEditingStoragePath,
  onOpenStorageSwitchModal,
  onRestartApp,
  onChangeNewCorpusDir,
  onPickCorpusDir,
  onAddCorpusDir,
  onRemoveCorpusDir,
  onChangeNewSkillDir,
  onPickSkillDir,
  onAddSkillDir,
  onRemoveSkillDir,
  onApplyAppearancePatch,
  onChangeUiFontCustom,
  onChangeWidgetFontCustom,
  onChangeWidgetIntervalDraft,
  onBlurWidgetIntervalDraft,
}: StorageAppearanceSubviewProps) {
  return (
    <div className="space-y-5">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="segmented" role="tablist" aria-label="存储、目录与界面子页签">
          <button
            type="button"
            role="tab"
            aria-selected={activeTab === "corpus"}
            onClick={() => onTabChange("corpus")}
            className="segmented-item"
          >
            目录设置
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={activeTab === "appearance"}
            onClick={() => onTabChange("appearance")}
            className="segmented-item"
          >
            界面设置
          </button>
        </div>
      </div>

      {activeTab === "corpus" && !settings && (
        <div className="py-4 text-[13px]" style={{ color: "var(--ink-muted)" }}>
          {loadingSettings ? "正在读取目录设置…" : "暂未读取到配置"}
        </div>
      )}
      {activeTab === "corpus" && settings && (
        <div className="space-y-6">
          {status && (
            <div
              className="flex flex-wrap items-center justify-between gap-2 rounded-[6px] border px-3.5 py-2.5 text-[12.5px]"
              style={{
                borderColor: status.interest_gen_running
                  ? "var(--accent)"
                  : status.interests_ready
                    ? "var(--success)"
                    : "var(--warning)",
                backgroundColor: status.interest_gen_running
                  ? "var(--accent-soft)"
                  : status.interests_ready
                    ? "var(--success-soft)"
                    : "var(--warning-soft)",
              }}
            >
              <div className="flex min-w-0 items-center gap-2">
                <Sparkles
                  size={14}
                  className={status.interest_gen_running ? "shrink-0 animate-pulse" : "shrink-0"}
                />
                <span className="truncate">
                  {status.interest_gen_running
                    ? `${status.interest_gen_stage ?? "正在排他单例生成关注点"}${
                        status.interest_gen_queued > 0
                          ? ` · 队列待更新 ${status.interest_gen_queued} 项`
                          : ""
                      }`
                    : status.interests_ready
                      ? "关注点已生成就绪，可触发采集或等待定时任务触发；更新文档或抓取新收藏会自动排队更新。"
                      : "尚未生成关注点，当前不会执行内容抓取与智能推荐。选择本地文档目录、上传写作内容或在「采集进度」中抓取社媒收藏后将自动启动生成。"}
                </span>
              </div>
            </div>
          )}

          {pendingRestartNotice && (
            <div
              role="status"
              className="flex flex-wrap items-center justify-between gap-2 rounded-[6px] border px-3.5 py-2.5 text-[12.5px]"
              style={{
                borderColor: "var(--warning)",
                backgroundColor: "var(--warning-soft)",
                color: "var(--warning)",
              }}
            >
              <div className="flex min-w-0 items-center gap-2">
                <AlertTriangle size={14} className="shrink-0" />
                <span className="selectable">
                  {pendingRestartNotice} — 为使进程级环境变量与运行时彻底生效，请重启应用。
                </span>
              </div>
              <button
                type="button"
                disabled={restartingApp}
                onClick={onRestartApp}
                className="btn-base btn-primary btn-sm shrink-0"
              >
                <RefreshCw size={12} className={restartingApp ? "animate-spin" : ""} />
                <span>{restartingApp ? "重启中…" : "重启应用"}</span>
              </button>
            </div>
          )}

          <section className="space-y-3">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div>
                <h2 className="flex items-center gap-1.5 text-[14px] font-semibold">
                  <HardDrive size={14} style={{ color: "var(--accent)" }} />
                  <span>数据主目录</span>
                </h2>
                <p className="text-[12px]" style={{ color: "var(--ink-secondary)" }}>
                  仅需设置数据主目录；配置、数据库、Wiki、缓存、社媒图片、上传、导出与会话子目录均自动跟随主目录。
                </p>
              </div>
              <button
                type="button"
                disabled={loadingStorageDirs}
                onClick={onRefreshStorageDirs}
                className="btn-base btn-secondary btn-sm"
              >
                <RefreshCw size={12} className={loadingStorageDirs ? "animate-spin" : ""} />
                <span>{loadingStorageDirs ? "刷新中…" : "刷新目录"}</span>
              </button>
            </div>

            {loadingStorageDirs && !storageDirs ? (
              <div
                className="rounded-[6px] border px-3.5 py-3 text-[12.5px]"
                style={{
                  borderColor: "var(--border)",
                  backgroundColor: "var(--bg-canvas)",
                  color: "var(--ink-muted)",
                }}
              >
                正在读取数据主目录状态…
              </div>
            ) : storageDirs ? (
              <div
                className="rounded-[6px] border"
                style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
              >
                <div className="space-y-2 px-3.5 py-3">
                  <div className="flex flex-wrap items-start justify-between gap-2">
                    <div className="min-w-0 flex-1 space-y-0.5">
                      <div className="flex flex-wrap items-center gap-1.5">
                        <span className="text-[13px] font-semibold" style={{ color: "var(--ink)" }}>
                          当前主目录
                        </span>
                        <span
                          className="rounded-[4px] border px-1.5 py-0 text-[10.5px] font-medium"
                          style={
                            storageDirs.is_custom
                              ? {
                                  borderColor: "var(--accent)",
                                  backgroundColor: "var(--accent-soft)",
                                  color: "var(--accent)",
                                }
                              : {
                                  borderColor: "var(--border)",
                                  backgroundColor: "var(--bg-surface)",
                                  color: "var(--ink-muted)",
                                }
                          }
                        >
                          {storageDirs.is_custom ? "自定义" : "默认"}
                        </span>
                        {storageDirs.requires_restart && (
                          <span
                            className="rounded-[4px] border px-1.5 py-0 text-[10.5px] font-medium"
                            style={{
                              borderColor: "var(--warning)",
                              backgroundColor: "var(--warning-soft)",
                              color: "var(--warning)",
                            }}
                          >
                            切换后建议重启
                          </span>
                        )}
                      </div>
                      <div
                        className="selectable truncate pt-0.5 font-mono text-[12.5px]"
                        style={{ color: "var(--ink)" }}
                        title={storageDirs.current_path}
                      >
                        {storageDirs.current_path}
                      </div>
                      {storageDirs.is_custom && (
                        <div
                          className="selectable truncate font-mono text-[11px]"
                          style={{ color: "var(--ink-muted)" }}
                          title={storageDirs.default_path}
                        >
                          默认路径：{storageDirs.default_path}
                        </div>
                      )}
                      <div
                        className="selectable truncate font-mono text-[11px]"
                        style={{ color: "var(--ink-muted)" }}
                        title={storageDirs.bootstrap_config_path}
                      >
                        引导配置：{storageDirs.bootstrap_config_path}
                      </div>
                    </div>

                    <div className="flex shrink-0 items-center gap-1.5">
                      <button
                        type="button"
                        disabled={pickingStorageDir || switchingDir}
                        onClick={onPickStorageDir}
                        className="btn-base btn-secondary btn-sm"
                      >
                        <FolderOpen size={12} />
                        <span>{pickingStorageDir ? "选择中…" : "更改主目录…"}</span>
                      </button>
                      <button
                        type="button"
                        disabled={switchingDir}
                        onClick={() =>
                          editingStoragePathOpen
                            ? onToggleEditStoragePath(false)
                            : onToggleEditStoragePath(true, storageDirs.current_path)
                        }
                        className="btn-base btn-ghost btn-sm"
                        title="手动输入主目录路径"
                      >
                        <Pencil size={12} />
                        <span>输入路径</span>
                      </button>
                      {storageDirs.is_custom && (
                        <button
                          type="button"
                          disabled={switchingDir}
                          onClick={() => onOpenStorageSwitchModal(null)}
                          className="btn-base btn-ghost btn-sm"
                          style={{ color: "var(--accent)" }}
                        >
                          <RotateCcw size={12} />
                          <span>恢复默认</span>
                        </button>
                      )}
                    </div>
                  </div>

                  {editingStoragePathOpen && (
                    <div className="flex items-center gap-2 pt-1">
                      <input
                        type="text"
                        value={editingStoragePath}
                        onChange={(e) => onChangeEditingStoragePath(e.target.value)}
                        onKeyDown={(e) => {
                          if (e.nativeEvent.isComposing || e.nativeEvent.keyCode === 229) return;
                          if (e.key === "Enter" && editingStoragePath.trim()) {
                            e.preventDefault();
                            onOpenStorageSwitchModal(editingStoragePath);
                          } else if (e.key === "Escape") {
                            e.preventDefault();
                            onToggleEditStoragePath(false);
                          }
                        }}
                        placeholder="输入目标数据主目录绝对路径…"
                        spellCheck={false}
                        autoComplete="off"
                        className="input-desktop flex-1 font-mono text-[12px]"
                      />
                      <button
                        type="button"
                        disabled={!editingStoragePath.trim() || switchingDir}
                        onClick={() => onOpenStorageSwitchModal(editingStoragePath)}
                        className="btn-base btn-primary btn-sm shrink-0"
                      >
                        下一步
                      </button>
                      <button
                        type="button"
                        onClick={() => onToggleEditStoragePath(false)}
                        className="btn-base btn-ghost btn-sm shrink-0"
                      >
                        取消
                      </button>
                    </div>
                  )}
                </div>
              </div>
            ) : null}
          </section>

          <section className="space-y-3 border-t pt-5" style={{ borderColor: "var(--border)" }}>
            <div>
              <h2 className="text-[14px] font-semibold">本地个人文档目录（.md / .txt / .docx / .pdf）</h2>
              <p className="text-[12px]" style={{ color: "var(--ink-secondary)" }}>
                自动忽略 .DS_Store 等隐藏文件，添加目录或更新写作文件将自动触发/排队更新关注点。
              </p>
            </div>

            <div className="flex items-center gap-2">
              <button
                type="button"
                disabled={saving || pickingCorpusDir}
                onClick={onPickCorpusDir}
                className="btn-base btn-secondary shrink-0"
              >
                <FolderOpen size={13} />
                <span>{pickingCorpusDir ? "选择中…" : "选择本地目录"}</span>
              </button>
              <input
                type="text"
                aria-label="本地文档目录"
                disabled={saving}
                value={newCorpusDir}
                onChange={(e) => onChangeNewCorpusDir(e.target.value)}
                onKeyDown={(e) => {
                  if (e.nativeEvent.isComposing || e.nativeEvent.keyCode === 229) return;
                  if (e.key === "Enter" && newCorpusDir.trim()) {
                    e.preventDefault();
                    const val = newCorpusDir;
                    onChangeNewCorpusDir("");
                    onAddCorpusDir(val);
                  }
                }}
                placeholder="或手动输入/粘贴本地文档目录绝对路径…"
                spellCheck={false}
                className="input-desktop flex-1 font-mono text-[12px]"
              />
              <button
                type="button"
                disabled={saving || !newCorpusDir.trim()}
                onClick={() => {
                  const val = newCorpusDir;
                  onChangeNewCorpusDir("");
                  onAddCorpusDir(val);
                }}
                className="btn-base btn-secondary shrink-0"
              >
                <FolderPlus size={13} />
                <span>添加路径</span>
              </button>
            </div>

            <div className="space-y-1.5">
              {settings.corpus_dirs.length === 0 && (
                <div
                  className="rounded-[5px] border px-3 py-2 text-[12px]"
                  style={{
                    borderColor: "var(--border)",
                    backgroundColor: "var(--bg-canvas)",
                    color: "var(--ink-muted)",
                  }}
                >
                  暂未添加本地个人文档目录，点击「选择本地目录」选择存放文章、演讲稿或笔记的文件夹。
                </div>
              )}
              {settings.corpus_dirs.map((dir, i) => (
                <div
                  key={dir}
                  className="flex items-center justify-between rounded-[5px] border px-3 py-1.5 text-[12px]"
                  style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
                >
                  <span className="selectable truncate font-mono">{dir}</span>
                  <button
                    type="button"
                    disabled={saving}
                    onClick={() => onRemoveCorpusDir(i)}
                    className="btn-base btn-ghost btn-sm px-1"
                    aria-label="移除本地文档目录"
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
              <button
                type="button"
                disabled={saving || pickingSkillDir}
                onClick={onPickSkillDir}
                className="btn-base btn-secondary shrink-0"
              >
                <FolderOpen size={13} />
                <span>{pickingSkillDir ? "选择中…" : "选择本地目录"}</span>
              </button>
              <input
                type="text"
                aria-label="Skills 目录"
                disabled={saving}
                value={newSkillDir}
                onChange={(e) => onChangeNewSkillDir(e.target.value)}
                onKeyDown={(e) => {
                  if (e.nativeEvent.isComposing || e.nativeEvent.keyCode === 229) return;
                  if (e.key === "Enter" && newSkillDir.trim()) {
                    e.preventDefault();
                    const val = newSkillDir;
                    onChangeNewSkillDir("");
                    onAddSkillDir(val);
                  }
                }}
                placeholder="或手动输入/粘贴自定义 SKILL.md 目录路径…"
                spellCheck={false}
                className="input-desktop flex-1 font-mono text-[12px]"
              />
              <button
                type="button"
                disabled={saving || !newSkillDir.trim()}
                onClick={() => {
                  const val = newSkillDir;
                  onChangeNewSkillDir("");
                  onAddSkillDir(val);
                }}
                className="btn-base btn-secondary shrink-0"
              >
                <FolderPlus size={13} />
                <span>挂载路径</span>
              </button>
            </div>
            <div className="space-y-1.5">
              {settings.skill_dirs.map((dir, i) => (
                <div
                  key={dir}
                  className="flex items-center justify-between rounded-[5px] border px-3 py-1.5 text-[12px]"
                  style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
                >
                  <span className="selectable truncate font-mono">{dir}</span>
                  {i === 0 ? (
                    <span className="shrink-0 text-[11px]" style={{ color: "var(--ink-muted)" }}>
                      内置默认
                    </span>
                  ) : (
                    <button
                      type="button"
                      disabled={saving}
                      onClick={() => onRemoveSkillDir(i)}
                      className="btn-base btn-ghost btn-sm px-1"
                      aria-label="移除 Skills 目录"
                    >
                      <Trash2 size={12} />
                    </button>
                  )}
                </div>
              ))}
            </div>
          </section>
        </div>
      )}

      {activeTab === "appearance" && (
        <div className="space-y-5">
          {!appearance ? (
            <div className="py-4 text-[13px]" style={{ color: "var(--ink-muted)" }}>
              正在读取界面与 Widget 设置…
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
                    <h2 className="text-[14px] font-semibold">外观与窗口行为</h2>
                    <p className="mt-0.5 text-[12px]" style={{ color: "var(--ink-secondary)" }}>
                      所有改动立即生效并自动保存，不影响未保存草稿。
                    </p>
                  </div>
                  <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
                    <label className="block text-[12px]">
                      外观模式
                      <select
                        value={appearance.theme}
                        onChange={(e) => {
                          void onApplyAppearancePatch({ theme: e.target.value as ThemePreference });
                        }}
                        className="input-desktop mt-1 w-full"
                      >
                        <optgroup label="默认与系统">
                          {THEME_OPTIONS.filter((opt) => opt.group === "default").map((opt) => (
                            <option key={opt.value} value={opt.value}>
                              {opt.label}
                            </option>
                          ))}
                        </optgroup>
                        <optgroup label="Ropad 内建主题">
                          {THEME_OPTIONS.filter((opt) => opt.group === "ropad").map((opt) => (
                            <option key={opt.value} value={opt.value}>
                              {opt.label}
                            </option>
                          ))}
                        </optgroup>
                      </select>
                    </label>
                    {(() => {
                      const activeMeta =
                        THEME_OPTIONS.find((opt) => opt.value === appearance.theme) ??
                        THEME_OPTIONS[0];
                      return (
                        <div className="flex flex-col justify-end text-[12px]">
                          <span style={{ color: "var(--ink-secondary)" }}>当前色板预览</span>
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
                    <span>关闭主窗口时最小化到系统托盘常驻</span>
                  </label>
                </section>

                <section
                  className="space-y-3 rounded-[6px] border p-4"
                  style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
                >
                  <div className="flex items-center justify-between gap-3">
                    <div>
                      <h2 className="text-[14px] font-semibold">主界面字体与字号</h2>
                      <p className="mt-0.5 text-[12px]" style={{ color: "var(--ink-secondary)" }}>
                        等比缩放主窗口全局文字，保持控件间距与桌面布局密度稳定。
                      </p>
                    </div>
                    <button
                      type="button"
                      onClick={() => {
                        onChangeUiFontCustom(false, "");
                        void onApplyAppearancePatch(
                          { ui_font_family: "", ui_font_size: 13 },
                          "已恢复主界面默认字体与字号"
                        );
                      }}
                      className="btn-base btn-secondary btn-sm shrink-0"
                    >
                      <RotateCcw size={12} />
                      <span>恢复默认</span>
                    </button>
                  </div>

                  <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
                    <label className="block text-[12px]">
                      界面字体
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
                        {FONT_FAMILY_PRESETS.map((p) => (
                          <option key={p.label} value={p.value}>
                            {p.label}
                          </option>
                        ))}
                        <option value={CUSTOM_FONT_OPTION}>自定义字体…</option>
                      </select>
                    </label>

                    <div className="block text-[12px]">
                      <div className="flex items-center justify-between">
                        <span>基准字号（11px – 18px）</span>
                        <span className="font-medium tabular-nums" style={{ color: "var(--ink)" }}>
                          {formatFontSizeLabel(appearance.ui_font_size ?? 13)}
                        </span>
                      </div>
                      <input
                        type="range"
                        aria-label="主界面基准字号"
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
                        aria-label="自定义主界面字体名称"
                        value={uiFontCustomDraft}
                        onChange={(e) => onChangeUiFontCustom(true, e.target.value)}
                        onKeyDown={(e) => {
                          if (e.key === "Enter") {
                            void onApplyAppearancePatch({
                              ui_font_family: uiFontCustomDraft.trim(),
                            });
                          }
                        }}
                        placeholder="输入系统已安装字体名，如 LXGW WenKai 或 HarmonyOS Sans SC"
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
                        应用字体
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
                      <h2 className="text-[14px] font-semibold">桌面 Widget</h2>
                      <p className="mt-0.5 text-[12px]" style={{ color: "var(--ink-secondary)" }}>
                        在桌面壁纸层无边框分页轮播当天未读 RSS 与主动搜索条目，左键打开原文，右键在主界面浏览，小组件点击与主窗口未读状态保持隔离。
                      </p>
                    </div>
                    <button
                      type="button"
                      onClick={() =>
                        void onApplyAppearancePatch(
                          { reset_widget_bounds: true },
                          "已重置桌面 Widget 位置与默认大小"
                        )
                      }
                      className="btn-base btn-secondary btn-sm shrink-0"
                    >
                      <RotateCcw size={12} />
                      <span>重置位置与大小</span>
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
                    <span>显示桌面 Widget</span>
                  </label>

                  <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
                    <label className="block text-[12px]">
                      播放内容
                      <select
                        aria-label="桌面 Widget 播放内容"
                        value={appearance.widget_feed_mode}
                        onChange={(e) => {
                          const nextMode =
                            e.target.value === "recommended" ? "recommended" : "all";
                          void onApplyAppearancePatch({ widget_feed_mode: nextMode });
                        }}
                        className="input-desktop mt-1 w-full"
                      >
                        <option value="all">今日全部（RSS + 主动搜索，默认）</option>
                        <option value="recommended">今日推荐（RSS + 主动搜索）</option>
                      </select>
                    </label>

                    <label className="block text-[12px]">
                      翻页时间（2 – 300 秒）
                      <div className="mt-1 flex items-center gap-1.5">
                        <input
                          type="number"
                          aria-label="桌面 Widget 翻页时间（秒）"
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
                          秒
                        </span>
                      </div>
                    </label>
                  </div>

                  <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
                    <label className="block text-[12px]">
                      Widget 字体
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
                        {FONT_FAMILY_PRESETS.map((p) => (
                          <option key={p.label} value={p.value}>
                            {p.label}
                          </option>
                        ))}
                        <option value={CUSTOM_FONT_OPTION}>自定义字体…</option>
                      </select>
                    </label>

                    <div className="block text-[12px]">
                      <div className="flex items-center justify-between">
                        <span>Widget 字号（11px – 24px）</span>
                        <span className="font-medium tabular-nums" style={{ color: "var(--ink)" }}>
                          {formatFontSizeLabel(appearance.widget_font_size ?? 14)}
                        </span>
                      </div>
                      <input
                        type="range"
                        aria-label="桌面 Widget 字号"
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
                        最小尺寸锁定 {widgetMetrics.minWidth}×{widgetMetrics.minHeight}px（保证至少 2 条 × 每行 20 字）
                      </div>
                    </div>
                  </div>

                  {widgetFontCustomOpen && (
                    <div className="flex items-center gap-2 pt-0.5">
                      <input
                        type="text"
                        aria-label="自定义 Widget 字体名称"
                        value={widgetFontCustomDraft}
                        onChange={(e) => onChangeWidgetFontCustom(true, e.target.value)}
                        onKeyDown={(e) => {
                          if (e.key === "Enter") {
                            void onApplyAppearancePatch({
                              widget_font_family: widgetFontCustomDraft.trim(),
                            });
                          }
                        }}
                        placeholder="输入系统已安装字体名，如 LXGW WenKai 或 PingFang SC"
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
                        应用字体
                      </button>
                    </div>
                  )}
                </section>
              </>
            );
          })()}
        </div>
      )}
    </div>
  );
}

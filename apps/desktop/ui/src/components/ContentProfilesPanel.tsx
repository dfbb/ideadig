import { type KeyboardEvent, type ReactNode, useState } from "react";
import { AlertCircle, ChevronRight, Copy, FolderInput, Pencil, RotateCcw, Trash2 } from "lucide-react";
import type { ContentProfileDto, ContentProfileRulesDto, ContentProfilesStateDto } from "../lib/types";
import { Modal } from "./Modal";

type PromptDocField = "match_md" | "analysis_md" | "enrichment_md";

interface PromptEditModalState {
  profileId: string;
  profileLabel: string;
  isBuiltin: boolean;
  field: PromptDocField;
  title: string;
  filename: string;
  draft: string;
}

const PROMPT_DOCS: Array<{ field: PromptDocField; title: string; filename: string }> = [
  { field: "match_md", title: "路由规则", filename: "match.md" },
  { field: "analysis_md", title: "打分规则", filename: "analysis.md" },
  { field: "enrichment_md", title: "富化规则", filename: "enrichment.md" },
];

export interface ContentProfilesPanelProps {
  state: ContentProfilesStateDto;
  selectedId: string | null;
  onSelectId: (id: string) => void;
  onCommitRules: (next: ContentProfilesStateDto) => void;
  onScheduleRulesSave: (next: ContentProfilesStateDto) => void;
  onFlushRulesSave: () => void;
  onSavePrompt: (
    id: string,
    patch: Partial<Pick<ContentProfileDto, "match_md" | "analysis_md" | "enrichment_md">>
  ) => Promise<void>;
  onClone: (sourceId: string, newId: string, newName: string) => Promise<void>;
  onDelete: (id: string) => Promise<void>;
  onImport: () => Promise<void>;
  rulesValidationError?: string | null;
  renderScoringRulesSection?: (profileId: string) => ReactNode;
}

const ORIGIN_META: Record<string, { label: string; bg: string; color: string }> = {
  builtin: { label: "内置", bg: "var(--bg-subtle)", color: "var(--ink-secondary)" },
  override: { label: "已覆盖", bg: "var(--warning-soft)", color: "var(--warning)" },
  custom: { label: "自定义", bg: "var(--accent-soft)", color: "var(--accent)" },
};

const PROFILE_ID_REGEX = /^[a-z][a-z0-9_-]*$/;

function getOriginMeta(origin: string) {
  return ORIGIN_META[origin] ?? ORIGIN_META.custom;
}

function parseOptionalFloat(raw: string): number | null | undefined {
  if (raw.trim() === "") return null;
  const val = Number(raw);
  return Number.isFinite(val) ? val : undefined;
}

function parseOptionalInt(raw: string): number | null | undefined {
  if (raw.trim() === "") return null;
  const val = Number.parseInt(raw, 10);
  return Number.isFinite(val) && val >= 1 ? val : undefined;
}

function parseRequiredFloat(raw: string): number | undefined {
  if (raw.trim() === "") return undefined;
  const val = Number(raw);
  return Number.isFinite(val) ? val : undefined;
}

function parseRequiredInt(raw: string): number | undefined {
  if (raw.trim() === "") return undefined;
  const val = Number.parseInt(raw, 10);
  return Number.isFinite(val) && val >= 0 ? val : undefined;
}

export function ContentProfilesPanel({
  state,
  selectedId,
  onSelectId,
  onCommitRules,
  onScheduleRulesSave,
  onFlushRulesSave,
  onSavePrompt,
  onClone,
  onDelete,
  onImport,
  rulesValidationError = null,
  renderScoringRulesSection,
}: ContentProfilesPanelProps) {
  const [cloneSource, setCloneSource] = useState<ContentProfileDto | null>(null);
  const [cloneId, setCloneId] = useState("");
  const [cloneName, setCloneName] = useState("");
  const [cloneError, setCloneError] = useState<string | null>(null);
  const [confirmTarget, setConfirmTarget] = useState<ContentProfileDto | null>(null);
  const [promptModal, setPromptModal] = useState<PromptEditModalState | null>(null);
  const [promptModalError, setPromptModalError] = useState<string | null>(null);
  const [actionBusy, setActionBusy] = useState(false);

  const selected =
    state.profiles.find((p) => p.id === selectedId) ?? state.profiles[0] ?? null;
  const enabledProfiles = state.profiles.filter((p) => p.rules.enabled);
  const disabled = actionBusy;

  const buildRulesState = (profileId: string, patch: Partial<ContentProfileRulesDto>) => ({
    ...state,
    profiles: state.profiles.map((p) =>
      p.id === profileId ? { ...p, rules: { ...p.rules, ...patch } } : p
    ),
  });

  const commitProfileRules = (profileId: string, patch: Partial<ContentProfileRulesDto>) => {
    onCommitRules(buildRulesState(profileId, patch));
  };

  const scheduleProfileRules = (profileId: string, patch: Partial<ContentProfileRulesDto>) => {
    onScheduleRulesSave(buildRulesState(profileId, patch));
  };

  const handleNumberKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.key === "Enter") {
      e.preventDefault();
      onFlushRulesSave();
      e.currentTarget.blur();
    }
  };

  const openPromptModal = (
    profile: ContentProfileDto,
    doc: { field: PromptDocField; title: string; filename: string }
  ) => {
    setPromptModalError(null);
    setPromptModal({
      profileId: profile.id,
      profileLabel: profile.display_name || profile.name,
      isBuiltin: profile.origin === "builtin",
      field: doc.field,
      title: doc.title,
      filename: doc.filename,
      draft: profile[doc.field],
    });
  };

  const submitPromptModal = async () => {
    if (!promptModal || actionBusy) return;
    setPromptModalError(null);
    setActionBusy(true);
    try {
      await onSavePrompt(promptModal.profileId, { [promptModal.field]: promptModal.draft });
      setPromptModal(null);
    } catch (err) {
      setPromptModalError(String(err));
    } finally {
      setActionBusy(false);
    }
  };

  const openCloneDialog = (profile: ContentProfileDto) => {
    setCloneSource(profile);
    setCloneId(`${profile.id}-copy`);
    setCloneName(`${profile.display_name || profile.name} 副本`);
    setCloneError(null);
  };

  const submitClone = async () => {
    if (!cloneSource) return;
    const id = cloneId.trim();
    const name = cloneName.trim();
    if (!PROFILE_ID_REGEX.test(id)) {
      setCloneError("ID 须以小写字母开头，仅含小写字母、数字、下划线或连字符。");
      return;
    }
    if (state.profiles.some((p) => p.id === id)) {
      setCloneError(`已存在名为「${id}」的 Profile。`);
      return;
    }
    if (!name) {
      setCloneError("请输入显示名称。");
      return;
    }
    setCloneError(null);
    setActionBusy(true);
    try {
      await onClone(cloneSource.id, id, name);
      setCloneSource(null);
    } catch (err) {
      setCloneError(String(err));
    } finally {
      setActionBusy(false);
    }
  };

  const submitConfirmAction = async () => {
    if (!confirmTarget) return;
    setActionBusy(true);
    try {
      await onDelete(confirmTarget.id);
      setConfirmTarget(null);
    } finally {
      setActionBusy(false);
    }
  };

  const handleImportClick = async () => {
    setActionBusy(true);
    try {
      await onImport();
    } finally {
      setActionBusy(false);
    }
  };

  return (
    <div className="flex min-h-0 flex-1 flex-col overflow-hidden">
      {/* Global quota bar */}
      <div
        className="flex shrink-0 flex-wrap items-center gap-x-5 gap-y-2 border-b px-5 py-2 text-[12px]"
        style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
      >
        <label className="flex items-center gap-2">
          <span className="font-medium" style={{ color: "var(--ink-secondary)" }}>
            默认 Profile
          </span>
          <select
            className="input-desktop h-[24px] min-w-[140px] py-0 text-[12px]"
            disabled={disabled || enabledProfiles.length === 0}
            value={state.default_profile}
            onChange={(e) =>
              onCommitRules({ ...state, default_profile: e.target.value })
            }
          >
            {enabledProfiles.map((p) => (
              <option key={p.id} value={p.id}>
                {p.display_name || p.name}（{p.id}）
              </option>
            ))}
          </select>
        </label>

        <label className="flex items-center gap-2">
          <span className="font-medium" style={{ color: "var(--ink-secondary)" }}>
            每日总上限
          </span>
          <input
            type="number"
            min={1}
            max={500}
            step={1}
            disabled={disabled}
            className="input-desktop tabular-nums h-[24px] w-[72px] py-0 text-[12px]"
            value={state.daily_max_items}
            onChange={(e) => {
              const v = parseRequiredInt(e.target.value);
              if (v !== undefined) {
                onScheduleRulesSave({ ...state, daily_max_items: v });
              }
            }}
            onBlur={onFlushRulesSave}
            onKeyDown={handleNumberKeyDown}
          />
          <span style={{ color: "var(--ink-muted)" }}>条</span>
        </label>

        <label className="flex items-center gap-2">
          <span className="font-medium" style={{ color: "var(--ink-secondary)" }}>
            单话题占比上限
          </span>
          <input
            type="number"
            min={0.05}
            max={1}
            step={0.05}
            disabled={disabled}
            className="input-desktop tabular-nums h-[24px] w-[72px] py-0 text-[12px]"
            value={state.max_topic_ratio ?? 0.25}
            onChange={(e) => {
              const v = parseRequiredFloat(e.target.value);
              if (v !== undefined) {
                onScheduleRulesSave({ ...state, max_topic_ratio: v });
              }
            }}
            onBlur={onFlushRulesSave}
            onKeyDown={handleNumberKeyDown}
          />
          <span className="tabular-nums" style={{ color: "var(--ink-muted)" }}>
            （约 {Math.ceil(state.daily_max_items * (state.max_topic_ratio ?? 0.25))} 条/话题）
          </span>
        </label>
      </div>

      {/* Rules validation error banner */}
      {rulesValidationError && (
        <div
          role="alert"
          className="flex shrink-0 items-center gap-2 border-b px-5 py-1.5 text-[12px]"
          style={{
            borderColor: "var(--danger)",
            backgroundColor: "var(--danger-soft)",
            color: "var(--danger)",
          }}
        >
          <AlertCircle size={13} className="shrink-0" />
          <span>{rulesValidationError}（修正后将自动保存）</span>
        </div>
      )}

      {/* Load errors banner */}
      {state.load_errors.length > 0 && (
        <div
          role="alert"
          className="flex shrink-0 items-start gap-2 border-b px-5 py-2 text-[12px]"
          style={{
            borderColor: "var(--danger)",
            backgroundColor: "var(--danger-soft)",
            color: "var(--danger)",
          }}
        >
          <AlertCircle size={14} className="mt-0.5 shrink-0" />
          <div className="min-w-0 space-y-0.5">
            {state.load_errors.map((err, idx) => (
              <div key={idx} className="break-all font-mono text-[11.5px]">
                {err}
              </div>
            ))}
          </div>
        </div>
      )}

      {/* Split pane: Left profile list | Right editor */}
      <div className="flex min-h-0 flex-1 overflow-hidden">
        {/* Left column */}
        <aside
          className="flex w-[240px] shrink-0 flex-col border-r"
          style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-sidebar)" }}
        >
          <div className="scroll-region flex-1 py-1.5" role="listbox" aria-label="内容 Profile 列表">
            {state.profiles.map((profile) => {
              const isSelected = selected?.id === profile.id;
              const isDefault = state.default_profile === profile.id;
              const meta = getOriginMeta(profile.origin);

              return (
                <div
                  key={profile.id}
                  role="option"
                  aria-selected={isSelected}
                  onClick={() => onSelectId(profile.id)}
                  className="list-row flex items-center gap-2 px-3 py-2 text-[12.5px]"
                  style={{
                    color: isSelected ? "var(--ink)" : "var(--ink-secondary)",
                    boxShadow: isSelected ? "inset 3px 0 var(--bg-selected-strong)" : undefined,
                  }}
                >
                  <div className="min-w-0 flex-1">
                    <div className="flex items-center gap-1.5">
                      <span className="truncate font-medium" style={{ color: "var(--ink)" }}>
                        {profile.display_name || profile.name}
                      </span>
                    </div>
                    <div className="mt-0.5 flex items-center gap-1.5">
                      <span
                        className="rounded-[3px] px-1.5 py-[1px] text-[10.5px] font-medium leading-tight"
                        style={{ backgroundColor: meta.bg, color: meta.color }}
                      >
                        {meta.label}
                      </span>
                      <span className="truncate font-mono text-[10.5px]" style={{ color: "var(--ink-muted)" }}>
                        {profile.id}
                      </span>
                    </div>
                  </div>

                  <input
                    type="checkbox"
                    aria-label={`启用 ${profile.display_name || profile.name}`}
                    checked={profile.rules.enabled}
                    disabled={disabled || (isDefault && profile.rules.enabled)}
                    title={isDefault ? "请先在上方切换默认 Profile 后再停用" : "启用或停用该 Profile"}
                    onClick={(e) => e.stopPropagation()}
                    onChange={(e) =>
                      commitProfileRules(profile.id, { enabled: e.target.checked })
                    }
                    className="h-3.5 w-3.5 shrink-0 accent-[var(--accent)]"
                  />
                </div>
              );
            })}
          </div>

          <div className="shrink-0 border-t p-2.5" style={{ borderColor: "var(--border)" }}>
            <button
              type="button"
              disabled={disabled}
              onClick={() => void handleImportClick()}
              className="btn-base btn-secondary btn-sm w-full"
            >
              <FolderInput size={12} />
              <span>导入 Horizon Profile</span>
            </button>
          </div>
        </aside>

        {/* Right column */}
        <div className="scroll-region flex-1 px-6 py-5" style={{ backgroundColor: "var(--bg-surface)" }}>
          {!selected ? (
            <div className="text-[13px]" style={{ color: "var(--ink-muted)" }}>
              暂无可用的 Content Profile。
            </div>
          ) : (
            <div className="mx-auto max-w-[920px] space-y-5">
              {/* Header & actions */}
              <div
                className="flex flex-wrap items-start justify-between gap-3 border-b pb-3"
                style={{ borderColor: "var(--border)" }}
              >
                <div className="min-w-0">
                  <div className="flex flex-wrap items-center gap-2">
                    <h2 className="text-[15px] font-semibold" style={{ color: "var(--ink)" }}>
                      {selected.display_name || selected.name}
                    </h2>
                    <span
                      className="rounded-[3px] px-1.5 py-[1px] text-[11px] font-medium"
                      style={{
                        backgroundColor: getOriginMeta(selected.origin).bg,
                        color: getOriginMeta(selected.origin).color,
                      }}
                    >
                      {getOriginMeta(selected.origin).label}
                    </span>
                    <code
                      className="selectable font-mono text-[11.5px]"
                      style={{ color: "var(--ink-muted)" }}
                    >
                      {selected.id}
                    </code>
                    {state.default_profile === selected.id && (
                      <span
                        className="rounded-[3px] border px-1.5 py-[1px] text-[10.5px]"
                        style={{ borderColor: "var(--border-strong)", color: "var(--ink-secondary)" }}
                      >
                        默认
                      </span>
                    )}
                  </div>
                  {selected.name !== selected.display_name && (
                    <div className="mt-0.5 text-[12px]" style={{ color: "var(--ink-muted)" }}>
                      {selected.name}
                    </div>
                  )}
                </div>

                <div className="flex items-center gap-1.5">
                  <button
                    type="button"
                    disabled={disabled}
                    onClick={() => openCloneDialog(selected)}
                    className="btn-base btn-secondary btn-sm"
                  >
                    <Copy size={12} />
                    <span>克隆</span>
                  </button>
                  {selected.origin === "override" && (
                    <button
                      type="button"
                      disabled={disabled}
                      onClick={() => setConfirmTarget(selected)}
                      className="btn-base btn-secondary btn-sm"
                    >
                      <RotateCcw size={12} />
                      <span>恢复内置</span>
                    </button>
                  )}
                  {(selected.origin === "builtin" || selected.origin === "custom") && (
                    <button
                      type="button"
                      disabled={disabled || state.default_profile === selected.id}
                      title={
                        state.default_profile === selected.id
                          ? "当前为默认 Profile，无法删除"
                          : selected.origin === "builtin"
                            ? "删除该内置 Profile"
                            : "删除该自定义 Profile"
                      }
                      onClick={() => setConfirmTarget(selected)}
                      className="btn-base btn-secondary btn-sm"
                      style={{ color: "var(--danger)" }}
                    >
                      <Trash2 size={12} />
                      <span>删除</span>
                    </button>
                  )}
                </div>
              </div>

              {/* Runtime rules */}
              <section className="space-y-3">
                <h3 className="text-[13px] font-semibold" style={{ color: "var(--ink)" }}>
                  运行时规则
                </h3>

                <div
                  className="grid grid-cols-1 gap-3 rounded-[6px] border p-3.5 md:grid-cols-2"
                  style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
                >
                  {/* Scoring & decay */}
                  <div className="space-y-2.5">
                    <div className="text-[11.5px] font-semibold" style={{ color: "var(--ink-secondary)" }}>
                      阈值与时间衰减
                    </div>
                    <div className="grid grid-cols-2 gap-2.5 text-[12px]">
                      <label className="flex flex-col gap-1">
                        <span style={{ color: "var(--ink-muted)" }}>最低通过分（可空，0–10）</span>
                        <input
                          type="number"
                          min={0}
                          max={10}
                          step={0.5}
                          disabled={disabled}
                          placeholder="不限"
                          className="input-desktop tabular-nums w-full"
                          value={selected.rules.min_score ?? ""}
                          onChange={(e) => {
                            const v = parseOptionalFloat(e.target.value);
                            if (v !== undefined) scheduleProfileRules(selected.id, { min_score: v });
                          }}
                          onBlur={onFlushRulesSave}
                          onKeyDown={handleNumberKeyDown}
                        />
                      </label>
                      <label className="flex flex-col gap-1">
                        <span style={{ color: "var(--ink-muted)" }}>半衰期（天，0.5–365）</span>
                        <input
                          type="number"
                          min={0.5}
                          max={365}
                          step={0.5}
                          disabled={disabled}
                          className="input-desktop tabular-nums w-full"
                          value={selected.rules.decay_half_life_days ?? ""}
                          onChange={(e) => {
                            const v = parseRequiredFloat(e.target.value);
                            if (v !== undefined) {
                              scheduleProfileRules(selected.id, { decay_half_life_days: v });
                            }
                          }}
                          onBlur={onFlushRulesSave}
                          onKeyDown={handleNumberKeyDown}
                        />
                      </label>
                    </div>
                  </div>

                  {/* Tools */}
                  <div className="space-y-2">
                    <div className="text-[11.5px] font-semibold" style={{ color: "var(--ink-secondary)" }}>
                      后台富化工具
                    </div>
                    <div className="flex flex-wrap items-center gap-x-4 gap-y-2 text-[12px]">
                      <label className="flex items-center gap-1.5">
                        <input
                          type="checkbox"
                          disabled={disabled}
                          checked={selected.rules.tools_web_search}
                          onChange={(e) =>
                            commitProfileRules(selected.id, { tools_web_search: e.target.checked })
                          }
                          className="h-3.5 w-3.5 accent-[var(--accent)]"
                        />
                        <code className="font-mono text-[11.5px]">web_search</code>
                      </label>
                      <label className="flex items-center gap-1.5">
                        <input
                          type="checkbox"
                          disabled={disabled}
                          checked={selected.rules.tools_history_search}
                          onChange={(e) =>
                            commitProfileRules(selected.id, { tools_history_search: e.target.checked })
                          }
                          className="h-3.5 w-3.5 accent-[var(--accent)]"
                        />
                        <code className="font-mono text-[11.5px]">history_search</code>
                      </label>
                    </div>
                    <label className="flex items-center gap-2 text-[12px]">
                      <span style={{ color: "var(--ink-muted)" }}>单条最大请求数（0–3）</span>
                      <input
                        type="number"
                        min={0}
                        max={3}
                        step={1}
                        disabled={disabled}
                        className="input-desktop tabular-nums w-[72px]"
                        value={selected.rules.tools_max_requests}
                        onChange={(e) => {
                          const v = parseRequiredInt(e.target.value);
                          if (v !== undefined) {
                            scheduleProfileRules(selected.id, {
                              tools_max_requests: Math.max(0, Math.min(3, v)),
                            });
                          }
                        }}
                        onBlur={onFlushRulesSave}
                        onKeyDown={handleNumberKeyDown}
                      />
                    </label>
                  </div>

                  {/* Per-profile quota */}
                  <div className="space-y-2 border-t pt-3 md:col-span-2" style={{ borderColor: "var(--border)" }}>
                    <div className="text-[11.5px] font-semibold" style={{ color: "var(--ink-secondary)" }}>
                      单 Profile 配额上限（留空则遵循全局默认值）
                    </div>
                    <div className="grid grid-cols-1 gap-2.5 text-[12px] sm:grid-cols-3">
                      <label className="flex flex-col gap-1">
                        <span style={{ color: "var(--ink-muted)" }}>每日上限（条）</span>
                        <input
                          type="number"
                          min={1}
                          max={500}
                          step={1}
                          disabled={disabled}
                          placeholder="不限"
                          className="input-desktop tabular-nums w-full"
                          value={selected.rules.quota_max_daily_items ?? ""}
                          onChange={(e) => {
                            const v = parseOptionalInt(e.target.value);
                            if (v !== undefined) {
                              scheduleProfileRules(selected.id, { quota_max_daily_items: v });
                            }
                          }}
                          onBlur={onFlushRulesSave}
                          onKeyDown={handleNumberKeyDown}
                        />
                      </label>
                      <label className="flex flex-col gap-1">
                        <span style={{ color: "var(--ink-muted)" }}>单话题占比（0–1）</span>
                        <input
                          type="number"
                          min={0.05}
                          max={1}
                          step={0.05}
                          disabled={disabled}
                          placeholder={`全局 ${state.max_topic_ratio}`}
                          className="input-desktop tabular-nums w-full"
                          value={selected.rules.quota_max_topic_ratio ?? ""}
                          onChange={(e) => {
                            const v = parseOptionalFloat(e.target.value);
                            if (v !== undefined) {
                              scheduleProfileRules(selected.id, { quota_max_topic_ratio: v });
                            }
                          }}
                          onBlur={onFlushRulesSave}
                          onKeyDown={handleNumberKeyDown}
                        />
                      </label>
                      <label className="flex flex-col gap-1">
                        <span style={{ color: "var(--ink-muted)" }}>单来源上限（条）</span>
                        <input
                          type="number"
                          min={1}
                          max={500}
                          step={1}
                          disabled={disabled}
                          placeholder="不限"
                          className="input-desktop tabular-nums w-full"
                          value={selected.rules.quota_max_per_source ?? ""}
                          onChange={(e) => {
                            const v = parseOptionalInt(e.target.value);
                            if (v !== undefined) {
                              scheduleProfileRules(selected.id, { quota_max_per_source: v });
                            }
                          }}
                          onBlur={onFlushRulesSave}
                          onKeyDown={handleNumberKeyDown}
                        />
                      </label>
                    </div>
                  </div>
                </div>
              </section>

              {renderScoringRulesSection && renderScoringRulesSection(selected.id)}

              {/* Prompt Markdown documents (edit via confirmation modal) */}
              <section className="space-y-3">
                <div className="flex flex-wrap items-baseline justify-between gap-2">
                  <h3 className="text-[13px] font-semibold" style={{ color: "var(--ink)" }}>
                    Prompt 策略文档
                  </h3>
                  <span className="text-[11.5px]" style={{ color: "var(--ink-muted)" }}>
                    点击「编辑」在对话框中修改并确认保存
                  </span>
                </div>

                {PROMPT_DOCS.map((doc) => (
                  <div
                    key={doc.field}
                    className="rounded-[6px] border"
                    style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
                  >
                    <div
                      className="flex items-center justify-between gap-2 border-b px-3 py-2"
                      style={{ borderColor: "var(--border)" }}
                    >
                      <span className="text-[12px] font-medium" style={{ color: "var(--ink-secondary)" }}>
                        {doc.title}（<code className="font-mono text-[11.5px]">{doc.filename}</code>）
                      </span>
                      <button
                        type="button"
                        disabled={disabled}
                        onClick={() => openPromptModal(selected, doc)}
                        className="btn-base btn-secondary btn-sm"
                      >
                        <Pencil size={11} />
                        <span>编辑</span>
                      </button>
                    </div>
                    <pre
                      className="selectable m-0 max-h-[160px] overflow-auto whitespace-pre-wrap break-words px-3 py-2.5 font-mono text-[12px] leading-relaxed"
                      style={{ color: "var(--ink-secondary)" }}
                    >
                      {selected[doc.field] || "（空）"}
                    </pre>
                  </div>
                ))}
              </section>

              {/* Read-only definition_json disclosure */}
              <details
                className="group rounded-[6px] border"
                style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
              >
                <summary
                  className="flex items-center gap-1.5 px-3 py-2 text-[12px] font-medium"
                  style={{ color: "var(--ink-secondary)" }}
                >
                  <ChevronRight
                    size={13}
                    className="transition-transform group-open:rotate-90"
                  />
                  <span>
                    原始定义（<code className="font-mono text-[11.5px]">profile.json</code>，只读）
                  </span>
                </summary>
                <pre
                  className="selectable m-0 max-h-[320px] overflow-auto border-t p-3 font-mono text-[11.5px] leading-relaxed"
                  style={{ borderColor: "var(--border)", color: "var(--ink-secondary)" }}
                >
                  {selected.definition_json}
                </pre>
              </details>
            </div>
          )}
        </div>
      </div>

      {/* Clone modal */}
      {cloneSource && (
        <Modal
          labelledBy="cp-clone-modal-title"
          onDismiss={() => {
            if (!actionBusy) setCloneSource(null);
          }}
        >
          <div
            className="w-full max-w-[420px] rounded-[8px] border p-4 shadow-lg"
            style={{ backgroundColor: "var(--bg-surface)", borderColor: "var(--border-strong)" }}
          >
            <h2 id="cp-clone-modal-title" className="mb-3 text-[14px] font-semibold">
              克隆 Profile：{cloneSource.display_name || cloneSource.name}
            </h2>
            <div className="space-y-2.5 text-[12.5px]">
              <label className="block space-y-1">
                <span style={{ color: "var(--ink-secondary)" }}>新 ID</span>
                <input
                  type="text"
                  autoFocus
                  value={cloneId}
                  onChange={(e) => setCloneId(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.nativeEvent.isComposing || e.nativeEvent.keyCode === 229) return;
                    if (e.key === "Enter") {
                      e.preventDefault();
                      void submitClone();
                    }
                  }}
                  placeholder="例如：my-tech-news"
                  className="input-desktop w-full font-mono"
                />
              </label>
              <label className="block space-y-1">
                <span style={{ color: "var(--ink-secondary)" }}>显示名称</span>
                <input
                  type="text"
                  value={cloneName}
                  onChange={(e) => setCloneName(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.nativeEvent.isComposing || e.nativeEvent.keyCode === 229) return;
                    if (e.key === "Enter") {
                      e.preventDefault();
                      void submitClone();
                    }
                  }}
                  placeholder="例如：我的科技新闻"
                  className="input-desktop w-full"
                />
              </label>
              {cloneError && (
                <div role="alert" className="text-[12px]" style={{ color: "var(--danger)" }}>
                  {cloneError}
                </div>
              )}
            </div>
            <div className="mt-4 flex items-center justify-end gap-2">
              <button
                type="button"
                disabled={actionBusy}
                onClick={() => setCloneSource(null)}
                className="btn-base btn-secondary btn-sm"
              >
                取消
              </button>
              <button
                type="button"
                disabled={actionBusy}
                onClick={() => void submitClone()}
                className="btn-base btn-primary btn-sm"
              >
                {actionBusy ? "创建中…" : "确认克隆"}
              </button>
            </div>
          </div>
        </Modal>
      )}

      {/* Prompt Edit Confirmation Modal */}
      {promptModal && (() => {
        const activeP = state?.profiles.find((p) => p.id === promptModal.profileId);
        const origText = activeP
          ? promptModal.field === "match_md"
            ? activeP.match_md
            : promptModal.field === "analysis_md"
              ? activeP.analysis_md
              : activeP.enrichment_md
          : "";
        const isDirtyPrompt = promptModal.draft !== origText;
        const tryClosePromptModal = () => {
          if (actionBusy) return;
          if (isDirtyPrompt && !promptModalError?.includes("再次点击")) {
            setPromptModalError("内容已修改尚未保存，再次点击「取消」或按 Esc 将放弃修改。");
            return;
          }
          setPromptModalError("");
          setPromptModal(null);
        };
        return (
        <Modal
          labelledBy="cp-prompt-modal-title"
          onDismiss={tryClosePromptModal}
        >
          <div
            className="w-full max-w-[760px] rounded-[8px] border p-4 shadow-lg"
            style={{ backgroundColor: "var(--bg-surface)", borderColor: "var(--border-strong)" }}
          >
            <div className="mb-2 flex flex-wrap items-baseline justify-between gap-2">
              <h2 id="cp-prompt-modal-title" className="text-[14px] font-semibold">
                编辑 {promptModal.profileLabel} · {promptModal.title}（
                <code className="font-mono text-[12.5px]">{promptModal.filename}</code>）
              </h2>
              {promptModal.isBuiltin && (
                <span className="text-[11.5px]" style={{ color: "var(--ink-muted)" }}>
                  保存后将生成本地覆盖副本，可随时「恢复内置」
                </span>
              )}
            </div>
            <textarea
              rows={16}
              autoFocus
              disabled={actionBusy}
              aria-label={`${promptModal.filename} 编辑区`}
              value={promptModal.draft}
              onChange={(e) => {
                setPromptModalError("");
                setPromptModal((prev) => (prev ? { ...prev, draft: e.target.value } : prev));
              }}
              onKeyDown={(e) => {
                if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "s") {
                  e.preventDefault();
                  void submitPromptModal();
                }
              }}
              className="textarea-desktop w-full font-mono text-[12.5px] leading-relaxed"
            />
            {promptModalError && (
              <div role="alert" className="mt-2 text-[12px]" style={{ color: "var(--danger)" }}>
                {promptModalError}
              </div>
            )}
            <div className="mt-3 flex items-center justify-end gap-2">
              <button
                type="button"
                disabled={actionBusy}
                onClick={tryClosePromptModal}
                className="btn-base btn-secondary btn-sm"
              >
                取消
              </button>
              <button
                type="button"
                disabled={actionBusy}
                onClick={() => void submitPromptModal()}
                className="btn-base btn-primary btn-sm"
              >
                {actionBusy ? "保存中…" : "确认并保存"}
              </button>
            </div>
          </div>
        </Modal>
        );
      })()}

      {/* Delete / Restore confirm modal */}
      {confirmTarget && (
        <Modal
          labelledBy="cp-confirm-modal-title"
          onDismiss={() => {
            if (!actionBusy) setConfirmTarget(null);
          }}
        >
          <div
            className="w-full max-w-[400px] rounded-[8px] border p-4 shadow-lg"
            style={{ backgroundColor: "var(--bg-surface)", borderColor: "var(--border-strong)" }}
          >
            <h2 id="cp-confirm-modal-title" className="mb-2 text-[14px] font-semibold">
              {confirmTarget.origin === "override"
                ? "恢复内置版本"
                : confirmTarget.origin === "builtin"
                  ? "删除内置 Profile"
                  : "删除自定义 Profile"}
            </h2>
            <p className="mb-4 text-[12.5px] leading-relaxed" style={{ color: "var(--ink-secondary)" }}>
              {confirmTarget.origin === "override"
                ? `将删除「${confirmTarget.display_name || confirmTarget.name}」的本地覆盖文件，恢复为内置默认提示词。`
                : confirmTarget.origin === "builtin"
                  ? `确认删除内置 Profile「${confirmTarget.display_name || confirmTarget.name}」（${confirmTarget.id}）？删除后将从列表与规则中移除，并清理引用它的源路由。`
                  : `将永久删除「${confirmTarget.display_name || confirmTarget.name}」（${confirmTarget.id}）及其规则，并清理引用它的源路由。`}
            </p>
            <div className="flex items-center justify-end gap-2">
              <button
                type="button"
                disabled={actionBusy}
                onClick={() => setConfirmTarget(null)}
                className="btn-base btn-secondary btn-sm"
              >
                取消
              </button>
              <button
                type="button"
                disabled={actionBusy}
                onClick={() => void submitConfirmAction()}
                className="btn-base btn-sm"
                style={{
                  backgroundColor:
                    confirmTarget.origin === "override" ? "var(--accent)" : "var(--danger)",
                  color: "#FFFFFF",
                }}
              >
                {actionBusy
                  ? "处理中…"
                  : confirmTarget.origin === "override"
                    ? "确认恢复"
                    : "确认删除"}
              </button>
            </div>
          </div>
        </Modal>
      )}
    </div>
  );
}

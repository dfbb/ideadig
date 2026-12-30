import { ArrowRight, Check, Plus, Save, Sparkles, Trash2, X } from "lucide-react";
import type { TranslateFn } from "../../i18n";
import type { InterestsConfig } from "../../lib/types";
import type { SettingsSection } from "../settings/settingsState";

export const CUSTOM_KEYWORDS_DIR_ID = "__custom_keywords__";

export interface EditingKeywordState {
  dirId: string;
  nodeId: string;
  draft: string;
  isNew: boolean;
}

interface InterestsTabProps {
  interests: InterestsConfig | null;
  loadingInterests: boolean;
  saving: boolean;
  editingKeyword: EditingKeywordState | null;
  onEditingKeywordChange: (next: EditingKeywordState | null) => void;
  onEditInterests: (next: InterestsConfig) => void;
  onCommitKeyword: () => void;
  onDeleteKeyword: () => void;
  onCandidate: (candidateId: string, accept: boolean, directionId?: string) => void;
  onRequestDeleteDirection: (dirId: string, dirIdx: number, dirName: string, nodeCount: number) => void;
  onJumpSettings?: (section: SettingsSection) => void;
  t: TranslateFn;
  formatNumber: (value: number) => string;
}

export function InterestsTab({
  interests,
  loadingInterests,
  saving,
  editingKeyword,
  onEditingKeywordChange,
  onEditInterests,
  onCommitKeyword,
  onDeleteKeyword,
  onCandidate,
  onRequestDeleteDirection,
  onJumpSettings,
  t,
  formatNumber,
}: InterestsTabProps) {
  if (!interests) {
    return (
      <div className="p-6 text-[13px]" style={{ color: "var(--ink-muted)" }}>
        {loadingInterests ? t("profile.interests.loading") : t("profile.interests.emptyConfig")}
      </div>
    );
  }

  return (
    <div inert={saving} className="scroll-region flex-1 px-6 py-5">
      <div className="mx-auto w-full max-w-[1440px] space-y-5">
        {/* Pending discovered interest candidates banner */}
        {interests.pending_candidates.length > 0 && (
          <section
            className="rounded-[6px] border p-3.5"
            style={{
              borderColor: "var(--accent)",
              backgroundColor: "var(--accent-soft)",
            }}
          >
            <div className="mb-2 flex items-center gap-1.5 text-[12.5px] font-semibold" style={{ color: "var(--accent)" }}>
              <Sparkles size={13} />
              <span>{t("profile.interests.candidatesTitle")}</span>
            </div>
            <div className="space-y-2">
              {interests.pending_candidates.map((cand) => (
                <div
                  key={cand.id}
                  className="flex flex-wrap items-center justify-between gap-2 rounded-[5px] border px-3 py-2"
                  style={{
                    borderColor: "var(--border)",
                    backgroundColor: "var(--bg-surface)",
                  }}
                >
                  <div className="min-w-0 flex-1">
                    <div className="text-[13px] font-semibold">
                      {cand.proposed_name}{" "}
                      <span className="tabular-nums text-[11.5px] font-normal" style={{ color: "var(--ink-muted)" }}>
                        {t("profile.interests.novelty", {
                          pct: formatNumber(Math.round((cand.novel_signal ?? 0) * 100)),
                        })}
                      </span>
                    </div>
                    <div className="text-[12px]" style={{ color: "var(--ink-secondary)" }}>
                      {t("profile.interests.candidateRationale", {
                        rationale: cand.rationale,
                        source: cand.source_title,
                      })}
                    </div>
                  </div>
                  <div className="flex items-center gap-1.5">
                    <button
                      type="button"
                      onClick={() => onCandidate(cand.id, true, cand.suggested_direction_id)}
                      className="btn-base btn-primary btn-sm"
                    >
                      <Check size={12} />
                      <span>{t("profile.interests.accept")}</span>
                    </button>
                    <button
                      type="button"
                      onClick={() => onCandidate(cand.id, false)}
                      className="btn-base btn-secondary btn-sm"
                    >
                      <X size={12} />
                      <span>{t("profile.action.ignore")}</span>
                    </button>
                  </div>
                </div>
              ))}
            </div>
          </section>
        )}

        {/* Directions & Keyword Card Grid */}
        <div className="flex flex-wrap items-start justify-between gap-2">
          <div>
            <div className="flex flex-wrap items-center gap-2">
              <h2 className="text-[14px] font-semibold">{t("profile.interests.skeletonTitle")}</h2>
              <span
                className="rounded-[3px] px-1.5 py-[1px] text-[11px]"
                style={{ backgroundColor: "var(--bg-subtle)", color: "var(--ink-secondary)" }}
              >
                {t("profile.interests.scopeBadge")}
              </span>
            </div>
            <p className="mt-0.5 text-[12px]" style={{ color: "var(--ink-secondary)" }}>
              {t("profile.interests.skeletonDesc")}
            </p>
          </div>
          <button
            type="button"
            onClick={() =>
              onEditInterests({
                ...interests,
                directions: [
                  ...interests.directions,
                  {
                    id: `dir-${Date.now()}`,
                    name: t("profile.interests.defaultDirectionName"),
                    description: "",
                    nodes: [],
                  },
                ],
              })
            }
            className="btn-base btn-secondary btn-sm"
          >
            <Plus size={12} />
            <span>{t("profile.interests.addDirection")}</span>
          </button>
        </div>

        {/* Pinned non-deletable Custom Keywords section */}
        <section
          className="rounded-[6px] border p-4"
          style={{
            borderColor: "var(--border-strong)",
            backgroundColor: "var(--bg-canvas)",
          }}
        >
          <div className="mb-3 flex flex-wrap items-baseline justify-between gap-2">
            <div className="flex flex-wrap items-baseline gap-2">
              <h3 className="text-[13px] font-semibold" style={{ color: "var(--ink)" }}>
                {t("profile.customKeywords")}
              </h3>
              <span className="text-[12px]" style={{ color: "var(--ink-muted)" }}>
                {t("profile.interests.customKeywordsHint")}
              </span>
            </div>
          </div>

          <div className="flex flex-wrap items-center gap-2">
            {(interests.custom_keywords ?? []).map((node) => {
              const isEditing =
                editingKeyword?.dirId === CUSTOM_KEYWORDS_DIR_ID &&
                editingKeyword.nodeId === node.id &&
                !editingKeyword.isNew;

              if (isEditing) {
                return (
                  <div
                    key={node.id}
                    className="flex min-h-[32px] w-[220px] items-center gap-1 rounded-[6px] border px-2 py-0.5"
                    style={{
                      borderColor: "var(--accent)",
                      backgroundColor: "var(--bg-surface)",
                    }}
                  >
                    <input
                      type="text"
                      autoFocus
                      value={editingKeyword.draft}
                      onChange={(e) =>
                        onEditingKeywordChange({
                          ...editingKeyword,
                          draft: e.target.value,
                        })
                      }
                      onKeyDown={(e) => {
                        if (e.nativeEvent.isComposing || e.nativeEvent.keyCode === 229) return;
                        if (e.key === "Enter") {
                          e.preventDefault();
                          onCommitKeyword();
                        } else if (e.key === "Escape") {
                          e.preventDefault();
                          onEditingKeywordChange(null);
                        }
                      }}
                      placeholder={t("profile.interests.keywordPlaceholder")}
                      className="input-desktop h-[24px] min-w-0 flex-1 px-1.5 text-[12.5px]"
                    />
                    <button
                      type="button"
                      disabled={saving}
                      onClick={(e) => {
                        e.stopPropagation();
                        onCommitKeyword();
                      }}
                      className="btn-base btn-primary btn-sm shrink-0 px-1.5"
                      title={t("profile.interests.saveKeyword")}
                      aria-label={t("profile.interests.saveKeyword")}
                    >
                      <Save size={12} />
                    </button>
                    <button
                      type="button"
                      disabled={saving}
                      onClick={(e) => {
                        e.stopPropagation();
                        onDeleteKeyword();
                      }}
                      className="btn-base btn-ghost btn-sm shrink-0 px-1.5"
                      style={{ color: "var(--danger)" }}
                      title={t("profile.interests.deleteKeyword")}
                      aria-label={t("profile.interests.deleteKeyword")}
                    >
                      <Trash2 size={12} />
                    </button>
                  </div>
                );
              }

              return (
                <button
                  key={node.id}
                  type="button"
                  onClick={() =>
                    onEditingKeywordChange({
                      dirId: CUSTOM_KEYWORDS_DIR_ID,
                      nodeId: node.id,
                      draft: node.name,
                      isNew: false,
                    })
                  }
                  className="inline-flex min-h-[32px] items-center rounded-[6px] border px-3 py-1 text-left transition-colors hover:border-[var(--border-strong)] hover:bg-[var(--bg-hover)]"
                  style={{
                    borderColor: "var(--border)",
                    backgroundColor: "var(--bg-surface)",
                    color: "var(--ink)",
                  }}
                  title={t("profile.interests.editOrDeleteKeywordTitle")}
                >
                  <span className="text-[12.5px] font-medium leading-snug">
                    {node.name}
                  </span>
                </button>
              );
            })}

            {editingKeyword?.dirId === CUSTOM_KEYWORDS_DIR_ID && editingKeyword.isNew ? (
              <div
                className="flex min-h-[32px] w-[220px] items-center gap-1 rounded-[6px] border px-2 py-0.5"
                style={{
                  borderColor: "var(--accent)",
                  backgroundColor: "var(--bg-surface)",
                }}
              >
                <input
                  type="text"
                  autoFocus
                  value={editingKeyword.draft}
                  onChange={(e) =>
                    onEditingKeywordChange({
                      ...editingKeyword,
                      draft: e.target.value,
                    })
                  }
                  onKeyDown={(e) => {
                    if (e.nativeEvent.isComposing || e.nativeEvent.keyCode === 229) return;
                    if (e.key === "Enter") {
                      e.preventDefault();
                      onCommitKeyword();
                    } else if (e.key === "Escape") {
                      e.preventDefault();
                      onEditingKeywordChange(null);
                    }
                  }}
                  placeholder={t("profile.interests.newCustomKeywordPlaceholder")}
                  className="input-desktop h-[24px] min-w-0 flex-1 px-1.5 text-[12.5px]"
                />
                <button
                  type="button"
                  disabled={saving}
                  onClick={(e) => {
                    e.stopPropagation();
                    onCommitKeyword();
                  }}
                  className="btn-base btn-primary btn-sm shrink-0 px-1.5"
                  title={t("profile.interests.saveKeyword")}
                  aria-label={t("profile.interests.saveKeyword")}
                >
                  <Save size={12} />
                </button>
                <button
                  type="button"
                  disabled={saving}
                  onClick={(e) => {
                    e.stopPropagation();
                    onEditingKeywordChange(null);
                  }}
                  className="btn-base btn-ghost btn-sm shrink-0 px-1.5"
                  title={t("profile.interests.cancelAddTitle")}
                  aria-label={t("profile.interests.cancelAddAria")}
                >
                  <X size={12} />
                </button>
              </div>
            ) : (
              <button
                type="button"
                onClick={() =>
                  onEditingKeywordChange({
                    dirId: CUSTOM_KEYWORDS_DIR_ID,
                    nodeId: `custom-${Date.now()}`,
                    draft: "",
                    isNew: true,
                  })
                }
                className="inline-flex min-h-[32px] items-center justify-center gap-1 rounded-[6px] border border-dashed px-2.5 py-1 text-[12px] transition-colors hover:border-[var(--accent)] hover:text-[var(--accent)]"
                style={{
                  borderColor: "var(--border-strong)",
                  color: "var(--ink-muted)",
                  backgroundColor: "transparent",
                }}
              >
                <Plus size={13} />
                <span>{t("profile.interests.addKeyword")}</span>
              </button>
            )}
          </div>
        </section>

        {interests.directions.length === 0 && (
          <div
            className="flex flex-col items-center gap-2.5 rounded-[6px] border border-dashed p-6 text-center text-[12.5px]"
            style={{ borderColor: "var(--border)", color: "var(--ink-muted)" }}
          >
            <div>{t("profile.interests.emptyDirections")}</div>
            {onJumpSettings && (
              <button
                type="button"
                onClick={() => onJumpSettings("corpus")}
                className="btn-base btn-secondary btn-sm"
              >
                <span>{t("profile.interests.goToCorpusSettings")}</span>
                <ArrowRight size={12} />
              </button>
            )}
          </div>
        )}

        <div className="space-y-4">
          {interests.directions.map((dir, dIdx) => {
            const isAddingInDir =
              editingKeyword?.dirId === dir.id && editingKeyword.isNew;

            return (
              <section
                key={dir.id}
                className="rounded-[6px] border p-4"
                style={{
                  borderColor: "var(--border)",
                  backgroundColor: "var(--bg-canvas)",
                }}
              >
                <div className="mb-3 flex flex-wrap items-center gap-2">
                  <input
                    type="text"
                    value={dir.name}
                    onChange={(e) => {
                      const next = [...interests.directions];
                      next[dIdx] = { ...dir, name: e.target.value };
                      onEditInterests({ ...interests, directions: next });
                    }}
                    aria-label={t("profile.interests.directionNameAria")}
                    className="w-[220px] rounded-[5px] border border-transparent bg-transparent px-2 py-1 text-[13.5px] font-semibold transition-colors hover:border-[var(--border-strong)] focus:border-[var(--accent)] focus:bg-[var(--bg-surface)]"
                    style={{ color: "var(--ink)" }}
                  />
                  <input
                    type="text"
                    value={dir.description}
                    onChange={(e) => {
                      const next = [...interests.directions];
                      next[dIdx] = { ...dir, description: e.target.value };
                      onEditInterests({ ...interests, directions: next });
                    }}
                    aria-label={t("profile.interests.directionDescAria")}
                    placeholder={t("profile.interests.directionDescPlaceholder")}
                    className="min-w-[200px] flex-1 rounded-[5px] border border-transparent bg-transparent px-2 py-1 text-[12.5px] transition-colors hover:border-[var(--border-strong)] focus:border-[var(--accent)] focus:bg-[var(--bg-surface)]"
                    style={{ color: "var(--ink-secondary)" }}
                  />
                  <button
                    type="button"
                    onClick={() => onRequestDeleteDirection(dir.id, dIdx, dir.name, dir.nodes.length)}
                    className="btn-base btn-ghost btn-sm px-1.5"
                    title={t("profile.interests.deleteDirection")}
                    aria-label={t("profile.interests.deleteDirection")}
                  >
                    <Trash2 size={13} />
                  </button>
                </div>

                <div className="flex flex-wrap items-center gap-2">
                  {dir.nodes.map((node) => {
                    const isEditing =
                      editingKeyword?.dirId === dir.id &&
                      editingKeyword.nodeId === node.id &&
                      !editingKeyword.isNew;

                    if (isEditing) {
                      return (
                        <div
                          key={node.id}
                          className="flex min-h-[32px] w-[220px] items-center gap-1 rounded-[6px] border px-2 py-0.5"
                          style={{
                            borderColor: "var(--accent)",
                            backgroundColor: "var(--bg-surface)",
                          }}
                        >
                          <input
                            type="text"
                            autoFocus
                            value={editingKeyword.draft}
                            onChange={(e) =>
                              onEditingKeywordChange({
                                ...editingKeyword,
                                draft: e.target.value,
                              })
                            }
                            onKeyDown={(e) => {
                              if (e.nativeEvent.isComposing || e.nativeEvent.keyCode === 229) return;
                              if (e.key === "Enter") {
                                e.preventDefault();
                                onCommitKeyword();
                              } else if (e.key === "Escape") {
                                e.preventDefault();
                                onEditingKeywordChange(null);
                              }
                            }}
                            placeholder={t("profile.interests.keywordPlaceholder")}
                            className="input-desktop h-[24px] min-w-0 flex-1 px-1.5 text-[12.5px]"
                          />
                          <button
                            type="button"
                            disabled={saving}
                            onClick={(e) => {
                              e.stopPropagation();
                              onCommitKeyword();
                            }}
                            className="btn-base btn-primary btn-sm shrink-0 px-1.5"
                            title={t("profile.interests.saveKeyword")}
                            aria-label={t("profile.interests.saveKeyword")}
                          >
                            <Save size={12} />
                          </button>
                          <button
                            type="button"
                            disabled={saving}
                            onClick={(e) => {
                              e.stopPropagation();
                              onDeleteKeyword();
                            }}
                            className="btn-base btn-ghost btn-sm shrink-0 px-1.5"
                            style={{ color: "var(--danger)" }}
                            title={t("profile.interests.deleteKeyword")}
                            aria-label={t("profile.interests.deleteKeyword")}
                          >
                            <Trash2 size={12} />
                          </button>
                        </div>
                      );
                    }

                    return (
                      <button
                        key={node.id}
                        type="button"
                        onClick={() =>
                          onEditingKeywordChange({
                            dirId: dir.id,
                            nodeId: node.id,
                            draft: node.name,
                            isNew: false,
                          })
                        }
                        className="inline-flex min-h-[32px] items-center rounded-[6px] border px-3 py-1 text-left transition-colors hover:border-[var(--border-strong)] hover:bg-[var(--bg-hover)]"
                        style={{
                          borderColor: "var(--border)",
                          backgroundColor: "var(--bg-surface)",
                          color: "var(--ink)",
                        }}
                        title={t("profile.interests.editOrDeleteKeywordTitle")}
                      >
                        <span className="text-[12.5px] font-medium leading-snug">
                          {node.name}
                        </span>
                      </button>
                    );
                  })}

                  {isAddingInDir ? (
                    <div
                      className="flex min-h-[32px] w-[220px] items-center gap-1 rounded-[6px] border px-2 py-0.5"
                      style={{
                        borderColor: "var(--accent)",
                        backgroundColor: "var(--bg-surface)",
                      }}
                    >
                      <input
                        type="text"
                        autoFocus
                        value={editingKeyword.draft}
                        onChange={(e) =>
                          onEditingKeywordChange({
                            ...editingKeyword,
                            draft: e.target.value,
                          })
                        }
                        onKeyDown={(e) => {
                          if (e.nativeEvent.isComposing || e.nativeEvent.keyCode === 229) return;
                          if (e.key === "Enter") {
                            e.preventDefault();
                            onCommitKeyword();
                          } else if (e.key === "Escape") {
                            e.preventDefault();
                            onEditingKeywordChange(null);
                          }
                        }}
                        placeholder={t("profile.interests.newKeywordPlaceholder")}
                        className="input-desktop h-[24px] min-w-0 flex-1 px-1.5 text-[12.5px]"
                      />
                      <button
                        type="button"
                        disabled={saving}
                        onClick={(e) => {
                          e.stopPropagation();
                          onCommitKeyword();
                        }}
                        className="btn-base btn-primary btn-sm shrink-0 px-1.5"
                        title={t("profile.interests.saveKeyword")}
                        aria-label={t("profile.interests.saveKeyword")}
                      >
                        <Save size={12} />
                      </button>
                      <button
                        type="button"
                        disabled={saving}
                        onClick={(e) => {
                          e.stopPropagation();
                          onEditingKeywordChange(null);
                        }}
                        className="btn-base btn-ghost btn-sm shrink-0 px-1.5"
                        title={t("profile.interests.cancelAddTitle")}
                        aria-label={t("profile.interests.cancelAddAria")}
                      >
                        <X size={12} />
                      </button>
                    </div>
                  ) : (
                    <button
                      type="button"
                      onClick={() =>
                        onEditingKeywordChange({
                          dirId: dir.id,
                          nodeId: `node-${Date.now()}`,
                          draft: "",
                          isNew: true,
                        })
                      }
                      className="inline-flex min-h-[32px] items-center justify-center gap-1 rounded-[6px] border border-dashed px-2.5 py-1 text-[12px] transition-colors hover:border-[var(--accent)] hover:text-[var(--accent)]"
                      style={{
                        borderColor: "var(--border-strong)",
                        color: "var(--ink-muted)",
                        backgroundColor: "transparent",
                      }}
                    >
                      <Plus size={13} />
                      <span>{t("profile.interests.addKeyword")}</span>
                    </button>
                  )}
                </div>
              </section>
            );
          })}
        </div>
      </div>
    </div>
  );
}

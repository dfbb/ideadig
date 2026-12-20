import { useEffect, useState } from "react";
import { Check, Plus, Save, Sparkles, Trash2, X } from "lucide-react";
import {
  acceptInterestCandidate,
  getInterests,
  getMethodology,
  getProfile,
  resolveProfileSuggestion,
  saveInterests,
  saveMethodology,
  saveProfile,
} from "../lib/ipc";
import type { InterestsConfig, ProfileConfig, ProfileSuggestion } from "../lib/types";
import { MarkdownView } from "../components/MarkdownView";

interface ProfileViewProps {
  onNotify: (msg: string) => void;
  refreshToken?: number;
}

type ProfileTab = "interests" | "profile" | "methodology";

interface EditingKeywordState {
  dirId: string;
  nodeId: string;
  draft: string;
  isNew: boolean;
}

interface EditingStanceState {
  stanceId: string;
  draft: string;
  isNew: boolean;
}

const SUGGESTION_KIND_LABELS: Record<ProfileSuggestion["kind"], string> = {
  stance_add: "新增个人立场",
  stance_update: "更新个人立场",
  criterion_add: "新增判断标准",
  criterion_update: "更新判断标准",
  worldview_hint: "世界观建议",
  style_update: "写作风格更新",
};

function renderSuggestionKindLabel(kind: ProfileSuggestion["kind"]): string {
  return SUGGESTION_KIND_LABELS[kind] ?? kind;
}

export function ProfileView({ onNotify, refreshToken = 0 }: ProfileViewProps) {
  const [tab, setTab] = useState<ProfileTab>("interests");
  const [interests, setInterests] = useState<InterestsConfig | null>(null);
  const [loadingInterests, setLoadingInterests] = useState(true);
  const [profile, setProfile] = useState<ProfileConfig | null>(null);
  const [loadingProfile, setLoadingProfile] = useState(true);
  const [methodologyMd, setMethodologyMd] = useState("");
  const [methodologyUpdatedAt, setMethodologyUpdatedAt] = useState("");
  const [loadingMethodology, setLoadingMethodology] = useState(true);
  const [saving, setSaving] = useState(false);

  const [editingKeyword, setEditingKeyword] = useState<EditingKeywordState | null>(null);
  const [editingStance, setEditingStance] = useState<EditingStanceState | null>(null);

  // Load each slice independently and asynchronously so the page shell renders immediately.
  useEffect(() => {
    let cancelled = false;
    setLoadingInterests(true);
    setLoadingProfile(true);
    setLoadingMethodology(true);

    getInterests()
      .then((intCfg) => {
        if (!cancelled) setInterests(intCfg);
      })
      .catch((err) => {
        if (!cancelled) onNotify(`加载兴趣树失败：${String(err)}`);
      })
      .finally(() => {
        if (!cancelled) setLoadingInterests(false);
      });

    getProfile()
      .then((profCfg) => {
        if (!cancelled) setProfile(profCfg);
      })
      .catch((err) => {
        if (!cancelled) onNotify(`加载认知画像失败：${String(err)}`);
      })
      .finally(() => {
        if (!cancelled) setLoadingProfile(false);
      });

    getMethodology()
      .then((methDoc) => {
        if (!cancelled) {
          setMethodologyMd(methDoc.content_md);
          setMethodologyUpdatedAt(methDoc.updated_at);
        }
      })
      .catch((err) => {
        if (!cancelled) onNotify(`加载方法论失败：${String(err)}`);
      })
      .finally(() => {
        if (!cancelled) setLoadingMethodology(false);
      });

    return () => {
      cancelled = true;
    };
  }, [onNotify, refreshToken]);

  const applyPendingKeywordDraft = (base: InterestsConfig): InterestsConfig => {
    if (!editingKeyword) return base;
    const trimmed = editingKeyword.draft.trim();
    if (!trimmed) return base;
    return {
      ...base,
      directions: base.directions.map((dir) => {
        if (dir.id !== editingKeyword.dirId) return dir;
        if (editingKeyword.isNew) {
          return {
            ...dir,
            nodes: [
              ...dir.nodes,
              {
                id: editingKeyword.nodeId,
                name: trimmed,
                origin: "user",
              },
            ],
          };
        }
        return {
          ...dir,
          nodes: dir.nodes.map((node) =>
            node.id === editingKeyword.nodeId ? { ...node, name: trimmed } : node
          ),
        };
      }),
    };
  };

  const persistInterests = async (next: InterestsConfig, successMsg: string) => {
    setInterests(next);
    setSaving(true);
    try {
      const updated = await saveInterests(next);
      setInterests(updated);
      onNotify(successMsg);
    } catch (err) {
      onNotify(`保存兴趣树失败：${String(err)}`);
    } finally {
      setSaving(false);
    }
  };

  const handleSaveInterests = async () => {
    if (!interests) return;
    const next = applyPendingKeywordDraft(interests);
    setEditingKeyword(null);
    await persistInterests(next, "已保存兴趣关键词（interests.yaml）");
  };

  const handleCommitKeyword = async () => {
    if (!interests || !editingKeyword || saving) return;
    const trimmed = editingKeyword.draft.trim();
    if (!trimmed) {
      onNotify("关键词不能为空");
      return;
    }
    const next = applyPendingKeywordDraft(interests);
    setEditingKeyword(null);
    await persistInterests(next, editingKeyword.isNew ? "已新增关键词" : "已保存关键词");
  };

  const handleDeleteKeyword = async () => {
    if (!interests || !editingKeyword || saving) return;
    if (editingKeyword.isNew) {
      setEditingKeyword(null);
      return;
    }
    const next: InterestsConfig = {
      ...interests,
      directions: interests.directions.map((dir) =>
        dir.id === editingKeyword.dirId
          ? { ...dir, nodes: dir.nodes.filter((node) => node.id !== editingKeyword.nodeId) }
          : dir
      ),
    };
    setEditingKeyword(null);
    await persistInterests(next, "已删除关键词");
  };

  const handleCandidate = async (candidateId: string, accept: boolean, directionId?: string) => {
    try {
      const updated = await acceptInterestCandidate({
        candidate_id: candidateId,
        accept,
        direction_id: directionId ?? null,
      });
      setInterests(updated);
      onNotify(accept ? "已采纳新兴趣点至兴趣树" : "已忽略该候选兴趣点");
    } catch (err) {
      onNotify(`处理候选兴趣失败：${String(err)}`);
    }
  };

  const applyPendingStanceDraft = (base: ProfileConfig): ProfileConfig => {
    if (!editingStance) return base;
    const trimmed = editingStance.draft.trim();
    if (!trimmed) return base;
    if (editingStance.isNew) {
      return {
        ...base,
        stances: [
          ...base.stances,
          {
            id: editingStance.stanceId,
            position: trimmed,
            evidence_refs: [],
          },
        ],
      };
    }
    return {
      ...base,
      stances: base.stances.map((st) =>
        st.id === editingStance.stanceId ? { ...st, position: trimmed } : st
      ),
    };
  };

  const persistProfile = async (next: ProfileConfig, successMsg: string) => {
    setProfile(next);
    setSaving(true);
    try {
      const updated = await saveProfile(next);
      setProfile(updated);
      onNotify(successMsg);
    } catch (err) {
      onNotify(`保存画像失败：${String(err)}`);
    } finally {
      setSaving(false);
    }
  };

  const handleSaveProfile = async () => {
    if (!profile) return;
    const next = applyPendingStanceDraft(profile);
    setEditingStance(null);
    await persistProfile(next, "已保存个人画像，已触发受影响 Wiki 主张增量对齐");
  };

  const handleCommitStance = async () => {
    if (!profile || !editingStance || saving) return;
    const trimmed = editingStance.draft.trim();
    if (!trimmed) {
      onNotify("论点内容不能为空");
      return;
    }
    const next = applyPendingStanceDraft(profile);
    setEditingStance(null);
    await persistProfile(
      next,
      editingStance.isNew
        ? "已新增论点并同步修正相关 Wiki 主张"
        : "已保存论点并同步修正相关 Wiki 主张"
    );
  };

  const handleDeleteStance = async () => {
    if (!profile || !editingStance || saving) return;
    if (editingStance.isNew) {
      setEditingStance(null);
      return;
    }
    const next: ProfileConfig = {
      ...profile,
      stances: profile.stances.filter((st) => st.id !== editingStance.stanceId),
    };
    setEditingStance(null);
    await persistProfile(next, "已删除论点并同步修正相关 Wiki 主张");
  };

  const handleSuggestion = async (suggestionId: string, accept: boolean) => {
    try {
      const updated = await resolveProfileSuggestion({ suggestion_id: suggestionId, accept });
      setProfile(updated);
      onNotify(accept ? "已采纳画像更新建议" : "已忽略该建议");
    } catch (err) {
      onNotify(`处理画像建议失败：${String(err)}`);
    }
  };

  const handleSaveMethodology = async () => {
    setSaving(true);
    try {
      const doc = await saveMethodology(methodologyMd);
      setMethodologyUpdatedAt(doc.updated_at);
      onNotify("已保存思维方法论（methodology.md）");
    } catch (err) {
      onNotify(`保存方法论失败：${String(err)}`);
    } finally {
      setSaving(false);
    }
  };

  const pendingCandCount = interests?.pending_candidates.length ?? 0;
  const pendingSugCount = profile?.pending_suggestions.filter((s) => s.status === "pending").length ?? 0;

  const activeTabLoading =
    (tab === "interests" && !interests) ||
    (tab === "profile" && !profile) ||
    (tab === "methodology" && loadingMethodology);

  return (
    <div className="flex h-full min-h-0 flex-col" style={{ backgroundColor: "var(--bg-surface)" }}>
      {/* Top tab strip */}
      <div
        className="chrome flex shrink-0 items-center justify-between border-b px-5 py-2"
        style={{ borderColor: "var(--border)" }}
      >
        <div className="segmented" role="tablist">
          <button
            type="button"
            role="tab"
            aria-selected={tab === "interests"}
            onClick={() => setTab("interests")}
            className="segmented-item"
          >
            <span>兴趣树</span>
            {pendingCandCount > 0 && (
              <span className="tabular-nums font-semibold" style={{ color: "var(--accent)" }}>
                ({pendingCandCount})
              </span>
            )}
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={tab === "profile"}
            onClick={() => setTab("profile")}
            className="segmented-item"
          >
            <span>认知画像与立场</span>
            {pendingSugCount > 0 && (
              <span className="tabular-nums font-semibold" style={{ color: "var(--accent)" }}>
                ({pendingSugCount})
              </span>
            )}
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={tab === "methodology"}
            onClick={() => setTab("methodology")}
            className="segmented-item"
          >
            <span>思维方法论（methodology.md）</span>
          </button>
        </div>

        <button
          type="button"
          disabled={saving || activeTabLoading}
          onClick={() => {
            if (tab === "interests") void handleSaveInterests();
            else if (tab === "profile") void handleSaveProfile();
            else void handleSaveMethodology();
          }}
          className="btn-base btn-primary btn-sm"
        >
          <Save size={12} />
          <span>{saving ? "保存中…" : "保存更改"}</span>
        </button>
      </div>

      {/* Tab 1: Interests */}
      {tab === "interests" && !interests && (
        <div className="p-6 text-[13px]" style={{ color: "var(--ink-muted)" }}>
          {loadingInterests ? "正在加载兴趣树（interests.yaml）…" : "暂未读取到兴趣树配置"}
        </div>
      )}
      {tab === "interests" && interests && (
        <div className="scroll-region flex-1 px-6 py-5">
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
                  <span>新发现潜在兴趣点（待你确认）</span>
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
                            新颖度 {Math.round(cand.novel_signal * 100)}%
                          </span>
                        </div>
                        <div className="text-[12px]" style={{ color: "var(--ink-secondary)" }}>
                          {cand.rationale}（出处：{cand.source_title}）
                        </div>
                      </div>
                      <div className="flex items-center gap-1.5">
                        <button
                          type="button"
                          onClick={() => void handleCandidate(cand.id, true, cand.suggested_direction_id)}
                          className="btn-base btn-primary btn-sm"
                        >
                          <Check size={12} />
                          <span>采纳</span>
                        </button>
                        <button
                          type="button"
                          onClick={() => void handleCandidate(cand.id, false)}
                          className="btn-base btn-secondary btn-sm"
                        >
                          <X size={12} />
                          <span>忽略</span>
                        </button>
                      </div>
                    </div>
                  ))}
                </div>
              </section>
            )}

            {/* Directions & Keyword Card Grid */}
            <div className="flex items-center justify-between">
              <h2 className="text-[14px] font-semibold">关注方向与兴趣关键词</h2>
              <button
                type="button"
                onClick={() =>
                  setInterests({
                    ...interests,
                    directions: [
                      ...interests.directions,
                      {
                        id: `dir-${Date.now()}`,
                        name: "新关注方向",
                        description: "",
                        nodes: [],
                      },
                    ],
                  })
                }
                className="btn-base btn-secondary btn-sm"
              >
                <Plus size={12} />
                <span>新增方向</span>
              </button>
            </div>

            {interests.directions.length === 0 && (
              <div
                className="rounded-[6px] border border-dashed p-6 text-center text-[12.5px]"
                style={{ borderColor: "var(--border)", color: "var(--ink-muted)" }}
              >
                暂无关注方向与关键词。请先在「采集与设置」中生成关注点，或点击右上角「新增方向」手动添加。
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
                          setInterests({ ...interests, directions: next });
                        }}
                        className="input-desktop w-[220px] font-semibold"
                      />
                      <input
                        type="text"
                        value={dir.description}
                        onChange={(e) => {
                          const next = [...interests.directions];
                          next[dIdx] = { ...dir, description: e.target.value };
                          setInterests({ ...interests, directions: next });
                        }}
                        placeholder="方向描述…"
                        className="input-desktop flex-1 min-w-[200px]"
                      />
                      <button
                        type="button"
                        onClick={() => {
                          if (editingKeyword?.dirId === dir.id) {
                            setEditingKeyword(null);
                          }
                          setInterests({
                            ...interests,
                            directions: interests.directions.filter((_, i) => i !== dIdx),
                          });
                        }}
                        className="btn-base btn-ghost btn-sm px-1.5"
                        title="删除方向"
                        aria-label="删除方向"
                      >
                        <Trash2 size={13} />
                      </button>
                    </div>

                    <div
                      className="grid gap-2"
                      style={{
                        gridTemplateColumns: "repeat(auto-fill, minmax(195px, 1fr))",
                      }}
                    >
                      {dir.nodes.map((node) => {
                        const isEditing =
                          editingKeyword?.dirId === dir.id &&
                          editingKeyword.nodeId === node.id &&
                          !editingKeyword.isNew;

                        if (isEditing) {
                          return (
                            <div
                              key={node.id}
                              className="flex min-h-[38px] items-center gap-1 rounded-[6px] border px-2 py-1"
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
                                  setEditingKeyword({
                                    ...editingKeyword,
                                    draft: e.target.value,
                                  })
                                }
                                onKeyDown={(e) => {
                                  if (e.key === "Enter") {
                                    e.preventDefault();
                                    void handleCommitKeyword();
                                  } else if (e.key === "Escape") {
                                    e.preventDefault();
                                    setEditingKeyword(null);
                                  }
                                }}
                                placeholder="输入关键词…"
                                className="input-desktop h-[24px] min-w-0 flex-1 px-1.5 text-[12.5px]"
                              />
                              <button
                                type="button"
                                disabled={saving}
                                onClick={(e) => {
                                  e.stopPropagation();
                                  void handleCommitKeyword();
                                }}
                                className="btn-base btn-primary btn-sm shrink-0 px-1.5"
                                title="保存关键词"
                                aria-label="保存关键词"
                              >
                                <Save size={12} />
                              </button>
                              <button
                                type="button"
                                disabled={saving}
                                onClick={(e) => {
                                  e.stopPropagation();
                                  void handleDeleteKeyword();
                                }}
                                className="btn-base btn-ghost btn-sm shrink-0 px-1.5"
                                style={{ color: "var(--danger)" }}
                                title="删除关键词"
                                aria-label="删除关键词"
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
                              setEditingKeyword({
                                dirId: dir.id,
                                nodeId: node.id,
                                draft: node.name,
                                isNew: false,
                              })
                            }
                            className="flex min-h-[38px] w-full items-center rounded-[6px] border px-3 py-2 text-left transition-colors hover:border-[var(--border-strong)] hover:bg-[var(--bg-hover)]"
                            style={{
                              borderColor: "var(--border)",
                              backgroundColor: "var(--bg-surface)",
                              color: "var(--ink)",
                            }}
                            title="点击编辑关键词"
                          >
                            <span className="line-clamp-2 break-words text-[12.5px] font-medium leading-snug">
                              {node.name}
                            </span>
                          </button>
                        );
                      })}

                      {isAddingInDir ? (
                        <div
                          className="flex min-h-[38px] items-center gap-1 rounded-[6px] border px-2 py-1"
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
                              setEditingKeyword({
                                ...editingKeyword,
                                draft: e.target.value,
                              })
                            }
                            onKeyDown={(e) => {
                              if (e.key === "Enter") {
                                e.preventDefault();
                                void handleCommitKeyword();
                              } else if (e.key === "Escape") {
                                e.preventDefault();
                                setEditingKeyword(null);
                              }
                            }}
                            placeholder="新关键词…"
                            className="input-desktop h-[24px] min-w-0 flex-1 px-1.5 text-[12.5px]"
                          />
                          <button
                            type="button"
                            disabled={saving}
                            onClick={(e) => {
                              e.stopPropagation();
                              void handleCommitKeyword();
                            }}
                            className="btn-base btn-primary btn-sm shrink-0 px-1.5"
                            title="保存关键词"
                            aria-label="保存关键词"
                          >
                            <Save size={12} />
                          </button>
                          <button
                            type="button"
                            disabled={saving}
                            onClick={(e) => {
                              e.stopPropagation();
                              void handleDeleteKeyword();
                            }}
                            className="btn-base btn-ghost btn-sm shrink-0 px-1.5"
                            style={{ color: "var(--danger)" }}
                            title="取消删除"
                            aria-label="取消删除"
                          >
                            <Trash2 size={12} />
                          </button>
                        </div>
                      ) : (
                        <button
                          type="button"
                          onClick={() =>
                            setEditingKeyword({
                              dirId: dir.id,
                              nodeId: `node-${Date.now()}`,
                              draft: "",
                              isNew: true,
                            })
                          }
                          className="flex min-h-[38px] items-center justify-center gap-1.5 rounded-[6px] border border-dashed px-3 py-2 text-[12px] transition-colors hover:border-[var(--accent)] hover:text-[var(--accent)]"
                          style={{
                            borderColor: "var(--border-strong)",
                            color: "var(--ink-muted)",
                            backgroundColor: "transparent",
                          }}
                        >
                          <Plus size={13} />
                          <span>增加关键词</span>
                        </button>
                      )}
                    </div>
                  </section>
                );
              })}
            </div>
          </div>
        </div>
      )}

      {/* Tab 2: Cognitive Profile & Stances */}
      {tab === "profile" && !profile && (
        <div className="p-6 text-[13px]" style={{ color: "var(--ink-muted)" }}>
          {loadingProfile ? "正在加载认知画像与个人立场…" : "暂未读取到个人画像配置"}
        </div>
      )}
      {tab === "profile" && profile && (
        <div className="scroll-region flex-1 px-6 py-5">
          <div className="mx-auto w-full max-w-[1440px] space-y-5">
            {/* Pending profile_suggestions banner */}
            {profile.pending_suggestions.filter((s) => s.status === "pending").length > 0 && (
              <section
                className="rounded-[6px] border p-3.5"
                style={{
                  borderColor: "var(--layer-stance)",
                  backgroundColor: "var(--layer-stance-bg)",
                }}
              >
                <div className="mb-2 text-[12.5px] font-semibold" style={{ color: "var(--layer-stance)" }}>
                  WikiUpdater 提炼的画像更新建议（AI 绝不静默覆写 profile.yaml）
                </div>
                <div className="space-y-2">
                  {profile.pending_suggestions
                    .filter((s) => s.status === "pending")
                    .map((sug) => (
                      <div
                        key={sug.id}
                        className="flex flex-wrap items-start justify-between gap-2 rounded-[5px] border px-3 py-2"
                        style={{
                          borderColor: "var(--border)",
                          backgroundColor: "var(--bg-surface)",
                        }}
                      >
                        <div className="min-w-0 flex-1 space-y-1">
                          <div className="text-[13px] font-medium leading-[1.45]">{sug.summary}</div>
                          {sug.reason && (
                            <div className="text-[12px] leading-[1.45]" style={{ color: "var(--ink-secondary)" }}>
                              建议理由：{sug.reason}
                            </div>
                          )}
                          <div className="font-mono text-[11px]" style={{ color: "var(--ink-muted)" }}>
                            类型：{renderSuggestionKindLabel(sug.kind)} · 来源：{sug.source_ref}
                          </div>
                        </div>
                        <div className="flex shrink-0 items-center gap-1.5">
                          <button
                            type="button"
                            onClick={() => void handleSuggestion(sug.id, true)}
                            className="btn-base btn-primary btn-sm"
                          >
                            <Check size={12} />
                            <span>确认更新</span>
                          </button>
                          <button
                            type="button"
                            onClick={() => void handleSuggestion(sug.id, false)}
                            className="btn-base btn-secondary btn-sm"
                          >
                            <X size={12} />
                            <span>忽略</span>
                          </button>
                        </div>
                      </div>
                    ))}
                </div>
              </section>
            )}

            {/* Worldview */}
            <section>
              <div className="mb-2 flex items-center justify-between">
                <h2 className="text-[13.5px] font-semibold">核心世界观（Worldview）</h2>
                <button
                  type="button"
                  onClick={() => setProfile({ ...profile, worldview: [...profile.worldview, ""] })}
                  className="btn-base btn-secondary btn-sm"
                >
                  <Plus size={12} />
                  <span>新增一条</span>
                </button>
              </div>
              <div className="space-y-2">
                {profile.worldview.map((line, i) => (
                  <div key={i} className="flex items-center gap-2">
                    <input
                      type="text"
                      value={line}
                      onChange={(e) => {
                        const next = [...profile.worldview];
                        next[i] = e.target.value;
                        setProfile({ ...profile, worldview: next });
                      }}
                      className="input-desktop flex-1"
                    />
                    <button
                      type="button"
                      onClick={() =>
                        setProfile({
                          ...profile,
                          worldview: profile.worldview.filter((_, idx) => idx !== i),
                        })
                      }
                      className="btn-base btn-ghost btn-sm px-1.5"
                    >
                      <Trash2 size={12} />
                    </button>
                  </div>
                ))}
              </div>
            </section>

            {/* Stances: 2-column claim cards with inline click-to-edit & trailing add button */}
            <section>
              <div className="mb-2.5 flex items-center justify-between">
                <h2 className="text-[13.5px] font-semibold">已确认个人立场（保存后同步修正相关 Wiki 主张）</h2>
              </div>
              <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
                {profile.stances.map((st) => {
                  const isEditing =
                    editingStance?.stanceId === st.id && !editingStance.isNew;

                  if (isEditing) {
                    return (
                      <div
                        key={st.id}
                        className="flex min-h-[96px] flex-col gap-2 rounded-[6px] border p-3"
                        style={{
                          borderColor: "var(--accent)",
                          backgroundColor: "var(--bg-surface)",
                        }}
                      >
                        <textarea
                          rows={3}
                          autoFocus
                          value={editingStance.draft}
                          onChange={(e) =>
                            setEditingStance({
                              ...editingStance,
                              draft: e.target.value,
                            })
                          }
                          onKeyDown={(e) => {
                            if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
                              e.preventDefault();
                              void handleCommitStance();
                            } else if (e.key === "Escape") {
                              e.preventDefault();
                              setEditingStance(null);
                            }
                          }}
                          placeholder="输入明确、完整成句的个人论点…"
                          className="textarea-desktop w-full flex-1 text-[13px] leading-relaxed"
                        />
                        <div className="flex items-center justify-end gap-1.5">
                          <button
                            type="button"
                            disabled={saving}
                            onClick={(e) => {
                              e.stopPropagation();
                              void handleCommitStance();
                            }}
                            className="btn-base btn-primary btn-sm px-2"
                            title="保存论点"
                            aria-label="保存论点"
                          >
                            <Save size={13} />
                          </button>
                          <button
                            type="button"
                            disabled={saving}
                            onClick={(e) => {
                              e.stopPropagation();
                              void handleDeleteStance();
                            }}
                            className="btn-base btn-ghost btn-sm px-2"
                            style={{ color: "var(--danger)" }}
                            title="删除论点"
                            aria-label="删除论点"
                          >
                            <Trash2 size={13} />
                          </button>
                        </div>
                      </div>
                    );
                  }

                  return (
                    <button
                      key={st.id}
                      type="button"
                      onClick={() =>
                        setEditingStance({
                          stanceId: st.id,
                          draft: st.position,
                          isNew: false,
                        })
                      }
                      className="flex min-h-[96px] w-full items-start rounded-[6px] border p-3.5 text-left transition-colors hover:border-[var(--border-strong)] hover:bg-[var(--bg-hover)]"
                      style={{
                        borderColor: "var(--border)",
                        backgroundColor: "var(--bg-canvas)",
                        color: "var(--ink)",
                      }}
                      title="点击编辑论点"
                    >
                      <p className="m-0 whitespace-pre-wrap break-words text-[13px] leading-relaxed">
                        {st.position || "（空白论点，点击编辑）"}
                      </p>
                    </button>
                  );
                })}

                {editingStance?.isNew ? (
                  <div
                    className="flex min-h-[96px] flex-col gap-2 rounded-[6px] border p-3"
                    style={{
                      borderColor: "var(--accent)",
                      backgroundColor: "var(--bg-surface)",
                    }}
                  >
                    <textarea
                      rows={3}
                      autoFocus
                      value={editingStance.draft}
                      onChange={(e) =>
                        setEditingStance({
                          ...editingStance,
                          draft: e.target.value,
                        })
                      }
                      onKeyDown={(e) => {
                        if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
                          e.preventDefault();
                          void handleCommitStance();
                        } else if (e.key === "Escape") {
                          e.preventDefault();
                          setEditingStance(null);
                        }
                      }}
                      placeholder="输入明确、完整成句的个人论点…"
                      className="textarea-desktop w-full flex-1 text-[13px] leading-relaxed"
                    />
                    <div className="flex items-center justify-end gap-1.5">
                      <button
                        type="button"
                        disabled={saving}
                        onClick={(e) => {
                          e.stopPropagation();
                          void handleCommitStance();
                        }}
                        className="btn-base btn-primary btn-sm px-2"
                        title="保存论点"
                        aria-label="保存论点"
                      >
                        <Save size={13} />
                      </button>
                      <button
                        type="button"
                        disabled={saving}
                        onClick={(e) => {
                          e.stopPropagation();
                          void handleDeleteStance();
                        }}
                        className="btn-base btn-ghost btn-sm px-2"
                        style={{ color: "var(--danger)" }}
                        title="取消删除"
                        aria-label="取消删除"
                      >
                        <Trash2 size={13} />
                      </button>
                    </div>
                  </div>
                ) : (
                  <button
                    type="button"
                    onClick={() =>
                      setEditingStance({
                        stanceId: `st-${Date.now()}`,
                        draft: "",
                        isNew: true,
                      })
                    }
                    className="flex min-h-[96px] items-center justify-center gap-1.5 rounded-[6px] border border-dashed p-3.5 text-[12.5px] transition-colors hover:border-[var(--accent)] hover:text-[var(--accent)]"
                    style={{
                      borderColor: "var(--border-strong)",
                      color: "var(--ink-muted)",
                      backgroundColor: "transparent",
                    }}
                  >
                    <Plus size={14} />
                    <span>增加论点</span>
                  </button>
                )}
              </div>
            </section>

            {/* Judgment criteria & Writing style */}
            <section className="grid grid-cols-1 gap-4 md:grid-cols-2">
              <div>
                <h2 className="mb-2 text-[13.5px] font-semibold">信息筛选与判断标准</h2>
                <textarea
                  rows={5}
                  value={profile.criteria.join("\n")}
                  onChange={(e) =>
                    setProfile({
                      ...profile,
                      criteria: e.target.value.split("\n"),
                    })
                  }
                  className="textarea-desktop w-full"
                />
              </div>
              <div>
                <h2 className="mb-2 text-[13.5px] font-semibold">写作与 PPT 风格约束</h2>
                <textarea
                  rows={2}
                  value={profile.writing_style.tone}
                  onChange={(e) =>
                    setProfile({
                      ...profile,
                      writing_style: { ...profile.writing_style, tone: e.target.value },
                    })
                  }
                  placeholder="文风基调"
                  className="textarea-desktop mb-2 w-full"
                />
                <textarea
                  rows={2}
                  value={profile.writing_style.ppt_guidelines}
                  onChange={(e) =>
                    setProfile({
                      ...profile,
                      writing_style: { ...profile.writing_style, ppt_guidelines: e.target.value },
                    })
                  }
                  placeholder="PPT 风格指导规范"
                  className="textarea-desktop w-full"
                />
              </div>
            </section>
          </div>
        </div>
      )}

      {/* Tab 3: Split-pane methodology.md editor */}
      {tab === "methodology" && loadingMethodology && !methodologyMd && (
        <div className="p-6 text-[13px]" style={{ color: "var(--ink-muted)" }}>
          正在加载思维方法论（methodology.md）…
        </div>
      )}
      {tab === "methodology" && (!loadingMethodology || methodologyMd) && (
        <div className="flex min-h-0 flex-1 overflow-hidden">
          <div className="flex w-1/2 flex-col border-r" style={{ borderColor: "var(--border)" }}>
            <div
              className="flex items-center justify-between border-b px-4 py-1.5 text-[11.5px]"
              style={{ borderColor: "var(--border)", color: "var(--ink-muted)" }}
            >
              <span>Markdown 编辑区（config/methodology.md）</span>
              <span className="tabular-nums">更新：{methodologyUpdatedAt.slice(0, 16).replace("T", " ")}</span>
            </div>
            <textarea
              value={methodologyMd}
              onChange={(e) => setMethodologyMd(e.target.value)}
              className="scroll-region flex-1 resize-none border-0 bg-transparent p-4 font-mono text-[12.5px] leading-relaxed focus-visible:outline-none"
              style={{ color: "var(--ink)" }}
            />
          </div>
          <div className="scroll-region w-1/2 p-5" style={{ backgroundColor: "var(--bg-canvas)" }}>
            <MarkdownView markdown={methodologyMd} />
          </div>
        </div>
      )}
    </div>
  );
}

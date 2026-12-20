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
import type { InterestsConfig, ProfileConfig } from "../lib/types";
import { MarkdownView } from "../components/MarkdownView";

interface ProfileViewProps {
  onNotify: (msg: string) => void;
}

type ProfileTab = "interests" | "profile" | "methodology";

export function ProfileView({ onNotify }: ProfileViewProps) {
  const [tab, setTab] = useState<ProfileTab>("interests");
  const [interests, setInterests] = useState<InterestsConfig | null>(null);
  const [profile, setProfile] = useState<ProfileConfig | null>(null);
  const [methodologyMd, setMethodologyMd] = useState("");
  const [methodologyUpdatedAt, setMethodologyUpdatedAt] = useState("");
  const [saving, setSaving] = useState(false);

  useEffect(() => {
    Promise.all([getInterests(), getProfile(), getMethodology()])
      .then(([intCfg, profCfg, methDoc]) => {
        setInterests(intCfg);
        setProfile(profCfg);
        setMethodologyMd(methDoc.content_md);
        setMethodologyUpdatedAt(methDoc.updated_at);
      })
      .catch((err) => onNotify(`加载认知与兴趣配置失败：${String(err)}`));
  }, [onNotify]);

  const handleSaveInterests = async () => {
    if (!interests) return;
    setSaving(true);
    try {
      const updated = await saveInterests(interests);
      setInterests(updated);
      onNotify("已保存兴趣树（interests.yaml）");
    } catch (err) {
      onNotify(`保存兴趣树失败：${String(err)}`);
    } finally {
      setSaving(false);
    }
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

  const handleSaveProfile = async () => {
    if (!profile) return;
    setSaving(true);
    try {
      const updated = await saveProfile(profile);
      setProfile(updated);
      onNotify("已保存个人画像，已触发受影响 Wiki 主张增量对齐");
    } catch (err) {
      onNotify(`保存画像失败：${String(err)}`);
    } finally {
      setSaving(false);
    }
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
          disabled={saving}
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
      {tab === "interests" && interests && (
        <div className="scroll-region flex-1 px-6 py-5">
          <div className="mx-auto max-w-[860px] space-y-5">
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

            {/* Directions & Nodes tree editor */}
            <div className="flex items-center justify-between">
              <h2 className="text-[14px] font-semibold">关注方向与检索权重</h2>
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

            <div className="space-y-4">
              {interests.directions.map((dir, dIdx) => (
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
                      className="input-desktop w-[200px] font-semibold"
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
                      className="input-desktop flex-1"
                    />
                    <button
                      type="button"
                      onClick={() => {
                        const next = [...interests.directions];
                        next[dIdx] = {
                          ...dir,
                          nodes: [
                            ...dir.nodes,
                            {
                              id: `node-${Date.now()}`,
                              name: "新兴趣点",
                              weight: 0.7,
                              queries_zh: [],
                              queries_en: [],
                              origin: "user",
                            },
                          ],
                        };
                        setInterests({ ...interests, directions: next });
                      }}
                      className="btn-base btn-secondary btn-sm"
                    >
                      <Plus size={12} />
                      <span>加节点</span>
                    </button>
                  </div>

                  <div className="space-y-2">
                    {dir.nodes.map((node, nIdx) => (
                      <div
                        key={node.id}
                        className="grid grid-cols-1 gap-2 rounded-[5px] border p-2.5 md:grid-cols-12 md:items-center"
                        style={{
                          borderColor: "var(--border)",
                          backgroundColor: "var(--bg-surface)",
                        }}
                      >
                        <input
                          type="text"
                          value={node.name}
                          onChange={(e) => {
                            const dirs = [...interests.directions];
                            const nodes = [...dir.nodes];
                            nodes[nIdx] = { ...node, name: e.target.value };
                            dirs[dIdx] = { ...dir, nodes };
                            setInterests({ ...interests, directions: dirs });
                          }}
                          className="input-desktop md:col-span-3"
                        />
                        <input
                          type="text"
                          value={node.queries_zh.join(", ")}
                          onChange={(e) => {
                            const dirs = [...interests.directions];
                            const nodes = [...dir.nodes];
                            nodes[nIdx] = {
                              ...node,
                              queries_zh: e.target.value.split(",").map((s) => s.trim()).filter(Boolean),
                            };
                            dirs[dIdx] = { ...dir, nodes };
                            setInterests({ ...interests, directions: dirs });
                          }}
                          placeholder="中文检索词（逗号分隔）"
                          className="input-desktop md:col-span-3 text-[12px]"
                        />
                        <input
                          type="text"
                          value={node.queries_en.join(", ")}
                          onChange={(e) => {
                            const dirs = [...interests.directions];
                            const nodes = [...dir.nodes];
                            nodes[nIdx] = {
                              ...node,
                              queries_en: e.target.value.split(",").map((s) => s.trim()).filter(Boolean),
                            };
                            dirs[dIdx] = { ...dir, nodes };
                            setInterests({ ...interests, directions: dirs });
                          }}
                          placeholder="English queries"
                          spellCheck={false}
                          className="input-desktop md:col-span-3 text-[12px]"
                        />
                        <div className="flex items-center gap-2 md:col-span-2">
                          <input
                            type="range"
                            min={0.1}
                            max={1}
                            step={0.02}
                            value={node.weight}
                            onChange={(e) => {
                              const dirs = [...interests.directions];
                              const nodes = [...dir.nodes];
                              nodes[nIdx] = { ...node, weight: Number(e.target.value) };
                              dirs[dIdx] = { ...dir, nodes };
                              setInterests({ ...interests, directions: dirs });
                            }}
                            className="w-full"
                          />
                          <span className="w-9 text-right font-mono text-[11.5px] tabular-nums">
                            {node.weight.toFixed(2)}
                          </span>
                        </div>
                        <div className="flex justify-end md:col-span-1">
                          <button
                            type="button"
                            onClick={() => {
                              const dirs = [...interests.directions];
                              dirs[dIdx] = {
                                ...dir,
                                nodes: dir.nodes.filter((_, i) => i !== nIdx),
                              };
                              setInterests({ ...interests, directions: dirs });
                            }}
                            className="btn-base btn-ghost btn-sm px-1.5"
                            aria-label="删除兴趣点"
                          >
                            <Trash2 size={12} />
                          </button>
                        </div>
                      </div>
                    ))}
                  </div>
                </section>
              ))}
            </div>
          </div>
        </div>
      )}

      {/* Tab 2: Cognitive Profile & Stances */}
      {tab === "profile" && profile && (
        <div className="scroll-region flex-1 px-6 py-5">
          <div className="mx-auto max-w-[860px] space-y-5">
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
                        className="flex flex-wrap items-center justify-between gap-2 rounded-[5px] border px-3 py-2"
                        style={{
                          borderColor: "var(--border)",
                          backgroundColor: "var(--bg-surface)",
                        }}
                      >
                        <div className="min-w-0 flex-1">
                          <div className="text-[13px] font-medium">{sug.summary}</div>
                          <div className="font-mono text-[11px]" style={{ color: "var(--ink-muted)" }}>
                            来源：{sug.source_ref} · 类型：{sug.kind}
                          </div>
                        </div>
                        <div className="flex items-center gap-1.5">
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

            {/* Stances */}
            <section>
              <div className="mb-2 flex items-center justify-between">
                <h2 className="text-[13.5px] font-semibold">已确认个人立场（保存后同步修正相关 Wiki 主张）</h2>
                <button
                  type="button"
                  onClick={() =>
                    setProfile({
                      ...profile,
                      stances: [
                        ...profile.stances,
                        {
                          id: `st-${Date.now()}`,
                          topic: "",
                          position: "",
                          confidence: 0.8,
                          evidence_refs: [],
                        },
                      ],
                    })
                  }
                  className="btn-base btn-secondary btn-sm"
                >
                  <Plus size={12} />
                  <span>新增立场</span>
                </button>
              </div>
              <div className="space-y-2">
                {profile.stances.map((st, idx) => (
                  <div
                    key={st.id}
                    className="rounded-[5px] border p-3"
                    style={{
                      borderColor: "var(--border)",
                      backgroundColor: "var(--bg-canvas)",
                    }}
                  >
                    <div className="mb-2 flex items-center gap-2">
                      <input
                        type="text"
                        value={st.topic}
                        onChange={(e) => {
                          const next = [...profile.stances];
                          next[idx] = { ...st, topic: e.target.value };
                          setProfile({ ...profile, stances: next });
                        }}
                        placeholder="立场议题"
                        className="input-desktop w-[220px] font-medium"
                      />
                      <span className="text-[12px] tabular-nums" style={{ color: "var(--ink-muted)" }}>
                        置信度 {Math.round(st.confidence * 100)}%
                      </span>
                      <input
                        type="range"
                        min={0.1}
                        max={1}
                        step={0.05}
                        value={st.confidence}
                        onChange={(e) => {
                          const next = [...profile.stances];
                          next[idx] = { ...st, confidence: Number(e.target.value) };
                          setProfile({ ...profile, stances: next });
                        }}
                        className="w-[100px]"
                      />
                      <button
                        type="button"
                        onClick={() =>
                          setProfile({
                            ...profile,
                            stances: profile.stances.filter((_, i) => i !== idx),
                          })
                        }
                        className="btn-base btn-ghost btn-sm ml-auto px-1.5"
                      >
                        <Trash2 size={12} />
                      </button>
                    </div>
                    <textarea
                      rows={2}
                      value={st.position}
                      onChange={(e) => {
                        const next = [...profile.stances];
                        next[idx] = { ...st, position: e.target.value };
                        setProfile({ ...profile, stances: next });
                      }}
                      placeholder="明确表达你的个人立场…"
                      className="textarea-desktop w-full"
                    />
                  </div>
                ))}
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
      {tab === "methodology" && (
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

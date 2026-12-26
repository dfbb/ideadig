import { useCallback, useEffect, useState } from "react";
import { Sparkles } from "lucide-react";
import { ContentProfilesPanel } from "../../components/ContentProfilesPanel";
import {
  diffPersonaVersions,
  diffProfileRuleVersions,
  listPersonaVersions,
  listProfileRuleVersions,
  rollbackPersonaVersion,
  rollbackProfileRuleVersion,
  triggerPersonaEvolution,
} from "../../lib/ipc";
import type {
  AppStatus,
  ContentProfileDto,
  ContentProfilesStateDto,
  InterestPersonaVersionDto,
  ProfileScoringRuleVersionDto,
} from "../../lib/types";
import { VersionHistoryPanel, type VersionRecordItem } from "./VersionHistoryPanel";

interface ContentProfilesSubviewProps {
  status?: AppStatus | null;
  contentProfiles: ContentProfilesStateDto | null;
  loadingContentProfiles: boolean;
  selectedProfileId: string | null;
  onSelectProfileId: (id: string) => void;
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
  onPersonaUpdated?: () => void;
  onNotify: (msg: string) => void;
}

function toPersonaRecord(v: InterestPersonaVersionDto): VersionRecordItem {
  return {
    version: v.version,
    content: v.content_md,
    effective_n_baseline: v.effective_n_baseline,
    trigger_reason: v.trigger_reason,
    is_active: v.is_active,
    created_at: v.created_at,
  };
}

function toProfileRuleRecord(v: ProfileScoringRuleVersionDto): VersionRecordItem {
  return {
    version: v.version,
    content: v.rules_md,
    effective_n_baseline: v.effective_n_baseline,
    trigger_reason: v.trigger_reason,
    is_active: v.is_active,
    created_at: v.created_at,
  };
}

export function ContentProfilesSubview({
  status = null,
  contentProfiles,
  loadingContentProfiles,
  selectedProfileId,
  onSelectProfileId,
  onCommitRules,
  onScheduleRulesSave,
  onFlushRulesSave,
  onSavePrompt,
  onClone,
  onDelete,
  onImport,
  rulesValidationError = null,
  onPersonaUpdated,
  onNotify,
}: ContentProfilesSubviewProps) {
  const [innerTab, setInnerTab] = useState<"profiles" | "persona">("profiles");

  // Interest persona versions
  const [personaVersions, setPersonaVersions] = useState<VersionRecordItem[]>([]);
  const [loadingPersona, setLoadingPersona] = useState(false);
  const [personaLoaded, setPersonaLoaded] = useState(false);
  const [evolving, setEvolving] = useState(false);

  // Per-profile scoring rule versions keyed by profileId
  const [ruleVersionsById, setRuleVersionsById] = useState<Record<string, VersionRecordItem[]>>({});
  const [loadingRuleId, setLoadingRuleId] = useState<string | null>(null);

  const loadPersonaHistory = useCallback(async () => {
    setLoadingPersona(true);
    try {
      const list = await listPersonaVersions(30);
      setPersonaVersions(list.map(toPersonaRecord));
      setPersonaLoaded(true);
    } catch (err) {
      onNotify(`加载兴趣画像历史失败：${String(err)}`);
    } finally {
      setLoadingPersona(false);
    }
  }, [onNotify]);

  const loadProfileRuleHistory = useCallback(
    async (profileId: string) => {
      setLoadingRuleId(profileId);
      try {
        const list = await listProfileRuleVersions(profileId, 30);
        setRuleVersionsById((prev) => ({
          ...prev,
          [profileId]: list.map(toProfileRuleRecord),
        }));
      } catch (err) {
        onNotify(`加载个性化评分规则历史失败：${String(err)}`);
      } finally {
        setLoadingRuleId((cur) => (cur === profileId ? null : cur));
      }
    },
    [onNotify]
  );

  useEffect(() => {
    if (innerTab === "persona" && !personaLoaded) {
      void loadPersonaHistory();
    }
  }, [innerTab, personaLoaded, loadPersonaHistory]);

  const activeProfileId =
    selectedProfileId ?? contentProfiles?.profiles[0]?.id ?? null;

  useEffect(() => {
    if (innerTab === "profiles" && activeProfileId && !(activeProfileId in ruleVersionsById)) {
      void loadProfileRuleHistory(activeProfileId);
    }
  }, [innerTab, activeProfileId, ruleVersionsById, loadProfileRuleHistory]);

  const handleTriggerEvolution = async () => {
    if (evolving || status?.persona_evolve_running) return;
    setEvolving(true);
    try {
      const res = await triggerPersonaEvolution();
      await loadPersonaHistory();
      setRuleVersionsById((prev) => {
        const next = { ...prev };
        for (const r of res.profile_rules) {
          next[r.profile_id] = [
            toProfileRuleRecord(r),
            ...(next[r.profile_id] ?? []).filter((item) => item.version !== r.version),
          ];
        }
        return next;
      });
      onPersonaUpdated?.();
      onNotify(
        `已完成画像演化：生成兴趣画像 v${res.persona.version} 与 ${res.profile_rules.length} 份个性化评分规则`
      );
    } catch (err) {
      onNotify(`立即演化画像失败：${String(err)}`);
    } finally {
      setEvolving(false);
    }
  };

  const evolveBusy = evolving || Boolean(status?.persona_evolve_running);

  return (
    <div className="flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden">
      {/* Inner tab bar */}
      <div
        className="flex shrink-0 flex-wrap items-center justify-between gap-2 border-b px-5 py-2"
        style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
      >
        <div className="segmented" role="tablist" aria-label="内容配置子页签">
          <button
            type="button"
            role="tab"
            aria-selected={innerTab === "profiles"}
            onClick={() => setInnerTab("profiles")}
            className="segmented-item"
          >
            Content Profile 与规则
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={innerTab === "persona"}
            onClick={() => setInnerTab("persona")}
            className="segmented-item"
          >
            兴趣画像版本（最近 30 版）
          </button>
        </div>

        <div className="flex items-center gap-2 text-[11.5px]">
          {status && (
            <span className="tabular-nums" style={{ color: "var(--ink-muted)" }}>
              当前画像 {status.active_persona_version ? `v${status.active_persona_version}` : "尚未生成"}
              {" · "}距上次新增有效交互 {status.effective_interactions_since_persona} 篇
            </span>
          )}
          <button
            type="button"
            disabled={evolveBusy}
            onClick={() => void handleTriggerEvolution()}
            className="btn-base btn-secondary btn-sm"
          >
            <Sparkles size={12} className={evolveBusy ? "animate-pulse" : ""} />
            <span>{evolveBusy ? "演化中…" : "立即演化画像"}</span>
          </button>
        </div>
      </div>

      {innerTab === "profiles" ? (
        !contentProfiles ? (
          <div className="p-6 text-[13px]" style={{ color: "var(--ink-muted)" }}>
            {loadingContentProfiles ? "正在加载内容配置…" : "暂未读取到内容配置"}
          </div>
        ) : (
          <ContentProfilesPanel
            state={contentProfiles}
            selectedId={selectedProfileId}
            onSelectId={onSelectProfileId}
            onCommitRules={onCommitRules}
            onScheduleRulesSave={onScheduleRulesSave}
            onFlushRulesSave={onFlushRulesSave}
            onSavePrompt={onSavePrompt}
            onClone={onClone}
            onDelete={onDelete}
            onImport={onImport}
            rulesValidationError={rulesValidationError}
            renderScoringRulesSection={(profileId) => (
              <VersionHistoryPanel
                title="个性化评分规则版本"
                subtitle="随兴趣画像同步演化的当前 Profile 专属评分补充规则，独立于基础 Profile 定义，回滚仅影响后续新文章。"
                emptyText="当前 Profile 尚无个性化评分规则版本。点击右上角「立即演化画像」或等待有效交互满 10 篇后自动生成。"
                versions={ruleVersionsById[profileId] ?? []}
                loading={loadingRuleId === profileId}
                busy={evolveBusy}
                onRefresh={() => loadProfileRuleHistory(profileId)}
                onDiff={(from, to) => diffProfileRuleVersions(profileId, from, to)}
                onRollback={async (ver) =>
                  toProfileRuleRecord(await rollbackProfileRuleVersion(profileId, ver))
                }
                onVersionsChange={(next) =>
                  setRuleVersionsById((prev) => ({ ...prev, [profileId]: next }))
                }
                onNotify={onNotify}
              />
            )}
          />
        )
      ) : (
        <div
          className="scroll-region flex-1 px-6 py-5"
          style={{ backgroundColor: "var(--bg-surface)" }}
        >
          <div className="mx-auto max-w-[960px] space-y-4">
            <VersionHistoryPanel
              title="自然语言兴趣画像版本"
              subtitle="外部 LLM 根据用户行为周期性演化（每新增 ≥ 10 篇有效交互触发），保留最近 30 个版本，支持行级差异对比与一键回滚。"
              emptyText="尚未生成兴趣画像版本。完成冷启动或点击「立即演化画像」即可生成 v1。"
              versions={personaVersions}
              loading={loadingPersona}
              busy={evolveBusy}
              onRefresh={loadPersonaHistory}
              onDiff={(from, to) => diffPersonaVersions(from, to)}
              onRollback={async (ver) =>
                toPersonaRecord(await rollbackPersonaVersion(ver))
              }
              onVersionsChange={setPersonaVersions}
              onNotify={onNotify}
            />
          </div>
        </div>
      )}
    </div>
  );
}

import { useCallback, useEffect, useState } from "react";
import { Sparkles } from "lucide-react";
import { ContentProfilesPanel } from "../../components/ContentProfilesPanel";
import { useI18n } from "../../i18n";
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
  const { t } = useI18n();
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
      onNotify(t("settingsCore.profiles.loadPersonaFailed", { error: String(err) }));
    } finally {
      setLoadingPersona(false);
    }
  }, [onNotify, t]);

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
        onNotify(t("settingsCore.profiles.loadRuleHistoryFailed", { error: String(err) }));
      } finally {
        setLoadingRuleId((cur) => (cur === profileId ? null : cur));
      }
    },
    [onNotify, t]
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
        t("settingsCore.profiles.evolved", {
          version: res.persona.version,
          count: res.profile_rules.length,
        })
      );
    } catch (err) {
      onNotify(t("settingsCore.profiles.evolveFailed", { error: String(err) }));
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
        <div className="segmented" role="tablist" aria-label={t("settingsCore.profiles.tabsAria")}>
          <button
            type="button"
            role="tab"
            aria-selected={innerTab === "profiles"}
            onClick={() => setInnerTab("profiles")}
            className="segmented-item"
          >
            {t("settingsCore.profiles.tabProfiles")}
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={innerTab === "persona"}
            onClick={() => setInnerTab("persona")}
            className="segmented-item"
          >
            {t("settingsCore.profiles.tabPersona")}
          </button>
        </div>

        <div className="flex items-center gap-2 text-[11.5px]">
          {status && (
            <span className="tabular-nums" style={{ color: "var(--ink-muted)" }}>
              {t("settingsCore.profiles.currentPersonaVersion", {
                version: status.active_persona_version
                  ? `v${status.active_persona_version}`
                  : t("settingsCore.profiles.notGeneratedYet"),
              })}
              {" · "}
              {t("settingsCore.profiles.interactionsSincePersona", {
                count: status.effective_interactions_since_persona,
              })}
            </span>
          )}
          <button
            type="button"
            disabled={evolveBusy}
            onClick={() => void handleTriggerEvolution()}
            className="btn-base btn-secondary btn-sm"
          >
            <Sparkles size={12} className={evolveBusy ? "animate-pulse" : ""} />
            <span>
              {evolveBusy
                ? t("settingsCore.profiles.evolving")
                : t("settingsCore.profiles.evolveNow")}
            </span>
          </button>
        </div>
      </div>

      {innerTab === "profiles" ? (
        !contentProfiles ? (
          <div className="p-6 text-[13px]" style={{ color: "var(--ink-muted)" }}>
            {loadingContentProfiles
              ? t("settingsCore.profiles.loading")
              : t("settingsCore.profiles.notLoaded")}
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
                title={t("settingsCore.profiles.ruleHistoryTitle")}
                subtitle={t("settingsCore.profiles.ruleHistorySubtitle")}
                emptyText={t("settingsCore.profiles.ruleHistoryEmpty")}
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
              title={t("settingsCore.profiles.personaHistoryTitle")}
              subtitle={t("settingsCore.profiles.personaHistorySubtitle")}
              emptyText={t("settingsCore.profiles.personaHistoryEmpty")}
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

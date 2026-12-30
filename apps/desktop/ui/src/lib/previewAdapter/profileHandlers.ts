import type {
  InterestPersonaVersionDto_Serialize,
  ProfileScoringRuleVersionDto,
  RecommenderEffectivenessResponse,
} from "../bindings";
import { createDailyEffectiveness } from "./fixtures";
import { computeLineDiff, MAX_RETAINED_VERSIONS, type PreviewStore, type TransportAdapter } from "./store";

type HandledCommands =
  | "getProfile"
  | "saveProfile"
  | "resolveProfileSuggestion"
  | "getInterests"
  | "saveInterests"
  | "acceptInterestCandidate"
  | "listPersonaVersions"
  | "diffPersonaVersions"
  | "rollbackPersonaVersion"
  | "listProfileRuleVersions"
  | "diffProfileRuleVersions"
  | "rollbackProfileRuleVersion"
  | "triggerPersonaEvolution"
  | "getRecommenderEffectiveness"
  | "getMethodology"
  | "saveMethodology"
  | "clearGeneratedProfileAndWiki"
  | "listContentProfiles"
  | "saveContentProfile"
  | "cloneContentProfile"
  | "deleteContentProfile"
  | "importContentProfile"
  | "saveContentProfilesConfig";

export function createProfileHandlers(store: PreviewStore): Pick<TransportAdapter, HandledCommands> {
  return {
    async getProfile() {
      return structuredClone(store.previewProfile);
    },

    async saveProfile(profile) {
      store.previewProfile = {
        ...store.previewProfile,
        ...structuredClone(profile),
        pending_suggestions: profile.pending_suggestions.map((s) => ({
          ...structuredClone(s),
          reason: s.reason ?? undefined,
          detail_json: s.detail_json ?? "{}",
        })),
      };
      return structuredClone(store.previewProfile);
    },

    async resolveProfileSuggestion(req) {
      store.previewProfile = {
        ...store.previewProfile,
        pending_suggestions: store.previewProfile.pending_suggestions.filter(
          (s) => s.id !== req.suggestion_id
        ),
      };
      return structuredClone(store.previewProfile);
    },

    async getInterests() {
      return structuredClone(store.previewInterests);
    },

    async saveInterests(interests) {
      store.previewInterests = {
        ...store.previewInterests,
        ...structuredClone(interests),
        custom_keywords: interests.custom_keywords ?? store.previewInterests.custom_keywords,
      };
      return structuredClone(store.previewInterests);
    },

    async acceptInterestCandidate(req) {
      const cand = store.previewInterests.pending_candidates.find((c) => c.id === req.candidate_id);
      if (cand && req.accept) {
        const targetDir =
          store.previewInterests.directions.find(
            (d) => d.id === (req.direction_id || cand.suggested_direction_id)
          ) ?? store.previewInterests.directions[0];
        if (targetDir) {
          targetDir.nodes.push({
            id: `node-${Date.now()}`,
            name: cand.proposed_name,
            origin: "discovered",
          });
        }
      }
      store.previewInterests.pending_candidates = store.previewInterests.pending_candidates.filter(
        (c) => c.id !== req.candidate_id
      );
      return structuredClone(store.previewInterests);
    },

    async listPersonaVersions(limit) {
      const sorted = [...store.previewPersonaVersions].sort((a, b) => b.version - a.version);
      return sorted.slice(0, limit ?? MAX_RETAINED_VERSIONS).map((v) => ({ ...v }));
    },

    async diffPersonaVersions(fromVersion, toVersion) {
      const from = store.previewPersonaVersions.find((v) => v.version === fromVersion);
      const to = store.previewPersonaVersions.find((v) => v.version === toVersion);
      return computeLineDiff(fromVersion, toVersion, from?.content_md ?? "", to?.content_md ?? "");
    },

    async rollbackPersonaVersion(version) {
      const target = store.previewPersonaVersions.find((v) => v.version === version);
      if (!target) {
        throw new Error(`未找到兴趣画像版本 v${version}`);
      }
      store.previewPersonaVersions = store.previewPersonaVersions.map((v) => ({
        ...v,
        is_active: v.version === version,
      }));
      const active = store.previewPersonaVersions.find((v) => v.version === version)!;
      return { ...active };
    },

    async listProfileRuleVersions(profileId, limit) {
      const list = store.previewProfileRuleVersions[profileId] ?? [];
      return [...list]
        .sort((a, b) => b.version - a.version)
        .slice(0, limit ?? MAX_RETAINED_VERSIONS)
        .map((v) => ({ ...v }));
    },

    async diffProfileRuleVersions(profileId, fromVersion, toVersion) {
      const list = store.previewProfileRuleVersions[profileId] ?? [];
      const from = list.find((v) => v.version === fromVersion);
      const to = list.find((v) => v.version === toVersion);
      return computeLineDiff(fromVersion, toVersion, from?.rules_md ?? "", to?.rules_md ?? "");
    },

    async rollbackProfileRuleVersion(profileId, version) {
      const list = store.previewProfileRuleVersions[profileId] ?? [];
      const target = list.find((v) => v.version === version);
      if (!target) {
        throw new Error(`未找到 ${profileId} 个性化评分规则版本 v${version}`);
      }
      store.previewProfileRuleVersions[profileId] = list.map((v) => ({
        ...v,
        is_active: v.version === version,
      }));
      return { ...store.previewProfileRuleVersions[profileId].find((v) => v.version === version)! };
    },

    async triggerPersonaEvolution() {
      const nextVer =
        store.previewPersonaVersions.reduce((max, v) => Math.max(max, v.version), 0) + 1;
      const now = new Date().toISOString();
      const newPersona: InterestPersonaVersionDto_Serialize = {
        version: nextVer,
        content_md: `# 兴趣画像 v${nextVer}\n\n## 长期兴趣\n- Local-First 软件架构\n- 个人知识库与 Agent 记忆隔离\n## 最新演化\n- 基于近阶段 ${store.effectiveInteractionsSincePersona} 篇有效交互更新`,
        structured_json: JSON.stringify({
          version: nextVer,
          effective_n: store.effectiveInteractionsSincePersona,
        }),
        effective_n_baseline: store.effectiveInteractionsSincePersona,
        trigger_reason: "manual",
        is_active: true,
        created_at: now,
      };
      store.previewPersonaVersions = [
        ...store.previewPersonaVersions.map((v) => ({ ...v, is_active: false })),
        newPersona,
      ].slice(-MAX_RETAINED_VERSIONS);

      const evolvedRules: ProfileScoringRuleVersionDto[] = [];
      for (const profile of store.previewContentProfiles.profiles) {
        const existing = store.previewProfileRuleVersions[profile.id] ?? [];
        const nextRuleVer = existing.reduce((max, v) => Math.max(max, v.version), 0) + 1;
        const newRule: ProfileScoringRuleVersionDto = {
          profile_id: profile.id,
          version: nextRuleVer,
          rules_md: `- 演化规则 v${nextRuleVer}：优先高信息增量与可复现数据，压制重复话题。`,
          effective_n_baseline: store.effectiveInteractionsSincePersona,
          trigger_reason: "manual",
          is_active: true,
          created_at: now,
        };
        store.previewProfileRuleVersions[profile.id] = [
          ...existing.map((v) => ({ ...v, is_active: false })),
          newRule,
        ].slice(-MAX_RETAINED_VERSIONS);
        evolvedRules.push({ ...newRule });
      }

      const baseline = store.effectiveInteractionsSincePersona;
      store.effectiveInteractionsSincePersona = 0;
      return {
        persona: { ...newPersona },
        profile_rules: evolvedRules,
        effective_n_baseline: baseline,
        feedback_items_count: store.previewFeed.filter((i) => i.vote_state || i.effective_read).length,
      };
    },

    async getRecommenderEffectiveness(endDate): Promise<RecommenderEffectivenessResponse> {
      const targetEnd = endDate || store.today;
      return {
        last_7_days: createDailyEffectiveness(targetEnd, 7),
        last_30_days: createDailyEffectiveness(targetEnd, 30),
      };
    },

    async getMethodology() {
      return { ...store.previewMethodology };
    },

    async saveMethodology(contentMd) {
      store.previewMethodology = { content_md: contentMd, updated_at: new Date().toISOString() };
      return { ...store.previewMethodology };
    },

    async clearGeneratedProfileAndWiki() {
      const preserved = store.previewInterests.custom_keywords.length;
      store.previewInterests = {
        custom_keywords: store.previewInterests.custom_keywords,
        directions: [],
        pending_candidates: [],
      };
      store.previewProfile = {
        worldview: [],
        stances: [],
        criteria: [],
        writing_style: { tone: "", structure_preferences: [], ppt_guidelines: "", excerpts: [] },
        pending_suggestions: [],
      };
      return {
        cleared_watched_docs: 0,
        preserved_custom_keywords: preserved,
      };
    },

    async listContentProfiles() {
      return structuredClone(store.previewContentProfiles);
    },

    async saveContentProfile(req) {
      store.previewContentProfiles = {
        ...store.previewContentProfiles,
        profiles: store.previewContentProfiles.profiles.map((p) =>
          p.id === req.id
            ? {
                ...p,
                origin: p.origin === "builtin" ? "override" : p.origin,
                match_md: req.match_md,
                analysis_md: req.analysis_md,
                enrichment_md: req.enrichment_md,
              }
            : p
        ),
      };
      return structuredClone(store.previewContentProfiles);
    },

    async cloneContentProfile(sourceId, newId, newName) {
      const source = store.previewContentProfiles.profiles.find((p) => p.id === sourceId);
      if (!source) {
        throw new Error(`未找到源 Profile：${sourceId}`);
      }
      if (store.previewContentProfiles.profiles.some((p) => p.id === newId)) {
        throw new Error(`Profile ID 已存在：${newId}`);
      }
      let nextDef = source.definition_json;
      try {
        const parsed = JSON.parse(source.definition_json) as Record<string, unknown>;
        parsed.id = newId;
        parsed.name = newName;
        delete parsed.display_names;
        nextDef = JSON.stringify(parsed, null, 2);
      } catch {
        // Keep raw JSON text if preview fixture cannot parse.
      }
      store.previewContentProfiles = {
        ...store.previewContentProfiles,
        profiles: [
          ...store.previewContentProfiles.profiles,
          {
            ...structuredClone(source),
            id: newId,
            name: newName,
            display_name: newName,
            display_names: {},
            origin: "custom",
            definition_json: nextDef,
            rules: { ...source.rules, enabled: true },
          },
        ],
      };
      return structuredClone(store.previewContentProfiles);
    },

    async deleteContentProfile(id) {
      const target = store.previewContentProfiles.profiles.find((p) => p.id === id);
      if (!target) return structuredClone(store.previewContentProfiles);
      if (target.origin === "override") {
        store.previewContentProfiles = {
          ...store.previewContentProfiles,
          profiles: store.previewContentProfiles.profiles.map((p) =>
            p.id === id ? { ...p, origin: "builtin" } : p
          ),
        };
      } else {
        if (store.previewContentProfiles.default_profile === id) {
          throw new Error("不能删除当前默认 Profile");
        }
        store.previewContentProfiles = {
          ...store.previewContentProfiles,
          profiles: store.previewContentProfiles.profiles.filter((p) => p.id !== id),
        };
      }
      return structuredClone(store.previewContentProfiles);
    },

    async importContentProfile() {
      return structuredClone(store.previewContentProfiles);
    },

    async saveContentProfilesConfig(state) {
      const rulesById = new Map(state.profiles.map((p) => [p.id, p.rules]));
      store.previewContentProfiles = {
        ...store.previewContentProfiles,
        default_profile: state.default_profile,
        daily_max_items: state.daily_max_items,
        max_topic_ratio: state.max_topic_ratio,
        profiles: store.previewContentProfiles.profiles.map((p) => {
          const incoming = rulesById.get(p.id);
          return {
            ...p,
            rules: incoming
              ? {
                  ...p.rules,
                  ...incoming,
                }
              : p.rules,
          };
        }),
      };
      return structuredClone(store.previewContentProfiles);
    },

  };
}

import { useDeferredValue, useEffect, useEffectEvent, useRef, useState } from "react";
import { ArrowRight, Check, Pencil, Plus, Save, Sparkles, Trash2, X } from "lucide-react";
import type { NotifyFn } from "../App";
import { localizeBackendMessage, useI18n, type TranslateFn, type TranslationKey } from "../i18n";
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
import type {
  InterestsConfig,
  ProfileConfig,
  ProfileSuggestion,
} from "../lib/types";
import type { SettingsSection } from "./settings/settingsState";
import { formatShortcut, isPlatformMod } from "../lib/desktopShell";
import { MarkdownView } from "../components/MarkdownView";
import { Modal } from "../components/Modal";

interface ProfileViewProps {
  onDirtyChange: (dirty: boolean) => void;
  onJumpSettings?: (section: SettingsSection) => void;
  onNotify: NotifyFn;
  refreshToken?: number;
}

type ProfileTab = "interests" | "profile" | "methodology";

const CUSTOM_KEYWORDS_DIR_ID = "__custom_keywords__";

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

const SUGGESTION_KIND_KEYS: Record<ProfileSuggestion["kind"], TranslationKey> = {
  stance_add: "profile.suggestionKind.stance_add",
  stance_update: "profile.suggestionKind.stance_update",
  criterion_add: "profile.suggestionKind.criterion_add",
  criterion_update: "profile.suggestionKind.criterion_update",
  worldview_hint: "profile.suggestionKind.worldview_hint",
  style_update: "profile.suggestionKind.style_update",
};

const SCOPE_NOTICE_EMPHASIS_TOKEN = "__IDEADIG_SCOPE_EMPHASIS__";
const PROFILE_DATETIME_OPTIONS: Intl.DateTimeFormatOptions = {
  year: "numeric",
  month: "2-digit",
  day: "2-digit",
  hour: "2-digit",
  minute: "2-digit",
  hour12: false,
};

function renderSuggestionKindLabel(kind: ProfileSuggestion["kind"], t: TranslateFn): string {
  const key = SUGGESTION_KIND_KEYS[kind];
  return key ? t(key) : kind;
}

export function ProfileView({
  onDirtyChange, onJumpSettings, onNotify, refreshToken = 0,
}: ProfileViewProps) {
  const { t, formatDateTime, formatNumber } = useI18n();
  const tRef = useRef(t);
  tRef.current = t;
  const [tab, setTab] = useState<ProfileTab>("interests");
  const [confirmDelete, setConfirmDelete] = useState<{
    title: string;
    detail: string;
    run: () => void;
  } | null>(null);
  const [interests, setInterests] = useState<InterestsConfig | null>(null);
  const [loadingInterests, setLoadingInterests] = useState(true);
  const [profile, setProfile] = useState<ProfileConfig | null>(null);
  const [loadingProfile, setLoadingProfile] = useState(true);
  const [methodologyMd, setMethodologyMd] = useState("");
  const methodologyPreview = useDeferredValue(methodologyMd);
  const [methodologyUpdatedAt, setMethodologyUpdatedAt] = useState("");
  const [loadingMethodology, setLoadingMethodology] = useState(true);
  const [editingMethodology, setEditingMethodology] = useState(false);
  const [saving, setSaving] = useState(false);

  const [editingKeyword, setEditingKeyword] = useState<EditingKeywordState | null>(null);
  const [editingStance, setEditingStance] = useState<EditingStanceState | null>(null);

  const [interestsDirty, setInterestsDirty] = useState(false);
  const [profileDirty, setProfileDirty] = useState(false);
  const [savedMethodology, setSavedMethodology] = useState("");
  const interestsModified = interestsDirty || !!editingKeyword;
  const profileModified = profileDirty || !!editingStance;
  const methodologyModified = savedMethodology !== methodologyMd;
  const dirty = interestsModified || profileModified || methodologyModified || saving;
  const canRefresh = useEffectEvent((part: ProfileTab) => {
    if (part === "interests") return !interests || (!saving && !interestsModified);
    if (part === "profile") return !profile || (!saving && !profileModified);
    return !methodologyModified;
  });
  useEffect(() => { onDirtyChange(dirty); }, [dirty, onDirtyChange]);

  // Load each slice independently and asynchronously so the page shell renders immediately.
  useEffect(() => {
    let cancelled = false;

    getInterests()
      .then((intCfg) => {
        if (!cancelled && canRefresh("interests")) setInterests(intCfg);
      })
      .catch((err) => {
        if (!cancelled) {
          onNotify(
            tRef.current("profile.notify.loadInterestsFailed", {
              error: localizeBackendMessage(err instanceof Error ? err.message : String(err), tRef.current),
            })
          );
        }
      })
      .finally(() => {
        if (!cancelled) setLoadingInterests(false);
      });

    getProfile()
      .then((profCfg) => {
        if (!cancelled && canRefresh("profile")) setProfile(profCfg);
      })
      .catch((err) => {
        if (!cancelled) {
          onNotify(
            tRef.current("profile.notify.loadProfileFailed", {
              error: localizeBackendMessage(err instanceof Error ? err.message : String(err), tRef.current),
            })
          );
        }
      })
      .finally(() => {
        if (!cancelled) setLoadingProfile(false);
      });

    getMethodology()
      .then((methDoc) => {
        if (!cancelled && canRefresh("methodology")) {
          setMethodologyMd(methDoc.content_md);
          setSavedMethodology(methDoc.content_md);
          setMethodologyUpdatedAt(methDoc.updated_at);
        }
      })
      .catch((err) => {
        if (!cancelled) {
          onNotify(
            tRef.current("profile.notify.loadMethodologyFailed", {
              error: localizeBackendMessage(err instanceof Error ? err.message : String(err), tRef.current),
            })
          );
        }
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
    if (editingKeyword.dirId === CUSTOM_KEYWORDS_DIR_ID) {
      const existingCustom = base.custom_keywords ?? [];
      if (editingKeyword.isNew) {
        return {
          ...base,
          custom_keywords: [
            ...existingCustom,
            {
              id: editingKeyword.nodeId,
              name: trimmed,
              origin: "user",
            },
          ],
        };
      }
      return {
        ...base,
        custom_keywords: existingCustom.map((node) =>
          node.id === editingKeyword.nodeId ? { ...node, name: trimmed, origin: "user" } : node
        ),
      };
    }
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
            node.id === editingKeyword.nodeId ? { ...node, name: trimmed, origin: "user" } : node
          ),
        };
      }),
    };
  };

  const persistInterests = async (next: InterestsConfig, successMsg: string) => {
    setInterestsDirty(true);
    setInterests(next);
    setSaving(true);
    try {
      const updated = await saveInterests(next);
      setInterestsDirty(false);
      setInterests(updated);
      onNotify(successMsg);
    } catch (err) {
      onNotify(
        t("profile.notify.saveInterestsFailed", {
          error: localizeBackendMessage(err instanceof Error ? err.message : String(err), t),
        })
      );
    } finally {
      setSaving(false);
    }
  };

  const handleSaveInterests = async () => {
    if (!interests) return;
    if (editingKeyword && !editingKeyword.draft.trim()) return onNotify(t("profile.notify.keywordEmpty"));
    const next = applyPendingKeywordDraft(interests);
    setEditingKeyword(null);
    await persistInterests(next, t("profile.notify.interestsSaved"));
  };

  const handleCommitKeyword = async () => {
    if (!interests || !editingKeyword || saving) return;
    const trimmed = editingKeyword.draft.trim();
    if (!trimmed) {
      onNotify(t("profile.notify.keywordEmpty"));
      return;
    }
    const next = applyPendingKeywordDraft(interests);
    setEditingKeyword(null);
    await persistInterests(next, editingKeyword.isNew ? t("profile.notify.keywordAdded") : t("profile.notify.keywordSaved"));
  };

  const handleDeleteKeyword = async () => {
    if (!interests || !editingKeyword || saving) return;
    if (editingKeyword.isNew) {
      setEditingKeyword(null);
      return;
    }
    const next: InterestsConfig =
      editingKeyword.dirId === CUSTOM_KEYWORDS_DIR_ID
        ? {
            ...interests,
            custom_keywords: (interests.custom_keywords ?? []).filter(
              (node) => node.id !== editingKeyword.nodeId
            ),
          }
        : {
            ...interests,
            directions: interests.directions.map((dir) =>
              dir.id === editingKeyword.dirId
                ? { ...dir, nodes: dir.nodes.filter((node) => node.id !== editingKeyword.nodeId) }
                : dir
            ),
          };
    setEditingKeyword(null);
    await persistInterests(next, t("profile.notify.keywordDeleted"));
  };

  const handleCandidate = async (candidateId: string, accept: boolean, directionId?: string) => {
    if (interestsModified || saving) return onNotify(t("profile.notify.saveInterestsBeforeCandidate"));
    setSaving(true);
    try {
      const updated = await acceptInterestCandidate({
        candidate_id: candidateId,
        accept,
        direction_id: directionId ?? null,
      });
      setInterestsDirty(false);
      setInterests(updated);
      onNotify(accept ? t("profile.notify.candidateAccepted") : t("profile.notify.candidateIgnored"));
    } catch (err) {
      onNotify(
        t("profile.notify.candidateFailed", {
          error: localizeBackendMessage(err instanceof Error ? err.message : String(err), t),
        })
      );
    } finally {
      setSaving(false);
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
    setProfileDirty(true);
    setProfile(next);
    setSaving(true);
    try {
      const updated = await saveProfile(next);
      setProfileDirty(false);
      setProfile(updated);
      onNotify(successMsg);
    } catch (err) {
      onNotify(
        t("profile.notify.saveProfileFailed", {
          error: localizeBackendMessage(err instanceof Error ? err.message : String(err), t),
        })
      );
    } finally {
      setSaving(false);
    }
  };

  const handleSaveProfile = async () => {
    if (!profile) return;
    if (editingStance && !editingStance.draft.trim()) return onNotify(t("profile.notify.stanceEmpty"));
    const next = applyPendingStanceDraft(profile);
    setEditingStance(null);
    await persistProfile(next, t("profile.notify.profileSaved"));
  };

  const handleCommitStance = async () => {
    if (!profile || !editingStance || saving) return;
    const trimmed = editingStance.draft.trim();
    if (!trimmed) {
      onNotify(t("profile.notify.stanceEmpty"));
      return;
    }
    const next = applyPendingStanceDraft(profile);
    setEditingStance(null);
    await persistProfile(
      next,
      editingStance.isNew
        ? t("profile.notify.stanceAdded")
        : t("profile.notify.stanceSaved")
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
    await persistProfile(next, t("profile.notify.stanceDeleted"));
  };

  const handleSuggestion = async (suggestionId: string, accept: boolean) => {
    if (profileModified || saving) return onNotify(t("profile.notify.saveProfileBeforeSuggestion"));
    setSaving(true);
    try {
      const updated = await resolveProfileSuggestion({ suggestion_id: suggestionId, accept });
      setProfileDirty(false);
      setProfile(updated);
      onNotify(accept ? t("profile.notify.suggestionAccepted") : t("profile.notify.suggestionIgnored"));
    } catch (err) {
      onNotify(
        t("profile.notify.suggestionFailed", {
          error: localizeBackendMessage(err instanceof Error ? err.message : String(err), t),
        })
      );
    } finally {
      setSaving(false);
    }
  };

  const handleSaveMethodology = async () => {
    setSaving(true);
    try {
      const doc = await saveMethodology(methodologyMd);
      setMethodologyUpdatedAt(doc.updated_at);
      setSavedMethodology(methodologyMd);
      setEditingMethodology(false);
      onNotify(t("profile.notify.methodologySaved"));
    } catch (err) {
      onNotify(
        t("profile.notify.saveMethodologyFailed", {
          error: localizeBackendMessage(err instanceof Error ? err.message : String(err), t),
        })
      );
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

  const editInterests = (next: InterestsConfig) => {
    setInterestsDirty(true);
    setInterests(next);
  };
  const editProfile = (next: ProfileConfig) => {
    setProfileDirty(true);
    setProfile(next);
  };

  const currentTabDirty =
    tab === "interests"
      ? interestsDirty
      : tab === "profile"
        ? profileDirty
        : methodologyModified;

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
            <span>{t("profile.tab.interests")}</span>
            {pendingCandCount > 0 && (
              <span className="tabular-nums font-semibold" style={{ color: "var(--accent)" }}>
                ({formatNumber(pendingCandCount)})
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
            <span>{t("profile.tab.profile")}</span>
            {pendingSugCount > 0 && (
              <span className="tabular-nums font-semibold" style={{ color: "var(--accent)" }}>
                ({formatNumber(pendingSugCount)})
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
            <span>{t("profile.tab.methodology")}</span>
          </button>
        </div>

        {currentTabDirty || saving ? (
          <button
            type="button"
            data-save
            title={t("profile.action.saveTitle", { shortcut: formatShortcut("Mod+S") })}
            disabled={saving || activeTabLoading}
            onClick={() => {
              if (tab === "interests") void handleSaveInterests();
              else if (tab === "profile") void handleSaveProfile();
              else void handleSaveMethodology();
            }}
            className="btn-base btn-primary btn-sm"
          >
            <Save size={12} />
            <span>{saving ? t("profile.action.saving") : t("profile.action.saveChanges")}</span>
          </button>
        ) : (
          <span
            className="inline-flex items-center gap-1 text-[12px]"
            style={{ color: "var(--ink-muted)" }}
          >
            <Check size={12} style={{ color: "var(--success)" }} />
            <span>{t("profile.action.saved")}</span>
          </span>
        )}
      </div>

      {/* Tab 1: Interests */}
      {tab === "interests" && !interests && (
        <div className="p-6 text-[13px]" style={{ color: "var(--ink-muted)" }}>
          {loadingInterests ? t("profile.interests.loading") : t("profile.interests.emptyConfig")}
        </div>
      )}
      {tab === "interests" && interests && (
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
                          onClick={() => void handleCandidate(cand.id, true, cand.suggested_direction_id)}
                          className="btn-base btn-primary btn-sm"
                        >
                          <Check size={12} />
                          <span>{t("profile.interests.accept")}</span>
                        </button>
                        <button
                          type="button"
                          onClick={() => void handleCandidate(cand.id, false)}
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
                  editInterests({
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
                            setEditingKeyword({
                              ...editingKeyword,
                              draft: e.target.value,
                            })
                          }
                          onKeyDown={(e) => {
                            if (e.nativeEvent.isComposing || e.nativeEvent.keyCode === 229) return;
                            if (e.key === "Enter") {
                              e.preventDefault();
                              void handleCommitKeyword();
                            } else if (e.key === "Escape") {
                              e.preventDefault();
                              setEditingKeyword(null);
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
                            void handleCommitKeyword();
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
                            void handleDeleteKeyword();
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
                        setEditingKeyword({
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
                        setEditingKeyword({
                          ...editingKeyword,
                          draft: e.target.value,
                        })
                      }
                      onKeyDown={(e) => {
                        if (e.nativeEvent.isComposing || e.nativeEvent.keyCode === 229) return;
                        if (e.key === "Enter") {
                          e.preventDefault();
                          void handleCommitKeyword();
                        } else if (e.key === "Escape") {
                          e.preventDefault();
                          setEditingKeyword(null);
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
                        void handleCommitKeyword();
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
                        setEditingKeyword(null);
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
                      setEditingKeyword({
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
                          editInterests({ ...interests, directions: next });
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
                          editInterests({ ...interests, directions: next });
                        }}
                        aria-label={t("profile.interests.directionDescAria")}
                        placeholder={t("profile.interests.directionDescPlaceholder")}
                        className="min-w-[200px] flex-1 rounded-[5px] border border-transparent bg-transparent px-2 py-1 text-[12.5px] transition-colors hover:border-[var(--border-strong)] focus:border-[var(--accent)] focus:bg-[var(--bg-surface)]"
                        style={{ color: "var(--ink-secondary)" }}
                      />
                      <button
                        type="button"
                        onClick={() => {
                          const displayName =
                            dir.id === CUSTOM_KEYWORDS_DIR_ID
                              ? t("profile.customKeywords")
                              : dir.name || t("profile.interests.unnamedDirection");
                          setConfirmDelete({
                            title: t("profile.interests.deleteDirectionTitle", { name: displayName }),
                            detail: t("profile.interests.deleteDirectionDetail", { count: dir.nodes.length }),
                            run: () => {
                              if (editingKeyword?.dirId === dir.id) {
                                setEditingKeyword(null);
                              }
                              editInterests({
                                ...interests,
                                directions: interests.directions.filter((_, i) => i !== dIdx),
                              });
                            },
                          });
                        }}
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
                                  setEditingKeyword({
                                    ...editingKeyword,
                                    draft: e.target.value,
                                  })
                                }
                                onKeyDown={(e) => {
                                  if (e.nativeEvent.isComposing || e.nativeEvent.keyCode === 229) return;
                                  if (e.key === "Enter") {
                                    e.preventDefault();
                                    void handleCommitKeyword();
                                  } else if (e.key === "Escape") {
                                    e.preventDefault();
                                    setEditingKeyword(null);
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
                                  void handleCommitKeyword();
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
                                  void handleDeleteKeyword();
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
                              setEditingKeyword({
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
                              setEditingKeyword({
                                ...editingKeyword,
                                draft: e.target.value,
                              })
                            }
                            onKeyDown={(e) => {
                              if (e.nativeEvent.isComposing || e.nativeEvent.keyCode === 229) return;
                              if (e.key === "Enter") {
                                e.preventDefault();
                                void handleCommitKeyword();
                              } else if (e.key === "Escape") {
                                e.preventDefault();
                                setEditingKeyword(null);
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
                              void handleCommitKeyword();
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
                              setEditingKeyword(null);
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
                            setEditingKeyword({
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
      )}

      {/* Tab 2: Cognitive Profile & Stances */}
      {tab === "profile" && !profile && (
        <div className="p-6 text-[13px]" style={{ color: "var(--ink-muted)" }}>
          {loadingProfile ? t("profile.stance.loading") : t("profile.stance.emptyConfig")}
        </div>
      )}
      {tab === "profile" && profile && (
        <div inert={saving} className="scroll-region flex-1 px-6 py-5">
          <div className="mx-auto w-full max-w-[1440px] space-y-5">
            <div
              className="flex flex-wrap items-center justify-between gap-2 rounded-[6px] border px-3.5 py-2.5 text-[12px]"
              style={{
                borderColor: "var(--border)",
                backgroundColor: "var(--bg-canvas)",
                color: "var(--ink-secondary)",
              }}
            >
              <span>
                {(() => {
                  const emphasis = t("profile.stance.scopeNoticeEmphasis");
                  const parts = t("profile.stance.scopeNotice", {
                    emphasis: SCOPE_NOTICE_EMPHASIS_TOKEN,
                  }).split(SCOPE_NOTICE_EMPHASIS_TOKEN);
                  return (
                    <>
                      {parts[0]}
                      <strong>{emphasis}</strong>
                      {parts.slice(1).join(emphasis)}
                    </>
                  );
                })()}
              </span>
              {onJumpSettings && (
                <button
                  type="button"
                  onClick={() => onJumpSettings("content_profiles")}
                  className="btn-base btn-ghost btn-sm shrink-0"
                  style={{ color: "var(--accent)" }}
                >
                  <span>{t("profile.stance.manageContentProfiles")}</span>
                  <ArrowRight size={11} />
                </button>
              )}
            </div>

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
                  {t("profile.stance.suggestionsTitle")}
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
                              {t("profile.stance.suggestionReason", { reason: sug.reason })}
                            </div>
                          )}
                          <div className="font-mono text-[11px]" style={{ color: "var(--ink-muted)" }}>
                            {t("profile.stance.suggestionMeta", {
                              kind: renderSuggestionKindLabel(sug.kind, t),
                              source: sug.source_ref,
                            })}
                          </div>
                        </div>
                        <div className="flex shrink-0 items-center gap-1.5">
                          <button
                            type="button"
                            onClick={() => void handleSuggestion(sug.id, true)}
                            className="btn-base btn-primary btn-sm"
                          >
                            <Check size={12} />
                            <span>{t("profile.stance.acceptSuggestion")}</span>
                          </button>
                          <button
                            type="button"
                            onClick={() => void handleSuggestion(sug.id, false)}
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

            {/* Worldview */}
            <section>
              <div className="mb-2 flex items-center justify-between">
                <h2 className="text-[13.5px] font-semibold">{t("profile.stance.worldviewTitle")}</h2>
                <button
                  type="button"
                  onClick={() => editProfile({ ...profile, worldview: [...profile.worldview, ""] })}
                  className="btn-base btn-secondary btn-sm"
                >
                  <Plus size={12} />
                  <span>{t("profile.stance.addWorldview")}</span>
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
                        editProfile({ ...profile, worldview: next });
                      }}
                      className="input-desktop flex-1"
                    />
                    <button
                      type="button"
                      onClick={() =>
                        editProfile({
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
                <h2 className="text-[13.5px] font-semibold">{t("profile.stance.confirmedTitle")}</h2>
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
                            if (e.nativeEvent.isComposing || e.nativeEvent.keyCode === 229) return;
                            if (isPlatformMod(e.nativeEvent) && e.key === "Enter") {
                              e.preventDefault();
                              void handleCommitStance();
                            } else if (e.key === "Escape") {
                              e.preventDefault();
                              setEditingStance(null);
                            }
                          }}
                          placeholder={t("profile.stance.placeholder")}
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
                            title={t("profile.stance.save")}
                            aria-label={t("profile.stance.save")}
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
                            title={t("profile.stance.delete")}
                            aria-label={t("profile.stance.delete")}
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
                      title={t("profile.stance.editTitle")}
                    >
                      <p className="m-0 whitespace-pre-wrap break-words text-[13px] leading-relaxed">
                        {st.position || t("profile.stance.emptyPlaceholder")}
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
                        if (e.nativeEvent.isComposing || e.nativeEvent.keyCode === 229) return;
                        if (isPlatformMod(e.nativeEvent) && e.key === "Enter") {
                          e.preventDefault();
                          void handleCommitStance();
                        } else if (e.key === "Escape") {
                          e.preventDefault();
                          setEditingStance(null);
                        }
                      }}
                      placeholder={t("profile.stance.placeholder")}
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
                        title={t("profile.stance.save")}
                        aria-label={t("profile.stance.save")}
                      >
                        <Save size={13} />
                      </button>
                      <button
                        type="button"
                        disabled={saving}
                        onClick={(e) => {
                          e.stopPropagation();
                          setEditingStance(null);
                        }}
                        className="btn-base btn-ghost btn-sm px-2"
                        title={t("profile.interests.cancelAddTitle")}
                        aria-label={t("profile.interests.cancelAddAria")}
                      >
                        <X size={13} />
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
                    <span>{t("profile.stance.add")}</span>
                  </button>
                )}
              </div>
            </section>

            {/* Judgment criteria & Writing style */}
            <section className="grid grid-cols-1 gap-4 md:grid-cols-2">
              <div>
                <h2 className="mb-2 text-[13.5px] font-semibold">{t("profile.stance.criteriaTitle")}</h2>
                <textarea
                  aria-label={t("profile.stance.criteriaTitle")}
                  placeholder={t("profile.stance.criteriaPlaceholder")}
                  rows={5}
                  value={profile.criteria.join("\n")}
                  onChange={(e) =>
                    editProfile({
                      ...profile,
                      criteria: e.target.value.split("\n"),
                    })
                  }
                  className="textarea-desktop w-full"
                />
              </div>
              <div>
                <h2 className="mb-2 text-[13.5px] font-semibold">{t("profile.stance.styleTitle")}</h2>
                <textarea
                  rows={2}
                  value={profile.writing_style.tone}
                  onChange={(e) =>
                    editProfile({
                      ...profile,
                      writing_style: { ...profile.writing_style, tone: e.target.value },
                    })
                  }
                  placeholder={t("profile.stance.styleTonePlaceholder")}
                  className="textarea-desktop mb-2 w-full"
                />
                <textarea
                  rows={2}
                  value={profile.writing_style.ppt_guidelines}
                  onChange={(e) =>
                    editProfile({
                      ...profile,
                      writing_style: { ...profile.writing_style, ppt_guidelines: e.target.value },
                    })
                  }
                  placeholder={t("profile.stance.stylePptPlaceholder")}
                  className="textarea-desktop w-full"
                />
              </div>
            </section>
          </div>
        </div>
      )}

      {/* Tab 3: Single-page methodology viewer with source edit / split preview */}
      {tab === "methodology" && loadingMethodology && !methodologyMd && (
        <div className="p-6 text-[13px]" style={{ color: "var(--ink-muted)" }}>
          {t("profile.methodology.loading")}
        </div>
      )}
      {tab === "methodology" && (!loadingMethodology || methodologyMd) && (
        <div className="flex min-h-0 flex-1 flex-col overflow-hidden">
          <div
            className="flex shrink-0 flex-wrap items-center justify-between gap-2 border-b px-5 py-2 text-[12px]"
            style={{ borderColor: "var(--border)", color: "var(--ink-muted)" }}
          >
            <div className="flex items-center gap-2">
              <span className="font-medium" style={{ color: "var(--ink-secondary)" }}>
                {t("profile.methodology.header")}
              </span>
              <button
                type="button"
                disabled={saving}
                aria-pressed={editingMethodology}
                onClick={() => setEditingMethodology((v) => !v)}
                className={`btn-base btn-sm ${editingMethodology ? "btn-primary" : "btn-secondary"}`}
              >
                <Pencil size={12} />
                <span>{editingMethodology ? t("profile.methodology.doneEditing") : t("profile.methodology.edit")}</span>
              </button>
              {methodologyModified && (
                <button
                  type="button"
                  disabled={saving}
                  onClick={() => {
                    setMethodologyMd(savedMethodology);
                    setEditingMethodology(false);
                  }}
                  className="btn-base btn-ghost btn-sm"
                >
                  {t("profile.methodology.discard")}
                </button>
              )}
            </div>
            <span className="tabular-nums">
              {t("profile.methodology.updated", {
                time: methodologyUpdatedAt
                  ? formatDateTime(methodologyUpdatedAt, PROFILE_DATETIME_OPTIONS)
                  : "",
              })}
            </span>
          </div>

          {editingMethodology ? (
            <div className="grid min-h-0 flex-1 grid-cols-1 divide-y overflow-hidden lg:grid-cols-2 lg:divide-x lg:divide-y-0" style={{ borderColor: "var(--border)" }}>
              <textarea
                autoFocus
                aria-label={t("profile.methodology.editorAria")}
                value={methodologyMd}
                onChange={(e) => setMethodologyMd(e.target.value)}
                className="scroll-region h-full resize-none border-0 bg-transparent px-6 py-5 font-mono text-[13px] leading-relaxed focus-visible:outline-offset-[-2px]"
                style={{ color: "var(--ink)" }}
              />
              <div
                className="scroll-region h-full px-6 py-5"
                style={{ backgroundColor: "var(--bg-canvas)" }}
              >
                <div className="mx-auto max-w-[760px]">
                  <MarkdownView markdown={methodologyPreview} className="prose-article" />
                </div>
              </div>
            </div>
          ) : (
            <div
              className="scroll-region flex-1 px-6 py-5"
              style={{ backgroundColor: "var(--bg-canvas)" }}
            >
              <div className="mx-auto max-w-[820px]">
                <MarkdownView markdown={methodologyPreview} className="prose-article" />
              </div>
            </div>
          )}
        </div>
      )}

      {confirmDelete && (
        <Modal
          labelledBy="profile-delete-confirm-title"
          dismissOnBackdrop
          onDismiss={() => setConfirmDelete(null)}
        >
          <div
            className="w-full max-w-[420px] rounded-[8px] border p-4 shadow-lg"
            style={{
              backgroundColor: "var(--bg-surface)",
              borderColor: "var(--border-strong)",
            }}
          >
            <h2 id="profile-delete-confirm-title" className="mb-1.5 text-[14px] font-semibold">
              {confirmDelete.title}
            </h2>
            <p className="mb-4 text-[12.5px] leading-relaxed" style={{ color: "var(--ink-secondary)" }}>
              {confirmDelete.detail}
            </p>
            <div className="flex justify-end gap-2">
              <button
                type="button"
                onClick={() => setConfirmDelete(null)}
                className="btn-base btn-secondary"
              >
                {t("common.cancel")}
              </button>
              <button
                type="button"
                onClick={() => {
                  const fn = confirmDelete.run;
                  setConfirmDelete(null);
                  fn();
                }}
                className="btn-base btn-danger"
              >
                {t("profile.deleteConfirm.confirm")}
              </button>
            </div>
          </div>
        </Modal>
      )}
    </div>
  );
}

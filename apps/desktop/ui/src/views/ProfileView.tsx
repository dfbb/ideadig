import { useDeferredValue, useEffect, useEffectEvent, useRef, useState } from "react";
import { Check, Save } from "lucide-react";
import type { NotifyFn } from "../App";
import { formatBackendError, useI18n } from "../i18n";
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
import type { SettingsSection } from "./settings/settingsState";
import { formatShortcut } from "../lib/desktopShell";
import { Modal } from "../components/Modal";
import {
  CUSTOM_KEYWORDS_DIR_ID,
  InterestsTab,
  type EditingKeywordState,
} from "./profile/InterestsTab";
import {
  CognitiveProfileTab,
  type EditingStanceState,
} from "./profile/CognitiveProfileTab";
import { MethodologyTab } from "./profile/MethodologyTab";

interface ProfileViewProps {
  onDirtyChange: (dirty: boolean) => void;
  onJumpSettings?: (section: SettingsSection) => void;
  onNotify: NotifyFn;
  refreshToken?: number;
}

type ProfileTab = "interests" | "profile" | "methodology";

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
              error: formatBackendError(err, tRef.current),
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
              error: formatBackendError(err, tRef.current),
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
              error: formatBackendError(err, tRef.current),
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
          error: formatBackendError(err, t),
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
          error: formatBackendError(err, t),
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
          error: formatBackendError(err, t),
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
          error: formatBackendError(err, t),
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
          error: formatBackendError(err, t),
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
      {tab === "interests" && (
        <InterestsTab
          interests={interests}
          loadingInterests={loadingInterests}
          saving={saving}
          editingKeyword={editingKeyword}
          onEditingKeywordChange={setEditingKeyword}
          onEditInterests={editInterests}
          onCommitKeyword={() => void handleCommitKeyword()}
          onDeleteKeyword={() => void handleDeleteKeyword()}
          onCandidate={(candidateId, accept, directionId) =>
            void handleCandidate(candidateId, accept, directionId)
          }
          onRequestDeleteDirection={(dirId, dirIdx, dirName, nodeCount) => {
            if (!interests) return;
            const displayName =
              dirId === CUSTOM_KEYWORDS_DIR_ID
                ? t("profile.customKeywords")
                : dirName || t("profile.interests.unnamedDirection");
            setConfirmDelete({
              title: t("profile.interests.deleteDirectionTitle", { name: displayName }),
              detail: t("profile.interests.deleteDirectionDetail", { count: nodeCount }),
              run: () => {
                if (editingKeyword?.dirId === dirId) {
                  setEditingKeyword(null);
                }
                editInterests({
                  ...interests,
                  directions: interests.directions.filter((_, i) => i !== dirIdx),
                });
              },
            });
          }}
          onJumpSettings={onJumpSettings}
          t={t}
          formatNumber={formatNumber}
        />
      )}

      {/* Tab 2: Cognitive Profile & Stances */}
      {tab === "profile" && (
        <CognitiveProfileTab
          profile={profile}
          loadingProfile={loadingProfile}
          saving={saving}
          editingStance={editingStance}
          onEditingStanceChange={setEditingStance}
          onEditProfile={editProfile}
          onCommitStance={() => void handleCommitStance()}
          onDeleteStance={() => void handleDeleteStance()}
          onSuggestion={(suggestionId, accept) => void handleSuggestion(suggestionId, accept)}
          onJumpSettings={onJumpSettings}
          t={t}
        />
      )}

      {/* Tab 3: Single-page methodology viewer with source edit / split preview */}
      {tab === "methodology" && (
        <MethodologyTab
          methodologyMd={methodologyMd}
          methodologyPreview={methodologyPreview}
          methodologyUpdatedAt={methodologyUpdatedAt}
          loadingMethodology={loadingMethodology}
          editingMethodology={editingMethodology}
          methodologyModified={methodologyModified}
          saving={saving}
          onMethodologyMdChange={setMethodologyMd}
          onToggleEditing={() => setEditingMethodology((v) => !v)}
          onDiscard={() => {
            setMethodologyMd(savedMethodology);
            setEditingMethodology(false);
          }}
          t={t}
          formatDateTime={formatDateTime}
        />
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

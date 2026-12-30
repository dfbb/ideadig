import { ArrowRight, Check, Plus, Save, Trash2, X } from "lucide-react";
import type { TranslateFn, TranslationKey } from "../../i18n";
import { isPlatformMod } from "../../lib/desktopShell";
import type { ProfileConfig, ProfileSuggestion } from "../../lib/types";
import type { SettingsSection } from "../settings/settingsState";

export interface EditingStanceState {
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

function renderSuggestionKindLabel(kind: ProfileSuggestion["kind"], t: TranslateFn): string {
  const key = SUGGESTION_KIND_KEYS[kind];
  return key ? t(key) : kind;
}

interface CognitiveProfileTabProps {
  profile: ProfileConfig | null;
  loadingProfile: boolean;
  saving: boolean;
  editingStance: EditingStanceState | null;
  onEditingStanceChange: (next: EditingStanceState | null) => void;
  onEditProfile: (next: ProfileConfig) => void;
  onCommitStance: () => void;
  onDeleteStance: () => void;
  onSuggestion: (suggestionId: string, accept: boolean) => void;
  onJumpSettings?: (section: SettingsSection) => void;
  t: TranslateFn;
}

export function CognitiveProfileTab({
  profile,
  loadingProfile,
  saving,
  editingStance,
  onEditingStanceChange,
  onEditProfile,
  onCommitStance,
  onDeleteStance,
  onSuggestion,
  onJumpSettings,
  t,
}: CognitiveProfileTabProps) {
  if (!profile) {
    return (
      <div className="p-6 text-[13px]" style={{ color: "var(--ink-muted)" }}>
        {loadingProfile ? t("profile.stance.loading") : t("profile.stance.emptyConfig")}
      </div>
    );
  }

  return (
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
                        onClick={() => onSuggestion(sug.id, true)}
                        className="btn-base btn-primary btn-sm"
                      >
                        <Check size={12} />
                        <span>{t("profile.stance.acceptSuggestion")}</span>
                      </button>
                      <button
                        type="button"
                        onClick={() => onSuggestion(sug.id, false)}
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
              onClick={() => onEditProfile({ ...profile, worldview: [...profile.worldview, ""] })}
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
                    onEditProfile({ ...profile, worldview: next });
                  }}
                  className="input-desktop flex-1"
                />
                <button
                  type="button"
                  onClick={() =>
                    onEditProfile({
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
                        onEditingStanceChange({
                          ...editingStance,
                          draft: e.target.value,
                        })
                      }
                      onKeyDown={(e) => {
                        if (e.nativeEvent.isComposing || e.nativeEvent.keyCode === 229) return;
                        if (isPlatformMod(e.nativeEvent) && e.key === "Enter") {
                          e.preventDefault();
                          onCommitStance();
                        } else if (e.key === "Escape") {
                          e.preventDefault();
                          onEditingStanceChange(null);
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
                          onCommitStance();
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
                          onDeleteStance();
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
                    onEditingStanceChange({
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
                    onEditingStanceChange({
                      ...editingStance,
                      draft: e.target.value,
                    })
                  }
                  onKeyDown={(e) => {
                    if (e.nativeEvent.isComposing || e.nativeEvent.keyCode === 229) return;
                    if (isPlatformMod(e.nativeEvent) && e.key === "Enter") {
                      e.preventDefault();
                      onCommitStance();
                    } else if (e.key === "Escape") {
                      e.preventDefault();
                      onEditingStanceChange(null);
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
                      onCommitStance();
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
                      onEditingStanceChange(null);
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
                  onEditingStanceChange({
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
                onEditProfile({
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
                onEditProfile({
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
                onEditProfile({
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
  );
}

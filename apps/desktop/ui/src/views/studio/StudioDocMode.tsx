import {
  ArrowDown,
  ArrowUp,
  ChevronDown,
  ChevronRight,
  FileText,
  FolderOpen,
  Play,
  Plus,
  Trash2,
  X,
} from "lucide-react";
import { MarkdownView } from "../../components/MarkdownView";
import type { TranslateFn, TranslationKey } from "../../i18n";
import { openExternalPath } from "../../lib/ipc";
import type { DocumentBlueprint } from "../../lib/types";

export type DraftViewMode = "split" | "edit" | "preview";

const DOC_SAMPLE_KEYS: ReadonlyArray<TranslationKey> = [
  "studio.doc.sampleTopic1",
  "studio.doc.sampleTopic2",
  "studio.doc.sampleTopic3",
];

interface StudioDocModeProps {
  docTopic: string;
  docKind: "article" | "report" | "speech";
  docSourceIds: string[];
  blueprint: DocumentBlueprint | null;
  blueprintCollapsed: boolean;
  blueprintChanged: boolean;
  draftMd: string;
  draftPreview: string;
  draftSaved: boolean | null;
  restoredDraft: boolean;
  draftWordCount: number;
  draftViewMode: DraftViewMode;
  hasDraft: boolean;
  exportPath: string | null;
  isBusy: boolean;
  loadingProjects: boolean;
  creatingBlueprint: boolean;
  docStreaming: boolean;
  keyPointSeparator: string;
  onDocTopicChange: (value: string) => void;
  onDocKindChange: (kind: "article" | "report" | "speech") => void;
  onRemoveSourceId: (id: string) => void;
  onBlueprintChange: (next: DocumentBlueprint) => void;
  onToggleBlueprintCollapsed: () => void;
  onMoveBlueprintSection: (idx: number, delta: -1 | 1) => void;
  onCreateBlueprint: () => void;
  onGenerateDraft: () => void;
  onDraftChange: (value: string) => void;
  onDraftViewModeChange: (mode: DraftViewMode) => void;
  onConfirmAction: (message: string, run: () => void) => void;
  t: TranslateFn;
}

export function StudioDocMode({
  docTopic,
  docKind,
  docSourceIds,
  blueprint,
  blueprintCollapsed,
  blueprintChanged,
  draftMd,
  draftPreview,
  draftSaved,
  restoredDraft,
  draftWordCount,
  draftViewMode,
  hasDraft,
  exportPath,
  isBusy,
  loadingProjects,
  creatingBlueprint,
  docStreaming,
  keyPointSeparator,
  onDocTopicChange,
  onDocKindChange,
  onRemoveSourceId,
  onBlueprintChange,
  onToggleBlueprintCollapsed,
  onMoveBlueprintSection,
  onCreateBlueprint,
  onGenerateDraft,
  onDraftChange,
  onDraftViewModeChange,
  onConfirmAction,
  t,
}: StudioDocModeProps) {
  return (
    <div className="scroll-region flex-1 px-6 py-5">
      <div className="mx-auto max-w-[880px] space-y-5">
        {!blueprint && !hasDraft && (
          <div className="pt-[10vh] text-center">
            <FileText size={26} className="mx-auto mb-3.5 text-[var(--accent)]" />
            <h2 className="mb-2 text-[19px] font-semibold">{t("studio.doc.emptyTitle")}</h2>
            <p className="text-[13px] text-[var(--ink-secondary)]">
              {t("studio.doc.emptySubtitle")}
            </p>
          </div>
        )}
        <div className="flex flex-wrap items-center gap-2">
          <input
            type="text"
            aria-label={t("studio.doc.topicAria")}
            disabled={isBusy || loadingProjects}
            value={docTopic}
            onChange={(e) => onDocTopicChange(e.target.value)}
            onKeyDown={(e) => {
              if (e.nativeEvent.isComposing || e.keyCode === 229) return;
              if (e.key === "Enter" && docTopic.trim() && !isBusy && !loadingProjects) {
                e.preventDefault();
                if (blueprintChanged || draftSaved === false) {
                  onConfirmAction(t("studio.confirm.newBlueprintReplace"), onCreateBlueprint);
                } else onCreateBlueprint();
              }
            }}
            placeholder={t("studio.doc.topicPlaceholder")}
            className="input-desktop min-w-[260px] flex-1"
          />
          <select
            disabled={isBusy || loadingProjects}
            value={docKind}
            onChange={(e) => onDocKindChange(e.target.value as "article" | "report" | "speech")}
            className="input-desktop"
            aria-label={t("studio.doc.kindAria")}
          >
            <option value="article">{t("studio.kind.article")}</option>
            <option value="report">{t("studio.kind.report")}</option>
            <option value="speech">{t("studio.kind.speech")}</option>
          </select>
          <button
            type="button"
            disabled={loadingProjects || isBusy || !docTopic.trim()}
            onClick={() => {
              if (blueprintChanged || draftSaved === false) {
                onConfirmAction(t("studio.confirm.newBlueprintReplace"), onCreateBlueprint);
              } else onCreateBlueprint();
            }}
            className="btn-base btn-primary"
          >
            {creatingBlueprint ? t("studio.doc.creatingBlueprint") : t("studio.doc.createBlueprint")}
          </button>
        </div>

        {!blueprint && !hasDraft && !docTopic.trim() && (
          <div className="flex flex-wrap items-center justify-center gap-2 pt-1">
            <span className="text-[11.5px]" style={{ color: "var(--ink-muted)" }}>
              {t("studio.quickStart.label")}
            </span>
            {DOC_SAMPLE_KEYS.map((key) => {
              const sample = t(key);
              return (
                <button
                  key={key}
                  type="button"
                  onClick={() => onDocTopicChange(sample)}
                  className="rounded-full border px-3 py-1 text-[12px] transition-colors hover:border-[var(--accent)] hover:text-[var(--accent)]"
                  style={{
                    borderColor: "var(--border-strong)",
                    backgroundColor: "var(--bg-canvas)",
                    color: "var(--ink-secondary)",
                  }}
                >
                  {sample}
                </button>
              );
            })}
          </div>
        )}

        {docSourceIds.length > 0 && (
          <div className="flex flex-wrap items-center gap-1.5 text-[11.5px]">
            <span style={{ color: "var(--ink-muted)" }}>{t("studio.doc.linkedRefsLabel")}</span>
            {docSourceIds.map((wid) => (
              <span
                key={wid}
                className="inline-flex items-center gap-1 rounded-[4px] border px-2 py-0.5 font-mono text-[11px]"
                style={{
                  borderColor: "var(--border-strong)",
                  backgroundColor: "var(--bg-canvas)",
                  color: "var(--ink-secondary)",
                }}
              >
                <span>{wid}</span>
                <button
                  type="button"
                  aria-label={t("studio.doc.removeRefAria", { id: wid })}
                  onClick={() => onRemoveSourceId(wid)}
                  className="btn-ghost rounded p-0.5"
                >
                  <X size={10} />
                </button>
              </span>
            ))}
          </div>
        )}

        {blueprint && (
          <section
            className="rounded-[6px] border p-4"
            style={{
              borderColor: "var(--border)",
              backgroundColor: "var(--bg-canvas)",
            }}
          >
            <div className="flex flex-wrap items-center justify-between gap-2">
              <button
                type="button"
                onClick={onToggleBlueprintCollapsed}
                aria-expanded={!blueprintCollapsed}
                className="flex items-center gap-1.5 text-[13px] font-semibold"
              >
                {blueprintCollapsed ? <ChevronRight size={13} /> : <ChevronDown size={13} />}
                <span>{t("studio.doc.blueprintHeading", { count: blueprint.sections.length })}</span>
              </button>
              <div className="flex items-center gap-1.5">
                {!blueprintCollapsed && (
                  <button
                    type="button"
                    disabled={isBusy}
                    onClick={() =>
                      onBlueprintChange({
                        ...blueprint,
                        sections: [
                          ...blueprint.sections,
                          {
                            id: `sec-${Date.now()}`,
                            heading: t("studio.doc.newSectionHeading", { index: blueprint.sections.length + 1 }),
                            key_points: [""],
                            citations: [],
                          },
                        ],
                      })
                    }
                    className="btn-base btn-secondary btn-sm"
                  >
                    <Plus size={12} />
                    <span>{t("studio.doc.addSection")}</span>
                  </button>
                )}
                <button
                  type="button"
                  disabled={isBusy}
                  onClick={() => {
                    if (hasDraft) onConfirmAction(t("studio.confirm.regenerateDraftReplace"), onGenerateDraft);
                    else onGenerateDraft();
                  }}
                  className="btn-base btn-primary btn-sm"
                >
                  <Play size={12} />
                  <span>{docStreaming ? t("studio.doc.generatingDraft") : t("studio.doc.generateDraft")}</span>
                </button>
              </div>
            </div>

            {!blueprintCollapsed && (
              <>
                <label className="mb-2 mt-3 block text-[12px]" style={{ color: "var(--ink-secondary)" }}>
                  {t("studio.doc.thesisLabel")}
                  <input
                    type="text"
                    readOnly={isBusy}
                    value={blueprint.thesis}
                    onChange={(e) => onBlueprintChange({ ...blueprint, thesis: e.target.value })}
                    className="input-desktop mt-1 w-full"
                  />
                </label>

                <div inert={isBusy} className="mt-3 space-y-2.5">
                  {blueprint.sections.map((sec, idx) => (
                    <div
                      key={sec.id}
                      className="rounded-[5px] border p-2.5"
                      style={{
                        borderColor: "var(--border)",
                        backgroundColor: "var(--bg-surface)",
                      }}
                    >
                      <div className="mb-1.5 flex items-center gap-1.5">
                        <input
                          type="text"
                          aria-label={t("studio.doc.sectionTitleAria", { index: idx + 1 })}
                          value={sec.heading}
                          onChange={(e) => {
                            const next = [...blueprint.sections];
                            next[idx] = { ...sec, heading: e.target.value };
                            onBlueprintChange({ ...blueprint, sections: next });
                          }}
                          className="input-desktop flex-1 font-medium"
                        />
                        <button
                          type="button"
                          disabled={idx === 0}
                          onClick={() => onMoveBlueprintSection(idx, -1)}
                          className="btn-base btn-ghost btn-sm px-1"
                          title={t("studio.doc.moveSectionUp")}
                          aria-label={t("studio.doc.moveSectionUp")}
                        >
                          <ArrowUp size={12} />
                        </button>
                        <button
                          type="button"
                          disabled={idx === blueprint.sections.length - 1}
                          onClick={() => onMoveBlueprintSection(idx, 1)}
                          className="btn-base btn-ghost btn-sm px-1"
                          title={t("studio.doc.moveSectionDown")}
                          aria-label={t("studio.doc.moveSectionDown")}
                        >
                          <ArrowDown size={12} />
                        </button>
                        <button
                          type="button"
                          onClick={() =>
                            onBlueprintChange({
                              ...blueprint,
                              sections: blueprint.sections.filter((_, i) => i !== idx),
                            })
                          }
                          className="btn-base btn-ghost btn-sm px-1.5"
                          title={t("studio.doc.deleteSection")}
                          aria-label={t("studio.doc.deleteSection")}
                        >
                          <Trash2 size={12} />
                        </button>
                      </div>
                      <input
                        type="text"
                        aria-label={t("studio.doc.sectionPointsAria", { index: idx + 1 })}
                        value={sec.key_points.join(keyPointSeparator)}
                        onChange={(e) => {
                          const next = [...blueprint.sections];
                          next[idx] = {
                            ...sec,
                            key_points: e.target.value.split(keyPointSeparator),
                          };
                          onBlueprintChange({ ...blueprint, sections: next });
                        }}
                        className="input-desktop w-full text-[12px]"
                        placeholder={t("studio.doc.sectionPointsPlaceholder")}
                      />
                    </div>
                  ))}
                </div>
              </>
            )}
          </section>
        )}

        {hasDraft && (
          <section className="space-y-2">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div className="flex flex-wrap items-center gap-2">
                <h3 className="text-[13px] font-semibold">{t("studio.doc.draftHeading")}</h3>
                <span className="text-[11.5px] tabular-nums" style={{ color: "var(--ink-muted)" }}>
                  {t("studio.doc.charCount", { count: draftWordCount })}
                </span>
                {draftSaved === false && <span role="alert" className="text-[11.5px] text-[var(--danger)]">{t("studio.doc.draftUnsaved")}</span>}
                {draftSaved && <span className="text-[11.5px] text-[var(--ink-muted)]">{t("studio.doc.draftSaved")}</span>}
                {restoredDraft && (
                  <span className="text-[11.5px]" style={{ color: "var(--accent)" }}>
                    {t("studio.doc.draftRestored")}
                  </span>
                )}
              </div>
              <div className="flex items-center gap-2">
                <div className="segmented" role="tablist" aria-label={t("studio.doc.viewModeAria")}>
                  {(
                    [
                      ["edit", t("studio.doc.viewEdit")],
                      ["split", t("studio.doc.viewSplit")],
                      ["preview", t("studio.doc.viewPreview")],
                    ] as const
                  ).map(([id, label]) => (
                    <button
                      key={id}
                      type="button"
                      role="tab"
                      aria-selected={draftViewMode === id}
                      onClick={() => onDraftViewModeChange(id)}
                      className="segmented-item"
                    >
                      {label}
                    </button>
                  ))}
                </div>
                {exportPath && (
                  <button
                    type="button"
                    onClick={() => void openExternalPath({ target: exportPath, reveal_in_folder: true })}
                    title={exportPath}
                    className="btn-base btn-ghost btn-sm text-[11.5px]"
                  >
                    <FolderOpen size={12} />
                    <span>{t("studio.doc.revealExport")}</span>
                  </button>
                )}
              </div>
            </div>
            <div
              className={
                draftViewMode === "split"
                  ? "grid grid-cols-1 gap-4 lg:grid-cols-2"
                  : "grid grid-cols-1"
              }
            >
              {draftViewMode !== "preview" && (
                <textarea
                  aria-label={t("studio.doc.editorAria")}
                  readOnly={isBusy}
                  value={draftMd}
                  onChange={(e) => onDraftChange(e.target.value)}
                  rows={draftViewMode === "edit" ? 24 : 18}
                  className="textarea-desktop font-mono text-[12px]"
                />
              )}
              {draftViewMode !== "edit" && (
                <div
                  className={`scroll-region rounded-[6px] border p-4 ${draftViewMode === "preview" ? "max-h-[640px]" : "max-h-[460px]"}`}
                  style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
                >
                  <MarkdownView markdown={draftPreview} />
                </div>
              )}
            </div>
          </section>
        )}
      </div>
    </div>
  );
}

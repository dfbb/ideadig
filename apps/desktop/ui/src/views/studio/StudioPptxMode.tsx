import {
  ArrowDown,
  ArrowUp,
  ExternalLink,
  FolderOpen,
  Play,
  Plus,
  Presentation,
  RefreshCw,
  Trash2,
} from "lucide-react";
import type { TranslateFn, TranslationKey } from "../../i18n";
import { openExternalPath } from "../../lib/ipc";
import type { SlideOutlineItem } from "../../lib/types";

const PPT_SAMPLE_KEYS: ReadonlyArray<TranslationKey> = [
  "studio.ppt.sampleTopic1",
  "studio.ppt.sampleTopic2",
  "studio.ppt.sampleTopic3",
];

interface StudioPptxModeProps {
  pptTopic: string;
  effectivePptAudience: string;
  pptSlidesCount: number;
  pptOutline: SlideOutlineItem[];
  pptLogs: string[];
  pptPath: string | null;
  pptSummaries: string[];
  pptRevision: string;
  outlineChanged: boolean;
  isBusy: boolean;
  loadingProjects: boolean;
  pptBusy: boolean;
  onPptTopicChange: (value: string) => void;
  onPptAudienceChange: (value: string) => void;
  onPptSlidesCountChange: (count: number) => void;
  onPptOutlineChange: (next: SlideOutlineItem[]) => void;
  onMovePptSlide: (idx: number, delta: -1 | 1) => void;
  onPptRevisionChange: (value: string) => void;
  onGenerateOutline: () => void;
  onBuildPptx: () => void;
  onRevisePptx: () => void;
  onConfirmAction: (message: string, run: () => void) => void;
  t: TranslateFn;
}

export function StudioPptxMode({
  pptTopic,
  effectivePptAudience,
  pptSlidesCount,
  pptOutline,
  pptLogs,
  pptPath,
  pptSummaries,
  pptRevision,
  outlineChanged,
  isBusy,
  loadingProjects,
  pptBusy,
  onPptTopicChange,
  onPptAudienceChange,
  onPptSlidesCountChange,
  onPptOutlineChange,
  onMovePptSlide,
  onPptRevisionChange,
  onGenerateOutline,
  onBuildPptx,
  onRevisePptx,
  onConfirmAction,
  t,
}: StudioPptxModeProps) {
  return (
    <div className="scroll-region flex-1 px-6 py-5">
      <div className="mx-auto max-w-[880px] space-y-5">
        {!pptOutline.length && !pptLogs.length && !pptPath && (
          <div className="pt-[12vh] text-center">
            <Presentation size={26} className="mx-auto mb-4 text-[var(--accent)]" />
            <h2 className="mb-2 text-[19px] font-semibold">{t("studio.ppt.emptyTitle")}</h2>
            <p className="text-[13px] text-[var(--ink-secondary)]">
              {t("studio.ppt.emptySubtitle")}
            </p>
          </div>
        )}
        <div
          className="rounded-[6px] border p-4"
          style={{
            borderColor: "var(--border)",
            backgroundColor: "var(--bg-canvas)",
          }}
        >
          <div className="mb-3 flex items-center justify-between">
            <h3 className="text-[13px] font-semibold">
              {t("studio.ppt.setupHeading")}
            </h3>
          </div>
          <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-4">
            <input
              type="text"
              aria-label={t("studio.ppt.topicAria")}
              disabled={isBusy || loadingProjects}
              value={pptTopic}
              onChange={(e) => onPptTopicChange(e.target.value)}
              placeholder={t("studio.ppt.topicPlaceholder")}
              className="input-desktop sm:col-span-2"
            />
            <input
              type="text"
              aria-label={t("studio.ppt.audienceAria")}
              disabled={isBusy || loadingProjects}
              value={effectivePptAudience}
              onChange={(e) => onPptAudienceChange(e.target.value)}
              placeholder={t("studio.ppt.audiencePlaceholder")}
              className="input-desktop"
            />
            <div className="flex items-center gap-2">
              <input
                type="number"
                min={3}
                max={30}
                disabled={isBusy || loadingProjects}
                value={pptSlidesCount}
                onChange={(e) => onPptSlidesCountChange(Number(e.target.value) || 8)}
                className="input-desktop w-[70px] tabular-nums"
                aria-label={t("studio.ppt.slidesAria")}
              />
              <button
                type="button"
                disabled={loadingProjects || isBusy || !pptTopic.trim() || !Number.isInteger(pptSlidesCount) || pptSlidesCount < 3 || pptSlidesCount > 30}
                onClick={() => {
                  if (outlineChanged) onConfirmAction(t("studio.confirm.regenerateOutlineReplace"), onGenerateOutline);
                  else onGenerateOutline();
                }}
                className="btn-base btn-primary flex-1"
              >
                {t("studio.ppt.generateOutline")}
              </button>
            </div>
          </div>
          {(!Number.isInteger(pptSlidesCount) || pptSlidesCount < 3 || pptSlidesCount > 30) && (
            <p role="alert" className="mt-2 text-[11.5px]" style={{ color: "var(--danger)" }}>
              {t("studio.ppt.slidesError")}
            </p>
          )}
        </div>

        {!pptOutline.length && !pptLogs.length && !pptPath && !pptTopic.trim() && (
          <div className="flex flex-wrap items-center justify-center gap-2">
            <span className="text-[11.5px]" style={{ color: "var(--ink-muted)" }}>
              {t("studio.quickStart.label")}
            </span>
            {PPT_SAMPLE_KEYS.map((key) => {
              const sample = t(key);
              return (
                <button
                  key={key}
                  type="button"
                  onClick={() => onPptTopicChange(sample)}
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

        {/* Editable Slide Outline */}
        {pptOutline.length > 0 && (
          <section className="space-y-2.5">
            <div className="flex items-center justify-between">
              <h3 className="text-[13px] font-semibold">
                {t("studio.ppt.outlineHeading", { count: pptOutline.length })}
              </h3>
              <div className="flex items-center gap-2">
                <button
                  type="button"
                  onClick={() =>
                    onPptOutlineChange([
                      ...pptOutline,
                      {
                        index: pptOutline.length + 1,
                        title: t("studio.ppt.newSlideTitle"),
                        core_claim: "",
                        visual_suggestion: "",
                        citations: [],
                        speaker_notes: "",
                      },
                    ])
                  }
                  className="btn-base btn-secondary btn-sm"
                >
                  <Plus size={12} />
                  <span>{t("studio.ppt.addSlide")}</span>
                </button>
                <button
                  type="button"
                  disabled={pptBusy}
                  onClick={onBuildPptx}
                  className="btn-base btn-primary btn-sm"
                >
                  <Play size={12} />
                  <span>{pptBusy ? t("studio.ppt.buildingPpt") : t("studio.ppt.buildPpt")}</span>
                </button>
              </div>
            </div>

            <div inert={pptBusy} className="space-y-2">
              {pptOutline.map((slide, idx) => (
                <div
                  key={idx}
                  className="rounded-[5px] border p-3"
                  style={{
                    borderColor: "var(--border)",
                    backgroundColor: "var(--bg-canvas)",
                  }}
                >
                  <div className="mb-2 flex items-center gap-2">
                    <span className="font-mono text-[12px] font-semibold tabular-nums" style={{ color: "var(--accent)" }}>
                      P{slide.index}
                    </span>
                    <input
                      type="text"
                      aria-label={t("studio.ppt.slideTitleAria", { index: slide.index })}
                      value={slide.title}
                      onChange={(e) => {
                        const next = [...pptOutline];
                        next[idx] = { ...slide, title: e.target.value };
                        onPptOutlineChange(next);
                      }}
                      className="input-desktop flex-1 font-medium"
                    />
                    <button
                      type="button"
                      disabled={idx === 0}
                      onClick={() => onMovePptSlide(idx, -1)}
                      className="btn-base btn-ghost btn-sm px-1"
                      title={t("studio.ppt.moveSlideUp")}
                      aria-label={t("studio.ppt.moveSlideUp")}
                    >
                      <ArrowUp size={12} />
                    </button>
                    <button
                      type="button"
                      disabled={idx === pptOutline.length - 1}
                      onClick={() => onMovePptSlide(idx, 1)}
                      className="btn-base btn-ghost btn-sm px-1"
                      title={t("studio.ppt.moveSlideDown")}
                      aria-label={t("studio.ppt.moveSlideDown")}
                    >
                      <ArrowDown size={12} />
                    </button>
                    <button
                      type="button"
                      onClick={() =>
                        onPptOutlineChange(
                          pptOutline
                            .filter((_, i) => i !== idx)
                            .map((s, i) => ({ ...s, index: i + 1 }))
                        )
                      }
                      className="btn-base btn-ghost btn-sm px-1.5"
                      title={t("studio.ppt.deleteSlide")}
                      aria-label={t("studio.ppt.deleteSlide")}
                    >
                      <Trash2 size={12} />
                    </button>
                  </div>
                  <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
                    <input
                      type="text"
                      value={slide.core_claim}
                      onChange={(e) => {
                        const next = [...pptOutline];
                        next[idx] = { ...slide, core_claim: e.target.value };
                        onPptOutlineChange(next);
                      }}
                      placeholder={t("studio.ppt.slideClaimPlaceholder")}
                      className="input-desktop text-[12px]"
                    />
                    <input
                      type="text"
                      value={slide.visual_suggestion}
                      onChange={(e) => {
                        const next = [...pptOutline];
                        next[idx] = { ...slide, visual_suggestion: e.target.value };
                        onPptOutlineChange(next);
                      }}
                      placeholder={t("studio.ppt.slideVisualPlaceholder")}
                      className="input-desktop text-[12px]"
                    />
                  </div>
                </div>
              ))}
            </div>
          </section>
        )}

        {/* Live sandbox build log */}
        {pptLogs.length > 0 && (
          <section>
            <h4 className="mb-1.5 text-[12px] font-semibold" style={{ color: "var(--ink-secondary)" }}>
              {t("studio.ppt.logsHeading")}
            </h4>
            <pre
              className="selectable max-h-[150px] overflow-auto rounded-[5px] border p-2.5 text-[11.5px]"
              style={{
                borderColor: "var(--border)",
                backgroundColor: "var(--bg-canvas)",
                fontFamily: "var(--font-mono)",
              }}
            >
              {pptLogs.join("\n")}
            </pre>
          </section>
        )}

        {/* Generated .pptx artifact + multi-turn Revise */}
        {pptPath && (
          <section
            className="rounded-[6px] border p-4"
            style={{
              borderColor: "var(--layer-stance)",
              backgroundColor: "var(--layer-stance-bg)",
            }}
          >
            <div className="mb-2 flex flex-wrap items-center justify-between gap-2">
              <div>
                <div className="text-[13px] font-semibold" style={{ color: "var(--layer-stance)" }}>
                  {t("studio.ppt.doneHeading")}
                </div>
                <div className="selectable font-mono text-[12px]" style={{ color: "var(--ink)" }}>
                  {pptPath}
                </div>
              </div>
              <div className="flex items-center gap-1.5">
                <button
                  type="button"
                  onClick={() => void openExternalPath({ target: pptPath, reveal_in_folder: false })}
                  className="btn-base btn-primary btn-sm"
                >
                  <ExternalLink size={12} />
                  <span>{t("studio.ppt.openSystem")}</span>
                </button>
                <button
                  type="button"
                  onClick={() => void openExternalPath({ target: pptPath, reveal_in_folder: true })}
                  className="btn-base btn-secondary btn-sm"
                >
                  <FolderOpen size={12} />
                  <span>{t("studio.ppt.revealFile")}</span>
                </button>
              </div>
            </div>

            {pptSummaries.length > 0 && (
              <ul className="selectable mb-3 list-disc space-y-1 pl-5 text-[12.5px]">
                {pptSummaries.map((line, i) => (
                  <li key={i}>{line}</li>
                ))}
              </ul>
            )}

            {/* Multi-turn Revise prompt */}
            <div className="flex items-center gap-2 border-t pt-2" style={{ borderColor: "var(--border)" }}>
              <input
                type="text"
                aria-label={t("studio.ppt.revisionAria")}
                readOnly={pptBusy}
                value={pptRevision}
                onChange={(e) => onPptRevisionChange(e.target.value)}
                onKeyDown={(e) => {
                  if (e.nativeEvent.isComposing || e.nativeEvent.keyCode === 229) return;
                  if (e.key === "Enter") {
                    e.preventDefault();
                    onRevisePptx();
                  }
                }}
                placeholder={t("studio.ppt.revisionPlaceholder")}
                className="input-desktop flex-1"
              />
              <button
                type="button"
                disabled={pptBusy || !pptRevision.trim()}
                onClick={onRevisePptx}
                className="btn-base btn-secondary"
              >
                <RefreshCw size={12} />
                <span>{t("studio.ppt.reviseButton")}</span>
              </button>
            </div>
          </section>
        )}
      </div>
    </div>
  );
}

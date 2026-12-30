import { Pencil } from "lucide-react";
import { MarkdownView } from "../../components/MarkdownView";
import type { TranslateFn } from "../../i18n";

const PROFILE_DATETIME_OPTIONS: Intl.DateTimeFormatOptions = {
  year: "numeric",
  month: "2-digit",
  day: "2-digit",
  hour: "2-digit",
  minute: "2-digit",
  hour12: false,
};

interface MethodologyTabProps {
  methodologyMd: string;
  methodologyPreview: string;
  methodologyUpdatedAt: string;
  loadingMethodology: boolean;
  editingMethodology: boolean;
  methodologyModified: boolean;
  saving: boolean;
  onMethodologyMdChange: (value: string) => void;
  onToggleEditing: () => void;
  onDiscard: () => void;
  t: TranslateFn;
  formatDateTime: (value: string | number | Date, options?: Intl.DateTimeFormatOptions) => string;
}

export function MethodologyTab({
  methodologyMd,
  methodologyPreview,
  methodologyUpdatedAt,
  loadingMethodology,
  editingMethodology,
  methodologyModified,
  saving,
  onMethodologyMdChange,
  onToggleEditing,
  onDiscard,
  t,
  formatDateTime,
}: MethodologyTabProps) {
  if (loadingMethodology && !methodologyMd) {
    return (
      <div className="p-6 text-[13px]" style={{ color: "var(--ink-muted)" }}>
        {t("profile.methodology.loading")}
      </div>
    );
  }

  return (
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
            onClick={onToggleEditing}
            className={`btn-base btn-sm ${editingMethodology ? "btn-primary" : "btn-secondary"}`}
          >
            <Pencil size={12} />
            <span>{editingMethodology ? t("profile.methodology.doneEditing") : t("profile.methodology.edit")}</span>
          </button>
          {methodologyModified && (
            <button
              type="button"
              disabled={saving}
              onClick={onDiscard}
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
            onChange={(e) => onMethodologyMdChange(e.target.value)}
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
  );
}

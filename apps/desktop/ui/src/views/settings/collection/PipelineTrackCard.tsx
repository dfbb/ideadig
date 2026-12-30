import type { ReactNode } from "react";
import { Square } from "lucide-react";
import { localizeBackendMessage, useI18n } from "../../../i18n";

export interface PipelineTrackStage {
  id: string;
  label: string;
}

export interface PipelineTrackCardProps {
  title: string;
  subtitle: string;
  primaryAction: ReactNode;
  secondaryAction: ReactNode;
  isRunning: boolean;
  isFailed: boolean;
  isCancelled: boolean;
  isCompleted: boolean;
  cancelDisabled: boolean;
  onCancel: () => void;
  stageName: string;
  detailText?: string | null;
  statusBadge: string;
  badgeText?: string | null;
  progressPct: number;
  stages: ReadonlyArray<PipelineTrackStage>;
  activeStage?: string | null;
  seenStages: ReadonlySet<string>;
}

export function PipelineTrackCard({
  title,
  subtitle,
  primaryAction,
  secondaryAction,
  isRunning,
  isFailed,
  isCancelled,
  isCompleted,
  cancelDisabled,
  onCancel,
  stageName,
  detailText,
  statusBadge,
  badgeText,
  progressPct,
  stages,
  activeStage,
  seenStages,
}: PipelineTrackCardProps) {
  const { t } = useI18n();
  const dotColor = isFailed
    ? "var(--danger)"
    : isCancelled
      ? "var(--warning)"
      : isRunning
        ? "var(--accent)"
        : isCompleted
          ? "var(--success)"
          : "var(--ink-muted)";

  return (
    <section
      className="space-y-3 rounded-[6px] border p-4"
      style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
    >
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div>
          <h2 className="text-[14px] font-semibold">{title}</h2>
          <p className="text-[12px]" style={{ color: "var(--ink-secondary)" }}>
            {subtitle}
          </p>
        </div>
        <div className="flex items-center gap-2">
          {primaryAction}
          {isRunning && (
            <button
              type="button"
              disabled={cancelDisabled}
              onClick={onCancel}
              title={t("settingsSub.collection.action.cancelRun")}
              aria-label={t("settingsSub.collection.action.cancelRun")}
              className="btn-base btn-secondary btn-sm px-2"
              style={{ borderColor: "var(--danger)", color: "var(--danger)" }}
            >
              <Square size={12} />
            </button>
          )}
          {secondaryAction}
        </div>
      </div>

      <div className="space-y-3">
        <div className="flex items-center justify-between gap-2 text-[12px]">
          <div className="flex min-w-0 items-center gap-2">
            <span
              className="inline-block h-2 w-2 shrink-0 rounded-full"
              style={{ backgroundColor: dotColor }}
            />
            <span className="shrink-0 font-medium">{stageName}</span>
            {badgeText && (
              <span
                className="shrink-0 rounded-[4px] border px-1.5 py-0.2 text-[10.5px]"
                style={{
                  borderColor: "var(--accent)",
                  backgroundColor: "var(--accent-soft)",
                  color: "var(--accent)",
                }}
              >
                {badgeText}
              </span>
            )}
            {detailText && (
              <span className="truncate" style={{ color: "var(--ink-secondary)" }}>
                — {localizeBackendMessage(detailText, t)}
              </span>
            )}
          </div>
          <span
            className="shrink-0 font-mono text-[11.5px] tabular-nums"
            style={{ color: "var(--ink-secondary)" }}
          >
            {statusBadge}
          </span>
        </div>

        <div
          className="h-2 w-full overflow-hidden rounded-full"
          style={{ backgroundColor: "var(--bg-subtle)" }}
        >
          <div
            className="h-full transition-all duration-200"
            style={{
              width: `${progressPct}%`,
              backgroundColor: isFailed
                ? "var(--danger)"
                : isCompleted
                  ? "var(--success)"
                  : "var(--accent)",
            }}
          />
        </div>

        <div className="flex flex-wrap gap-1.5 pt-1">
          {stages.map((st) => {
            const isCurrent = activeStage === st.id;
            const isSeen = seenStages.has(st.id) || isCompleted;
            return (
              <span
                key={st.id}
                className="rounded-[4px] border px-2 py-0.5 text-[11px]"
                style={{
                  borderColor: isCurrent
                    ? "var(--accent)"
                    : isSeen
                      ? "var(--success)"
                      : "var(--border)",
                  backgroundColor: isCurrent
                    ? "var(--accent-soft)"
                    : isSeen
                      ? "var(--success-soft)"
                      : "var(--bg-surface)",
                  color: isCurrent
                    ? "var(--accent)"
                    : isSeen
                      ? "var(--success)"
                      : "var(--ink-muted)",
                  fontWeight: isCurrent ? 600 : 400,
                }}
              >
                {st.label}
              </span>
            );
          })}
        </div>
      </div>
    </section>
  );
}

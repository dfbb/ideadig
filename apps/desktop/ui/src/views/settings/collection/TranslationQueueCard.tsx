import { Play, Square } from "lucide-react";
import { useI18n } from "../../../i18n";
import type { ContentTranslationStatus } from "../../../lib/types";

export interface TranslationQueueCardProps {
  translationStatus: ContentTranslationStatus | null;
  translationActionPending: boolean;
  translationIdleHint: boolean;
  switchingDir: boolean;
  translationTierLabels: Record<string, string>;
  onTriggerTranslation?: () => void;
  onPauseTranslation?: () => void;
}

export function TranslationQueueCard({
  translationStatus,
  translationActionPending,
  translationIdleHint,
  switchingDir,
  translationTierLabels,
  onTriggerTranslation,
  onPauseTranslation,
}: TranslationQueueCardProps) {
  const { t, formatDateTime, formatNumber } = useI18n();
  return (
    <>
          {(() => {
            const phase = translationStatus?.phase ?? "idle";
            const isIdle = phase === "idle";
            const isRunning = phase === "running";
            const isBackoff = phase === "backoff";
            const isPaused = phase === "paused";
            const isDone = phase === "done";
            const showIdleHint = translationIdleHint && (isIdle || isDone);
            const remaining = translationStatus?.remaining ?? {
              active_search: 0,
              rss_pool: 0,
              bookmarks: 0,
              rss_rest: 0,
            };
            const remainingTotal =
              remaining.active_search +
              remaining.rss_pool +
              remaining.bookmarks +
              remaining.rss_rest;
            const total = translationStatus?.total ?? 0;
            const completed = translationStatus?.completed ?? 0;
            const succeeded = translationStatus?.succeeded ?? 0;
            const failed = translationStatus?.failed ?? 0;
            const pct =
              total > 0 ? Math.min(100, Math.round((completed / total) * 100)) : isDone ? 100 : 0;
            const backoffTime = (() => {
              const iso = translationStatus?.backoff_until;
              if (!iso) return null;
              const parsed = new Date(iso);
              if (Number.isNaN(parsed.getTime())) return null;
              return formatDateTime(parsed, {
                hour: "2-digit",
                minute: "2-digit",
                hour12: false,
              });
            })();
            const canPause =
              !translationActionPending && (isRunning || isBackoff || remainingTotal > 0);
            const dotColor = showIdleHint
              ? "var(--success)"
              : isRunning
                ? "var(--accent)"
                : isBackoff
                  ? "var(--warning)"
                  : isDone
                    ? "var(--success)"
                    : "var(--ink-muted)";
            const barColor = showIdleHint
              ? "var(--success)"
              : isBackoff
                ? "var(--warning)"
                : isDone
                  ? "var(--success)"
                  : isPaused
                    ? "var(--ink-muted)"
                    : "var(--accent)";
            const badgeText = showIdleHint
              ? t("settingsSub.collection.logStage.tqIdle")
              : isRunning
                ? t("settingsSub.collection.translation.runningBadge")
                : isBackoff
                  ? backoffTime
                    ? t("settingsSub.collection.translation.backoffWithTime", { time: backoffTime })
                    : t("settingsSub.collection.translation.backoff")
                  : isPaused
                    ? t("settingsSub.collection.logStage.cancelled")
                    : isDone
                      ? t("settingsSub.collection.translation.doneSummary", {
                          succeeded: formatNumber(succeeded),
                          failed: formatNumber(failed),
                        })
                      : t("settingsSub.collection.status.idle");
            const counterText =
              total > 0
                ? `${completed}/${total} (${pct}%)`
                : showIdleHint
                  ? t("settingsSub.collection.logStage.tqIdle")
                  : isDone
                    ? t("settingsSub.collection.jobStatus.succeeded")
                    : isBackoff
                      ? t("settingsSub.collection.translation.backoff")
                      : isPaused
                        ? t("settingsSub.collection.logStage.cancelled")
                        : t("settingsSub.collection.status.idle");
            return (
              <section
                className="space-y-3 rounded-[6px] border p-4"
                style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
              >
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <div>
                    <h2 className="text-[14px] font-semibold">{t("settingsSub.collection.translation.title")}</h2>
                    <p className="text-[12px]" style={{ color: "var(--ink-secondary)" }}>
                      {t("settingsSub.collection.translation.subtitle")}
                    </p>
                  </div>
                  <div className="flex items-center gap-2">
                    <button
                      type="button"
                      disabled={Boolean(
                        isRunning ||
                          translationActionPending ||
                          switchingDir ||
                          !onTriggerTranslation
                      )}
                      onClick={onTriggerTranslation}
                      className="btn-base btn-primary btn-sm"
                    >
                      <Play size={12} className={isRunning ? "animate-pulse" : ""} />
                      <span>
                        {isRunning
                          ? t("settingsSub.collection.translation.running")
                          : t("settingsSub.collection.translation.start")}
                      </span>
                    </button>
                    <button
                      type="button"
                      disabled={Boolean(!canPause || !onPauseTranslation)}
                      onClick={onPauseTranslation}
                      className="btn-base btn-secondary btn-sm"
                      style={
                        canPause
                          ? { borderColor: "var(--danger)", color: "var(--danger)" }
                          : undefined
                      }
                    >
                      <Square size={12} />
                      <span>{t("settingsSub.collection.translation.pause")}</span>
                    </button>
                  </div>
                </div>
                <div className="space-y-3">
                  <div className="flex items-center justify-between gap-2 text-[12px]">
                    <div className="flex min-w-0 items-center gap-2">
                      <span
                        className="inline-block h-2 w-2 shrink-0 rounded-full"
                        style={{ backgroundColor: dotColor }}
                      />
                      <span className="shrink-0 font-medium">{badgeText}</span>
                    </div>
                    <span
                      className="shrink-0 font-mono text-[11.5px] tabular-nums"
                      style={{ color: "var(--ink-secondary)" }}
                    >
                      {counterText}
                    </span>
                  </div>
                  <div
                    className="h-2 w-full overflow-hidden rounded-full"
                    style={{ backgroundColor: "var(--bg-subtle)" }}
                  >
                    <div
                      className="h-full transition-all duration-200"
                      style={{ width: `${pct}%`, backgroundColor: barColor }}
                    />
                  </div>
                  {isRunning &&
                    (translationStatus?.active_tier || translationStatus?.current_title) && (
                      <div
                        className="truncate text-[12px]"
                        style={{ color: "var(--ink-secondary)" }}
                      >
                        {translationStatus.active_tier && (
                          <span className="mr-1.5 font-medium" style={{ color: "var(--ink)" }}>
                            [{translationTierLabels[translationStatus.active_tier] ?? translationStatus.active_tier}]
                          </span>
                        )}
                        <span>{translationStatus.current_title ?? ""}</span>
                      </div>
                    )}
                  <div
                    className="text-[11.5px] tabular-nums"
                    style={{ color: "var(--ink-secondary)" }}
                  >
                    {t("settingsSub.collection.translation.remaining", {
                      activeSearch: formatNumber(remaining.active_search),
                      rssPool: formatNumber(remaining.rss_pool),
                      bookmarks: formatNumber(remaining.bookmarks),
                      rssRest: formatNumber(remaining.rss_rest),
                    })}
                  </div>
                </div>
              </section>
            );
          })()}
    </>
  );
}

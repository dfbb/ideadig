import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import {
  AlertTriangle,
  Ban,
  Check,
  ChevronDown,
  ChevronRight,
  Copy,
  ExternalLink,
  FileSearch,
  FolderOpen,
  Loader2,
  MessageSquarePlus,
  PenTool,
  RotateCcw,
  X,
} from "lucide-react";
import { useI18n, type TranslateFn, type TranslationKey } from "../i18n";
import { getItemFilterLog, openExternalPath } from "../lib/ipc";
import type {
  GetItemFilterLogRequest,
  ItemFilterLogResponse,
  ResolvedFilterRunDto,
  ResolvedFilterStepDto,
} from "../lib/types";
import { buildFilterStageOverview, getFilterStageLabel } from "./feedRerankLogic";
import { Modal } from "./Modal";

export interface FilterLogTarget {
  title: string;
  request: GetItemFilterLogRequest;
}

export interface ContextMenuState {
  x: number;
  y: number;
  target: FilterLogTarget;
  canonicalUrl?: string;
  onAskAi?: () => void;
  onSendToStudio?: () => void;
  onBlockSource?: () => void;
  blockSourceLabel?: string;
}

interface ItemFilterContextMenuProps {
  menu: ContextMenuState | null;
  onClose: () => void;
  onViewLog: (target: FilterLogTarget) => void;
}

const MENU_MARGIN = 8;

export function ItemFilterContextMenu({
  menu,
  onClose,
  onViewLog,
}: ItemFilterContextMenuProps) {
  const { t } = useI18n();
  const menuRef = useRef<HTMLDivElement>(null);
  const [pos, setPos] = useState<{ left: number; top: number }>({
    left: menu?.x ?? 0,
    top: menu?.y ?? 0,
  });

  useLayoutEffect(() => {
    if (!menu || !menuRef.current) return;
    const rect = menuRef.current.getBoundingClientRect();
    const maxLeft = Math.max(MENU_MARGIN, window.innerWidth - rect.width - MENU_MARGIN);
    const maxTop = Math.max(MENU_MARGIN, window.innerHeight - rect.height - MENU_MARGIN);
    setPos({
      left: Math.min(Math.max(MENU_MARGIN, menu.x), maxLeft),
      top: Math.min(Math.max(MENU_MARGIN, menu.y), maxTop),
    });
    const firstItem = menuRef.current.querySelector<HTMLButtonElement>('[role="menuitem"]');
    firstItem?.focus({ preventScroll: true });
  }, [menu]);

  useEffect(() => {
    if (!menu) return;

    const handleMouseDown = (e: MouseEvent) => {
      if (menuRef.current && !menuRef.current.contains(e.target as Node)) {
        onClose();
      }
    };
    const handleKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        onClose();
        return;
      }
      if (e.key === "ArrowDown" || e.key === "ArrowUp") {
        const items = Array.from(
          menuRef.current?.querySelectorAll<HTMLButtonElement>('[role="menuitem"]') ?? []
        );
        if (items.length === 0) return;
        e.preventDefault();
        const currentIdx = items.indexOf(document.activeElement as HTMLButtonElement);
        const delta = e.key === "ArrowDown" ? 1 : -1;
        const nextIdx =
          currentIdx < 0 ? 0 : (currentIdx + delta + items.length) % items.length;
        items[nextIdx]?.focus();
      }
    };
    const handleClose = () => onClose();

    window.addEventListener("mousedown", handleMouseDown, true);
    window.addEventListener("keydown", handleKeyDown, true);
    window.addEventListener("scroll", handleClose, true);
    window.addEventListener("blur", handleClose);
    return () => {
      window.removeEventListener("mousedown", handleMouseDown, true);
      window.removeEventListener("keydown", handleKeyDown, true);
      window.removeEventListener("scroll", handleClose, true);
      window.removeEventListener("blur", handleClose);
    };
  }, [menu, onClose]);

  if (!menu) return null;

  const hasUrl = Boolean(
    menu.canonicalUrl && /^https?:\/\//.test(menu.canonicalUrl)
  );

  return (
    <div
      ref={menuRef}
      role="menu"
      aria-label={t("reader.filterLog.menu.ariaLabel")}
      onContextMenu={(e) => e.preventDefault()}
      className="fixed z-50 min-w-[168px] rounded-[6px] border p-1 shadow-lg"
      style={{
        left: `${pos.left}px`,
        top: `${pos.top}px`,
        backgroundColor: "var(--bg-surface)",
        borderColor: "var(--border-strong)",
      }}
    >
      {hasUrl && (
        <button
          type="button"
          role="menuitem"
          onClick={() => {
            const url = menu.canonicalUrl!;
            onClose();
            void openExternalPath({ target: url }).catch(() => {});
          }}
          className="flex w-full items-center gap-2 rounded-[4px] px-2.5 py-1.5 text-left text-[12px] font-medium transition-colors hover:bg-[var(--bg-hover)] focus:bg-[var(--bg-hover)] focus:outline-none"
          style={{ color: "var(--ink)" }}
        >
          <ExternalLink size={13} style={{ color: "var(--ink-secondary)" }} />
          <span>{t("reader.filterLog.menu.openOriginal")}</span>
        </button>
      )}
      {menu.onAskAi && (
        <button
          type="button"
          role="menuitem"
          onClick={() => {
            const fn = menu.onAskAi!;
            onClose();
            fn();
          }}
          className="flex w-full items-center gap-2 rounded-[4px] px-2.5 py-1.5 text-left text-[12px] font-medium transition-colors hover:bg-[var(--bg-hover)] focus:bg-[var(--bg-hover)] focus:outline-none"
          style={{ color: "var(--ink)" }}
        >
          <MessageSquarePlus size={13} style={{ color: "var(--ink-secondary)" }} />
          <span>{t("reader.filterLog.menu.askAi")}</span>
        </button>
      )}
      {menu.onSendToStudio && (
        <button
          type="button"
          role="menuitem"
          onClick={() => {
            const fn = menu.onSendToStudio!;
            onClose();
            fn();
          }}
          className="flex w-full items-center gap-2 rounded-[4px] px-2.5 py-1.5 text-left text-[12px] font-medium transition-colors hover:bg-[var(--bg-hover)] focus:bg-[var(--bg-hover)] focus:outline-none"
          style={{ color: "var(--ink)" }}
        >
          <PenTool size={13} style={{ color: "var(--ink-secondary)" }} />
          <span>{t("reader.filterLog.menu.sendToStudio")}</span>
        </button>
      )}
      {(hasUrl || menu.onAskAi || menu.onSendToStudio) && (
        <div className="my-1 border-t" style={{ borderColor: "var(--border)" }} />
      )}
      <button
        type="button"
        role="menuitem"
        onClick={() => {
          const target = menu.target;
          onClose();
          onViewLog(target);
        }}
        className="flex w-full items-center gap-2 rounded-[4px] px-2.5 py-1.5 text-left text-[12px] font-medium transition-colors hover:bg-[var(--bg-hover)] focus:bg-[var(--bg-hover)] focus:outline-none"
        style={{ color: "var(--ink)" }}
      >
        <FileSearch size={13} style={{ color: "var(--ink-secondary)" }} />
        <span>{t("reader.detail.bar.viewFilterLog")}</span>
      </button>
      {menu.onBlockSource && (
        <>
          <div className="my-1 border-t" style={{ borderColor: "var(--border)" }} />
          <button
            type="button"
            role="menuitem"
            onClick={() => {
              const fn = menu.onBlockSource!;
              onClose();
              fn();
            }}
            className="flex w-full items-center gap-2 rounded-[4px] px-2.5 py-1.5 text-left text-[12px] font-medium transition-colors hover:bg-[var(--bg-hover)] focus:bg-[var(--bg-hover)] focus:outline-none"
            style={{ color: "var(--danger)" }}
          >
            <Ban size={13} className="shrink-0" />
            <span
              className="truncate"
              title={
                menu.blockSourceLabel
                  ? t("reader.detail.bar.blockSource", { label: menu.blockSourceLabel })
                  : t("reader.filterLog.menu.blockSource")
              }
            >
              {menu.blockSourceLabel
                ? t("reader.detail.bar.blockSource", { label: menu.blockSourceLabel })
                : t("reader.filterLog.menu.blockSource")}
            </span>
          </button>
        </>
      )}
    </div>
  );
}

interface FilterLogModalProps {
  target: FilterLogTarget | null;
  onClose: () => void;
  onNotify?: (message: string) => void;
}

const SCORE_KEY_LABELS: Readonly<Record<string, TranslationKey>> = {
  quality: "shell.score.quality",
  local_interest: "shell.score.local_interest",
  llm_semantic: "shell.score.llm_semantic",
  info_gain: "shell.score.info_gain",
  explore: "shell.score.explore",
  pre_decay: "shell.score.pre_decay",
  time_decay: "shell.score.time_decay",
  topic_penalty: "shell.score.topic_penalty",
  cluster_penalty: "shell.score.cluster_penalty",
  final_score: "shell.score.final_score",
  platform: "reader.filterLog.score.platform",
  cluster_cos: "reader.filterLog.score.cluster_cos",
  cluster_related_count: "reader.filterLog.score.cluster_related_count",
  remaining_today: "reader.filterLog.score.remaining_today",
  prefilter_score: "reader.filterLog.score.prefilter_score",
  profile_id: "reader.filterLog.score.profile_id",
  quality_10: "reader.filterLog.score.quality_10",
  info_gain_10: "reader.filterLog.score.info_gain_10",
  pool_rank: "reader.filterLog.score.pool_rank",
  tool_hits: "reader.filterLog.score.tool_hits",
  blocks: "reader.filterLog.score.blocks",
  score: "reader.filterLog.score.score",
};

function formatScoreLabel(key: string, persistedLabel: string, t: TranslateFn): string {
  const msgKey = SCORE_KEY_LABELS[key];
  if (msgKey) return t(msgKey);
  return persistedLabel || key;
}

function formatTrackLabel(track: string, t: TranslateFn): string {
  switch (track) {
    case "rss":
      return t("reader.filterLog.track.rss");
    case "active-search":
      return t("shell.translationTier.active_search");
    case "bookmarks":
      return t("shell.translationTier.bookmarks");
    default:
      return track;
  }
}

function getFinalOutcomeMeta(
  outcome: string,
  t: TranslateFn
): {
  label: string;
  color: string;
  bg: string;
} {
  switch (outcome) {
    case "recommended":
      return { label: t("reader.filterLog.outcome.recommended"), color: "var(--success)", bg: "var(--success-soft)" };
    case "bookmarked":
      return { label: t("reader.filterLog.outcome.bookmarked"), color: "var(--accent)", bg: "var(--accent-soft)" };
    case "duplicate_skipped":
      return { label: t("reader.filterLog.outcome.duplicate_skipped"), color: "var(--ink-muted)", bg: "var(--bg-subtle)" };
    case "cluster_secondary":
      return { label: t("reader.filterLog.outcome.cluster_secondary"), color: "var(--ink-secondary)", bg: "var(--bg-subtle)" };
    case "skipped_pool_full":
      return { label: t("reader.filterLog.outcome.skipped_pool_full"), color: "var(--warning)", bg: "var(--warning-soft)" };
    case "blocked_source":
      return { label: t("reader.filterLog.outcome.blocked_source"), color: "var(--danger)", bg: "var(--danger-soft)" };
    case "blocked_topic":
      return { label: t("reader.filterLog.outcome.blocked_topic"), color: "var(--danger)", bg: "var(--danger-soft)" };
    case "filtered_prefilter":
      return { label: t("reader.filterLog.outcome.filtered_prefilter"), color: "var(--danger)", bg: "var(--danger-soft)" };
    case "filtered_coarse":
      return { label: t("reader.filterLog.outcome.filtered_coarse"), color: "var(--danger)", bg: "var(--danger-soft)" };
    case "filtered_quota":
      return { label: t("reader.filterLog.outcome.filtered_quota"), color: "var(--danger)", bg: "var(--danger-soft)" };
    case "dropped":
    case "filtered":
      return { label: t("reader.filterLog.outcome.filtered"), color: "var(--danger)", bg: "var(--danger-soft)" };
    case "skipped":
      return { label: t("reader.filterLog.outcome.skipped"), color: "var(--warning)", bg: "var(--warning-soft)" };
    case "aborted":
      return { label: t("reader.filterLog.outcome.aborted"), color: "var(--warning)", bg: "var(--warning-soft)" };
    default:
      return {
        label: outcome || t("reader.filterLog.outcome.unknown"),
        color: "var(--ink-secondary)",
        bg: "var(--bg-subtle)",
      };
  }
}

function getStepOutcomeMeta(
  outcome: string,
  t: TranslateFn
): {
  label: string;
  color: string;
  bg: string;
} {
  switch (outcome) {
    case "passed":
      return { label: t("reader.filterLog.stepOutcome.passed"), color: "var(--success)", bg: "var(--success-soft)" };
    case "filtered":
    case "dropped":
      return { label: t("reader.filterLog.stepOutcome.filtered"), color: "var(--danger)", bg: "var(--danger-soft)" };
    case "failed":
    case "error":
      return { label: t("reader.filterLog.stepOutcome.failed"), color: "var(--danger)", bg: "var(--danger-soft)" };
    case "skipped":
      return { label: t("reader.filterLog.stepOutcome.skipped"), color: "var(--ink-muted)", bg: "var(--bg-subtle)" };
    case "degraded":
      return { label: t("reader.filterLog.stepOutcome.degraded"), color: "var(--warning)", bg: "var(--warning-soft)" };
    case "bookmarked":
      return { label: t("reader.filterLog.stepOutcome.bookmarked"), color: "var(--accent)", bg: "var(--accent-soft)" };
    case "recommended":
      return { label: t("reader.filterLog.stepOutcome.recommended"), color: "var(--success)", bg: "var(--success-soft)" };
    default:
      return {
        label: outcome || t("reader.filterLog.stepOutcome.recorded"),
        color: "var(--ink-secondary)",
        bg: "var(--bg-subtle)",
      };
  }
}

function isPureExistingDedupeSkipped(run: ResolvedFilterRunDto): boolean {
  if (run.steps.length === 0) return false;
  let sawExistingSkip = false;
  for (const step of run.steps) {
    if (step.stage === "cluster_dedupe") continue;
    if (
      (step.stage === "existing_dedupe" || step.stage === "dedupe_cluster") &&
      step.outcome === "skipped"
    ) {
      sawExistingSkip = true;
      continue;
    }
    return false;
  }
  return sawExistingSkip;
}

function pickDefaultRunIndex(runs: ResolvedFilterRunDto[]): number {
  if (runs.length <= 1) return 0;

  let bestNonSkipIdx = -1;
  let bestNonSkipTime = "";
  let bestAnyIdx = 0;
  let bestAnyTime = runs[0].started_at;

  for (let i = 0; i < runs.length; i += 1) {
    const run = runs[i];
    if (run.started_at >= bestAnyTime) {
      bestAnyTime = run.started_at;
      bestAnyIdx = i;
    }
    if (!isPureExistingDedupeSkipped(run) && (bestNonSkipIdx === -1 || run.started_at >= bestNonSkipTime)) {
      bestNonSkipTime = run.started_at;
      bestNonSkipIdx = i;
    }
  }

  return bestNonSkipIdx >= 0 ? bestNonSkipIdx : bestAnyIdx;
}

function formatRunTimestamp(iso: string): string {
  if (!iso) return "";
  const match = /^(\d{4}-\d{2}-\d{2})T(\d{2}:\d{2}:\d{2})/.exec(iso);
  if (match) return `${match[1]} ${match[2]}`;
  return iso;
}

async function writeClipboardText(text: string): Promise<boolean> {
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch {
    return false;
  }
}

function CollapsibleCodeSection({
  title,
  content,
  onCopy,
}: {
  title: string;
  content: string;
  onCopy: (label: string, text: string) => void;
}) {
  const { t } = useI18n();
  const [open, setOpen] = useState(false);

  return (
    <div
      className="rounded-[5px] border"
      style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
    >
      <div className="flex items-center justify-between gap-2 px-2 py-1">
        <button
          type="button"
          aria-expanded={open}
          onClick={() => setOpen((prev) => !prev)}
          className="flex min-w-0 flex-1 items-center gap-1.5 py-0.5 text-left text-[11px] font-medium"
          style={{ color: "var(--ink-secondary)" }}
        >
          {open ? <ChevronDown size={13} /> : <ChevronRight size={13} />}
          <span className="truncate" title={title}>{title}</span>
          <span className="tabular-nums text-[10px]" style={{ color: "var(--ink-muted)" }}>
            {t("reader.filterLog.charCount", { count: content.length })}
          </span>
        </button>
        <button
          type="button"
          onClick={() => onCopy(title, content)}
          className="btn-base btn-secondary btn-sm shrink-0"
          style={{ height: "22px", padding: "0 8px", fontSize: "11px" }}
        >
          <Copy size={11} />
          <span>{t("reader.filterLog.copy")}</span>
        </button>
      </div>
      {open && (
        <pre
          className="selectable max-h-[260px] overflow-auto whitespace-pre-wrap break-words border-t px-2.5 py-2 text-[11px] leading-[1.5]"
          style={{
            borderColor: "var(--border)",
            color: "var(--ink)",
            fontFamily: "var(--font-mono)",
          }}
        >
          {content}
        </pre>
      )}
    </div>
  );
}

function FilterStepCard({
  index,
  step,
  onCopy,
}: {
  index: number;
  step: ResolvedFilterStepDto;
  onCopy: (label: string, text: string) => void;
}) {
  const { t } = useI18n();
  const outcome = getStepOutcomeMeta(step.outcome, t);
  const hasPayload = Boolean(step.prompt_system || step.prompt_user || step.raw_output);

  return (
    <div
      className="rounded-[6px] border p-3"
      style={{
        backgroundColor: "var(--bg-surface)",
        borderColor: "var(--border)",
      }}
    >
      <div className="flex flex-wrap items-center gap-2">
        <span
          className="inline-flex h-[18px] min-w-[18px] items-center justify-center rounded-[4px] px-1 text-[10px] font-semibold tabular-nums"
          style={{ backgroundColor: "var(--bg-subtle)", color: "var(--ink-secondary)" }}
        >
          {index + 1}
        </span>
        <span className="text-[12.5px] font-semibold" style={{ color: "var(--ink)" }}>
          {getFilterStageLabel(step.stage, step.stage_label, t)}
        </span>
        <span
          className="rounded-[4px] px-1.5 py-0.5 text-[10.5px] font-medium"
          style={{ color: outcome.color, backgroundColor: outcome.bg }}
        >
          {outcome.label}
        </span>
        {step.batch_ref && (
          <span
            className="selectable rounded-[4px] border px-1.5 py-0.5 text-[10px] tabular-nums"
            style={{
              borderColor: "var(--border)",
              color: "var(--ink-muted)",
              fontFamily: "var(--font-mono)",
            }}
            title={step.batch_ref}
          >
            {t("reader.filterLog.batchRef", { ref: step.batch_ref })}
          </span>
        )}
        {step.retried && (
          <span
            className="inline-flex items-center gap-1 rounded-[4px] px-1.5 py-0.5 text-[10px] font-medium"
            style={{ color: "var(--warning)", backgroundColor: "var(--warning-soft)" }}
          >
            <RotateCcw size={10} />
            {t("reader.filterLog.retried")}
          </span>
        )}
        {step.batch_error && (
          <span
            className="inline-flex items-center gap-1 rounded-[4px] px-1.5 py-0.5 text-[10px] font-medium"
            style={{ color: "var(--danger)", backgroundColor: "var(--danger-soft)" }}
            title={step.batch_error}
          >
            <AlertTriangle size={10} />
            {t("reader.filterLog.batchError")}
          </span>
        )}
        <span className="ml-auto flex items-center gap-2 text-[11px] tabular-nums" style={{ color: "var(--ink-muted)" }}>
          {step.duration_ms !== null && <span>{step.duration_ms} ms</span>}
          {step.recorded_at && <span>{formatRunTimestamp(step.recorded_at).split(" ")[1] || step.recorded_at}</span>}
        </span>
      </div>

      <div
        className="mt-1.5 flex flex-wrap items-center gap-x-3 gap-y-1 text-[11px]"
        style={{ color: "var(--ink-secondary)" }}
      >
        <span>
          <span style={{ color: "var(--ink-muted)" }}>{t("reader.filterLog.algorithmLabel")}</span>
          <span className="selectable">{step.algorithm || "—"}</span>
        </span>
        {step.model && (
          <span>
            <span style={{ color: "var(--ink-muted)" }}>{t("reader.filterLog.modelLabel")}</span>
            <code className="selectable font-mono text-[10.5px]">{step.model}</code>
          </span>
        )}
      </div>

      {step.scores.length > 0 && (
        <div className="mt-2 flex flex-wrap gap-1.5">
          {step.scores.map((entry) => (
            <span
              key={`${entry.key}:${entry.label}`}
              className="selectable inline-flex items-center gap-1 rounded-[4px] border px-1.5 py-0.5 text-[11px] tabular-nums"
              style={{
                backgroundColor: "var(--bg-canvas)",
                borderColor: "var(--border)",
                color: "var(--ink)",
              }}
            >
              <span style={{ color: "var(--ink-muted)" }}>
                {formatScoreLabel(entry.key, entry.label, t)}:
              </span>
              <span className="font-mono text-[10.5px]">{entry.value}</span>
            </span>
          ))}
        </div>
      )}

      {step.reason && (
        <p className="selectable mt-2 text-[12px] leading-[1.5]" style={{ color: "var(--ink-secondary)" }}>
          {step.reason}
        </p>
      )}

      {step.batch_error && (
        <p
          className="selectable mt-1.5 rounded-[4px] px-2 py-1 text-[11px]"
          style={{
            color: "var(--danger)",
            backgroundColor: "var(--danger-soft)",
            fontFamily: "var(--font-mono)",
          }}
        >
          {step.batch_error}
        </p>
      )}

      {hasPayload && (
        <div className="mt-2.5 flex flex-col gap-1.5">
          {step.prompt_system && (
            <CollapsibleCodeSection
              title={t("reader.filterLog.promptSystem")}
              content={step.prompt_system}
              onCopy={onCopy}
            />
          )}
          {step.prompt_user && (
            <CollapsibleCodeSection
              title={t("reader.filterLog.promptUser")}
              content={step.prompt_user}
              onCopy={onCopy}
            />
          )}
          {step.raw_output && (
            <CollapsibleCodeSection
              title={t("reader.filterLog.rawOutput")}
              content={step.raw_output}
              onCopy={onCopy}
            />
          )}
        </div>
      )}
    </div>
  );
}

export function FilterLogModal({ target, onClose, onNotify }: FilterLogModalProps) {
  const { t } = useI18n();
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [data, setData] = useState<ItemFilterLogResponse | null>(null);
  const [selectedRunIdx, setSelectedRunIdx] = useState(0);
  const [copiedJson, setCopiedJson] = useState(false);

  const requestKey = useMemo(() => {
    if (!target) return "";
    return JSON.stringify(target.request);
  }, [target]);

  useEffect(() => {
    if (!target) {
      setData(null);
      setError(null);
      setLoading(false);
      return;
    }

    let cancelled = false;
    setLoading(true);
    setError(null);
    setData(null);
    setSelectedRunIdx(0);

    getItemFilterLog(target.request)
      .then((res) => {
        if (cancelled) return;
        setData(res);
        setSelectedRunIdx(pickDefaultRunIndex(res.runs));
      })
      .catch((err) => {
        if (cancelled) return;
        setError(String(err));
      })
      .finally(() => {
        if (!cancelled) setLoading(false);
      });

    return () => {
      cancelled = true;
    };
  }, [requestKey]);

  if (!target) return null;

  const runs = data?.runs ?? [];
  const activeRun = runs[selectedRunIdx] ?? runs[0] ?? null;
  const logFilePath = activeRun?.log_file_path || data?.log_file_path || null;
  const headerTitle = data?.item_title || target.title || t("reader.filterLog.defaultTitle");
  const finalMeta = activeRun ? getFinalOutcomeMeta(activeRun.final_outcome, t) : null;

  const handleRevealInFolder = async () => {
    if (!logFilePath) return;
    try {
      await openExternalPath({ target: logFilePath, reveal_in_folder: true });
    } catch (err) {
      onNotify?.(t("reader.filterLog.revealFailed", { error: String(err) }));
    }
  };

  const handleCopyJson = async () => {
    const payload = activeRun ?? data;
    if (!payload) return;
    const ok = await writeClipboardText(JSON.stringify(payload, null, 2));
    if (ok) {
      setCopiedJson(true);
      onNotify?.(t("reader.filterLog.copyJsonSuccess"));
      window.setTimeout(() => setCopiedJson(false), 1600);
    } else {
      onNotify?.(t("reader.filterLog.copyJsonFailed"));
    }
  };

  const handleCopySection = async (label: string, text: string) => {
    const ok = await writeClipboardText(text);
    onNotify?.(
      ok
        ? t("reader.filterLog.copySectionSuccess", { label })
        : t("reader.filterLog.copySectionFailed", { label })
    );
  };

  return (
    <Modal labelledBy="filter-log-modal-title" onDismiss={onClose} dismissOnBackdrop>
      <div
        className="flex w-full max-w-[880px] flex-col rounded-[8px] border shadow-lg"
        style={{
          maxHeight: "84vh",
          overflow: "hidden",
          backgroundColor: "var(--bg-canvas)",
          borderColor: "var(--border-strong)",
        }}
      >
        {/* Header */}
        <div
          className="flex shrink-0 items-start justify-between gap-3 border-b px-4 py-3"
          style={{
            backgroundColor: "var(--bg-surface)",
            borderColor: "var(--border)",
          }}
        >
          <div className="min-w-0 flex-1">
            <div className="flex flex-wrap items-center gap-2">
              <h2
                id="filter-log-modal-title"
                className="selectable truncate text-[14px] font-semibold"
                style={{ color: "var(--ink)" }}
                title={headerTitle}
              >
                {headerTitle}
              </h2>
              {activeRun && (
                <span
                  className="shrink-0 rounded-[4px] px-1.5 py-0.5 text-[10.5px] font-medium tabular-nums"
                  style={{
                    backgroundColor: "var(--bg-subtle)",
                    color: "var(--ink-secondary)",
                  }}
                >
                  {formatTrackLabel(activeRun.track, t)} · {activeRun.feed_date}
                </span>
              )}
            </div>
            {(data?.canonical_url || target.request.canonical_url) && (
              <p
                className="selectable mt-0.5 truncate text-[11px]"
                title={data?.canonical_url || target.request.canonical_url || undefined}
                style={{ color: "var(--ink-muted)", fontFamily: "var(--font-mono)" }}
              >
                {data?.canonical_url || target.request.canonical_url}
              </p>
            )}
          </div>

          <div className="flex shrink-0 items-center gap-1.5">
            <button
              type="button"
              disabled={!logFilePath}
              onClick={handleRevealInFolder}
              className="btn-base btn-secondary btn-sm"
            >
              <FolderOpen size={12} />
              <span>{t("reader.filterLog.revealInFolder")}</span>
            </button>
            <button
              type="button"
              disabled={!activeRun && !data}
              onClick={handleCopyJson}
              className="btn-base btn-secondary btn-sm"
            >
              {copiedJson ? <Check size={12} /> : <Copy size={12} />}
              <span>{copiedJson ? t("reader.detail.action.copied") : t("reader.filterLog.copyJson")}</span>
            </button>
            <button
              type="button"
              aria-label={t("common.close")}
              onClick={onClose}
              className="inline-flex h-[26px] w-[26px] items-center justify-center rounded-[4px] transition-colors hover:bg-[var(--bg-hover)]"
              style={{ color: "var(--ink-secondary)" }}
            >
              <X size={15} />
            </button>
          </div>
        </div>

        {/* Body */}
        <div className="min-h-0 flex-1 overflow-y-auto px-4 py-3">
          {loading && (
            <div
              className="flex items-center justify-center gap-2 py-14 text-[12.5px]"
              style={{ color: "var(--ink-muted)" }}
            >
              <Loader2 size={15} className="animate-spin" />
              <span>{t("reader.filterLog.loading")}</span>
            </div>
          )}

          {!loading && error && (
            <div
              className="rounded-[6px] border p-4 text-[12.5px]"
              style={{
                backgroundColor: "var(--danger-soft)",
                borderColor: "var(--danger)",
                color: "var(--danger)",
              }}
            >
              {t("reader.filterLog.loadFailed", { error })}
            </div>
          )}

          {!loading && !error && (!data || !data.found || runs.length === 0) && (
            <div
              className="flex flex-col items-center justify-center gap-2 rounded-[6px] border px-6 py-14 text-center"
              style={{
                backgroundColor: "var(--bg-surface)",
                borderColor: "var(--border)",
                color: "var(--ink-muted)",
              }}
            >
              <FileSearch size={22} />
              <p className="text-[12.5px] leading-[1.6]">
                {t("reader.filterLog.empty")}
              </p>
            </div>
          )}

          {!loading && !error && data?.found && activeRun && finalMeta && (
            <div className="flex flex-col gap-3">
              {/* Run switcher */}
              {runs.length > 1 && (
                <div className="flex flex-wrap items-center gap-1.5">
                  <span className="mr-1 text-[11px]" style={{ color: "var(--ink-muted)" }}>
                    {t("reader.filterLog.runCount", { count: runs.length })}
                  </span>
                  {runs.map((run, idx) => {
                    const active = idx === selectedRunIdx;
                    const meta = getFinalOutcomeMeta(run.final_outcome, t);
                    const pureSkip = isPureExistingDedupeSkipped(run);
                    return (
                      <button
                        key={`${run.run_id}-${run.track}-${idx}`}
                        type="button"
                        onClick={() => setSelectedRunIdx(idx)}
                        className="inline-flex items-center gap-1.5 rounded-[5px] border px-2 py-1 text-[11px] tabular-nums transition-colors"
                        style={{
                          backgroundColor: active ? "var(--accent-soft)" : "var(--bg-surface)",
                          borderColor: active ? "var(--accent)" : "var(--border)",
                          color: active ? "var(--ink)" : "var(--ink-secondary)",
                        }}
                      >
                        <span className="font-medium">{formatTrackLabel(run.track, t)}</span>
                        <span>{formatRunTimestamp(run.started_at)}</span>
                        <span
                          className="rounded-[3px] px-1 py-px text-[10px]"
                          style={{ color: meta.color, backgroundColor: meta.bg }}
                        >
                          {pureSkip ? t("reader.filterLog.outcome.duplicate_skipped") : meta.label}
                        </span>
                      </button>
                    );
                  })}
                </div>
              )}

              {/* Summary strip */}
              <div
                className="rounded-[6px] border px-3.5 py-2.5"
                style={{
                  backgroundColor: "var(--bg-surface)",
                  borderColor: "var(--border)",
                }}
              >
                <div className="flex flex-wrap items-center gap-x-4 gap-y-1.5 text-[12px]">
                  <span
                    className="rounded-[4px] px-2 py-0.5 text-[11px] font-semibold"
                    style={{ color: finalMeta.color, backgroundColor: finalMeta.bg }}
                  >
                    {finalMeta.label}
                  </span>
                  <span style={{ color: "var(--ink-secondary)" }}>
                    <span style={{ color: "var(--ink-muted)" }}>{t("reader.filterLog.profileLabel")}</span>
                    <code className="selectable font-mono text-[11px]">
                      {activeRun.final_profile_id || "—"}
                    </code>
                  </span>
                  <span className="tabular-nums" style={{ color: "var(--ink-secondary)" }}>
                    <span style={{ color: "var(--ink-muted)" }}>{t("reader.filterLog.finalScoreLabel")}</span>
                    <span className="font-mono text-[11.5px]">
                      {activeRun.final_rank_score !== null
                        ? activeRun.final_rank_score.toFixed(3)
                        : "—"}
                    </span>
                  </span>
                  <span className="tabular-nums" style={{ color: "var(--ink-secondary)" }}>
                    <span style={{ color: "var(--ink-muted)" }}>{t("reader.filterLog.stepCountLabel")}</span>
                    {activeRun.steps.length}
                  </span>
                  <span className="ml-auto text-[11px] tabular-nums" style={{ color: "var(--ink-muted)" }}>
                    {formatRunTimestamp(activeRun.started_at)}
                  </span>
                </div>
                {activeRun.final_reason && (
                  <p className="selectable mt-1.5 text-[12px] leading-[1.5]" style={{ color: "var(--ink-secondary)" }}>
                    {activeRun.final_reason}
                  </p>
                )}
                <div
                  className="mt-2.5 flex flex-wrap items-center gap-1.5 border-t pt-2"
                  style={{ borderColor: "var(--border)" }}
                >
                  <span className="mr-1 text-[10.5px]" style={{ color: "var(--ink-muted)" }}>
                    {activeRun.track === "bookmarks"
                      ? t("reader.filterLog.trackOverview.bookmarks")
                      : t("reader.filterLog.trackOverview.pipeline")}
                  </span>
                  {buildFilterStageOverview(activeRun.track, activeRun.steps, t).map((stage, idx) => {
                    const meta = stage.outcome ? getStepOutcomeMeta(stage.outcome, t) : null;
                    return (
                      <span
                        key={stage.stage}
                        className="inline-flex items-center gap-1 rounded-[4px] border px-1.5 py-0.5 text-[10.5px] tabular-nums"
                        style={{
                          borderColor: meta ? "transparent" : "var(--border)",
                          backgroundColor: meta ? meta.bg : "var(--bg-canvas)",
                          color: meta ? meta.color : "var(--ink-muted)",
                        }}
                      >
                        <span>{idx + 1}. {stage.label}</span>
                        {meta && <span className="font-medium">({meta.label})</span>}
                      </span>
                    );
                  })}
                </div>
              </div>

              {/* Step timeline */}
              <div className="flex flex-col gap-2">
                {activeRun.steps.map((step, idx) => (
                  <FilterStepCard
                    key={`${step.stage}-${idx}-${step.recorded_at}`}
                    index={idx}
                    step={step}
                    onCopy={handleCopySection}
                  />
                ))}
              </div>
            </div>
          )}
        </div>
      </div>
    </Modal>
  );
}

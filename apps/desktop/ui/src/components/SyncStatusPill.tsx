import { AlertTriangle, Clock, RefreshCw, ShieldCheck } from "lucide-react";
import type { AppStatus, SyncProgressEvent, ViewId } from "../lib/types";

interface SyncStatusPillProps {
  activeView: ViewId;
  status: AppStatus | null;
  liveProgress: SyncProgressEvent | null;
  syncing: boolean;
  onTriggerSync: () => void;
}

const VIEW_TITLES: Record<ViewId, string> = {
  feed: "今日阅读流",
  wiki: "个人知识库",
  chat: "知识对话",
  studio: "创作台",
  profile: "认知与兴趣",
  settings: "采集与设置",
};

export function SyncStatusPill({
  activeView,
  status,
  liveProgress,
  syncing,
  onTriggerSync,
}: SyncStatusPillProps) {
  const jevDegraded = liveProgress?.jev_degraded ?? status?.jev_degraded ?? false;
  const pct =
    liveProgress && liveProgress.total > 0
      ? Math.round((liveProgress.completed / liveProgress.total) * 100)
      : status?.sync_progress_pct ?? null;

  return (
    <header
      data-tauri-drag-region
      className="chrome flex shrink-0 items-center justify-between border-b px-4"
      style={{
        height: "var(--titlebar-h)",
        backgroundColor: "var(--bg-surface)",
        borderColor: "var(--border)",
      }}
    >
      <div data-tauri-drag-region className="flex items-center gap-3 min-w-0">
        <h1
          data-tauri-drag-region
          className="truncate font-semibold tracking-tight"
          style={{ fontSize: "14px", color: "var(--ink)" }}
        >
          {VIEW_TITLES[activeView]}
        </h1>
        {syncing && liveProgress && (
          <div className="flex items-center gap-2 text-[12px]" style={{ color: "var(--ink-secondary)" }}>
            <span className="truncate max-w-[240px]">{liveProgress.stage}</span>
            {pct !== null && (
              <span className="tabular-nums font-medium" style={{ color: "var(--accent)" }}>
                {pct}%
              </span>
            )}
          </div>
        )}
      </div>

      {/* Interactive controls sit outside drag hit-test by handling clicks directly */}
      <div className="flex items-center gap-2 text-[12px]">
        <div
          className="flex items-center gap-1.5 rounded-[5px] border px-2 py-0.5 tabular-nums"
          style={{
            borderColor: jevDegraded ? "var(--warning)" : "var(--border)",
            backgroundColor: jevDegraded ? "var(--warning-soft)" : "var(--bg-canvas)",
            color: jevDegraded ? "var(--warning)" : "var(--ink-secondary)",
          }}
          title={
            jevDegraded
              ? "JEV 端点不可用或限流，已自动降级至主 LLM 批量初筛"
              : `JEV 模型：${status?.jev_model ?? "cloudflare/clef-flash"}`
          }
        >
          {jevDegraded ? <AlertTriangle size={12} /> : <ShieldCheck size={12} />}
          <span>{jevDegraded ? "JEV 已降级" : status?.jev_model ?? "cloudflare/clef-flash"}</span>
        </div>

        <div
          className="hidden sm:flex items-center gap-1 text-[12px] tabular-nums"
          style={{ color: "var(--ink-muted)" }}
        >
          <Clock size={12} />
          <span>下次 {status?.next_scheduled_sync ?? "07:00"}</span>
        </div>

        <button
          type="button"
          onClick={onTriggerSync}
          disabled={syncing}
          className="btn-base btn-secondary btn-sm"
        >
          <RefreshCw size={12} className={syncing ? "animate-spin" : ""} />
          <span>{syncing ? "同步中" : "立即同步"}</span>
        </button>
      </div>
    </header>
  );
}

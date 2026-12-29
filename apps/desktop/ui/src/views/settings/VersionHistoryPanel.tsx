import { useEffect, useState } from "react";
import { GitCompare, History, RefreshCw, RotateCcw } from "lucide-react";
import { useI18n } from "../../i18n";
import type { VersionDiffDto } from "../../lib/types";
import {
  applyRollbackResult,
  capVersions,
  pickDefaultDiffPair,
  summarizeVersionDiff,
} from "./settingsState";

export interface VersionRecordItem {
  version: number;
  content: string;
  effective_n_baseline: number;
  trigger_reason: string;
  is_active: boolean;
  created_at: string;
}

interface VersionHistoryPanelProps {
  title: string;
  subtitle?: string;
  emptyText: string;
  versions: VersionRecordItem[];
  loading: boolean;
  busy?: boolean;
  onRefresh: () => Promise<void>;
  onDiff: (fromVersion: number, toVersion: number) => Promise<VersionDiffDto>;
  onRollback: (version: number) => Promise<VersionRecordItem>;
  onVersionsChange: (next: VersionRecordItem[]) => void;
  onNotify: (msg: string) => void;
  headerAction?: React.ReactNode;
}

export function VersionHistoryPanel({
  title,
  subtitle,
  emptyText,
  versions,
  loading,
  busy = false,
  onRefresh,
  onDiff,
  onRollback,
  onVersionsChange,
  onNotify,
  headerAction,
}: VersionHistoryPanelProps) {
  const { t } = useI18n();
  const capped = capVersions(versions, 30);
  const [selectedVersion, setSelectedVersion] = useState<number | null>(
    () => capped.find((v) => v.is_active)?.version ?? capped[0]?.version ?? null
  );
  const [diffFrom, setDiffFrom] = useState<number | null>(null);
  const [diffTo, setDiffTo] = useState<number | null>(null);
  const [diff, setDiff] = useState<VersionDiffDto | null>(null);
  const [loadingDiff, setLoadingDiff] = useState(false);
  const [rollingBack, setRollingBack] = useState<number | null>(null);
  const [confirmRollbackVer, setConfirmRollbackVer] = useState<number | null>(null);

  useEffect(() => {
    const active = capped.find((v) => v.is_active)?.version ?? capped[0]?.version ?? null;
    if (selectedVersion === null || !capped.some((v) => v.version === selectedVersion)) {
      setSelectedVersion(active);
      setDiff(null);
      if (active !== null) {
        const pair = pickDefaultDiffPair(capped, active);
        setDiffFrom(pair?.fromVersion ?? null);
        setDiffTo(pair?.toVersion ?? null);
      } else {
        setDiffFrom(null);
        setDiffTo(null);
      }
    }
  }, [capped.length, capped[0]?.version, capped.find((v) => v.is_active)?.version]);

  const selected = capped.find((v) => v.version === selectedVersion) ?? capped[0] ?? null;

  const loadDiff = async (fromVersion: number, toVersion: number) => {
    if (fromVersion === toVersion) {
      setDiff(null);
      return;
    }
    setLoadingDiff(true);
    try {
      const res = await onDiff(fromVersion, toVersion);
      setDiff(res);
    } catch (err) {
      onNotify(t("settingsCore.version.diffFailed", { error: String(err) }));
    } finally {
      setLoadingDiff(false);
    }
  };

  const handleSelectVersion = (ver: number) => {
    setSelectedVersion(ver);
    const pair = pickDefaultDiffPair(capped, ver);
    if (pair) {
      setDiffFrom(pair.fromVersion);
      setDiffTo(pair.toVersion);
      void loadDiff(pair.fromVersion, pair.toVersion);
    } else {
      setDiffFrom(null);
      setDiffTo(null);
      setDiff(null);
    }
  };

  const handleRollback = async (ver: number) => {
    if (rollingBack !== null || busy) return;
    setRollingBack(ver);
    try {
      const updated = await onRollback(ver);
      const next = applyRollbackResult(capped, updated, 30);
      onVersionsChange(next);
      setSelectedVersion(updated.version);
      onNotify(
        t("settingsCore.version.rolledBack", { target: ver, active: updated.version })
      );
    } catch (err) {
      onNotify(t("settingsCore.version.rollbackFailed", { error: String(err) }));
    } finally {
      setRollingBack(null);
    }
  };

  const diffStats = summarizeVersionDiff(diff);

  return (
    <section
      className="space-y-3 rounded-[6px] border p-3.5"
      style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
    >
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="min-w-0">
          <div className="flex items-center gap-1.5 text-[13px] font-semibold">
            <History size={14} style={{ color: "var(--accent)" }} />
            <span>{title}</span>
            <span className="tabular-nums text-[11.5px] font-normal" style={{ color: "var(--ink-muted)" }}>
              {t("settingsCore.version.recentCount", { count: capped.length })}
            </span>
          </div>
          {subtitle && (
            <p className="mt-0.5 text-[11.5px]" style={{ color: "var(--ink-secondary)" }}>
              {subtitle}
            </p>
          )}
        </div>

        <div className="flex shrink-0 items-center gap-1.5">
          {headerAction}
          <button
            type="button"
            disabled={loading || busy}
            onClick={() => void onRefresh()}
            className="btn-base btn-secondary btn-sm"
          >
            <RefreshCw size={12} className={loading ? "animate-spin" : ""} />
            <span>{loading ? t("common.loading") : t("settingsCore.version.refresh")}</span>
          </button>
        </div>
      </div>

      {loading && capped.length === 0 ? (
        <div className="py-4 text-[12px]" style={{ color: "var(--ink-muted)" }}>
          {t("settingsCore.version.reading")}
        </div>
      ) : capped.length === 0 ? (
        <div
          className="rounded-[5px] border px-3 py-3 text-[12px]"
          style={{
            borderColor: "var(--border)",
            backgroundColor: "var(--bg-surface)",
            color: "var(--ink-muted)",
          }}
        >
          {emptyText}
        </div>
      ) : (
        <div className="grid grid-cols-1 gap-3 lg:grid-cols-[260px_1fr]">
          {/* Version list */}
          <div
            className="max-h-[340px] overflow-auto rounded-[5px] border"
            style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-surface)" }}
          >
            {capped.map((v) => {
              const isSelected = selected?.version === v.version;
              return (
                <button
                  key={v.version}
                  type="button"
                  onClick={() => {
                    setConfirmRollbackVer(null);
                    handleSelectVersion(v.version);
                  }}
                  className="list-row block w-full border-b px-2.5 py-2 text-left text-[12px] last:border-b-0"
                  style={{
                    borderColor: "var(--border)",
                    boxShadow: isSelected ? "inset 3px 0 var(--accent)" : undefined,
                  }}
                >
                  <div className="flex items-center justify-between gap-2">
                    <div className="flex items-center gap-1.5">
                      <span className="font-mono font-semibold tabular-nums">v{v.version}</span>
                      {v.is_active && (
                        <span
                          className="rounded-[3px] px-1.5 py-[1px] text-[10px] font-medium"
                          style={{
                            backgroundColor: "var(--success-soft)",
                            color: "var(--success)",
                          }}
                        >
                          {t("settingsCore.version.active")}
                        </span>
                      )}
                    </div>
                  </div>
                  <div
                    className="mt-0.5 flex flex-wrap items-center gap-x-2 text-[11px] tabular-nums"
                    style={{ color: "var(--ink-muted)" }}
                  >
                    <span>{v.created_at.slice(0, 16).replace("T", " ")}</span>
                    <span>
                      {t("settingsCore.version.baselineItems", { count: v.effective_n_baseline })}
                    </span>
                  </div>
                  {v.trigger_reason && (
                    <div className="mt-0.5 truncate text-[11px]" style={{ color: "var(--ink-secondary)" }}>
                      {v.trigger_reason}
                    </div>
                  )}
                </button>
              );
            })}
          </div>

          {/* Detail & line diff */}
          <div className="min-w-0 space-y-2.5">
            {selected && (
              <div
                className="space-y-2 rounded-[5px] border p-3"
                style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-surface)" }}
              >
                <div className="flex flex-wrap items-center justify-between gap-2 text-[12px]">
                  <div className="flex items-center gap-2">
                    <span className="font-mono font-semibold tabular-nums">v{selected.version}</span>
                    <span style={{ color: "var(--ink-muted)" }}>
                      {t("settingsCore.version.triggerBaseline", {
                        count: selected.effective_n_baseline,
                        time: selected.created_at.slice(0, 19).replace("T", " "),
                      })}
                    </span>
                  </div>
                  {!selected.is_active && (
                    confirmRollbackVer === selected.version ? (
                      <div className="flex items-center gap-1.5">
                        <span className="text-[11.5px]" style={{ color: "var(--warning)" }}>
                          {t("settingsCore.version.confirmRollbackPrompt", {
                            version: selected.version,
                          })}
                        </span>
                        <button
                          type="button"
                          disabled={rollingBack !== null || busy}
                          onClick={() => setConfirmRollbackVer(null)}
                          className="btn-base btn-ghost btn-sm"
                        >
                          {t("common.cancel")}
                        </button>
                        <button
                          type="button"
                          disabled={rollingBack !== null || busy}
                          onClick={() => {
                            setConfirmRollbackVer(null);
                            void handleRollback(selected.version);
                          }}
                          className="btn-base btn-primary btn-sm"
                        >
                          {rollingBack === selected.version
                            ? t("settingsCore.version.rollingBack")
                            : t("settingsCore.version.confirmRollback")}
                        </button>
                      </div>
                    ) : (
                      <button
                        type="button"
                        disabled={rollingBack !== null || busy}
                        onClick={() => setConfirmRollbackVer(selected.version)}
                        className="btn-base btn-secondary btn-sm"
                      >
                        <RotateCcw size={11} />
                        <span>{t("settingsCore.version.rollbackToThis")}</span>
                      </button>
                    )
                  )}
                </div>
                <pre
                  className="selectable m-0 max-h-[200px] overflow-auto whitespace-pre-wrap rounded-[4px] border p-2.5 font-mono text-[11.5px] leading-relaxed"
                  style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
                >
                  {selected.content || t("settingsCore.version.emptyContent")}
                </pre>
              </div>
            )}

            {capped.length >= 2 && (
              <div
                className="space-y-2 rounded-[5px] border p-3"
                style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-surface)" }}
              >
                <div className="flex flex-wrap items-center justify-between gap-2 text-[12px]">
                  <div className="flex flex-wrap items-center gap-1.5">
                    <GitCompare size={13} style={{ color: "var(--accent)" }} />
                    <span className="font-medium">{t("settingsCore.version.lineDiff")}</span>
                    <select
                      aria-label={t("settingsCore.version.diffFromAria")}
                      value={diffFrom ?? ""}
                      onChange={(e) => setDiffFrom(Number(e.target.value) || null)}
                      className="input-desktop h-[22px] w-[76px] py-0 font-mono text-[11.5px]"
                    >
                      {capped.map((v) => (
                        <option key={v.version} value={v.version}>
                          v{v.version}
                        </option>
                      ))}
                    </select>
                    <span style={{ color: "var(--ink-muted)" }}>→</span>
                    <select
                      aria-label={t("settingsCore.version.diffToAria")}
                      value={diffTo ?? ""}
                      onChange={(e) => setDiffTo(Number(e.target.value) || null)}
                      className="input-desktop h-[22px] w-[76px] py-0 font-mono text-[11.5px]"
                    >
                      {capped.map((v) => (
                        <option key={v.version} value={v.version}>
                          v{v.version}
                        </option>
                      ))}
                    </select>
                    <button
                      type="button"
                      disabled={loadingDiff || diffFrom === null || diffTo === null || diffFrom === diffTo}
                      onClick={() => {
                        if (diffFrom !== null && diffTo !== null) void loadDiff(diffFrom, diffTo);
                      }}
                      className="btn-base btn-secondary btn-sm"
                    >
                      {loadingDiff
                        ? t("settingsCore.version.comparing")
                        : t("settingsCore.version.compare")}
                    </button>
                  </div>

                  {diff && (
                    <span className="tabular-nums font-mono text-[11px]" style={{ color: "var(--ink-muted)" }}>
                      <span style={{ color: "var(--success)" }}>+{diffStats.addedCount}</span>{" "}
                      <span style={{ color: "var(--danger)" }}>-{diffStats.removedCount}</span>
                    </span>
                  )}
                </div>

                {diff && (
                  <div
                    className="selectable max-h-[220px] overflow-auto rounded-[4px] border font-mono text-[11.5px] leading-relaxed"
                    style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
                  >
                    {diff.lines.map((line, idx) => (
                      <div
                        key={idx}
                        className="whitespace-pre-wrap px-2 py-0.5"
                        style={{
                          backgroundColor:
                            line.kind === "added"
                              ? "var(--success-soft)"
                              : line.kind === "removed"
                                ? "var(--danger-soft)"
                                : "transparent",
                          color:
                            line.kind === "added"
                              ? "var(--success)"
                              : line.kind === "removed"
                                ? "var(--danger)"
                                : "var(--ink-secondary)",
                        }}
                      >
                        {line.kind === "added" ? "+ " : line.kind === "removed" ? "- " : "  "}
                        {line.text}
                      </div>
                    ))}
                  </div>
                )}
              </div>
            )}
          </div>
        </div>
      )}
    </section>
  );
}

import { type ChangeEvent, useEffect, useMemo, useRef, useState, useSyncExternalStore } from "react";
import {
  AlertTriangle,
  Ban,
  CheckCircle2,
  ChevronLeft,
  ChevronRight,
  CircleSlash,
  RotateCcw,
  Search,
  Trash2,
  Upload,
  X,
} from "lucide-react";
import { Modal } from "../../../components/Modal";
import { localizeBackendMessage, type TranslationKey, useI18n } from "../../../i18n";
import { resolveContentProfileDisplayName } from "../../../lib/contentProfiles";
import {
  deleteRssSource,
  getRssOverview,
  importOpml,
  listRssSources,
  setRssSourceOverride,
  setRssSourceRoute,
  setRssTagRule,
} from "../../../lib/ipc";
import type {
  ContentProfileDto,
  ImportOpmlResult,
  RssOverrideDto,
  RssSourceDto,
  RssSourceFilterDto,
  RssSourceStatusDto,
  RssTagEffectDto,
} from "../../../lib/types";
import {
  createRssSourcesController,
  deleteActionOf,
  dimensionLabelKey,
  groupTags,
  overrideSelectionOf,
  RSS_PAGE_SIZE,
  type RssSourcesController,
  tagLabelKey,
} from "../rssSourcesController";

export interface RssSourcesPanelProps {
  contentProfilesList: ContentProfileDto[];
  refreshToken?: number;
  onNotify: (msg: string) => void;
}

const TAG_EFFECT_OPTIONS: readonly RssTagEffectDto[] = ["neutral", "enabled", "blocked"];
const OVERRIDE_OPTIONS: readonly RssOverrideDto[] = ["follow", "allow", "block"];

function hostnameOf(rawUrl: string): string {
  try {
    return new URL(rawUrl).hostname.replace(/^www\./, "");
  } catch {
    return rawUrl;
  }
}

export function RssSourcesPanel({
  contentProfilesList,
  refreshToken = 0,
  onNotify,
}: RssSourcesPanelProps) {
  const { locale, t, formatNumber } = useI18n();
  const controllerRef = useRef<RssSourcesController | null>(null);
  if (!controllerRef.current) {
    controllerRef.current = createRssSourcesController({
      getOverview: getRssOverview,
      listSources: listRssSources,
      setTagRule: setRssTagRule,
      setOverride: setRssSourceOverride,
      setRoute: setRssSourceRoute,
      deleteSource: deleteRssSource,
      importOpml,
    });
  }
  const controller = controllerRef.current;
  const snap = useSyncExternalStore(
    controller.subscribe,
    controller.getSnapshot,
    controller.getSnapshot
  );

  const [importing, setImporting] = useState(false);
  const [importResult, setImportResult] = useState<ImportOpmlResult | null>(null);
  const [announcement, setAnnouncement] = useState("");
  const [pendingBulk, setPendingBulk] = useState<{
    action: RssOverrideDto;
    expectedCount: number;
    filter: RssSourceFilterDto;
  } | null>(null);
  const [pendingDelete, setPendingDelete] = useState<{
    source: RssSourceDto;
    mode: "delete" | "revert";
  } | null>(null);

  useEffect(() => {
    void controller.load();
    return () => {
      controller.dispose();
    };
  }, [controller]);

  const mountedRefreshRef = useRef(refreshToken);
  useEffect(() => {
    if (refreshToken === mountedRefreshRef.current) return;
    mountedRefreshRef.current = refreshToken;
    void controller.load();
  }, [refreshToken, controller]);

  const localizeDimension = (dim: string): string => {
    const key = dimensionLabelKey(dim);
    return key ? t(key as TranslationKey) : dim;
  };

  const localizeTag = (tag: string): string => {
    const key = tagLabelKey(tag);
    return key ? t(key as TranslationKey) : tag;
  };

  const actionLabel = (action: RssOverrideDto): string => {
    switch (action) {
      case "follow":
        return t("settingsSub.rss.action.follow");
      case "allow":
        return t("settingsSub.rss.action.allow");
      case "block":
        return t("settingsSub.rss.action.block");
    }
  };

  const tagEffectLabel = (effect: RssTagEffectDto): string => {
    switch (effect) {
      case "neutral":
        return t("settingsSub.rss.action.neutral");
      case "enabled":
        return t("settingsSub.rss.action.allow");
      case "blocked":
        return t("settingsSub.rss.action.block");
    }
  };

  const formatReason = (item: RssSourceDto): string => {
    switch (item.reason) {
      case "single_block":
        return t("settingsSub.rss.reason.singleBlock");
      case "single_allow":
        return t("settingsSub.rss.reason.singleAllow");
      case "upload_allow":
        return t("settingsSub.rss.reason.uploadAllow");
      case "blocked_tag":
        return t("settingsSub.rss.reason.blockedTag", {
          tags: item.matched_tags.map(localizeTag).join(", "),
        });
      case "enabled_tag":
        return t("settingsSub.rss.reason.enabledTag", {
          tags: item.matched_tags.map(localizeTag).join(", "),
        });
      case "default_silent":
        return t("settingsSub.rss.reason.defaultSilent");
    }
  };

  const announce = (msg: string) => {
    setAnnouncement(msg);
    onNotify(msg);
  };

  const handleImportFile = async (e: ChangeEvent<HTMLInputElement>) => {
    const file = e.target.files?.[0];
    e.target.value = "";
    if (!file || importing || snap.mutating) return;
    setImporting(true);
    try {
      const xml = await file.text();
      const res = await controller.importOpml({ opml_xml: xml });
      if (res) {
        setImportResult(res);
        setAnnouncement(t("settingsSub.rss.import.resultTitle"));
      } else {
        const msg = t("settingsSub.rss.import.failed", {
          error: localizeBackendMessage(controller.getSnapshot().error ?? "", t),
        });
        announce(msg);
      }
    } catch (err) {
      announce(
        t("settingsSub.rss.import.failed", {
          error: localizeBackendMessage(String(err), t),
        })
      );
    } finally {
      setImporting(false);
    }
  };

  const handleTagRule = async (tag: string, effect: RssTagEffectDto) => {
    const ok = await controller.setTagRule({ tag, effect });
    if (!ok) {
      announce(
        t("settingsSub.rss.error.mutationFailed", {
          error: localizeBackendMessage(controller.getSnapshot().error ?? "", t),
        })
      );
    }
  };

  const handleRowOverride = async (id: string, action: RssOverrideDto) => {
    const res = await controller.setOverride({
      target: { ids: [id] },
      action,
    });
    if (!res) {
      announce(
        t("settingsSub.rss.error.mutationFailed", {
          error: localizeBackendMessage(controller.getSnapshot().error ?? "", t),
        })
      );
    }
  };

  const openBulkConfirm = (action: RssOverrideDto) => {
    const expectedCount = snap.page?.total ?? 0;
    if (expectedCount === 0 || snap.mutating || snap.loading || snap.error !== null) return;
    const trimmed = snap.filter.query?.trim() ?? "";
    setPendingBulk({
      action,
      expectedCount,
      filter: {
        query: trimmed.length > 0 ? trimmed : null,
        tags: [...snap.filter.tags],
        status: snap.filter.status ?? null,
      },
    });
  };

  const handleConfirmBulk = async () => {
    if (!pendingBulk || snap.mutating) return;
    const target = pendingBulk;
    const res = await controller.setOverride({
      target: {
        filter: {
          filter: target.filter,
          expected_count: target.expectedCount,
        },
      },
      action: target.action,
    });
    setPendingBulk(null);
    if (res) {
      announce(t("settingsSub.rss.bulk.success", { count: formatNumber(res.affected) }));
    } else {
      announce(
        t("settingsSub.rss.error.mutationFailed", {
          error: localizeBackendMessage(controller.getSnapshot().error ?? "", t),
        })
      );
    }
  };

  const handleRouteChange = async (id: string, nextRoute: string | null) => {
    const ok = await controller.setRoute(id, nextRoute);
    if (!ok) {
      announce(
        t("settingsSub.rss.error.routeFailed", {
          error: localizeBackendMessage(controller.getSnapshot().error ?? "", t),
        })
      );
    }
  };

  const handleConfirmDelete = async () => {
    if (!pendingDelete || snap.mutating) return;
    const { source, mode } = pendingDelete;
    const res = await controller.deleteSource(source.id);
    setPendingDelete(null);
    if (res) {
      const msg =
        res.outcome === "reverted" || mode === "revert"
          ? t("settingsSub.rss.revert.success", { title: source.title })
          : t("settingsSub.rss.delete.success", { title: source.title });
      announce(msg);
    } else {
      announce(
        t("settingsSub.rss.error.deleteFailed", {
          error: localizeBackendMessage(controller.getSnapshot().error ?? "", t),
        })
      );
    }
  };

  const groupedTags = useMemo(() => groupTags(snap.overview?.tags ?? []), [snap.overview]);
  const enabledRules = useMemo(
    () => (snap.overview?.tags ?? []).filter((tag) => tag.effect === "enabled"),
    [snap.overview]
  );
  const blockedRules = useMemo(
    () => (snap.overview?.tags ?? []).filter((tag) => tag.effect === "blocked"),
    [snap.overview]
  );
  const enabledProfiles = useMemo(
    () => contentProfilesList.filter((p) => p.rules.enabled),
    [contentProfilesList]
  );

  const totalMatched = snap.page?.total ?? 0;
  const totalPages = Math.max(1, Math.ceil(totalMatched / RSS_PAGE_SIZE));
  const hasFilters = Boolean(
    (snap.filter.query?.trim().length ?? 0) > 0 ||
      snap.filter.tags.length > 0 ||
      snap.filter.status != null
  );

  return (
    <div className="space-y-4">
      <div aria-live="polite" className="sr-only">
        {announcement}
      </div>

      {/* 1. Top summary bar & OPML import */}
      <section
        className="flex flex-wrap items-center justify-between gap-3 rounded-[6px] border px-3.5 py-2.5"
        style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
      >
        <div className="flex flex-wrap items-center gap-2 text-[12px] tabular-nums">
          <span className="rounded-[4px] border px-2 py-0.5 font-medium" style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-surface)" }}>
            {t("settingsSub.rss.summary.total", { count: formatNumber(snap.overview?.total ?? 0) })}
          </span>
          <span className="inline-flex items-center gap-1 rounded-[4px] border px-2 py-0.5" style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-surface)", color: "var(--success)" }}>
            <CheckCircle2 size={12} />
            <span>{t("settingsSub.rss.summary.enabled", { count: formatNumber(snap.overview?.enabled ?? 0) })}</span>
          </span>
          <span className="inline-flex items-center gap-1 rounded-[4px] border px-2 py-0.5" style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-surface)", color: "var(--danger)" }}>
            <Ban size={12} />
            <span>{t("settingsSub.rss.summary.blocked", { count: formatNumber(snap.overview?.blocked ?? 0) })}</span>
          </span>
          <span className="inline-flex items-center gap-1 rounded-[4px] border px-2 py-0.5" style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-surface)", color: "var(--ink-secondary)" }}>
            <CircleSlash size={12} />
            <span>{t("settingsSub.rss.summary.silent", { count: formatNumber(snap.overview?.silent ?? 0) })}</span>
          </span>
          <span className="rounded-[4px] border px-2 py-0.5" style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-surface)", color: "var(--ink-secondary)" }}>
            {t("settingsSub.rss.summary.userUploaded", { count: formatNumber(snap.overview?.user_uploaded ?? 0) })}
          </span>
        </div>

        <label
          className={`btn-base btn-primary btn-sm ${importing || snap.mutating ? "pointer-events-none opacity-60" : "cursor-pointer"}`}
        >
          <Upload size={12} />
          <span>
            {importing ? t("settingsSub.rss.import.importing") : t("settingsSub.rss.import.button")}
          </span>
          <input
            type="file"
            accept=".opml,.xml"
            disabled={importing || snap.mutating}
            className="hidden"
            onChange={(e) => void handleImportFile(e)}
          />
        </label>
      </section>

      {importResult && (
        <section
          className="space-y-1.5 rounded-[6px] border px-3.5 py-2.5 text-[12px]"
          style={{ borderColor: "var(--border-strong)", backgroundColor: "var(--bg-canvas)" }}
        >
          <div className="flex items-center justify-between gap-2">
            <h3 className="font-semibold">{t("settingsSub.rss.import.resultTitle")}</h3>
            <button
              type="button"
              onClick={() => setImportResult(null)}
              className="btn-base btn-ghost btn-sm px-1"
              aria-label={t("common.cancel")}
            >
              <X size={12} />
            </button>
          </div>
          <div className="flex flex-wrap gap-x-4 gap-y-1 tabular-nums" style={{ color: "var(--ink-secondary)" }}>
            {importResult.added > 0 && (
              <span>{t("settingsSub.rss.import.added", { count: formatNumber(importResult.added) })}</span>
            )}
            {importResult.merged > 0 && (
              <span>{t("settingsSub.rss.import.merged", { count: formatNumber(importResult.merged) })}</span>
            )}
            {importResult.already_uploaded > 0 && (
              <span>
                {t("settingsSub.rss.import.alreadyUploaded", {
                  count: formatNumber(importResult.already_uploaded),
                })}
              </span>
            )}
            {importResult.invalid > 0 && (
              <span>{t("settingsSub.rss.import.invalid", { count: formatNumber(importResult.invalid) })}</span>
            )}
          </div>
          {importResult.auto_allowed > 0 && (
            <p style={{ color: "var(--success)" }}>
              {t("settingsSub.rss.import.autoAllowed", {
                count: formatNumber(importResult.auto_allowed),
              })}
            </p>
          )}
          {importResult.still_blocked > 0 && (
            <p style={{ color: "var(--danger)" }}>
              {t("settingsSub.rss.import.stillBlocked", {
                count: formatNumber(importResult.still_blocked),
              })}
            </p>
          )}
          {importResult.silent > 0 && (
            <p style={{ color: "var(--ink-secondary)" }}>
              {t("settingsSub.rss.import.silent", {
                count: formatNumber(importResult.silent),
              })}
            </p>
          )}
        </section>
      )}

      {snap.error && (
        <div
          role="alert"
          className="flex items-center gap-2 rounded-[6px] border px-3 py-2 text-[12px]"
          style={{ borderColor: "var(--danger)", color: "var(--danger)", backgroundColor: "var(--bg-canvas)" }}
        >
          <AlertTriangle size={14} className="shrink-0" />
          <span className="min-w-0 break-all">
            {t("settingsSub.rss.error.loadFailed", {
              error: localizeBackendMessage(snap.error, t),
            })}
          </span>
        </div>
      )}

      {/* 2. Active rules summary */}
      <section
        className="space-y-2 rounded-[6px] border px-3.5 py-2.5"
        style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-surface)" }}
      >
        <h2 className="text-[13px] font-semibold">{t("settingsSub.rss.rules.title")}</h2>
        {enabledRules.length === 0 && blockedRules.length === 0 ? (
          <p className="text-[12px]" style={{ color: "var(--ink-muted)" }}>
            {t("settingsSub.rss.rules.empty")}
          </p>
        ) : (
          <div className="space-y-2">
            {enabledRules.length > 0 && (
              <div className="flex flex-wrap items-center gap-1.5">
                <span className="text-[11.5px] font-medium" style={{ color: "var(--success)" }}>
                  {t("settingsSub.rss.rules.enabledGroup")}
                </span>
                {enabledRules.map((tag) => {
                  const label = localizeTag(tag.tag);
                  return (
                    <span
                      key={tag.tag}
                      className="inline-flex items-center gap-1 rounded-full border px-2 py-0.5 text-[11.5px]"
                      style={{ borderColor: "var(--success)", color: "var(--success)", backgroundColor: "var(--bg-canvas)" }}
                    >
                      <CheckCircle2 size={11} />
                      <span>{label}</span>
                      <button
                        type="button"
                        disabled={snap.mutating}
                        onClick={() => void handleTagRule(tag.tag, "neutral")}
                        aria-label={t("settingsSub.rss.rules.removeAria", { tag: label })}
                        className="ml-0.5 rounded-full p-0.5 hover:opacity-80"
                      >
                        <X size={11} />
                      </button>
                    </span>
                  );
                })}
              </div>
            )}
            {blockedRules.length > 0 && (
              <div className="flex flex-wrap items-center gap-1.5">
                <span className="text-[11.5px] font-medium" style={{ color: "var(--danger)" }}>
                  {t("settingsSub.rss.rules.blockedGroup")}
                </span>
                {blockedRules.map((tag) => {
                  const label = localizeTag(tag.tag);
                  return (
                    <span
                      key={tag.tag}
                      className="inline-flex items-center gap-1 rounded-full border px-2 py-0.5 text-[11.5px]"
                      style={{ borderColor: "var(--danger)", color: "var(--danger)", backgroundColor: "var(--bg-canvas)" }}
                    >
                      <Ban size={11} />
                      <span>{label}</span>
                      <button
                        type="button"
                        disabled={snap.mutating}
                        onClick={() => void handleTagRule(tag.tag, "neutral")}
                        aria-label={t("settingsSub.rss.rules.removeAria", { tag: label })}
                        className="ml-0.5 rounded-full p-0.5 hover:opacity-80"
                      >
                        <X size={11} />
                      </button>
                    </span>
                  );
                })}
              </div>
            )}
          </div>
        )}
      </section>

      {/* 3. Multi-dimensional tag panel (filter + rule separated) */}
      <section
        className="space-y-2.5 rounded-[6px] border px-3.5 py-2.5"
        style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-surface)" }}
      >
        <div className="flex flex-wrap items-baseline justify-between gap-2">
          <h2 className="text-[13px] font-semibold">{t("settingsSub.rss.tags.title")}</h2>
          <span className="text-[11px]" style={{ color: "var(--ink-muted)" }}>
            {t("settingsSub.rss.tags.filterHint")}
          </span>
        </div>

        <div className="space-y-2">
          {groupedTags.map(({ dimension, tags }) => (
            <div key={dimension} className="flex flex-col gap-1.5 sm:flex-row sm:items-start">
              <div
                className="w-[72px] shrink-0 pt-1 text-[11.5px] font-medium"
                style={{ color: "var(--ink-secondary)" }}
              >
                {localizeDimension(dimension)}
              </div>
              <div className="flex flex-1 flex-wrap gap-1.5">
                {tags.map((tag) => {
                  const label = localizeTag(tag.tag);
                  const isFiltered = snap.filter.tags.includes(tag.tag);
                  return (
                    <div
                      key={tag.tag}
                      className="inline-flex items-center gap-1 rounded-[5px] border px-1.5 py-0.5 text-[11.5px]"
                      style={{
                        borderColor: isFiltered ? "var(--accent)" : "var(--border)",
                        backgroundColor: isFiltered ? "var(--bg-hover)" : "var(--bg-canvas)",
                      }}
                    >
                      <button
                        type="button"
                        aria-pressed={isFiltered}
                        aria-label={t("settingsSub.rss.tags.toggleFilterAria", { tag: label })}
                        onClick={() => void controller.toggleTag(tag.tag)}
                        className="inline-flex items-center gap-1 rounded-[3px] px-1 py-0.5 font-medium"
                        style={{ color: isFiltered ? "var(--accent)" : "var(--ink)" }}
                      >
                        <span>{label}</span>
                        <span className="tabular-nums text-[10.5px]" style={{ color: "var(--ink-muted)" }}>
                          {formatNumber(tag.total)}
                        </span>
                      </button>

                      <div
                        role="radiogroup"
                        aria-label={t("settingsSub.rss.tags.ruleGroupAria", { tag: label })}
                        className="ml-0.5 inline-flex items-center rounded-[4px] border p-0.5"
                        style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-surface)" }}
                      >
                        {TAG_EFFECT_OPTIONS.map((opt) => {
                          const checked = tag.effect === opt;
                          const color =
                            checked && opt === "enabled"
                              ? "var(--success)"
                              : checked && opt === "blocked"
                                ? "var(--danger)"
                                : checked
                                  ? "var(--ink)"
                                  : "var(--ink-muted)";
                          return (
                            <button
                              key={opt}
                              type="button"
                              role="radio"
                              aria-checked={checked}
                              disabled={snap.mutating}
                              onClick={() => {
                                if (!checked) void handleTagRule(tag.tag, opt);
                              }}
                              className="rounded-[3px] px-1.5 py-0.5 text-[10.5px] font-medium"
                              style={{
                                color,
                                backgroundColor: checked ? "var(--bg-hover)" : "transparent",
                              }}
                            >
                              {tagEffectLabel(opt)}
                            </button>
                          );
                        })}
                      </div>
                    </div>
                  );
                })}
              </div>
            </div>
          ))}
        </div>
      </section>

      {/* 4. Filter bar & cross-page bulk actions */}
      <section className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex flex-wrap items-center gap-2">
          <div className="search-field relative flex items-center">
            <Search
              size={12}
              className="pointer-events-none absolute left-2.5"
              style={{ color: "var(--ink-muted)" }}
            />
            <input
              type="text"
              value={snap.filter.query ?? ""}
              onChange={(e) => controller.setQuery(e.target.value)}
              placeholder={t("settingsSub.rss.filter.queryPlaceholder")}
              aria-label={t("settingsSub.rss.filter.queryAria")}
              className="input-desktop w-[220px] text-[12px]"
              style={{ height: "28px" }}
            />
          </div>

          <select
            aria-label={t("settingsSub.rss.filter.statusAria")}
            value={snap.filter.status ?? ""}
            onChange={(e) =>
              void controller.setStatus(
                e.target.value ? (e.target.value as RssSourceStatusDto) : null
              )
            }
            className="input-desktop h-[28px] text-[12px]"
          >
            <option value="">{t("settingsSub.rss.filter.statusAll")}</option>
            <option value="enabled">{t("settingsSub.rss.status.enabled")}</option>
            <option value="blocked">{t("settingsSub.rss.status.blocked")}</option>
            <option value="silent">{t("settingsSub.rss.status.silent")}</option>
          </select>

          {hasFilters && (
            <button
              type="button"
              onClick={() => void controller.clearFilters()}
              className="btn-base btn-ghost btn-sm"
            >
              {t("settingsSub.rss.filter.clear")}
            </button>
          )}

          <span className="text-[12px] tabular-nums" style={{ color: "var(--ink-secondary)" }}>
            {t("settingsSub.rss.filter.matchedCount", { count: formatNumber(totalMatched) })}
          </span>
        </div>

        <div className="flex flex-wrap items-center gap-1.5">
          <button
            type="button"
            disabled={totalMatched === 0 || snap.mutating || snap.loading || snap.error !== null}
            onClick={() => openBulkConfirm("allow")}
            className="btn-base btn-secondary btn-sm"
          >
            {t("settingsSub.rss.bulk.allowAll")}
          </button>
          <button
            type="button"
            disabled={totalMatched === 0 || snap.mutating || snap.loading || snap.error !== null}
            onClick={() => openBulkConfirm("block")}
            className="btn-base btn-secondary btn-sm"
          >
            {t("settingsSub.rss.bulk.blockAll")}
          </button>
          <button
            type="button"
            disabled={totalMatched === 0 || snap.mutating || snap.loading || snap.error !== null}
            onClick={() => openBulkConfirm("follow")}
            className="btn-base btn-secondary btn-sm"
          >
            {t("settingsSub.rss.bulk.followAll")}
          </button>
        </div>
      </section>

      {/* 5. Server-paginated source list */}
      <section
        className="overflow-hidden rounded-[6px] border"
        style={{ borderColor: "var(--border)" }}
      >
        <div
          className="hidden grid-cols-[minmax(0,2fr)_minmax(0,1.2fr)_minmax(0,1.4fr)_auto_132px_auto] items-center gap-2 border-b px-3 py-1.5 text-[11px] font-medium md:grid"
          style={{
            borderColor: "var(--border)",
            backgroundColor: "var(--bg-canvas)",
            color: "var(--ink-muted)",
          }}
        >
          <span>{t("settingsSub.rss.list.headerSource")}</span>
          <span>{t("settingsSub.rss.list.headerTags")}</span>
          <span>{t("settingsSub.rss.list.headerStatus")}</span>
          <span>{t("settingsSub.rss.list.headerAction")}</span>
          <span>{t("settingsSub.rss.list.headerRoute")}</span>
          <span aria-hidden="true" />
        </div>

        {!snap.page && snap.loading ? (
          <div className="px-3 py-6 text-center text-[12px]" style={{ color: "var(--ink-muted)" }}>
            {t("settingsSub.rss.list.loading")}
          </div>
        ) : !snap.page || snap.page.items.length === 0 ? (
          <div className="px-3 py-6 text-center text-[12px]" style={{ color: "var(--ink-muted)" }}>
            {t("settingsSub.rss.list.empty")}
          </div>
        ) : (
          <div>
            {snap.page.items.map((item) => {
              const selectedOverride = overrideSelectionOf(item.reason);
              const deleteAction = deleteActionOf(item);
              const currentRoute = item.profile_route ?? "";
              const currentProfile = currentRoute
                ? contentProfilesList.find((p) => p.id === currentRoute)
                : undefined;
              const isDisabledRoute = Boolean(currentProfile && !currentProfile.rules.enabled);
              const statusIcon =
                item.status === "enabled" ? (
                  <CheckCircle2 size={12} style={{ color: "var(--success)", flexShrink: 0 }} />
                ) : item.status === "blocked" ? (
                  <Ban size={12} style={{ color: "var(--danger)", flexShrink: 0 }} />
                ) : (
                  <CircleSlash size={12} style={{ color: "var(--ink-muted)", flexShrink: 0 }} />
                );
              const statusLabel =
                item.status === "enabled"
                  ? t("settingsSub.rss.status.enabled")
                  : item.status === "blocked"
                    ? t("settingsSub.rss.status.blocked")
                    : t("settingsSub.rss.status.silent");

              return (
                <div
                  key={item.id}
                  className="grid grid-cols-1 items-center gap-2 border-b px-3 py-2 text-[12px] last:border-b-0 md:grid-cols-[minmax(0,2fr)_minmax(0,1.2fr)_minmax(0,1.4fr)_auto_132px_auto]"
                  style={{ borderColor: "var(--border)" }}
                >
                  <div className="min-w-0">
                    <div className="truncate font-medium">{item.title}</div>
                    <div
                      className="truncate text-[11px]"
                      style={{ color: "var(--ink-muted)" }}
                      title={item.xml_url}
                    >
                      {hostnameOf(item.xml_url)}
                    </div>
                    {item.last_error && (
                      <div
                        className="truncate text-[11px]"
                        style={{ color: "var(--danger)" }}
                        title={item.last_error}
                      >
                        {t("settingsSub.rss.list.lastError", { error: item.last_error })}
                      </div>
                    )}
                  </div>

                  <div className="flex flex-wrap gap-1">
                    {item.tags.map((tag) => (
                      <span
                        key={tag}
                        className="rounded-[3px] border px-1.5 py-0.5 text-[10.5px]"
                        style={{ borderColor: "var(--border)", color: "var(--ink-secondary)" }}
                      >
                        {localizeTag(tag)}
                      </span>
                    ))}
                  </div>

                  <div className="min-w-0 space-y-0.5">
                    <div className="inline-flex items-center gap-1 font-medium">
                      {statusIcon}
                      <span>{statusLabel}</span>
                    </div>
                    <div className="truncate text-[11px]" style={{ color: "var(--ink-secondary)" }}>
                      {formatReason(item)}
                    </div>
                  </div>

                  <div
                    role="radiogroup"
                    aria-label={`${item.title} ${t("settingsSub.rss.list.headerAction")}`}
                    className="inline-flex items-center rounded-[4px] border p-0.5"
                    style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
                  >
                    {OVERRIDE_OPTIONS.map((opt) => {
                      const checked = selectedOverride === opt;
                      return (
                        <button
                          key={opt}
                          type="button"
                          role="radio"
                          aria-checked={checked}
                          disabled={snap.mutating}
                          onClick={() => void handleRowOverride(item.id, opt)}
                          className="rounded-[3px] px-1.5 py-0.5 text-[11px] font-medium whitespace-nowrap"
                          style={{
                            color:
                              checked && opt === "allow"
                                ? "var(--success)"
                                : checked && opt === "block"
                                  ? "var(--danger)"
                                  : checked
                                    ? "var(--ink)"
                                    : "var(--ink-muted)",
                            backgroundColor: checked ? "var(--bg-surface)" : "transparent",
                          }}
                        >
                          {actionLabel(opt)}
                        </button>
                      );
                    })}
                  </div>

                  <select
                    aria-label={t("settingsSub.collection.rss.routeAriaLabel", {
                      name: item.title,
                    })}
                    value={currentRoute}
                    disabled={snap.mutating}
                    onChange={(e) => void handleRouteChange(item.id, e.target.value || null)}
                    className="input-desktop h-[24px] w-full py-0 text-[11.5px]"
                  >
                    <option value="">{t("settingsSub.collection.rss.routeAuto")}</option>
                    {isDisabledRoute && currentProfile && (
                      <option value={currentProfile.id} disabled>
                        {t("settingsSub.collection.rss.routeDisabled", {
                          name: resolveContentProfileDisplayName(currentProfile, locale),
                        })}
                      </option>
                    )}
                    {enabledProfiles.map((p) => (
                      <option key={p.id} value={p.id}>
                        {resolveContentProfileDisplayName(p, locale)}
                      </option>
                    ))}
                  </select>

                  <div className="flex justify-end">
                    {deleteAction === "delete" && (
                      <button
                        type="button"
                        disabled={snap.mutating}
                        onClick={() => setPendingDelete({ source: item, mode: "delete" })}
                        className="btn-base btn-ghost btn-sm"
                        style={{ color: "var(--danger)" }}
                        aria-label={t("settingsSub.rss.list.deleteButton")}
                      >
                        <Trash2 size={12} />
                        <span>{t("settingsSub.rss.list.deleteButton")}</span>
                      </button>
                    )}
                    {deleteAction === "revert" && (
                      <button
                        type="button"
                        disabled={snap.mutating}
                        onClick={() => setPendingDelete({ source: item, mode: "revert" })}
                        className="btn-base btn-ghost btn-sm"
                        aria-label={t("settingsSub.rss.list.revertButton")}
                      >
                        <RotateCcw size={12} />
                        <span>{t("settingsSub.rss.list.revertButton")}</span>
                      </button>
                    )}
                  </div>
                </div>
              );
            })}
          </div>
        )}

        {/* Pagination footer */}
        <div
          className="flex items-center justify-between gap-2 border-t px-3 py-2 text-[12px]"
          style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-canvas)" }}
        >
          <button
            type="button"
            disabled={snap.pageIndex <= 0 || snap.loading}
            onClick={() => void controller.setPage(snap.pageIndex - 1)}
            className="btn-base btn-secondary btn-sm"
          >
            <ChevronLeft size={12} />
            <span>{t("settingsSub.rss.list.prevPage")}</span>
          </button>
          <span className="tabular-nums" style={{ color: "var(--ink-secondary)" }}>
            {t("settingsSub.rss.list.pageInfo", {
              page: formatNumber(snap.pageIndex + 1),
              totalPages: formatNumber(totalPages),
            })}
          </span>
          <button
            type="button"
            disabled={snap.pageIndex + 1 >= totalPages || snap.loading}
            onClick={() => void controller.setPage(snap.pageIndex + 1)}
            className="btn-base btn-secondary btn-sm"
          >
            <span>{t("settingsSub.rss.list.nextPage")}</span>
            <ChevronRight size={12} />
          </button>
        </div>
      </section>

      {/* Bulk confirmation modal */}
      {pendingBulk && (
        <Modal
          labelledBy="rss-bulk-confirm-title"
          dismissOnBackdrop
          onDismiss={() => {
            if (!snap.mutating) setPendingBulk(null);
          }}
        >
          <div
            className="w-full max-w-[440px] space-y-3 rounded-[8px] border p-4 shadow-lg"
            style={{ backgroundColor: "var(--bg-surface)", borderColor: "var(--border-strong)" }}
          >
            <div className="flex items-center gap-2">
              <AlertTriangle size={16} style={{ color: "var(--warning)" }} />
              <h2 id="rss-bulk-confirm-title" className="text-[14px] font-semibold">
                {t("settingsSub.rss.bulk.confirmTitle")}
              </h2>
            </div>
            <p className="text-[12.5px]" style={{ color: "var(--ink-secondary)" }}>
              {t("settingsSub.rss.bulk.confirm", {
                count: formatNumber(pendingBulk.expectedCount),
                action: actionLabel(pendingBulk.action),
              })}
            </p>
            <div className="flex justify-end gap-2">
              <button
                type="button"
                disabled={snap.mutating}
                onClick={() => setPendingBulk(null)}
                className="btn-base btn-secondary btn-sm"
              >
                {t("common.cancel")}
              </button>
              <button
                type="button"
                disabled={snap.mutating}
                onClick={() => void handleConfirmBulk()}
                className="btn-base btn-primary btn-sm"
              >
                {t("settingsSub.rss.bulk.confirmSubmit")}
              </button>
            </div>
          </div>
        </Modal>
      )}

      {/* Delete / Revert confirmation modal */}
      {pendingDelete && (
        <Modal
          labelledBy="rss-delete-confirm-title"
          dismissOnBackdrop
          onDismiss={() => {
            if (!snap.mutating) setPendingDelete(null);
          }}
        >
          <div
            className="w-full max-w-[440px] space-y-3 rounded-[8px] border p-4 shadow-lg"
            style={{ backgroundColor: "var(--bg-surface)", borderColor: "var(--border-strong)" }}
          >
            <div className="flex items-center gap-2">
              <AlertTriangle size={16} style={{ color: "var(--warning)" }} />
              <h2 id="rss-delete-confirm-title" className="text-[14px] font-semibold">
                {pendingDelete.mode === "revert"
                  ? t("settingsSub.rss.revert.title")
                  : t("settingsSub.rss.delete.title")}
              </h2>
            </div>
            <p className="text-[12.5px]" style={{ color: "var(--ink-secondary)" }}>
              {pendingDelete.mode === "revert"
                ? t("settingsSub.rss.revert.confirm", { title: pendingDelete.source.title })
                : t("settingsSub.rss.delete.confirm", { title: pendingDelete.source.title })}
            </p>
            <div
              className="selectable truncate rounded-[5px] border px-2.5 py-1.5 font-mono text-[11.5px]"
              style={{
                borderColor: "var(--border)",
                backgroundColor: "var(--bg-canvas)",
                color: "var(--ink-muted)",
              }}
              title={pendingDelete.source.xml_url}
            >
              {pendingDelete.source.xml_url}
            </div>
            <div className="flex justify-end gap-2">
              <button
                type="button"
                disabled={snap.mutating}
                onClick={() => setPendingDelete(null)}
                className="btn-base btn-secondary btn-sm"
              >
                {t("common.cancel")}
              </button>
              <button
                type="button"
                disabled={snap.mutating}
                onClick={() => void handleConfirmDelete()}
                className={`btn-base btn-sm ${pendingDelete.mode === "revert" ? "btn-primary" : "btn-danger"}`}
              >
                {pendingDelete.mode === "revert"
                  ? t("settingsSub.rss.revert.confirmSubmit")
                  : t("settingsSub.rss.delete.confirmSubmit")}
              </button>
            </div>
          </div>
        </Modal>
      )}
    </div>
  );
}

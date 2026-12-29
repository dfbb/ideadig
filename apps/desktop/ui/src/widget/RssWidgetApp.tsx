import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { emit } from "@tauri-apps/api/event";
import { ChevronLeft, ChevronRight, ExternalLink, RefreshCw } from "lucide-react";
import { useI18n } from "../i18n";
import {
  applyTheme,
  computeWidgetItemsPerPage,
  computeWidgetMinSize,
  formatWidgetItemSourceTitle,
  isTauriRuntime,
  isWidgetActiveSearchOnDate,
  isWidgetRssPublishedOnDate,
  normalizeThemePreference,
  resolveCssFontStack,
  resolveNextWidgetPageAfterFlush,
  resolveWidgetThemePalette,
  type ThemePreference,
  type WidgetPageAdvanceResolution,
} from "../lib/desktopShell";
import {
  getSettings,
  getTodayLocalDate,
  getUiAppearance,
  listFeed,
  listRssDirectoryTree,
  moveDesktopWidget,
  onActiveSearchProgress,
  onFeedTitlesTranslated,
  onGuiFeedReadState,
  onRssFeedCleared,
  onSyncProgress,
  onUiPrefsUpdated,
  openExternalPath,
  openWidgetItemInMain,
  recordWidgetClick,
  resizeDesktopWidget,
  shiftLocalDate,
  triggerDailySync,
} from "../lib/ipc";
import type { ReadState, UiPrefsConfig, WidgetFeedMode } from "../lib/types";

const DEFAULT_PAGE_INTERVAL_SECS = 8;
const DATE_CHECK_INTERVAL_MS = 60_000;
const WHEEL_THRESHOLD = 24;
const WHEEL_COOLDOWN_MS = 220;
const DRAG_THRESHOLD_PX = 4;
// +50% inter-entry vertical spacing over previous py-1 (4px -> 6px top & bottom = 12px total gap)
const ROW_PADDING_Y_PX = 6;

interface PackedSlot {
  index: number;
  lineClamp: 1 | 2;
}

function formatUpdatedLabel(d: Date): string {
  const month = d.getMonth() + 1;
  const day = d.getDate();
  const hours = String(d.getHours()).padStart(2, "0");
  const minutes = String(d.getMinutes()).padStart(2, "0");
  return `${month}/${day} ${hours}:${minutes}`;
}

function toSortTimestampMs(
  fetchedAt: string | null | undefined,
  publishedAt: string | null | undefined
): number {
  for (const raw of [fetchedAt, publishedAt]) {
    const trimmed = raw?.trim();
    if (!trimmed) continue;
    const normalized = trimmed
      .replace(/^(\d{4}-\d{2}-\d{2})\s+(\d{2}:\d{2})/, "$1T$2")
      .replace(/(\.\d{3})\d+/, "$1");
    const ms = Date.parse(normalized);
    if (Number.isFinite(ms)) return ms;
  }
  return 0;
}

function buildFallbackPages(itemCount: number, itemsPerPage: number): PackedSlot[][] {
  if (itemCount <= 0) return [];
  const step = Math.max(1, itemsPerPage);
  const out: PackedSlot[][] = [];
  for (let i = 0; i < itemCount; i += step) {
    const slice: PackedSlot[] = [];
    for (let j = i; j < Math.min(itemCount, i + step); j++) {
      slice.push({ index: j, lineClamp: 2 });
    }
    out.push(slice);
  }
  return out;
}

interface ActiveResize {
  pointerId: number;
  startScreenX: number;
  startScreenY: number;
  startW: number;
  startH: number;
  latestW: number;
  latestH: number;
}

interface ActiveDrag {
  pointerId: number;
  dragSeq: number;
  startScreenX: number;
  startScreenY: number;
  latestDx: number;
  latestDy: number;
  moved: boolean;
}

interface WidgetEntry {
  id: string;
  title: string;
  translated_title: string | null;
  source_title: string;
  platform?: string;
  rss_source_title?: string | null;
  author?: string | null;
  url: string;
  read_state: ReadState;
  clickedInWidget: boolean;
}

export default function RssWidgetApp() {
  const { t, locale } = useI18n();
  const resolveEntrySource = useCallback(
    (entry: WidgetEntry) =>
      entry.platform
        ? formatWidgetItemSourceTitle(entry.platform, entry.rss_source_title, entry.author, t)
        : entry.source_title,
    [t]
  );

  const [theme, setTheme] = useState<ThemePreference>(() =>
    normalizeThemePreference(document.documentElement.dataset.theme, "system")
  );
  const [systemDark, setSystemDark] = useState(() =>
    typeof window !== "undefined" && window.matchMedia
      ? window.matchMedia("(prefers-color-scheme: dark)").matches
      : false
  );
  const [widgetFontFamily, setWidgetFontFamily] = useState("");
  const [widgetFontSize, setWidgetFontSize] = useState(14);
  const [widgetFeedMode, setWidgetFeedMode] = useState<WidgetFeedMode>("all");
  const [pageIntervalSecs, setPageIntervalSecs] = useState(DEFAULT_PAGE_INTERVAL_SECS);
  const [windowHeight, setWindowHeight] = useState(() =>
    typeof window !== "undefined" ? window.innerHeight : 438
  );

  const [items, setItems] = useState<WidgetEntry[]>([]);
  const [displayDate, setDisplayDate] = useState<string>(() => getTodayLocalDate());
  const [loading, setLoading] = useState(true);
  const [syncTriggered, setSyncTriggered] = useState(false);
  const [lastUpdatedLabel, setLastUpdatedLabel] = useState(() => formatUpdatedLabel(new Date()));
  const [pageIndex, setPageIndex] = useState(0);
  const [hovered, setHovered] = useState(false);
  const [resizing, setResizing] = useState(false);
  const [dragging, setDragging] = useState(false);
  const [hasPendingFlush, setHasPendingFlush] = useState(false);
  const [packedState, setPackedState] = useState<{ key: string; pages: PackedSlot[][] }>({
    key: "",
    pages: [],
  });
  const [viewportSize, setViewportSize] = useState<{ w: number; h: number }>({ w: 0, h: 0 });

  const cardRef = useRef<HTMLDivElement | null>(null);
  const listViewportRef = useRef<HTMLDivElement | null>(null);
  const measureOneLineRef = useRef<HTMLDivElement | null>(null);
  const measureRowsRef = useRef<HTMLDivElement | null>(null);
  const widgetFeedModeRef = useRef<WidgetFeedMode>("all");
  const rssSourceTitlesRef = useRef<Map<string, string> | null>(null);
  const lastLoadedDateRef = useRef<string>(getTodayLocalDate());
  const fetchSeqRef = useRef(0);
  const dismissedIdsRef = useRef<Set<string>>(new Set());
  const pendingFlushIdsRef = useRef<Set<string>>(new Set());
  const pendingPageResolutionRef = useRef<WidgetPageAdvanceResolution | null>(null);
  const itemsRef = useRef<WidgetEntry[]>(items);
  const activePagesRef = useRef<PackedSlot[][]>([]);
  const safePageIndexRef = useRef(0);
  const wheelAccumRef = useRef(0);
  const wheelLastFlipRef = useRef(0);
  const dragStateRef = useRef<ActiveDrag | null>(null);
  const dragRafRef = useRef<number | null>(null);
  const dragSeqCounterRef = useRef<number>((Date.now() % 1_000_000_000) + 1);
  const suppressClickRef = useRef(false);
  const suppressClickTimerRef = useRef<number | null>(null);
  const resizeStateRef = useRef<ActiveResize | null>(null);
  const resizeRafRef = useRef<number | null>(null);
  const resizeQueueRef = useRef<Promise<void>>(Promise.resolve());
  const mountedRef = useRef(true);

  const widgetPalette = useMemo(
    () => resolveWidgetThemePalette(theme, systemDark),
    [theme, systemDark]
  );
  const fontStack = useMemo(() => resolveCssFontStack(widgetFontFamily), [widgetFontFamily]);
  const metrics = useMemo(() => computeWidgetMinSize(widgetFontSize), [widgetFontSize]);
  const fallbackItemsPerPage = useMemo(
    () => computeWidgetItemsPerPage(windowHeight, widgetFontSize),
    [windowHeight, widgetFontSize]
  );
  // Source line font shrunk to 1/2 of the previous 0.85x scale
  const sourceFontSize = Math.round(widgetFontSize * 0.425 * 10) / 10;
  const emptyFontSize = Math.max(12, Math.round(widgetFontSize * 0.85));
  const dotMarginTop = Math.round(widgetFontSize * 0.21);

  const layoutKey = useMemo(
    () =>
      `${locale}\u0003` +
      items
        .map(
          (it) =>
            `${it.id}\u0001${it.translated_title || it.title}\u0001${resolveEntrySource(it)}`
        )
        .join("\u0002"),
    [items, locale, resolveEntrySource]
  );

  // Observe live list viewport width & height so resize / font changes repack pages instantaneously
  useEffect(() => {
    const el = listViewportRef.current;
    if (!el || typeof ResizeObserver === "undefined") return;
    const update = () => {
      const rect = el.getBoundingClientRect();
      setViewportSize((prev) =>
        Math.abs(prev.w - rect.width) >= 0.5 || Math.abs(prev.h - rect.height) >= 0.5
          ? { w: rect.width, h: rect.height }
          : prev
      );
    };
    update();
    const ro = new ResizeObserver(update);
    ro.observe(el);
    return () => ro.disconnect();
  }, []);

  // Measure actual rendered height of every entry (1-line vs 2-line) and greedily pack pages
  // so short 1-line entries never leave an empty item slot above the footer.
  useLayoutEffect(() => {
    if (items.length === 0) {
      pendingPageResolutionRef.current = null;
      setPackedState((prev) =>
        prev.pages.length === 0 && prev.key === "" ? prev : { key: "", pages: [] }
      );
      return;
    }
    const viewportEl = listViewportRef.current;
    const oneLineEl = measureOneLineRef.current;
    const rowsEl = measureRowsRef.current;
    if (!viewportEl || !oneLineEl || !rowsEl || rowsEl.children.length !== items.length) {
      return;
    }
    const usableHeight = viewportEl.getBoundingClientRect().height - metrics.topInset;
    const oneLineH = oneLineEl.getBoundingClientRect().height;
    if (usableHeight <= 0 || oneLineH <= 0) {
      pendingPageResolutionRef.current = null;
      return;
    }

    const children = rowsEl.children;
    const heights = new Float64Array(items.length);
    for (let i = 0; i < items.length; i++) {
      heights[i] = (children[i] as HTMLElement).getBoundingClientRect().height || oneLineH;
    }

    const budget = Math.max(oneLineH, usableHeight + 0.5);
    const nextPages: PackedSlot[][] = [];
    let idx = 0;
    while (idx < items.length) {
      const page: PackedSlot[] = [];
      let used = 0;
      while (idx < items.length) {
        const divider = page.length > 0 ? 1 : 0;
        const fullH = heights[idx];
        if (page.length === 0) {
          const lineClamp: 1 | 2 = fullH <= budget ? 2 : 1;
          page.push({ index: idx, lineClamp });
          used = lineClamp === 2 ? fullH : Math.min(fullH, oneLineH);
          idx += 1;
        } else if (used + divider + fullH <= budget) {
          page.push({ index: idx, lineClamp: 2 });
          used += divider + fullH;
          idx += 1;
        } else if (used + divider + oneLineH <= budget) {
          page.push({ index: idx, lineClamp: 1 });
          used += divider + oneLineH;
          idx += 1;
          break;
        } else {
          break;
        }
      }
      nextPages.push(page);
    }

    setPackedState((prev) => {
      if (
        prev.key === layoutKey &&
        prev.pages.length === nextPages.length &&
        prev.pages.every(
          (p, pi) =>
            p.length === nextPages[pi].length &&
            p.every(
              (s, si) =>
                s.index === nextPages[pi][si].index &&
                s.lineClamp === nextPages[pi][si].lineClamp
            )
        )
      ) {
        return prev;
      }
      return { key: layoutKey, pages: nextPages };
    });

    if (pendingPageResolutionRef.current) {
      const resolution = pendingPageResolutionRef.current;
      pendingPageResolutionRef.current = null;
      setPageIndex(resolveNextWidgetPageAfterFlush(items, nextPages, resolution));
    }
  }, [
    items,
    locale,
    layoutKey,
    widgetFontFamily,
    widgetFontSize,
    metrics.topInset,
    viewportSize.w,
    viewportSize.h,
    windowHeight,
  ]);

  const activePages = useMemo<PackedSlot[][]>(() => {
    if (items.length === 0) return [];
    const validMeasured =
      packedState.key === layoutKey &&
      packedState.pages.length > 0 &&
      packedState.pages.every((p) => p.every((s) => s.index < items.length));
    if (validMeasured) return packedState.pages;
    return buildFallbackPages(items.length, fallbackItemsPerPage);
  }, [items.length, layoutKey, packedState, fallbackItemsPerPage]);

  const totalPages = Math.max(1, activePages.length);
  const safePageIndex = Math.min(pageIndex, totalPages - 1);
  itemsRef.current = items;
  activePagesRef.current = activePages;
  safePageIndexRef.current = safePageIndex;

  const visibleSlots = useMemo(() => {
    if (activePages.length === 0) return [];
    return activePages[safePageIndex] ?? [];
  }, [activePages, safePageIndex]);

  const advancePage = useCallback(
    (delta: 1 | -1) => {
      const flushSet = pendingFlushIdsRef.current;
      if (flushSet.size === 0) {
        const pageCount = Math.max(1, activePagesRef.current.length);
        if (pageCount <= 1) return;
        setPageIndex((prev) => (prev + delta + pageCount) % pageCount);
        return;
      }

      const curItems = itemsRef.current;
      const curPages = activePagesRef.current;
      const curPageIdx = safePageIndexRef.current;
      const toRemove = new Set(flushSet);
      flushSet.clear();
      setHasPendingFlush(false);

      const nextItems = curItems.filter(
        (it) => !toRemove.has(it.id) && !it.clickedInWidget
      );
      if (nextItems.length === 0) {
        pendingPageResolutionRef.current = null;
        setItems([]);
        setPageIndex(0);
        return;
      }

      if (curPages.length <= 1) {
        pendingPageResolutionRef.current = null;
        setItems(nextItems);
        setPageIndex(0);
        return;
      }

      const curSlotPage = curPages[curPageIdx] ?? [];
      const prevVisibleIds = new Set<string>();
      for (const slot of curSlotPage) {
        const id = curItems[slot.index]?.id;
        if (id) prevVisibleIds.add(id);
      }

      let anchorId: string | null = null;
      if (delta > 0) {
        const lastVisibleIdx =
          curSlotPage.length > 0 ? curSlotPage[curSlotPage.length - 1].index : -1;
        for (let i = lastVisibleIdx + 1; i < curItems.length; i++) {
          const cand = curItems[i];
          if (!toRemove.has(cand.id) && !cand.clickedInWidget) {
            anchorId = cand.id;
            break;
          }
        }
      } else {
        const firstVisibleIdx = curSlotPage.length > 0 ? curSlotPage[0].index : 0;
        for (let i = firstVisibleIdx - 1; i >= 0; i--) {
          const cand = curItems[i];
          if (!toRemove.has(cand.id) && !cand.clickedInWidget) {
            anchorId = cand.id;
            break;
          }
        }
      }

      const resolution: WidgetPageAdvanceResolution = {
        delta,
        anchorId,
        prevVisibleIds,
      };
      const fallbackNext = buildFallbackPages(nextItems.length, fallbackItemsPerPage);
      pendingPageResolutionRef.current = resolution;
      setItems(nextItems);
      setPageIndex(resolveNextWidgetPageAfterFlush(nextItems, fallbackNext, resolution));
    },
    [fallbackItemsPerPage]
  );

  const fetchWidgetItems = useCallback(async (mode?: WidgetFeedMode, clearFirst = false) => {
    const targetMode = mode ?? widgetFeedModeRef.current;
    const seq = ++fetchSeqRef.current;
    const today = getTodayLocalDate();
    const dayRolledOver = today !== lastLoadedDateRef.current;
    if (dayRolledOver) {
      dismissedIdsRef.current.clear();
      rssSourceTitlesRef.current = null;
    }
    if (clearFirst || dayRolledOver) {
      pendingFlushIdsRef.current.clear();
      pendingPageResolutionRef.current = null;
      setHasPendingFlush(false);
      if (dayRolledOver) {
        setPageIndex(0);
      }
    }
    if (clearFirst) {
      setItems([]);
      setLoading(true);
    }
    try {
      const loadForDate = async (targetDate: string): Promise<WidgetEntry[]> => {
        if (targetMode === "recommended") {
          let rssMap = rssSourceTitlesRef.current;
          if (!rssMap) {
            rssMap = await getSettings()
              .then((cfg) => new Map(cfg.rss_feeds.map((f) => [f.id, f.title])))
              .catch(() => new Map<string, string>());
            rssSourceTitlesRef.current = rssMap;
          }
          const rows = await listFeed({
            tab: "recommended",
            date: targetDate,
            platform: null,
            query: null,
            limit: 500,
          });
          return rows
            .filter(
              (r) =>
                !r.is_bookmark &&
                (r.platform.toLowerCase() === "rss"
                  ? isWidgetRssPublishedOnDate(r.published_at, r.fetched_at, targetDate)
                  : isWidgetActiveSearchOnDate(r.feed_date, r.fetched_at, targetDate))
            )
            .map((r) => ({
              id: r.id,
              title: r.title,
              translated_title: r.translated_title,
              source_title: "",
              platform: r.platform,
              rss_source_title: rssMap.get(r.source_id),
              author: r.author,
              url: r.canonical_url,
              read_state: r.read_state,
              clickedInWidget: Boolean(r.widget_clicked),
            }));
        }
        const [rssRows, activeRows] = await Promise.all([
          listRssDirectoryTree({ date: targetDate, query: null }),
          listFeed({
            tab: "active_search",
            date: targetDate,
            platform: null,
            query: null,
            limit: 500,
          }),
        ]);
        const combined: Array<{ entry: WidgetEntry; sortMs: number }> = [];
        const seenIds = new Set<string>();
        const seenUrls = new Set<string>();
        const normalizeUrlKey = (rawUrl: string) => rawUrl.trim().replace(/\/+$/, "");
        for (const r of rssRows) {
          if (!isWidgetRssPublishedOnDate(r.published_at, r.fetched_at, targetDate)) continue;
          const urlKey = normalizeUrlKey(r.url);
          if (seenIds.has(r.id) || (urlKey && seenUrls.has(urlKey))) continue;
          seenIds.add(r.id);
          if (urlKey) seenUrls.add(urlKey);
          combined.push({
            entry: {
              id: r.id,
              title: r.title,
              translated_title: r.translated_title,
              source_title: r.source_title,
              url: r.url,
              read_state: r.read_state,
              clickedInWidget: Boolean(r.widget_clicked),
            },
            sortMs: toSortTimestampMs(r.fetched_at, r.published_at),
          });
        }
        for (const r of activeRows) {
          if (
            r.is_bookmark ||
            r.platform.toLowerCase() === "rss" ||
            !isWidgetActiveSearchOnDate(r.feed_date, r.fetched_at, targetDate)
          ) {
            continue;
          }
          const urlKey = normalizeUrlKey(r.canonical_url);
          if (seenIds.has(r.id) || (urlKey && seenUrls.has(urlKey))) continue;
          seenIds.add(r.id);
          if (urlKey) seenUrls.add(urlKey);
          combined.push({
            entry: {
              id: r.id,
              title: r.title,
              translated_title: r.translated_title,
              source_title: "",
              platform: r.platform,
              rss_source_title: null,
              author: r.author,
              url: r.canonical_url,
              read_state: r.read_state,
              clickedInWidget: Boolean(r.widget_clicked),
            },
            sortMs: toSortTimestampMs(r.fetched_at, r.published_at),
          });
        }
        combined.sort((a, b) => b.sortMs - a.sortMs);
        return combined.map((c) => c.entry);
      };

      const filterActive = (raw: WidgetEntry[]) => {
        const dismissed = dismissedIdsRef.current;
        const pendingFlush = pendingFlushIdsRef.current;
        const filtered: WidgetEntry[] = [];
        let stillHasPending = false;
        for (const r of raw) {
          const wasClickedInWidget = r.clickedInWidget || dismissed.has(r.id);
          if (!wasClickedInWidget) {
            filtered.push(r);
          } else if (pendingFlush.has(r.id)) {
            stillHasPending = true;
            filtered.push(r.clickedInWidget ? r : { ...r, clickedInWidget: true });
          }
        }
        return { filtered, stillHasPending };
      };

      let resolvedDate = today;
      let mapped = await loadForDate(today);
      let { filtered: nextEntries, stillHasPending } = filterActive(mapped);

      // Mirror main window smart fallback: if today has no unread items yet, look back up to 7 days
      if (nextEntries.length === 0) {
        for (let d = 1; d <= 7; d++) {
          const probeDate = shiftLocalDate(today, -d);
          const probeMapped = await loadForDate(probeDate);
          const probeResult = filterActive(probeMapped);
          if (probeResult.filtered.length > 0) {
            resolvedDate = probeDate;
            mapped = probeMapped;
            nextEntries = probeResult.filtered;
            stillHasPending = probeResult.stillHasPending;
            break;
          }
        }
      }

      if (!mountedRef.current || seq !== fetchSeqRef.current) return;
      lastLoadedDateRef.current = today;
      setDisplayDate(resolvedDate);
      const pendingFlush = pendingFlushIdsRef.current;
      if (!stillHasPending && pendingFlush.size > 0) {
        pendingFlush.clear();
        setHasPendingFlush(false);
      }
      setItems(nextEntries);
      setLastUpdatedLabel(formatUpdatedLabel(new Date()));
    } catch {
      if (clearFirst && mountedRef.current && seq === fetchSeqRef.current) {
        setItems([]);
      }
    } finally {
      if (mountedRef.current && seq === fetchSeqRef.current) {
        setLoading(false);
      }
    }
  }, []);

  const applyPrefs = useCallback(
    (prefs: UiPrefsConfig, isInitialBoot = false) => {
      setTheme(prefs.theme);
      applyTheme(prefs.theme);
      setWidgetFontFamily(prefs.widget_font_family);
      setWidgetFontSize(prefs.widget_font_size ?? 14);
      const nextInterval = Number.isFinite(prefs.widget_page_interval_secs)
        ? Math.min(300, Math.max(2, Math.round(prefs.widget_page_interval_secs)))
        : DEFAULT_PAGE_INTERVAL_SECS;
      setPageIntervalSecs(nextInterval);
      const nextMode: WidgetFeedMode =
        prefs.widget_feed_mode === "recommended" ? "recommended" : "all";
      const modeChanged = nextMode !== widgetFeedModeRef.current;
      widgetFeedModeRef.current = nextMode;
      setWidgetFeedMode(nextMode);
      if (!isInitialBoot && modeChanged) {
        setPageIndex(0);
        void fetchWidgetItems(nextMode, true);
      }
    },
    [fetchWidgetItems]
  );

  // Ensure widget marker & transparent background, subscribe to system scheme & resize
  useEffect(() => {
    mountedRef.current = true;
    document.documentElement.dataset.windowKind = "widget";
    document.documentElement.style.backgroundColor = "transparent";

    const mq = window.matchMedia("(prefers-color-scheme: dark)");
    const onSchemeChange = (e: MediaQueryListEvent) => setSystemDark(e.matches);
    mq.addEventListener("change", onSchemeChange);

    const onWindowResize = () => setWindowHeight(window.innerHeight);
    window.addEventListener("resize", onWindowResize);

    return () => {
      mountedRef.current = false;
      mq.removeEventListener("change", onSchemeChange);
      window.removeEventListener("resize", onWindowResize);
      if (dragRafRef.current !== null) {
        cancelAnimationFrame(dragRafRef.current);
        dragRafRef.current = null;
      }
      if (suppressClickTimerRef.current !== null) {
        window.clearTimeout(suppressClickTimerRef.current);
        suppressClickTimerRef.current = null;
      }
      if (resizeRafRef.current !== null) {
        cancelAnimationFrame(resizeRafRef.current);
        resizeRafRef.current = null;
      }
    };
  }, []);

  // Boot load & live IPC event subscriptions
  useEffect(() => {
    let active = true;
    const unlisteners: Array<() => void> = [];

    const register = (fn: () => void) => {
      if (!active) fn();
      else unlisteners.push(fn);
    };

    void getUiAppearance()
      .then((prefs) => {
        if (!active) return;
        applyPrefs(prefs, true);
        void fetchWidgetItems(
          prefs.widget_feed_mode === "recommended" ? "recommended" : "all"
        );
      })
      .catch(() => {
        if (active) void fetchWidgetItems("all");
      });

    void onUiPrefsUpdated((prefs) => {
      if (active) applyPrefs(prefs);
    }).then(register);

    void onSyncProgress((ev) => {
      if (
        active &&
        (ev.stage === "同步完成" ||
          ev.stage === "done" ||
          ev.stage === "rss_fetched" ||
          ((ev.stage === "select_pool" || ev.stage === "rerank" || ev.stage === "translate") &&
            ev.total > 0 &&
            ev.completed >= ev.total))
      ) {
        rssSourceTitlesRef.current = null;
        void fetchWidgetItems();
      }
    }).then(register);

    void onActiveSearchProgress((ev) => {
      if (
        active &&
        (ev.stage === "同步完成" ||
          ev.stage === "done" ||
          ev.stage === "completed" ||
          ((ev.stage === "select_pool" || ev.stage === "rerank" || ev.stage === "translate") &&
            ev.total > 0 &&
            ev.completed >= ev.total))
      ) {
        void fetchWidgetItems();
      }
    }).then(register);

    void onFeedTitlesTranslated(() => {
      if (active) void fetchWidgetItems();
    }).then(register);

    void onRssFeedCleared(() => {
      if (!active) return;
      dismissedIdsRef.current.clear();
      rssSourceTitlesRef.current = null;
      setPageIndex(0);
      void fetchWidgetItems(undefined, true);
    }).then(register);

    void onGuiFeedReadState(({ item_id, read_state }) => {
      if (!active) return;
      setItems((prev) =>
        prev.map((it) => (it.id === item_id ? { ...it, read_state } : it))
      );
    }).then(register);

    const dateTimer = window.setInterval(() => {
      if (getTodayLocalDate() !== lastLoadedDateRef.current) {
        void fetchWidgetItems();
      }
    }, DATE_CHECK_INTERVAL_MS);

    return () => {
      active = false;
      window.clearInterval(dateTimer);
      for (const fn of unlisteners) {
        try {
          fn();
        } catch {
          // Ignore unlisten errors
        }
      }
    };
  }, [applyPrefs, fetchWidgetItems]);

  // Clamp pageIndex whenever totalPages shrinks
  useEffect(() => {
    setPageIndex((prev) => (prev >= totalPages ? totalPages - 1 : prev));
  }, [totalPages]);

  // Configurable auto pagination (paused while hovered, dragging, or resizing)
  useEffect(() => {
    if (hovered || dragging || resizing || (totalPages <= 1 && !hasPendingFlush)) return;
    const intervalMs = Math.max(2, pageIntervalSecs) * 1000;
    const timer = window.setInterval(() => {
      advancePage(1);
    }, intervalMs);
    return () => window.clearInterval(timer);
  }, [hovered, dragging, resizing, totalPages, hasPendingFlush, pageIntervalSecs, advancePage]);

  const enqueueMove = useCallback((dragSeq: number, dx: number, dy: number, persist: boolean) => {
    const next = resizeQueueRef.current.then(() =>
      moveDesktopWidget({ drag_seq: dragSeq, dx, dy, persist }).then(
        () => undefined,
        () => undefined
      )
    );
    resizeQueueRef.current = next;
  }, []);

  const finalizeActiveDrag = useCallback(
    (pointerId?: number) => {
      const state = dragStateRef.current;
      if (!state || (pointerId !== undefined && state.pointerId !== pointerId)) return;
      const card = cardRef.current;
      if (card && card.hasPointerCapture(state.pointerId)) {
        try {
          card.releasePointerCapture(state.pointerId);
        } catch {
          // Ignore if pointer capture was already released
        }
      }
      if (dragRafRef.current !== null) {
        cancelAnimationFrame(dragRafRef.current);
        dragRafRef.current = null;
      }
      const { moved, dragSeq, latestDx, latestDy } = state;
      dragStateRef.current = null;
      if (moved) {
        setDragging(false);
        enqueueMove(dragSeq, latestDx, latestDy, true);
        if (suppressClickTimerRef.current !== null) {
          window.clearTimeout(suppressClickTimerRef.current);
        }
        suppressClickTimerRef.current = window.setTimeout(() => {
          suppressClickRef.current = false;
          suppressClickTimerRef.current = null;
        }, 0);
      }
    },
    [enqueueMove]
  );

  // Window-level pointer listeners so starting a drag 1px from any edge never drops tracking
  useEffect(() => {
    const onWindowPointerMove = (e: PointerEvent) => {
      const state = dragStateRef.current;
      if (!state || state.pointerId !== e.pointerId) return;
      if ((e.buttons & 1) === 0) {
        finalizeActiveDrag(e.pointerId);
        return;
      }
      const dx = Math.round(e.screenX - state.startScreenX);
      const dy = Math.round(e.screenY - state.startScreenY);
      if (!state.moved) {
        if (Math.hypot(dx, dy) < DRAG_THRESHOLD_PX) return;
        state.moved = true;
        suppressClickRef.current = true;
        const card = cardRef.current;
        if (card && !card.hasPointerCapture(e.pointerId)) {
          try {
            card.setPointerCapture(e.pointerId);
          } catch {
            // Continue tracking via window listener if pointer left viewport before capture
          }
        }
        setDragging(true);
      }
      state.latestDx = dx;
      state.latestDy = dy;
      if (dragRafRef.current === null) {
        dragRafRef.current = requestAnimationFrame(() => {
          dragRafRef.current = null;
          const active = dragStateRef.current;
          if (!active || !active.moved) return;
          enqueueMove(active.dragSeq, active.latestDx, active.latestDy, false);
        });
      }
    };

    const onWindowPointerEnd = (e: PointerEvent) => {
      finalizeActiveDrag(e.pointerId);
    };

    const onWindowBlur = () => {
      finalizeActiveDrag();
    };

    window.addEventListener("pointermove", onWindowPointerMove);
    window.addEventListener("pointerup", onWindowPointerEnd);
    window.addEventListener("pointercancel", onWindowPointerEnd);
    window.addEventListener("blur", onWindowBlur);
    return () => {
      window.removeEventListener("pointermove", onWindowPointerMove);
      window.removeEventListener("pointerup", onWindowPointerEnd);
      window.removeEventListener("pointercancel", onWindowPointerEnd);
      window.removeEventListener("blur", onWindowBlur);
    };
  }, [enqueueMove, finalizeActiveDrag]);

  const handleCardPointerDown = useCallback((e: React.PointerEvent<HTMLDivElement>) => {
    if (e.button !== 0 || e.ctrlKey || resizeStateRef.current) return;
    if (suppressClickTimerRef.current !== null) {
      window.clearTimeout(suppressClickTimerRef.current);
      suppressClickTimerRef.current = null;
    }
    suppressClickRef.current = false;
    const nextSeq = (dragSeqCounterRef.current % 2_000_000_000) + 1;
    dragSeqCounterRef.current = nextSeq;
    dragStateRef.current = {
      pointerId: e.pointerId,
      dragSeq: nextSeq,
      startScreenX: e.screenX,
      startScreenY: e.screenY,
      latestDx: 0,
      latestDy: 0,
      moved: false,
    };
  }, []);

  const handleCardClickCapture = useCallback((e: React.MouseEvent<HTMLDivElement>) => {
    if (!suppressClickRef.current) return;
    suppressClickRef.current = false;
    if (suppressClickTimerRef.current !== null) {
      window.clearTimeout(suppressClickTimerRef.current);
      suppressClickTimerRef.current = null;
    }
    e.preventDefault();
    e.stopPropagation();
  }, []);

  const handleWheel = useCallback(
    (e: React.WheelEvent<HTMLDivElement>) => {
      if (totalPages <= 1 && !hasPendingFlush) return;
      wheelAccumRef.current += e.deltaY;
      if (Math.abs(wheelAccumRef.current) < WHEEL_THRESHOLD) return;
      const now = Date.now();
      if (now - wheelLastFlipRef.current < WHEEL_COOLDOWN_MS) {
        wheelAccumRef.current = 0;
        return;
      }
      const delta: 1 | -1 = wheelAccumRef.current > 0 ? 1 : -1;
      wheelAccumRef.current = 0;
      wheelLastFlipRef.current = now;
      advancePage(delta);
    },
    [totalPages, hasPendingFlush, advancePage]
  );

  const markEntryClickedInWidget = useCallback((entry: WidgetEntry) => {
    dismissedIdsRef.current.add(entry.id);
    if (!pendingFlushIdsRef.current.has(entry.id)) {
      pendingFlushIdsRef.current.add(entry.id);
      setHasPendingFlush(true);
    }
    if (!entry.clickedInWidget) {
      setItems((prev) =>
        prev.map((it) => (it.id === entry.id ? { ...it, clickedInWidget: true } : it))
      );
    }
  }, []);

  const handleItemClick = useCallback(
    (e: React.MouseEvent<HTMLButtonElement>, entry: WidgetEntry) => {
      if (suppressClickRef.current) return;
      if (e.ctrlKey || e.button !== 0) {
        e.preventDefault();
        return;
      }
      if (entry.url) {
        void openExternalPath({ target: entry.url });
      }
      const alreadyClicked = entry.clickedInWidget;
      markEntryClickedInWidget(entry);
      if (!alreadyClicked) {
        void recordWidgetClick(entry.id);
      }
    },
    [markEntryClickedInWidget]
  );

  const handleItemContextMenu = useCallback(
    (e: React.MouseEvent<HTMLButtonElement>, entry: WidgetEntry) => {
      e.preventDefault();
      e.stopPropagation();
      dragStateRef.current = null;
      markEntryClickedInWidget(entry);
      void openWidgetItemInMain(entry.id);
    },
    [markEntryClickedInWidget]
  );

  const enqueueResize = useCallback((width: number, height: number, persist: boolean) => {
    const next = resizeQueueRef.current.then(() =>
      resizeDesktopWidget({ width, height, persist }).then(
        () => undefined,
        () => undefined
      )
    );
    resizeQueueRef.current = next;
  }, []);

  const handleResizePointerDown = useCallback((e: React.PointerEvent<HTMLDivElement>) => {
    if (e.button !== 0) return;
    e.stopPropagation();
    e.currentTarget.setPointerCapture(e.pointerId);
    resizeStateRef.current = {
      pointerId: e.pointerId,
      startScreenX: e.screenX,
      startScreenY: e.screenY,
      startW: window.innerWidth,
      startH: window.innerHeight,
      latestW: window.innerWidth,
      latestH: window.innerHeight,
    };
    setResizing(true);
  }, []);

  const handleResizePointerMove = useCallback(
    (e: React.PointerEvent<HTMLDivElement>) => {
      const state = resizeStateRef.current;
      if (!state || state.pointerId !== e.pointerId) return;
      e.stopPropagation();
      const dx = e.screenX - state.startScreenX;
      const dy = e.screenY - state.startScreenY;
      state.latestW = Math.max(metrics.minWidth, Math.round(state.startW + dx));
      state.latestH = Math.max(metrics.minHeight, Math.round(state.startH + dy));
      if (resizeRafRef.current === null) {
        resizeRafRef.current = requestAnimationFrame(() => {
          resizeRafRef.current = null;
          const active = resizeStateRef.current;
          if (!active) return;
          enqueueResize(active.latestW, active.latestH, false);
        });
      }
    },
    [metrics.minWidth, metrics.minHeight, enqueueResize]
  );

  const finishResize = useCallback(
    (e: React.PointerEvent<HTMLDivElement>) => {
      const state = resizeStateRef.current;
      if (!state || state.pointerId !== e.pointerId) return;
      e.stopPropagation();
      if (e.currentTarget.hasPointerCapture(e.pointerId)) {
        e.currentTarget.releasePointerCapture(e.pointerId);
      }
      if (resizeRafRef.current !== null) {
        cancelAnimationFrame(resizeRafRef.current);
        resizeRafRef.current = null;
      }
      const finalW = state.latestW;
      const finalH = state.latestH;
      resizeStateRef.current = null;
      setResizing(false);
      enqueueResize(finalW, finalH, true);
    },
    [enqueueResize]
  );

  const {
    cardBg,
    cardBorder,
    dividerColor,
    titleColor,
    readTitleColor,
    metaColor,
    readDotColor,
    rowHoverBg,
  } = widgetPalette;
  const gripStroke = hovered ? widgetPalette.gripHoverStroke : widgetPalette.gripStroke;

  return (
    <div
      ref={cardRef}
      className="relative flex h-full w-full flex-col overflow-hidden rounded-[24px] border select-none"
      style={{
        backgroundColor: cardBg,
        borderColor: cardBorder,
        fontFamily: fontStack,
        color: titleColor,
        cursor: dragging ? "grabbing" : undefined,
        WebkitBackdropFilter: "blur(20px)",
        backdropFilter: "blur(20px)",
      }}
      onPointerDown={handleCardPointerDown}
      onClickCapture={handleCardClickCapture}
      onContextMenu={(e) => e.preventDefault()}
      onDragStart={(e) => e.preventDefault()}
      onMouseEnter={() => setHovered(true)}
      onMouseLeave={() => setHovered(false)}
    >
      {/* RSS / Recommended list without header (wheel flips page) */}
      <div
        ref={listViewportRef}
        className="relative flex min-h-0 flex-1 flex-col overflow-hidden"
        style={{ paddingTop: metrics.topInset }}
        onWheel={handleWheel}
      >
        {/* Offscreen exact-width height probes (excluded from AX tree and hit testing) */}
        <div
          aria-hidden="true"
          className="pointer-events-none invisible absolute top-0 right-0 left-0 -z-10 flex flex-col overflow-hidden"
        >
          <div
            ref={measureOneLineRef}
            className="flex w-full shrink-0 items-start gap-2 px-4 text-left"
            style={{ paddingTop: ROW_PADDING_Y_PX, paddingBottom: ROW_PADDING_Y_PX }}
          >
            <span
              className="h-[6px] w-[6px] shrink-0 rounded-full"
              style={{ marginTop: dotMarginTop }}
            />
            <div className="flex min-w-0 flex-1 flex-col gap-[1px] overflow-hidden">
              <div
                className="font-medium break-words"
                style={{
                  fontSize: widgetFontSize,
                  lineHeight: 1.35,
                  display: "-webkit-box",
                  WebkitLineClamp: 1,
                  WebkitBoxOrient: "vertical",
                  overflow: "hidden",
                }}
              >
                {t("widget.probeLine")}
              </div>
              <div
                className="truncate"
                style={{ fontSize: sourceFontSize, lineHeight: 1.2 }}
              >
                RSS
              </div>
            </div>
          </div>

          <div ref={measureRowsRef} className="flex w-full flex-col">
            {items.map((entry) => {
              const displayTitle = entry.translated_title || entry.title;
              return (
                <div
                  key={entry.id}
                  className="flex w-full shrink-0 items-start gap-2 px-4 text-left"
                  style={{ paddingTop: ROW_PADDING_Y_PX, paddingBottom: ROW_PADDING_Y_PX }}
                >
                  <span
                    className="h-[6px] w-[6px] shrink-0 rounded-full"
                    style={{ marginTop: dotMarginTop }}
                  />
                  <div className="flex min-w-0 flex-1 flex-col gap-[1px] overflow-hidden">
                    <div
                      className="font-medium break-words"
                      style={{
                        fontSize: widgetFontSize,
                        lineHeight: 1.35,
                        display: "-webkit-box",
                        WebkitLineClamp: 2,
                        WebkitBoxOrient: "vertical",
                        overflow: "hidden",
                      }}
                    >
                      {displayTitle}
                    </div>
                    <div
                      className="truncate"
                      style={{ fontSize: sourceFontSize, lineHeight: 1.2 }}
                    >
                      {resolveEntrySource(entry)}
                    </div>
                  </div>
                </div>
              );
            })}
          </div>
        </div>

        {visibleSlots.length === 0 ? (
          <div
            className="flex flex-1 flex-col items-center justify-center gap-3 px-5 text-center"
            style={{ fontSize: emptyFontSize, color: metaColor }}
          >
            <div>
              {loading
                ? t("common.loading")
                : widgetFeedMode === "recommended"
                  ? t("widget.emptyRecommended")
                  : t("widget.emptyAll")}
            </div>
            {!loading && (
              <div className="flex items-center gap-2">
                <button
                  type="button"
                  onMouseDown={(e) => e.stopPropagation()}
                  onClick={(e) => {
                    e.stopPropagation();
                    setSyncTriggered(true);
                    void triggerDailySync({ force: true })
                      .catch(() => undefined)
                      .finally(() => {
                        window.setTimeout(() => setSyncTriggered(false), 2500);
                      });
                  }}
                  className="inline-flex items-center gap-1 rounded-[6px] border px-2.5 py-1 text-[11.5px] font-medium transition-opacity hover:opacity-85"
                  style={{
                    borderColor: dividerColor,
                    color: titleColor,
                    backgroundColor: rowHoverBg,
                  }}
                >
                  <RefreshCw size={11} className={syncTriggered ? "animate-spin" : ""} />
                  <span>{syncTriggered ? t("widget.syncTriggered") : t("widget.syncNow")}</span>
                </button>
                <button
                  type="button"
                  onMouseDown={(e) => e.stopPropagation()}
                  onClick={(e) => {
                    e.stopPropagation();
                    if (isTauriRuntime()) void emit("widget-show-main");
                  }}
                  className="inline-flex items-center gap-1 rounded-[6px] border px-2.5 py-1 text-[11.5px] transition-opacity hover:opacity-85"
                  style={{
                    borderColor: dividerColor,
                    color: metaColor,
                  }}
                >
                  <ExternalLink size={11} />
                  <span>{t("widget.openMainWindow")}</span>
                </button>
              </div>
            )}
          </div>
        ) : (
          visibleSlots.map((slot, idx) => {
            const entry = items[slot.index];
            if (!entry) return null;
            const isUnread = entry.read_state === "unread" && !entry.clickedInWidget;
            const displayTitle = entry.translated_title || entry.title;
            const showDivider = idx < visibleSlots.length - 1;
            return (
              <button
                key={entry.id}
                type="button"
                title={t("widget.itemTooltip")}
                onClick={(e) => handleItemClick(e, entry)}
                onContextMenu={(e) => handleItemContextMenu(e, entry)}
                className="group flex w-full shrink-0 items-start gap-2 px-4 text-left transition-colors"
                style={{
                  paddingTop: ROW_PADDING_Y_PX,
                  paddingBottom: ROW_PADDING_Y_PX,
                  borderBottom: showDivider ? `1px solid ${dividerColor}` : "none",
                  backgroundColor: "transparent",
                  cursor: dragging ? "grabbing" : "pointer",
                }}
                onMouseEnter={(e) => {
                  e.currentTarget.style.backgroundColor = rowHoverBg;
                }}
                onMouseLeave={(e) => {
                  e.currentTarget.style.backgroundColor = "transparent";
                }}
              >
                <span
                  className="h-[6px] w-[6px] shrink-0 rounded-full"
                  style={{
                    marginTop: dotMarginTop,
                    backgroundColor: isUnread ? "#2F88FF" : readDotColor,
                  }}
                />
                <div className="flex min-w-0 flex-1 flex-col gap-[1px] overflow-hidden">
                  <div
                    className="font-medium break-words"
                    style={{
                      fontSize: widgetFontSize,
                      lineHeight: 1.35,
                      color: isUnread ? titleColor : readTitleColor,
                      display: "-webkit-box",
                      WebkitLineClamp: slot.lineClamp,
                      WebkitBoxOrient: "vertical",
                      overflow: "hidden",
                    }}
                  >
                    {displayTitle}
                  </div>
                  <div
                    className="truncate"
                    style={{
                      fontSize: sourceFontSize,
                      lineHeight: 1.2,
                      color: metaColor,
                    }}
                  >
                    {resolveEntrySource(entry)}
                  </div>
                </div>
              </button>
            );
          })
        )}
      </div>

      {/* Footer */}
      <footer
        className="flex shrink-0 items-center justify-between gap-2 pl-4 pr-6"
        style={{ height: metrics.footerHeight }}
      >
        <div className="flex min-w-0 items-center gap-1.5">
          <button
            type="button"
            onMouseDown={(e) => e.stopPropagation()}
            onClick={(e) => {
              e.stopPropagation();
              if (isTauriRuntime()) void emit("widget-show-main");
            }}
            title={t("widget.openMainTooltip")}
            className="shrink-0 font-semibold tracking-tight transition-opacity hover:opacity-80"
            style={{
              fontSize: Math.max(10.5, Math.round(widgetFontSize * 0.78 * 10) / 10),
              color: metaColor,
            }}
          >
            IdeaDig
          </button>
          {displayDate !== getTodayLocalDate() && items.length > 0 && (
            <span
              title={t("widget.fallbackDateTooltip", { date: displayDate })}
              className="rounded px-1 py-[1px] tabular-nums"
              style={{
                fontSize: Math.max(9.5, Math.round(widgetFontSize * 0.68 * 10) / 10),
                backgroundColor: rowHoverBg,
                color: metaColor,
              }}
            >
              {displayDate.slice(5).replace("-", "/")}
            </span>
          )}
        </div>
        <div className="flex shrink-0 items-center gap-1">
          {hovered && totalPages > 1 && (
            <>
              <button
                type="button"
                onMouseDown={(e) => e.stopPropagation()}
                onClick={(e) => {
                  e.stopPropagation();
                  advancePage(-1);
                }}
                aria-label={t("widget.prevPage")}
                title={t("widget.prevPage")}
                className="rounded p-0.5 transition-opacity hover:opacity-80"
                style={{ color: metaColor }}
              >
                <ChevronLeft size={12} />
              </button>
              <button
                type="button"
                onMouseDown={(e) => e.stopPropagation()}
                onClick={(e) => {
                  e.stopPropagation();
                  advancePage(1);
                }}
                aria-label={t("widget.nextPage")}
                title={t("widget.nextPage")}
                className="rounded p-0.5 transition-opacity hover:opacity-80"
                style={{ color: metaColor }}
              >
                <ChevronRight size={12} />
              </button>
            </>
          )}
          {hovered && (
            <button
              type="button"
              onMouseDown={(e) => e.stopPropagation()}
              onClick={(e) => {
                e.stopPropagation();
                void fetchWidgetItems(widgetFeedModeRef.current, false);
              }}
              aria-label={t("widget.refreshList")}
              title={t("widget.refreshTooltip")}
              className="rounded p-0.5 transition-opacity hover:opacity-80"
              style={{ color: metaColor }}
            >
              <RefreshCw size={11} />
            </button>
          )}
          <span
            className="truncate tabular-nums pointer-events-none"
            style={{
              fontSize: Math.max(10.5, Math.round(widgetFontSize * 0.78 * 10) / 10),
              color: metaColor,
            }}
          >
            {totalPages > 1 ? `${safePageIndex + 1}/${totalPages} · ` : ""}
            {t("widget.updatedAt", {
              time: lastUpdatedLabel.split(" ")[1] ?? lastUpdatedLabel,
            })}
          </span>
        </div>
      </footer>

      {/* Bottom-right 18x18 resize grip (fixed top-left anchor) */}
      <div
        role="separator"
        aria-label={t("widget.resizeLabel")}
        className="absolute right-[3px] bottom-[3px] flex h-[18px] w-[18px] items-end justify-end p-[2px]"
        style={{ cursor: "nwse-resize" }}
        onMouseDown={(e) => e.stopPropagation()}
        onPointerDown={handleResizePointerDown}
        onPointerMove={handleResizePointerMove}
        onPointerUp={finishResize}
        onPointerCancel={finishResize}
      >
        <svg
          width="12"
          height="12"
          viewBox="0 0 12 12"
          fill="none"
          className="pointer-events-none transition-opacity"
        >
          <path
            d="M10.5 3.5C10.5 7.366 7.366 10.5 3.5 10.5"
            stroke={gripStroke}
            strokeWidth="1.2"
            strokeLinecap="round"
          />
          <path
            d="M10.5 7C10.5 8.933 8.933 10.5 7 10.5"
            stroke={gripStroke}
            strokeWidth="1.2"
            strokeLinecap="round"
          />
        </svg>
      </div>
    </div>
  );
}

import type {
  DeleteRssSourceResult,
  ImportOpmlRequest,
  ImportOpmlResult,
  ListRssSourcesRequest,
  RssOverrideDto,
  RssOverviewDto,
  RssSourceDto,
  RssSourceFilterDto,
  RssSourcePageDto,
  RssSourceReasonDto,
  RssSourceStatusDto,
  RssTagDto,
  SetRssSourceOverrideRequest,
  SetRssSourceOverrideResult,
  SetRssTagRuleRequest,
} from "../../lib/types";

export const RSS_PAGE_SIZE = 50;
export const DEFAULT_RSS_SEARCH_DEBOUNCE_MS = 250;

const DIMENSION_ORDER: readonly string[] = [
  "合集",
  "优先级",
  "主题",
  "平台",
  "类型",
  "语言",
  "来源",
  "自定义",
  "其他",
];

const KNOWN_DIMENSIONS = new Set(DIMENSION_ORDER.slice(0, -1));
const OTHER_DIMENSION = DIMENSION_ORDER[DIMENSION_ORDER.length - 1];

const DIMENSION_LABEL_KEYS: Readonly<Record<string, string>> = {
  合集: "settingsSub.rss.dim.bundle",
  优先级: "settingsSub.rss.dim.priority",
  主题: "settingsSub.rss.dim.topic",
  平台: "settingsSub.rss.dim.platform",
  类型: "settingsSub.rss.dim.type",
  语言: "settingsSub.rss.dim.language",
  来源: "settingsSub.rss.dim.origin",
  自定义: "settingsSub.rss.dim.custom",
  其他: "settingsSub.rss.dim.other",
};

const TAG_LABEL_KEYS: Readonly<Record<string, string>> = {
  "合集/精选入门包": "settingsSub.rss.tag.bundleStarter",
  "优先级/高优先级": "settingsSub.rss.tag.priorityHigh",
  "优先级/中优先级": "settingsSub.rss.tag.priorityMedium",
  "优先级/普通优先级": "settingsSub.rss.tag.priorityNormal",
  "主题/人工智能": "settingsSub.rss.tag.topicAi",
  "主题/编程技术": "settingsSub.rss.tag.topicProgramming",
  "主题/产品设计": "settingsSub.rss.tag.topicProductDesign",
  "主题/商业科技": "settingsSub.rss.tag.topicBusinessTech",
  "主题/财经经济": "settingsSub.rss.tag.topicFinance",
  "主题/效率成长": "settingsSub.rss.tag.topicProductivity",
  "主题/媒体资讯": "settingsSub.rss.tag.topicNews",
  "主题/生活文化": "settingsSub.rss.tag.topicCulture",
  "主题/体育": "settingsSub.rss.tag.topicSports",
  "平台/网站与独立播客": "settingsSub.rss.tag.platformWeb",
  "平台/微信公众号": "settingsSub.rss.tag.platformWechat",
  "平台/X / Twitter": "settingsSub.rss.tag.platformX",
  "平台/YouTube": "settingsSub.rss.tag.platformYoutube",
  "平台/B 站": "settingsSub.rss.tag.platformBilibili",
  "平台/小宇宙": "settingsSub.rss.tag.platformXiaoyuzhou",
  "类型/文章": "settingsSub.rss.tag.typeArticles",
  "类型/播客": "settingsSub.rss.tag.typePodcasts",
  "类型/视频": "settingsSub.rss.tag.typeVideos",
  "语言/中文": "settingsSub.rss.tag.langZh",
  "语言/英文": "settingsSub.rss.tag.langEn",
  "来源/用户上传": "settingsSub.rss.tag.originUserUploaded",
};

export interface RssSourcesPorts {
  getOverview(): Promise<RssOverviewDto>;
  listSources(req: ListRssSourcesRequest): Promise<RssSourcePageDto>;
  setTagRule(req: SetRssTagRuleRequest): Promise<void>;
  setOverride(req: SetRssSourceOverrideRequest): Promise<SetRssSourceOverrideResult>;
  setRoute(id: string, route: string | null): Promise<void>;
  deleteSource(id: string): Promise<DeleteRssSourceResult>;
  importOpml(req: ImportOpmlRequest): Promise<ImportOpmlResult>;
}

export interface RssSourcesSnapshot {
  overview: RssOverviewDto | null;
  page: RssSourcePageDto | null;
  filter: RssSourceFilterDto;
  pageIndex: number;
  loading: boolean;
  mutating: boolean;
  error: string | null;
}

export interface RssSourcesController {
  load(): Promise<void>;
  setQuery(query: string): void;
  toggleTag(tag: string): Promise<void>;
  setStatus(status: RssSourceStatusDto | null): Promise<void>;
  clearFilters(): Promise<void>;
  setPage(pageIndex: number): Promise<void>;
  setTagRule(req: SetRssTagRuleRequest): Promise<boolean>;
  setOverride(req: SetRssSourceOverrideRequest): Promise<SetRssSourceOverrideResult | null>;
  setRoute(id: string, route: string | null): Promise<boolean>;
  deleteSource(id: string): Promise<DeleteRssSourceResult | null>;
  importOpml(req: ImportOpmlRequest): Promise<ImportOpmlResult | null>;
  getSnapshot(): RssSourcesSnapshot;
  subscribe(listener: () => void): () => void;
  dispose(): void;
}

export function groupTags(tags: RssTagDto[]): { dimension: string; tags: RssTagDto[] }[] {
  const buckets = new Map<string, RssTagDto[]>();
  for (const tag of tags) {
    const slashIdx = tag.tag.indexOf("/");
    const prefix = slashIdx >= 0 ? tag.tag.slice(0, slashIdx) : "";
    const dim = KNOWN_DIMENSIONS.has(prefix) ? prefix : OTHER_DIMENSION;
    const list = buckets.get(dim) ?? [];
    list.push(tag);
    buckets.set(dim, list);
  }
  const result: { dimension: string; tags: RssTagDto[] }[] = [];
  for (const dimension of DIMENSION_ORDER) {
    const list = buckets.get(dimension);
    if (list && list.length > 0) {
      result.push({ dimension, tags: list });
    }
  }
  return result;
}

export function deleteActionOf(s: RssSourceDto): "delete" | "revert" | null {
  if (s.is_builtin && !s.is_user_uploaded) return null;
  if (s.is_builtin && s.is_user_uploaded) return "revert";
  return "delete";
}

export function overrideSelectionOf(reason: RssSourceReasonDto): RssOverrideDto | null {
  switch (reason) {
    case "single_block":
      return "block";
    case "single_allow":
      return "allow";
    case "blocked_tag":
    case "enabled_tag":
    case "default_silent":
      return "follow";
    case "upload_allow":
      return null;
  }
}

export function dimensionLabelKey(dimension: string): string | null {
  return DIMENSION_LABEL_KEYS[dimension] ?? null;
}

export function tagLabelKey(tag: string): string | null {
  return TAG_LABEL_KEYS[tag] ?? null;
}

export function createRssSourcesController(
  ports: RssSourcesPorts,
  opts?: { searchDebounceMs?: number }
): RssSourcesController {
  const searchDebounceMs = opts?.searchDebounceMs ?? DEFAULT_RSS_SEARCH_DEBOUNCE_MS;
  const listeners = new Set<() => void>();

  let disposed = false;
  let searchTimer: ReturnType<typeof setTimeout> | null = null;
  let listSeq = 0;
  let overviewSeq = 0;
  let activeLoads = 0;
  let activeMutations = 0;
  let mutationChain: Promise<void> = Promise.resolve();

  let overview: RssOverviewDto | null = null;
  let page: RssSourcePageDto | null = null;
  let filter: RssSourceFilterDto = { query: null, tags: [], status: null };
  let pageIndex = 0;
  let error: string | null = null;

  let snapshot: RssSourcesSnapshot = {
    overview,
    page,
    filter,
    pageIndex,
    loading: false,
    mutating: false,
    error,
  };

  function emit(): void {
    snapshot = {
      overview,
      page,
      filter,
      pageIndex,
      loading: activeLoads > 0 || searchTimer !== null,
      mutating: activeMutations > 0,
      error,
    };
    for (const listener of [...listeners]) {
      listener();
    }
  }

  function clearSearchTimer(): void {
    if (searchTimer !== null) {
      clearTimeout(searchTimer);
      searchTimer = null;
    }
  }

  function buildRequestFilter(): RssSourceFilterDto {
    const trimmed = filter.query?.trim() ?? "";
    return {
      query: trimmed.length > 0 ? trimmed : null,
      tags: [...filter.tags],
      status: filter.status ?? null,
    };
  }

  async function fetchOverview(fetchOpts?: { preserveError?: boolean }): Promise<void> {
    const seq = ++overviewSeq;
    try {
      const next = await ports.getOverview();
      if (disposed || seq !== overviewSeq) return;
      overview = next;
      emit();
    } catch (err) {
      if (disposed || seq !== overviewSeq) return;
      if (!fetchOpts?.preserveError) error = String(err);
      emit();
    }
  }

  async function fetchPage(fetchOpts?: { preserveError?: boolean; clampEmpty?: boolean }): Promise<void> {
    const seq = ++listSeq;
    const requestedIndex = pageIndex;
    activeLoads += 1;
    emit();
    try {
      const next = await ports.listSources({
        filter: buildRequestFilter(),
        offset: requestedIndex * RSS_PAGE_SIZE,
        limit: RSS_PAGE_SIZE,
      });
      if (disposed || seq !== listSeq) return;
      if (fetchOpts?.clampEmpty && next.items.length === 0 && requestedIndex > 0) {
        if (next.total === 0) {
          pageIndex = 0;
        } else {
          pageIndex = Math.floor((next.total - 1) / RSS_PAGE_SIZE);
          await fetchPage({ preserveError: fetchOpts.preserveError, clampEmpty: false });
          return;
        }
      }
      page = next;
    } catch (err) {
      if (disposed || seq !== listSeq) return;
      if (!fetchOpts?.preserveError) error = String(err);
    } finally {
      activeLoads = Math.max(0, activeLoads - 1);
      if (!disposed) emit();
    }
  }

  async function reloadAll(fetchOpts?: { preserveError?: boolean }): Promise<void> {
    clearSearchTimer();
    if (!fetchOpts?.preserveError) {
      error = null;
    }
    await Promise.all([
      fetchOverview(fetchOpts),
      fetchPage({ preserveError: fetchOpts?.preserveError, clampEmpty: true }),
    ]);
  }

  function fetchPageFresh(): Promise<void> {
    error = null;
    return fetchPage();
  }

  function runMutation<T>(fn: () => Promise<T>, reloadOnError = false): Promise<T | null> {
    activeMutations += 1;
    if (!disposed) emit();

    const task = mutationChain.then(async (): Promise<T | null> => {
      try {
        const result = await fn();
        if (!disposed) {
          await reloadAll();
        }
        return result;
      } catch (err) {
        if (!disposed) {
          error = String(err);
          emit();
          if (reloadOnError) {
            await reloadAll({ preserveError: true });
          }
        }
        return null;
      } finally {
        activeMutations = Math.max(0, activeMutations - 1);
        if (!disposed) emit();
      }
    });

    mutationChain = task.then(
      () => undefined,
      () => undefined
    );
    return task;
  }

  return {
    load: () => reloadAll(),
    setQuery: (query) => {
      clearSearchTimer();
      filter = { ...filter, query: query.length > 0 ? query : null };
      pageIndex = 0;
      searchTimer = setTimeout(() => {
        searchTimer = null;
        if (!disposed) void fetchPageFresh();
      }, searchDebounceMs);
      if (!disposed) emit();
    },
    toggleTag: (tag) => {
      clearSearchTimer();
      const exists = filter.tags.includes(tag);
      filter = {
        ...filter,
        tags: exists ? filter.tags.filter((t) => t !== tag) : [...filter.tags, tag],
      };
      pageIndex = 0;
      return fetchPageFresh();
    },
    setStatus: (status) => {
      clearSearchTimer();
      filter = { ...filter, status };
      pageIndex = 0;
      return fetchPageFresh();
    },
    clearFilters: () => {
      clearSearchTimer();
      filter = { query: null, tags: [], status: null };
      pageIndex = 0;
      return fetchPageFresh();
    },
    setPage: (nextIndex) => {
      clearSearchTimer();
      pageIndex = Math.max(0, Math.floor(nextIndex));
      return fetchPageFresh();
    },
    setTagRule: async (req) =>
      (await runMutation(async () => {
        await ports.setTagRule(req);
        return true;
      })) !== null,
    setOverride: (req) =>
      runMutation(() => ports.setOverride(req), "filter" in req.target),
    setRoute: async (id, route) =>
      (await runMutation(async () => {
        await ports.setRoute(id, route);
        return true;
      })) !== null,
    deleteSource: (id) => runMutation(() => ports.deleteSource(id)),
    importOpml: (req) => runMutation(() => ports.importOpml(req)),
    getSnapshot: () => snapshot,
    subscribe: (listener) => {
      // Allow React StrictMode / Activity hide-show re-entry to re-attach cleanly.
      disposed = false;
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
    dispose: () => {
      if (disposed) return;
      disposed = true;
      clearSearchTimer();
      listSeq += 1;
      overviewSeq += 1;
      listeners.clear();
    },
  };
}

import { cli, Strategy } from '@jackwener/opencli/registry';
import { ArgumentError, AuthRequiredError, CommandExecutionError, EmptyResultError } from '@jackwener/opencli/errors';
import { log } from '@jackwener/opencli/logger';
import { stripHtml } from './text.js';
import { buildPinHtml, normalizeZhihuHtml } from './rich-html.js';

const MAX_LIMIT = 500;
const PAGE_LIMIT = 20;
const SUPPORTED_TYPES = new Set(['answer', 'article', 'pin']);

function validatePositiveInt(value, name) {
  const n = Number(value);
  if (!Number.isInteger(n) || n <= 0) {
    throw new ArgumentError(
      `zhihu collection --${name} must be a positive integer`,
      'Example: opencli zhihu collection 83283292 --limit 20',
    );
  }
  return Math.min(n, MAX_LIMIT);
}

function validateNonNegativeInt(value, name) {
  const n = Number(value);
  if (!Number.isInteger(n) || n < 0) {
    throw new ArgumentError(
      `zhihu collection --${name} must be a non-negative integer`,
      'Example: opencli zhihu collection 83283292 --offset 0',
    );
  }
  return n;
}

function unwrapEvaluateResult(payload) {
  if (payload && typeof payload === 'object' && !Array.isArray(payload) && 'session' in payload && 'data' in payload) {
    return payload.data;
  }
  return payload;
}

async function fetchCollectionPage(page, collectionId, offset, limit) {
  const url = `https://www.zhihu.com/api/v4/collections/${collectionId}/items?offset=${offset}&limit=${limit}`;
  const data = unwrapEvaluateResult(await page.evaluate(`
    (async () => {
      const r = await fetch(${JSON.stringify(url)}, { credentials: 'include' });
      if (!r.ok) return { __httpError: r.status };
      return await r.json();
    })()
  `));

  if (!data || data.__httpError) {
    const status = data?.__httpError;
    if (status === 401 || status === 403) {
      throw new AuthRequiredError('www.zhihu.com', 'Failed to fetch collection data from Zhihu. Please ensure you are logged in.');
    }
    throw new CommandExecutionError(
      status ? `Zhihu collection request failed (HTTP ${status})` : 'Zhihu collection request failed',
      'Try again later or rerun with -v for more detail',
    );
  }
  return data;
}

function itemKey(item) {
  const content = item?.content || {};
  return `${content.type || ''}:${content.id || content.url || JSON.stringify(content).slice(0, 80)}`;
}

function extractCreatedAt(item, content) {
  if (typeof item?.created === 'string' && item.created.trim()) {
    return item.created.trim();
  }
  const ts = Number(item?.created || content?.updated || content?.updated_time || content?.created || content?.created_time || 0);
  if (Number.isFinite(ts) && ts > 0) {
    const ms = ts > 1e12 ? ts : ts * 1000;
    const d = new Date(ms);
    if (!Number.isNaN(d.getTime())) {
      return d.toISOString();
    }
  }
  return '';
}

function mapCollectionItem(item, rank) {
  const content = item?.content || {};
  const type = String(content.type || '');
  if (!SUPPORTED_TYPES.has(type)) {
    return null;
  }

  let title = '';
  let contentHtml = '';
  let plainBody = '';
  let images = [];
  let url = '';
  let author = '';
  let votes = 0;

  if (type === 'answer') {
    const question = content.question || {};
    title = question.title || '';
    const normalized = normalizeZhihuHtml(content.content || '');
    contentHtml = normalized.html;
    images = normalized.images;
    plainBody = stripHtml(content.content || '');
    url = content.url || (question.id && content.id ? `https://www.zhihu.com/question/${question.id}/answer/${content.id}` : '');
    author = content.author?.name || '匿名用户';
    votes = content.voteup_count || 0;
  } else if (type === 'article') {
    title = content.title || '';
    const normalized = normalizeZhihuHtml(content.content || '');
    contentHtml = normalized.html;
    images = normalized.images;
    plainBody = stripHtml(content.content || '');
    url = content.url || (content.id ? `https://zhuanlan.zhihu.com/p/${content.id}` : '');
    author = content.author?.name || '匿名用户';
    votes = content.voteup_count || 0;
  } else if (type === 'pin') {
    const pin = buildPinHtml(content);
    contentHtml = pin.html;
    images = pin.images;
    plainBody = pin.plainText;
    const firstLine = plainBody.split('\n').map((s) => s.trim()).find(Boolean) || '';
    title = content.title || firstLine || '想法';
    url = content.url || (content.id ? `https://www.zhihu.com/pin/${content.id}` : '');
    author = content.author?.name || '匿名用户';
    votes = content.reaction_count || 0;
  }

  const cleanTitle = stripHtml(title).substring(0, 100);
  if (!cleanTitle.trim() || !String(url || '').trim() || String(url).includes('undefined')) {
    return null;
  }

  return {
    id: String(content.id || ''),
    rank,
    type,
    title: cleanTitle,
    author,
    votes,
    created_at: extractCreatedAt(item, content),
    excerpt: plainBody.substring(0, 150),
    content: contentHtml || plainBody,
    content_html: contentHtml,
    images,
    url,
  };
}

cli({
  site: 'zhihu',
  name: 'collection',
  access: 'read',
  description: '知乎收藏夹内容列表（保留富文本排版/图片/跳过不支持类型，上限 500 条）',
  domain: 'www.zhihu.com',
  strategy: Strategy.COOKIE,
  browser: true,
  args: [
    { name: 'id', positional: true, required: true, help: '收藏夹 ID (数字，可从收藏夹 URL 中获取)' },
    { name: 'offset', type: 'int', default: 0, help: '起始偏移量（用于分页）' },
    { name: 'limit', type: 'int', default: 20, help: '抓取数量（上限 500）' },
  ],
  columns: ['rank', 'type', 'title', 'author', 'votes', 'excerpt', 'url'],
  func: async (page, kwargs) => {
    const { id, offset = 0, limit = 20 } = kwargs;
    const collectionId = String(id);

    if (!/^\d+$/.test(collectionId)) {
      throw new ArgumentError('Collection ID must be numeric', 'Example: opencli zhihu collection 83283292');
    }

    const pageOffset = validateNonNegativeInt(offset, 'offset');
    const requestedLimit = validatePositiveInt(limit, 'limit');
    const knownSeen = new Set(
      Array.isArray(kwargs.seen_ids)
        ? kwargs.seen_ids.map((x) => String(x).trim()).filter(Boolean)
        : [],
    );

    await page.goto('https://www.zhihu.com');

    const collected = [];
    const seen = new Set();
    let skippedUnsupported = 0;
    let totals = 0;
    let exhausted = false;
    let consecutiveSeen = 0;
    let skippedKnown = 0;
    let earlyStopped = false;
    let nextOffset = pageOffset;
    const maxPages = Math.ceil(requestedLimit / PAGE_LIMIT) + 10;

    for (let pageIndex = 0; pageIndex < maxPages && collected.length < requestedLimit; pageIndex += 1) {
      const currentFetchLimit = PAGE_LIMIT;
      const data = await fetchCollectionPage(page, collectionId, nextOffset, currentFetchLimit);
      const items = Array.isArray(data.data) ? data.data : [];
      const paging = data.paging || {};
      totals = Number(paging.totals || totals || 0);

      for (const item of items) {
        const key = itemKey(item);
        if (seen.has(key)) continue;
        seen.add(key);

        const rawId = String(item?.content?.id || '').trim();
        if (rawId && knownSeen.has(rawId)) {
          skippedKnown += 1;
          consecutiveSeen += 1;
          if (consecutiveSeen >= 5) {
            earlyStopped = true;
            break;
          }
          continue;
        }

        const mapped = mapCollectionItem(item, pageOffset + collected.length + skippedKnown + 1);
        if (!mapped) {
          skippedUnsupported += 1;
          continue;
        }
        if (mapped.id && knownSeen.has(mapped.id)) {
          skippedKnown += 1;
          consecutiveSeen += 1;
          if (consecutiveSeen >= 5) {
            earlyStopped = true;
            break;
          }
          continue;
        }
        consecutiveSeen = 0;
        collected.push(mapped);
        if (collected.length >= requestedLimit) break;
      }

      if (earlyStopped) {
        break;
      }

      if (items.length === 0 || paging.is_end) {
        exhausted = true;
        break;
      }
      if (collected.length >= requestedLimit) break;
      if (typeof paging.next === 'string') {
        try {
          const nextUrl = new URL(paging.next);
          const parsedOffset = Number(nextUrl.searchParams.get('offset'));
          if (Number.isInteger(parsedOffset) && parsedOffset > nextOffset) {
            nextOffset = parsedOffset;
            continue;
          }
        } catch {}
      }
      if (items.length < currentFetchLimit) {
        exhausted = true;
        break;
      }
      const fallbackOffset = nextOffset + items.length;
      if (fallbackOffset <= nextOffset) break;
      nextOffset = fallbackOffset;
      if (totals && nextOffset >= totals) {
        exhausted = true;
        break;
      }
    }

    if (skippedUnsupported > 0) {
      log.warn(`zhihu collection ${collectionId}: skipped_unsupported=${skippedUnsupported}`);
    }

    if (collected.length === 0 && skippedUnsupported === 0 && skippedKnown === 0) {
      throw new EmptyResultError(
        'zhihu collection',
        `No items found for collection ${collectionId}. The collection may be empty, private, or the offset may be out of range.`,
      );
    }

    const remoteTotal = Number.isInteger(totals) && totals > 0
      ? totals
      : (!earlyStopped && exhausted ? collected.length + skippedUnsupported + skippedKnown : null);

    if (collected.length === 0) {
      return remoteTotal !== null ? { items: [], remote_total: remoteTotal } : [];
    }

    return collected.slice(0, requestedLimit).map((entry) => ({
      ...entry,
      ...(remoteTotal !== null ? { remote_total: remoteTotal } : {}),
    }));
  },
});

export const __test__ = {
  stripHtml,
  validatePositiveInt,
  validateNonNegativeInt,
  itemKey,
  mapCollectionItem,
};

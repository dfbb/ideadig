import { cli, Strategy } from '@jackwener/opencli/registry';
import { ArgumentError, AuthRequiredError, CommandExecutionError, EmptyResultError } from '@jackwener/opencli/errors';
import { getSelfUid, unwrapEvaluateResult } from './utils.js';

const DEFAULT_LIMIT = 20;
const MAX_LIMIT = 500;

function parseLimit(value) {
  const raw = value ?? DEFAULT_LIMIT;
  const number = Number(raw);
  if (!Number.isInteger(number) || number <= 0) {
    throw new ArgumentError('weibo favorites limit must be a positive integer');
  }
  return Math.min(number, MAX_LIMIT);
}

function stripHtml(html) {
  if (!html) return '';
  return String(html)
    .replace(/<br\s*\/?>/gi, '\n')
    .replace(/<[^>]+>/g, '')
    .replace(/&nbsp;/g, ' ')
    .replace(/&lt;/g, '<')
    .replace(/&gt;/g, '>')
    .replace(/&amp;/g, '&')
    .replace(/&quot;/g, '"')
    .replace(/&#39;/g, "'")
    .trim();
}

function mapFavoriteStatus(entry) {
  const status = entry?.status && typeof entry.status === 'object' ? entry.status : entry;
  if (!status || typeof status !== 'object') return null;

  const user = status.user || {};
  const idstr = String(status.idstr || status.id || '').trim();
  const mblogid = String(status.mblogid || status.bid || '').trim();
  const userId = String(user.idstr || user.id || '').trim();

  if (!idstr && !mblogid) return null;

  let url = '';
  if (userId && mblogid) {
    url = `https://weibo.com/${userId}/${mblogid}`;
  } else if (userId && idstr) {
    url = `https://weibo.com/${userId}/${idstr}`;
  } else if (mblogid) {
    url = `https://weibo.com/detail/${mblogid}`;
  } else {
    url = `https://weibo.com/detail/${idstr}`;
  }

  let text = status.text_raw ? String(status.text_raw).trim() : stripHtml(status.text || '');
  if (status.retweeted_status) {
    const rt = status.retweeted_status;
    const rtAuthor = rt.user?.screen_name || '';
    const rtText = rt.text_raw ? String(rt.text_raw).trim() : stripHtml(rt.text || '');
    if (rtText) {
      const prefix = rtAuthor ? `// @${rtAuthor}: ` : '// ';
      text = text ? `${text}\n${prefix}${rtText}` : `${prefix}${rtText}`;
    }
  }

  return {
    id: idstr || mblogid,
    mblogid,
    author: String(user.screen_name || ''),
    text,
    time: String(status.created_at || ''),
    source: stripHtml(status.source || ''),
    likes: String(status.attitudes_count ?? 0),
    comments: String(status.comments_count ?? 0),
    reposts: String(status.reposts_count ?? 0),
    url,
  };
}

cli({
  site: 'weibo',
  name: 'favorites',
  access: 'read',
  description: '我的微博收藏列表（AJAX 分页，上限 500 条）',
  domain: 'weibo.com',
  strategy: Strategy.COOKIE,
  browser: true,
  args: [
    { name: 'limit', type: 'int', default: 20, help: '数量（最多 500）' },
  ],
  columns: ['id', 'author', 'text', 'time', 'source', 'likes', 'comments', 'reposts', 'url'],
  func: async (page, kwargs) => {
    const limit = parseLimit(kwargs.limit);

    await page.goto('https://weibo.com');

    const uid = await getSelfUid(page);
    const collected = [];
    const seen = new Set();
    const maxPages = Math.ceil(limit / 10) + 10;

    for (let currentPage = 1; currentPage <= maxPages && collected.length < limit; currentPage += 1) {
      const apiPath = `/ajax/favorites/all_fav?uid=${encodeURIComponent(uid)}&page=${currentPage}`;
      const payload = unwrapEvaluateResult(await page.evaluate(`
        (async () => {
          const resp = await fetch(${JSON.stringify(apiPath)}, { credentials: 'include' });
          if (!resp.ok) return { __httpError: resp.status };
          return await resp.json();
        })()
      `));

      if (!payload || payload.__httpError) {
        const status = payload?.__httpError;
        if (status === 401 || status === 403) {
          throw new AuthRequiredError('weibo.com', 'Weibo favorites request unauthorized; please log in.');
        }
        if (collected.length === 0) {
          throw new CommandExecutionError(
            status ? `Weibo favorites AJAX request failed (HTTP ${status})` : 'Weibo favorites AJAX request failed',
          );
        }
        break;
      }

      const rawList = Array.isArray(payload.data)
        ? payload.data
        : Array.isArray(payload.data?.list)
          ? payload.data.list
          : Array.isArray(payload.favorites)
            ? payload.favorites
            : [];

      if (rawList.length === 0) break;

      let addedThisPage = 0;
      for (const entry of rawList) {
        const mapped = mapFavoriteStatus(entry);
        if (!mapped) continue;
        const key = mapped.id || mapped.url;
        if (seen.has(key)) continue;
        seen.add(key);
        collected.push(mapped);
        addedThisPage += 1;
        if (collected.length >= limit) break;
      }

      if (addedThisPage === 0) break;
    }

    if (collected.length === 0) {
      throw new EmptyResultError('weibo favorites', 'No favorites returned from Weibo favorites API');
    }

    return collected.slice(0, limit);
  },
});

export const __test__ = {
  parseLimit,
  stripHtml,
  mapFavoriteStatus,
};

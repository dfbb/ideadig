import { cli, Strategy } from '@jackwener/opencli/registry';
import { ArgumentError, AuthRequiredError, CommandExecutionError, EmptyResultError } from '@jackwener/opencli/errors';
import { getSelfUid, unwrapEvaluateResult } from './utils.js';
import { formatWeiboStatusMarkdown, hydrateWeiboLongTexts, stripHtml } from './format.js';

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

  const formatted = formatWeiboStatusMarkdown(status);

  return {
    id: idstr || mblogid,
    mblogid,
    author: String(user.screen_name || ''),
    text: formatted.markdown,
    content: formatted.markdown,
    images: formatted.images,
    retweeted_images: formatted.retweeted_images,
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
  description: '我的微博收藏列表（AJAX 分页，保留排版/长文/原图，上限 500 条）',
  domain: 'weibo.com',
  strategy: Strategy.COOKIE,
  browser: true,
  args: [
    { name: 'limit', type: 'int', default: 20, help: '数量（最多 500）' },
  ],
  columns: ['id', 'author', 'text', 'time', 'source', 'likes', 'comments', 'reposts', 'url'],
  func: async (page, kwargs) => {
    const limit = parseLimit(kwargs.limit);
    const knownSeen = new Set(
      Array.isArray(kwargs.seen_ids)
        ? kwargs.seen_ids.map((x) => String(x).trim()).filter(Boolean)
        : [],
    );

    await page.goto('https://weibo.com');

    const uid = await getSelfUid(page);
    const rawEntries = [];
    const seen = new Set();
    const maxPages = Math.ceil(limit / 10) + 10;
    let apiTotal = null;
    let exhausted = false;
    let consecutiveSeen = 0;
    let skippedKnown = 0;
    let earlyStopped = false;

    for (let currentPage = 1; currentPage <= maxPages && rawEntries.length < limit; currentPage += 1) {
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
        if (rawEntries.length === 0) {
          throw new CommandExecutionError(
            status ? `Weibo favorites AJAX request failed (HTTP ${status})` : 'Weibo favorites AJAX request failed',
          );
        }
        break;
      }

      if (apiTotal === null) {
        const rawTotal = payload.total_number ?? payload.data?.total_number ?? payload.data?.total;
        if (rawTotal !== null && rawTotal !== undefined && rawTotal !== '') {
          const candidateTotal = Number(rawTotal);
          if (Number.isInteger(candidateTotal) && candidateTotal >= 0) {
            apiTotal = candidateTotal;
          }
        }
      }

      const rawList = Array.isArray(payload.data)
        ? payload.data
        : Array.isArray(payload.data?.list)
          ? payload.data.list
          : Array.isArray(payload.favorites)
            ? payload.favorites
            : [];

      if (rawList.length === 0) {
        exhausted = true;
        break;
      }

      let addedThisPage = 0;
      let skippedKnownThisPage = 0;
      for (const entry of rawList) {
        const status = entry?.status && typeof entry.status === 'object' ? entry.status : entry;
        if (!status || typeof status !== 'object') continue;
        const idstr = String(status.idstr || status.id || '').trim();
        const mblogid = String(status.mblogid || status.bid || '').trim();
        const key = idstr || mblogid;
        if (!key || seen.has(key)) continue;
        seen.add(key);
        if ((idstr && knownSeen.has(idstr)) || (mblogid && knownSeen.has(mblogid))) {
          skippedKnown += 1;
          skippedKnownThisPage += 1;
          consecutiveSeen += 1;
          if (consecutiveSeen >= 5) {
            earlyStopped = true;
            break;
          }
          continue;
        }
        consecutiveSeen = 0;
        rawEntries.push(status);
        addedThisPage += 1;
        if (rawEntries.length >= limit) break;
      }

      if (earlyStopped) {
        break;
      }

      if (addedThisPage === 0 && skippedKnownThisPage === 0) {
        exhausted = true;
        break;
      }
    }

    const remoteTotal = apiTotal !== null
      ? Math.max(apiTotal, rawEntries.length + skippedKnown)
      : (!earlyStopped && exhausted ? rawEntries.length + skippedKnown : null);

    if (rawEntries.length === 0) {
      if (skippedKnown > 0) {
        return remoteTotal !== null ? { items: [], remote_total: remoteTotal } : [];
      }
      throw new EmptyResultError('weibo favorites', 'No favorites returned from Weibo favorites API');
    }

    const bounded = rawEntries.slice(0, limit);
    await hydrateWeiboLongTexts(page, bounded, 4);

    return bounded
      .map(mapFavoriteStatus)
      .filter(Boolean)
      .map((row) => (remoteTotal !== null ? { ...row, remote_total: remoteTotal } : row));
  },
});

export const __test__ = {
  parseLimit,
  stripHtml,
  mapFavoriteStatus,
};

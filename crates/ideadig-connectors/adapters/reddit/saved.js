import { ArgumentError, AuthRequiredError, CommandExecutionError } from '@jackwener/opencli/errors';
import { cli, Strategy } from '@jackwener/opencli/registry';
import { fetchRedditJson } from './api.js';

const DEFAULT_LIMIT = 25;
const MAX_LIMIT = 500;
const PAGE_SIZE = 100;

function parseLimit(value) {
  const raw = value ?? DEFAULT_LIMIT;
  const n = Number(raw);
  if (!Number.isInteger(n) || n <= 0) {
    throw new ArgumentError('reddit saved limit must be a positive integer');
  }
  return Math.min(n, MAX_LIMIT);
}

function mapSavedChild(child) {
  const d = child?.data;
  if (!d || typeof d !== 'object') return null;

  const id = String(d.id || d.name || '').trim();
  if (!id) return null;

  const rawPermalink = typeof d.permalink === 'string' && d.permalink.trim()
    ? d.permalink.trim()
    : `/comments/${id}`;
  const url = rawPermalink.startsWith('http://') || rawPermalink.startsWith('https://')
    ? rawPermalink
    : `https://www.reddit.com${rawPermalink.startsWith('/') ? rawPermalink : '/' + rawPermalink}`;

  const title = String(
    d.title || d.link_title || (typeof d.body === 'string' ? d.body.slice(0, 120) : '') || '',
  ).trim();
  const selftext = String(d.selftext || d.body || '');
  const subreddit = d.subreddit_name_prefixed || (d.subreddit ? `r/${d.subreddit}` : '');

  return {
    id,
    title,
    selftext,
    author: String(d.author || ''),
    subreddit,
    score: Number.isFinite(d.score) ? d.score : 0,
    comments: Number.isFinite(d.num_comments) ? d.num_comments : 0,
    created_utc: Number.isFinite(d.created_utc) ? d.created_utc : null,
    url,
  };
}

cli({
  site: 'reddit',
  name: 'saved',
  access: 'read',
  description: 'Browse your saved Reddit posts (paginated up to 500)',
  domain: 'reddit.com',
  strategy: Strategy.COOKIE,
  browser: true,
  args: [
    { name: 'limit', type: 'int', default: 25, help: 'Maximum saved items to fetch (capped at 500)' },
  ],
  columns: ['id', 'title', 'selftext', 'author', 'subreddit', 'score', 'comments', 'url'],
  func: async (page, kwargs) => {
    if (!page) {
      throw new CommandExecutionError('Browser session required');
    }

    const limit = parseLimit(kwargs.limit);
    const knownSeen = new Set(
      Array.isArray(kwargs.seen_ids)
        ? kwargs.seen_ids.map((x) => String(x).trim()).filter(Boolean)
        : [],
    );
    await page.goto('https://www.reddit.com');

    const me = await fetchRedditJson(page, '/api/me.json?raw_json=1');
    const username = me?.name || me?.data?.name;
    if (!username) {
      throw new AuthRequiredError('reddit.com', 'Not logged in — cannot determine username');
    }

    const collected = [];
    const seen = new Set();
    let after = null;
    let exhausted = false;
    let consecutiveSeen = 0;
    let skippedKnown = 0;
    let earlyStopped = false;
    const maxPages = Math.ceil(limit / PAGE_SIZE) + 5;

    for (let pageIndex = 0; pageIndex < maxPages && collected.length < limit; pageIndex += 1) {
      const remainingWanted = limit - collected.length;
      const batchLimit = Math.min(PAGE_SIZE, knownSeen.size > 0 ? Math.max(remainingWanted, 25) : remainingWanted);
      const afterQuery = after ? `&after=${encodeURIComponent(after)}` : '';
      const path = `/user/${encodeURIComponent(username)}/saved.json?limit=${batchLimit}${afterQuery}&raw_json=1`;
      const payload = await fetchRedditJson(page, path, `/user/${username}/saved.json`);
      const children = payload?.data?.children;

      if (!Array.isArray(children)) {
        throw new CommandExecutionError('Reddit saved listing returned malformed payload (missing data.children).');
      }

      if (children.length === 0) {
        exhausted = true;
        break;
      }

      for (const child of children) {
        const mapped = mapSavedChild(child);
        if (!mapped || seen.has(mapped.id)) continue;
        seen.add(mapped.id);
        if (knownSeen.has(mapped.id)) {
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
        if (collected.length >= limit) break;
      }

      if (earlyStopped) {
        break;
      }

      const nextAfter = payload?.data?.after || null;
      if (!nextAfter || nextAfter === after) {
        exhausted = true;
        break;
      }
      after = nextAfter;
    }

    const remoteTotal = !earlyStopped && exhausted ? collected.length + skippedKnown : null;
    if (collected.length === 0 && remoteTotal !== null) {
      return { items: [], remote_total: remoteTotal };
    }
    return collected
      .slice(0, limit)
      .map((row) => (remoteTotal !== null ? { ...row, remote_total: remoteTotal } : row));
  },
});

export const __test__ = {
  parseLimit,
  mapSavedChild,
};

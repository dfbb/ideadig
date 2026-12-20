/**
 * Weibo post — get a single post by ID, preserving layout, long text, images, and retweeted content.
 */
import { cli, Strategy } from '@jackwener/opencli/registry';
import { CommandExecutionError } from '@jackwener/opencli/errors';
import { requireObjectEvaluateResult, unwrapEvaluateResult } from './utils.js';
import {
  formatWeiboBody,
  formatWeiboStatusMarkdown,
  hydrateWeiboLongTexts,
  stripHtml,
} from './format.js';

cli({
  site: 'weibo',
  name: 'post',
  access: 'read',
  description: 'Get a single Weibo post with full long text, typography, images, and retweeted content',
  domain: 'weibo.com',
  strategy: Strategy.COOKIE,
  args: [
    { name: 'id', required: true, positional: true, help: 'Post ID (numeric idstr or mblogid from URL)' },
  ],
  columns: ['field', 'value'],
  func: async (page, kwargs) => {
    await page.goto('https://weibo.com');
    await page.wait(2);
    const id = String(kwargs.id);
    const status = requireObjectEvaluateResult(unwrapEvaluateResult(await page.evaluate(`
      (async () => {
        const id = ${JSON.stringify(id)};
        const resp = await fetch('/ajax/statuses/show?id=' + encodeURIComponent(id), { credentials: 'include' });
        if (!resp.ok) return { error: 'HTTP ' + resp.status };
        const s = await resp.json();
        if (!s || (!s.ok && !s.idstr && !s.id)) return { error: 'Post not found' };
        return s;
      })()
    `)), 'weibo post');

    if (status.error) {
      throw new CommandExecutionError(String(status.error));
    }

    await hydrateWeiboLongTexts(page, [status], 2);

    const formatted = formatWeiboStatusMarkdown(status);
    const u = status.user || {};
    const idstr = String(status.idstr || status.id || '');
    const mblogid = String(status.mblogid || status.bid || '');
    const userId = String(u.idstr || u.id || '');
    const canonicalUrl = userId && mblogid
      ? `https://weibo.com/${userId}/${mblogid}`
      : (mblogid ? `https://weibo.com/detail/${mblogid}` : `https://weibo.com/detail/${idstr}`);

    const allImages = [...formatted.images, ...formatted.retweeted_images];
    const rows = [
      { field: 'id', value: idstr },
      { field: 'mblogid', value: mblogid },
      { field: 'author', value: String(u.screen_name || '') },
      { field: 'markdown', value: formatted.markdown },
      { field: 'text', value: formatted.markdown },
      { field: 'created_at', value: String(status.created_at || '') },
      { field: 'source', value: stripHtml(status.source || '') },
      { field: 'reposts', value: String(status.reposts_count || 0) },
      { field: 'comments', value: String(status.comments_count || 0) },
      { field: 'likes', value: String(status.attitudes_count || 0) },
      { field: 'pic_count', value: String(status.pic_num || allImages.length) },
      { field: 'images', value: allImages },
      { field: 'url', value: canonicalUrl },
    ];

    if (status.retweeted_status && typeof status.retweeted_status === 'object') {
      const rt = status.retweeted_status;
      rows.push({ field: 'retweeted_from', value: String(rt.user?.screen_name || '[deleted]') });
      rows.push({ field: 'retweeted_text', value: formatWeiboBody(rt) });
    }

    return rows;
  },
});

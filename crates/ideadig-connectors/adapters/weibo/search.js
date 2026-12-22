/**
 * Weibo search — browser DOM extraction preserving paragraphs, line breaks, links, images, and retweets.
 */
import { cli, Strategy } from '@jackwener/opencli/registry';
import { CliError } from '@jackwener/opencli/errors';
import { requireArrayEvaluateResult, unwrapEvaluateResult } from './utils.js';
import { formatBlockquote, formatParagraphsWithHardBreaks, upgradeWeiboImageUrl } from './format.js';

function cleanTitleFromMarkdown(markdown) {
  const firstLine = String(markdown || '')
    .split('\n')
    .map((line) => line.replace(/\[([^\]]+)\]\([^)]+\)/g, '$1').replace(/!\[[^\]]*\]\([^)]+\)/g, '').replace(/^[>#*\s]+/, '').trim())
    .find((line) => line.length > 0) || '';
  return firstLine.length > 120 ? `${firstLine.slice(0, 120)}...` : firstLine;
}

cli({
  site: 'weibo',
  name: 'search',
  access: 'read',
  description: '搜索微博（保留换行/链接/原图/转发内容）',
  domain: 'weibo.com',
  browser: true,
  strategy: Strategy.COOKIE,
  args: [
    { name: 'keyword', required: true, positional: true, help: 'Search keyword' },
    { name: 'limit', type: 'int', default: 10, help: 'Number of results (max 50)' },
    { name: 'timescope', type: 'string', default: '', help: 'Optional Weibo timescope (e.g. custom:YYYY-MM-DD:YYYY-MM-DD)' },
  ],
  columns: ['rank', 'id', 'title', 'author', 'time', 'url'],
  func: async (page, kwargs) => {
    const limit = Math.max(1, Math.min(Number(kwargs.limit) || 10, 50));
    const keyword = encodeURIComponent(String(kwargs.keyword ?? '').trim());
    const timescope = typeof kwargs.timescope === 'string' ? kwargs.timescope.trim() : '';
    const knownSeen = Array.isArray(kwargs.seen_ids) && kwargs.seen_ids.length > 0
      ? new Set(kwargs.seen_ids.map(String))
      : null;
    const searchUrl = timescope
      ? `https://s.weibo.com/weibo?q=${keyword}&typeall=1&suball=1&timescope=${encodeURIComponent(timescope)}`
      : `https://s.weibo.com/weibo?q=${keyword}`;
    await page.goto(searchUrl);
    await page.wait(2);

    const data = requireArrayEvaluateResult(unwrapEvaluateResult(await page.evaluate(`
      (() => {
        const cleanInline = (value) => String(value || '').replace(/[ \\t\\r\\n]+/g, ' ').trim();
        const absoluteUrl = (href) => {
          if (!href) return '';
          if (href.startsWith('http://') || href.startsWith('https://')) return href;
          if (href.startsWith('//')) return window.location.protocol + href;
          if (href.startsWith('/')) return window.location.origin + href;
          return href;
        };

        const serializeNode = (node) => {
          if (!node) return '';
          if (node.nodeType === 3) {
            return node.nodeValue || '';
          }
          if (node.nodeType !== 1) return '';
          const tag = node.tagName.toLowerCase();
          if (tag === 'br') return '\\n';
          if (tag === 'img') {
            const alt = (node.getAttribute('alt') || '').trim();
            if (alt.startsWith('[') && alt.endsWith(']')) return alt;
            return '';
          }
          if (tag === 'a') {
            const actionType = (node.getAttribute('action-type') || '').toLowerCase();
            if (actionType === 'fl_unfold' || actionType === 'fl_fold') return '';
            const inner = Array.from(node.childNodes).map(serializeNode).join('').trim();
            if (!inner || /^(?:展开c?|收起d?|展开全文)$/.test(inner)) return '';
            const href = absoluteUrl(node.getAttribute('href') || '');
            if (href && /^https?:\\/\\//i.test(href)) {
              const escaped = inner.replace(/\\[/g, '\\\\[').replace(/\\]/g, '\\\\]');
              return '[' + escaped + '](' + href + ')';
            }
            return inner;
          }
          if (tag === 'p' || tag === 'div') {
            const inner = Array.from(node.childNodes).map(serializeNode).join('');
            return inner ? inner + '\\n\\n' : '';
          }
          return Array.from(node.childNodes).map(serializeNode).join('');
        };

        const extractImgs = (root, excludeComment) => {
          if (!root) return [];
          const imgs = Array.from(root.querySelectorAll('.media-piclist img, [node-type="fl_pic_list"] img, .media-pic img'));
          const urls = [];
          const seen = new Set();
          for (const img of imgs) {
            if (excludeComment && img.closest('.card-comment')) continue;
            const cls = String(img.className || '').toLowerCase();
            if (cls.includes('icon') || cls.includes('face')) continue;
            const raw = img.getAttribute('data-original') || img.getAttribute('src') || '';
            const url = absoluteUrl(raw);
            if (!url || url.startsWith('data:') || seen.has(url)) continue;
            seen.add(url);
            urls.push(url);
          }
          return urls;
        };

        const cards = Array.from(document.querySelectorAll('.card-wrap'));
        const rows = [];

        for (const card of cards) {
          const contentEl =
            card.querySelector(':scope .content > [node-type="feed_list_content_full"]') ||
            card.querySelector(':scope .content > [node-type="feed_list_content"]') ||
            card.querySelector('[node-type="feed_list_content_full"]') ||
            card.querySelector('[node-type="feed_list_content"]') ||
            card.querySelector('.txt');
          const authorEl =
            card.querySelector('.info .name') ||
            card.querySelector('.name');
          const timeEl = card.querySelector('.from a');
          const urlEl =
            card.querySelector('.from a[href*="/detail/"]') ||
            card.querySelector('.from a[href*="/status/"]') ||
            timeEl;
          const url = absoluteUrl(urlEl && urlEl.getAttribute('href'));
          const idMatch =
            url.match(/^https?:\\/\\/(?:www\\.)?weibo\\.com\\/\\d+\\/([A-Za-z0-9]+)(?:[?#/]|$)/) ||
            url.match(/^https?:\\/\\/(?:www\\.)?weibo\\.com\\/(?:detail|status)\\/([A-Za-z0-9]+)(?:[?#/]|$)/);

          const rawText = serializeNode(contentEl).trim();
          const images = extractImgs(card, true);

          const commentCard = card.querySelector('.card-comment');
          let rtAuthor = '';
          let rtText = '';
          let rtImages = [];
          if (commentCard) {
            const rtAuthorEl = commentCard.querySelector('.name');
            rtAuthor = cleanInline(rtAuthorEl && rtAuthorEl.textContent).replace(/^@+/, '');
            const rtContentEl =
              commentCard.querySelector('[node-type="feed_list_reason_full"]') ||
              commentCard.querySelector('[node-type="feed_list_reason"]') ||
              commentCard.querySelector('.txt');
            rtText = serializeNode(rtContentEl).trim();
            rtImages = extractImgs(commentCard, false);
          }

          if (!rawText && images.length === 0 && !rtText) continue;

          rows.push({
            id: idMatch ? idMatch[1] : '',
            raw_text: rawText,
            images,
            rt_author: rtAuthor,
            rt_text: rtText,
            rt_images: rtImages,
            author: cleanInline(authorEl && authorEl.textContent),
            time: cleanInline(timeEl && timeEl.textContent),
            url,
          });
        }

        return rows;
      })()
    `)), 'weibo search');

    if (data.length === 0) {
      throw new CliError('NOT_FOUND', 'No Weibo search results found', 'Try a different keyword or ensure you are logged into weibo.com');
    }

    const filtered = knownSeen
      ? data.filter((item) => !item.id || !knownSeen.has(String(item.id)))
      : data;

    return filtered.slice(0, limit).map((item, index) => {
      const mainBody = formatParagraphsWithHardBreaks(item.raw_text || '');
      const mainImages = (item.images || []).map(upgradeWeiboImageUrl).filter(Boolean);
      const rtImages = (item.rt_images || []).map(upgradeWeiboImageUrl).filter(Boolean);
      const sections = [];
      if (mainBody) sections.push(mainBody);
      for (let i = 0; i < mainImages.length; i += 1) {
        if (!mainBody.includes(mainImages[i])) {
          sections.push(`![图片 ${i + 1}](${mainImages[i]})`);
        }
      }
      if (item.rt_text || rtImages.length > 0) {
        const rtBody = formatParagraphsWithHardBreaks(item.rt_text || '');
        const quote = formatBlockquote(rtBody, rtImages, item.rt_author || '');
        if (quote) sections.push(quote);
      }
      const content = sections.join('\n\n');
      const title = cleanTitleFromMarkdown(mainBody || content) || item.url || `微博 #${index + 1}`;
      return {
        rank: index + 1,
        id: item.id || '',
        title,
        content,
        images: [...mainImages, ...rtImages],
        author: item.author || '',
        time: item.time || '',
        url: item.url || '',
      };
    });
  },
});

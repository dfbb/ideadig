import { unwrapEvaluateResult } from './utils.js';

const EXPRESSION_HOST_RE = /(?:^|\.)face\.t\.sinajs\.cn$/i;
const EXPRESSION_PATH_RE = /(?:\/appstyle\/expression\/|\/m\/emoticon\/|\/emface\/)/i;
const SINAIMG_HOST_RE = /(?:^|\.)sinaimg\.cn$/i;
const SINAIMG_SIZE_SEG_RE = /\/(?:orj360|orj480|thumb150|thumb180|mw690|bmiddle|wap360|wap720|square)\//i;

export function decodeHtmlEntities(input) {
  if (!input) return '';
  return String(input)
    .replace(/&nbsp;/gi, ' ')
    .replace(/&lt;/gi, '<')
    .replace(/&gt;/gi, '>')
    .replace(/&quot;/gi, '"')
    .replace(/&#39;|&apos;/gi, "'")
    .replace(/&#(\d+);/g, (entity, num) => {
      const cp = Number(num);
      return Number.isInteger(cp) && cp >= 0 && cp <= 0x10FFFF ? String.fromCodePoint(cp) : entity;
    })
    .replace(/&#x([0-9a-f]+);/gi, (entity, hex) => {
      const cp = Number.parseInt(hex, 16);
      return Number.isInteger(cp) && cp >= 0 && cp <= 0x10FFFF ? String.fromCodePoint(cp) : entity;
    })
    .replace(/&amp;/gi, '&');
}

export function stripHtml(html) {
  if (!html) return '';
  return decodeHtmlEntities(
    String(html)
      .replace(/<br\s*\/?>/gi, '\n')
      .replace(/<[^>]+>/g, ''),
  ).trim();
}

export function upgradeWeiboImageUrl(rawUrl) {
  let value = decodeHtmlEntities(String(rawUrl || '')).trim();
  if (!value || value.startsWith('data:')) return '';
  if (value.startsWith('//')) {
    value = `https:${value}`;
  }
  if (!/^https?:\/\//i.test(value)) return '';
  try {
    const parsed = new URL(value);
    if (EXPRESSION_HOST_RE.test(parsed.hostname) || EXPRESSION_PATH_RE.test(parsed.pathname)) {
      return '';
    }
    if (SINAIMG_HOST_RE.test(parsed.hostname)) {
      parsed.protocol = 'https:';
      if (SINAIMG_SIZE_SEG_RE.test(parsed.pathname)) {
        parsed.pathname = parsed.pathname.replace(SINAIMG_SIZE_SEG_RE, '/large/');
      }
      return parsed.toString();
    }
    return parsed.toString();
  } catch {
    return '';
  }
}

function pushUniqueImage(list, seen, rawUrl) {
  const url = upgradeWeiboImageUrl(rawUrl);
  if (!url || seen.has(url)) return;
  seen.add(url);
  list.push(url);
}

export function extractWeiboImages(status) {
  if (!status || typeof status !== 'object') return [];
  const images = [];
  const seen = new Set();

  const picInfos = status.pic_infos && typeof status.pic_infos === 'object' ? status.pic_infos : {};
  if (Array.isArray(status.pic_ids) && status.pic_ids.length > 0) {
    for (const rawPid of status.pic_ids) {
      const pid = String(rawPid || '').trim();
      if (!pid) continue;
      const info = picInfos[pid];
      const url = info?.largest?.url
        || info?.mw2000?.url
        || info?.original?.url
        || info?.bmiddle?.url
        || `https://wx1.sinaimg.cn/large/${pid}.jpg`;
      pushUniqueImage(images, seen, url);
    }
  } else if (Object.keys(picInfos).length > 0) {
    for (const info of Object.values(picInfos)) {
      const url = info?.largest?.url
        || info?.mw2000?.url
        || info?.original?.url
        || info?.bmiddle?.url
        || '';
      pushUniqueImage(images, seen, url);
    }
  }

  const mixItems = status.mix_media_info?.items;
  if (Array.isArray(mixItems)) {
    for (const item of mixItems) {
      if (!item || typeof item !== 'object') continue;
      const data = item.data || {};
      if (item.type === 'pic') {
        const url = data.largest?.url
          || data.mw2000?.url
          || data.original?.url
          || data.bmiddle?.url
          || data.url
          || '';
        pushUniqueImage(images, seen, url);
      } else if (item.type === 'video') {
        const cover = data.media_info?.cover_img
          || data.page_pic?.url
          || (typeof data.page_pic === 'string' ? data.page_pic : '')
          || data.pic_info?.pic_big?.url
          || '';
        pushUniqueImage(images, seen, cover);
      }
    }
  }

  const pageInfo = status.page_info;
  if (pageInfo && typeof pageInfo === 'object') {
    const cover = pageInfo.page_pic?.url
      || (typeof pageInfo.page_pic === 'string' ? pageInfo.page_pic : '')
      || pageInfo.pic_info?.pic_big?.url
      || '';
    pushUniqueImage(images, seen, cover);
  }

  return images;
}

function resolveWeiboHref(rawHref) {
  let href = decodeHtmlEntities(String(rawHref || '')).trim();
  if (!href || href.startsWith('#') || /^javascript:/i.test(href)) return '';
  if (href.startsWith('//')) href = `https:${href}`;
  else if (href.startsWith('/')) href = `https://weibo.com${href}`;
  if (!/^https?:\/\//i.test(href)) return '';
  return href;
}

export function weiboHtmlToMarkdown(html) {
  if (!html) return '';
  let text = String(html);

  // Convert emoji <img> tags with alt="[...]" into their alt text; drop icon images
  text = text.replace(/<img\b[^>]*>/gi, (tag) => {
    const altMatch = tag.match(/\balt=(?:"([^"]*)"|'([^']*)')/i);
    const alt = decodeHtmlEntities((altMatch?.[1] ?? altMatch?.[2] ?? '').trim());
    if (alt.startsWith('[') && alt.endsWith(']')) {
      return alt;
    }
    return '';
  });

  // Convert <a href="...">...</a> into Markdown links
  text = text.replace(/<a\b([^>]*)>([\s\S]*?)<\/a>/gi, (_full, attrs, inner) => {
    const hrefMatch = String(attrs || '').match(/\bhref=(?:"([^"]*)"|'([^']*)')/i);
    const href = resolveWeiboHref(hrefMatch?.[1] ?? hrefMatch?.[2] ?? '');
    const label = decodeHtmlEntities(String(inner || '').replace(/<[^>]+>/g, '')).trim();
    if (!label) return '';
    if (/^(?:展开|收起|全文|展开全文|展开c|收起d)$/.test(label)) return '';
    if (!href) return label;
    const escapedLabel = label.replace(/\[/g, '\\[').replace(/\]/g, '\\]');
    return `[${escapedLabel}](${href})`;
  });

  text = text
    .replace(/<br\s*\/?\s*>/gi, '\n')
    .replace(/<\/(?:p|div)>/gi, '\n\n')
    .replace(/<[^>]+>/g, '');

  return decodeHtmlEntities(text);
}

export function applyUrlStruct(text, urlStruct) {
  if (!text || !Array.isArray(urlStruct) || urlStruct.length === 0) return String(text || '');
  let out = String(text);
  for (const entry of urlStruct) {
    if (!entry || typeof entry !== 'object') continue;
    const shortUrl = String(entry.short_url || '').trim();
    if (!shortUrl || !out.includes(shortUrl)) continue;
    const candidates = [entry.ori_url, entry.long_url, shortUrl];
    const target = candidates.find((u) => typeof u === 'string' && /^https?:\/\//i.test(u.trim()))?.trim() || shortUrl;
    const rawTitle = String(entry.url_title || '').trim();
    const label = rawTitle || target;
    const escapedLabel = label.replace(/\[/g, '\\[').replace(/\]/g, '\\]');
    const replacement = `[${escapedLabel}](${target})`;
    // Only replace standalone short URLs not already inside Markdown links
    let pos = 0;
    let result = '';
    while (pos < out.length) {
      const idx = out.indexOf(shortUrl, pos);
      if (idx === -1) {
        result += out.slice(pos);
        break;
      }
      const prevChar = idx > 0 ? out[idx - 1] : '';
      if (prevChar === '(') {
        result += out.slice(pos, idx + shortUrl.length);
      } else {
        result += out.slice(pos, idx) + replacement;
      }
      pos = idx + shortUrl.length;
    }
    out = result;
  }
  return out;
}

export function formatParagraphsWithHardBreaks(raw) {
  if (!raw) return '';
  const normalized = String(raw)
    .replace(/\r\n/g, '\n')
    .replace(/\r/g, '\n')
    .split('\n')
    .map((line) => line.replace(/[ \t]+$/g, ''))
    .join('\n')
    .replace(/\n{3,}/g, '\n\n')
    .trim();

  if (!normalized) return '';

  return normalized
    .split('\n\n')
    .map((para) => para
      .split('\n')
      .map((line) => line.trimEnd())
      .join('  \n'))
    .join('\n\n');
}

function looksLikeWeiboHtml(str) {
  return /<(?:br|a|img|p|div|span)\b/i.test(String(str || ''));
}

export function formatWeiboBody(status) {
  if (!status || typeof status !== 'object') return '';
  const longTextContent = status.longText?.longTextContent;
  let raw = '';
  if (typeof longTextContent === 'string' && longTextContent.trim()) {
    raw = looksLikeWeiboHtml(longTextContent)
      ? weiboHtmlToMarkdown(longTextContent)
      : decodeHtmlEntities(longTextContent);
    raw = applyUrlStruct(raw, status.url_struct);
  } else if (typeof status.text_raw === 'string' && status.text_raw.trim()) {
    raw = applyUrlStruct(decodeHtmlEntities(status.text_raw), status.url_struct);
  } else if (typeof status.text === 'string' && status.text.trim()) {
    raw = applyUrlStruct(weiboHtmlToMarkdown(status.text), status.url_struct);
  }
  return formatParagraphsWithHardBreaks(raw);
}

export function formatBlockquote(text, images = [], author = '') {
  const cleanBody = String(text || '').trim();
  const lines = [];
  if (author && cleanBody) {
    const bodyLines = cleanBody.split('\n');
    lines.push(`> **@${author}**：${bodyLines[0]}`);
    for (let i = 1; i < bodyLines.length; i += 1) {
      lines.push(bodyLines[i] ? `> ${bodyLines[i]}` : '>');
    }
  } else if (author) {
    lines.push(`> **@${author}**`);
  } else if (cleanBody) {
    for (const line of cleanBody.split('\n')) {
      lines.push(line ? `> ${line}` : '>');
    }
  }

  for (let i = 0; i < images.length; i += 1) {
    if (lines.length > 0) lines.push('>');
    lines.push(`> ![图片 ${i + 1}](${images[i]})`);
  }

  return lines.join('\n');
}

export function formatWeiboStatusMarkdown(status) {
  const body = formatWeiboBody(status);
  const images = extractWeiboImages(status);
  const sections = [];

  if (body) {
    sections.push(body);
  }

  for (let i = 0; i < images.length; i += 1) {
    if (!body.includes(images[i])) {
      sections.push(`![图片 ${i + 1}](${images[i]})`);
    }
  }

  let retweetedImages = [];
  if (status?.retweeted_status && typeof status.retweeted_status === 'object') {
    const rt = status.retweeted_status;
    const rtAuthor = String(rt.user?.screen_name || '').trim();
    const rtBody = formatWeiboBody(rt);
    retweetedImages = extractWeiboImages(rt);
    const quote = formatBlockquote(rtBody, retweetedImages, rtAuthor);
    if (quote) {
      sections.push(quote);
    }
  }

  return {
    markdown: sections.join('\n\n'),
    body,
    images,
    retweeted_images: retweetedImages,
  };
}

export function needsLongText(status) {
  if (!status || typeof status !== 'object') return false;
  if (!(status.isLongText || status.is_long_text)) return false;
  if (typeof status.longText?.longTextContent === 'string' && status.longText.longTextContent.trim()) {
    return false;
  }
  const id = String(status.idstr || status.id || '').trim();
  return Boolean(id);
}

/**
 * Fetches untruncated long text via `/ajax/statuses/longtext?id=<idstr>` with
 * bounded concurrency (default 4) and graceful fallback on failure.
 */
export async function hydrateWeiboLongTexts(page, entries, concurrency = 4) {
  const targetsById = new Map();
  const enqueue = (status) => {
    if (!needsLongText(status)) return;
    const id = String(status.idstr || status.id).trim();
    if (!targetsById.has(id)) targetsById.set(id, []);
    targetsById.get(id).push(status);
  };

  for (const entry of entries || []) {
    const status = entry?.status && typeof entry.status === 'object' ? entry.status : entry;
    if (!status || typeof status !== 'object') continue;
    enqueue(status);
    if (status.retweeted_status && typeof status.retweeted_status === 'object') {
      enqueue(status.retweeted_status);
    }
  }

  const ids = Array.from(targetsById.keys());
  if (ids.length === 0) return;

  const limit = Math.max(1, Math.min(concurrency, ids.length));
  let cursor = 0;

  const worker = async () => {
    while (cursor < ids.length) {
      const idx = cursor;
      cursor += 1;
      const id = ids[idx];
      try {
        const apiPath = `/ajax/statuses/longtext?id=${encodeURIComponent(id)}`;
        const payload = unwrapEvaluateResult(await page.evaluate(`
          (async () => {
            try {
              const resp = await fetch(${JSON.stringify(apiPath)}, { credentials: 'include' });
              if (!resp.ok) return null;
              return await resp.json();
            } catch {
              return null;
            }
          })()
        `));
        const content = payload?.data?.longTextContent;
        if (typeof content === 'string' && content.trim()) {
          for (const target of targetsById.get(id) || []) {
            target.longText = { ...(target.longText || {}), longTextContent: content };
          }
        }
      } catch {
        // Graceful fallback: keep original text
      }
    }
  };

  await Promise.all(Array.from({ length: limit }, () => worker()));
}

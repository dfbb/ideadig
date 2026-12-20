import { stripHtml } from './text.js';

function decodeAttr(value) {
  if (!value) return '';
  return String(value)
    .replace(/&amp;/gi, '&')
    .replace(/&lt;/gi, '<')
    .replace(/&gt;/gi, '>')
    .replace(/&quot;/gi, '"')
    .replace(/&#39;|&apos;/gi, "'");
}

function escapeAttr(value) {
  return String(value || '')
    .replace(/&/g, '&amp;')
    .replace(/"/g, '&quot;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;');
}

function getAttr(attrs, name) {
  const re = new RegExp(`\\b${name}\\s*=\\s*(?:"([^"]*)"|'([^']*)'|([^\\s>]+))`, 'i');
  const m = String(attrs || '').match(re);
  if (!m) return '';
  return decodeAttr(m[1] ?? m[2] ?? m[3] ?? '').trim();
}

export function unwrapZhihuRedirect(rawUrl) {
  let value = decodeAttr(String(rawUrl || '')).trim();
  if (!value) return '';
  if (value.startsWith('//')) {
    value = `https:${value}`;
  }
  try {
    const parsed = new URL(value);
    if (parsed.hostname.toLowerCase() === 'link.zhihu.com') {
      const target = parsed.searchParams.get('target');
      if (target && /^https?:\/\//i.test(target.trim())) {
        return target.trim();
      }
    }
    return parsed.toString();
  } catch {
    return value;
  }
}

export function normalizeImageUrl(rawUrl) {
  let value = decodeAttr(String(rawUrl || '')).trim();
  if (!value || /^data:/i.test(value)) return '';
  if (value.startsWith('//')) {
    value = `https:${value}`;
  }
  if (!/^https?:\/\//i.test(value)) return '';
  return value;
}

export function normalizeZhihuHtml(rawHtml) {
  if (!rawHtml) return { html: '', images: [] };
  let html = String(rawHtml);

  // Strip duplicate <noscript> blocks and non-content tags
  html = html
    .replace(/<noscript\b[^>]*>[\s\S]*?<\/noscript>/gi, '')
    .replace(/<script\b[^>]*>[\s\S]*?<\/script>/gi, '')
    .replace(/<style\b[^>]*>[\s\S]*?<\/style>/gi, '');

  const images = [];
  const seenImages = new Set();

  // Promote lazy image attributes and normalize math <img> tags
  html = html.replace(/<img\b([^>]*)\/?>/gi, (_full, attrs) => {
    const cls = getAttr(attrs, 'class').toLowerCase();
    const eeimg = getAttr(attrs, 'eeimg');
    const dataTex = getAttr(attrs, 'data-tex');
    const alt = getAttr(attrs, 'alt');

    if (dataTex || eeimg || cls.includes('ztext-math')) {
      const tex = dataTex || alt;
      if (tex) {
        return `<span class="ztext-math" data-tex="${escapeAttr(tex)}"></span>`;
      }
      return '';
    }

    const candidates = [
      getAttr(attrs, 'data-original'),
      getAttr(attrs, 'data-actualsrc'),
      getAttr(attrs, 'data-default-watermark-src'),
      getAttr(attrs, 'data-src'),
      getAttr(attrs, 'src'),
    ];
    const resolved = candidates.map(normalizeImageUrl).find(Boolean) || '';
    if (!resolved) return '';

    if (!seenImages.has(resolved)) {
      seenImages.add(resolved);
      images.push(resolved);
    }

    const cleanAlt = alt ? ` alt="${escapeAttr(alt)}"` : ' alt=""';
    return `<img src="${escapeAttr(resolved)}"${cleanAlt}>`;
  });

  // Unwrap https://link.zhihu.com/?target=... links
  html = html.replace(/<a\b([^>]*)>/gi, (full, attrs) => {
    const href = getAttr(attrs, 'href');
    if (!href) return full;
    const unwrapped = unwrapZhihuRedirect(href);
    if (!unwrapped || unwrapped === href) return full;
    const updated = String(attrs).replace(
      /\bhref\s*=\s*(?:"[^"]*"|'[^']*'|[^\s>]+)/i,
      `href="${escapeAttr(unwrapped)}"`,
    );
    return `<a${updated}>`;
  });

  return {
    html: html.trim(),
    images,
  };
}

export function buildPinHtml(contentObj) {
  const blocks = Array.isArray(contentObj?.content) ? contentObj.content : [];
  const parts = [];
  const images = [];
  const seenImages = new Set();
  const textParts = [];

  const pushImg = (rawUrl, alt = '') => {
    const url = normalizeImageUrl(rawUrl);
    if (!url) return;
    if (!seenImages.has(url)) {
      seenImages.add(url);
      images.push(url);
    }
    parts.push(`<figure><img src="${escapeAttr(url)}" alt="${escapeAttr(alt)}"></figure>`);
  };

  for (const block of blocks) {
    if (!block || typeof block !== 'object') continue;
    const blockType = String(block.type || '').toLowerCase();
    if (blockType === 'text') {
      const normalized = normalizeZhihuHtml(block.content || '');
      if (normalized.html) {
        parts.push(/<p\b|<div\b|<blockquote\b/i.test(normalized.html) ? normalized.html : `<p>${normalized.html}</p>`);
        for (const img of normalized.images) {
          if (!seenImages.has(img)) {
            seenImages.add(img);
            images.push(img);
          }
        }
        const plain = stripHtml(normalized.html);
        if (plain) textParts.push(plain);
      }
    } else if (blockType === 'image') {
      pushImg(block.original_url || block.url || block.src || '');
    } else if (blockType === 'link') {
      const href = unwrapZhihuRedirect(block.url || '');
      const title = String(block.title || href || '').trim();
      if (href && title) {
        parts.push(`<p><a href="${escapeAttr(href)}">${escapeAttr(title)}</a></p>`);
        textParts.push(title);
      }
    } else if (blockType === 'video') {
      const cover = block.cover_info?.thumbnail || block.thumbnail || block.cover_url || '';
      if (cover) {
        pushImg(cover, '视频封面');
      }
      const title = String(block.title || '').trim();
      const videoUrl = unwrapZhihuRedirect(block.url || '');
      if (title && videoUrl) {
        parts.push(`<p><a href="${escapeAttr(videoUrl)}">${escapeAttr(title)}</a></p>`);
      } else if (title) {
        parts.push(`<p>${escapeAttr(title)}</p>`);
      }
    } else if (typeof block.content === 'string' && block.content.trim()) {
      const normalized = normalizeZhihuHtml(block.content);
      if (normalized.html) {
        parts.push(`<p>${normalized.html}</p>`);
        for (const img of normalized.images) {
          if (!seenImages.has(img)) {
            seenImages.add(img);
            images.push(img);
          }
        }
        const plain = stripHtml(normalized.html);
        if (plain) textParts.push(plain);
      }
    }
  }

  if (contentObj?.origin_pin && typeof contentObj.origin_pin === 'object') {
    const origin = buildPinHtml(contentObj.origin_pin);
    const originAuthor = String(contentObj.origin_pin.author?.name || '').trim();
    if (origin.html) {
      const header = originAuthor ? `<p><strong>@${escapeAttr(originAuthor)}</strong></p>` : '';
      parts.push(`<blockquote>${header}${origin.html}</blockquote>`);
      for (const img of origin.images) {
        if (!seenImages.has(img)) {
          seenImages.add(img);
          images.push(img);
        }
      }
    }
  }

  return {
    html: parts.join('\n'),
    images,
    plainText: textParts.join('\n').trim(),
  };
}

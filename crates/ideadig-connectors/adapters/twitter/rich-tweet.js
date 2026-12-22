import { extractQuotedTweet } from './shared.js';

export function extractEntityUrls(tw) {
  const legacy = tw?.legacy || {};
  const noteResult = tw?.note_tweet?.note_tweet_results?.result;
  const raw = [
    ...(Array.isArray(noteResult?.entity_set?.urls) ? noteResult.entity_set.urls : []),
    ...(Array.isArray(legacy?.entities?.urls) ? legacy.entities.urls : []),
  ];
  const out = [];
  const seen = new Set();
  for (const u of raw) {
    if (!u || typeof u !== 'object') continue;
    const url = typeof u.url === 'string' ? u.url.trim() : '';
    const expanded_url = typeof u.expanded_url === 'string' ? u.expanded_url.trim() : '';
    const display_url = typeof u.display_url === 'string' ? u.display_url.trim() : '';
    if (!url || seen.has(url)) continue;
    seen.add(url);
    out.push({ url, expanded_url, display_url });
  }
  return out;
}

export function extractMediaEntityUrls(legacy) {
  const media = legacy?.extended_entities?.media || legacy?.entities?.media || [];
  if (!Array.isArray(media)) return [];
  const urls = [];
  const seen = new Set();
  for (const m of media) {
    const u = typeof m?.url === 'string' ? m.url.trim() : '';
    if (u && !seen.has(u)) {
      seen.add(u);
      urls.push(u);
    }
  }
  return urls;
}

export function extractRichtextTags(tw) {
  const tags = tw?.note_tweet?.note_tweet_results?.result?.richtext?.richtext_tags;
  if (!Array.isArray(tags)) return [];
  return tags
    .filter((t) => t && Number.isInteger(t.from_index) && Number.isInteger(t.to_index) && Array.isArray(t.richtext_types))
    .map((t) => ({
      from_index: t.from_index,
      to_index: t.to_index,
      richtext_types: t.richtext_types.filter((x) => typeof x === 'string'),
    }));
}

export function extractInlineMedia(tw) {
  const noteResult = tw?.note_tweet?.note_tweet_results?.result;
  const items = noteResult?.media?.inline_media;
  if (!Array.isArray(items) || items.length === 0) return [];
  const legacy = tw?.legacy || {};
  const media = [
    ...(Array.isArray(legacy?.extended_entities?.media) ? legacy.extended_entities.media : []),
    ...(Array.isArray(legacy?.entities?.media) ? legacy.entities.media : []),
    ...(Array.isArray(noteResult?.entity_set?.media) ? noteResult.entity_set.media : []),
  ];
  const byId = new Map();
  for (const m of media) {
    const id = m?.id_str || (m?.id != null ? String(m.id) : '');
    if (id && m?.media_url_https && !byId.has(id)) {
      byId.set(id, {
        url: m.media_url_https,
        is_video: m.type === 'video' || m.type === 'animated_gif',
      });
    }
  }
  return items
    .filter((im) => im && im.media_id != null)
    .map((im) => {
      const media_id = String(im.media_id);
      const entry = { media_id };
      if (Number.isInteger(im.index) && im.index >= 0) {
        entry.index = im.index;
      }
      const resolved = byId.get(media_id);
      if (resolved) {
        entry.url = resolved.url;
        if (resolved.is_video) entry.is_video = true;
      }
      return entry;
    });
}

function formatDraftBlockInlineText(text, inlineStyleRanges, entityRanges, entityByKey) {
  if (typeof text !== 'string' || text.length === 0) return '';
  const n = text.length;
  const bold = new Array(n).fill(false);
  const italic = new Array(n).fill(false);
  const code = new Array(n).fill(false);
  const linkAt = new Array(n).fill('');
  let hasMarkup = false;

  if (Array.isArray(inlineStyleRanges)) {
    for (const r of inlineStyleRanges) {
      if (!r || !Number.isInteger(r.offset) || !Number.isInteger(r.length) || r.length <= 0) continue;
      const start = Math.max(0, Math.min(n, r.offset));
      const end = Math.max(start, Math.min(n, r.offset + r.length));
      const style = String(r.style || '').toUpperCase();
      if (style === 'BOLD') {
        for (let i = start; i < end; i += 1) bold[i] = true;
        hasMarkup = true;
      } else if (style === 'ITALIC') {
        for (let i = start; i < end; i += 1) italic[i] = true;
        hasMarkup = true;
      } else if (style === 'CODE') {
        for (let i = start; i < end; i += 1) code[i] = true;
        hasMarkup = true;
      }
    }
  }

  if (Array.isArray(entityRanges)) {
    for (const er of entityRanges) {
      if (!er || !Number.isInteger(er.offset) || !Number.isInteger(er.length) || er.length <= 0) continue;
      const entity = er.key == null ? null : entityByKey[String(er.key)];
      const url = typeof entity?.data?.url === 'string' ? entity.data.url.trim() : '';
      if (!url || (entity?.type !== 'LINK' && !/^https?:\/\//i.test(url))) continue;
      const start = Math.max(0, Math.min(n, er.offset));
      const end = Math.max(start, Math.min(n, er.offset + er.length));
      for (let i = start; i < end; i += 1) linkAt[i] = url;
      hasMarkup = true;
    }
  }

  if (!hasMarkup) return text;

  let out = '';
  let i = 0;
  while (i < n) {
    const b = bold[i];
    const it = italic[i];
    const c = code[i];
    const lnk = linkAt[i];
    const start = i;
    i += 1;
    while (i < n && bold[i] === b && italic[i] === it && code[i] === c && linkAt[i] === lnk) {
      i += 1;
    }
    const seg = text.slice(start, i);
    const trimmed = seg.trim();
    if (!trimmed) {
      out += seg;
      continue;
    }
    const leadLen = seg.length - seg.trimStart().length;
    const trailLen = seg.length - seg.trimEnd().length;
    const lead = seg.slice(0, leadLen);
    const trail = trailLen > 0 ? seg.slice(seg.length - trailLen) : '';
    let core = trimmed;
    if (c) {
      core = '`' + core.replace(/`/g, '\\`') + '`';
    } else if (b && it) {
      core = `***${core}***`;
    } else if (b) {
      core = `**${core}**`;
    } else if (it) {
      core = `*${core}*`;
    }
    if (lnk) {
      const safeLabel = core.replace(/\[/g, '\\[').replace(/\]/g, '\\]');
      core = `[${safeLabel}](${lnk})`;
    }
    out += lead + core + trail;
  }
  return out;
}

export function extractArticleMarkdown(art) {
  if (!art || typeof art !== 'object') return '';
  const contentState = art.content_state;
  const blocks = contentState?.blocks;
  if (Array.isArray(blocks) && blocks.length > 0) {
    const rawEntityMap = contentState.entityMap || {};
    const entityByKey = {};
    if (Array.isArray(rawEntityMap)) {
      for (const entry of rawEntityMap) {
        if (entry && entry.key != null && entry.value) {
          entityByKey[String(entry.key)] = entry.value;
        }
      }
    } else if (rawEntityMap && typeof rawEntityMap === 'object') {
      for (const [key, entry] of Object.entries(rawEntityMap)) {
        entityByKey[String(key)] = entry?.value || entry;
      }
    }

    const mediaEntities = art.media_entities || [];
    const mediaUrlById = {};
    for (const me of Object.values(mediaEntities)) {
      const url = me?.media_info?.original_img_url;
      if (typeof url === 'string' && me?.media_id != null) {
        mediaUrlById[String(me.media_id)] = url;
      }
    }

    const rendered = [];
    let orderedCounter = 0;
    let prevListKind = null;

    for (const block of blocks) {
      if (!block || typeof block !== 'object' || Array.isArray(block)) continue;
      const blockType = block.type || 'unstyled';
      if (blockType === 'atomic') {
        orderedCounter = 0;
        prevListKind = null;
        const entityKey = block.entityRanges?.[0]?.key;
        const entity = entityKey == null ? null : entityByKey[String(entityKey)];
        if (entity?.type === 'MEDIA') {
          const mediaId = entity.data?.mediaItems?.[0]?.mediaId;
          const imgUrl = mediaId == null ? null : mediaUrlById[String(mediaId)];
          const caption = String(entity.data?.caption || '图片').replace(/\]/g, '');
          if (imgUrl) rendered.push({ kind: 'block', text: `![${caption}](${imgUrl})` });
        } else if (entity?.type === 'MARKDOWN') {
          const md = typeof entity.data?.markdown === 'string' ? entity.data.markdown.trim() : '';
          if (md) rendered.push({ kind: 'block', text: md });
        }
        continue;
      }

      const rawText = typeof block.text === 'string' ? block.text : '';
      if (!rawText.trim()) {
        orderedCounter = 0;
        prevListKind = null;
        continue;
      }

      if (blockType === 'code-block') {
        orderedCounter = 0;
        prevListKind = null;
        rendered.push({ kind: 'block', text: '```\n' + rawText + '\n```' });
        continue;
      }

      const styled = formatDraftBlockInlineText(
        rawText,
        block.inlineStyleRanges,
        block.entityRanges,
        entityByKey,
      );

      if (blockType === 'unordered-list-item') {
        orderedCounter = 0;
        const line = `- ${styled}`;
        if (prevListKind === 'ul' && rendered.length > 0) {
          rendered[rendered.length - 1].text += `\n${line}`;
        } else {
          rendered.push({ kind: 'ul', text: line });
        }
        prevListKind = 'ul';
        continue;
      }

      if (blockType === 'ordered-list-item') {
        orderedCounter += 1;
        const line = `${orderedCounter}. ${styled}`;
        if (prevListKind === 'ol' && rendered.length > 0) {
          rendered[rendered.length - 1].text += `\n${line}`;
        } else {
          rendered.push({ kind: 'ol', text: line });
        }
        prevListKind = 'ol';
        continue;
      }

      orderedCounter = 0;
      prevListKind = null;
      if (blockType === 'header-one') rendered.push({ kind: 'block', text: `# ${styled}` });
      else if (blockType === 'header-two') rendered.push({ kind: 'block', text: `## ${styled}` });
      else if (blockType === 'header-three') rendered.push({ kind: 'block', text: `### ${styled}` });
      else if (blockType === 'blockquote') {
        const quoted = styled
          .split('\n')
          .map((l) => (l.trim() ? `> ${l}` : '>'))
          .join('\n');
        rendered.push({ kind: 'block', text: quoted });
      } else {
        rendered.push({ kind: 'block', text: styled });
      }
    }

    const joined = rendered.map((r) => r.text).filter(Boolean).join('\n\n').trim();
    if (joined) return joined;
  }

  if (typeof art.plain_text === 'string' && art.plain_text.trim()) {
    return art.plain_text.trim();
  }
  return '';
}

export function extractArticlePreview(tw) {
  const art = tw?.article?.article_results?.result;
  if (!art || typeof art !== 'object') return null;
  const cover = art.cover_media?.media_info?.original_img_url || '';
  const markdown = extractArticleMarkdown(art);
  const out = {
    id: art.rest_id != null ? String(art.rest_id) : '',
    title: typeof art.title === 'string' ? art.title : '',
    preview_text: typeof art.preview_text === 'string' ? art.preview_text : '',
  };
  if (cover) out.cover_image_url = cover;
  if (markdown) out.markdown = markdown;
  return out;
}

export function extractEnrichedQuotedTweet(tw) {
  const qt = extractQuotedTweet(tw);
  if (!qt) return null;
  const rawQ = tw?.quoted_status_result?.result ?? tw?.legacy?.quoted_status_result?.result;
  const qTw = rawQ?.tweet || rawQ;
  if (qTw && typeof qTw === 'object') {
    const qLegacy = qTw.legacy || {};
    qt.entities_urls = extractEntityUrls(qTw);
    qt.media_entity_urls = extractMediaEntityUrls(qLegacy);
    qt.richtext_tags = extractRichtextTags(qTw);
    qt.inline_media = extractInlineMedia(qTw);
    const qArt = extractArticlePreview(qTw);
    if (qArt) {
      qt.has_article = true;
      qt.article_preview = qArt;
      if (qArt.markdown) qt.article_markdown = qArt.markdown;
    }
  }
  return qt;
}

export function enrichTweetFields(tw, legacy) {
  const articlePreview = extractArticlePreview(tw);
  const out = {
    entities_urls: extractEntityUrls(tw),
    media_entity_urls: extractMediaEntityUrls(legacy),
    richtext_tags: extractRichtextTags(tw),
    inline_media: extractInlineMedia(tw),
    has_article: Boolean(articlePreview),
  };
  if (articlePreview) {
    out.article_preview = articlePreview;
    if (articlePreview.title) out.article_title = articlePreview.title;
    if (articlePreview.markdown) out.article_markdown = articlePreview.markdown;
  }
  return out;
}

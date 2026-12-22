import { ArgumentError, AuthRequiredError, CommandExecutionError } from '@jackwener/opencli/errors';
import { cli, Strategy } from '@jackwener/opencli/registry';
import {
  describeTwitterApiError,
  extractCard,
  parseTweetUrl,
  resolveTwitterOperationMetadata,
  unwrapBrowserResult,
} from './shared.js';
import { TWITTER_BEARER_TOKEN } from './utils.js';
import { extractArticleMarkdown, extractEntityUrls } from './rich-tweet.js';

const TWEET_RESULT_OPERATION = {
  queryId: 'U8lc5aomF5krJzZ9vJ9wxg',
  features: {
    creator_subscriptions_tweet_preview_api_enabled: true,
    premium_content_api_read_enabled: false,
    communities_web_enable_tweet_community_results_fetch: true,
    c9s_tweet_anatomy_moderator_badge_enabled: true,
    responsive_web_grok_analyze_button_fetch_trends_enabled: false,
    responsive_web_grok_analyze_post_followups_enabled: true,
    rweb_cashtags_composer_attachment_enabled: true,
    responsive_web_jetfuel_frame: true,
    responsive_web_grok_share_attachment_enabled: true,
    responsive_web_grok_annotations_enabled: true,
    articles_preview_enabled: true,
    responsive_web_edit_tweet_api_enabled: true,
    graphql_is_translatable_rweb_tweet_is_translatable_enabled: true,
    view_counts_everywhere_api_enabled: true,
    longform_notetweets_consumption_enabled: true,
    responsive_web_twitter_article_tweet_consumption_enabled: true,
    content_disclosure_indicator_enabled: true,
    content_disclosure_ai_generated_indicator_enabled: true,
    responsive_web_grok_show_grok_translated_post: false,
    responsive_web_grok_analysis_button_from_backend: true,
    post_ctas_fetch_enabled: false,
    freedom_of_speech_not_reach_fetch_enabled: true,
    standardized_nudges_misinfo: true,
    tweet_with_visibility_results_prefer_gql_limited_actions_policy_enabled: true,
    longform_notetweets_rich_text_read_enabled: true,
    longform_notetweets_inline_media_enabled: true,
    responsive_web_grok_image_annotation_enabled: true,
    responsive_web_grok_imagine_annotation_enabled: true,
    responsive_web_grok_community_note_auto_translation_is_enabled: false,
    responsive_web_enhance_cards_enabled: false,
    responsive_web_graphql_exclude_directive_enabled: true,
    verified_phone_label_enabled: false,
    responsive_web_graphql_timeline_navigation_enabled: true,
    responsive_web_graphql_skip_user_profile_image_extensions_enabled: false,
  },
  fieldToggles: {
    withArticleRichContentState: true,
    withArticlePlainText: true,
  },
};

const LEGACY_TWEET_RESULT_QUERY_ID = '7xflPyRiUxGVbJd4uWmbfg';

function isPlainObject(value) {
  return Boolean(value && typeof value === 'object' && !Array.isArray(value));
}

function parseArticleSource(input) {
  const value = String(input ?? '').trim();
  if (/^\d+$/.test(value)) return { raw: value, tweetId: value };
  const url = URL.canParse(value) && new URL(value);
  if (
    url
    && !url.username
    && !url.password
    && !url.port
    && url.protocol === 'https:'
    && /^(?:(?:www|mobile)\.)?(?:x|twitter)\.com$/.test(url.hostname)
  ) {
    const article = url.pathname.match(/^\/i\/article\/(\d+)\/?$/);
    if (article) return { raw: value, articleId: article[1] };
    if (/^\/(?:[A-Za-z0-9_]{1,15}|i)\/status\/\d+\/?$/.test(url.pathname)) {
      return { raw: value, tweetId: parseTweetUrl(value).id };
    }
  }
  throw new ArgumentError('Expected a tweet ID, X status URL or https://x.com/i/article/<id>');
}

function resolveParent(articleId) {
  if (location.origin !== 'https://x.com') return null;
  const ids = new Set();
  function collect(value) {
    if (!value || !URL.canParse(value, location.href)) return;
    const url = new URL(value, location.href);
    if (url.origin !== 'https://x.com' && url.origin !== 'https://twitter.com') return;
    const status = url.pathname.match(/^\/[A-Za-z0-9_]{1,15}\/status\/(\d+)\/?$/);
    if (status) ids.add(status[1]);
  }
  collect(location.href);
  if (!ids.size && location.pathname.replace(/\/$/, '') !== '/i/article/' + articleId) return null;
  for (const tag of document.querySelectorAll('link[rel="canonical"], meta[property="og:url"]')) {
    collect(tag.href || tag.content);
  }
  const requireArticleId = !ids.size;
  if (requireArticleId) {
    for (const time of document.querySelectorAll('main article a[href] time')) collect(time.closest('a').href);
  }
  return ids.size === 1 ? { tweetId: [...ids][0], requireArticleId } : null;
}

async function fetchTweetByRestId(page, ct0, queryIds, features, tweetId) {
  const raw = unwrapBrowserResult(
    await page.evaluate(`async () => {
      if (location.origin !== 'https://x.com') return { error: 'Unexpected origin for X article request' };
      const tweetId = ${JSON.stringify(tweetId)};
      const queryIds = ${JSON.stringify(queryIds)};
      const ct0 = ${JSON.stringify(ct0)};
      const bearer = ${JSON.stringify(TWITTER_BEARER_TOKEN)};
      const headers = {
        'Authorization': 'Bearer ' + decodeURIComponent(bearer),
        'X-Csrf-Token': ct0,
        'X-Twitter-Auth-Type': 'OAuth2Session',
        'X-Twitter-Active-User': 'yes',
      };
      const variables = JSON.stringify({
        tweetId,
        withCommunity: false,
        includePromotedContent: false,
        withVoice: false,
        withBirdwatchNotes: true,
      });
      const featuresJson = JSON.stringify(${JSON.stringify(features)});
      const fieldTogglesJson = JSON.stringify({
        withArticleRichContentState: true,
        withArticlePlainText: true,
      });
      let lastFailure = null;
      for (const qid of queryIds) {
        const url = '/i/api/graphql/' + qid + '/TweetResultByRestId?variables='
          + encodeURIComponent(variables)
          + '&features=' + encodeURIComponent(featuresJson)
          + '&fieldToggles=' + encodeURIComponent(fieldTogglesJson);
        try {
          const resp = await fetch('https://x.com' + url, {
            headers,
            credentials: 'same-origin',
            redirect: 'error',
          });
          if (!resp.ok) {
            lastFailure = { httpStatus: resp.status };
            if (resp.status === 400 || resp.status === 404) continue;
            return lastFailure;
          }
          const d = await resp.json();
          if (d && typeof d === 'object' && !Array.isArray(d)) {
            if (d?.data?.tweetResult?.result) return { ok: true, payload: d };
            lastFailure = Array.isArray(d.errors) && d.errors.length > 0
              ? { error: 'Twitter TweetResultByRestId returned GraphQL errors' }
              : { error: 'Article not found' };
          }
        } catch {
          lastFailure = { error: 'Twitter article request failed' };
        }
      }
      return lastFailure || { error: 'Article not found' };
    }`),
  );
  return raw;
}

function buildResolvedTweetRecord(requestedRaw, tweetId, articleId, requireArticleId, payload, batchMode) {
  const result = payload?.data?.tweetResult?.result;
  const tw = result?.tweet || result;
  if (!tw || typeof tw !== 'object' || Array.isArray(tw)) {
    return { error: 'Twitter API response tweet result was malformed' };
  }
  const legacy = tw.legacy || {};
  const user = tw.core?.user_results?.result;
  const returnedTweetId = tw.rest_id || legacy.id_str;
  if (typeof returnedTweetId !== 'string' || returnedTweetId !== tweetId) {
    return { error: `Twitter API response did not match requested tweet ${tweetId}` };
  }
  const screenName = user?.legacy?.screen_name || user?.core?.screen_name || 'i';
  const statusUrl = `https://x.com/${screenName}/status/${tweetId}`;
  const articleResults = tw.article?.article_results?.result;
  if (
    articleId
    && (requireArticleId || articleResults?.rest_id != null)
    && String(articleResults?.rest_id ?? '') !== String(articleId)
  ) {
    return { error: `Twitter API response did not match requested article ${articleId}` };
  }

  const expandedUrls = extractEntityUrls(tw);
  const card = extractCard(tw);

  if (articleResults && typeof articleResults === 'object' && !Array.isArray(articleResults)) {
    const title = typeof articleResults.title === 'string' && articleResults.title.trim()
      ? articleResults.title.trim()
      : '(Untitled)';
    const cover = articleResults.cover_media?.media_info?.original_img_url || '';
    let content = extractArticleMarkdown(articleResults) || legacy.full_text || '';
    if (cover && content && !content.includes(cover)) {
      content = `![文章封面](${cover})\n\n${content}`;
    }
    return {
      ok: true,
      row: {
        requested_id: requestedRaw,
        tweet_id: tweetId,
        has_article: true,
        title,
        author: screenName,
        content,
        url: statusUrl,
        expanded_urls: expandedUrls,
        card,
      },
    };
  }

  const noteText = tw.note_tweet?.note_tweet_results?.result?.text;
  if (!articleId && noteText) {
    return {
      ok: true,
      row: {
        requested_id: requestedRaw,
        tweet_id: tweetId,
        has_article: false,
        title: card?.title || '(Note Tweet)',
        author: screenName,
        content: noteText,
        url: statusUrl,
        expanded_urls: expandedUrls,
        card,
      },
    };
  }

  if (batchMode) {
    return {
      ok: true,
      row: {
        requested_id: requestedRaw,
        tweet_id: tweetId,
        has_article: false,
        title: card?.title || '',
        author: screenName,
        content: legacy.full_text || '',
        url: statusUrl,
        expanded_urls: expandedUrls,
        card,
      },
    };
  }

  return { error: `Tweet ${tweetId} has no article content` };
}

cli({
  site: 'twitter',
  name: 'article',
  access: 'read',
  description: 'Fetch one or more Twitter/X Articles (and expanded link metadata) as rich Markdown',
  domain: 'x.com',
  strategy: Strategy.COOKIE,
  browser: true,
  args: [
    { name: 'tweet-id', type: 'string', positional: true, required: true, help: 'Tweet ID, status URL, or https://x.com/i/article/<id>' },
  ],
  columns: ['title', 'author', 'content', 'url'],
  func: async (page, kwargs) => {
    const batchInputs = Array.isArray(kwargs.tweet_ids) && kwargs.tweet_ids.length > 0
      ? kwargs.tweet_ids.map((v) => String(v ?? '').trim()).filter(Boolean)
      : null;
    const batchMode = Boolean(batchInputs);
    const rawTargets = batchInputs || [String(kwargs['tweet-id'] ?? '').trim()];

    const parsedTargets = [];
    for (const raw of rawTargets) {
      try {
        parsedTargets.push(parseArticleSource(raw));
      } catch (err) {
        if (!batchMode) throw err;
      }
    }
    if (parsedTargets.length === 0) {
      return [];
    }

    const cookies = await page.getCookies({ url: 'https://x.com' });
    const ct0 = cookies.find((c) => c.name === 'ct0')?.value || null;
    if (!ct0) throw new AuthRequiredError('x.com', 'Not logged into x.com (no ct0 cookie)');

    let onXOrigin = false;
    for (const target of parsedTargets) {
      if (target.articleId && !target.tweetId) {
        await page.goto(`https://x.com/i/article/${target.articleId}`, { waitUntil: 'load', settleMs: 1200 });
        onXOrigin = true;
        const parent = unwrapBrowserResult(
          await page.evaluate(`(${resolveParent.toString()})(${JSON.stringify(target.articleId)})`),
        );
        if (typeof parent?.tweetId === 'string' && /^\d+$/.test(parent.tweetId)) {
          target.tweetId = parent.tweetId;
          target.requireArticleId = Boolean(parent.requireArticleId);
        } else if (!batchMode) {
          throw new CommandExecutionError(
            `Could not resolve article ${target.articleId} to a unique tweet`,
            'Use its parent status URL',
          );
        }
      }
    }

    if (!onXOrigin) {
      await page.goto('https://x.com/home', { waitUntil: 'load', settleMs: 800 });
    }

    const op = await resolveTwitterOperationMetadata(page, 'TweetResultByRestId', TWEET_RESULT_OPERATION);
    const queryIds = Array.from(
      new Set([
        op?.queryId,
        TWEET_RESULT_OPERATION.queryId,
        LEGACY_TWEET_RESULT_QUERY_ID,
      ].filter(Boolean)),
    );
    const mergedFeatures = {
      ...TWEET_RESULT_OPERATION.features,
      ...(op?.features || {}),
    };

    const rows = [];
    for (const target of parsedTargets) {
      if (!target.tweetId) continue;
      const resp = await fetchTweetByRestId(page, ct0, queryIds, mergedFeatures, target.tweetId);
      if (!isPlainObject(resp)) {
        if (!batchMode) throw new CommandExecutionError('Twitter article response payload is malformed');
        continue;
      }
      if (resp.httpStatus) {
        const message = describeTwitterApiError('TweetResultByRestId', resp.httpStatus);
        if (resp.httpStatus === 401 || resp.httpStatus === 403) {
          throw new AuthRequiredError('x.com', message);
        }
        if (!batchMode) throw new CommandExecutionError(message);
        continue;
      }
      if (!resp.ok || !resp.payload) {
        if (!batchMode) throw new CommandExecutionError(resp.error || 'Twitter article lookup failed');
        continue;
      }
      const built = buildResolvedTweetRecord(
        target.raw,
        target.tweetId,
        target.articleId ?? null,
        Boolean(target.requireArticleId),
        resp.payload,
        batchMode,
      );
      if (built.ok && built.row) {
        rows.push(built.row);
      } else if (!batchMode) {
        throw new CommandExecutionError(built.error || 'Twitter article response payload is malformed');
      }
    }

    return rows;
  },
});

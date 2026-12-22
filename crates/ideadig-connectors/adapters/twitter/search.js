import { coverageArg, timelineEntries, timelineLimit } from './pagination.js';
import { ArgumentError, AuthRequiredError, CommandExecutionError } from '@jackwener/opencli/errors';
import { cli, Strategy } from '@jackwener/opencli/registry';
import { throwIfLoginWall } from '@jackwener/opencli/utils';
import {
  describeTwitterApiError,
  extractAuthorAvatar,
  extractCard,
  extractMedia,
  normalizeTwitterGraphqlPayload,
  resolveTwitterOperationMetadata,
} from './shared.js';
import { TWITTER_BEARER_TOKEN, applyTopByEngagement } from './utils.js';
import { enrichTweetFields, extractEnrichedQuotedTweet } from './rich-tweet.js';

const HAS_CHOICES = Object.freeze(['media', 'images', 'videos', 'links', 'replies']);
const EXCLUDE_CHOICES = Object.freeze(['replies', 'retweets', 'media', 'links']);
const PRODUCT_CHOICES = Object.freeze(['top', 'live', 'photos', 'videos']);

const PRODUCT_TO_GRAPHQL_PRODUCT = Object.freeze({
  top: 'Top',
  live: 'Latest',
  photos: 'Photos',
  videos: 'Videos',
});

const SEARCH_TIMELINE_OPERATION = {
  queryId: 'vLHjqbDv7TPFMBkIIO1nOA',
  features: {
    rweb_video_screen_enabled: false,
    rweb_cashtags_enabled: true,
    profile_label_improvements_pcf_label_in_post_enabled: true,
    responsive_web_profile_redirect_enabled: true,
    rweb_tipjar_consumption_enabled: false,
    verified_phone_label_enabled: false,
    creator_subscriptions_tweet_preview_api_enabled: true,
    responsive_web_graphql_timeline_navigation_enabled: true,
    responsive_web_graphql_skip_user_profile_image_extensions_enabled: false,
    premium_content_api_read_enabled: false,
    communities_web_enable_tweet_community_results_fetch: true,
    c9s_tweet_anatomy_moderator_badge_enabled: true,
    responsive_web_grok_analyze_button_fetch_trends_enabled: false,
    responsive_web_grok_analyze_post_followups_enabled: true,
    rweb_cashtags_composer_attachment_enabled: true,
    responsive_web_jetfuel_frame: true,
    rweb_sports_post_context_enabled: true,
    x_elections_post_context_enabled: true,
    responsive_web_grok_share_attachment_enabled: true,
    responsive_web_grok_annotations_enabled: true,
    articles_preview_enabled: true,
    responsive_web_edit_tweet_api_enabled: true,
    rweb_conversational_replies_downvote_enabled: false,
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
    responsive_web_nested_quote_preview_enabled: true,
    responsive_web_grok_image_annotation_enabled: true,
    responsive_web_grok_imagine_annotation_enabled: true,
    responsive_web_made_on_x_label_enabled: false,
    responsive_web_grok_community_note_auto_translation_is_enabled: false,
    responsive_web_enhance_cards_enabled: false,
  },
  fieldToggles: {
    withPayments: true,
    withAuxiliaryUserLabels: true,
    withArticleRichContentState: true,
    withArticlePlainText: true,
    withArticleSummaryText: true,
    withArticleVoiceOver: true,
    withGrokAnalyze: true,
    withDisallowedReplyControls: true,
  },
};

const LEGACY_SEARCH_TIMELINE_QUERY_ID = 'Yw6L66Pw54NHKuq4Dp7b4Q';

function isPlainObject(value) {
  return Boolean(value && typeof value === 'object' && !Array.isArray(value));
}

const FROM_USER_PATTERN = /^[A-Za-z0-9_]{1,15}$/;

const EXCLUDE_TO_OPERATOR = Object.freeze({
  replies: '-filter:replies',
  retweets: '-filter:nativeretweets',
  media: '-filter:media',
  links: '-filter:links',
});

function buildSearchQuery(rawQuery, kwargs) {
  const parts = [String(rawQuery ?? '').trim()];
  if (kwargs.from) {
    const fromUser = String(kwargs.from).trim().replace(/^@+/, '');
    if (fromUser && !FROM_USER_PATTERN.test(fromUser)) {
      throw new ArgumentError(
        `Invalid --from username: ${JSON.stringify(kwargs.from)}`,
        'Use a Twitter/X handle with 1-15 letters, numbers, or underscores; omit @ or pass @handle.',
      );
    }
    if (fromUser) parts.push(`from:${fromUser}`);
  }
  if (kwargs.has) {
    parts.push(`filter:${kwargs.has}`);
  }
  if (kwargs.exclude) {
    const op = EXCLUDE_TO_OPERATOR[kwargs.exclude];
    if (op) parts.push(op);
  }
  return parts.filter(Boolean).join(' ');
}

function resolveSearchProduct(kwargs) {
  const product = kwargs.product || (kwargs.filter === 'live' ? 'live' : 'top');
  return PRODUCT_TO_GRAPHQL_PRODUCT[product] || 'Top';
}

function normalizeOperation(operation) {
  if (typeof operation === 'string') {
    return {
      queryId: operation,
      features: SEARCH_TIMELINE_OPERATION.features,
      fieldToggles: SEARCH_TIMELINE_OPERATION.fieldToggles,
    };
  }
  return {
    queryId: operation?.queryId || SEARCH_TIMELINE_OPERATION.queryId,
    features: operation?.features || SEARCH_TIMELINE_OPERATION.features,
    fieldToggles: operation?.fieldToggles || SEARCH_TIMELINE_OPERATION.fieldToggles,
  };
}

function buildSearchTimelineRequest(operation, rawQuery, product, count, cursor) {
  const normalized = normalizeOperation(operation);
  const vars = {
    rawQuery,
    count,
    querySource: 'typed_query',
    product,
  };
  if (cursor) vars.cursor = cursor;
  return [
    `/i/api/graphql/${normalized.queryId}/SearchTimeline`,
    {
      variables: vars,
      features: normalized.features,
      fieldToggles: normalized.fieldToggles,
    },
  ];
}

function unwrapTweetResult(result) {
  if (!result) return null;
  if (result.__typename === 'TweetWithVisibilityResults' && result.tweet) return result.tweet;
  if (result.tweet) return result.tweet;
  return result;
}

function buildTweetExtractor(knownSeen) {
  return (result, seen) => {
    const tweet = unwrapTweetResult(result);
    const restId = tweet?.rest_id ? String(tweet.rest_id) : '';
    if (!restId || seen.has(restId)) return null;
    seen.add(restId);
    if (knownSeen && knownSeen.has(restId)) return null;

    const legacy = tweet.legacy || {};
    const tweetUser = tweet.core?.user_results?.result;
    const author = tweetUser?.core?.screen_name || tweetUser?.legacy?.screen_name || '';
    const bio = tweetUser?.legacy?.description || '';
    const noteText = tweet.note_tweet?.note_tweet_results?.result?.text;
    const enriched = enrichTweetFields(tweet, legacy);

    return {
      id: restId,
      author,
      author_avatar: extractAuthorAvatar(tweetUser),
      author_verified: Boolean(tweetUser?.is_blue_verified || tweetUser?.legacy?.verified),
      bio,
      text: noteText || legacy.full_text || '',
      created_at: legacy.created_at || '',
      likes: legacy.favorite_count || 0,
      retweets: legacy.retweet_count || 0,
      replies: legacy.reply_count || 0,
      views: tweet.views?.count || '0',
      url: `https://x.com/${author || 'i'}/status/${restId}`,
      ...extractMedia(legacy),
      ...enriched,
      card: extractCard(tweet),
      quoted_tweet: extractEnrichedQuotedTweet(tweet),
    };
  };
}

cli({
  site: 'twitter',
  name: 'search',
  access: 'read',
  description: 'Search Twitter/X with Note Tweet richtext, inline media, expanded links, quoted tweets, and X Articles',
  domain: 'x.com',
  strategy: Strategy.COOKIE,
  browser: true,
  args: [
    { name: 'query', type: 'string', required: true, positional: true, help: 'Search query (supports X operators such as OR, quotes, since:YYYY-MM-DD).' },
    { name: 'filter', type: 'string', default: 'top', choices: ['top', 'live'], help: 'Legacy alias for --product.' },
    { name: 'product', type: 'string', choices: PRODUCT_CHOICES, help: 'Which X search tab to read: top, live, photos, videos.' },
    { name: 'from', type: 'string', help: 'Restrict to tweets authored by <user>.' },
    { name: 'has', type: 'string', choices: HAS_CHOICES, help: 'Restrict to tweets with media|images|videos|links|replies.' },
    { name: 'exclude', type: 'string', choices: EXCLUDE_CHOICES, help: 'Exclude tweets matching replies|retweets|media|links.' },
    { name: 'limit', type: 'int', default: 15, help: 'Maximum number of tweets to return (default 15).' },
    coverageArg,
    { name: 'top-by-engagement', type: 'int', default: 0, help: 'Re-rank results by weighted engagement and return top N.' },
  ],
  columns: ['id', 'author', 'author_avatar', 'bio', 'text', 'created_at', 'likes', 'retweets', 'replies', 'views', 'url', 'has_media', 'media_urls', 'media_posters', 'media_durations', 'card', 'quoted_tweet', 'author_verified'],
  func: async (page, kwargs) => {
    const finalQuery = buildSearchQuery(kwargs.query, kwargs);
    if (!finalQuery) {
      throw new ArgumentError('twitter search query is empty', 'Provide a non-empty <query>, or use at least one of --from / --has / --exclude.');
    }
    const limit = timelineLimit(kwargs.limit ?? 15);
    const knownSeen = Array.isArray(kwargs.seen_ids) && kwargs.seen_ids.length > 0
      ? new Set(kwargs.seen_ids.map(String))
      : null;
    const extractRow = buildTweetExtractor(knownSeen);

    const cookies = await page.getCookies({ url: 'https://x.com' });
    const ct0 = cookies.find((c) => c.name === 'ct0')?.value || null;
    if (!ct0) throw new AuthRequiredError('x.com', 'Not logged into x.com (no ct0 cookie)');
    await page.goto('https://x.com/home', { waitUntil: 'load', settleMs: 1000 });
    const resolvedOp = await resolveTwitterOperationMetadata(page, 'SearchTimeline', SEARCH_TIMELINE_OPERATION);
    const candidateOperations = [
      resolvedOp,
      SEARCH_TIMELINE_OPERATION,
      { ...SEARCH_TIMELINE_OPERATION, queryId: LEGACY_SEARCH_TIMELINE_QUERY_ID },
    ];
    let activeOperation = candidateOperations[0];
    const headers = JSON.stringify({
      'Authorization': `Bearer ${decodeURIComponent(TWITTER_BEARER_TOKEN)}`,
      'X-Csrf-Token': ct0,
      'X-Twitter-Auth-Type': 'OAuth2Session',
      'X-Twitter-Active-User': 'yes',
      'Content-Type': 'application/json',
    });
    const product = resolveSearchProduct(kwargs);

    const seen = new Set();
    const cursors = new Set();
    const rows = [];
    let cursor = null;
    let emptyPages = 0;
    let pages = 0;
    let seenAnyTimeline = false;
    const maxPages = knownSeen ? 3 : 6;

    const fetchSearchPage = async (opToUse, reqCount, reqCursor) => {
      const [requestUrl, requestPayload] = buildSearchTimelineRequest(opToUse, finalQuery, product, reqCount, reqCursor);
      const requestBody = JSON.stringify(requestPayload);
      const rawResp = await page.evaluate(`async () => {
        const r = await fetch(${JSON.stringify(requestUrl)}, {
          method: 'POST',
          headers: ${headers},
          credentials: 'include',
          body: ${JSON.stringify(requestBody)},
        });
        return r.ok ? await r.json() : { error: r.status };
      }`);
      const payload = normalizeTwitterGraphqlPayload(rawResp);
      return throwIfLoginWall(payload, { url: '/i/api/graphql/SearchTimeline' });
    };

    while (pages < maxPages && rows.length < limit) {
      const remaining = Math.max(15, limit - rows.length);
      let data = await fetchSearchPage(activeOperation, remaining + 10, cursor);
      let instructions = data?.data?.search_by_raw_query?.search_timeline?.timeline?.instructions;

      // If page 1 failed due to bundle-parsed feature flags or rotated queryId, retry fallback operations.
      if (
        pages === 0
        && !Array.isArray(instructions)
        && data?.error !== 401
        && data?.error !== 403
        && data?.error !== 429
      ) {
        for (let idx = 1; idx < candidateOperations.length; idx += 1) {
          const fallbackOp = candidateOperations[idx];
          const retryData = await fetchSearchPage(fallbackOp, remaining + 10, cursor);
          const retryInst = retryData?.data?.search_by_raw_query?.search_timeline?.timeline?.instructions;
          if (Array.isArray(retryInst)) {
            activeOperation = fallbackOp;
            data = retryData;
            instructions = retryInst;
            break;
          }
        }
      }

      pages += 1;

      const rawSearchObj = data?.data?.search_by_raw_query;
      // X returns HTTP 200 `{ data: { search_by_raw_query: {} } }` when a complex boolean query matches 0 posts.
      if (!data?.error && isPlainObject(rawSearchObj) && !Array.isArray(instructions)) {
        break;
      }

      const pageParsed = timelineEntries(instructions, seen, extractRow);
      const failed = Boolean(data?.error) || pageParsed.malformed;
      if (!failed) {
        seenAnyTimeline = true;
      }
      if (!failed && pageParsed.tweets.length > 0) {
        rows.push(...pageParsed.tweets);
        emptyPages = 0;
      } else if (!failed) {
        emptyPages += 1;
      }

      if (failed) {
        if (rows.length > 0 || seenAnyTimeline) break;
        const message = /^\d{3}$/.test(String(data?.error ?? ''))
          ? describeTwitterApiError('SearchTimeline', data.error)
          : 'SearchTimeline returned an incomplete or unrecognized timeline.';
        throw new CommandExecutionError(message, 'Check access to Twitter/X search.');
      }

      const terminated = Array.isArray(instructions)
        && instructions.some((ins) => ins?.type === 'TimelineTerminateTimeline');
      if (rows.length >= limit) break;
      if (terminated && pageParsed.tweets.length === 0) break;
      if (!pageParsed.nextCursor || cursors.has(pageParsed.nextCursor)) break;
      if (emptyPages >= (knownSeen ? 2 : 1)) break;
      cursor = pageParsed.nextCursor;
      cursors.add(cursor);
    }

    const posts = applyTopByEngagement(rows.slice(0, limit), kwargs['top-by-engagement']);
    if (!kwargs.coverage) return posts;
    return {
      posts,
      receipt: {
        observed_at: new Date().toISOString(),
        pages_fetched: pages,
        rows_seen: rows.length,
        rows_returned: posts.length,
      },
    };
  },
});

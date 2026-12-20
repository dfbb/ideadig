import { cli, Strategy } from '@jackwener/opencli/registry';
import { ArgumentError, AuthRequiredError, CommandExecutionError, EmptyResultError } from '@jackwener/opencli/errors';
import { normalizeCount, normalizeUnixSeconds, stripHtml } from './answer-normalize.js';
import { ANSWER_PATH_RE, parseAnswerTarget } from './answer-target.js';
import { normalizeZhihuHtml } from './rich-html.js';

const QUESTION_PATH_RE = /^\/question\/(\d+)\/?$/;
const QUESTION_API_PATH_RE = /^\/api\/v4\/questions\/(\d+)\/?$/;

function unwrapEvaluateResult(payload) {
  if (payload && typeof payload === 'object' && !Array.isArray(payload) && 'session' in payload && 'data' in payload) {
    return payload.data;
  }
  return payload;
}

function extractQuestionIdFromAnswerUrl(input) {
  const value = String(input ?? '').trim();
  if (!value) return '';
  try {
    const url = new URL(value);
    if (url.protocol !== 'https:' || (url.hostname !== 'www.zhihu.com' && url.hostname !== 'zhihu.com')) {
      return '';
    }
    return url.pathname.match(ANSWER_PATH_RE)?.[1]
      || url.pathname.match(QUESTION_PATH_RE)?.[1]
      || url.pathname.match(QUESTION_API_PATH_RE)?.[1]
      || '';
  } catch {
    return '';
  }
}

cli({
  site: 'zhihu',
  name: 'answer-detail',
  access: 'read',
  description: '知乎单个回答完整内容（保留富文本排版/图片/公式）',
  domain: 'www.zhihu.com',
  strategy: Strategy.COOKIE,
  args: [
    { name: 'id', required: true, positional: true, help: 'Answer ID, full Zhihu answer URL, or typed target (answer:<qid>:<aid>)' },
    { name: 'max-content', type: 'int', default: 0, help: 'Optional cap on content length in characters (0 = no truncation, return full rich HTML)' },
  ],
  columns: ['id', 'author', 'votes', 'comments', 'question_id', 'question_title', 'url', 'created_at', 'updated_at', 'content'],
  func: async (page, kwargs) => {
    const target = parseAnswerTarget(kwargs.id);
    if (!target) {
      throw new ArgumentError(
        'Answer ID must be a numeric id, a Zhihu answer URL, or answer:<qid>:<aid>',
        'Example: opencli zhihu answer-detail 1937205528846655537',
      );
    }
    const { answerId } = target;
    const rawMaxContent = kwargs['max-content'];
    const maxContent = rawMaxContent == null ? 0 : Number(rawMaxContent);
    if (!Number.isInteger(maxContent) || maxContent < 0) {
      throw new ArgumentError(
        '--max-content must be a non-negative integer (0 = no cap, full content)',
        'Example: --max-content 2000',
      );
    }

    try {
      await page.goto(`https://www.zhihu.com/answer/${answerId}`);
    } catch (err) {
      throw new CommandExecutionError(
        `Failed to open Zhihu answer ${answerId}: ${err instanceof Error ? err.message : String(err)}`,
        'Open the answer URL in Chrome and retry after the page is reachable.',
      );
    }

    const currentQuestionId = page.getCurrentUrl
      ? extractQuestionIdFromAnswerUrl(await page.getCurrentUrl().catch(() => ''))
      : '';
    const apiUrl = `https://www.zhihu.com/api/v4/answers/${answerId}?include=content,voteup_count,comment_count,author,created_time,updated_time,question`;
    const data = unwrapEvaluateResult(await page.evaluate(`
      (async () => {
        const r = await fetch(${JSON.stringify(apiUrl)}, { credentials: 'include' });
        if (!r.ok) return { __httpError: r.status };
        try {
          return await r.json();
        } catch (error) {
          return { __malformedJson: error instanceof Error ? error.message : String(error) };
        }
      })()
    `).catch((err) => {
      throw new CommandExecutionError(
        `Zhihu answer detail request failed: ${err instanceof Error ? err.message : String(err)}`,
        'Try again later or rerun with -v for more detail.',
      );
    }));

    if (!data || data.__httpError) {
      const status = data?.__httpError;
      if (status === 401 || status === 403) {
        throw new AuthRequiredError('www.zhihu.com', 'Failed to fetch Zhihu answer detail');
      }
      if (status === 404) {
        throw new EmptyResultError('zhihu answer-detail', `No Zhihu answer was found for ${answerId}.`);
      }
      throw new CommandExecutionError(
        status
          ? `Zhihu answer detail request failed (HTTP ${status})`
          : 'Zhihu answer detail request failed',
        'Try again later or rerun with -v for more detail',
      );
    }
    if (data.__malformedJson) {
      throw new CommandExecutionError(
        `Zhihu answer detail returned malformed JSON: ${data.__malformedJson}`,
        'Try again later or rerun with -v for more detail',
      );
    }
    if (typeof data !== 'object' || Array.isArray(data)) {
      throw new CommandExecutionError(
        'Zhihu answer detail returned a malformed payload',
        'Try again later or rerun with -v for more detail',
      );
    }
    if (data.error || data.error_msg || data.message) {
      throw new CommandExecutionError(
        `Zhihu answer detail returned an error payload: ${data.error?.message || data.error_msg || data.message}`,
        'Try again later or rerun with -v for more detail',
      );
    }
    if (!Object.prototype.hasOwnProperty.call(data, 'content')) {
      throw new CommandExecutionError(
        'Zhihu answer detail payload did not include answer content',
        'Try again later or rerun with -v for more detail',
      );
    }

    const question = data.question || {};
    const questionId = target.questionId
      || currentQuestionId
      || extractQuestionIdFromAnswerUrl(question.url)
      || (question.id == null ? '' : String(question.id));

    const normalized = normalizeZhihuHtml(data.content || '');
    const plain = stripHtml(data.content || '');
    const content = maxContent > 0 && plain.length > maxContent
      ? plain.substring(0, maxContent)
      : (normalized.html || plain);

    return [{
      id: answerId,
      author: data.author?.name || 'anonymous',
      votes: normalizeCount(data.voteup_count),
      comments: normalizeCount(data.comment_count),
      question_id: questionId,
      question_title: question.title || '',
      url: questionId
        ? `https://www.zhihu.com/question/${questionId}/answer/${answerId}`
        : `https://www.zhihu.com/answer/${answerId}`,
      created_at: normalizeUnixSeconds(data.created_time),
      updated_at: normalizeUnixSeconds(data.updated_time),
      html: normalized.html,
      plain_text: plain,
      images: normalized.images,
      content,
    }];
  },
});

export const __test__ = { extractQuestionIdFromAnswerUrl };

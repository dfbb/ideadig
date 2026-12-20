use crate::catalog::bundle::EmbeddedBundle;

/// Maps `@jackwener/opencli/*` export subpaths to canonical `sdk:<rel_path>` keys.
pub fn resolve_opencli_subpath(specifier: &str) -> Option<&'static str> {
    match specifier {
        "@jackwener/opencli/registry" => Some("sdk:registry-api.js"),
        "@jackwener/opencli/errors" => Some("sdk:errors.js"),
        "@jackwener/opencli/types" => Some("sdk:types.js"),
        "@jackwener/opencli/utils" => Some("sdk:utils.js"),
        "@jackwener/opencli/logger" => Some("sdk:logger.js"),
        "@jackwener/opencli/browser/page" => Some("sdk:browser/page.js"),
        "@jackwener/opencli/browser/utils" => Some("sdk:browser/utils.js"),
        "@jackwener/opencli/browser/cdp" => Some("sdk:browser/cdp.js"),
        "@jackwener/opencli/download" => Some("sdk:download/index.js"),
        "@jackwener/opencli/download/article-download" => Some("sdk:download/article-download.js"),
        "@jackwener/opencli/download/media-download" => Some("sdk:download/media-download.js"),
        "@jackwener/opencli/download/progress" => Some("sdk:download/progress.js"),
        "@jackwener/opencli/pipeline" => Some("sdk:pipeline/index.js"),
        _ => None,
    }
}

/// Maps vendor package specifiers to canonical `vendor:<file>` keys.
pub fn resolve_vendor_specifier(specifier: &str) -> Option<&'static str> {
    match specifier {
        "acorn" => Some("vendor:acorn.mjs"),
        "turndown" => Some("vendor:turndown.mjs"),
        "turndown-plugin-gfm" => Some("vendor:turndown-plugin-gfm.mjs"),
        "@mixmark-io/domino" => Some("vendor:domino.mjs"),
        "@mozilla/readability" => Some("vendor:Readability.js"),
        _ => None,
    }
}

/// Returns thin virtual JS shim source for SDK modules that cross into Rust host ops,
/// or `None` to load the unmodified file from `EmbeddedBundle` (`sdk/<rel_path>`).
pub fn load_sdk_module_source(rel_path: &str, bundle: &EmbeddedBundle) -> Option<String> {
    match rel_path {
        "browser/daemon-client.js" => Some(DAEMON_CLIENT_SHIM.to_string()),
        "pipeline/template.js" => Some(PIPELINE_TEMPLATE_SHIM.to_string()),
        "download/index.js" => Some(DOWNLOAD_INDEX_SHIM.to_string()),
        "download/article-download.js" => Some(ARTICLE_DOWNLOAD_SHIM.to_string()),
        "browser/article-extract.js" => Some(build_article_extract_shim(bundle)),
        "logger.js" => Some(LOGGER_SHIM.to_string()),
        "browser/cdp.js" => Some(CDP_STUB_SHIM.to_string()),
        "node-network.js" => Some(NODE_NETWORK_SHIM.to_string()),
        "browser/daemon-lifecycle.js" => Some(DAEMON_LIFECYCLE_SHIM.to_string()),
        _ => {
            let key = format!("sdk/{rel_path}");
            let bytes = bundle.get(&key)?;
            String::from_utf8(bytes.to_vec()).ok()
        }
    }
}

fn build_article_extract_shim(bundle: &EmbeddedBundle) -> String {
    let readability = bundle
        .get("vendor/Readability.js")
        .and_then(|b| std::str::from_utf8(b).ok())
        .unwrap_or("");
    let readerable = bundle
        .get("vendor/Readability-readerable.js")
        .and_then(|b| std::str::from_utf8(b).ok())
        .unwrap_or("");
    let r1 = serde_json::to_string(readability).unwrap_or_else(|_| "\"\"".to_string());
    let r2 = serde_json::to_string(readerable).unwrap_or_else(|_| "\"\"".to_string());

    format!(
        r#"
const READABILITY_SRC = {r1};
const READERABLE_SRC = {r2};

export const DEFAULT_FALLBACK_SELECTORS = [
  'main',
  '[role="main"]',
  '#main-content',
  '#main',
  '#content',
  '.content',
  'article',
  'body',
];
const MIN_FALLBACK_TEXT_LENGTH = 80;

export function buildExtractArticleJs(options = {{}}) {{
  const cleanSelectors = options.cleanSelectors ?? [];
  const fallbackSelectors = options.fallbackSelectors ?? DEFAULT_FALLBACK_SELECTORS;
  const force = !!options.force;
  const readabilityLit = JSON.stringify(READABILITY_SRC);
  const readerableLit = JSON.stringify(READERABLE_SRC);
  const cleanLit = JSON.stringify(cleanSelectors);
  const fallbackLit = JSON.stringify(fallbackSelectors);
  const forceLit = JSON.stringify(force);
  return [
    '(() => {{',
    '  const cleanSelectors = ' + cleanLit + ';',
    '  const fallbackSelectors = ' + fallbackLit + ';',
    '  const force = ' + forceLit + ';',
    '  const minFallbackText = ' + MIN_FALLBACK_TEXT_LENGTH + ';',
    '  const readabilitySrc = ' + readabilityLit + ';',
    '  const readerableSrc = ' + readerableLit + ';',
    '  function escapeHtml(s) {{',
    '    return String(s).replace(/[&<>]/g, c => ({{ "&": "&amp;", "<": "&lt;", ">": "&gt;" }}[c]));',
    '  }}',
    '  const ct = document.contentType || "";',
    '  if (ct && ct !== "text/html" && ct !== "application/xhtml+xml") {{',
    '    const body = document.body ? (document.body.textContent || "") : "";',
    '    return {{ source: "raw-text", html: "<pre>" + escapeHtml(body) + "</pre>", title: document.title || "" }};',
    '  }}',
    '  if (document.body) {{',
    '    const kids = document.body.children;',
    '    if (kids.length === 1 && kids[0] && kids[0].tagName === "PRE") {{',
    '      return {{ source: "pre", html: document.body.outerHTML, title: document.title || "" }};',
    '    }}',
    '  }}',
    '  const cloneDoc = document.cloneNode(true);',
    '  for (const sel of cleanSelectors) {{',
    '    try {{ for (const n of cloneDoc.querySelectorAll(sel)) n.remove(); }}',
    '    catch (e) {{}}',
    '  }}',
    '  const libs = (new Function(',
    '    readabilitySrc + "\\n" + readerableSrc + "\\nreturn {{" +',
    '    " Readability: typeof Readability !== \\"undefined\\" ? Readability : null," +',
    '    " isProbablyReaderable: typeof isProbablyReaderable !== \\"undefined\\" ? isProbablyReaderable : null" +',
    '    " }};"',
    '  ))();',
    '  const Readability = libs.Readability;',
    '  const isProbablyReaderable = libs.isProbablyReaderable;',
    '  const readerableOk = force || (typeof isProbablyReaderable === "function" ? isProbablyReaderable(cloneDoc) : true);',
    '  let article = null;',
    '  if (readerableOk && typeof Readability === "function") {{',
    '    try {{ article = new Readability(cloneDoc).parse(); }} catch (e) {{ article = null; }}',
    '  }}',
    '  if (article && article.content) {{',
    '    return {{',
    '      source: "readability",',
    '      html: article.content,',
    '      title: article.title || document.title || "",',
    '      byline: article.byline || undefined,',
    '      publishedTime: article.publishedTime || undefined,',
    '      siteName: article.siteName || undefined,',
    '    }};',
    '  }}',
    '  for (const sel of fallbackSelectors) {{',
    '    let el = null;',
    '    try {{ el = cloneDoc.querySelector(sel); }} catch (e) {{ continue; }}',
    '    if (!el) continue;',
    '    const text = (el.textContent || "").trim();',
    '    if (text.length < minFallbackText) continue;',
    '    return {{ source: "fallback", html: el.outerHTML, title: document.title || "" }};',
    '  }}',
    '  return null;',
    '}})()',
  ].join('\n');
}}

export async function extractArticle(page, options = {{}}) {{
  const js = buildExtractArticleJs(options);
  const raw = await page.evaluate(js);
  if (raw == null || typeof raw !== 'object') return null;
  if (typeof raw.html !== 'string' || typeof raw.source !== 'string') return null;
  return {{
    html: raw.html,
    title: typeof raw.title === 'string' ? raw.title : '',
    ...(raw.byline ? {{ byline: raw.byline }} : {{}}),
    ...(raw.publishedTime ? {{ publishedTime: raw.publishedTime }} : {{}}),
    ...(raw.siteName ? {{ siteName: raw.siteName }} : {{}}),
    source: raw.source,
  }};
}}
"#
    )
}

const LOGGER_SHIM: &str = r#"
function isVerbose() {
  return !!process.env.OPENCLI_VERBOSE;
}
export const log = {
  info(msg) { globalThis.__webcli_log('info', String(msg)); },
  status(msg) { globalThis.__webcli_log('info', String(msg)); },
  success(msg) { globalThis.__webcli_log('info', String(msg)); },
  warn(msg) { globalThis.__webcli_log('warn', String(msg)); },
  error(msg) { globalThis.__webcli_log('error', String(msg)); },
  verbose(msg) { if (isVerbose()) globalThis.__webcli_log('debug', `[verbose] ${msg}`); },
  debug(msg) { this.verbose(msg); },
  step(stepNum, total, op, preview = '') {
    globalThis.__webcli_log('debug', `[${stepNum}/${total}] ${op}${preview}`);
  },
  stepResult(summary) {
    globalThis.__webcli_log('debug', `-> ${summary}`);
  },
};
export default log;
"#;

const DAEMON_CLIENT_SHIM: &str = r#"
import { assertBrowserDispatch, browserCommandScope } from './command-scope.js';
import { BrowserConnectError, SessionBusyError, TimeoutError } from '../errors.js';
export { isUnknownOutcomeError } from './errors.js';

export const MIN_JOURNAL_EXTENSION_VERSION = '1.0.22';

export function generateRunId() {
  return `run_w${globalThis.crypto.randomUUID().replace(/-/g, '')}`;
}

export function setDaemonRunContext(ctx) {
  browserCommandScope().lease = ctx;
}

export function clearDaemonRunContext(runId) {
  const scope = browserCommandScope();
  if (scope.lease?.runId === runId) scope.lease = null;
}

export function setDaemonCommandTimeoutSeconds(seconds) {
  browserCommandScope().timeout = typeof seconds === 'number' && seconds > 0 ? Math.ceil(seconds) : null;
}

export function supportsCommandJournal(version, compatRange) {
  if (!compatRange || !version) return false;
  const a = String(version).replace(/^v/, '').split('-')[0].split('.').map(Number);
  const b = MIN_JOURNAL_EXTENSION_VERSION.split('.').map(Number);
  if (a.length < 3 || a.some(Number.isNaN)) return false;
  for (let i = 0; i < 3; i++) {
    const d = a[i] - (b[i] ?? 0);
    if (d !== 0) return d > 0;
  }
  return true;
}

export class BrowserCommandError extends Error {
  constructor(message, code, hint) {
    super(message);
    this.name = 'BrowserCommandError';
    this.code = code;
    this.hint = hint;
  }
}

async function sendCommandRaw(action, params = {}) {
  assertBrowserDispatch();
  const scope = browserCommandScope();
  const merged = {
    ...params,
    ...(scope.lease ? scope.lease : {}),
  };
  if (scope.timeout && merged.timeout === undefined) {
    merged.timeout = scope.timeout;
  }
  const raw = await globalThis.__webcli_send_command(String(action), JSON.stringify(merged));
  const res = JSON.parse(raw);
  if (res.ok) return res;

  if (res.errorKind === 'SessionBusy') {
    const err = new SessionBusyError(res.error || 'The site session is busy.', res.hint);
    err.session = res.session;
    err.holderCommand = res.holderCommand;
    throw err;
  }
  if (res.errorKind === 'BrowserConnect') {
    throw new BrowserConnectError(res.error || 'Browser connect error', res.hint, res.connectKind || 'unknown');
  }
  if (res.errorKind === 'DiskAccessDenied') {
    const err = new Error(res.error || 'Disk access denied');
    err.__webcliDiskDenied = true;
    err.deniedPath = res.path;
    err.deniedOp = res.op;
    throw err;
  }
  if (res.errorKind === 'Timeout') {
    const err = new TimeoutError(res.label || action, res.seconds || 60);
    if (res.outcomeUnknown) {
      err.outcome = 'unknown';
      err.code = 'command_result_unknown';
    }
    throw err;
  }
  throw new BrowserCommandError(res.error || 'Browser command failed', res.code, res.hint);
}

export async function sendCommand(action, params = {}) {
  const result = await sendCommandRaw(action, params);
  return result.data;
}

export async function sendCommandFull(action, params = {}) {
  const result = await sendCommandRaw(action, params);
  return {
    data: result.data,
    page: result.page,
  };
}

export async function bindTab(session, opts = {}) {
  return sendCommand('bind', { session, surface: 'browser', ...opts });
}

export async function releaseSiteSessionLease(params) {
  try {
    await sendCommand('lease-release', {
      runId: params.runId,
      session: params.session,
      surface: params.surface,
    });
  } catch (_) {}
}

export async function acquireSiteSlot(params) {
  return sendCommand('slot-acquire', { ...params, timeoutMs: params.waitMs });
}

export async function fetchDaemonStatus() { return null; }
export async function getDaemonHealth() { return { ok: true }; }
export async function requestDaemonShutdown() { return false; }
"#;

const PIPELINE_TEMPLATE_SHIM: &str = r#"
import { expressionSpans, referencesRow, sourceReads, splitTopLevel } from './expression.js';
import { isRecord } from '../utils.js';
import { ArgumentError } from '../errors.js';
import { log } from '../logger.js';

export function prepareTemplate(template, requiredFor) {
  if (typeof template !== 'string' || !template.includes('${{')) {
    return {
      render: () => template,
      referencesRow: () => false,
    };
  }
  const parts = Array.from(expressionSpans(template));
  const single =
    parts.length === 1 &&
    !template.slice(0, parts[0].start).trim() &&
    !template.slice(parts[0].end).trim();
  function read(expr, ctx) {
    const value = evalExpr(expr, ctx);
    if (requiredFor && value == null) {
      throw new ArgumentError(
        `${requiredFor} contains an unresolved template value.`,
        'Supply the missing field or set an explicit default.',
      );
    }
    return value;
  }
  return {
    referencesRow: () => parts.some(({ expr }) => referencesRow(expr)),
    render: (ctx) => {
      if (single) return read(parts[0].expr, ctx);
      let result = '';
      let cursor = 0;
      for (const { start, end, expr } of parts) {
        result += template.slice(cursor, start) + String(read(expr, ctx));
        cursor = end;
      }
      return result + template.slice(cursor);
    },
  };
}

export function render(template, ctx) {
  return prepareTemplate(template).render(ctx);
}

export function evalExpr(expr, ctx) {
  const args = ctx.args ?? {};
  const item = ctx.item ?? {};
  const data = ctx.data;
  const root = ctx.root;
  const index = ctx.index ?? 0;
  const pipeSegments = expr.includes('|') ? splitTopLevel(expr, '|') : [expr];
  if (pipeSegments.length > 1) {
    let result = evalExpr(pipeSegments[0], ctx);
    for (let i = 1; i < pipeSegments.length; i++) {
      result = applyFilter(pipeSegments[i], result);
    }
    return result;
  }
  const strLit = expr.match(/^'([^'\\]*)'$|^"([^"\\]*)"$/);
  if (strLit) return strLit[1] ?? strLit[2];
  if (/^\d+(\.\d+)?$/.test(expr)) return Number(expr);
  const resolved = resolvePath(expr, { args, item, data, root, index });
  if (resolved !== null && resolved !== undefined) return resolved;
  return evalJsExpr(expr, { args, item, data, root, index });
}

function getFilenamePath(value) {
  if (!/^[a-z][a-z\d+.-]*:\/\//i.test(value)) return value;
  let segment;
  try {
    const pathname = new URL(value).pathname.replace(/\/+$/, '');
    segment = pathname.slice(pathname.lastIndexOf('/') + 1);
  } catch {
    return value;
  }
  try {
    const decoded = decodeURIComponent(segment);
    return /[/\\\0]/.test(decoded) ? segment : decoded;
  } catch {
    return segment;
  }
}

function applyFilter(filterExpr, value) {
  const match = filterExpr.match(/^(\w+)(?:\((.+)\))?$/);
  if (!match) return value;
  const [, name, rawArgs] = match;
  const filterArg = rawArgs?.replace(/^['"]|['"]$/g, '') ?? '';
  switch (name) {
    case 'default': {
      if (value === null || value === undefined || value === '') {
        const intVal = parseInt(filterArg, 10);
        if (!Number.isNaN(intVal) && String(intVal) === filterArg.trim()) return intVal;
        return filterArg;
      }
      return value;
    }
    case 'join':
      return Array.isArray(value) ? value.join(rawArgs === undefined ? ', ' : filterArg) : value;
    case 'upper':
      return typeof value === 'string' ? value.toUpperCase() : value;
    case 'lower':
      return typeof value === 'string' ? value.toLowerCase() : value;
    case 'trim':
      return typeof value === 'string' ? value.trim() : value;
    case 'truncate': {
      const n = parseInt(filterArg, 10) || 50;
      return typeof value === 'string' && value.length > n ? `${value.slice(0, n)}...` : value;
    }
    case 'replace': {
      if (typeof value !== 'string' || rawArgs === undefined) return value;
      const [from, to] = splitTopLevel(rawArgs, ',').map((s) => s.replace(/^['"]|['"]$/g, ''));
      return to === undefined ? value : value.replaceAll(from, to);
    }
    case 'keys':
      return value && typeof value === 'object' ? Object.keys(value) : value;
    case 'length':
      return Array.isArray(value) ? value.length : typeof value === 'string' ? value.length : value;
    case 'first':
      return Array.isArray(value) ? value[0] : value;
    case 'last':
      return Array.isArray(value) ? value[value.length - 1] : value;
    case 'json':
      return JSON.stringify(value ?? null);
    case 'slugify':
      return typeof value === 'string'
        ? value.toLowerCase().replace(/[^\p{L}\p{N}]+/gu, '-').replace(/^-|-$/g, '')
        : value;
    case 'sanitize':
      return typeof value === 'string' ? value.replace(/[<>:"/\\|?*\x00-\x1f]/g, '_') : value;
    case 'ext': {
      if (typeof value !== 'string') return value;
      const filenamePath = getFilenamePath(value);
      const lastDot = filenamePath.lastIndexOf('.');
      const lastSlash = Math.max(filenamePath.lastIndexOf('/'), filenamePath.lastIndexOf('\\'));
      return lastDot > lastSlash ? filenamePath.slice(lastDot) : '';
    }
    case 'basename': {
      if (typeof value !== 'string') return value;
      const filenamePath = getFilenamePath(value);
      const parts = filenamePath.split(/[/\\]/);
      return parts[parts.length - 1] || filenamePath;
    }
    case 'urlencode':
      return typeof value === 'string' ? encodeURIComponent(value) : value;
    case 'urldecode':
      return typeof value === 'string' ? decodeURIComponent(value) : value;
    default:
      return value;
  }
}

export function resolvePath(pathStr, ctx) {
  const args = ctx.args ?? {};
  const item = ctx.item ?? {};
  const data = ctx.data;
  const root = ctx.root;
  const index = ctx.index ?? 0;
  const parts = pathStr.split('.');
  const rootName = parts[0];
  let obj;
  let rest;
  if (rootName === 'args') { obj = args; rest = parts.slice(1); }
  else if (rootName === 'item') { obj = item; rest = parts.slice(1); }
  else if (rootName === 'data') { obj = data; rest = parts.slice(1); }
  else if (rootName === 'root') { obj = root; rest = parts.slice(1); }
  else if (rootName === 'index') return parts.length === 1 ? index : null;
  else { obj = item; rest = parts; }
  for (const part of rest) {
    if (isRecord(obj)) obj = Object.hasOwn(obj, part) ? obj[part] : undefined;
    else if (Array.isArray(obj) && /^\d+$/.test(part)) obj = obj[parseInt(part, 10)];
    else return null;
  }
  return obj;
}

const FORBIDDEN_EXPR_PATTERNS = /\b(constructor|__proto__|prototype|globalThis|process|require|import|eval)\b/;
const MAX_READS_CACHE_SIZE = 256;
const _readsCache = new Map();

function getExprReads(expr) {
  const cached = _readsCache.get(expr);
  if (cached) return cached;
  const reads = sourceReads(expr);
  if (_readsCache.size >= MAX_READS_CACHE_SIZE) {
    const firstKey = _readsCache.keys().next().value;
    if (firstKey !== undefined) _readsCache.delete(firstKey);
  }
  _readsCache.set(expr, reads);
  return reads;
}

function serializeBindings(ctx, reads) {
  try {
    return JSON.stringify(
      {
        args: ctx.args ?? {},
        item: ctx.item ?? {},
        data: reads.data ? ctx.data : undefined,
        root: reads.root ? ctx.root : undefined,
        index: ctx.index ?? 0,
      },
      (_key, value) => (typeof value === 'bigint' ? value.toString() : value),
    );
  } catch (err) {
    log.warn(`[pipeline/template] Cannot serialize input: ${err instanceof Error ? err.message : String(err)}`);
    return '{"args":{},"item":{},"index":0}';
  }
}

function evalJsExpr(expr, ctx) {
  if (expr.length > 2000 || FORBIDDEN_EXPR_PATTERNS.test(expr)) return undefined;
  try {
    const reads = getExprReads(expr);
    const bindingsJson = serializeBindings(ctx, reads);
    const raw = globalThis.__webcli_eval_expr(expr, bindingsJson, !!reads.writes);
    const res = JSON.parse(raw);
    if (!res.hasValue) return undefined;
    return JSON.parse(res.json);
  } catch {
    return undefined;
  }
}

export function normalizeEvaluateSource(source) {
  const stripped = source.trim();
  if (!stripped) return '() => undefined';
  if (stripped.startsWith('(') && stripped.endsWith(')()')) return `() => (${stripped})`;
  if (/^(async\s+)?\([^)]*\)\s*=>/.test(stripped)) return stripped;
  if (/^(async\s+)?[A-Za-z_][A-Za-z0-9_]*\s*=>/.test(stripped)) return stripped;
  if (stripped.startsWith('function ') || stripped.startsWith('async function ')) return stripped;
  return `() => (${stripped})`;
}
"#;

const DOWNLOAD_INDEX_SHIM: &str = r#"
import * as fs from 'node:fs';
import * as path from 'node:path';
import * as os from 'node:os';
import { URL } from 'node:url';
import { cookieHeaderForUrl } from '../browser/cookies.js';
export { formatCookieHeader } from '../browser/cookies.js';
import { getErrorMessage } from '../errors.js';

export function checkYtdlp() {
  return false;
}

const VIDEO_PLATFORM_DOMAINS = [
  'youtube.com', 'youtu.be', 'bilibili.com', 'twitter.com',
  'x.com', 'tiktok.com', 'vimeo.com', 'twitch.tv',
];
const IMAGE_EXTENSIONS = new Set(['.jpg', '.jpeg', '.png', '.gif', '.webp', '.svg', '.ico', '.bmp', '.avif']);
const VIDEO_EXTENSIONS = new Set(['.mp4', '.webm', '.avi', '.mov', '.mkv', '.flv', '.m3u8', '.ts']);
const DOC_EXTENSIONS = new Set(['.html', '.htm', '.json', '.xml', '.txt', '.md', '.markdown']);

function isVideoPlatformUrl(url) {
  try {
    const host = new URL(url).hostname.toLowerCase();
    return VIDEO_PLATFORM_DOMAINS.some((d) => host === d || host.endsWith(`.${d}`));
  } catch {
    return false;
  }
}

function urlPathForExtension(url) {
  try { return new URL(url).pathname; }
  catch { return url.split(/[?#]/, 1)[0]; }
}

export function detectContentType(url, contentType) {
  if (contentType) {
    if (contentType.startsWith('image/')) return 'image';
    if (contentType.startsWith('video/')) return 'video';
    if (contentType.startsWith('text/') || contentType.includes('json') || contentType.includes('xml')) return 'document';
  }
  const ext = path.extname(urlPathForExtension(url)).toLowerCase();
  if (IMAGE_EXTENSIONS.has(ext)) return 'image';
  if (VIDEO_EXTENSIONS.has(ext)) return 'video';
  if (isVideoPlatformUrl(url)) return 'video';
  if (DOC_EXTENSIONS.has(ext)) return 'document';
  return 'binary';
}

export function requiresYtdlp(url) {
  return isVideoPlatformUrl(url);
}

export function resolveRedirectUrl(currentUrl, location) {
  return new URL(location, currentUrl).toString();
}

const PUBLIC_DOWNLOAD_HEADERS = new Set(['accept', 'accept-language', 'user-agent', 'range']);

function publicDownloadHeaders(headers) {
  const out = {};
  for (const [k, v] of Object.entries(headers || {})) {
    if (PUBLIC_DOWNLOAD_HEADERS.has(k.toLowerCase())) out[k] = v;
  }
  return out;
}

export async function httpDownload(url, destPath, options = {}, redirectCount = 0) {
  const {
    cookies,
    browserCookies,
    headers = {},
    timeout = 30000,
    maxRedirects = 10,
    includeContentType = false,
  } = options;
  if (options.allowHttpUrl && !options.allowHttpUrl(url)) {
    return { success: false, size: 0, error: 'Download URL is outside the allowed media sources' };
  }
  const hdrList = [];
  for (const [k, v] of Object.entries(headers || {})) {
    if (browserCookies && k.toLowerCase() === 'cookie') continue;
    if (v !== undefined) hdrList.push([k, String(v)]);
  }
  const cookie = browserCookies ? cookieHeaderForUrl(browserCookies, url) : cookies;
  const raw = await globalThis.__webcli_http_download(JSON.stringify({
    url,
    destPath,
    headers: hdrList,
    cookie: cookie || undefined,
    timeoutMs: timeout,
    includeContentType,
  }));
  const res = JSON.parse(raw);
  if (res.diskDenied) {
    const err = new Error(res.error || 'Disk access denied');
    err.__webcliDiskDenied = true;
    err.deniedPath = res.deniedPath || destPath;
    err.deniedOp = 'write';
    throw err;
  }
  if (res.redirectLocation) {
    if (redirectCount >= maxRedirects) {
      return { success: false, size: 0, error: `Too many redirects (> ${maxRedirects})` };
    }
    const redirectUrl = resolveRedirectUrl(url, res.redirectLocation);
    let sameOrigin = false;
    try {
      sameOrigin = new URL(url).origin === new URL(redirectUrl).origin;
    } catch {
      sameOrigin = false;
    }
    const redirectOptions = sameOrigin
      ? options
      : {
          ...options,
          cookies: undefined,
          browserCookies: undefined,
          headers: publicDownloadHeaders(headers),
        };
    return httpDownload(redirectUrl, destPath, redirectOptions, redirectCount + 1);
  }
  return res;
}

export function exportCookiesToNetscape(cookies, filePath) {
  const lines = [
    '# Netscape HTTP Cookie File',
    '# https://curl.se/docs/http-cookies.html',
    '# This is a generated file!  Do not edit.',
    '',
  ];
  for (const cookie of cookies) {
    const domain = cookie.domain;
    const includeSubdomains = domain.startsWith('.') ? 'TRUE' : 'FALSE';
    const cookiePath = cookie.path || '/';
    if (/[\t\n\r]/.test(domain) || /[\t\n\r]/.test(cookiePath)) continue;
    const secure = cookie.secure ? 'TRUE' : 'FALSE';
    const expiry = typeof cookie.expirationDate === 'number' && cookie.expirationDate > 0
      ? Math.floor(cookie.expirationDate)
      : Math.floor(Date.now() / 1000) + 86400 * 365;
    const safeName = cookie.name.replace(/[\t\n\r]/g, '');
    const safeValue = cookie.value.replace(/[\t\n\r]/g, '');
    lines.push(`${domain}\t${includeSubdomains}\t${cookiePath}\t${secure}\t${expiry}\t${safeName}\t${safeValue}`);
  }
  fs.mkdirSync(path.dirname(filePath), { recursive: true });
  fs.writeFileSync(filePath, lines.join('\n'), { encoding: 'utf8', mode: 0o600 });
}

export async function ytdlpDownload() {
  const info = JSON.parse(globalThis.__webcli_unsupported_capability('yt-dlp subprocess execution is not supported in embedded runtime'));
  const err = new Error(info.reason);
  err.__webcliUnsupportedCapability = true;
  err.site = info.site;
  err.command = info.command;
  err.reason = info.reason;
  throw err;
}

export async function saveDocument(content, destPath, format = 'markdown', metadata) {
  try {
    const dir = path.dirname(destPath);
    fs.mkdirSync(dir, { recursive: true });
    let output;
    if (format === 'json') {
      output = JSON.stringify({ ...metadata, content }, null, 2);
    } else if (format === 'markdown') {
      const frontmatter = metadata
        ? `---\n${Object.entries(metadata).map(([k, v]) => `${k}: ${JSON.stringify(v)}`).join('\n')}\n---\n\n`
        : '';
      output = frontmatter + content;
    } else {
      output = content;
    }
    fs.writeFileSync(destPath, output, 'utf-8');
    return { success: true, size: Buffer.byteLength(output, 'utf-8') };
  } catch (err) {
    if (err && err.__webcliDiskDenied) throw err;
    return { success: false, size: 0, error: getErrorMessage(err) };
  }
}

const WINDOWS_RESERVED_NAME = /^(con|prn|aux|nul|com[1-9¹²³]|lpt[1-9¹²³])(?:\.|$)/i;
export function sanitizeFilename(name, maxLength = 200) {
  if (maxLength <= 0) return '';
  const cleaned = name.replace(/[<>:"/\\|?*\x00-\x1f\s]+/g, '_').replace(/_+/g, '_').replace(/^_|_$/g, '');
  const shorten = (value) => value.slice(0, maxLength).replace(/[\uD800-\uDBFF]$/, '').replace(/\.+$/, '');
  const safe = shorten(cleaned);
  return WINDOWS_RESERVED_NAME.test(safe) ? shorten(`_${safe}`) : safe;
}

export function generateFilename(url, index, extension) {
  try {
    const parsedUrl = new URL(url);
    const basename = path.basename(parsedUrl.pathname);
    if (basename && basename !== '/' && basename.includes('.')) {
      const filename = sanitizeFilename(basename);
      if (filename) return filename;
    }
    const ext = extension || detectExtension(url);
    const hostname = parsedUrl.hostname.replace(/^www\./, '');
    return sanitizeFilename(`${hostname}_${index + 1}${ext}`);
  } catch {
    return sanitizeFilename(`download_${index + 1}${extension || '.bin'}`);
  }
}

function detectExtension(url) {
  switch (detectContentType(url)) {
    case 'image': return '.jpg';
    case 'video': return '.mp4';
    case 'document': return '.md';
    default: return '.bin';
  }
}

export function getTempDir() {
  return path.join(os.tmpdir(), 'opencli-download');
}
"#;

const ARTICLE_DOWNLOAD_SHIM: &str = r#"
import { createHash } from 'node:crypto';
import * as fs from 'node:fs';
import * as path from 'node:path';
import TurndownService from 'turndown';
import { gfm } from 'turndown-plugin-gfm';
import { httpDownload, sanitizeFilename } from './index.js';
import { formatBytes } from './progress.js';

const IMAGE_CONCURRENCY = 5;
const IMAGE_EXT_BY_CONTENT_TYPE = {
  'image/avif': 'avif', 'image/bmp': 'bmp', 'image/gif': 'gif', 'image/jpeg': 'jpg',
  'image/png': 'png', 'image/svg+xml': 'svg', 'image/webp': 'webp', 'image/x-icon': 'ico',
};
const RELIABLE_IMAGE_EXTENSIONS = new Set(['avif', 'bmp', 'gif', 'ico', 'jpeg', 'jpg', 'png', 'svg', 'webp']);
const DEFAULT_LABELS = { author: '作者', publishTime: '发布时间', sourceUrl: '原文链接' };
const STRIPPED_TAGS = [
  'script', 'style', 'noscript', 'canvas', 'form', 'button',
  'dialog', 'header', 'footer', 'nav', 'aside',
];

function createTurndown(configure, cleanSelectors) {
  const td = new TurndownService({ headingStyle: 'atx', codeBlockStyle: 'fenced', bulletListMarker: '-' });
  td.use(gfm);
  td.remove(STRIPPED_TAGS);
  td.addRule('rowlessTable', {
    filter: (node) => node.nodeName === 'TABLE' && !node.rows?.length,
    replacement: (content) => (content.trim() ? `\n\n${content.trim()}\n\n` : ''),
  });
  td.addRule('canonicalStrikethrough', {
    filter: (node) => ['DEL', 'S', 'STRIKE'].includes(node.nodeName),
    replacement: (content) => `~~${content}~~`,
  });
  td.addRule('stripSvg', {
    filter: (node) => node.nodeName === 'svg' || node.nodeName === 'SVG',
    replacement: () => '',
  });
  td.addRule('linebreak', { filter: 'br', replacement: () => '\n' });
  td.addRule('ignoreBase64Images', {
    filter: (node) => node.nodeName === 'IMG' && (node.getAttribute?.('src') ?? '').startsWith('data:'),
    replacement: () => '',
  });
  td.addRule('videoElement', {
    filter: (node) => node.nodeName === 'VIDEO',
    replacement: (_content, node) => {
      const src = node.getAttribute('src') || node.querySelector('source')?.getAttribute('src') || '';
      if (!src) return '';
      const poster = node.getAttribute('poster') || '';
      return `\n<video src="${src}" controls${poster ? ` poster="${poster}"` : ''}></video>\n`;
    },
  });
  td.addRule('audioElement', {
    filter: (node) => node.nodeName === 'AUDIO',
    replacement: (_content, node) => {
      const src = node.getAttribute('src') || node.querySelector('source')?.getAttribute('src') || '';
      return src ? `\n<audio src="${src}" controls></audio>\n` : '';
    },
  });
  td.addRule('iframeToLink', {
    filter: (node) => node.nodeName === 'IFRAME',
    replacement: (_content, node) => {
      const src = node.getAttribute('src') || '';
      if (!src) return '';
      const title = node.getAttribute('title') || 'Embedded content';
      return `\n[${title}](${src})\n`;
    },
  });
  const selectorRules = (cleanSelectors ?? []).map((sel) => sel.trim()).filter(Boolean);
  if (selectorRules.length > 0) {
    td.addRule('cleanSelectors', {
      filter: (node) => {
        const match = node.matches;
        if (typeof match !== 'function') return false;
        return selectorRules.some((sel) => { try { return match.call(node, sel); } catch { return false; } });
      },
      replacement: () => '',
    });
  }
  if (configure) configure(td);
  return td;
}

function convertToMarkdown(contentHtml, codeBlocks, configure, cleanSelectors) {
  const td = createTurndown(configure, cleanSelectors);
  let md = td.turndown(contentHtml);
  codeBlocks.forEach((block, i) => {
    const placeholder = `CODEBLOCK-PLACEHOLDER-${i}`;
    const fenced = `\n\`\`\`${block.lang}\n${block.code}\n\`\`\`\n`;
    md = md.replace(placeholder, () => fenced);
  });
  md = md.replace(/\u00a0/g, ' ');
  md = md.replace(/^[ \t]*[-·][ \t]*$/gm, '');
  md = md.replace(/^[ \t]+$/gm, '');
  md = md.replace(/[ \t]+$/gm, '');
  md = md.replace(/\n{3,}/g, '\n\n');
  return md;
}

function replaceImageUrls(md, urlMap) {
  return md.replace(/!\[([^\]]*)\]\(([^)]+)\)/g, (match, alt, imgUrl) => {
    const local = urlMap[imgUrl];
    return local ? `![${alt}](${local})` : match;
  });
}

function defaultDetectImageExt(url) {
  const extMatch = url.match(/\.(\w{3,4})(?:\?|$)/);
  return extMatch ? extMatch[1] : 'jpg';
}

function normalizeImageExt(value) {
  const ext = value.replace(/^\./, '').toLowerCase();
  return /^[a-z0-9]{2,5}$/.test(ext) ? ext : 'jpg';
}

function reliableImageExt(url) {
  try {
    const ext = path.extname(new URL(url).pathname).slice(1).toLowerCase();
    return RELIABLE_IMAGE_EXTENSIONS.has(ext) ? ext : '';
  } catch { return ''; }
}

async function downloadImages(imgUrls, imgDir, headers, detectExt, requireContentType = false) {
  const urlMap = {};
  if (imgUrls.length === 0) return urlMap;
  const detect = detectExt || defaultDetectImageExt;
  const uniqueUrls = [...new Set(imgUrls)];
  for (let i = 0; i < uniqueUrls.length; i += IMAGE_CONCURRENCY) {
    const batch = uniqueUrls.slice(i, i + IMAGE_CONCURRENCY);
    const results = await Promise.all(batch.map(async (rawUrl, j) => {
      const index = i + j + 1;
      const imgUrl = rawUrl.startsWith('//') ? `https:${rawUrl}` : rawUrl;
      const baseName = `img_${String(index).padStart(3, '0')}`;
      const guessedExt = requireContentType ? normalizeImageExt(detect(imgUrl)) : detect(imgUrl);
      const guessedPath = path.join(imgDir, `${baseName}.${guessedExt}`);
      try {
        const result = await httpDownload(imgUrl, guessedPath, {
          headers,
          timeout: 15000,
          includeContentType: requireContentType,
        });
        if (result.success) {
          const responseExt = IMAGE_EXT_BY_CONTENT_TYPE[result.contentType || ''];
          if (requireContentType && !responseExt) {
            await fs.promises.rm(guessedPath, { force: true });
            return null;
          }
          const finalUrlExt = requireContentType ? reliableImageExt(result.finalUrl || imgUrl) : '';
          const actualExt = requireContentType ? finalUrlExt || responseExt : guessedExt;
          const filename = `${baseName}.${actualExt}`;
          if (actualExt !== guessedExt) {
            const actualPath = path.join(imgDir, filename);
            await fs.promises.rm(actualPath, { force: true });
            await fs.promises.rename(guessedPath, actualPath);
          }
          return { remoteUrl: rawUrl, localPath: `images/${filename}` };
        }
      } catch {
        await fs.promises.rm(guessedPath, { force: true }).catch(() => undefined);
      }
      return null;
    }));
    for (const r of results) {
      if (r) urlMap[r.remoteUrl] = r.localPath;
    }
  }
  return urlMap;
}

export async function downloadArticle(data, options = {}) {
  const {
    output = './articles',
    downloadImages: shouldDownloadImages = true,
    imageHeaders,
    maxTitleLength = 80,
    configureTurndown,
    detectImageExt,
    requireImageContentType = false,
    frontmatterLabels,
    cleanSelectors,
    stdout = false,
  } = options;
  const labels = { ...DEFAULT_LABELS, ...frontmatterLabels };

  if (!data.title) {
    return [{ title: 'Error', author: '-', publish_time: '-', status: 'failed — no title', size: '-', saved: '-' }];
  }
  if (!data.contentHtml) {
    return [{ title: data.title, author: data.author || '-', publish_time: data.publishTime || '-', status: 'failed — no content', size: '-', saved: '-' }];
  }

  let markdown = convertToMarkdown(data.contentHtml, data.codeBlocks || [], configureTurndown, cleanSelectors);
  const safeTitle = sanitizeFilename(data.title, maxTitleLength)
    || `untitled-${createHash('sha256').update(data.sourceUrl || `${data.title}\n${data.contentHtml}`).digest('hex').slice(0, 12)}`;

  const inMemory = !!stdout || globalThis.__webcli_should_capture_article_in_memory();

  if (!inMemory && shouldDownloadImages && data.imageUrls && data.imageUrls.length > 0) {
    const articleDir = path.join(output, safeTitle);
    fs.mkdirSync(articleDir, { recursive: true });
    const imagesDir = path.join(articleDir, 'images');
    fs.mkdirSync(imagesDir, { recursive: true });
    const urlMap = await downloadImages(data.imageUrls, imagesDir, imageHeaders, detectImageExt, requireImageContentType);
    markdown = replaceImageUrls(markdown, urlMap);
  }

  const headerLines = [`# ${data.title}`];
  if (data.author) headerLines.push(`> ${labels.author}: ${data.author}`);
  if (data.publishTime) headerLines.push(`> ${labels.publishTime}: ${data.publishTime}`);
  if (data.sourceUrl) headerLines.push(`> ${labels.sourceUrl}: ${data.sourceUrl}`);
  const frontmatter = headerLines.join('\n') + '\n\n---\n\n';
  const fullContent = frontmatter + markdown;
  const size = Buffer.byteLength(fullContent, 'utf-8');

  if (inMemory) {
    const row = {
      title: data.title,
      author: data.author || '-',
      publish_time: data.publishTime || '-',
      status: 'success',
      size: formatBytes(size),
      saved: '-',
      markdown: fullContent,
    };
    globalThis.__webcli_capture_article(JSON.stringify(row));
    return [row];
  }

  const articleDir = path.join(output, safeTitle);
  fs.mkdirSync(articleDir, { recursive: true });
  const filePath = path.join(articleDir, `${safeTitle}.md`);
  fs.writeFileSync(filePath, fullContent, 'utf-8');
  return [{
    title: data.title,
    author: data.author || '-',
    publish_time: data.publishTime || '-',
    status: 'success',
    size: formatBytes(size),
    saved: filePath,
  }];
}
"#;

const CDP_STUB_SHIM: &str = r#"
function unsupported() {
  const info = JSON.parse(globalThis.__webcli_unsupported_capability('Direct JS CDPPage is replaced by Rust browser bridge'));
  const err = new Error(info.reason);
  err.__webcliUnsupportedCapability = true;
  err.site = info.site;
  err.command = info.command;
  err.reason = info.reason;
  throw err;
}
export class CDPPage { constructor() { unsupported(); } }
export function connectCDP() { unsupported(); }
"#;

const NODE_NETWORK_SHIM: &str = r#"
export async function fetchWithNodeNetwork(input, init) {
  return globalThis.fetch(input, init);
}
"#;

const DAEMON_LIFECYCLE_SHIM: &str = r#"
export async function ensureBrowserBridgeReady() {
  return { ok: true, status: { extensionVersion: '1.0.28', extensionCompatRange: '>=1.0.22' } };
}
"#;

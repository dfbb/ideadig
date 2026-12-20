import * as fs from 'node:fs';
import { createRequire } from 'node:module';
const requireFromHere = createRequire(import.meta.url);
let cachedSources = null;
function readabilitySources() {
    if (cachedSources) return cachedSources;
    const readabilityPath = requireFromHere.resolve('@mozilla/readability/Readability.js');
    const readerablePath = requireFromHere.resolve('@mozilla/readability/Readability-readerable.js');
    cachedSources = {
        readability: fs.readFileSync(readabilityPath, 'utf8'),
        readerable: fs.readFileSync(readerablePath, 'utf8')
    };
    return cachedSources;
}
export const DEFAULT_FALLBACK_SELECTORS = [
    'main',
    '[role="main"]',
    '#main-content',
    '#main',
    '#content',
    '.content',
    'article',
    'body'
];
const MIN_FALLBACK_TEXT_LENGTH = 80;
export function buildExtractArticleJs(options = {}) {
    const { readability, readerable } = readabilitySources();
    const cleanSelectors = options.cleanSelectors ?? [];
    const fallbackSelectors = options.fallbackSelectors ?? DEFAULT_FALLBACK_SELECTORS;
    const force = !!options.force;
    const readabilityLit = JSON.stringify(readability);
    const readerableLit = JSON.stringify(readerable);
    const cleanLit = JSON.stringify(cleanSelectors);
    const fallbackLit = JSON.stringify(fallbackSelectors);
    const forceLit = JSON.stringify(force);
    return [
        '(() => {',
        '  const cleanSelectors = ' + cleanLit + ';',
        '  const fallbackSelectors = ' + fallbackLit + ';',
        '  const force = ' + forceLit + ';',
        '  const minFallbackText = ' + MIN_FALLBACK_TEXT_LENGTH + ';',
        '  const readabilitySrc = ' + readabilityLit + ';',
        '  const readerableSrc = ' + readerableLit + ';',
        '',
        '  function escapeHtml(s) {',
        '    return String(s).replace(/[&<>]/g, c => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;" }[c]));',
        '  }',
        '',
        '  // Short-circuit 1: non-HTML document',
        '  const ct = document.contentType || "";',
        '  if (ct && ct !== "text/html" && ct !== "application/xhtml+xml") {',
        '    const body = document.body ? (document.body.textContent || "") : "";',
        '    return { source: "raw-text", html: "<pre>" + escapeHtml(body) + "</pre>", title: document.title || "" };',
        '  }',
        '',
        '  // Short-circuit 2: body is a single <pre>',
        '  if (document.body) {',
        '    const kids = document.body.children;',
        '    if (kids.length === 1 && kids[0] && kids[0].tagName === "PRE") {',
        '      return { source: "pre", html: document.body.outerHTML, title: document.title || "" };',
        '    }',
        '  }',
        '',
        '  // Deep-clone + adapter-supplied dirty-node removal',
        '  const cloneDoc = document.cloneNode(true);',
        '  for (const sel of cleanSelectors) {',
        '    try { for (const n of cloneDoc.querySelectorAll(sel)) n.remove(); }',
        '    catch (e) { /* ignore invalid selector */ }',
        '  }',
        '',
        '  // Inject Readability into an isolated Function scope and extract the',
        '  // constructors we need. Library sources use their own module.exports',
        '  // guard (if typeof module === "object"), which is falsy here.',
        '  const libs = (new Function(',
        '    readabilitySrc + "\\n" + readerableSrc + "\\nreturn {" +',
        '    " Readability: typeof Readability !== \\"undefined\\" ? Readability : null," +',
        '    " isProbablyReaderable: typeof isProbablyReaderable !== \\"undefined\\" ? isProbablyReaderable : null" +',
        '    " };"',
        '  ))();',
        '  const Readability = libs.Readability;',
        '  const isProbablyReaderable = libs.isProbablyReaderable;',
        '',
        '  const readerableOk = force || (typeof isProbablyReaderable === "function" ? isProbablyReaderable(cloneDoc) : true);',
        '  let article = null;',
        '  if (readerableOk && typeof Readability === "function") {',
        '    try { article = new Readability(cloneDoc).parse(); } catch (e) { article = null; }',
        '  }',
        '  if (article && article.content) {',
        '    return {',
        '      source: "readability",',
        '      html: article.content,',
        '      title: article.title || document.title || "",',
        '      byline: article.byline || undefined,',
        '      publishedTime: article.publishedTime || undefined,',
        '      siteName: article.siteName || undefined,',
        '    };',
        '  }',
        '',
        '  // Fallback chain',
        '  for (const sel of fallbackSelectors) {',
        '    let el = null;',
        '    try { el = cloneDoc.querySelector(sel); } catch (e) { continue; }',
        '    if (!el) continue;',
        '    const text = (el.textContent || "").trim();',
        '    if (text.length < minFallbackText) continue;',
        '    return { source: "fallback", html: el.outerHTML, title: document.title || "" };',
        '  }',
        '',
        '  return null;',
        '})()'
    ].join('\n');
}
export async function extractArticle(page, options = {}) {
    const js = buildExtractArticleJs(options);
    const raw = await page.evaluate(js);
    if (raw == null || typeof raw !== 'object') return null;
    const r = raw;
    if (typeof r.html !== 'string' || typeof r.source !== 'string') return null;
    const source = r.source;
    return {
        html: r.html,
        title: typeof r.title === 'string' ? r.title : '',
        ...r.byline && {
            byline: r.byline
        },
        ...r.publishedTime && {
            publishedTime: r.publishedTime
        },
        ...r.siteName && {
            siteName: r.siteName
        },
        source
    };
}


//# sourceURL=browser/article-extract.ts
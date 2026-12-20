import * as fs from 'node:fs';
import * as path from 'node:path';
import TurndownService from 'turndown';
import { ArgumentError, LoginWallError } from './errors.js';
export function isRecord(value) {
    return typeof value === 'object' && value !== null && !Array.isArray(value);
}
export async function mapConcurrent(items, limit, fn) {
    if (!Number.isInteger(limit) || limit < 1) {
        throw new ArgumentError(`Concurrency limit must be a positive integer. Received: "${String(limit)}"`);
    }
    const results = new Array(items.length);
    let index = 0;
    async function worker() {
        while(index < items.length){
            const i = index++;
            results[i] = await fn(items[i], i);
        }
    }
    const workers = Array.from({
        length: Math.min(limit, items.length)
    }, ()=>worker());
    await Promise.all(workers);
    return results;
}
export function sleep(ms) {
    return new Promise((resolve)=>setTimeout(resolve, ms));
}
export async function saveBase64ToFile(base64, filePath) {
    const dir = path.dirname(filePath);
    await fs.promises.mkdir(dir, {
        recursive: true
    });
    await fs.promises.writeFile(filePath, Buffer.from(base64, 'base64'));
}
export function createMarkdownConverter(configure) {
    const td = new TurndownService({
        headingStyle: 'atx',
        codeBlockStyle: 'fenced',
        bulletListMarker: '-'
    });
    td.addRule('linebreak', {
        filter: 'br',
        replacement: ()=>'\n'
    });
    if (configure) configure(td);
    return td;
}
export function htmlToMarkdown(value, configure) {
    return createMarkdownConverter(configure).turndown(value || '').replace(/\u00a0/g, ' ').replace(/\n{4,}/g, '\n\n\n').replace(/[ \t]+$/gm, '').trim();
}
function isLoginWallSignal(v) {
    return typeof v === 'object' && v !== null && v.__loginWall === true && typeof v.status === 'number';
}
export function throwIfLoginWall(value, opts = {}) {
    if (isLoginWallSignal(value)) {
        throw new LoginWallError(`Server returned HTML instead of JSON (status=${value.status}). ` + `Likely a login wall, rate limit, or WAF challenge.`, value.status, opts.url || value.url || '', value.bodyPreview);
    }
    return value;
}
export async function parseJsonOrThrowLoginWall(response, opts = {}) {
    const contentType = response.headers.get('content-type') || '';
    const text = await response.text();
    const trimmed = text.trimStart();
    const looksLikeHtml = contentType.toLowerCase().includes('text/html') || /^<(?:!doctype|html|head|body|title)(?:[\s>/]|$)/i.test(trimmed);
    if (looksLikeHtml) {
        throw new LoginWallError(`Server returned HTML instead of JSON (status=${response.status}). ` + `Likely a login wall, rate limit, or WAF challenge.`, response.status, opts.url || response.url || '', trimmed.slice(0, 100));
    }
    try {
        return JSON.parse(text);
    } catch (err) {
        throw new Error(`JSON parse failed (status=${response.status}, body[0..50]=${JSON.stringify(trimmed.slice(0, 50))}): ` + (err instanceof Error ? err.message : String(err)));
    }
}
export const BROWSER_JSON_SNIFF_FN = `
async function fetchJsonOrLoginWall(input, init) {
  const r = await fetch(input, init);
  const contentType = r.headers.get('content-type') || '';
  const text = await r.text();
  const trimmed = text.replace(/^\\s+/, '');
  const looksLikeHtml =
    contentType.toLowerCase().includes('text/html')
    || /^<(?:!doctype|html|head|body|title)(?:[\\s>/]|$)/i.test(trimmed);
  if (looksLikeHtml) {
    return {
      __loginWall: true,
      status: r.status,
      url: r.url || (typeof input === 'string' ? input : ''),
      contentType,
      bodyPreview: trimmed.slice(0, 100),
    };
  }
  if (!r.ok) {
    return { error: r.status };
  }
  try {
    return JSON.parse(text);
  } catch (err) {
    throw new Error(
      'JSON parse failed (status=' + r.status + ', body[0..50]=' + JSON.stringify(trimmed.slice(0, 50)) + '): '
      + (err && err.message ? err.message : String(err))
    );
  }
}
`;


//# sourceURL=utils.ts
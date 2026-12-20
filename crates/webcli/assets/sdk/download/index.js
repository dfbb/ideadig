import { execFileSync, spawn } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import * as fs from 'node:fs';
import * as path from 'node:path';
import * as os from 'node:os';
import { Readable, Transform } from 'node:stream';
import { pipeline } from 'node:stream/promises';
import { URL } from 'node:url';
import { cookiesForUrl, cookieHeaderForUrl } from '../browser/cookies.js';
export { formatCookieHeader } from '../browser/cookies.js';
import { getErrorMessage } from '../errors.js';
import { fetchWithNodeNetwork } from '../node-network.js';
export function checkYtdlp() {
    try {
        execFileSync(os.platform() === 'win32' ? 'where' : 'which', [
            'yt-dlp'
        ], {
            stdio: 'ignore'
        });
        return true;
    } catch  {
        return false;
    }
}
const VIDEO_PLATFORM_DOMAINS = [
    'youtube.com',
    'youtu.be',
    'bilibili.com',
    'twitter.com',
    'x.com',
    'tiktok.com',
    'vimeo.com',
    'twitch.tv'
];
function isVideoPlatformUrl(url) {
    let host;
    try {
        host = new URL(url).hostname.toLowerCase();
    } catch  {
        return false;
    }
    return VIDEO_PLATFORM_DOMAINS.some((d)=>host === d || host.endsWith(`.${d}`));
}
function urlPathForExtension(url) {
    try {
        return new URL(url).pathname;
    } catch  {
        return url.split(/[?#]/, 1)[0];
    }
}
const IMAGE_EXTENSIONS = new Set([
    '.jpg',
    '.jpeg',
    '.png',
    '.gif',
    '.webp',
    '.svg',
    '.ico',
    '.bmp',
    '.avif'
]);
const VIDEO_EXTENSIONS = new Set([
    '.mp4',
    '.webm',
    '.avi',
    '.mov',
    '.mkv',
    '.flv',
    '.m3u8',
    '.ts'
]);
const DOC_EXTENSIONS = new Set([
    '.html',
    '.htm',
    '.json',
    '.xml',
    '.txt',
    '.md',
    '.markdown'
]);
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
export async function httpDownload(url, destPath, options = {}, redirectCount = 0) {
    const { cookies, browserCookies, headers = {}, timeout = 30000, onProgress, maxRedirects = 10, includeContentType = false } = options;
    const tempPath = path.join(path.dirname(destPath), `.opencli-download-${randomUUID()}.tmp`);
    const cleanupTempFile = async ()=>{
        try {
            await fs.promises.rm(tempPath, {
                force: true
            });
        } catch  {}
    };
    const controller = new AbortController();
    const timer = setTimeout(()=>controller.abort(), timeout);
    try {
        if (options.allowHttpUrl && !options.allowHttpUrl(url)) {
            return {
                success: false,
                size: 0,
                error: 'Download URL is outside the allowed media sources'
            };
        }
        const requestHeaders = new Headers(headers);
        if (!requestHeaders.has('user-agent')) {
            requestHeaders.set('User-Agent', 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/134.0.0.0 Safari/537.36');
        }
        if (browserCookies) requestHeaders.delete('cookie');
        const cookie = browserCookies ? cookieHeaderForUrl(browserCookies, url) : cookies;
        if (cookie) requestHeaders.set('Cookie', cookie);
        const response = await fetchWithNodeNetwork(url, {
            headers: requestHeaders,
            signal: controller.signal,
            redirect: 'manual'
        });
        timer.refresh();
        if (response.status !== 200) await response.body?.cancel();
        if (response.status >= 300 && response.status < 400) {
            const location = response.headers.get('location');
            if (location) {
                if (redirectCount >= maxRedirects) {
                    return {
                        success: false,
                        size: 0,
                        error: `Too many redirects (> ${maxRedirects})`
                    };
                }
                const redirectUrl = resolveRedirectUrl(url, location);
                const redirectOptions = new URL(url).origin === new URL(redirectUrl).origin ? options : {
                    ...options,
                    cookies: undefined,
                    browserCookies: undefined,
                    headers: publicHeaders(headers)
                };
                return httpDownload(redirectUrl, destPath, redirectOptions, redirectCount + 1);
            }
        }
        if (response.status !== 200) {
            return {
                success: false,
                size: 0,
                error: `HTTP ${response.status}`
            };
        }
        if (!response.body) {
            return {
                success: false,
                size: 0,
                error: 'Empty response body'
            };
        }
        const totalSize = parseInt(response.headers.get('content-length') || '0', 10);
        let received = 0;
        const progressStream = new Transform({
            transform (chunk, _encoding, callback) {
                timer.refresh();
                received += chunk.length;
                if (onProgress) onProgress(received, totalSize);
                callback(null, chunk);
            }
        });
        await fs.promises.mkdir(path.dirname(destPath), {
            recursive: true
        });
        await pipeline(Readable.fromWeb(response.body), progressStream, fs.createWriteStream(tempPath), {
            signal: controller.signal
        });
        clearTimeout(timer);
        await fs.promises.rename(tempPath, destPath);
        const contentType = includeContentType ? response.headers.get('content-type')?.split(';', 1)[0]?.trim().toLowerCase() : undefined;
        return {
            success: true,
            size: received,
            ...includeContentType && {
                finalUrl: url
            },
            ...contentType && {
                contentType
            }
        };
    } catch (err) {
        const error = controller.signal.aborted ? `Download idle for ${timeout} ms` : getErrorMessage(err);
        await cleanupTempFile();
        return {
            success: false,
            size: 0,
            error
        };
    } finally{
        clearTimeout(timer);
    }
}
export function resolveRedirectUrl(currentUrl, location) {
    return new URL(location, currentUrl).toString();
}
function publicHeaders(headers) {
    return Object.fromEntries(Object.entries(headers).filter(([key])=>/^(accept|accept-language|user-agent|range)$/i.test(key)));
}
export function exportCookiesToNetscape(cookies, filePath) {
    const lines = [
        '# Netscape HTTP Cookie File',
        '# https://curl.se/docs/http-cookies.html',
        '# This is a generated file!  Do not edit.',
        ''
    ];
    for (const cookie of cookies){
        const domain = cookie.domain;
        const includeSubdomains = domain.startsWith('.') ? 'TRUE' : 'FALSE';
        const cookiePath = cookie.path || '/';
        if (/[\t\n\r]/.test(domain) || /[\t\n\r]/.test(cookiePath)) continue;
        const secure = cookie.secure ? 'TRUE' : 'FALSE';
        const expiry = typeof cookie.expirationDate === 'number' && cookie.expirationDate > 0 ? Math.floor(cookie.expirationDate) : Math.floor(Date.now() / 1000) + 86400 * 365;
        const safeName = cookie.name.replace(/[\t\n\r]/g, '');
        const safeValue = cookie.value.replace(/[\t\n\r]/g, '');
        lines.push(`${domain}\t${includeSubdomains}\t${cookiePath}\t${secure}\t${expiry}\t${safeName}\t${safeValue}`);
    }
    fs.mkdirSync(path.dirname(filePath), {
        recursive: true
    });
    let fd;
    try {
        fd = fs.openSync(filePath, fs.constants.O_WRONLY | fs.constants.O_CREAT | fs.constants.O_TRUNC, 0o600);
        fs.fchmodSync(fd, 0o600);
        fs.writeFileSync(fd, lines.join('\n'), 'utf8');
    } finally{
        if (fd !== undefined) {
            fs.closeSync(fd);
        }
    }
}
export async function ytdlpDownload(url, destPath, options = {}) {
    const { cookiesFile, format = 'best', extraArgs = [], onProgress } = options;
    if (!checkYtdlp()) {
        return {
            success: false,
            size: 0,
            error: 'yt-dlp not installed. Install with: pip install yt-dlp'
        };
    }
    let privateDir;
    try {
        const dir = path.dirname(destPath);
        const args = [
            '--ignore-config',
            '-o',
            destPath,
            '-f',
            format,
            '--no-playlist',
            '--progress'
        ];
        if (cookiesFile) {
            if (!fs.existsSync(cookiesFile)) {
                return {
                    success: false,
                    size: 0,
                    error: 'Explicit yt-dlp cookies file not found'
                };
            }
            args.push('--cookies', cookiesFile);
        } else if (options.browserCookies) {
            const selected = cookiesForUrl(options.browserCookies, url);
            if (selected.length) {
                privateDir = fs.mkdtempSync(path.join(os.tmpdir(), 'opencli-yt-'));
                const jar = path.join(privateDir, 'cookies.txt');
                exportCookiesToNetscape(selected, jar);
                args.push('--cookies', jar);
            }
        }
        fs.mkdirSync(dir, {
            recursive: true
        });
        args.push(...extraArgs, '--', url);
        const proc = spawn('yt-dlp', args, {
            stdio: [
                'ignore',
                'pipe',
                'pipe'
            ]
        });
        let lastPercent = 0;
        let errorOutput = '';
        const progress = (data)=>{
            const match = data.toString().match(/(\d+\.?\d*)%/);
            if (!match || !onProgress) return;
            const percent = parseFloat(match[1]);
            if (percent > lastPercent) {
                lastPercent = percent;
                onProgress(percent);
            }
        };
        proc.stdout.on('data', progress);
        proc.stderr.on('data', (data)=>{
            if (errorOutput.length < 200) errorOutput += data.toString().slice(0, 200 - errorOutput.length);
            progress(data);
        });
        const code = await new Promise((resolve, reject)=>{
            proc.once('error', reject);
            proc.once('close', resolve);
        });
        if (code !== 0) return {
            success: false,
            size: 0,
            error: errorOutput || `Exit code ${code}`
        };
        let file = destPath;
        if (!fs.existsSync(file)) {
            const stem = path.parse(destPath).name;
            const alternate = fs.readdirSync(dir).find((name)=>path.parse(name).name === stem && VIDEO_EXTENSIONS.has(path.extname(name).toLowerCase()));
            if (!alternate) return {
                success: false,
                size: 0,
                error: 'yt-dlp produced no video file'
            };
            file = path.join(dir, alternate);
        }
        return {
            success: true,
            size: fs.statSync(file).size
        };
    } catch (err) {
        return {
            success: false,
            size: 0,
            error: getErrorMessage(err)
        };
    } finally{
        if (privateDir) fs.rmSync(privateDir, {
            recursive: true,
            force: true,
            maxRetries: 3
        });
    }
}
export async function saveDocument(content, destPath, format = 'markdown', metadata) {
    try {
        const dir = path.dirname(destPath);
        fs.mkdirSync(dir, {
            recursive: true
        });
        let output;
        if (format === 'json') {
            output = JSON.stringify({
                ...metadata,
                content
            }, null, 2);
        } else if (format === 'markdown') {
            const frontmatter = metadata ? `---\n${Object.entries(metadata).map(([k, v])=>`${k}: ${JSON.stringify(v)}`).join('\n')}\n---\n\n` : '';
            output = frontmatter + content;
        } else {
            output = content;
        }
        fs.writeFileSync(destPath, output, 'utf-8');
        return {
            success: true,
            size: Buffer.byteLength(output, 'utf-8')
        };
    } catch (err) {
        return {
            success: false,
            size: 0,
            error: getErrorMessage(err)
        };
    }
}
const WINDOWS_RESERVED_NAME = /^(con|prn|aux|nul|com[1-9¹²³]|lpt[1-9¹²³])(?:\.|$)/i;
export function sanitizeFilename(name, maxLength = 200) {
    if (maxLength <= 0) return '';
    const cleaned = name.replace(/[<>:"/\\|?*\x00-\x1f\s]+/g, '_').replace(/_+/g, '_').replace(/^_|_$/g, '');
    const shorten = (value)=>value.slice(0, maxLength).replace(/[\uD800-\uDBFF]$/, '').replace(/\.+$/, '');
    const safe = shorten(cleaned);
    return WINDOWS_RESERVED_NAME.test(safe) ? shorten(`_${safe}`) : safe;
}
export function generateFilename(url, index, extension) {
    try {
        const parsedUrl = new URL(url);
        const pathname = parsedUrl.pathname;
        const basename = path.basename(pathname);
        if (basename && basename !== '/' && basename.includes('.')) {
            const filename = sanitizeFilename(basename);
            if (filename) return filename;
        }
        const ext = extension || detectExtension(url);
        const hostname = parsedUrl.hostname.replace(/^www\./, '');
        return sanitizeFilename(`${hostname}_${index + 1}${ext}`);
    } catch  {
        const ext = extension || '.bin';
        return sanitizeFilename(`download_${index + 1}${ext}`);
    }
}
function detectExtension(url) {
    const type = detectContentType(url);
    switch(type){
        case 'image':
            return '.jpg';
        case 'video':
            return '.mp4';
        case 'document':
            return '.md';
        default:
            return '.bin';
    }
}
export function getTempDir() {
    return path.join(os.tmpdir(), 'opencli-download');
}


//# sourceURL=download/index.ts
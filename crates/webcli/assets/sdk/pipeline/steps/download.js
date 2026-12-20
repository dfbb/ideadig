import * as fs from 'node:fs';
import * as path from 'node:path';
import { render } from '../template.js';
import { getErrorMessage } from '../../errors.js';
import { httpDownload, ytdlpDownload, saveDocument, detectContentType, requiresYtdlp, sanitizeFilename, generateFilename } from '../../download/index.js';
import { DownloadProgressTracker, formatBytes } from '../../download/progress.js';
import { mapConcurrent } from '../../utils.js';
async function downloadCookies(page, url) {
    if (!page || !URL.canParse(url)) return undefined;
    const target = new URL(url);
    if (![
        'https:',
        'http:'
    ].includes(target.protocol) || target.username || target.password) return undefined;
    return page.getCookies({
        url
    });
}
export async function stepDownload(page, params, data, args) {
    const p = typeof params === 'object' && params !== null ? params : {};
    const urlTemplate = typeof params === 'string' ? params : p.url ?? '';
    const dirTemplate = p.dir ?? './downloads';
    const filenameTemplate = p.filename ?? '';
    const concurrency = typeof p.concurrency === 'number' ? p.concurrency : 3;
    const skipExisting = p.skip_existing !== false;
    const timeout = typeof p.timeout === 'number' ? p.timeout * 1000 : 30000;
    const useYtdlp = p.use_ytdlp ?? false;
    const ytdlpArgs = Array.isArray(p.ytdlp_args) ? p.ytdlp_args.map((v)=>String(v)) : [];
    const contentType = p.type ?? 'auto';
    const showProgress = p.progress !== false;
    const contentTemplate = p.content;
    const metadataTemplate = p.metadata;
    const dir = String(render(dirTemplate, {
        args,
        data
    }));
    fs.mkdirSync(dir, {
        recursive: true
    });
    const items = Array.isArray(data) ? data : data ? [
        data
    ] : [];
    if (items.length === 0) {
        return [];
    }
    const tracker = new DownloadProgressTracker(items.length, showProgress);
    const results = await mapConcurrent(items, concurrency, async (item, index)=>{
        const startTime = Date.now();
        const url = String(render(urlTemplate, {
            args,
            data,
            item,
            index
        }));
        if (!url) {
            tracker.onFileComplete(false);
            return {
                ...item,
                _download: {
                    status: 'failed',
                    error: 'Empty URL'
                }
            };
        }
        let filename;
        if (filenameTemplate) {
            filename = String(render(filenameTemplate, {
                args,
                data,
                item,
                index
            }));
        } else {
            filename = generateFilename(url, index);
        }
        filename = sanitizeFilename(filename) || generateFilename(url, index);
        const destPath = path.join(dir, filename);
        if (skipExisting && fs.existsSync(destPath)) {
            tracker.onFileComplete(true, true);
            return {
                ...item,
                _download: {
                    status: 'skipped',
                    path: destPath,
                    size: fs.statSync(destPath).size
                }
            };
        }
        const progressBar = tracker.onFileStart(filename, index);
        const detectedType = contentType === 'auto' ? detectContentType(url) : contentType;
        const shouldUseYtdlp = useYtdlp || detectedType === 'video' && requiresYtdlp(url);
        let result;
        try {
            if (detectedType === 'document' && contentTemplate) {
                const content = String(render(contentTemplate, {
                    args,
                    data,
                    item,
                    index
                }));
                const metadata = metadataTemplate ? Object.fromEntries(Object.entries(metadataTemplate).map(([k, v])=>[
                        k,
                        render(v, {
                            args,
                            data,
                            item,
                            index
                        })
                    ])) : undefined;
                const ext = path.extname(filename).toLowerCase();
                const format = ext === '.json' ? 'json' : ext === '.html' ? 'html' : 'markdown';
                result = await saveDocument(content, destPath, format, metadata);
                if (progressBar) {
                    progressBar.complete(result.success, result.success ? formatBytes(result.size) : undefined);
                }
            } else if (shouldUseYtdlp) {
                result = await ytdlpDownload(url, destPath, {
                    browserCookies: await downloadCookies(page, url),
                    extraArgs: ytdlpArgs,
                    onProgress: (percent)=>{
                        if (progressBar) {
                            progressBar.update(percent, 100);
                        }
                    }
                });
                if (progressBar) {
                    progressBar.complete(result.success, result.success ? formatBytes(result.size) : undefined);
                }
            } else {
                result = await httpDownload(url, destPath, {
                    browserCookies: await downloadCookies(page, url),
                    timeout,
                    onProgress: (received, total)=>{
                        if (progressBar) {
                            progressBar.update(received, total);
                        }
                    }
                });
                if (progressBar) {
                    progressBar.complete(result.success, result.success ? formatBytes(result.size) : undefined);
                }
            }
        } catch (err) {
            const msg = getErrorMessage(err);
            result = {
                success: false,
                size: 0,
                error: msg
            };
            if (progressBar) {
                progressBar.fail(msg);
            }
        }
        tracker.onFileComplete(result.success);
        const duration = Date.now() - startTime;
        return {
            ...item,
            _download: {
                status: result.success ? 'success' : 'failed',
                path: result.success ? destPath : undefined,
                size: result.size,
                error: result.error,
                duration
            }
        };
    });
    tracker.finish();
    return results;
}


//# sourceURL=pipeline/steps/download.ts
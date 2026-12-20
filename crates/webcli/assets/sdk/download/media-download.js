import * as fs from 'node:fs';
import * as path from 'node:path';
import { ArgumentError, getErrorMessage } from '../errors.js';
import { httpDownload, ytdlpDownload, sanitizeFilename } from './index.js';
import { DownloadProgressTracker, formatBytes } from './progress.js';
export async function downloadMedia(items, options) {
    const { output, subdir, cookies, browserCookies, timeout, filenamePrefix = 'download', ytdlpExtraArgs = [], verbose = true } = options;
    if (!items || items.length === 0) {
        return [
            {
                index: 0,
                type: '-',
                status: 'failed',
                size: 'No media found'
            }
        ];
    }
    const outputDir = mediaDirectory(output, subdir);
    const tracker = new DownloadProgressTracker(items.length, verbose);
    const results = [];
    try {
        for(let i = 0; i < items.length; i++){
            const media = items[i];
            const isVideo = media.type !== 'image';
            const ext = isVideo ? 'mp4' : 'jpg';
            const filename = resolveMediaFilename(media.filename, filenamePrefix, i + 1, ext);
            const destPath = path.join(outputDir, filename);
            const progressBar = tracker.onFileStart(filename, i);
            try {
                let result;
                const useYtdlp = media.type === 'video-tweet' || media.type === 'video-ytdlp';
                if (useYtdlp) {
                    result = await ytdlpDownload(media.url, destPath, {
                        browserCookies,
                        extraArgs: ytdlpExtraArgs,
                        onProgress: (percent)=>{
                            if (progressBar) progressBar.update(percent, 100);
                        }
                    });
                } else {
                    const dlTimeout = timeout || (isVideo ? 60000 : 30000);
                    result = await httpDownload(media.url, destPath, {
                        cookies,
                        browserCookies,
                        allowHttpUrl: options.allowHttpUrl,
                        timeout: dlTimeout,
                        onProgress: (received, total)=>{
                            if (progressBar) progressBar.update(received, total);
                        }
                    });
                }
                if (progressBar) {
                    progressBar.complete(result.success, result.success ? formatBytes(result.size) : undefined);
                }
                tracker.onFileComplete(result.success);
                results.push({
                    index: i + 1,
                    type: media.type === 'video-tweet' || media.type === 'video-ytdlp' ? 'video' : media.type,
                    status: result.success ? 'success' : 'failed',
                    size: result.success ? formatBytes(result.size) : result.error || 'unknown error'
                });
            } catch (err) {
                const msg = getErrorMessage(err);
                if (progressBar) progressBar.fail(msg);
                tracker.onFileComplete(false);
                results.push({
                    index: i + 1,
                    type: media.type,
                    status: 'failed',
                    size: msg
                });
            }
        }
    } finally{
        tracker.finish();
    }
    return results;
}
function mediaDirectory(output, subdir = '') {
    const parts = subdir.split(/[\\/]/);
    if (path.win32.parse(subdir).root || parts.some((part)=>part === '..' || part.includes(':'))) {
        throw new ArgumentError('Media subdirectory must be relative and stay inside the output directory');
    }
    let dir = output;
    fs.mkdirSync(dir, {
        recursive: true
    });
    for (const part of parts){
        if (!part || part === '.') continue;
        dir = path.join(dir, part);
        const stat = fs.lstatSync(dir, {
            throwIfNoEntry: false
        });
        if (!stat) fs.mkdirSync(dir);
        else if (!stat.isDirectory()) throw new ArgumentError('Expected a real media subdirectory inside the output directory');
    }
    return dir;
}
function resolveMediaFilename(filename, prefix, index, ext) {
    const safePrefix = sanitizePathSegment(path.basename(path.win32.basename(prefix))) || 'download';
    const fallback = `${safePrefix}_${index}.${ext}`;
    if (!filename) return fallback;
    const basename = path.basename(path.win32.basename(filename));
    const safeName = sanitizePathSegment(basename);
    return safeName || fallback;
}
function sanitizePathSegment(value) {
    const sanitized = sanitizeFilename(value);
    return sanitized && sanitized !== '.' && sanitized !== '..' ? sanitized : '';
}


//# sourceURL=download/media-download.ts
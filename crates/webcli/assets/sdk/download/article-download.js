import { createHash } from 'node:crypto';
import * as fs from 'node:fs';
import * as path from 'node:path';
import TurndownService from 'turndown';
import { gfm } from 'turndown-plugin-gfm';
import { httpDownload, sanitizeFilename } from './index.js';
import { formatBytes } from './progress.js';
const IMAGE_CONCURRENCY = 5;
const IMAGE_EXT_BY_CONTENT_TYPE = {
    'image/avif': 'avif',
    'image/bmp': 'bmp',
    'image/gif': 'gif',
    'image/jpeg': 'jpg',
    'image/png': 'png',
    'image/svg+xml': 'svg',
    'image/webp': 'webp',
    'image/x-icon': 'ico'
};
const RELIABLE_IMAGE_EXTENSIONS = new Set([
    'avif',
    'bmp',
    'gif',
    'ico',
    'jpeg',
    'jpg',
    'png',
    'svg',
    'webp'
]);
const DEFAULT_LABELS = {
    author: '作者',
    publishTime: '发布时间',
    sourceUrl: '原文链接'
};
const STRIPPED_TAGS = [
    'script',
    'style',
    'noscript',
    'canvas',
    'form',
    'button',
    'dialog',
    'header',
    'footer',
    'nav',
    'aside'
];
function createTurndown(configure, cleanSelectors) {
    const td = new TurndownService({
        headingStyle: 'atx',
        codeBlockStyle: 'fenced',
        bulletListMarker: '-'
    });
    td.use(gfm);
    td.remove(STRIPPED_TAGS);
    td.addRule('rowlessTable', {
        filter: (node)=>node.nodeName === 'TABLE' && !node.rows?.length,
        replacement: (content)=>content.trim() ? `\n\n${content.trim()}\n\n` : ''
    });
    td.addRule('canonicalStrikethrough', {
        filter: (node)=>[
                'DEL',
                'S',
                'STRIKE'
            ].includes(node.nodeName),
        replacement: (content)=>`~~${content}~~`
    });
    td.addRule('stripSvg', {
        filter: (node)=>node.nodeName === 'svg' || node.nodeName === 'SVG',
        replacement: ()=>''
    });
    td.addRule('linebreak', {
        filter: 'br',
        replacement: ()=>'\n'
    });
    td.addRule('ignoreBase64Images', {
        filter: (node)=>{
            if (node.nodeName !== 'IMG') return false;
            const src = node.getAttribute?.('src') ?? '';
            return src.startsWith('data:');
        },
        replacement: ()=>''
    });
    td.addRule('videoElement', {
        filter: (node)=>node.nodeName === 'VIDEO',
        replacement: (_content, node)=>{
            const el = node;
            const src = el.getAttribute('src') || el.querySelector('source')?.getAttribute('src') || '';
            if (!src) return '';
            const poster = el.getAttribute('poster') || '';
            return `\n<video src="${src}" controls${poster ? ` poster="${poster}"` : ''}></video>\n`;
        }
    });
    td.addRule('audioElement', {
        filter: (node)=>node.nodeName === 'AUDIO',
        replacement: (_content, node)=>{
            const el = node;
            const src = el.getAttribute('src') || el.querySelector('source')?.getAttribute('src') || '';
            return src ? `\n<audio src="${src}" controls></audio>\n` : '';
        }
    });
    td.addRule('iframeToLink', {
        filter: (node)=>node.nodeName === 'IFRAME',
        replacement: (_content, node)=>{
            const el = node;
            const src = el.getAttribute('src') || '';
            if (!src) return '';
            const title = el.getAttribute('title') || 'Embedded content';
            return `\n[${title}](${src})\n`;
        }
    });
    const selectorRules = (cleanSelectors ?? []).map((sel)=>sel.trim()).filter(Boolean);
    if (selectorRules.length > 0) {
        td.addRule('cleanSelectors', {
            filter: (node)=>{
                const match = node.matches;
                if (typeof match !== 'function') return false;
                return selectorRules.some((sel)=>{
                    try {
                        return match.call(node, sel);
                    } catch  {
                        return false;
                    }
                });
            },
            replacement: ()=>''
        });
    }
    if (configure) configure(td);
    return td;
}
function convertToMarkdown(contentHtml, codeBlocks, configure, cleanSelectors) {
    const td = createTurndown(configure, cleanSelectors);
    let md = td.turndown(contentHtml);
    codeBlocks.forEach((block, i)=>{
        const placeholder = `CODEBLOCK-PLACEHOLDER-${i}`;
        const fenced = `\n\`\`\`${block.lang}\n${block.code}\n\`\`\`\n`;
        md = md.replace(placeholder, ()=>fenced);
    });
    md = md.replace(/\u00a0/g, ' ');
    md = md.replace(/^[ \t]*[-·][ \t]*$/gm, '');
    md = md.replace(/^[ \t]+$/gm, '');
    md = md.replace(/[ \t]+$/gm, '');
    md = md.replace(/\n{3,}/g, '\n\n');
    return md;
}
function replaceImageUrls(md, urlMap) {
    return md.replace(/!\[([^\]]*)\]\(([^)]+)\)/g, (match, alt, imgUrl)=>{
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
    } catch  {
        return '';
    }
}
async function downloadImages(imgUrls, imgDir, headers, detectExt, requireContentType = false) {
    const urlMap = {};
    if (imgUrls.length === 0) return urlMap;
    const detect = detectExt || defaultDetectImageExt;
    const seen = new Set();
    const uniqueUrls = imgUrls.filter((url)=>{
        if (seen.has(url)) return false;
        seen.add(url);
        return true;
    });
    for(let i = 0; i < uniqueUrls.length; i += IMAGE_CONCURRENCY){
        const batch = uniqueUrls.slice(i, i + IMAGE_CONCURRENCY);
        const results = await Promise.all(batch.map(async (rawUrl, j)=>{
            const index = i + j + 1;
            let imgUrl = rawUrl;
            if (imgUrl.startsWith('//')) imgUrl = `https:${imgUrl}`;
            const baseName = `img_${String(index).padStart(3, '0')}`;
            const guessedExt = requireContentType ? normalizeImageExt(detect(imgUrl)) : detect(imgUrl);
            const guessedFilename = `${baseName}.${guessedExt}`;
            const guessedPath = path.join(imgDir, guessedFilename);
            try {
                const result = await httpDownload(imgUrl, guessedPath, {
                    headers,
                    timeout: 15000,
                    includeContentType: requireContentType
                });
                if (result.success) {
                    const responseExt = IMAGE_EXT_BY_CONTENT_TYPE[result.contentType || ''];
                    if (requireContentType && !responseExt) {
                        await fs.promises.rm(guessedPath, {
                            force: true
                        });
                        return null;
                    }
                    const finalUrlExt = requireContentType ? reliableImageExt(result.finalUrl || imgUrl) : '';
                    const actualExt = requireContentType ? finalUrlExt || responseExt : guessedExt;
                    const filename = `${baseName}.${actualExt}`;
                    if (actualExt !== guessedExt) {
                        const actualPath = path.join(imgDir, filename);
                        await fs.promises.rm(actualPath, {
                            force: true
                        });
                        await fs.promises.rename(guessedPath, actualPath);
                    }
                    return {
                        remoteUrl: rawUrl,
                        localPath: `images/${filename}`
                    };
                }
            } catch  {
                await fs.promises.rm(guessedPath, {
                    force: true
                }).catch(()=>undefined);
            }
            return null;
        }));
        for (const r of results){
            if (r) urlMap[r.remoteUrl] = r.localPath;
        }
    }
    return urlMap;
}
export async function downloadArticle(data, options) {
    const { output, downloadImages: shouldDownloadImages = true, imageHeaders, maxTitleLength = 80, configureTurndown, detectImageExt, requireImageContentType = false, frontmatterLabels, cleanSelectors, stdout = false } = options;
    const labels = {
        ...DEFAULT_LABELS,
        ...frontmatterLabels
    };
    if (!data.title) {
        return [
            {
                title: 'Error',
                author: '-',
                publish_time: '-',
                status: 'failed — no title',
                size: '-',
                saved: '-'
            }
        ];
    }
    if (!data.contentHtml) {
        return [
            {
                title: data.title,
                author: data.author || '-',
                publish_time: data.publishTime || '-',
                status: 'failed — no content',
                size: '-',
                saved: '-'
            }
        ];
    }
    let markdown = convertToMarkdown(data.contentHtml, data.codeBlocks || [], configureTurndown, cleanSelectors);
    const safeTitle = sanitizeFilename(data.title, maxTitleLength) || `untitled-${createHash('sha256').update(data.sourceUrl || `${data.title}\n${data.contentHtml}`).digest('hex').slice(0, 12)}`;
    if (!stdout && shouldDownloadImages && data.imageUrls && data.imageUrls.length > 0) {
        const articleDir = path.join(output, safeTitle);
        fs.mkdirSync(articleDir, {
            recursive: true
        });
        const imagesDir = path.join(articleDir, 'images');
        fs.mkdirSync(imagesDir, {
            recursive: true
        });
        const urlMap = await downloadImages(data.imageUrls, imagesDir, imageHeaders, detectImageExt, requireImageContentType);
        markdown = replaceImageUrls(markdown, urlMap);
    }
    const headerLines = [
        `# ${data.title}`
    ];
    if (data.author) headerLines.push(`> ${labels.author}: ${data.author}`);
    if (data.publishTime) headerLines.push(`> ${labels.publishTime}: ${data.publishTime}`);
    if (data.sourceUrl) headerLines.push(`> ${labels.sourceUrl}: ${data.sourceUrl}`);
    const frontmatter = headerLines.join('\n') + '\n\n---\n\n';
    const fullContent = frontmatter + markdown;
    const size = Buffer.byteLength(fullContent, 'utf-8');
    if (stdout) {
        process.stdout.write(fullContent.endsWith('\n') ? fullContent : fullContent + '\n');
        return [
            {
                title: data.title,
                author: data.author || '-',
                publish_time: data.publishTime || '-',
                status: 'success',
                size: formatBytes(size),
                saved: '-'
            }
        ];
    }
    const articleDir = path.join(output, safeTitle);
    fs.mkdirSync(articleDir, {
        recursive: true
    });
    const filename = `${safeTitle}.md`;
    const filePath = path.join(articleDir, filename);
    fs.writeFileSync(filePath, fullContent, 'utf-8');
    return [
        {
            title: data.title,
            author: data.author || '-',
            publish_time: data.publishTime || '-',
            status: 'success',
            size: formatBytes(size),
            saved: filePath
        }
    ];
}


//# sourceURL=download/article-download.ts
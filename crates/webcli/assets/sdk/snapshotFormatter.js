const DEFAULT_MAX_TEXT_LENGTH = 200;
const NOISE_ROLES = new Set([
    'none',
    'presentation',
    'separator',
    'paragraph',
    'tooltip',
    'status'
]);
const SUBTREE_NOISE_ROLES = new Set([
    'contentinfo'
]);
const INTERACTIVE_ROLES = new Set([
    'button',
    'link',
    'textbox',
    'checkbox',
    'radio',
    'combobox',
    'tab',
    'menuitem',
    'option',
    'switch',
    'slider',
    'spinbutton',
    'searchbox'
]);
const LANDMARK_ROLES = new Set([
    'main',
    'navigation',
    'banner',
    'heading',
    'search',
    'region',
    'list',
    'listitem',
    'article',
    'complementary',
    'group',
    'toolbar',
    'tablist'
]);
const CONTAINER_ROLES = new Set([
    'list',
    'listitem',
    'group',
    'toolbar',
    'tablist',
    'navigation',
    'region',
    'complementary',
    'search',
    'article',
    'paragraph',
    'figure'
]);
const DECORATOR_TEXT = new Set([
    '•',
    '·',
    '|',
    '—',
    '-',
    '/',
    '\\'
]);
const AD_URL_PATTERNS = [
    'googleadservices.com/pagead/',
    'alb.reddit.com/cr?',
    'doubleclick.net/',
    'cm.bilibili.com/cm/api/fees/'
];
const BOILERPLATE_LABELS = [
    '回到顶部',
    'back to top',
    'scroll to top',
    'go to top'
];
function parseLine(trimmed) {
    let line = trimmed;
    if (line.startsWith("'") && line.endsWith("':")) {
        line = line.slice(1, -2) + ':';
    } else if (line.startsWith("'") && line.endsWith("'")) {
        line = line.slice(1, -1);
    }
    const roleMatch = line.match(/^([a-zA-Z]+)\b/);
    const role = roleMatch ? roleMatch[1].toLowerCase() : '';
    const textMatch = line.match(/"([^"]*)"/);
    const text = textMatch ? textMatch[1] : '';
    let stripped = line;
    stripped = stripped.replace(/"[^"]*"/g, '""');
    stripped = stripped.replace(/\[[^\]]*\]/g, '');
    const colonIdx = stripped.lastIndexOf(':');
    let trailingText = '';
    if (colonIdx !== -1) {
        const afterColon = stripped.slice(colonIdx + 1).trim();
        if (afterColon.length > 0) {
            const origColonIdx = line.lastIndexOf(':');
            if (origColonIdx !== -1) {
                trailingText = line.slice(origColonIdx + 1).trim();
            }
        }
    }
    return {
        role,
        text,
        hasText: text.length > 0 || trailingText.length > 0,
        trailingText
    };
}
function stripAnnotations(content) {
    let line = content;
    if (line.startsWith("'") && (line.endsWith("':") || line.endsWith("'"))) {
        if (line.endsWith("':")) {
            line = line.slice(1, -2) + ':';
        } else {
            line = line.slice(1, -1);
        }
    }
    const parts = line.split('"');
    for(let i = 0; i < parts.length; i += 2){
        parts[i] = parts[i].replace(/\s*\[[^\]]*\]/g, '');
    }
    let result = parts.join('"').replace(/\s{2,}/g, ' ').trim();
    return result;
}
function isMetadataLine(trimmed) {
    return /^\/[a-zA-Z]+:/.test(trimmed);
}
function isDecoratorText(text) {
    return DECORATOR_TEXT.has(text.trim());
}
function isAdNode(text, trailingText) {
    const t = (text + ' ' + trailingText).toLowerCase();
    if (t.includes('sponsored') || t.includes('advertisement')) return true;
    if (t.includes('广告')) return true;
    for (const pattern of AD_URL_PATTERNS){
        if (text.includes(pattern) || trailingText.includes(pattern)) return true;
    }
    return false;
}
function isBoilerplateNode(text) {
    const t = text.toLowerCase();
    return BOILERPLATE_LABELS.some((label)=>t.includes(label));
}
function isNoiseNode(role, hasText, text, trailingText) {
    if (NOISE_ROLES.has(role)) return true;
    if (role === 'generic' && !hasText) return true;
    if (role === 'img' && !hasText) return true;
    if ((role === 'generic' || role === 'text') && hasText) {
        const content = trailingText || text;
        if (isDecoratorText(content)) return true;
    }
    return false;
}
export function formatSnapshot(raw, opts = {}) {
    if (!raw || typeof raw !== 'string') return '';
    const maxTextLen = opts.maxTextLength ?? DEFAULT_MAX_TEXT_LENGTH;
    const lines = raw.split('\n');
    const parsed = [];
    let refCounter = 0;
    let skipUntilDepth = -1;
    for(let i = 0; i < lines.length; i++){
        const line = lines[i];
        if (!line.trim()) continue;
        const indent = line.length - line.trimStart().length;
        const depth = Math.floor(indent / 2);
        if (skipUntilDepth >= 0) {
            if (depth > skipUntilDepth) continue;
            skipUntilDepth = -1;
        }
        let content = line.trimStart();
        if (content.startsWith('- ')) content = content.slice(2);
        if (isMetadataLine(content)) continue;
        if (opts.maxDepth !== undefined && depth > opts.maxDepth) continue;
        const { role, text, hasText, trailingText } = parseLine(content);
        if (isNoiseNode(role, hasText, text, trailingText)) continue;
        if (SUBTREE_NOISE_ROLES.has(role)) {
            skipUntilDepth = depth;
            continue;
        }
        if (isAdNode(text, trailingText) || isBoilerplateNode(text)) {
            skipUntilDepth = depth;
            continue;
        }
        content = stripAnnotations(content);
        const isInteractive = INTERACTIVE_ROLES.has(role);
        const isLandmark = LANDMARK_ROLES.has(role);
        if (opts.interactive && !isInteractive && !isLandmark && !hasText) continue;
        if (opts.compact) {
            content = content.replace(/\s*\[.*?\]\s*/g, ' ').replace(/\s+/g, ' ').trim();
        }
        if (maxTextLen > 0 && content.length > maxTextLen) {
            content = content.slice(0, maxTextLen) + '…';
        }
        if (isInteractive) {
            refCounter++;
            content = `[@${refCounter}] ${content}`;
        }
        parsed.push({
            depth,
            content,
            role,
            text,
            trailingText,
            isInteractive,
            isLandmark
        });
    }
    const deduped = [];
    for(let i = 0; i < parsed.length; i++){
        const entry = parsed[i];
        if (entry.role === 'generic' || entry.role === 'text') {
            let parent;
            for(let j = deduped.length - 1; j >= 0; j--){
                if (deduped[j].depth < entry.depth) {
                    parent = deduped[j];
                    break;
                }
                if (deduped[j].depth === entry.depth) break;
            }
            if (parent) {
                const childText = entry.trailingText || entry.text;
                if (childText && parent.text && childText === parent.text) continue;
            }
        }
        if (entry.role === 'heading' && entry.text) {
            const next = parsed[i + 1];
            if (next && next.role === 'link' && next.text === entry.text && next.depth === entry.depth + 1) {
                deduped.push(entry);
                i++;
                continue;
            }
        }
        if (entry.role === 'link' && entry.text) {
            const next = parsed[i + 1];
            if (next && next.role === 'link' && next.text === entry.text && next.depth === entry.depth + 1) {
                continue;
            }
        }
        deduped.push(entry);
    }
    let current = deduped;
    let changed = true;
    while(changed){
        changed = false;
        const next = [];
        for(let i = 0; i < current.length; i++){
            const entry = current[i];
            if (CONTAINER_ROLES.has(entry.role) && !entry.text && !entry.trailingText) {
                let hasChildren = false;
                for(let j = i + 1; j < current.length; j++){
                    if (current[j].depth <= entry.depth) break;
                    if (current[j].depth > entry.depth) {
                        hasChildren = true;
                        break;
                    }
                }
                if (!hasChildren) {
                    changed = true;
                    continue;
                }
            }
            next.push(entry);
        }
        current = next;
    }
    const collapsed = [];
    for(let i = 0; i < current.length; i++){
        const entry = current[i];
        if (CONTAINER_ROLES.has(entry.role) && !entry.text && !entry.trailingText) {
            let childCount = 0;
            let childIdx = -1;
            for(let j = i + 1; j < current.length; j++){
                if (current[j].depth <= entry.depth) break;
                if (current[j].depth === entry.depth + 1) {
                    childCount++;
                    if (childCount === 1) childIdx = j;
                }
            }
            if (childCount === 1 && childIdx !== -1) {
                const child = current[childIdx];
                let hasGrandchildren = false;
                for(let j = childIdx + 1; j < current.length; j++){
                    if (current[j].depth <= child.depth) break;
                    if (current[j].depth > child.depth) {
                        hasGrandchildren = true;
                        break;
                    }
                }
                if (!hasGrandchildren) {
                    collapsed.push({
                        ...entry,
                        content: entry.content.replace(/:$/, '') + ' > ' + child.content,
                        role: child.role,
                        text: child.text,
                        trailingText: child.trailingText,
                        isInteractive: child.isInteractive
                    });
                    i++;
                    continue;
                }
            }
        }
        collapsed.push(entry);
    }
    return collapsed.map((e)=>'  '.repeat(e.depth) + e.content).join('\n');
}


//# sourceURL=snapshotFormatter.ts
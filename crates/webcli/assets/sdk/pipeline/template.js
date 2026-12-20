import vm from 'node:vm';
import { expressionSpans, referencesRow, sourceReads, splitTopLevel } from './expression.js';
import { isRecord } from '../utils.js';
import { ArgumentError } from '../errors.js';
import { log } from '../logger.js';
export function prepareTemplate(template, requiredFor) {
    if (typeof template !== 'string' || !template.includes('${{')) {
        return {
            render: ()=>template,
            referencesRow: ()=>false
        };
    }
    const parts = Array.from(expressionSpans(template));
    const single = parts.length === 1 && !template.slice(0, parts[0].start).trim() && !template.slice(parts[0].end).trim();
    function read(expr, ctx) {
        const value = evalExpr(expr, ctx);
        if (requiredFor && value == null) {
            throw new ArgumentError(`${requiredFor} contains an unresolved template value.`, 'Supply the missing field or set an explicit default.');
        }
        return value;
    }
    return {
        referencesRow: ()=>parts.some(({ expr })=>referencesRow(expr)),
        render: (ctx)=>{
            if (single) return read(parts[0].expr, ctx);
            let result = '';
            let cursor = 0;
            for (const { start, end, expr } of parts){
                result += template.slice(cursor, start) + String(read(expr, ctx));
                cursor = end;
            }
            return result + template.slice(cursor);
        }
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
    const pipeSegments = expr.includes('|') ? splitTopLevel(expr, '|') : [
        expr
    ];
    if (pipeSegments.length > 1) {
        let result = evalExpr(pipeSegments[0], ctx);
        for(let i = 1; i < pipeSegments.length; i++){
            result = applyFilter(pipeSegments[i], result);
        }
        return result;
    }
    const strLit = expr.match(/^'([^'\\]*)'$|^"([^"\\]*)"$/);
    if (strLit) return strLit[1] ?? strLit[2];
    if (/^\d+(\.\d+)?$/.test(expr)) return Number(expr);
    const resolved = resolvePath(expr, {
        args,
        item,
        data,
        root,
        index
    });
    if (resolved !== null && resolved !== undefined) return resolved;
    return evalJsExpr(expr, {
        args,
        item,
        data,
        root,
        index
    });
}
function getFilenamePath(value) {
    if (!/^[a-z][a-z\d+.-]*:\/\//i.test(value)) return value;
    let segment;
    try {
        const pathname = new URL(value).pathname.replace(/\/+$/, '');
        segment = pathname.slice(pathname.lastIndexOf('/') + 1);
    } catch  {
        return value;
    }
    try {
        const decoded = decodeURIComponent(segment);
        return /[/\\\0]/.test(decoded) ? segment : decoded;
    } catch  {
        return segment;
    }
}
function applyFilter(filterExpr, value) {
    const match = filterExpr.match(/^(\w+)(?:\((.+)\))?$/);
    if (!match) return value;
    const [, name, rawArgs] = match;
    const filterArg = rawArgs?.replace(/^['"]|['"]$/g, '') ?? '';
    switch(name){
        case 'default':
            {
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
        case 'truncate':
            {
                const n = parseInt(filterArg, 10) || 50;
                return typeof value === 'string' && value.length > n ? `${value.slice(0, n)}...` : value;
            }
        case 'replace':
            {
                if (typeof value !== 'string' || rawArgs === undefined) return value;
                const [from, to] = splitTopLevel(rawArgs, ',').map((s)=>s.replace(/^['"]|['"]$/g, ''));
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
            return typeof value === 'string' ? value.toLowerCase().replace(/[^\p{L}\p{N}]+/gu, '-').replace(/^-|-$/g, '') : value;
        case 'sanitize':
            return typeof value === 'string' ? value.replace(/[<>:"/\\|?*\x00-\x1f]/g, '_') : value;
        case 'ext':
            {
                if (typeof value !== 'string') return value;
                const filenamePath = getFilenamePath(value);
                const lastDot = filenamePath.lastIndexOf('.');
                const lastSlash = Math.max(filenamePath.lastIndexOf('/'), filenamePath.lastIndexOf('\\'));
                return lastDot > lastSlash ? filenamePath.slice(lastDot) : '';
            }
        case 'basename':
            {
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
    if (rootName === 'args') {
        obj = args;
        rest = parts.slice(1);
    } else if (rootName === 'item') {
        obj = item;
        rest = parts.slice(1);
    } else if (rootName === 'data') {
        obj = data;
        rest = parts.slice(1);
    } else if (rootName === 'root') {
        obj = root;
        rest = parts.slice(1);
    } else if (rootName === 'index') return parts.length === 1 ? index : null;
    else {
        obj = item;
        rest = parts;
    }
    for (const part of rest){
        if (isRecord(obj)) obj = Object.hasOwn(obj, part) ? obj[part] : undefined;
        else if (Array.isArray(obj) && /^\d+$/.test(part)) obj = obj[parseInt(part, 10)];
        else return null;
    }
    return obj;
}
const FORBIDDEN_EXPR_PATTERNS = /\b(constructor|__proto__|prototype|globalThis|process|require|import|eval)\b/;
function serializeInput(obj) {
    try {
        return JSON.stringify(obj, (_key, value)=>typeof value === 'bigint' ? value.toString() : value);
    } catch (err) {
        log.warn(`[pipeline/template] Cannot serialize input: ${err instanceof Error ? err.message : String(err)}`);
        return '{}';
    }
}
const MAX_VM_CACHE_SIZE = 256;
const _vmCache = new Map();
function getOrCompileScript(expr) {
    const cached = _vmCache.get(expr);
    if (cached) return cached;
    const entry = {
        script: new vm.Script(`(${expr})`),
        reads: sourceReads(expr)
    };
    if (_vmCache.size >= MAX_VM_CACHE_SIZE) {
        const firstKey = _vmCache.keys().next().value;
        if (firstKey !== undefined) _vmCache.delete(firstKey);
    }
    _vmCache.set(expr, entry);
    return entry;
}
function createRealm() {
    const context = vm.createContext(Object.create(null), {
        codeGeneration: {
            strings: false,
            wasm: false
        }
    });
    const decode = vm.runInContext('JSON.parse', context);
    return {
        context,
        decode
    };
}
let sharedRealm;
function evalJsExpr(expr, ctx) {
    if (expr.length > 2000 || FORBIDDEN_EXPR_PATTERNS.test(expr)) return undefined;
    try {
        const { script, reads } = getOrCompileScript(expr);
        const { context, decode } = reads.writes ? createRealm() : sharedRealm ??= createRealm();
        const copy = (input)=>{
            const json = serializeInput(input);
            return json === undefined ? undefined : decode(json);
        };
        context.args = copy(ctx.args ?? {});
        context.item = copy(ctx.item ?? {});
        context.data = reads.data ? copy(ctx.data) : undefined;
        context.root = reads.root ? copy(ctx.root) : undefined;
        context.index = ctx.index ?? 0;
        try {
            return script.runInContext(context, {
                timeout: 50
            });
        } finally{
            context.args = context.item = context.data = context.root = undefined;
        }
    } catch  {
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


//# sourceURL=pipeline/template.ts
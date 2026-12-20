import { render, evalExpr, prepareTemplate } from '../template.js';
import { isRecord } from '../../utils.js';
export async function stepSelect(_page, params, data, args) {
    const pathStr = String(render(params, {
        args,
        data
    }));
    if (data && typeof data === 'object') {
        let current = data;
        for (const part of pathStr.split('.')){
            if (isRecord(current)) current = current[part];
            else if (Array.isArray(current) && /^\d+$/.test(part)) current = current[parseInt(part, 10)];
            else return null;
        }
        return current;
    }
    return data;
}
export async function stepMap(_page, params, data, args) {
    if (!data || typeof data !== 'object') return data;
    let source = data;
    if (isRecord(params) && 'select' in params) {
        source = await stepSelect(null, params.select, data, args);
    }
    if (!source || typeof source !== 'object') return source;
    let items = Array.isArray(source) ? source : [
        source
    ];
    if (isRecord(source) && Array.isArray(source.data)) items = source.data;
    const fields = Object.entries(isRecord(params) ? params : {}).filter(([key])=>key !== 'select').map(([key, template])=>[
            key,
            prepareTemplate(template).render
        ]);
    return Array.from(items, (item, index)=>{
        const ctx = {
            args,
            data: source,
            root: data,
            item,
            index
        };
        const row = {};
        for (const [key, evaluate] of fields)row[key] = evaluate(ctx);
        return row;
    });
}
export async function stepFilter(_page, params, data, args) {
    if (!Array.isArray(data)) return data;
    return data.filter((item, i)=>evalExpr(String(params), {
            args,
            item,
            index: i
        }));
}
function toFiniteNumber(value) {
    return typeof value === 'number' && Number.isFinite(value) ? value : null;
}
export async function stepSort(_page, params, data, _args) {
    if (!Array.isArray(data)) return data;
    const key = isRecord(params) ? String(params.by ?? '') : String(params);
    const reverse = isRecord(params) ? params.order === 'desc' : false;
    return [
        ...data
    ].sort((a, b)=>{
        const left = isRecord(a) ? a[key] : undefined;
        const right = isRecord(b) ? b[key] : undefined;
        const leftNum = toFiniteNumber(left);
        const rightNum = toFiniteNumber(right);
        let cmp;
        if (leftNum !== null && rightNum !== null) cmp = leftNum - rightNum;
        else if (leftNum !== null) cmp = -1;
        else if (rightNum !== null) cmp = 1;
        else cmp = String(left ?? '').localeCompare(String(right ?? ''), undefined, {
            numeric: true
        });
        return reverse ? -cmp : cmp;
    });
}
export async function stepLimit(_page, params, data, args) {
    if (!Array.isArray(data)) return data;
    return data.slice(0, Number(render(params, {
        args,
        data
    })));
}


//# sourceURL=pipeline/steps/transform.ts
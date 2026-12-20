export { pageLifetimeCode } from './errors.js';
export { cookieHeaderForUrl } from './cookies.js';
export function evaluateOnce(page, js) {
    return page.evaluateOnce ? page.evaluateOnce(js) : page.evaluate(js);
}
export function isUnsupportedBrowserAction(error, action = 'cdp') {
    return error instanceof Error && (!('code' in error) || error.code == null) && error.message.toLowerCase() === `unknown action: ${action}`;
}
export async function tryNativeInput(input, action = 'cdp') {
    try {
        await input();
        return true;
    } catch (error) {
        if (!isUnsupportedBrowserAction(error, action)) throw error;
        return false;
    }
}
function describeJsonError(err) {
    return err instanceof Error ? err.message : String(err);
}
export function serializeFunctionForEval(fn, args = []) {
    const source = fn.toString().trim();
    const isFunctionSource = /^(async\s+)?function[\s(]/.test(source) || /^(async\s*)?(\([^)]*\)|[A-Za-z_$][\w$]*)\s*=>/.test(source);
    if (!isFunctionSource || source.includes('[native code]')) {
        throw new Error('page.evaluate(fn) requires a serializable arrow/function expression');
    }
    let serializedArgs;
    try {
        serializedArgs = JSON.stringify(args);
    } catch (err) {
        throw new Error(`page.evaluate arguments must be JSON-serializable: ${describeJsonError(err)}`);
    }
    if (serializedArgs === undefined) {
        throw new Error('page.evaluate arguments must be JSON-serializable');
    }
    return `(${source})(...${serializedArgs})`;
}
export function wrapForEval(js) {
    if (typeof js !== 'string') return 'undefined';
    const code = js.trim();
    if (!code) return 'undefined';
    if (/^\([\s\S]*\)\s*\(.*\)\s*$/.test(code)) return code;
    if (/^(async\s+)?(\([^)]*\)|[A-Za-z_]\w*)\s*=>/.test(code)) return `(${code})()`;
    if (/^(async\s+)?function[\s(]/.test(code)) return `(${code})()`;
    return code;
}
export function buildEvaluateExpression(input, args = []) {
    if (typeof input === 'function') {
        return serializeFunctionForEval(input, args);
    }
    if (args.length > 0) {
        throw new Error('page.evaluate string input does not accept args; use page.evaluate(fn, ...args) instead');
    }
    return wrapForEval(input);
}


//# sourceURL=browser/utils.ts
import { log } from './logger.js';
const _hooks = globalThis.__opencli_hooks__ ??= new Map();
function addHook(name, fn) {
    const list = _hooks.get(name) ?? [];
    if (list.includes(fn)) return;
    list.push(fn);
    _hooks.set(name, list);
}
export function onStartup(fn) {
    addHook('onStartup', fn);
}
export function onBeforeExecute(fn) {
    addHook('onBeforeExecute', fn);
}
export function onAfterExecute(fn) {
    addHook('onAfterExecute', fn);
}
export async function emitHook(name, ctx, result) {
    const handlers = _hooks.get(name);
    if (!handlers || handlers.length === 0) return;
    for (const fn of handlers){
        try {
            await fn(ctx, result);
        } catch (err) {
            log.warn(`Hook ${name} handler failed: ${err instanceof Error ? err.message : String(err)}`);
        }
    }
}
export function clearAllHooks() {
    _hooks.clear();
}


//# sourceURL=hooks.ts
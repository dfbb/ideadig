import { SessionBusyError } from '../errors.js';
const EXTENSION_TRANSIENT_PATTERNS = [
    'Extension disconnected',
    'Extension not connected',
    'attach failed',
    'Detached while handling command',
    'Debugger is not attached to the tab',
    'no longer exists',
    'No tab with id',
    'CDP connection',
    'Daemon command failed',
    'No window with id'
];
const TARGET_NAVIGATION_PATTERNS = [
    'Inspected target navigated or closed'
];
function errorMessage(err) {
    return err instanceof Error ? err.message : String(err);
}
const UNKNOWN_OUTCOME_CODES = new Set([
    'command_result_unknown',
    'command_lost',
    'result_evicted',
    'detached_mid_command',
    'cdp_timeout',
    'chrome_call_timeout',
    'outcome_unknown'
]);
export function isUnknownOutcomeError(err) {
    return findBrowserErrorCode(err, UNKNOWN_OUTCOME_CODES) !== undefined;
}
const PRESERVE_PAGE_CODES = new Set([
    ...UNKNOWN_OUTCOME_CODES,
    'target_navigated',
    'javascript_dialog_open',
    'tab_discarded',
    'attach_restricted',
    'bind_identity_mismatch',
    'bound_tab_mismatch',
    'bound_tab_gone',
    'bound_tab_not_debuggable',
    'stale_page'
]);
export function shouldPreservePage(err) {
    return findBrowserErrorCode(err, PRESERVE_PAGE_CODES) !== undefined;
}
export function recoverProbe(err) {
    if (shouldPreservePage(err) || err instanceof SessionBusyError) throw err;
    return null;
}
export function pageLifetimeCode(err) {
    return findBrowserErrorCode(err, UNKNOWN_OUTCOME_CODES) ?? findBrowserErrorCode(err, PRESERVE_PAGE_CODES);
}
function findBrowserErrorCode(err, codes) {
    const seen = new Set();
    let current = err;
    while(current && typeof current === 'object' && !seen.has(current)){
        seen.add(current);
        const { code, outcome } = current;
        if (typeof code === 'string' && codes.has(code)) return code;
        if (outcome === 'unknown' && codes.has('outcome_unknown')) return 'outcome_unknown';
        current = current.cause;
    }
    return undefined;
}
const ERROR_CODE_ADVICE = {
    attach_failed: {
        kind: 'extension-transient',
        retryable: true,
        delayMs: 1500
    },
    tab_gone: {
        kind: 'extension-transient',
        retryable: true,
        delayMs: 1500
    },
    target_navigated: {
        kind: 'target-navigation',
        retryable: true,
        delayMs: 200
    }
};
export function classifyBrowserError(err) {
    if (isUnknownOutcomeError(err)) return {
        kind: 'non-retryable',
        retryable: false,
        delayMs: 0
    };
    const code = err && typeof err === 'object' ? err.code : undefined;
    if (typeof code === 'string' && code) {
        return Object.hasOwn(ERROR_CODE_ADVICE, code) ? ERROR_CODE_ADVICE[code] : {
            kind: 'non-retryable',
            retryable: false,
            delayMs: 0
        };
    }
    const msg = errorMessage(err);
    if (EXTENSION_TRANSIENT_PATTERNS.some((p)=>msg.includes(p))) {
        return {
            kind: 'extension-transient',
            retryable: true,
            delayMs: 1500
        };
    }
    if (TARGET_NAVIGATION_PATTERNS.some((p)=>msg.includes(p))) {
        return {
            kind: 'target-navigation',
            retryable: true,
            delayMs: 200
        };
    }
    if (msg.includes('-32000') && /target|context/i.test(msg)) {
        return {
            kind: 'target-navigation',
            retryable: true,
            delayMs: 200
        };
    }
    return {
        kind: 'non-retryable',
        retryable: false,
        delayMs: 0
    };
}
export function isTransientBrowserError(err) {
    return classifyBrowserError(err).retryable;
}


//# sourceURL=browser/errors.ts
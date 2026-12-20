import { assertBrowserDispatch, browserCommandScope } from './command-scope.js';
import { sleep } from '../utils.js';
import { BrowserConnectError, SessionBusyError } from '../errors.js';
import { COMMAND_RESULT_UNKNOWN_CODE, COMMAND_RESULT_UNKNOWN_HINT } from '../daemon-utils.js';
import { classifyBrowserError, isUnknownOutcomeError } from './errors.js';
import { profileRouteParams, resolveProfileSelection } from './profile.js';
import { DEFAULT_BROWSER_CONNECT_TIMEOUT, getConfiguredBrowserCommandTimeout } from './config.js';
import { ensureBrowserBridgeReady } from './daemon-lifecycle.js';
import { isPreDispatchError } from './bridge-readiness.js';
import { fetchDaemonStatus, getDaemonHealth, requestDaemon, requestDaemonShutdown } from './daemon-transport.js';
let _idCounter = 0;
function generateId() {
    return `cmd_${process.pid}_${Date.now()}_${++_idCounter}`;
}
export function generateRunId() {
    return `run_${process.pid}_${Date.now()}_${++_idCounter}`;
}
export function setDaemonRunContext(ctx) {
    browserCommandScope().lease = ctx;
}
export function clearDaemonRunContext(runId) {
    const scope = browserCommandScope();
    if (scope.lease?.runId === runId) scope.lease = null;
}
export async function releaseSiteSessionLease(params) {
    try {
        await requestDaemon('/command', {
            method: 'POST',
            headers: {
                'Content-Type': 'application/json'
            },
            body: JSON.stringify({
                id: generateId(),
                action: 'lease-release',
                runId: params.runId,
                session: params.session,
                surface: params.surface
            }),
            timeout: 2000
        });
    } catch  {}
}
export async function acquireSiteSlot(params) {
    return await sendCommand('slot-acquire', {
        ...params,
        timeoutMs: params.waitMs
    });
}
const DEFAULT_COMMAND_TIMEOUT_SECONDS = 120;
const EXTENSION_OP_TIMEOUT_MARGIN_MS = 15_000;
const HTTP_TIMEOUT_MARGIN_MS = 10_000;
export function setDaemonCommandTimeoutSeconds(seconds) {
    browserCommandScope().timeout = typeof seconds === 'number' && seconds > 0 ? Math.ceil(seconds) : null;
}
function effectiveCommandTimeoutSeconds(params) {
    const envTimeout = getConfiguredBrowserCommandTimeout();
    const base = browserCommandScope().timeout ?? envTimeout ?? DEFAULT_COMMAND_TIMEOUT_SECONDS;
    if (typeof params.timeoutMs === 'number' && params.timeoutMs > 0) {
        return Math.max(base, Math.ceil((params.timeoutMs + EXTENSION_OP_TIMEOUT_MARGIN_MS) / 1000));
    }
    return base;
}
export const MIN_JOURNAL_EXTENSION_VERSION = '1.0.22';
function versionAtLeast(version, min) {
    if (!version) return false;
    const a = version.replace(/^v/, '').split('-')[0].split('.').map(Number);
    const b = min.split('.').map(Number);
    if (a.length < 3 || a.some(Number.isNaN)) return false;
    for(let i = 0; i < 3; i++){
        const d = a[i] - (b[i] ?? 0);
        if (d !== 0) return d > 0;
    }
    return true;
}
export function supportsCommandJournal(version, compatRange) {
    return !!compatRange && versionAtLeast(version, MIN_JOURNAL_EXTENSION_VERSION);
}
export { isUnknownOutcomeError } from './errors.js';
const TRANSPORT_MAX_ATTEMPTS = 4;
const PRE_CONNECT_ERROR_CODES = new Set([
    'ECONNREFUSED',
    'UND_ERR_CONNECT_TIMEOUT',
    'EHOSTUNREACH',
    'ENETUNREACH',
    'ENOTFOUND'
]);
function isPreConnectFetchError(err) {
    const queue = [
        err
    ];
    const seen = new Set();
    while(queue.length){
        const current = queue.pop();
        if (!current || typeof current !== 'object' || seen.has(current)) continue;
        seen.add(current);
        const { code, cause, errors } = current;
        if (typeof code === 'string' && PRE_CONNECT_ERROR_CODES.has(code)) return true;
        if (cause) queue.push(cause);
        if (Array.isArray(errors)) queue.push(...errors);
    }
    return false;
}
export class BrowserCommandError extends Error {
    code;
    hint;
    constructor(message, code, hint){
        super(message), this.code = code, this.hint = hint;
        this.name = 'BrowserCommandError';
    }
}
export { fetchDaemonStatus, getDaemonHealth, requestDaemonShutdown };
async function sendCommandRaw(action, params) {
    assertBrowserDispatch();
    const { lease } = browserCommandScope();
    const timeoutSeconds = effectiveCommandTimeoutSeconds(params);
    const deadlineAt = Date.now() + timeoutSeconds * 1000;
    const rawWindowMode = process.env.OPENCLI_WINDOW;
    const envWindowMode = rawWindowMode === 'foreground' || rawWindowMode === 'background' ? rawWindowMode : undefined;
    const routing = params.contextId || params.preferredContextId ? {
        contextId: params.contextId,
        preferredContextId: params.preferredContextId
    } : profileRouteParams(resolveProfileSelection());
    const contextId = routing.contextId;
    const preferredContextId = routing.preferredContextId;
    const windowMode = params.windowMode ?? envWindowMode;
    const rawIdleTimeout = process.env.OPENCLI_BROWSER_IDLE_TIMEOUT;
    const envIdleTimeout = rawIdleTimeout && /^\d+$/.test(rawIdleTimeout) && Number(rawIdleTimeout) > 0 ? Number(rawIdleTimeout) : undefined;
    const idleTimeout = params.idleTimeout ?? envIdleTimeout;
    let id = generateId();
    let ensureUsed = false;
    let semanticRetryUsed = false;
    let executorJournaled = null;
    const ensureBridge = async ()=>{
        assertBrowserDispatch();
        const remainingSeconds = Math.ceil((deadlineAt - Date.now()) / 1000);
        const health = await ensureBrowserBridgeReady({
            timeoutSeconds: Math.max(1, Math.min(DEFAULT_BROWSER_CONNECT_TIMEOUT, remainingSeconds)),
            contextId,
            preferredContextId,
            verbose: false
        });
        executorJournaled = supportsCommandJournal(health.status?.extensionVersion, health.status?.extensionCompatRange);
    };
    for(let attempt = 1; attempt <= TRANSPORT_MAX_ATTEMPTS; attempt++){
        assertBrowserDispatch();
        if (attempt > 1 && Date.now() >= deadlineAt) {
            throw new BrowserCommandError('Browser command deadline exhausted across transport retries.', COMMAND_RESULT_UNKNOWN_CODE, COMMAND_RESULT_UNKNOWN_HINT);
        }
        const remainingMs = Math.max(1000, deadlineAt - Date.now());
        const command = {
            id,
            action,
            ...params,
            timeout: timeoutSeconds,
            deadlineAt,
            ...contextId && {
                contextId
            },
            ...preferredContextId && {
                preferredContextId
            },
            ...windowMode && {
                windowMode
            },
            ...idleTimeout !== undefined && {
                idleTimeout
            },
            ...lease
        };
        try {
            const res = await requestDaemon('/command', {
                method: 'POST',
                headers: {
                    'Content-Type': 'application/json'
                },
                body: JSON.stringify(command),
                timeout: remainingMs + HTTP_TIMEOUT_MARGIN_MS
            });
            const result = await res.json();
            if (result.ok) return result;
            if (result.errorCode === 'session_busy' || result.errorCode === 'slot_wait_timeout' || result.errorCode === 'slot_conflict') {
                throw new SessionBusyError(result.error ?? 'The site session is busy.', result.errorHint);
            }
            if (isUnknownOutcomeError({
                code: result.errorCode
            })) {
                throw new BrowserCommandError(result.error ?? 'Browser command result is unknown', result.errorCode, result.errorHint);
            }
            if (isPreDispatchError(result.errorCode) && !ensureUsed) {
                ensureUsed = true;
                await ensureBridge();
                continue;
            }
            if (result.errorCode === 'daemon_shutting_down' && !ensureUsed) {
                ensureUsed = true;
                await ensureBridge();
                if (executorJournaled) continue;
                throw new BrowserCommandError(result.error ?? 'Daemon shut down mid-command; the command may have already been applied.', COMMAND_RESULT_UNKNOWN_CODE, COMMAND_RESULT_UNKNOWN_HINT);
            }
            const advice = classifyBrowserError(new BrowserCommandError(result.error ?? '', result.errorCode));
            if (result.errorCode && advice.kind === 'extension-transient' && !semanticRetryUsed) {
                semanticRetryUsed = true;
                id = generateId();
                await sleep(advice.delayMs);
                continue;
            }
            throw new BrowserCommandError(result.error ?? 'Daemon command failed', result.errorCode, result.errorHint);
        } catch (err) {
            if (err instanceof BrowserCommandError || err instanceof BrowserConnectError || err instanceof SessionBusyError) throw err;
            if (err instanceof Error && err.name === 'AbortError') {
                throw new BrowserCommandError('Browser command timed out client-side; the page may still have applied it.', COMMAND_RESULT_UNKNOWN_CODE, COMMAND_RESULT_UNKNOWN_HINT);
            }
            if (err instanceof TypeError) {
                await ensureBridge();
                if (executorJournaled || isPreConnectFetchError(err)) continue;
                throw new BrowserCommandError('Connection to the daemon was lost mid-command; it may have already been applied.', COMMAND_RESULT_UNKNOWN_CODE, COMMAND_RESULT_UNKNOWN_HINT);
            }
            throw err;
        }
    }
    throw new BrowserCommandError('sendCommand: max attempts exhausted', 'max_attempts_exhausted');
}
export async function sendCommand(action, params = {}) {
    const result = await sendCommandRaw(action, params);
    return result.data;
}
export async function sendCommandFull(action, params = {}) {
    const result = await sendCommandRaw(action, params);
    return {
        data: result.data,
        page: result.page
    };
}
export async function bindTab(session, opts = {}) {
    return sendCommand('bind', {
        session,
        surface: 'browser',
        ...opts
    });
}


//# sourceURL=browser/daemon-client.ts
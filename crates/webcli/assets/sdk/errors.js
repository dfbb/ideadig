export const EXIT_CODES = {
    SUCCESS: 0,
    GENERIC_ERROR: 1,
    USAGE_ERROR: 2,
    EMPTY_RESULT: 66,
    SERVICE_UNAVAIL: 69,
    TEMPFAIL: 75,
    NOPERM: 77,
    CONFIG_ERROR: 78,
    INTERRUPTED: 130
};
export class CliError extends Error {
    code;
    hint;
    exitCode;
    constructor(code, message, hint, exitCode = EXIT_CODES.GENERIC_ERROR){
        super(message);
        this.name = new.target.name;
        this.code = code;
        this.hint = hint;
        this.exitCode = exitCode;
    }
}
const TRACE_RECEIPT_SYMBOL = Symbol.for('opencli.traceReceipt');
export function attachTraceReceipt(err, receipt) {
    if (!err || typeof err !== 'object' && typeof err !== 'function') return;
    try {
        Object.defineProperty(err, TRACE_RECEIPT_SYMBOL, {
            value: receipt,
            enumerable: false,
            configurable: true
        });
    } catch  {}
}
export function getTraceReceipt(err) {
    if (!err || typeof err !== 'object' && typeof err !== 'function') return undefined;
    return err[TRACE_RECEIPT_SYMBOL];
}
export class BrowserConnectError extends CliError {
    kind;
    constructor(message, hint, kind = 'unknown'){
        super('BROWSER_CONNECT', message, hint, EXIT_CODES.SERVICE_UNAVAIL);
        this.kind = kind;
    }
}
export class CommandExecutionError extends CliError {
    constructor(message, hint){
        super('COMMAND_EXEC', message, hint, EXIT_CODES.GENERIC_ERROR);
    }
}
export class ConfigError extends CliError {
    constructor(message, hint){
        super('CONFIG', message, hint, EXIT_CODES.CONFIG_ERROR);
    }
}
export class AuthRequiredError extends CliError {
    domain;
    constructor(domain, message, hint){
        super('AUTH_REQUIRED', message ?? `Not logged in to ${domain}`, hint ?? `Please open Chrome or Chromium and log in to https://${domain}`, EXIT_CODES.NOPERM);
        this.domain = domain;
    }
}
export class TimeoutError extends CliError {
    constructor(label, seconds, hint){
        super('TIMEOUT', `${label} timed out after ${seconds}s`, hint ?? 'Try again, or increase the global browser command timeout with OPENCLI_BROWSER_COMMAND_TIMEOUT (seconds)', EXIT_CODES.TEMPFAIL);
    }
}
export class ArgumentError extends CliError {
    constructor(message, hint){
        super('ARGUMENT', message, hint, EXIT_CODES.USAGE_ERROR);
    }
}
export class SessionBusyError extends CliError {
    constructor(message, hint){
        super('SESSION_BUSY', message, hint, EXIT_CODES.TEMPFAIL);
    }
}
export class EmptyResultError extends CliError {
    constructor(command, hint){
        super('EMPTY_RESULT', `${command} returned no data`, hint ?? 'The page structure may have changed, or you may need to log in', EXIT_CODES.EMPTY_RESULT);
    }
}
export function adapterLoadError(message, hint) {
    return new CliError('ADAPTER_LOAD', message, hint, EXIT_CODES.SERVICE_UNAVAIL);
}
export function selectorError(selector, hint) {
    return new CliError('SELECTOR', `Could not find element: ${selector}`, hint ?? 'The page UI may have changed. Please report this issue.', EXIT_CODES.GENERIC_ERROR);
}
export class PluginError extends CliError {
    constructor(message, hint){
        super('PLUGIN', message, hint, EXIT_CODES.GENERIC_ERROR);
    }
}
export class LoginWallError extends CliError {
    status;
    url;
    bodyPreview;
    constructor(message, status, url, bodyPreview, hint){
        super('LOGIN_WALL', message, hint ?? 'The server returned an HTML page instead of JSON — likely a login wall, rate limit, or WAF challenge. Try re-logging in via your browser, or wait a few minutes before retrying.', EXIT_CODES.NOPERM);
        this.status = status;
        this.url = url;
        this.bodyPreview = bodyPreview;
    }
}
export function getErrorMessage(error) {
    return error instanceof Error ? error.message : String(error);
}
function serializeCause(cause, depth = 0) {
    if (depth > 10) return '(cause chain truncated)';
    if (cause instanceof Error) {
        const parts = [
            cause.message
        ];
        if (cause.cause) parts.push(`  caused by: ${serializeCause(cause.cause, depth + 1)}`);
        return parts.join('\n');
    }
    return String(cause);
}
export function toEnvelope(err) {
    const cause = err instanceof Error && err.cause ? serializeCause(err.cause) : undefined;
    const traceReceipt = getTraceReceipt(err);
    const trace = traceReceipt ? {
        traceId: traceReceipt.traceId,
        dir: traceReceipt.traceDir,
        summaryPath: traceReceipt.summaryPath,
        receiptPath: traceReceipt.receiptPath,
        status: traceReceipt.status
    } : undefined;
    const isCliErrorLike = err !== null && typeof err === 'object' && typeof err.code === 'string' && typeof err.message === 'string' && typeof err.exitCode === 'number';
    if (err instanceof CliError || isCliErrorLike) {
        const e = err;
        return {
            ok: false,
            error: {
                code: e.code,
                message: e.message,
                ...typeof e.hint === 'string' && e.hint ? {
                    help: e.hint
                } : {},
                exitCode: e.exitCode ?? EXIT_CODES.GENERIC_ERROR,
                ...cause ? {
                    cause
                } : {}
            },
            ...trace ? {
                trace
            } : {}
        };
    }
    const msg = getErrorMessage(err);
    return {
        ok: false,
        error: {
            code: 'UNKNOWN',
            message: msg,
            exitCode: EXIT_CODES.GENERIC_ERROR,
            ...cause ? {
                cause
            } : {}
        },
        ...trace ? {
            trace
        } : {}
    };
}


//# sourceURL=errors.ts
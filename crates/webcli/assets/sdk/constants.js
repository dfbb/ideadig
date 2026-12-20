export const DEFAULT_FETCH_TIMEOUT_MS = 30_000;
export const DEFAULT_BROWSER_FETCH_TIMEOUT_MS = 15_000;
export const DEFAULT_DAEMON_PORT = 19825;
export const DAEMON_HOST = '127.0.0.1';
export function unsupportedDaemonPortEnvMessage(value) {
    const suffix = value ? ` (received ${value})` : '';
    return `OPENCLI_DAEMON_PORT is no longer supported${suffix}. ` + `The OpenCLI Chrome extension can only connect to ${DAEMON_HOST}:${DEFAULT_DAEMON_PORT}. ` + 'Unset OPENCLI_DAEMON_PORT and rerun opencli.';
}
export function isIgnorableDaemonPortEnv(value) {
    if (value === undefined) return true;
    const trimmed = value.trim();
    if (!trimmed) return true;
    return Number(trimmed) === DEFAULT_DAEMON_PORT;
}


//# sourceURL=constants.ts
export const SESSION_LEASE_TTL_MS = 45_000;
export const SESSION_BUSY_CODE = 'session_busy';
export function getSessionLeaseKey(contextId, surface, session) {
    return `${contextId}␟${surface}␟${encodeURIComponent(session)}`;
}
export function parseSessionLeaseKey(key) {
    const parts = key.split('␟');
    if (parts.length !== 3) return null;
    const [contextId, surface, encodedSession] = parts;
    if (!contextId || !surface || !encodedSession) return null;
    try {
        return {
            contextId,
            surface,
            session: decodeURIComponent(encodedSession)
        };
    } catch  {
        return {
            contextId,
            surface,
            session: encodedSession
        };
    }
}
export function parsePidFromRunId(runId) {
    const match = /^run_(\d+)_/.exec(runId);
    if (!match) return null;
    const pid = Number(match[1]);
    return Number.isInteger(pid) && pid > 0 ? pid : null;
}
export function parsePidFromCommandId(id) {
    const match = /^(?:run|cmd)_(\d+)_/.exec(id);
    if (!match) return null;
    const pid = Number(match[1]);
    return Number.isInteger(pid) && pid > 0 ? pid : null;
}
export function isSessionLeaseCommand(command) {
    return command.surface === 'adapter' && command.siteSession === 'persistent' && command.access === 'write' && typeof command.session === 'string' && command.session.length > 0 && typeof command.runId === 'string' && command.runId.length > 0;
}
export class SessionLeaseRegistry {
    ttlMs;
    leases = new Map();
    constructor(ttlMs = SESSION_LEASE_TTL_MS){
        this.ttlMs = ttlMs;
    }
    touch(key, input) {
        const current = this.leases.get(key);
        const alive = current !== undefined && (input.now - current.lastSeenAt <= this.ttlMs || input.hasPendingWork?.(current.runId) === true);
        if (current !== undefined && alive && current.runId !== input.runId) {
            return {
                granted: false,
                holder: current
            };
        }
        const holder = current !== undefined && current.runId === input.runId ? {
            ...current,
            command: input.command,
            lastSeenAt: input.now
        } : {
            runId: input.runId,
            command: input.command,
            pid: parsePidFromRunId(input.runId),
            startedAt: input.now,
            lastSeenAt: input.now
        };
        this.leases.set(key, holder);
        return {
            granted: true,
            holder
        };
    }
    heartbeat(key, runId, now) {
        const current = this.leases.get(key);
        if (current !== undefined && current.runId === runId) current.lastSeenAt = now;
    }
    releaseByRunId(runId) {
        for (const [key, holder] of this.leases){
            if (holder.runId === runId) this.leases.delete(key);
        }
    }
    get(key, now) {
        const current = this.leases.get(key);
        if (current === undefined) return undefined;
        if (now - current.lastSeenAt > this.ttlMs) {
            this.leases.delete(key);
            return undefined;
        }
        return current;
    }
    list(now, hasPendingWork) {
        const out = [];
        for (const [key, holder] of this.leases){
            const alive = now - holder.lastSeenAt <= this.ttlMs || hasPendingWork?.(holder.runId) === true;
            if (alive) out.push({
                key,
                ...holder
            });
        }
        return out;
    }
}
export function buildSessionBusyFailure(session, holder, now) {
    const heldSeconds = Math.max(0, Math.round((now - holder.startedAt) / 1000));
    const who = holder.pid != null ? `${holder.command} (pid ${holder.pid})` : holder.command;
    const stop = holder.pid != null ? `Wait for it to finish, or stop it with \`kill ${holder.pid}\` if it is stuck.` : 'Wait for it to finish, or stop that process if it is stuck.';
    return {
        message: `Session "${session}" is busy: ${who} has been driving it for ${heldSeconds}s.`,
        errorCode: SESSION_BUSY_CODE,
        errorHint: `${stop} Read-only commands are not blocked.`,
        status: 409
    };
}


//# sourceURL=session-lease.ts
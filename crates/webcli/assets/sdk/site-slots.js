export function slotSessionName(site, slot) {
    return `site:${site}#${slot}`;
}
export function slotPoolKey(contextId, site) {
    return `${contextId}␟${site}`;
}
export function parseSlotSession(session) {
    if (typeof session !== 'string') return null;
    const match = /^site:(.+)#(\d+)$/.exec(session);
    return match ? {
        site: match[1],
        slot: Number(match[2])
    } : null;
}
export const SLOT_WAIT_DEFAULT_MS = 60_000;
export const MAX_SITE_SLOTS = 32;
export const MAX_SLOT_DELAY_MS = 2_147_483_647;
export function validSlotWaitMs(value) {
    return typeof value === 'number' && Number.isFinite(value) && value > 0 && value <= MAX_SLOT_DELAY_MS;
}
export class SiteSlotScheduler {
    pools = new Map();
    runKeys = new Map();
    reacquired = new Set();
    ttlMs;
    random;
    constructor(opts){
        this.ttlMs = opts.ttlMs;
        this.random = opts.random ?? Math.random;
    }
    enqueue(key, input, hasPendingWork = ()=>false) {
        if (!parseSlotPolicy({
            ...input.policy
        })) return 'Invalid slot policy.';
        const existingKey = this.runKeys.get(input.runId);
        if (existingKey !== undefined && existingKey !== key) return 'A run cannot acquire slots in different pools.';
        let pool = this.pools.get(key);
        if (!pool) {
            pool = {
                policy: input.policy,
                slots: [],
                queue: [],
                nextGrantAt: 0
            };
            this.pools.set(key, pool);
        }
        if (pool.policy.poolSize !== input.policy.poolSize || pool.policy.minIntervalMs !== input.policy.minIntervalMs || pool.policy.maxIntervalMs !== input.policy.maxIntervalMs) {
            if (pool.queue.length || pool.slots.some((h)=>this.isAlive(h, input.now, hasPendingWork))) {
                return 'Slot policy cannot change while the pool has active runs or waiters.';
            }
            for (const holder of pool.slots)if (holder) this.runKeys.delete(holder.runId);
            pool.slots = [];
            pool.policy = input.policy;
        }
        while(pool.slots.length < input.policy.poolSize)pool.slots.push(null);
        const held = this.holderOf(input.runId);
        if (held) {
            held.lastSeenAt = input.now;
            this.reacquired.add(input.runId);
            return null;
        }
        if (this.runKeys.get(input.runId) === key) return null;
        this.runKeys.set(input.runId, key);
        pool.queue.push(input.runId);
        return null;
    }
    isWaiting(runId) {
        const key = this.runKeys.get(runId);
        return key !== undefined && this.pools.get(key).queue.includes(runId);
    }
    hasWork() {
        if (this.reacquired.size > 0) return true;
        for (const pool of this.pools.values())if (pool.queue.length > 0) return true;
        return false;
    }
    cancel(runId) {
        const key = this.runKeys.get(runId);
        if (key === undefined) return;
        const pool = this.pools.get(key);
        const i = pool.queue.indexOf(runId);
        if (i < 0) return;
        pool.queue.splice(i, 1);
        this.runKeys.delete(runId);
    }
    touch(runId, now) {
        const held = this.holderOf(runId);
        if (held) held.lastSeenAt = now;
    }
    release(runId) {
        this.reacquired.delete(runId);
        const key = this.runKeys.get(runId);
        if (key === undefined) return;
        const pool = this.pools.get(key);
        const slot = pool.slots.findIndex((h)=>h?.runId === runId);
        if (slot < 0) {
            this.cancel(runId);
            return;
        }
        pool.slots[slot] = null;
        this.runKeys.delete(runId);
    }
    pump(now, hasPendingWork) {
        const grants = [];
        for (const runId of this.reacquired){
            const key = this.runKeys.get(runId);
            const slot = key === undefined ? -1 : this.pools.get(key).slots.findIndex((h)=>h?.runId === runId);
            if (key !== undefined && slot >= 0) grants.push({
                key,
                runId,
                slot
            });
        }
        this.reacquired.clear();
        for (const [key, pool] of this.pools){
            while(pool.queue.length > 0 && now >= pool.nextGrantAt){
                const slot = pool.slots.findIndex((h, i)=>i < pool.policy.poolSize && !this.isAlive(h, now, hasPendingWork));
                if (slot < 0) break;
                const evicted = pool.slots[slot];
                if (evicted) this.runKeys.delete(evicted.runId);
                const runId = pool.queue.shift();
                pool.slots[slot] = {
                    runId,
                    lastSeenAt: now
                };
                const { minIntervalMs, maxIntervalMs } = pool.policy;
                pool.nextGrantAt = now + minIntervalMs + this.random() * Math.max(0, maxIntervalMs - minIntervalMs);
                grants.push({
                    key,
                    runId,
                    slot
                });
            }
        }
        return grants;
    }
    nextWakeAt(now, hasPendingWork) {
        let wake = null;
        const consider = (t)=>{
            wake = wake === null ? t : Math.min(wake, t);
        };
        for (const pool of this.pools.values()){
            if (pool.queue.length === 0) continue;
            if (pool.nextGrantAt > now) consider(pool.nextGrantAt);
            for (const h of pool.slots){
                const expiresAt = h ? h.lastSeenAt + this.ttlMs + 1 : 0;
                if (h && expiresAt > now && !hasPendingWork(h.runId)) consider(expiresAt);
            }
        }
        return wake;
    }
    list(now, hasPendingWork) {
        const out = [];
        for (const [key, pool] of this.pools){
            pool.slots.forEach((h, slot)=>{
                if (slot >= pool.policy.poolSize) return;
                out.push({
                    key,
                    slot,
                    runId: this.isAlive(h, now, hasPendingWork) ? h.runId : null,
                    waiting: pool.queue.length
                });
            });
        }
        return out;
    }
    holderAt(key, slot, now, hasPendingWork) {
        const h = this.pools.get(key)?.slots[slot] ?? null;
        return this.isAlive(h, now, hasPendingWork) ? h.runId : null;
    }
    holderOf(runId) {
        const key = this.runKeys.get(runId);
        if (key === undefined) return undefined;
        return this.pools.get(key).slots.find((h)=>h?.runId === runId) ?? undefined;
    }
    isAlive(h, now, hasPendingWork) {
        return h !== null && (now - h.lastSeenAt <= this.ttlMs || hasPendingWork(h.runId));
    }
}
export class SlotAdmission {
    deps;
    waiters = new Map();
    wakeTimer = null;
    now;
    setTimer;
    clearTimer;
    constructor(deps){
        this.deps = deps;
        this.now = deps.now ?? Date.now;
        this.setTimer = deps.setTimer ?? ((fn, ms)=>setTimeout(fn, ms));
        this.clearTimer = deps.clearTimer ?? ((h)=>clearTimeout(h));
    }
    acquire(input) {
        const { runId } = input;
        if (!validSlotWaitMs(input.waitMs)) {
            input.reply({
                status: 409,
                body: {
                    ok: false,
                    errorCode: 'slot_conflict',
                    error: 'Invalid slot wait budget.'
                }
            });
            return ()=>{};
        }
        const conflict = this.deps.scheduler.enqueue(slotPoolKey(input.contextId, input.site), {
            runId,
            policy: input.policy,
            now: this.now()
        }, this.deps.hasPendingWork);
        if (conflict) {
            input.reply({
                status: 409,
                body: {
                    ok: false,
                    errorCode: 'slot_conflict',
                    error: conflict
                }
            });
            return ()=>{};
        }
        const previous = this.waiters.get(runId);
        if (previous) {
            this.clearTimer(previous.waitTimer);
            previous.reply({
                status: 409,
                body: {
                    ok: false,
                    errorCode: 'slot_superseded',
                    error: 'Superseded by a retry of the same run.'
                }
            });
        }
        const waiter = {
            site: input.site,
            contextId: input.contextId,
            requestedAt: this.now(),
            reply: input.reply,
            waitTimer: this.setTimer(()=>{
                if (this.waiters.get(runId) !== waiter) return;
                this.waiters.delete(runId);
                this.deps.scheduler.cancel(runId);
                waiter.reply({
                    status: 503,
                    body: {
                        ok: false,
                        errorCode: 'slot_wait_timeout',
                        error: `No ${input.site} slot became free within ${Math.round(input.waitMs / 1000)}s.`
                    }
                });
                this.pump();
            }, input.waitMs)
        };
        this.waiters.set(runId, waiter);
        this.pump();
        return ()=>{
            if (this.waiters.get(runId) !== waiter) return;
            this.waiters.delete(runId);
            this.clearTimer(waiter.waitTimer);
            this.deps.scheduler.cancel(runId);
            this.deps.log?.(`[slots] ${runId} left the queue (client gone)`);
            this.pump();
        };
    }
    admitCommand(input) {
        const parsed = parseSlotSession(input.session);
        if (!parsed) return null;
        const holder = this.deps.scheduler.holderAt(slotPoolKey(input.contextId, parsed.site), parsed.slot, this.now(), this.deps.hasPendingWork);
        if (typeof input.runId !== 'string' || !input.runId) {
            if (holder === null) return null;
        } else if (holder === input.runId) {
            this.deps.scheduler.touch(input.runId, this.now());
            return null;
        }
        return {
            status: 409,
            body: {
                ok: false,
                errorCode: 'session_busy',
                error: `Slot session "${input.session}" is not held by this run. Acquire a slot before sending commands.`
            }
        };
    }
    list() {
        return this.deps.scheduler.list(this.now(), this.deps.hasPendingWork);
    }
    release(runId) {
        this.deps.scheduler.release(runId);
        this.pump();
    }
    onWorkSettled(runId) {
        this.deps.scheduler.touch(runId, this.now());
        if (this.deps.scheduler.hasWork()) this.pump();
    }
    pump() {
        const { scheduler, hasPendingWork } = this.deps;
        const now = this.now();
        for(let grants = scheduler.pump(now, hasPendingWork); grants.length; grants = scheduler.pump(now, hasPendingWork)){
            for (const grant of grants){
                const waiter = this.waiters.get(grant.runId);
                if (!waiter) {
                    scheduler.release(grant.runId);
                    continue;
                }
                this.waiters.delete(grant.runId);
                this.clearTimer(waiter.waitTimer);
                const failure = this.deps.routeFailure(waiter.contextId);
                if (failure) {
                    scheduler.release(grant.runId);
                    waiter.reply({
                        status: 503,
                        body: {
                            ok: false,
                            ...failure
                        }
                    });
                    continue;
                }
                const session = slotSessionName(waiter.site, grant.slot);
                const waitedMs = now - waiter.requestedAt;
                this.deps.log?.(`[slots] ${grant.runId} granted ${session} after ${waitedMs}ms`);
                waiter.reply({
                    status: 200,
                    body: {
                        ok: true,
                        data: {
                            session,
                            slot: grant.slot,
                            waitedMs
                        }
                    }
                });
            }
        }
        if (this.wakeTimer !== null) {
            this.clearTimer(this.wakeTimer);
            this.wakeTimer = null;
        }
        if (!scheduler.hasWork()) return;
        const wake = scheduler.nextWakeAt(now, hasPendingWork);
        if (wake !== null) this.wakeTimer = this.setTimer(()=>{
            this.wakeTimer = null;
            this.pump();
        }, Math.max(0, wake - now));
    }
}
export function parseSlotPolicy(body) {
    const num = (v)=>typeof v === 'number' && Number.isFinite(v) && v >= 0 && v <= MAX_SLOT_DELAY_MS ? v : null;
    const poolSize = num(body.poolSize);
    const min = body.minIntervalMs === undefined ? 0 : num(body.minIntervalMs);
    const max = body.maxIntervalMs === undefined ? min : num(body.maxIntervalMs);
    if (poolSize === null || poolSize < 1 || poolSize > MAX_SITE_SLOTS || !Number.isInteger(poolSize) || min === null || max === null) return null;
    return {
        poolSize,
        minIntervalMs: min,
        maxIntervalMs: Math.max(min, max)
    };
}


//# sourceURL=site-slots.ts
import { AsyncLocalStorage } from 'node:async_hooks';
import { ConfigError } from './errors.js';
export var Strategy = /*#__PURE__*/ function(Strategy) {
    Strategy["PUBLIC"] = "public";
    Strategy["LOCAL"] = "local";
    Strategy["COOKIE"] = "cookie";
    Strategy["INTERCEPT"] = "intercept";
    Strategy["UI"] = "ui";
    return Strategy;
}({});
const _registry = globalThis.__opencli_registry__ ??= new Map();
export function cli(opts) {
    const cmd = {
        site: opts.site,
        name: opts.name,
        aliases: opts.aliases,
        description: opts.description ?? '',
        access: opts.access,
        example: opts.example,
        domain: opts.domain,
        strategy: opts.strategy,
        browser: opts.browser,
        args: opts.args ?? [],
        columns: opts.columns,
        func: opts.func,
        pipeline: opts.pipeline,
        footerExtra: opts.footerExtra,
        validateArgs: opts.validateArgs,
        navigateBefore: opts.navigateBefore,
        siteSession: opts.siteSession,
        defaultWindowMode: opts.defaultWindowMode,
        defaultFormat: opts.defaultFormat,
        authStatus: opts.authStatus
    };
    registerCommand(cmd);
    return getRegistry().get(fullName(cmd));
}
export function getRegistry() {
    return globalThis.__opencli_registration_scope__?.getStore() ?? _registry;
}
export async function collectRegistrations(load) {
    const scope = globalThis.__opencli_registration_scope__ ??= new AsyncLocalStorage();
    const commands = new Map();
    const result = await scope.run(commands, load);
    return {
        result,
        commands
    };
}
export function fullName(cmd) {
    return `${cmd.site}/${cmd.name}`;
}
export function snapshotCanonicalCommands(registry) {
    const snapshot = new Map();
    for (const [key, cmd] of registry.entries()){
        if (key === fullName(cmd)) snapshot.set(key, cmd);
    }
    return snapshot;
}
export function stampDiscoveredOrigins(registry, beforeSnapshot, tier) {
    for (const [key, cmd] of registry.entries()){
        if (key !== fullName(cmd)) continue;
        if (tier === 'builtin') {
            cmd.origin ??= 'builtin';
            continue;
        }
        if (beforeSnapshot.get(key) === cmd) continue;
        cmd.origin = tier === 'plugin' ? 'plugin' : beforeSnapshot.has(key) ? 'override' : 'user';
    }
}
export function strategyLabel(cmd) {
    return cmd.strategy ?? "public";
}
function assertShortOptions(cmd) {
    let used;
    for (const arg of cmd.args){
        if (arg.short === undefined) continue;
        used ??= new Set([
            'f',
            'v',
            'h'
        ]);
        if (arg.positional || typeof arg.short !== 'string' || !/^[A-Za-z]$/.test(arg.short) || used.has(arg.short)) {
            throw new ConfigError(`Invalid or duplicate short option for ${fullName(cmd)} argument "${arg.name}".`, 'Use a unique ASCII letter for a named option. The flags -f, -v and -h are reserved.');
        }
        used.add(arg.short);
    }
}
function normalizeCommand(cmd) {
    assertCommandAccess(cmd);
    assertSiteSession(cmd);
    assertShortOptions(cmd);
    const strategy = cmd.strategy ?? (cmd.browser === false ? "public" : "cookie");
    const browser = cmd.browser ?? (strategy !== "public" && strategy !== "local");
    let navigateBefore = cmd.navigateBefore;
    if (navigateBefore === undefined) {
        if (strategy === "cookie" && cmd.domain) {
            navigateBefore = `https://${cmd.domain}`;
        } else if (strategy !== "public" && strategy !== "local") {
            navigateBefore = true;
        }
    }
    return browser ? {
        ...cmd,
        strategy,
        browser: true,
        navigateBefore
    } : {
        ...cmd,
        strategy,
        browser: false,
        navigateBefore
    };
}
function assertCommandAccess(cmd) {
    if (cmd.access === 'read' || cmd.access === 'write') return;
    const key = `${cmd.site}/${cmd.name}`;
    throw new Error(`Command ${key} must declare access: 'read' | 'write'`);
}
function assertSiteSession(cmd) {
    if (cmd.siteSession === undefined) return;
    const key = `${cmd.site}/${cmd.name}`;
    if (cmd.siteSession !== 'ephemeral' && cmd.siteSession !== 'persistent') {
        throw new Error(`Command ${key} siteSession must be one of: ephemeral, persistent`);
    }
}
export function registerCommand(cmd) {
    installCommand(getRegistry(), normalizeCommand(cmd));
}
export function registerCommands(commands) {
    const normalized = commands.map(normalizeCommand);
    const registry = getRegistry();
    for (const cmd of normalized)installCommand(registry, cmd);
}
function installCommand(registry, command) {
    const aliases = normalizeAliases(command.aliases, command.name);
    command.aliases = aliases.length ? aliases : undefined;
    for (const name of [
        command.name,
        ...aliases
    ]){
        const key = `${command.site}/${name}`;
        const previous = registry.get(key);
        if (previous?.aliases) {
            if (fullName(previous) === key) {
                for (const alias of previous.aliases){
                    const oldKey = `${previous.site}/${alias}`;
                    if (registry.get(oldKey) === previous) registry.delete(oldKey);
                }
            } else {
                const kept = previous.aliases.filter((alias)=>alias !== name);
                previous.aliases = kept.length ? kept : undefined;
            }
        }
        registry.set(key, command);
    }
}
function normalizeAliases(aliases, commandName) {
    if (!Array.isArray(aliases) || aliases.length === 0) return [];
    const seen = new Set();
    const normalized = [];
    for (const alias of aliases){
        const value = typeof alias === 'string' ? alias.trim() : '';
        if (!value || value === commandName || seen.has(value)) continue;
        seen.add(value);
        normalized.push(value);
    }
    return normalized;
}


//# sourceURL=registry.ts
import * as os from 'node:os';
import * as path from 'node:path';
export function getOpenCliConfigDir(homeDir = os.homedir()) {
    const override = process.env.OPENCLI_CONFIG_DIR?.trim();
    if (override) return path.resolve(override);
    return path.join(homeDir, '.opencli');
}
export function getOpenCliConfigPath(homeDir) {
    return path.join(getOpenCliConfigDir(homeDir), 'config.json');
}
export function getUserClisDir(homeDir) {
    return path.join(getOpenCliConfigDir(homeDir), 'clis');
}
export function getPluginsDir(homeDir) {
    return path.join(getOpenCliConfigDir(homeDir), 'plugins');
}
export function getPluginLockFilePath(homeDir) {
    return path.join(getOpenCliConfigDir(homeDir), 'plugins.lock.json');
}
export function getMonoreposDir(homeDir) {
    return path.join(getOpenCliConfigDir(homeDir), 'monorepos');
}
export function getOpenCliCacheDir(homeDir) {
    const override = process.env.OPENCLI_CACHE_DIR?.trim();
    if (override) return path.resolve(override);
    return path.join(getOpenCliConfigDir(homeDir), 'cache');
}


//# sourceURL=config-paths.ts
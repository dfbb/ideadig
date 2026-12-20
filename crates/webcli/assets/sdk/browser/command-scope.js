import { AsyncLocalStorage } from 'node:async_hooks';
import { CliError } from '../errors.js';
const runs = new AsyncLocalStorage();
const standalone = {
    lease: null,
    timeout: null,
    expired: false
};
export function browserCommandScope() {
    return runs.getStore() ?? standalone;
}
export function assertBrowserDispatch() {
    if (browserCommandScope().expired) {
        throw new CliError('command_expired', 'The adapter finished before this request could be sent.', 'Check the page for any earlier actions before retrying.');
    }
}
export function withBrowserCommand(action) {
    assertBrowserDispatch();
    const scope = {
        lease: null,
        timeout: null,
        expired: false
    };
    return runs.run(scope, async ()=>{
        try {
            return await action();
        } finally{
            scope.expired = true;
        }
    });
}


//# sourceURL=browser/command-scope.ts
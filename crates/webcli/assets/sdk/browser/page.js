import { sendCommand, sendCommandFull } from './daemon-client.js';
import { buildEvaluateExpression, isUnsupportedBrowserAction } from './utils.js';
import { saveBase64ToFile } from '../utils.js';
import { generateMuteJs } from './mute.js';
import { generateStealthJs } from './stealth.js';
import { waitForDomStableJs } from './dom-helpers.js';
import { CDPBasePage, runResolve, unconfirmedInput } from './base-page.js';
import { CHECK_CLICK_TARGET_JS } from './target-resolver.js';
import { classifyBrowserError, recoverProbe } from './errors.js';
import { CommandExecutionError } from '../errors.js';
import { log } from '../logger.js';
function legacyErrorMessage(err) {
    if (err && typeof err === 'object' && 'code' in err && err.code != null) return '';
    return err instanceof Error ? err.message : String(err);
}
function isUnsupportedNetworkCaptureError(err) {
    const message = legacyErrorMessage(err);
    const normalized = message.toLowerCase();
    return normalized.includes('unknown action') && normalized.includes('network-capture') || normalized.includes('network capture') && normalized.includes('not supported');
}
function isStalePageIdentityError(err) {
    const message = legacyErrorMessage(err);
    return /^Page not found:\s*\S+(?: — stale page identity)?\s*$/.test(message);
}
function isHttpUrl(value) {
    return typeof value === 'string' && /^https?:\/\//i.test(value);
}
function extractNavigatedUrl(result) {
    return result && result.data && typeof result.data === 'object' && typeof result.data.url === 'string'
        ? result.data.url
        : null;
}
function isUncommittedHttpNavigation(targetUrl, result) {
    if (!isHttpUrl(targetUrl)) return false;
    const landedUrl = extractNavigatedUrl(result);
    if (landedUrl !== null && !isHttpUrl(landedUrl)) return true;
    return result?.data?.timedOut === true && !isHttpUrl(landedUrl);
}
export class Page extends CDPBasePage {
    session;
    contextId;
    windowMode;
    surface;
    siteSession;
    preferredContextId;
    _idleTimeout;
    constructor(session, idleTimeout, contextId, windowMode, surface = 'browser', siteSession, preferredContextId){
        super(), this.session = session, this.contextId = contextId, this.windowMode = windowMode, this.surface = surface, this.siteSession = siteSession, this.preferredContextId = preferredContextId;
        this._idleTimeout = idleTimeout;
    }
    _page;
    _networkCaptureUnsupported = false;
    _networkCaptureWarned = false;
    _sessionOpts() {
        return {
            session: this.session,
            surface: this.surface,
            ...this.contextId && {
                contextId: this.contextId
            },
            ...this.preferredContextId && {
                preferredContextId: this.preferredContextId
            },
            ...this._idleTimeout != null && {
                idleTimeout: this._idleTimeout
            },
            ...this.windowMode && {
                windowMode: this.windowMode
            },
            ...this.siteSession && {
                siteSession: this.siteSession
            }
        };
    }
    _cmdOpts() {
        return {
            session: this.session,
            surface: this.surface,
            ...this.contextId && {
                contextId: this.contextId
            },
            ...this.preferredContextId && {
                preferredContextId: this.preferredContextId
            },
            ...this._page !== undefined && {
                page: this._page
            },
            ...this._idleTimeout != null && {
                idleTimeout: this._idleTimeout
            },
            ...this.windowMode && {
                windowMode: this.windowMode
            },
            ...this.siteSession && {
                siteSession: this.siteSession
            }
        };
    }
    async goto(url, options) {
        const muted = options?.muted !== false;
        let result;
        try {
            result = await sendCommandFull('navigate', {
                url,
                muted,
                ...this._cmdOpts()
            });
        } catch (err) {
            if (options?.allowStaleRetry === false || !isStalePageIdentityError(err) || this._page === undefined) throw err;
            this._page = undefined;
            result = await sendCommandFull('navigate', {
                url,
                muted,
                ...this._cmdOpts()
            });
        }
        if (result.page) {
            this._page = result.page;
        }
        if (isUncommittedHttpNavigation(url, result)) {
            const firstUrl = extractNavigatedUrl(result);
            if (!firstUrl || firstUrl.startsWith('chrome-error://')) {
                this._page = undefined;
            }
            result = await sendCommandFull('navigate', {
                url,
                muted,
                ...this._cmdOpts()
            });
            if (result.page) {
                this._page = result.page;
            }
            if (isUncommittedHttpNavigation(url, result)) {
                const finalUrl = extractNavigatedUrl(result) || 'blank';
                throw new CommandExecutionError(
                    `Navigation to ${url} did not commit (tab remained on ${finalUrl})`,
                    'Check network/proxy connectivity to the site and retry.',
                );
            }
        }
        const landedUrl = extractNavigatedUrl(result);
        this._lastUrl = landedUrl && isHttpUrl(landedUrl) ? landedUrl : url;
        const initPrefix = muted ? `${generateMuteJs()};\n${generateStealthJs()}` : generateStealthJs();
        if (options?.waitUntil !== 'none') {
            const maxMs = options?.settleMs ?? 1000;
            const combinedCode = `${initPrefix};\n${waitForDomStableJs(maxMs, Math.min(500, maxMs))}`;
            const combinedOpts = {
                code: combinedCode,
                ...this._cmdOpts()
            };
            try {
                const confirmed = Number.isFinite(maxMs) && result.page && result.data && typeof result.data === 'object' && 'timedOut' in result.data && result.data.timedOut === false;
                await sendCommand('exec', confirmed ? {
                    ...combinedOpts,
                    navigationSettle: true
                } : combinedOpts);
            } catch (err) {
                const advice = classifyBrowserError(err);
                if (advice.kind !== 'target-navigation') throw err;
                try {
                    await new Promise((r)=>setTimeout(r, advice.delayMs));
                    await sendCommand('exec', combinedOpts);
                } catch (retryErr) {
                    if (classifyBrowserError(retryErr).kind !== 'target-navigation') throw retryErr;
                }
            }
        } else {
            try {
                await sendCommand('exec', {
                    code: initPrefix,
                    ...this._cmdOpts()
                });
            } catch (err) {
                recoverProbe(err);
            }
        }
    }
    getActivePage() {
        return this._page;
    }
    setActivePage(page) {
        this._page = page;
        this._lastUrl = null;
    }
    _markUnsupportedNetworkCapture() {
        this._networkCaptureUnsupported = true;
        if (this._networkCaptureWarned) return;
        this._networkCaptureWarned = true;
        log.warn('Browser Bridge extension does not support network capture; continuing without it. ' + 'Explore output may miss API endpoints until you reload or reinstall the extension.');
    }
    async evaluate(input, ...args) {
        const code = buildEvaluateExpression(input, args);
        try {
            return await sendCommand('exec', {
                code,
                ...this._cmdOpts()
            });
        } catch (err) {
            const advice = classifyBrowserError(err);
            if (advice.kind !== 'target-navigation') throw err;
            await new Promise((resolve)=>setTimeout(resolve, advice.delayMs));
            return sendCommand('exec', {
                code,
                ...this._cmdOpts()
            });
        }
    }
    async evaluateOnce(js) {
        return await sendCommand('exec', {
            code: buildEvaluateExpression(js, []),
            ...this._cmdOpts()
        });
    }
    readCookies(opts) {
        return sendCommand('cookies', {
            ...this._sessionOpts(),
            ...opts
        });
    }
    async closeWindow() {
        const closeOwnedTab = process.env.OPENCLI_CLOSE_OWNED_TAB === '1';
        try {
            const result = await sendCommand(closeOwnedTab ? 'close-owned-tab' : 'close-window', {
                ...this._sessionOpts()
            });
            const cleanup = result && typeof result === 'object' && 'tabCleanup' in result ? result.tabCleanup : undefined;
            if (closeOwnedTab && cleanup !== 'closed-owned-tab' && cleanup !== 'no-owned-tab') {
                throw new CommandExecutionError('Browser Bridge did not acknowledge owned-tab cleanup; update the extension.');
            }
        } catch (err) {
            if (closeOwnedTab) {
                log.warn(`Owned-tab cleanup failed (session=${this.session}, surface=${this.surface}): ${err instanceof Error ? err.message : String(err)}. Retry cleanup separately or close the remaining tab manually; do not repeat the site action.`);
                throw err;
            }
        }
        this._page = undefined;
        this._lastUrl = null;
        this._networkCaptureUnsupported = false;
        this._networkCaptureWarned = false;
    }
    async tabs() {
        const result = await sendCommand('tabs', {
            op: 'list',
            ...this._sessionOpts()
        });
        return Array.isArray(result) ? result : [];
    }
    async newTab(url, options) {
        const muted = options?.muted !== false;
        let result;
        try {
            result = await sendCommandFull('tabs', {
                op: options?.fresh ? 'new-fresh' : 'new',
                ...url !== undefined && {
                    url
                },
                muted,
                ...this._sessionOpts()
            });
        } catch (err) {
            if (options?.fresh && /^Unknown tabs op:\s*new-fresh$/i.test(legacyErrorMessage(err))) {
                throw new CommandExecutionError('Browser Bridge extension does not support --fresh tabs.', 'Update or reload the Browser Bridge extension, then retry.');
            }
            throw err;
        }
        this._lastUrl = null;
        if (muted && isHttpUrl(url)) {
            try {
                await sendCommand('exec', {
                    code: generateMuteJs(),
                    ...this._sessionOpts(),
                    ...result.page !== undefined && {
                        page: result.page
                    }
                });
            } catch (err) {
                recoverProbe(err);
            }
        }
        return result.page;
    }
    async closeTab(target) {
        const params = {
            op: 'close',
            ...this._sessionOpts()
        };
        if (typeof target === 'number') params.index = target;
        else if (typeof target === 'string') params.page = target;
        else if (this._page !== undefined) params.page = this._page;
        const result = await sendCommand('tabs', params);
        const closedPage = typeof result?.closed === 'string' ? result.closed : undefined;
        if (closedPage && closedPage === this._page || !closedPage && (target === undefined || target === this._page)) {
            this._page = undefined;
            this._lastUrl = null;
        }
    }
    async selectTab(target) {
        const result = await sendCommandFull('tabs', {
            op: 'select',
            ...typeof target === 'number' ? {
                index: target
            } : {
                page: target
            },
            ...this._sessionOpts()
        });
        if (result.page) this._page = result.page;
        this._lastUrl = null;
    }
    async screenshot(options = {}) {
        const base64 = await sendCommand('screenshot', {
            ...this._cmdOpts(),
            format: options.format,
            quality: options.quality,
            fullPage: options.fullPage,
            width: options.width,
            height: options.height
        });
        if (options.path) {
            await saveBase64ToFile(base64, options.path);
        }
        return base64;
    }
    async startNetworkCapture(pattern = '') {
        if (this._networkCaptureUnsupported) return false;
        try {
            await sendCommand('network-capture-start', {
                pattern,
                ...this._cmdOpts()
            });
            return true;
        } catch (err) {
            if (!isUnsupportedNetworkCaptureError(err)) throw err;
            this._markUnsupportedNetworkCapture();
            return false;
        }
    }
    async readNetworkCapture(options = {}) {
        if (this._networkCaptureUnsupported) return [];
        try {
            const result = await sendCommand('network-capture-read', {
                ...options,
                ...this._cmdOpts()
            });
            return Array.isArray(result) ? result : [];
        } catch (err) {
            if (!isUnsupportedNetworkCaptureError(err)) throw err;
            this._markUnsupportedNetworkCapture();
            return [];
        }
    }
    async waitForDownload(pattern = '', timeoutMs = 30_000) {
        const result = await sendCommand('wait-download', {
            pattern,
            timeoutMs,
            ...this._cmdOpts()
        });
        return result;
    }
    async setFileInput(files, selector) {
        const result = await sendCommand('set-file-input', {
            files,
            selector,
            ...this._cmdOpts()
        });
        if (!files.length || result?.count !== files.length) throw unconfirmedInput('file selection');
    }
    async insertText(text) {
        const result = await sendCommand('insert-text', {
            text,
            ...this._cmdOpts()
        });
        if (result?.inserted !== true) throw unconfirmedInput('text insertion');
    }
    async frames() {
        const result = await sendCommand('frames', {
            ...this._cmdOpts()
        });
        return Array.isArray(result) ? result : [];
    }
    async evaluateInFrame(js, frameIndex) {
        const code = buildEvaluateExpression(js);
        return sendCommand('exec', {
            code,
            frameIndex,
            ...this._cmdOpts()
        });
    }
    async cdp(method, params = {}) {
        return sendCommand('cdp', {
            cdpMethod: method,
            cdpParams: params,
            ...this._cmdOpts()
        });
    }
    async locatorClick(locator) {
        try {
            const data = await sendCommand('interact', {
                op: 'click',
                locator: {
                    ...locator.css ? {
                        css: locator.css
                    } : {},
                    ...locator.role ? {
                        role: locator.role
                    } : {},
                    ...locator.name ? {
                        name: locator.name
                    } : {},
                    ...locator.label ? {
                        label: locator.label
                    } : {},
                    ...locator.text ? {
                        text: locator.text
                    } : {},
                    ...locator.testid ? {
                        testid: locator.testid
                    } : {}
                },
                ...locator.timeoutMs ? {
                    timeoutMs: locator.timeoutMs
                } : {},
                ...this._cmdOpts()
            });
            if (data?.clicked !== true || data.matches_n !== 1 || data.match_level !== 'exact' && data.match_level !== 'stable' && data.match_level !== 'reidentified' || data.click_method !== 'cdp' && data.click_method !== 'js' && data.click_method !== 'ax') {
                throw unconfirmedInput('locator click');
            }
            return {
                matches_n: data.matches_n,
                match_level: data.match_level,
                click_method: data.click_method
            };
        } catch (err) {
            if (!isUnsupportedBrowserAction(err, 'interact')) throw err;
            const hasSemantic = Boolean(locator.role || locator.name || locator.label || locator.text || locator.testid);
            if (locator.css && !hasSemantic) {
                const timeout = Math.max(200, Math.min(locator.timeoutMs ?? 8_000, 120_000));
                const { waitForSelectorJs } = await import('./dom-helpers.js');
                const found = await this.evaluate(waitForSelectorJs(locator.css, timeout));
                if (!found) {
                    throw new Error(`Locator "${locator.css}" did not appear within ${timeout}ms`);
                }
                return this.click(locator.css);
            }
            const { buildSemanticLocatorWaitJs, isFindError } = await import('./find.js');
            const waited = await this.evaluate(buildSemanticLocatorWaitJs({
                role: locator.role,
                name: locator.name,
                label: locator.label,
                text: locator.text,
                testid: locator.testid,
                timeoutMs: locator.timeoutMs
            }));
            if (isFindError(waited) || waited && typeof waited === 'object' && 'error' in waited) {
                const error = waited.error;
                throw new Error(error?.message ?? 'Locator failed');
            }
            const ref = String(waited.entries?.[0]?.ref ?? '');
            if (!ref) throw new Error('Locator resolved without a ref');
            return this.click(ref);
        }
    }
    async clickWithQuads(ref) {
        await this.assertNativeInputVisible();
        await runResolve(this, ref);
        await this.evaluateOnce(`(() => {
      const el = window.__resolved;
      ${CHECK_CLICK_TARGET_JS}
      el.scrollIntoView({ behavior: 'instant', block: 'center' });
    })()`);
        const point = await this.elementCenter().catch(recoverProbe);
        if (point && await this.tryNativeClick(point.x, point.y)) return;
        await this.clickResolvedElement(true);
    }
    async elementCenter() {
        const nodeId = await this.resolvedNodeId();
        if (!nodeId) return null;
        const quads = await this.cdp('DOM.getContentQuads', {
            nodeId
        }).catch(recoverProbe);
        const center = this.quadCenter(quads?.quads?.[0]);
        if (center) return center;
        const box = await this.cdp('DOM.getBoxModel', {
            nodeId
        });
        return this.quadCenter(box.model?.content);
    }
}


//# sourceURL=browser/page.ts
import { evaluateOnce, isUnsupportedBrowserAction, tryNativeInput } from './utils.js';
import { requestTarget } from '../observation/redaction.js';
import { DEFAULT_BROWSER_FETCH_TIMEOUT_MS } from '../constants.js';
import { generateSnapshotJs, getFormStateJs } from './dom-snapshot.js';
import { buildAxSnapshotFromTrees, findAxRefReplacement } from './ax-snapshot.js';
import { pressKeyJs, waitForTextJs, waitForCaptureJs, waitForSelectorJs, scrollJs, autoScrollJs, networkRequestsJs, waitForDomStableJs } from './dom-helpers.js';
import { resolveTargetJs, boundingRectResolvedJs, clickResolvedJs, typeResolvedJs, prepareNativeTypeResolvedJs, verifyFilledResolvedJs, scrollResolvedJs } from './target-resolver.js';
import { TargetError } from './target-errors.js';
import { ArgumentError, BrowserConnectError, CliError, CommandExecutionError, EmptyResultError, SessionBusyError } from '../errors.js';
import { cookiesForUrl, isCookie, matchesCookieDomain } from './cookies.js';
import { pageLifetimeCode, recoverProbe } from './errors.js';
import { formatSnapshot } from '../snapshotFormatter.js';
import { RENDERED_TEXT_JS } from './rendered-text.js';
import { installVisualRefOverlayJs, removeVisualRefOverlayJs } from './visual-refs.js';
import { cdpKeyPressEvents, keyModifierFlags } from './key-definitions.js';
export const NATIVE_INPUT_VISIBILITY_JS = 'document.visibilityState';
export function unconfirmedInput(action) {
    return new CliError('command_result_unknown', `The browser did not confirm the ${action}.`, 'Inspect the page before retrying. If this persists, update Browser Bridge and restart the daemon.');
}
export class NativeInputVisibilityError extends CommandExecutionError {
    constructor(){
        super('Native input requires a visible browser page; input was not dispatched.', 'Select the target tab and restore/uncover its browser window, then retry.');
    }
}
export async function runResolve(page, ref, opts = {}) {
    const resolution = await page.evaluate(resolveTargetJs(ref, opts));
    if (!resolution.ok) {
        throw new TargetError({
            code: resolution.code,
            message: resolution.message,
            hint: resolution.hint,
            candidates: resolution.candidates,
            matches_n: resolution.matches_n
        });
    }
    return {
        matches_n: resolution.matches_n,
        match_level: resolution.match_level
    };
}
function previewText(text) {
    const preview = (text ?? '').replace(/\s+/g, ' ').trim().slice(0, 300);
    return preview ? `Response preview: ${preview}` : undefined;
}
function parseKeyChord(rawKey) {
    const parts = rawKey.split('+').map((part)=>part.trim()).filter(Boolean);
    if (parts.length <= 1) return {
        key: rawKey,
        modifiers: []
    };
    const modifiers = [];
    for (const token of parts.slice(0, -1)){
        const normalized = token.toLowerCase();
        if (normalized === 'ctrl' || normalized === 'control') modifiers.push('Ctrl');
        else if (normalized === 'cmd' || normalized === 'command' || normalized === 'meta') modifiers.push('Meta');
        else if (normalized === 'option' || normalized === 'alt') modifiers.push('Alt');
        else if (normalized === 'shift') modifiers.push('Shift');
        else return {
            key: rawKey,
            modifiers: []
        };
    }
    const key = parts.at(-1);
    return key ? {
        key,
        modifiers
    } : {
        key: rawKey,
        modifiers: []
    };
}
export class BasePage {
    _lastUrl = null;
    _prevSnapshotHashes = null;
    _cdpTargetMarkerSeq = 0;
    _axRefs = new Map();
    async evaluateWithArgs(js, args, once = false) {
        const declarations = Object.entries(args).map(([key, value])=>{
            if (!/^[a-zA-Z_$][a-zA-Z0-9_$]*$/.test(key)) {
                throw new Error(`evaluateWithArgs: invalid key "${key}"`);
            }
            return `const ${key} = ${JSON.stringify(value)};`;
        }).join('\n');
        const source = `{\n${declarations}\n${js}\n}`;
        return once ? evaluateOnce(this, source) : this.evaluate(source);
    }
    async fetchJson(url, opts = {}) {
        const request = {
            url,
            method: opts.method ?? 'GET',
            headers: opts.headers ?? {},
            body: opts.body,
            hasBody: opts.body !== undefined,
            timeoutMs: opts.timeoutMs ?? DEFAULT_BROWSER_FETCH_TIMEOUT_MS
        };
        const result = await this.evaluateWithArgs(`
      (async () => {
        const ctrl = new AbortController();
        const timer = setTimeout(() => ctrl.abort(), request.timeoutMs);
        try {
          const headers = { Accept: 'application/json', ...request.headers };
          const init = {
            method: request.method,
            credentials: 'include',
            headers,
            signal: ctrl.signal,
          };
          if (request.hasBody) {
            if (!Object.keys(headers).some((key) => key.toLowerCase() === 'content-type')) {
              headers['Content-Type'] = 'application/json';
            }
            init.body = JSON.stringify(request.body);
          }
          const resp = await fetch(request.url, init);
          const text = await resp.text();
          return {
            ok: resp.ok,
            status: resp.status,
            statusText: resp.statusText,
            url: resp.url,
            contentType: resp.headers.get('content-type') || '',
            text,
          };
        } catch (error) {
          return {
            ok: false,
            status: 0,
            statusText: '',
            url: request.url,
            contentType: '',
            text: '',
            error: error instanceof Error ? error.message : String(error),
          };
        } finally {
          clearTimeout(timer);
        }
      })()
    `, {
            request
        }, ![
            'GET',
            'HEAD'
        ].includes(request.method.toUpperCase()));
        const targetUrl = requestTarget(result.url || url);
        if (result.error) {
            throw new CliError('FETCH_ERROR', `Browser fetch failed for ${targetUrl}: ${result.error}`, 'Check that the page is reachable and the current browser profile has access.');
        }
        if (!result.ok) {
            throw new CliError('FETCH_ERROR', `HTTP ${result.status ?? 0}${result.statusText ? ` ${result.statusText}` : ''} from ${targetUrl}`, previewText(result.text));
        }
        const text = result.text ?? '';
        if (!text.trim()) return null;
        try {
            return JSON.parse(text);
        } catch  {
            const contentType = result.contentType ? ` (${result.contentType})` : '';
            throw new CliError('FETCH_ERROR', `Expected JSON from ${targetUrl}${contentType}`, previewText(text));
        }
    }
    async annotatedScreenshot(options = {}) {
        await this.snapshot({
            source: 'dom',
            viewportExpand: 0
        });
        try {
            await this.evaluate(installVisualRefOverlayJs());
            return await this.screenshot({
                ...options,
                annotate: false
            });
        } finally{
            await this.evaluate(removeVisualRefOverlayJs()).catch(()=>{});
        }
    }
    async click(ref, opts = {}) {
        const axClick = await this.tryClickAxRef(ref);
        if (axClick) return axClick;
        const resolved = await runResolve(this, ref, opts);
        const nativeScrolled = await this.tryCdpOnResolvedElement('DOM.scrollIntoViewIfNeeded');
        const rect = await this.evaluate(boundingRectResolvedJs({
            skipScroll: nativeScrolled,
            forClick: true
        }));
        const meta = {
            hit: rect?.hit,
            retargeted: rect?.retargeted
        };
        if (rect?.visible === true && (rect.hit === 'target' || rect.hit === 'ancestor')) {
            const success = await this.tryNativeClick(rect.x, rect.y);
            if (success) return {
                ...resolved,
                click_method: 'cdp',
                ...meta
            };
        }
        await this.clickResolvedElement(nativeScrolled);
        return {
            ...resolved,
            click_method: 'js',
            ...meta
        };
    }
    async clickResolvedElement(skipScroll) {
        const receipt = await evaluateOnce(this, clickResolvedJs({
            skipScroll
        }));
        if (receipt?.status !== 'clicked') throw unconfirmedInput('DOM click');
    }
    async assertNativeInputVisible() {
        let visibility;
        try {
            visibility = await this.evaluate(NATIVE_INPUT_VISIBILITY_JS);
        } catch (err) {
            recoverProbe(err);
            throw new NativeInputVisibilityError();
        }
        if (visibility !== 'visible') throw new NativeInputVisibilityError();
    }
    async tryNativeClick(x, y) {
        const nativeClick = this.nativeClick;
        if (typeof nativeClick !== 'function') return false;
        return tryNativeInput(()=>nativeClick.call(this, x, y));
    }
    async tryNativeMouseMove(x, y) {
        const cdp = this.cdp;
        if (typeof cdp !== 'function') return false;
        await this.assertNativeInputVisible();
        return tryNativeInput(()=>cdp.call(this, 'Input.dispatchMouseEvent', {
                type: 'mouseMoved',
                x,
                y
            }));
    }
    async tryNativeDoubleClick(x, y) {
        const cdp = this.cdp;
        if (!cdp || !await this.tryNativeMouseMove(x, y)) return false;
        for (const clickCount of [
            1,
            2
        ]){
            await cdp.call(this, 'Input.dispatchMouseEvent', {
                type: 'mousePressed',
                x,
                y,
                button: 'left',
                clickCount
            });
            await cdp.call(this, 'Input.dispatchMouseEvent', {
                type: 'mouseReleased',
                x,
                y,
                button: 'left',
                clickCount
            });
        }
        return true;
    }
    async tryNativeDrag(from, to) {
        const cdp = this.cdp;
        if (typeof cdp !== 'function') return false;
        await this.assertNativeInputVisible();
        const midX = Math.round((from.x + to.x) / 2);
        const midY = Math.round((from.y + to.y) / 2);
        await cdp.call(this, 'Input.dispatchMouseEvent', {
            type: 'mouseMoved',
            x: from.x,
            y: from.y
        });
        await cdp.call(this, 'Input.dispatchMouseEvent', {
            type: 'mousePressed',
            x: from.x,
            y: from.y,
            button: 'left',
            clickCount: 1
        });
        await cdp.call(this, 'Input.dispatchMouseEvent', {
            type: 'mouseMoved',
            x: midX,
            y: midY,
            button: 'left',
            buttons: 1
        });
        await cdp.call(this, 'Input.dispatchMouseEvent', {
            type: 'mouseMoved',
            x: to.x,
            y: to.y,
            button: 'left',
            buttons: 1
        });
        await cdp.call(this, 'Input.dispatchMouseEvent', {
            type: 'mouseReleased',
            x: to.x,
            y: to.y,
            button: 'left',
            clickCount: 1
        });
        return true;
    }
    async tryClickAxRef(ref) {
        if (!/^\d+$/.test(ref)) return null;
        const entry = this._axRefs.get(ref);
        if (!entry) return null;
        const resolved = await this.resolveAxRefPoint(entry);
        if (!resolved || !await this.tryNativeClick(resolved.x, resolved.y)) return null;
        return {
            matches_n: 1,
            match_level: resolved.matchLevel,
            click_method: 'ax'
        };
    }
    async resolveAxRefPoint(entry) {
        const cdp = this.cdp;
        if (typeof cdp !== 'function') return null;
        if (entry.backendNodeId != null) {
            const point = await this.axBoxCenter(entry.backendNodeId, entry.frame).catch(recoverProbe);
            if (point) return {
                ...point,
                matchLevel: 'exact'
            };
        }
        await cdp.call(this, 'Accessibility.enable', axEnableParams(entry.frame));
        const axTree = await cdp.call(this, 'Accessibility.getFullAXTree', axTreeParams(entry.frame)).catch(recoverProbe);
        const recovered = findAxRefReplacement(axTree, entry);
        if (!recovered?.backendNodeId) return null;
        this._axRefs.set(entry.ref, recovered);
        const point = await this.axBoxCenter(recovered.backendNodeId, recovered.frame).catch(recoverProbe);
        return point ? {
            ...point,
            matchLevel: 'reidentified'
        } : null;
    }
    async axBoxCenter(backendNodeId, frame) {
        const cdp = this.cdp;
        if (typeof cdp !== 'function') return null;
        const result = await cdp.call(this, 'DOM.getBoxModel', {
            backendNodeId,
            ...frame?.sessionId ? {
                frameId: frame.frameId,
                sessionId: frame.sessionId,
                ...frame.targetUrl ? {
                    targetUrl: frame.targetUrl
                } : {}
            } : {}
        });
        const quad = Array.isArray(result?.model?.content) && result.model.content.length >= 8 ? result.model.content : Array.isArray(result?.model?.border) && result.model.border.length >= 8 ? result.model.border : null;
        return this.quadCenter(quad);
    }
    quadCenter(quad) {
        if (!Array.isArray(quad) || quad.length < 8) return null;
        const nums = quad.slice(0, 8).map((value)=>typeof value === 'number' ? value : Number(value));
        if (nums.some((value)=>!Number.isFinite(value))) return null;
        return {
            x: Math.round((nums[0] + nums[2] + nums[4] + nums[6]) / 4),
            y: Math.round((nums[1] + nums[3] + nums[5] + nums[7]) / 4)
        };
    }
    async tryNativeType(text) {
        const { nativeType, insertText } = this;
        if (nativeType && await tryNativeInput(()=>nativeType.call(this, text))) return true;
        return !!insertText && tryNativeInput(()=>insertText.call(this, text), 'insert-text');
    }
    async tryNativeKeyPress(key, modifiers) {
        const nativeKeyPress = this.nativeKeyPress;
        if (typeof nativeKeyPress !== 'function') return false;
        return tryNativeInput(()=>nativeKeyPress.call(this, key, modifiers));
    }
    async isResolvedFocused() {
        try {
            return await this.evaluate(`
        (() => {
          const el = window.__resolved;
          return !!el && (document.activeElement === el || (typeof el.matches === 'function' && el.matches(':focus')));
        })()
      `);
        } catch (err) {
            recoverProbe(err);
            return false;
        }
    }
    async tryCdpOnResolvedElement(method) {
        const cdp = this.cdp;
        const nodeId = await this.resolvedNodeId();
        if (!cdp || !nodeId) return false;
        try {
            await cdp.call(this, method, {
                nodeId
            });
            return true;
        } catch (err) {
            recoverProbe(err);
            return false;
        }
    }
    async resolvedNodeId() {
        const cdp = this.cdp;
        if (typeof cdp !== 'function') return null;
        const markerAttr = 'data-opencli-cdp-target';
        const markerValue = `${Date.now().toString(36)}-${++this._cdpTargetMarkerSeq}`;
        const selector = `[${markerAttr}="${markerValue}"]`;
        let marked = false;
        try {
            const marker = await this.evaluateWithArgs(`
        (() => {
          const el = window.__resolved;
          if (!el || el.nodeType !== 1 || typeof el.setAttribute !== 'function') {
            return { ok: false };
          }
          el.setAttribute(markerAttr, markerValue);
          return { ok: true };
        })()
      `, {
                markerAttr,
                markerValue
            }, true);
            marked = marker?.ok === true;
            if (!marked) return null;
            await cdp.call(this, 'DOM.enable', {}).catch(recoverProbe);
            const doc = await cdp.call(this, 'DOM.getDocument', {});
            const rootNodeId = doc?.root?.nodeId;
            if (typeof rootNodeId !== 'number') return null;
            const query = await cdp.call(this, 'DOM.querySelectorAll', {
                nodeId: rootNodeId,
                selector
            });
            const ids = query?.nodeIds;
            return ids?.length === 1 && Number.isInteger(ids[0]) && ids[0] > 0 ? ids[0] : null;
        } catch (err) {
            return recoverProbe(err);
        } finally{
            if (marked) {
                await this.evaluateWithArgs(`
          (() => {
            for (const el of document.querySelectorAll(selector)) {
              el.removeAttribute(markerAttr);
            }
          })()
        `, {
                    selector,
                    markerAttr
                }, true).catch(()=>undefined);
            }
        }
    }
    async prepareNativeType() {
        const skipScroll = await this.tryCdpOnResolvedElement('DOM.scrollIntoViewIfNeeded');
        const skipFocus = await this.tryCdpOnResolvedElement('DOM.focus');
        const result = await evaluateOnce(this, prepareNativeTypeResolvedJs({
            skipScroll,
            skipFocus
        }));
        return result?.ok === true;
    }
    async typeText(ref, text, opts = {}) {
        const resolved = await runResolve(this, ref, opts);
        const page = this;
        if ((page.nativeType || page.insertText) && await this.prepareNativeType() && await this.tryNativeType(text)) return resolved;
        await evaluateOnce(this, typeResolvedJs(text));
        return resolved;
    }
    async hover(ref, opts = {}) {
        const resolved = await runResolve(this, ref, opts);
        const nativeScrolled = await this.tryCdpOnResolvedElement('DOM.scrollIntoViewIfNeeded');
        const rect = await this.evaluate(boundingRectResolvedJs({
            skipScroll: nativeScrolled
        }));
        if (rect?.visible === true && await this.tryNativeMouseMove(rect.x, rect.y)) return resolved;
        await evaluateOnce(this, `
      (() => {
        const el = window.__resolved;
        if (!el) throw new Error('No resolved element');
        if (${nativeScrolled ? 'false' : 'true'}) el.scrollIntoView({ behavior: 'instant', block: 'center' });
        const rect = el.getBoundingClientRect();
        const init = {
          bubbles: true,
          cancelable: true,
          view: window,
          clientX: Math.round(rect.left + rect.width / 2),
          clientY: Math.round(rect.top + rect.height / 2),
        };
        try { el.dispatchEvent(new PointerEvent('pointerover', init)); } catch (_) {}
        try { el.dispatchEvent(new PointerEvent('pointermove', init)); } catch (_) {}
        el.dispatchEvent(new MouseEvent('mouseover', init));
        el.dispatchEvent(new MouseEvent('mousemove', init));
      })()
    `);
        return resolved;
    }
    async focus(ref, opts = {}) {
        const resolved = await runResolve(this, ref, opts);
        let focused = await this.tryCdpOnResolvedElement('DOM.focus') && await this.isResolvedFocused();
        if (!focused) {
            focused = await evaluateOnce(this, `
        (() => {
          const el = window.__resolved;
          if (!el || typeof el.focus !== 'function') return false;
          try { el.focus({ preventScroll: true }); } catch (_) { try { el.focus(); } catch (_) {} }
          return document.activeElement === el || (typeof el.matches === 'function' && el.matches(':focus'));
        })()
      `);
        }
        return {
            ...resolved,
            focused: !!focused
        };
    }
    async dblClick(ref, opts = {}) {
        const resolved = await runResolve(this, ref, opts);
        const nativeScrolled = await this.tryCdpOnResolvedElement('DOM.scrollIntoViewIfNeeded');
        const rect = await this.evaluate(boundingRectResolvedJs({
            skipScroll: nativeScrolled
        }));
        if (rect?.visible === true && await this.tryNativeDoubleClick(rect.x, rect.y)) return resolved;
        await evaluateOnce(this, `
      (() => {
        const el = window.__resolved;
        if (!el) throw new Error('No resolved element');
        if (${nativeScrolled ? 'false' : 'true'}) el.scrollIntoView({ behavior: 'instant', block: 'center' });
        const rect = el.getBoundingClientRect();
        const init = {
          bubbles: true,
          cancelable: true,
          view: window,
          clientX: Math.round(rect.left + rect.width / 2),
          clientY: Math.round(rect.top + rect.height / 2),
          button: 0,
          detail: 2,
        };
        el.dispatchEvent(new MouseEvent('dblclick', init));
      })()
    `);
        return resolved;
    }
    async readCheckableState() {
        return await this.evaluate(`
      (() => {
        const el = window.__resolved;
        if (!el || el.nodeType !== 1) return { ok: false, reason: 'not_checkable' };
        const tag = el.tagName.toLowerCase();
        const role = (el.getAttribute('role') || '').toLowerCase();
        const type = (el.getAttribute('type') || '').toLowerCase();
        if (tag === 'input' && (type === 'checkbox' || type === 'radio')) {
          return {
            ok: true,
            checked: !!el.checked,
            disabled: !!el.disabled,
            kind: type,
          };
        }
        if (role === 'checkbox' || role === 'switch' || role === 'menuitemcheckbox' || role === 'radio' || role === 'menuitemradio') {
          const aria = (el.getAttribute('aria-checked') || '').toLowerCase();
          return {
            ok: true,
            checked: aria === 'true' || aria === 'mixed',
            disabled: el.getAttribute('aria-disabled') === 'true' || el.hasAttribute('disabled'),
            kind: role,
          };
        }
        return { ok: false, reason: 'not_checkable', tag, role };
      })()
    `);
    }
    async setChecked(ref, checked, opts = {}) {
        const resolved = await runResolve(this, ref, opts);
        const before = await this.readCheckableState();
        if (before?.ok !== true) {
            throw new TargetError({
                code: 'not_checkable',
                message: `Target "${ref}" is not a checkbox, radio, switch, or aria-checked control.`,
                hint: 'Use `opencli browser state` or `browser find` to pick an input[type=checkbox], input[type=radio], or role=checkbox/switch target.'
            });
        }
        if (before.disabled) {
            throw new TargetError({
                code: 'not_checkable',
                message: `Target "${ref}" is disabled and cannot be ${checked ? 'checked' : 'unchecked'}.`,
                hint: 'Pick an enabled control, or inspect the form state before retrying.'
            });
        }
        if ((before.kind === 'radio' || before.kind === 'menuitemradio') && !checked) {
            throw new TargetError({
                code: 'not_checkable',
                message: `Target "${ref}" is a radio button and cannot be unchecked directly.`,
                hint: 'Select another radio option in the same group instead.'
            });
        }
        if (before.checked === checked) {
            return {
                ...resolved,
                checked,
                changed: false,
                ...before.kind ? {
                    kind: before.kind
                } : {}
            };
        }
        const clicked = await this.click(ref, opts);
        const after = await this.readCheckableState();
        if (after?.ok !== true || after.checked !== checked) {
            throw new TargetError({
                code: 'not_checkable',
                message: `Target "${ref}" did not become ${checked ? 'checked' : 'unchecked'} after click.`,
                hint: 'The control may be custom, disabled by app logic, or require a different target such as its visible label.'
            });
        }
        return {
            matches_n: clicked.matches_n,
            match_level: clicked.match_level,
            checked,
            changed: true,
            ...after.kind ? {
                kind: after.kind
            } : {}
        };
    }
    async setFileInputBySelector(files, selector) {
        const setFileInput = this.setFileInput;
        if (typeof setFileInput === 'function') {
            await setFileInput.call(this, files, selector);
            return;
        }
        const cdp = this.cdp;
        if (typeof cdp !== 'function') {
            throw new Error('File upload requires setFileInput or CDP support from the active browser backend.');
        }
        await cdp.call(this, 'DOM.enable', {}).catch(recoverProbe);
        const doc = await cdp.call(this, 'DOM.getDocument', {});
        const rootNodeId = doc?.root?.nodeId;
        if (typeof rootNodeId !== 'number') throw new Error('DOM.getDocument returned no root node.');
        const query = await cdp.call(this, 'DOM.querySelector', {
            nodeId: rootNodeId,
            selector
        });
        const nodeId = query?.nodeId;
        if (typeof nodeId !== 'number' || nodeId <= 0) throw new Error(`No element found matching selector: ${selector}`);
        await cdp.call(this, 'DOM.setFileInputFiles', {
            files,
            nodeId
        });
    }
    async uploadFiles(ref, files, opts = {}) {
        if (!Array.isArray(files) || files.length === 0) {
            throw new TargetError({
                code: 'not_file_input',
                message: 'No files were provided for upload.',
                hint: 'Pass one or more local file paths after the target.'
            });
        }
        const resolved = await runResolve(this, ref, opts);
        const markerAttr = 'data-opencli-upload-target';
        const markerValue = `${Date.now().toString(36)}-${Math.random().toString(36).slice(2)}`;
        const selector = `[${markerAttr}="${markerValue}"]`;
        let marked = false;
        let info = null;
        try {
            info = await this.evaluateWithArgs(`
        (() => {
          const el = window.__resolved;
          if (!el || el.nodeType !== 1) return { ok: false, reason: 'not_file_input' };
          const tag = el.tagName.toLowerCase();
          const type = (el.getAttribute('type') || '').toLowerCase();
          if (tag !== 'input' || type !== 'file') return { ok: false, reason: 'not_file_input', tag, type };
          el.setAttribute(markerAttr, markerValue);
          return {
            ok: true,
            multiple: !!el.multiple,
            accept: el.getAttribute('accept') || '',
          };
        })()
      `, {
                markerAttr,
                markerValue
            }, true);
            marked = info?.ok === true;
            if (!marked) {
                throw new TargetError({
                    code: 'not_file_input',
                    message: `Target "${ref}" is not an input[type=file].`,
                    hint: 'Use `opencli browser find --css "input[type=file]"` or inspect `compound` output from browser state/find.'
                });
            }
            if (files.length > 1 && !info?.multiple) {
                throw new TargetError({
                    code: 'not_file_input',
                    message: `Target "${ref}" does not allow multiple files, but ${files.length} files were provided.`,
                    hint: 'Pass one file, or choose a file input with the multiple attribute.'
                });
            }
            await this.setFileInputBySelector(files, selector);
            const verification = await this.evaluate(`
        (() => {
          const el = window.__resolved;
          const names = [];
          try {
            if (el && el.files) {
              for (let i = 0; i < el.files.length; i++) names.push(el.files[i].name || '');
            }
          } catch (_) {}
          return names;
        })()
      `);
            const fileNames = Array.isArray(verification) ? verification.map((value)=>String(value)) : [];
            return {
                ...resolved,
                uploaded: true,
                files: fileNames.length || files.length,
                file_names: fileNames,
                target: ref,
                multiple: !!info?.multiple,
                ...info?.accept ? {
                    accept: info.accept
                } : {}
            };
        } finally{
            if (marked) {
                await this.evaluateWithArgs(`
          (() => {
            for (const el of document.querySelectorAll(selector)) {
              el.removeAttribute(markerAttr);
            }
          })()
        `, {
                    selector,
                    markerAttr
                }, true).catch(()=>undefined);
            }
        }
    }
    async drag(source, target, opts = {}) {
        const sourceResolved = await runResolve(this, source, opts.from ?? {});
        const sourceScrolled = await this.tryCdpOnResolvedElement('DOM.scrollIntoViewIfNeeded');
        const sourceRect = await this.evaluate(`
      (() => {
        const el = window.__resolved;
        if (!el) throw new Error('No resolved drag source');
        window.__opencli_drag_source = el;
        if (${sourceScrolled ? 'false' : 'true'}) el.scrollIntoView({ behavior: 'instant', block: 'center' });
        const rect = el.getBoundingClientRect();
        const w = Math.round(rect.width);
        const h = Math.round(rect.height);
        const x = Math.round(rect.left + rect.width / 2);
        const y = Math.round(rect.top + rect.height / 2);
        const visible = w > 0 && h > 0 && x >= 0 && y >= 0 && x <= window.innerWidth && y <= window.innerHeight;
        return { x, y, w, h, visible };
      })()
    `);
        if (sourceRect?.visible !== true) {
            throw new Error(`Drag source "${source}" has no visible bounding box.`);
        }
        try {
            const targetResolved = await runResolve(this, target, opts.to ?? {});
            const targetScrolled = await this.tryCdpOnResolvedElement('DOM.scrollIntoViewIfNeeded');
            const endpoints = await this.evaluate(`
        (() => {
          const sourceEl = window.__opencli_drag_source;
          const targetEl = window.__resolved;
          if (!sourceEl) throw new Error('No resolved drag source');
          if (!targetEl) throw new Error('No resolved drag target');
          if (${targetScrolled ? 'false' : 'true'}) targetEl.scrollIntoView({ behavior: 'instant', block: 'center' });
          const measure = (el) => {
            const rect = el.getBoundingClientRect();
            const w = Math.round(rect.width);
            const h = Math.round(rect.height);
            const x = Math.round(rect.left + rect.width / 2);
            const y = Math.round(rect.top + rect.height / 2);
            const visible = w > 0 && h > 0 && x >= 0 && y >= 0 && x <= window.innerWidth && y <= window.innerHeight;
            return { x, y, w, h, visible };
          };
          return { source: measure(sourceEl), target: measure(targetEl) };
        })()
      `);
            if (endpoints?.source?.visible !== true) {
                throw new Error(`Drag source "${source}" is not visible at drag time.`);
            }
            if (endpoints?.target?.visible !== true) {
                throw new Error(`Drag target "${target}" has no visible bounding box.`);
            }
            const dragged = await this.tryNativeDrag({
                x: endpoints.source.x,
                y: endpoints.source.y
            }, {
                x: endpoints.target.x,
                y: endpoints.target.y
            });
            if (!dragged) throw new Error('Native drag requires CDP Input.dispatchMouseEvent support.');
            return {
                dragged: true,
                source,
                target,
                source_matches_n: sourceResolved.matches_n,
                target_matches_n: targetResolved.matches_n,
                source_match_level: sourceResolved.match_level,
                target_match_level: targetResolved.match_level
            };
        } finally{
            await this.evaluate('delete window.__opencli_drag_source').catch(()=>{});
        }
    }
    async fillText(ref, text, opts = {}) {
        const resolved = await runResolve(this, ref, opts);
        if (!await this.prepareNativeType()) {
            throw new TargetError({
                code: 'not_editable',
                message: `Target "${ref}" is not a fillable input, textarea, or contenteditable element.`,
                hint: 'Use `opencli browser state` to pick an editable target, or use `browser type` for keyboard-like interactions.'
            });
        }
        const usedNativeInput = await this.tryNativeType(text);
        if (!usedNativeInput) {
            await evaluateOnce(this, typeResolvedJs(text));
        }
        let verification = await this.evaluate(verifyFilledResolvedJs(text));
        if (usedNativeInput && text !== '' && verification?.ok === false && 'actual' in verification && verification.actual === '') {
            await evaluateOnce(this, typeResolvedJs(text));
            verification = await this.evaluate(verifyFilledResolvedJs(text));
        }
        const actual = verification && 'actual' in verification ? verification.actual : '';
        const mode = verification && 'mode' in verification ? verification.mode : undefined;
        return {
            ...resolved,
            filled: true,
            verified: verification?.ok === true,
            expected: text,
            actual,
            length: actual.length,
            ...mode ? {
                mode
            } : {}
        };
    }
    async pressKey(key) {
        const parsed = parseKeyChord(key);
        if (!await this.tryNativeKeyPress(parsed.key, parsed.modifiers)) {
            const receipt = await evaluateOnce(this, pressKeyJs(parsed.key, parsed.modifiers));
            if (receipt !== 'pressed') throw unconfirmedInput('DOM key press');
        }
    }
    async scrollTo(ref, opts = {}) {
        const resolved = await runResolve(this, ref, opts);
        const nativeScrolled = await this.tryCdpOnResolvedElement('DOM.scrollIntoViewIfNeeded');
        const result = await this.evaluate(scrollResolvedJs({
            skipScroll: nativeScrolled
        }));
        if (result && typeof result === 'object') {
            return {
                ...result,
                matches_n: resolved.matches_n,
                match_level: resolved.match_level
            };
        }
        return {
            matches_n: resolved.matches_n,
            match_level: resolved.match_level
        };
    }
    async getFormState() {
        return await this.evaluate(getFormStateJs());
    }
    async scroll(direction = 'down', amount = 500) {
        await this.evaluate(scrollJs(direction, amount));
    }
    async autoScroll(options) {
        const times = options?.times ?? 3;
        const delayMs = options?.delayMs ?? 2000;
        await this.evaluate(autoScrollJs(times, delayMs));
    }
    async networkRequests(includeStatic = false) {
        const result = await this.evaluate(networkRequestsJs(includeStatic));
        return Array.isArray(result) ? result : [];
    }
    async consoleMessages(_level = 'info') {
        return [];
    }
    async sleep(seconds) {
        await new Promise((resolve)=>setTimeout(resolve, seconds * 1000));
    }
    async wait(options) {
        if (typeof options === 'number') {
            if (options >= 1) {
                try {
                    const maxMs = options * 1000;
                    await this.evaluate(waitForDomStableJs(maxMs, Math.min(500, maxMs)));
                    return;
                } catch (err) {
                    recoverProbe(err);
                }
            }
            await new Promise((resolve)=>setTimeout(resolve, options * 1000));
            return;
        }
        if (typeof options.time === 'number') {
            await new Promise((resolve)=>setTimeout(resolve, options.time * 1000));
            return;
        }
        if (options.selector) {
            const timeout = (options.timeout ?? 10) * 1000;
            await this.evaluate(waitForSelectorJs(options.selector, timeout));
            return;
        }
        if (options.text) {
            const timeout = (options.timeout ?? 30) * 1000;
            await this.evaluate(waitForTextJs(options.text, timeout));
        }
    }
    async snapshot(opts = {}) {
        if (opts.source === 'ax') {
            const cdp = this.cdp;
            if (typeof cdp !== 'function') {
                throw new CliError('BROWSER_AX_UNAVAILABLE', 'AX snapshot requires CDP support from the active browser backend.', 'Use the default DOM state, or update/reload the Browser Bridge extension.');
            }
            const axTrees = await this.collectAxSnapshotTrees(cdp);
            const built = buildAxSnapshotFromTrees(axTrees, {
                maxDepth: opts.maxDepth,
                interactiveOnly: opts.interactive
            });
            this._axRefs = built.refs;
            return built.text;
        }
        this._axRefs.clear();
        const snapshotJs = generateSnapshotJs({
            viewportExpand: opts.viewportExpand ?? 2000,
            maxDepth: Math.max(1, Math.min(Number(opts.maxDepth) || 50, 200)),
            interactiveOnly: opts.interactive ?? false,
            maxTextLength: opts.maxTextLength ?? 120,
            includeScrollInfo: true,
            bboxDedup: true,
            previousHashes: this._prevSnapshotHashes
        });
        try {
            const result = await this.evaluate(snapshotJs);
            try {
                const hashes = await this.evaluate('window.__opencli_prev_hashes');
                this._prevSnapshotHashes = typeof hashes === 'string' ? hashes : null;
            } catch (err) {
                recoverProbe(err);
            }
            return result;
        } catch (err) {
            recoverProbe(err);
            if (process.env.DEBUG_SNAPSHOT) {
                process.stderr.write(`[snapshot] DOM snapshot failed, falling back to accessibility tree: ${err?.message?.slice(0, 200)}\n`);
            }
            return this._basicSnapshot(opts);
        }
    }
    async collectAxSnapshotTrees(cdp) {
        await cdp.call(this, 'Accessibility.enable', {});
        const rootTree = await cdp.call(this, 'Accessibility.getFullAXTree', {});
        const trees = [
            {
                tree: rootTree
            }
        ];
        const frameTreeResult = await cdp.call(this, 'Page.getFrameTree', {}).catch(recoverProbe);
        const frames = collectAxFrameRefs(frameTreeResult);
        for (const frame of frames){
            if (frame.sessionId) {
                await cdp.call(this, 'Accessibility.enable', axEnableParams(frame)).catch(recoverProbe);
            }
            const tree = await cdp.call(this, 'Accessibility.getFullAXTree', axTreeParams(frame)).catch(recoverProbe);
            if (tree) trees.push({
                tree,
                frame
            });
        }
        return trees;
    }
    async getCurrentUrl() {
        if (this._lastUrl) return this._lastUrl;
        try {
            const current = await this.evaluate('window.location.href');
            if (typeof current === 'string' && current) {
                this._lastUrl = current;
                return current;
            }
        } catch (err) {
            return recoverProbe(err);
        }
        return null;
    }
    async installInterceptor(pattern) {
        const { generateInterceptorJs } = await import('../interceptor.js');
        await evaluateOnce(this, generateInterceptorJs(JSON.stringify(pattern), {
            arrayName: '__opencli_xhr',
            patchGuard: '__opencli_interceptor_patched'
        }));
    }
    async getInterceptedRequests() {
        const { generateReadInterceptedJs } = await import('../interceptor.js');
        const result = await evaluateOnce(this, generateReadInterceptedJs('__opencli_xhr'));
        if (!Array.isArray(result)) {
            throw new CommandExecutionError('Invalid response buffer.', 'Check the current document before retrying.');
        }
        return result;
    }
    async waitForCapture(timeout = 10) {
        const result = await evaluateOnce(this, waitForCaptureJs(timeout * 1000));
        if (result === 'empty') {
            throw new EmptyResultError('intercept', 'Check the capture pattern and trigger a new request in the current document.');
        }
        if (result !== 'captured') {
            throw new CommandExecutionError('Missing capture status.', 'Check the current document before retrying.');
        }
    }
    async _basicSnapshot(opts = {}) {
        const maxDepth = Math.max(1, Math.min(Number(opts.maxDepth) || 50, 200));
        const code = `
      (async () => {
        ${RENDERED_TEXT_JS}
        function buildTree(node, depth) {
          if (depth > ${maxDepth}) return '';
          const role = node.getAttribute?.('role') || node.tagName?.toLowerCase() || 'generic';
          const name = node.getAttribute?.('aria-label') || node.getAttribute?.('alt') || renderedText(node).slice(0, 80);
          const isInteractive = ['a', 'button', 'input', 'select', 'textarea'].includes(node.tagName?.toLowerCase()) || node.getAttribute?.('tabindex') != null;

          ${opts.interactive ? 'if (!isInteractive && !node.children?.length) return "";' : ''}

          let indent = '  '.repeat(depth);
          let line = indent + role;
          if (name) line += ' "' + name.replace(/"/g, '\\\\\\"') + '"';
          if (node.tagName?.toLowerCase() === 'a' && node.href) line += ' [' + node.href + ']';
          if (node.tagName?.toLowerCase() === 'input') line += ' [' + (node.type || 'text') + ']';

          let result = line + '\\n';
          if (node.children) {
            for (const child of node.children) {
              result += buildTree(child, depth + 1);
            }
          }
          return result;
        }
        return buildTree(document.body, 0);
      })()
    `;
        const raw = await this.evaluate(code);
        if (opts.raw) return raw;
        if (typeof raw === 'string') return formatSnapshot(raw, opts);
        return raw;
    }
}
export class CDPBasePage extends BasePage {
    async getCookies({ domain, url } = {}) {
        if (!domain && !url || domain !== undefined && (typeof domain !== 'string' || !domain.trim()) || url !== undefined && (typeof url !== 'string' || !URL.canParse(url))) {
            throw new ArgumentError('Cookie lookup requires a domain or valid URL');
        }
        let result;
        try {
            result = await this.readCookies({
                domain,
                url
            });
        } catch (cause) {
            if (cause instanceof BrowserConnectError || cause instanceof SessionBusyError) throw cause;
            const error = new CommandExecutionError('Browser cookie lookup failed', 'Check the browser connection and cookie permissions.');
            const code = pageLifetimeCode(cause);
            if (code) error.cause = Object.assign(new Error(code), {
                code
            });
            throw error;
        }
        if (!Array.isArray(result) || !result.every(isCookie)) {
            throw new CommandExecutionError('Browser returned an invalid cookies response');
        }
        const cookies = url ? cookiesForUrl(result, url) : result;
        return domain ? cookies.filter((cookie)=>matchesCookieDomain(cookie.domain, domain)) : cookies;
    }
    async handleJavaScriptDialog(accept, promptText) {
        await this.cdp('Page.handleJavaScriptDialog', {
            accept,
            ...promptText !== undefined && {
                promptText
            }
        });
    }
    async continueInput(method, params) {
        try {
            await this.cdp(method, params);
        } catch (error) {
            if (!isUnsupportedBrowserAction(error)) throw error;
            throw unconfirmedInput('native gesture');
        }
    }
    async nativeClick(x, y) {
        await this.assertNativeInputVisible();
        await this.cdp('Input.dispatchMouseEvent', {
            type: 'mouseMoved',
            x,
            y
        });
        await this.continueInput('Input.dispatchMouseEvent', {
            type: 'mousePressed',
            x,
            y,
            button: 'left',
            clickCount: 1
        });
        await this.continueInput('Input.dispatchMouseEvent', {
            type: 'mouseReleased',
            x,
            y,
            button: 'left',
            clickCount: 1
        });
    }
    async nativeType(text) {
        await this.cdp('Input.insertText', {
            text
        });
    }
    async nativeKeyPress(key, modifiers = []) {
        await this.assertNativeInputVisible();
        const modifierFlags = keyModifierFlags(modifiers);
        const { keyDown, keyUp } = cdpKeyPressEvents(key, modifierFlags);
        await this.cdp('Input.dispatchKeyEvent', keyDown);
        await this.continueInput('Input.dispatchKeyEvent', keyUp);
    }
}
function axTreeParams(frame) {
    return frame?.frameId ? {
        frameId: frame.frameId,
        ...frame.sessionId ? {
            sessionId: frame.sessionId
        } : {},
        ...frame.targetUrl ? {
            targetUrl: frame.targetUrl
        } : {}
    } : {};
}
function axEnableParams(frame) {
    return frame?.frameId && frame.sessionId ? {
        frameId: frame.frameId,
        sessionId: frame.sessionId,
        ...frame.targetUrl ? {
            targetUrl: frame.targetUrl
        } : {}
    } : {};
}
function collectAxFrameRefs(frameTreeResult) {
    const root = frameTreeResult?.frameTree;
    const rootUrl = root?.frame?.url || root?.frame?.unreachableUrl || '';
    const rootOrigin = urlOrigin(rootUrl);
    if (!root || !rootOrigin) return [];
    const frames = [];
    function collect(node) {
        for (const child of node?.childFrames ?? []){
            const frame = child.frame;
            const frameId = frame?.id;
            const frameUrl = frame?.url || frame?.unreachableUrl || '';
            const origin = urlOrigin(frameUrl);
            if (!frameId) continue;
            if (origin === rootOrigin) {
                frames.push({
                    frameId,
                    url: frameUrl
                });
                collect(child);
            } else {
                frames.push({
                    frameId,
                    url: frameUrl,
                    targetUrl: frameUrl,
                    sessionId: 'target'
                });
            }
        }
    }
    collect(root);
    return frames;
}
function urlOrigin(url) {
    try {
        return new URL(url).origin;
    } catch  {
        return null;
    }
}


//# sourceURL=browser/base-page.ts
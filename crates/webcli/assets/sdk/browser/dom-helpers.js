import { describeKey, keyModifierFlags } from './key-definitions.js';
export function pressKeyJs(key, modifiers = []) {
    const hasCtrl = modifiers.includes('Ctrl') || modifiers.includes('Control');
    const hasAlt = modifiers.includes('Alt');
    const hasMeta = modifiers.includes('Meta');
    const hasShift = modifiers.includes('Shift');
    const desc = describeKey(key, keyModifierFlags(modifiers));
    const keyCode = desc.keyCode ?? 0;
    const charCode = desc.text ? desc.text.codePointAt(0) ?? 0 : 0;
    return `
    (() => {
      const el = document.activeElement || document.body;
      const init = {
        key: ${JSON.stringify(desc.key)},
        code: ${JSON.stringify(desc.code ?? '')},
        location: ${desc.location ?? 0},
        bubbles: true,
        cancelable: true,
        ctrlKey: ${hasCtrl},
        altKey: ${hasAlt},
        metaKey: ${hasMeta},
        shiftKey: ${hasShift},
      };
      const fire = (type, code) => el.dispatchEvent(new KeyboardEvent(type, { ...init, keyCode: code, which: code }));
      if (fire('keydown', ${keyCode}) && ${charCode}) {
        el.dispatchEvent(new KeyboardEvent('keypress', { ...init, keyCode: ${charCode}, which: ${charCode}, charCode: ${charCode} }));
      }
      fire('keyup', ${keyCode});
      return 'pressed';
    })()
  `;
}
export function waitForTextJs(text, timeoutMs) {
    return `
    new Promise((resolve, reject) => {
      const deadline = Date.now() + ${timeoutMs};
      const check = () => {
        if (document.body.innerText.includes(${JSON.stringify(text)})) return resolve('found');
        if (Date.now() > deadline) return reject(new Error('Text not found: ' + ${JSON.stringify(text)}));
        setTimeout(check, 200);
      };
      check();
    })
  `;
}
export function scrollJs(direction, amount) {
    const dx = direction === 'left' ? -amount : direction === 'right' ? amount : 0;
    const dy = direction === 'up' ? -amount : direction === 'down' ? amount : 0;
    return `window.scrollBy(${dx}, ${dy})`;
}
export function autoScrollJs(times, delayMs) {
    return `
    (async () => {
      if (!document.body) return;
      for (let i = 0; i < ${times}; i++) {
        const lastHeight = document.body.scrollHeight;
        window.scrollTo(0, lastHeight);
        await new Promise(resolve => {
          let timeoutId;
          const observer = new MutationObserver(() => {
            if (document.body.scrollHeight > lastHeight) {
              clearTimeout(timeoutId);
              observer.disconnect();
              setTimeout(resolve, 100);
            }
          });
          observer.observe(document.body, { childList: true, subtree: true });
          timeoutId = setTimeout(() => { observer.disconnect(); resolve(null); }, ${delayMs});
        });
      }
    })()
  `;
}
export function networkRequestsJs(includeStatic) {
    return `
    (() => {
      const entries = performance.getEntriesByType('resource');
      return entries
        ${includeStatic ? '' : '.filter(e => !["img", "font", "css", "script"].some(t => e.initiatorType === t))'}
        .map(e => ({
          url: e.name,
          type: e.initiatorType,
          duration: Math.round(e.duration),
          size: e.transferSize || 0,
        }));
    })()
  `;
}
export function waitForDomStableJs(maxMs, quietMs) {
    return `
    new Promise(resolve => {
      if (!document.body) {
        setTimeout(() => resolve('nobody'), ${maxMs});
        return;
      }
      let timer = null;
      let cap = null;
      const done = (reason) => {
        clearTimeout(timer);
        clearTimeout(cap);
        obs.disconnect();
        resolve(reason);
      };
      const resetQuiet = () => {
        clearTimeout(timer);
        timer = setTimeout(() => done('quiet'), ${quietMs});
      };
      const obs = new MutationObserver(resetQuiet);
      obs.observe(document.body, { childList: true, subtree: true, attributes: true });
      resetQuiet();
      cap = setTimeout(() => done('capped'), ${maxMs});
    })
  `;
}
export function waitForCaptureJs(maxMs) {
    return `
    new Promise(resolve => {
      const deadline = Date.now() + ${maxMs};
      const check = () => {
        if ((window.__opencli_xhr || []).length > 0) return resolve('captured');
        const remaining = deadline - Date.now();
        if (remaining <= 0) return resolve('empty');
        setTimeout(check, Math.min(100, remaining));
      };
      check();
    })
  `;
}
export function waitForSelectorJs(selector, timeoutMs) {
    return `
    new Promise((resolve, reject) => {
      const sel = ${JSON.stringify(selector)};
      if (document.querySelector(sel)) return resolve('found');
      const cap = setTimeout(() => {
        obs.disconnect();
        reject(new Error('Selector not found: ' + sel));
      }, ${timeoutMs});
      const obs = new MutationObserver(() => {
        if (document.querySelector(sel)) {
          clearTimeout(cap);
          obs.disconnect();
          resolve('found');
        }
      });
      obs.observe(document.body || document.documentElement, { childList: true, subtree: true });
    })
  `;
}


//# sourceURL=browser/dom-helpers.ts
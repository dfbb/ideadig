import { REF_MATCH_JS } from './ref-identity.js';
import { RENDERED_TEXT_JS } from './rendered-text.js';
export function resolveTargetJs(ref, opts = {}) {
    const safeRef = JSON.stringify(ref);
    const nthJs = opts.nth !== undefined ? String(opts.nth | 0) : 'null';
    const firstOnMulti = opts.firstOnMulti === true ? 'true' : 'false';
    return `
    (() => {
      const ref = ${safeRef};
      const nth = ${nthJs};
      const firstOnMulti = ${firstOnMulti};
      window.__resolved = null;
      const identity = window.__opencli_ref_identity || {};

      // ── Classify input ──
      // Numeric = snapshot ref. Everything else is handed to querySelectorAll
      // and whatever the browser parser accepts is a valid selector. No regex
      // shortlist up front: \`find --css\` and \`get/click/type/select\` must agree
      // on the same selector surface (see contract note at the top of this file).
      const isNumeric = /^\\d+$/.test(ref);

      if (isNumeric) {
        ${REF_MATCH_JS}
        const fp = identity[ref];
        let el = liveElement(fp);
        // A detached binding cannot be reclaimed by a matching page attribute.
        if (!fp?.element) {
          let tagged = document.querySelectorAll('[data-opencli-ref="' + ref + '"]');
          if (!tagged.length) tagged = document.querySelectorAll('[data-ref="' + ref + '"]');
          if (tagged.length > 1) {
            return {
              ok: false, code: 'stale_ref', matches_n: tagged.length,
              message: 'ref=' + ref + ' appears on multiple elements.',
              hint: 'Re-run opencli browser state to refresh the page references.',
            };
          }
          el = tagged[0];
        }
        if (el) {
          // Older snapshots can carry a unique ref without a fingerprint.
          const level = fp ? classifyMatch(fp, fingerprintOf(el)) : 'exact';
          if (level !== 'mismatch') {
            window.__resolved = el;
            return { ok: true, matches_n: 1, match_level: level };
          }
        }

        // A re-mounted component can lose its ref annotation. Only inspect
        // candidates with the strongest available identifier and require
        // uniqueness even for HTML IDs. Page values never enter a selector.
        function reidentify() {
          if (!fp) return null;
          const selector = fp.id ? '[id]' : fp.testId ? '[data-testid], [data-test]' : fp.ariaLabel ? '[aria-label]' : '';
          if (!selector) return null;
          let match = null;
          for (const node of document.querySelectorAll(selector)) {
            if (fp.id && node.id !== fp.id) continue;
            if (fp.testId && (node.getAttribute('data-testid') || node.getAttribute('data-test')) !== fp.testId) continue;
            if (!fp.id && !fp.testId && node.getAttribute('aria-label') !== fp.ariaLabel) continue;
            if (classifyMatch(fp, fingerprintOf(node)) === 'mismatch') continue;
            if (match) return null;
            match = node;
          }
          return match;
        }
        const recovered = reidentify();
        if (recovered) {
          identity[ref] = bindRef(recovered);
          window.__resolved = recovered;
          return { ok: true, matches_n: 1, match_level: 'reidentified' };
        }
        return {
          ok: false,
          code: fp ? 'stale_ref' : 'not_found',
          message: fp ? 'ref=' + ref + ' no longer identifies the original <' + fp.tag + '> element.'
            : 'ref=' + ref + ' not found in DOM',
          hint: 'The page may have changed. Re-run opencli browser state to get a fresh snapshot.',
        };
      }

      // ── CSS selector path (any non-numeric input) ──
      {
        let matches;
        try {
          matches = document.querySelectorAll(ref);
        } catch (e) {
          return {
            ok: false,
            code: 'invalid_selector',
            message: 'Invalid CSS selector: ' + ref + ' (' + ((e && e.message) || String(e)) + ')',
            hint: 'Check the selector syntax. Use ref numbers from snapshot for reliable targeting.',
          };
        }

        if (matches.length === 0) {
          return {
            ok: false,
            code: 'selector_not_found',
            message: 'CSS selector "' + ref + '" matched 0 elements',
            hint: 'The element may not exist or may be hidden. Re-run \`opencli browser state\` to check, or use \`opencli browser find --css\` to explore candidates.',
            matches_n: 0,
          };
        }

        if (nth !== null) {
          if (nth < 0 || nth >= matches.length) {
            return {
              ok: false,
              code: 'selector_nth_out_of_range',
              message: 'CSS selector "' + ref + '" matched ' + matches.length + ' elements, but --nth=' + nth + ' is out of range',
              hint: 'Use --nth between 0 and ' + (matches.length - 1) + ', or omit --nth to target the first match (read ops) or require explicit disambiguation (write ops).',
              matches_n: matches.length,
            };
          }
          window.__resolved = matches[nth];
          return { ok: true, matches_n: matches.length, match_level: 'exact' };
        }

        if (matches.length > 1 && !firstOnMulti) {
          ${RENDERED_TEXT_JS}
          const candidates = [];
          const limit = Math.min(matches.length, 5);
          for (let i = 0; i < limit; i++) {
            const m = matches[i];
            const tag = m.tagName.toLowerCase();
            const text = renderedText(m).slice(0, 40);
            const id = m.id ? '#' + m.id : '';
            candidates.push('<' + tag + id + '>' + (text ? ' "' + text + '"' : ''));
          }
          return {
            ok: false,
            code: 'selector_ambiguous',
            message: 'CSS selector "' + ref + '" matched ' + matches.length + ' elements',
            hint: 'Pass --nth <n> (0-based) to pick one, or use a more specific selector. Use \`opencli browser find --css\` to list all candidates.',
            candidates: candidates,
            matches_n: matches.length,
          };
        }

        // Single match, OR multi-match with firstOnMulti (read path)
        window.__resolved = matches[0];
        return { ok: true, matches_n: matches.length, match_level: 'exact' };
      }
    })()
  `;
}
export const CHECK_CLICK_TARGET_JS = `
  if (el.isConnected === false) throw new Error('The click target left the document');
  if (el.closest?.(':disabled, [aria-disabled="true"], [inert]')) throw new Error('The click target is disabled');
`;
export function boundingRectResolvedJs(opts = {}) {
    const shouldScroll = opts.skipScroll ? 'false' : 'true';
    const forClick = opts.forClick ? 'true' : 'false';
    return `
    (() => {
      const el = window.__resolved;
      if (!el) throw new Error('No resolved element');
      if (${shouldScroll}) el.scrollIntoView({ behavior: 'instant', block: 'center' });

      const FOR_CLICK = ${forClick};
      if (FOR_CLICK) { ${CHECK_CLICK_TARGET_JS} }
      // hover()/dblClick() want the plain element centre — the retarget + hit-test
      // below are click-only so those actions keep their original behaviour.
      if (!FOR_CLICK) {
        const r0 = el.getBoundingClientRect();
        return {
          x: Math.round(r0.left + r0.width / 2),
          y: Math.round(r0.top + r0.height / 2),
          w: Math.round(r0.width),
          h: Math.round(r0.height),
          visible: Math.round(r0.width) > 0 && Math.round(r0.height) > 0,
        };
      }

      // Does this node OWN a click handler? Deliberately excludes cursor:pointer,
      // which is an *inherited* CSS property — an <svg> icon inside a clickable
      // <div> inherits the pointer cursor but owns no handler, so cursor can't
      // decide whether a node is the real click target. See issue #2071.
      const ownsClickHandler = (node) => {
        if (!node || node.nodeType !== 1) return false;
        const tag = node.tagName.toLowerCase();
        if (['a','button','input','select','textarea','label','summary'].includes(tag)) return true;
        const role = node.getAttribute && node.getAttribute('role');
        if (role && ['button','link','menuitem','menuitemcheckbox','menuitemradio','tab','option','checkbox','radio','switch'].includes(role)) return true;
        if (typeof node.onclick === 'function') return true;
        if (node.hasAttribute && (node.hasAttribute('onclick') || node.hasAttribute('jsaction'))) return true;
        try {
          for (const k in node) {
            if (k.charCodeAt(0) === 95 && (k.indexOf('__reactProps$') === 0 || k.indexOf('__reactEventHandlers$') === 0)) {
              const p = node[k];
              if (p && (p.onClick || p.onMouseDown || p.onMouseUp)) return true;
            }
          }
        } catch (e) {}
        return false;
      };
      // A retarget destination just needs to look clickable; here cursor:pointer
      // IS a useful signal (the ancestor is where it was set).
      const isClickableAncestor = (node) => {
        if (ownsClickHandler(node)) return true;
        try { return window.getComputedStyle(node).cursor === 'pointer'; } catch (e) { return false; }
      };

      // #2071: if the resolved node owns no click handler but a nearby ancestor
      // is clickable, aim at that ancestor so the handler fires.
      let target = el;
      let retargeted = false;
      if (!ownsClickHandler(el)) {
        let a = el.parentElement, hops = 0;
        while (a && hops < 4) {
          if (isClickableAncestor(a)) { target = a; retargeted = true; break; }
          a = a.parentElement; hops++;
        }
      }

      const rect = target.getBoundingClientRect();
      const w = Math.round(rect.width);
      const h = Math.round(rect.height);
      // #2674: a retargeted ancestor usually spans sibling rows or padding, so
      // its centre can be empty space where a trusted click hits the container
      // background while the hit-test still answers with the container itself —
      // the click reports success without activating what was resolved. Aim
      // inside the resolved element's own box instead; events there still
      // bubble to the ancestor's handler, so #2071 keeps working. A resolved
      // element with no measurable box keeps the ancestor centre.
      const selfRect = retargeted ? el.getBoundingClientRect() : rect;
      const aim = (selfRect.width > 0 && selfRect.height > 0) ? selfRect : rect;
      const hitTarget = aim === selfRect ? el : target;
      let x = aim.left + aim.width / 2;
      let y = aim.top + aim.height / 2;
      const visible = w > 0 && h > 0;

      // #2076: verify the click point actually lands on the target. A trusted
      // CDP click hit-tests at (x,y) and delivers the event to whatever is
      // topmost there — an overlay/sibling can silently swallow it. Classify:
      //   'target'   — the point is the target or a light-DOM descendant.
      //   'ancestor' — the point is an ANCESTOR of the target. This is the
      //                open-shadow-DOM case (elementFromPoint returns the shadow
      //                *host*, not the shadow content) and the "point sits over
      //                the target's own wrapper background" case. In both a CDP
      //                click at (x,y) still reaches the target — CDP hit-testing
      //                pierces shadow roots, and light-DOM clicks bubble up — so
      //                it is trustworthy, unlike an unrelated overlay.
      //   'other'    — an unrelated element covers the point (the real overlay
      //                bug); the caller then dispatches a direct DOM click.
      const hitClass = (px, py) => {
        let at = null;
        try { at = document.elementFromPoint(px, py); } catch (e) { return 'none'; }
        if (!at) return 'none';
        if (at === hitTarget || hitTarget.contains(at)) return 'target';
        if (at.contains && at.contains(hitTarget)) return 'ancestor';
        return 'other';
      };
      let hit = visible ? hitClass(x, y) : 'none';
      if (visible && hit !== 'target' && hit !== 'ancestor') {
        // Probe inside the aim box, not the retargeted ancestor's: an ancestor
        // probe can land on a sibling or empty gap and activate the wrong
        // thing. See #2674.
        const cands = [
          [aim.left + aim.width * 0.5, aim.top + aim.height * 0.25],
          [aim.left + aim.width * 0.25, aim.top + aim.height * 0.5],
          [aim.left + aim.width * 0.75, aim.top + aim.height * 0.5],
          [aim.left + aim.width * 0.5, aim.top + aim.height * 0.75],
          [aim.left + Math.min(3, aim.width / 2), aim.top + Math.min(3, aim.height / 2)],
          [aim.right - Math.min(3, aim.width / 2), aim.bottom - Math.min(3, aim.height / 2)],
        ];
        for (const c of cands) {
          const px = c[0], py = c[1];
          const hc = hitClass(px, py);
          if (hc === 'target' || hc === 'ancestor') { x = px; y = py; hit = hc; break; }
        }
      }
      return { x, y, w, h, visible, hit, retargeted };
    })()
  `;
}
export function clickResolvedJs(opts = {}) {
    const shouldScroll = opts.skipScroll ? 'false' : 'true';
    return `
    (() => {
      const el = window.__resolved;
      if (!el) throw new Error('No resolved element');
      if (${shouldScroll}) el.scrollIntoView({ behavior: 'instant', block: 'center' });
      ${CHECK_CLICK_TARGET_JS}
      el.click();
      return { status: 'clicked' };
    })()
  `;
}
export function typeResolvedJs(text) {
    const safeText = JSON.stringify(text);
    return `
    (() => {
      const el = window.__resolved;
      if (!el) throw new Error('No resolved element');
      el.focus();
      if (el.isContentEditable) {
        const sel = window.getSelection();
        const range = document.createRange();
        range.selectNodeContents(el);
        sel.removeAllRanges();
        sel.addRange(range);
        document.execCommand('delete', false);
        document.execCommand('insertText', false, ${safeText});
        el.dispatchEvent(new Event('input', { bubbles: true }));
      } else {
        const proto = el instanceof HTMLTextAreaElement
          ? HTMLTextAreaElement.prototype
          : HTMLInputElement.prototype;
        const nativeSetter = Object.getOwnPropertyDescriptor(proto, 'value')?.set;
        if (nativeSetter) {
          nativeSetter.call(el, ${safeText});
        } else {
          el.value = ${safeText};
        }
        el.dispatchEvent(new Event('input', { bubbles: true }));
        el.dispatchEvent(new Event('change', { bubbles: true }));
      }
      return 'typed';
    })()
  `;
}
export function prepareNativeTypeResolvedJs(opts = {}) {
    const shouldScroll = opts.skipScroll ? 'false' : 'true';
    const shouldFocus = opts.skipFocus ? 'false' : 'true';
    return `
    (() => {
      const original = window.__resolved;
      if (!original) throw new Error('No resolved element');

      function nearestContentEditableHost(el) {
        let current = el;
        while (current && current.nodeType === 1) {
          if (current.hasAttribute && current.hasAttribute('contenteditable')) return current;
          current = current.parentElement;
        }
        return el.isContentEditable ? el : null;
      }

      const editableHost = original.isContentEditable ? nearestContentEditableHost(original) : null;
      const inputTypes = new Set(['', 'text', 'search', 'url', 'tel', 'email', 'password']);
      const isInput = original instanceof HTMLInputElement;
      const isTextarea = original instanceof HTMLTextAreaElement;
      const isTextControl = isTextarea || (isInput && inputTypes.has((original.getAttribute('type') || original.type || '').toLowerCase()));
      const el = editableHost || (isTextControl ? original : null);

      if (!el) {
        return {
          ok: false,
          reason: 'not_editable',
          tag: original.tagName ? original.tagName.toLowerCase() : '',
        };
      }

      window.__resolved = el;
      if (${shouldScroll}) el.scrollIntoView({ behavior: 'instant', block: 'center', inline: 'nearest' });
      if (${shouldFocus}) {
        try {
          el.focus({ preventScroll: true });
        } catch (_) {
          el.focus();
        }
      }

      if (editableHost) {
        const sel = window.getSelection();
        if (!sel) return { ok: false, reason: 'selection_unavailable', mode: 'contenteditable' };
        const range = document.createRange();
        range.selectNodeContents(el);
        sel.removeAllRanges();
        sel.addRange(range);
        return { ok: true, mode: 'contenteditable' };
      }

      let selected = false;
      try {
        if (typeof el.setSelectionRange === 'function') {
          el.setSelectionRange(0, String(el.value || '').length);
          selected = true;
        }
      } catch (_) {}
      try {
        if (!selected && typeof el.select === 'function') {
          el.select();
          selected = true;
        }
      } catch (_) {}

      return selected
        ? { ok: true, mode: isTextarea ? 'textarea' : 'input' }
        : { ok: false, reason: 'selection_unavailable', mode: isTextarea ? 'textarea' : 'input' };
    })()
  `;
}
export function verifyFilledResolvedJs(expected) {
    const safeText = JSON.stringify(expected);
    return `
    (() => {
      const el = window.__resolved;
      if (!el) return { ok: false, reason: 'no_resolved_element' };

      const tag = el.tagName ? el.tagName.toLowerCase() : '';
      const isInput = el instanceof HTMLInputElement;
      const isTextarea = el instanceof HTMLTextAreaElement;
      const mode = el.isContentEditable
        ? 'contenteditable'
        : isTextarea
          ? 'textarea'
          : isInput
            ? 'input'
            : '';

      if (!mode) {
        return {
          ok: false,
          reason: 'not_editable',
          tag,
          role: el.getAttribute ? (el.getAttribute('role') || '') : '',
        };
      }

      const actual = mode === 'contenteditable' ? (el.innerText || '') : String(el.value || '');
      return {
        ok: actual === ${safeText},
        actual,
        expected: ${safeText},
        length: actual.length,
        mode,
      };
    })()
  `;
}
export function scrollResolvedJs(opts = {}) {
    const shouldScroll = opts.skipScroll ? 'false' : 'true';
    return `
    (() => {
      const el = window.__resolved;
      if (!el) throw new Error('No resolved element');
      if (${shouldScroll}) el.scrollIntoView({ behavior: 'smooth', block: 'center', inline: 'nearest' });
      ${RENDERED_TEXT_JS}
      return { scrolled: true, tag: el.tagName.toLowerCase(), text: renderedText(el).slice(0, 80) };
    })()
  `;
}
export function getTextResolvedJs(opts = {}) {
    return `
    (() => {
      const el = window.__resolved;
      if (!el) throw new Error('No resolved element');
      ${opts.raw ? '' : RENDERED_TEXT_JS}
      return ${opts.raw ? 'el.textContent?.trim() ?? null' : 'renderedText(el)'};
    })()
  `;
}
export function getValueResolvedJs() {
    return `
    (() => {
      const el = window.__resolved;
      if (!el) throw new Error('No resolved element');
      return el.value ?? null;
    })()
  `;
}
export function getAttributesResolvedJs() {
    return `
    (() => {
      const el = window.__resolved;
      if (!el) throw new Error('No resolved element');
      return JSON.stringify(Object.fromEntries([...el.attributes].map(a => [a.name, a.value])));
    })()
  `;
}
export function selectResolvedJs(option) {
    const safeOption = JSON.stringify(option);
    return `
    (() => {
      const el = window.__resolved;
      if (!el) throw new Error('No resolved element');
      if (el.tagName !== 'SELECT') return { error: 'Not a <select>' };
      const match = Array.from(el.options).find(o => o.text.trim() === ${safeOption} || o.value === ${safeOption});
      if (!match) return { error: 'Option not found', available: Array.from(el.options).map(o => o.text.trim()) };
      const setter = Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, 'value')?.set;
      if (setter) setter.call(el, match.value); else el.value = match.value;
      el.dispatchEvent(new Event('input', { bubbles: true }));
      el.dispatchEvent(new Event('change', { bubbles: true }));
      return { selected: match.text };
    })()
  `;
}
export function isAutocompleteResolvedJs() {
    return `
    (() => {
      const el = window.__resolved;
      if (!el) return false;
      const role = el.getAttribute('role');
      const ac = el.getAttribute('aria-autocomplete');
      const list = el.getAttribute('list');
      return role === 'combobox' || ac === 'list' || ac === 'both' || !!list;
    })()
  `;
}


//# sourceURL=browser/target-resolver.ts
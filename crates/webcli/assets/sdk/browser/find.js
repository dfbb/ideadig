import { REF_INDEX_JS, REF_LIVE_JS } from './ref-identity.js';
import { RENDERED_TEXT_JS } from './rendered-text.js';
import { COMPOUND_INFO_JS } from './compound.js';
export const FIND_ATTR_WHITELIST = [
    'id',
    'class',
    'name',
    'type',
    'placeholder',
    'aria-label',
    'title',
    'href',
    'value',
    'role',
    'data-testid'
];
const PICK_ATTRS_JS = `
  function pickAttrs(el) {
    const out = {};
    for (const key of ATTR_WHITELIST) {
      if (key === 'value' && (el.type === 'password' || el.type === 'hidden' || !isRendered(el))) continue;
      const v = el.getAttribute(key);
      if (v != null && v !== '') out[key] = v;
    }
    return out;
  }
`;
const FIND_RESULTS_JS = `
  ${COMPOUND_INFO_JS}
  ${RENDERED_TEXT_JS}
  ${PICK_ATTRS_JS}
  ${REF_INDEX_JS}

  function findResults(matches, roleOf) {
    const identity = (window.__opencli_ref_identity = window.__opencli_ref_identity || {});
    const refs = liveRefs(identity);
    const reserved = new Set(Object.keys(identity));
    for (const el of document.querySelectorAll('[data-opencli-ref], [data-ref]')) {
      for (const attr of ['data-opencli-ref', 'data-ref']) {
        const ref = el.getAttribute(attr);
        if (ref) reserved.add(ref);
      }
    }
    let maxRef = 0;
    for (const key of reserved) {
      const n = Number(key);
      if (Number.isSafeInteger(n) && String(n) === key && n > maxRef) maxRef = n;
    }
    function refFor(el) {
      const known = refs.get(el);
      if (known) return Number(known);
      do {
        maxRef = maxRef === Number.MAX_SAFE_INTEGER ? 1 : maxRef + 1;
      } while (reserved.has(String(maxRef)));
      identity[maxRef] = bindRef(el);
      return maxRef;
    }
    const entries = [];
    const take = Math.min(matches.length, LIMIT);
    for (let nth = 0; nth < take; nth++) {
      const el = matches[nth];
      const rect = el.getBoundingClientRect();
      const entry = {
        nth,
        ref: refFor(el),
        tag: el.tagName.toLowerCase(),
        role: roleOf(el),
        text: renderedText(el).slice(0, TEXT_MAX),
        attrs: pickAttrs(el),
        visible: rect.width > 0 && rect.height > 0 && isRendered(el),
      };
      const compound = compoundInfoOf(el);
      if (compound) entry.compound = compound;
      entries.push(entry);
    }
    return { matches_n: matches.length, entries };
  }
`;
export function buildFindJs(selector, opts = {}) {
    const safeSel = JSON.stringify(selector);
    const limit = opts.limit ?? 50;
    const textMax = opts.textMax ?? 120;
    const whitelist = JSON.stringify(FIND_ATTR_WHITELIST);
    return `
    (() => {
      const sel = ${safeSel};
      const LIMIT = ${limit};
      const TEXT_MAX = ${textMax};
      const ATTR_WHITELIST = ${whitelist};

      ${FIND_RESULTS_JS}

      let matches;
      try {
        matches = document.querySelectorAll(sel);
      } catch (e) {
        return {
          error: {
            code: 'invalid_selector',
            message: 'Invalid CSS selector: ' + sel + ' (' + ((e && e.message) || String(e)) + ')',
            hint: 'Check the selector syntax.',
          },
        };
      }

      if (matches.length === 0) {
        return {
          error: {
            code: 'selector_not_found',
            message: 'CSS selector ' + sel + ' matched 0 elements',
            hint: 'Use browser state to inspect the page, or try a less specific selector.',
          },
        };
      }

      return findResults(matches, el => el.getAttribute('role') || '');
    })()
  `;
}
export function buildSemanticFindJs(opts) {
    const criteria = JSON.stringify({
        role: opts.role ?? '',
        name: opts.name ?? '',
        label: opts.label ?? '',
        text: opts.text ?? '',
        testid: opts.testid ?? ''
    });
    const limit = opts.limit ?? 50;
    const textMax = opts.textMax ?? 120;
    const whitelist = JSON.stringify(FIND_ATTR_WHITELIST);
    return `
    (() => {
      const CRITERIA = ${criteria};
      const LIMIT = ${limit};
      const TEXT_MAX = ${textMax};
      const ATTR_WHITELIST = ${whitelist};

      ${FIND_RESULTS_JS}

      function normalize(value) {
        return String(value || '').replace(/\\s+/g, ' ').trim().toLowerCase();
      }

      function includesNeedle(value, needle) {
        const n = normalize(needle);
        if (!n) return true;
        return normalize(value).includes(n);
      }

      function nativeRole(el) {
        const explicit = el.getAttribute('role');
        if (explicit) return explicit;
        const tag = el.tagName.toLowerCase();
        const type = (el.getAttribute('type') || '').toLowerCase();
        if (tag === 'button') return 'button';
        if (tag === 'a' && el.getAttribute('href')) return 'link';
        if (tag === 'textarea') return 'textbox';
        if (tag === 'select') return 'combobox';
        if (tag === 'option') return 'option';
        if (tag === 'input') {
          if (type === 'button' || type === 'submit' || type === 'reset') return 'button';
          if (type === 'checkbox') return 'checkbox';
          if (type === 'radio') return 'radio';
          if (type === 'range') return 'slider';
          if (type === 'search') return 'searchbox';
          return 'textbox';
        }
        return '';
      }

      function labelText(el) {
        const parts = [];
        function cssEscape(value) {
          try {
            if (window.CSS && typeof window.CSS.escape === 'function') return window.CSS.escape(value);
          } catch (_) {}
          return String(value).replace(/["\\\\]/g, '\\\\$&');
        }
        if (el.id) {
          try {
            const label = document.querySelector('label[for="' + cssEscape(el.id) + '"]');
            if (label) parts.push(label.textContent || '');
          } catch (_) {}
        }
        const parentLabel = el.closest?.('label');
        if (parentLabel) parts.push(parentLabel.textContent || '');
        return parts.join(' ');
      }

      function byIdText(ids) {
        if (!ids) return '';
        const parts = [];
        for (const id of String(ids).split(/\\s+/)) {
          if (!id) continue;
          try {
            const el = document.getElementById(id);
            if (el) parts.push(el.textContent || '');
          } catch (_) {}
        }
        return parts.join(' ');
      }

      function accessibleName(el) {
        return [
          el.getAttribute('aria-label') || '',
          byIdText(el.getAttribute('aria-labelledby')),
          labelText(el),
          el.getAttribute('alt') || '',
          el.getAttribute('title') || '',
          el.getAttribute('placeholder') || '',
          el.type === 'password' || el.type === 'hidden' ? '' : el.getAttribute('value') || '',
          el.textContent || '',
        ].filter(Boolean).join(' ');
      }

      function matches(el) {
        const role = nativeRole(el);
        const name = accessibleName(el);
        const label = labelText(el);
        const text = el.textContent || '';
        const testid = el.getAttribute('data-testid') || el.getAttribute('data-test') || el.getAttribute('test-id') || '';
        if (CRITERIA.role && normalize(role) !== normalize(CRITERIA.role)) return false;
        if (CRITERIA.name && !includesNeedle(name, CRITERIA.name)) return false;
        if (CRITERIA.label && !includesNeedle(label, CRITERIA.label)) return false;
        if (CRITERIA.text && !includesNeedle(text, CRITERIA.text)) return false;
        if (CRITERIA.testid && !includesNeedle(testid, CRITERIA.testid)) return false;
        return true;
      }

      const candidates = Array.from(document.querySelectorAll([
        'a[href]',
        'button',
        'input',
        'textarea',
        'select',
        'option',
        '[role]',
        '[aria-label]',
        '[aria-labelledby]',
        '[data-testid]',
        '[data-test]',
        '[test-id]',
        'label',
        '[contenteditable="true"]',
      ].join(',')));
      const matchesList = candidates.filter(matches);

      if (matchesList.length === 0) {
        return {
          error: {
            code: 'semantic_not_found',
            message: 'Semantic locator matched 0 elements',
            hint: 'Try browser state, --source ax, or relax --role/--name/--label/--text/--testid.',
          },
        };
      }

      return findResults(matchesList, nativeRole);
    })()
  `;
}
export function isFindError(result) {
    return !!result && typeof result === 'object' && 'error' in result;
}
export function buildSemanticLocatorWaitJs(opts) {
    const timeoutMs = Math.max(200, Math.min(opts.timeoutMs ?? 8_000, 120_000));
    const requireUnique = opts.requireUnique ?? true;
    const inner = buildSemanticFindJs({
        ...opts,
        limit: opts.limit ?? 6
    });
    return `
    (async () => {
      ${REF_LIVE_JS}
      const REQUIRE_UNIQUE = ${JSON.stringify(requireUnique)};
      const deadline = Date.now() + ${timeoutMs};
      const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
      let last = null;
      while (Date.now() < deadline) {
        last = ${inner};
        if (last && last.error && last.error.code && last.error.code !== 'semantic_not_found') return last;
        if (last && !last.error && last.matches_n === 1 && last.entries && last.entries[0] && last.entries[0].visible) {
          const el = liveElement(window.__opencli_ref_identity[last.entries[0].ref]);
          if (el && el.scrollIntoView) el.scrollIntoView({ block: 'center', inline: 'center' });
          const r = el && el.getBoundingClientRect ? el.getBoundingClientRect() : null;
          if (r && r.width > 0 && r.height > 0) {
            last.rect = { x: r.x + r.width / 2, y: r.y + r.height / 2, w: r.width, h: r.height };
            last.ref = last.entries[0].ref;
          }
          return last;
        }
        if (last && !last.error && last.matches_n > 1) {
          if (!REQUIRE_UNIQUE) return last;
          return {
            error: {
              code: 'semantic_ambiguous',
              message: 'Semantic locator matched ' + last.matches_n + ' elements; write actions require a unique target.',
              hint: 'Add --name/--label/--text/--testid or use browser find with a narrower locator.',
            },
            matches_n: last.matches_n,
            entries: last.entries,
          };
        }
        await sleep(100);
      }
      if (last && last.error && last.error.code && last.error.code !== 'semantic_not_found') return last;
      if (last && last.matches_n === 1 && last.entries && last.entries[0] && !last.entries[0].visible) {
        return {
          error: {
            code: 'locator_timeout',
            message: 'Semantic locator matched an element that stayed hidden for ${timeoutMs}ms',
            hint: 'Scroll it into view, or wait for the UI to finish rendering.',
          },
        };
      }
      return {
        error: {
          code: 'locator_timeout',
          message: 'Semantic locator did not match a unique visible element within ${timeoutMs}ms',
          hint: 'Try browser state, --source ax, or relax the semantic locator.',
        },
      };
    })()
  `;
}


//# sourceURL=browser/find.ts
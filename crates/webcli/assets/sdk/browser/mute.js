let _cachedMuteJs;
export function generateMuteJs() {
    if (_cachedMuteJs !== undefined) return _cachedMuteJs;
    return _cachedMuteJs = `
    (() => {
      const _protoKey = '__wcm_proto';
      const _docKey = '__wcm_doc';
      const _origMuted = typeof HTMLMediaElement !== 'undefined'
        ? Object.getOwnPropertyDescriptor(HTMLMediaElement.prototype, 'muted')
        : null;
      const _origVolume = typeof HTMLMediaElement !== 'undefined'
        ? Object.getOwnPropertyDescriptor(HTMLMediaElement.prototype, 'volume')
        : null;

      function _muteMediaEl(el) {
        if (!el || typeof el !== 'object') return;
        try { el.defaultMuted = true; } catch {}
        const sameRealm = typeof HTMLMediaElement === 'undefined' || el instanceof HTMLMediaElement;
        try {
          if (sameRealm && _origMuted && typeof _origMuted.set === 'function') _origMuted.set.call(el, true);
          else el.muted = true;
        } catch {
          try { el.muted = true; } catch {}
        }
        try {
          if (sameRealm && _origVolume && typeof _origVolume.set === 'function') _origVolume.set.call(el, 0);
          else el.volume = 0;
        } catch {
          try { el.volume = 0; } catch {}
        }
      }

      if (typeof HTMLMediaElement !== 'undefined' && HTMLMediaElement.prototype && !HTMLMediaElement.prototype[_protoKey]) {
        try {
          Object.defineProperty(HTMLMediaElement.prototype, _protoKey, {
            value: true,
            enumerable: false,
            configurable: true,
          });
        } catch {}

        try {
          if (_origMuted && _origMuted.configurable !== false && typeof _origMuted.set === 'function') {
            Object.defineProperty(HTMLMediaElement.prototype, 'muted', {
              get() { return true; },
              set() { try { _origMuted.set.call(this, true); } catch {} },
              configurable: true,
              enumerable: _origMuted.enumerable !== false,
            });
          }
        } catch {}

        try {
          if (_origVolume && _origVolume.configurable !== false && typeof _origVolume.set === 'function') {
            Object.defineProperty(HTMLMediaElement.prototype, 'volume', {
              get() { return 0; },
              set() { try { _origVolume.set.call(this, 0); } catch {} },
              configurable: true,
              enumerable: _origVolume.enumerable !== false,
            });
          }
        } catch {}

        try {
          const _origPlay = HTMLMediaElement.prototype.play;
          if (typeof _origPlay === 'function') {
            HTMLMediaElement.prototype.play = function () {
              _muteMediaEl(this);
              return _origPlay.apply(this, arguments);
            };
          }
        } catch {}
      }

      if (
        typeof AudioNode !== 'undefined'
        && AudioNode.prototype
        && typeof AudioNode.prototype.connect === 'function'
        && !AudioNode.prototype[_protoKey]
      ) {
        try {
          Object.defineProperty(AudioNode.prototype, _protoKey, {
            value: true,
            enumerable: false,
            configurable: true,
          });
          const _origConnect = AudioNode.prototype.connect;
          const _muteGains = typeof WeakMap !== 'undefined' ? new WeakMap() : null;
          AudioNode.prototype.connect = function (dest) {
            try {
              const isDest = typeof AudioDestinationNode !== 'undefined' && dest instanceof AudioDestinationNode;
              const ctx = (this && this.context) || (dest && dest.context);
              const isOffline = typeof OfflineAudioContext !== 'undefined' && ctx instanceof OfflineAudioContext;
              if (isDest && ctx && !isOffline && _muteGains && typeof ctx.createGain === 'function') {
                let gain = _muteGains.get(ctx);
                if (!gain) {
                  gain = ctx.createGain();
                  if (gain.gain) gain.gain.value = 0;
                  _muteGains.set(ctx, gain);
                  _origConnect.call(gain, dest);
                }
                if (this !== gain) {
                  const nextArgs = Array.prototype.slice.call(arguments);
                  nextArgs[0] = gain;
                  _origConnect.apply(this, nextArgs);
                  return dest;
                }
              }
            } catch {}
            return _origConnect.apply(this, arguments);
          };
        } catch {}
      }

      try {
        if (typeof speechSynthesis !== 'undefined' && speechSynthesis) {
          if (typeof speechSynthesis.cancel === 'function') speechSynthesis.cancel();
          if (!speechSynthesis[_protoKey]) {
            try {
              Object.defineProperty(speechSynthesis, _protoKey, {
                value: true,
                enumerable: false,
                configurable: true,
              });
            } catch {}
            speechSynthesis.speak = function () {};
          }
        }
      } catch {}

      function _sweepRoot(root) {
        if (!root || typeof root.querySelectorAll !== 'function') return;
        try {
          const media = root.querySelectorAll('video, audio');
          for (let i = 0; i < media.length; i++) _muteMediaEl(media[i]);
        } catch {}
        try {
          const iframes = root.querySelectorAll('iframe');
          for (let i = 0; i < iframes.length; i++) {
            try {
              const childDoc = iframes[i].contentDocument;
              if (childDoc) _sweepRoot(childDoc);
            } catch {}
          }
        } catch {}
        try {
          const all = root.querySelectorAll('*');
          for (let i = 0; i < all.length; i++) {
            if (all[i].shadowRoot) _sweepRoot(all[i].shadowRoot);
          }
        } catch {}
      }

      if (typeof document !== 'undefined' && document) {
        _sweepRoot(document);
        if (!document[_docKey]) {
          try {
            Object.defineProperty(document, _docKey, {
              value: true,
              enumerable: false,
              configurable: true,
            });
          } catch {}
          try {
            const _onMediaEvent = (ev) => {
              const t = ev && ev.target;
              if (t && (t.tagName === 'VIDEO' || t.tagName === 'AUDIO')) _muteMediaEl(t);
            };
            document.addEventListener('play', _onMediaEvent, true);
            document.addEventListener('volumechange', _onMediaEvent, true);
            document.addEventListener('DOMContentLoaded', () => _sweepRoot(document), { once: true });
          } catch {}
          try {
            if (typeof MutationObserver !== 'undefined') {
              const _mo = new MutationObserver((records) => {
                for (let i = 0; i < records.length; i++) {
                  const added = records[i].addedNodes;
                  if (!added) continue;
                  for (let j = 0; j < added.length; j++) {
                    const node = added[j];
                    if (!node || node.nodeType !== 1) continue;
                    if (node.tagName === 'VIDEO' || node.tagName === 'AUDIO') _muteMediaEl(node);
                    if (node.shadowRoot) _sweepRoot(node.shadowRoot);
                    if (typeof node.querySelectorAll === 'function') {
                      const nested = node.querySelectorAll('video, audio');
                      for (let k = 0; k < nested.length; k++) _muteMediaEl(nested[k]);
                    }
                  }
                }
              });
              _mo.observe(document.documentElement || document, { childList: true, subtree: true });
            }
          } catch {}
        }
      }

      return 'muted';
    })()
  `;
}

//# sourceURL=browser/mute.js

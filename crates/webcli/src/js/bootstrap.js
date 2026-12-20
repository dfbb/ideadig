// Web & Node globals bootstrap for QuickJS-NG worker contexts.
(function (global) {
  'use strict';

  // ── DOMException ───────────────────────────────────────────────────────────
  if (typeof global.DOMException !== 'function') {
    class DOMException extends Error {
      constructor(message = '', name = 'Error') {
        super(String(message));
        this.name = String(name);
      }
    }
    global.DOMException = DOMException;
  }

  // ── Base64 & UTF-8 helpers ─────────────────────────────────────────────────
  const B64_CHARS = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/';
  const B64_LUT = new Int16Array(256).fill(-1);
  for (let i = 0; i < B64_CHARS.length; i++) B64_LUT[B64_CHARS.charCodeAt(i)] = i;
  B64_LUT['-'.charCodeAt(0)] = 62;
  B64_LUT['_'.charCodeAt(0)] = 63;

  function bytesToBase64(bytes, urlSafe = false) {
    let out = '';
    const len = bytes.length;
    for (let i = 0; i < len; i += 3) {
      const a = bytes[i];
      const b = i + 1 < len ? bytes[i + 1] : 0;
      const c = i + 2 < len ? bytes[i + 2] : 0;
      const triple = (a << 16) | (b << 8) | c;
      out += B64_CHARS[(triple >> 18) & 63];
      out += B64_CHARS[(triple >> 12) & 63];
      out += i + 1 < len ? B64_CHARS[(triple >> 6) & 63] : (urlSafe ? '' : '=');
      out += i + 2 < len ? B64_CHARS[triple & 63] : (urlSafe ? '' : '=');
    }
    return urlSafe ? out.replace(/\+/g, '-').replace(/\//g, '_') : out;
  }

  function base64ToBytes(str) {
    const clean = String(str).replace(/[\s=]+/g, '');
    const outLen = Math.floor((clean.length * 3) / 4);
    const out = new Uint8Array(outLen);
    let pos = 0;
    let acc = 0;
    let bits = 0;
    for (let i = 0; i < clean.length; i++) {
      const code = clean.charCodeAt(i);
      const val = code < 256 ? B64_LUT[code] : -1;
      if (val < 0) continue;
      acc = (acc << 6) | val;
      bits += 6;
      if (bits >= 8) {
        bits -= 8;
        if (pos < outLen) out[pos++] = (acc >> bits) & 0xff;
      }
    }
    return pos === outLen ? out : out.subarray(0, pos);
  }

  function utf8Encode(str) {
    const s = String(str);
    const out = [];
    for (let i = 0; i < s.length; i++) {
      let cp = s.charCodeAt(i);
      if (cp >= 0xd800 && cp <= 0xdbff && i + 1 < s.length) {
        const next = s.charCodeAt(i + 1);
        if (next >= 0xdc00 && next <= 0xdfff) {
          cp = 0x10000 + ((cp - 0xd800) << 10) + (next - 0xdc00);
          i++;
        }
      }
      if (cp < 0x80) {
        out.push(cp);
      } else if (cp < 0x800) {
        out.push(0xc0 | (cp >> 6), 0x80 | (cp & 0x3f));
      } else if (cp < 0x10000) {
        out.push(0xe0 | (cp >> 12), 0x80 | ((cp >> 6) & 0x3f), 0x80 | (cp & 0x3f));
      } else {
        out.push(
          0xf0 | (cp >> 18),
          0x80 | ((cp >> 12) & 0x3f),
          0x80 | ((cp >> 6) & 0x3f),
          0x80 | (cp & 0x3f)
        );
      }
    }
    return new Uint8Array(out);
  }

  function hexToBytes(hexStr) {
    const clean = String(hexStr);
    const len = Math.floor(clean.length / 2);
    const out = new Uint8Array(len);
    for (let i = 0; i < len; i++) {
      const byte = parseInt(clean.slice(i * 2, i * 2 + 2), 16);
      if (Number.isNaN(byte)) return out.subarray(0, i);
      out[i] = byte;
    }
    return out;
  }

  function bytesToHex(bytes) {
    let out = '';
    for (let i = 0; i < bytes.length; i++) {
      out += bytes[i].toString(16).padStart(2, '0');
    }
    return out;
  }

  function latin1ToBytes(str) {
    const s = String(str);
    const out = new Uint8Array(s.length);
    for (let i = 0; i < s.length; i++) out[i] = s.charCodeAt(i) & 0xff;
    return out;
  }

  function bytesToLatin1(bytes) {
    let out = '';
    const chunk = 8192;
    for (let i = 0; i < bytes.length; i += chunk) {
      out += String.fromCharCode.apply(null, bytes.subarray(i, i + chunk));
    }
    return out;
  }

  function encodeString(str, encoding = 'utf8') {
    const enc = String(encoding || 'utf8').toLowerCase().replace(/-/g, '');
    if (enc === 'utf8') return utf8Encode(str);
    if (enc === 'hex') return hexToBytes(str);
    if (enc === 'base64' || enc === 'base64url') return base64ToBytes(str);
    if (enc === 'latin1' || enc === 'binary' || enc === 'ascii') return latin1ToBytes(str);
    if (enc === 'utf16le' || enc === 'ucs2') {
      const s = String(str);
      const out = new Uint8Array(s.length * 2);
      for (let i = 0; i < s.length; i++) {
        const c = s.charCodeAt(i);
        out[i * 2] = c & 0xff;
        out[i * 2 + 1] = (c >> 8) & 0xff;
      }
      return out;
    }
    return utf8Encode(str);
  }

  function decodeBytes(bytes, encoding = 'utf8', fatal = false, ignoreBOM = false) {
    const enc = String(encoding || 'utf8').toLowerCase().replace(/-/g, '');
    if (enc === 'hex') return bytesToHex(bytes);
    if (enc === 'base64') return bytesToBase64(bytes, false);
    if (enc === 'base64url') return bytesToBase64(bytes, true);
    if (enc === 'latin1' || enc === 'binary') return bytesToLatin1(bytes);
    if (enc === 'ascii') {
      let out = '';
      for (let i = 0; i < bytes.length; i++) out += String.fromCharCode(bytes[i] & 0x7f);
      return out;
    }
    const resJson = global.__webcli_decode_bytes(bytesToBase64(bytes, false), String(encoding || 'utf-8'), !!fatal, !!ignoreBOM);
    const res = JSON.parse(resJson);
    if (!res.ok) throw new TypeError(res.error || 'Failed to decode bytes');
    return res.text;
  }

  global.__webcli_bytes_to_b64 = bytesToBase64;
  global.__webcli_b64_to_bytes = base64ToBytes;

  // ── atob / btoa ────────────────────────────────────────────────────────────
  global.btoa = function btoa(str) {
    const s = String(str);
    const bytes = new Uint8Array(s.length);
    for (let i = 0; i < s.length; i++) {
      const c = s.charCodeAt(i);
      if (c > 255) throw new DOMException('The string to be encoded contains characters outside of the Latin1 range.', 'InvalidCharacterError');
      bytes[i] = c;
    }
    return bytesToBase64(bytes, false);
  };

  global.atob = function atob(str) {
    return bytesToLatin1(base64ToBytes(str));
  };

  // ── Buffer (true Uint8Array subclass supporting 3-arg ArrayBuffer ctor) ───
  class Buffer extends Uint8Array {
    constructor(arg, byteOffset, length) {
      if (arg instanceof ArrayBuffer) {
        if (length !== undefined) super(arg, byteOffset || 0, length);
        else if (byteOffset !== undefined) super(arg, byteOffset);
        else super(arg);
      } else if (typeof arg === 'number') {
        super(arg);
      } else if (typeof arg === 'string') {
        const bytes = encodeString(arg, typeof byteOffset === 'string' ? byteOffset : 'utf8');
        super(bytes);
      } else if (ArrayBuffer.isView(arg)) {
        super(new Uint8Array(arg.buffer, arg.byteOffset, arg.byteLength));
      } else if (Array.isArray(arg)) {
        super(arg);
      } else {
        super(0);
      }
    }

    static isBuffer(obj) {
      return obj instanceof Buffer;
    }

    static from(value, encodingOrOffset, length) {
      if (typeof value === 'string') {
        const bytes = encodeString(value, typeof encodingOrOffset === 'string' ? encodingOrOffset : 'utf8');
        const buf = new Buffer(bytes.length);
        buf.set(bytes);
        return buf;
      }
      if (value instanceof ArrayBuffer) {
        return new Buffer(value, encodingOrOffset, length);
      }
      if (ArrayBuffer.isView(value)) {
        const src = new Uint8Array(value.buffer, value.byteOffset, value.byteLength);
        const buf = new Buffer(src.length);
        buf.set(src);
        return buf;
      }
      if (value && typeof value === 'object' && value.type === 'Buffer' && Array.isArray(value.data)) {
        const buf = new Buffer(value.data.length);
        buf.set(value.data);
        return buf;
      }
      if (Array.isArray(value) || (value && typeof value.length === 'number')) {
        const buf = new Buffer(value.length);
        for (let i = 0; i < value.length; i++) buf[i] = value[i] & 0xff;
        return buf;
      }
      throw new TypeError('The first argument must be a string, Buffer, ArrayBuffer, or Array');
    }

    static alloc(size, fill, encoding) {
      const buf = new Buffer(size >>> 0);
      if (fill !== undefined) {
        if (typeof fill === 'number') {
          buf.fill(fill & 0xff);
        } else {
          const fillBytes = typeof fill === 'string' ? encodeString(fill, encoding || 'utf8') : Buffer.from(fill);
          if (fillBytes.length > 0) {
            for (let i = 0; i < buf.length; i++) buf[i] = fillBytes[i % fillBytes.length];
          }
        }
      }
      return buf;
    }

    static allocUnsafe(size) {
      return new Buffer(size >>> 0);
    }

    static concat(list, totalLength) {
      const arrays = list.map((item) => (item instanceof Uint8Array ? item : Buffer.from(item)));
      let len = totalLength;
      if (len === undefined) {
        len = 0;
        for (const arr of arrays) len += arr.length;
      }
      const out = new Buffer(len);
      let offset = 0;
      for (const arr of arrays) {
        if (offset >= len) break;
        const n = Math.min(arr.length, len - offset);
        out.set(arr.subarray(0, n), offset);
        offset += n;
      }
      return out;
    }

    static byteLength(str, encoding = 'utf8') {
      if (typeof str === 'string') return encodeString(str, encoding).length;
      if (ArrayBuffer.isView(str) || str instanceof ArrayBuffer) return str.byteLength;
      return encodeString(String(str), encoding).length;
    }

    static compare(a, b) {
      const len = Math.min(a.length, b.length);
      for (let i = 0; i < len; i++) {
        if (a[i] !== b[i]) return a[i] < b[i] ? -1 : 1;
      }
      return a.length === b.length ? 0 : a.length < b.length ? -1 : 1;
    }

    toString(encoding = 'utf8', start = 0, end = this.length) {
      const slice = start === 0 && end === this.length ? this : super.subarray(start, end);
      return decodeBytes(slice, encoding, false, false);
    }

    equals(other) {
      if (!(other instanceof Uint8Array)) throw new TypeError('Argument must be a Buffer or Uint8Array');
      if (this.length !== other.length) return false;
      for (let i = 0; i < this.length; i++) {
        if (this[i] !== other[i]) return false;
      }
      return true;
    }

    compare(other) {
      return Buffer.compare(this, other);
    }

    subarray(start, end) {
      const view = super.subarray(start, end);
      if (view instanceof Buffer) return view;
      return new Buffer(view.buffer, view.byteOffset, view.byteLength);
    }

    slice(start, end) {
      return this.subarray(start, end);
    }

    copy(target, targetStart = 0, sourceStart = 0, sourceEnd = this.length) {
      const slice = super.subarray(sourceStart, sourceEnd);
      const count = Math.min(slice.length, Math.max(0, target.length - targetStart));
      target.set(slice.subarray(0, count), targetStart);
      return count;
    }

    write(string, offset = 0, length = this.length - offset, encoding = 'utf8') {
      if (typeof offset === 'string') {
        encoding = offset;
        offset = 0;
        length = this.length;
      } else if (typeof length === 'string') {
        encoding = length;
        length = this.length - offset;
      }
      const bytes = encodeString(string, encoding);
      const n = Math.min(bytes.length, length, Math.max(0, this.length - offset));
      this.set(bytes.subarray(0, n), offset);
      return n;
    }

    readUInt16BE(offset = 0) {
      return (this[offset] << 8) | this[offset + 1];
    }
    readUInt16LE(offset = 0) {
      return this[offset] | (this[offset + 1] << 8);
    }
    readUInt32BE(offset = 0) {
      return ((this[offset] << 24) >>> 0) + ((this[offset + 1] << 16) | (this[offset + 2] << 8) | this[offset + 3]);
    }
    readUInt32LE(offset = 0) {
      return (this[offset] | (this[offset + 1] << 8) | (this[offset + 2] << 16)) + ((this[offset + 3] << 24) >>> 0);
    }
    writeUInt32BE(value, offset = 0) {
      this[offset] = (value >>> 24) & 0xff;
      this[offset + 1] = (value >>> 16) & 0xff;
      this[offset + 2] = (value >>> 8) & 0xff;
      this[offset + 3] = value & 0xff;
      return offset + 4;
    }
    writeUInt32LE(value, offset = 0) {
      this[offset] = value & 0xff;
      this[offset + 1] = (value >>> 8) & 0xff;
      this[offset + 2] = (value >>> 16) & 0xff;
      this[offset + 3] = (value >>> 24) & 0xff;
      return offset + 4;
    }
    toJSON() {
      return { type: 'Buffer', data: Array.from(this) };
    }
  }
  global.Buffer = Buffer;

  // ── TextEncoder / TextDecoder ──────────────────────────────────────────────
  class TextEncoder {
    constructor() {
      this.encoding = 'utf-8';
    }
    encode(input = '') {
      return utf8Encode(input);
    }
    encodeInto(source, destination) {
      const bytes = utf8Encode(source);
      const written = Math.min(bytes.length, destination.length);
      destination.set(bytes.subarray(0, written));
      return { read: source.length, written };
    }
  }
  class TextDecoder {
    constructor(label = 'utf-8', options = {}) {
      this.encoding = String(label || 'utf-8').trim().toLowerCase();
      this.fatal = !!options.fatal;
      this.ignoreBOM = !!options.ignoreBOM;
    }
    decode(input) {
      if (input === undefined || input === null) return '';
      let bytes;
      if (input instanceof ArrayBuffer) bytes = new Uint8Array(input);
      else if (ArrayBuffer.isView(input)) bytes = new Uint8Array(input.buffer, input.byteOffset, input.byteLength);
      else throw new TypeError('TextDecoder.decode expects an ArrayBuffer or ArrayBufferView');
      return decodeBytes(bytes, this.encoding, this.fatal, this.ignoreBOM);
    }
  }
  global.TextEncoder = TextEncoder;
  global.TextDecoder = TextDecoder;

  // ── Timers (with .unref() / .refresh() for Node compatibility) ─────────────
  let _nextTimerId = 1;
  const _activeTimers = new Map();

  function scheduleTimer(fn, delay, args, isInterval) {
    const id = _nextTimerId++;
    const ms = Math.max(0, Number(delay) || 0);
    const state = { cancelled: false, token: 0 };
    _activeTimers.set(id, state);

    const run = (tok) => {
      global.__webcli_sleep(ms).then(() => {
        if (state.cancelled || state.token !== tok) return;
        if (isInterval) {
          run(tok);
        } else {
          _activeTimers.delete(id);
        }
        try {
          if (typeof fn === 'function') fn(...args);
        } catch (err) {
          global.__webcli_log('error', `Timer callback error: ${err && err.stack ? err.stack : String(err)}`);
        }
      });
    };
    run(state.token);

    const handle = {
      _id: id,
      ref() { return this; },
      unref() { return this; },
      refresh() {
        if (!state.cancelled) {
          state.token += 1;
          run(state.token);
        }
        return this;
      },
      [Symbol.toPrimitive]() { return id; },
    };
    return handle;
  }

  global.setTimeout = function setTimeout(fn, delay = 0, ...args) {
    return scheduleTimer(fn, delay, args, false);
  };
  global.clearTimeout = function clearTimeout(handle) {
    const id = handle && typeof handle === 'object' ? handle._id : handle;
    const state = _activeTimers.get(id);
    if (state) {
      state.cancelled = true;
      _activeTimers.delete(id);
    }
  };
  global.setInterval = function setInterval(fn, delay = 0, ...args) {
    return scheduleTimer(fn, delay, args, true);
  };
  global.clearInterval = global.clearTimeout;
  if (typeof global.queueMicrotask !== 'function') {
    global.queueMicrotask = (fn) => Promise.resolve().then(fn);
  }

  // ── AbortSignal / AbortController ──────────────────────────────────────────
  class AbortSignal {
    constructor() {
      this.aborted = false;
      this.reason = undefined;
      this._listeners = [];
      this.onabort = null;
    }
    addEventListener(type, listener, options) {
      if (type !== 'abort' || typeof listener !== 'function') return;
      if (this.aborted) {
        listener.call(this, { type: 'abort', target: this });
        return;
      }
      this._listeners.push({ listener, once: !!(options && options.once) });
    }
    removeEventListener(type, listener) {
      if (type !== 'abort') return;
      this._listeners = this._listeners.filter((x) => x.listener !== listener);
    }
    throwIfAborted() {
      if (this.aborted) throw this.reason;
    }
    _fireAbort(reason) {
      if (this.aborted) return;
      this.aborted = true;
      this.reason = reason !== undefined ? reason : new DOMException('The operation was aborted.', 'AbortError');
      const evt = { type: 'abort', target: this };
      if (typeof this.onabort === 'function') {
        try { this.onabort(evt); } catch (_) {}
      }
      const list = this._listeners.slice();
      this._listeners = [];
      for (const entry of list) {
        try { entry.listener.call(this, evt); } catch (_) {}
      }
    }
    static abort(reason) {
      const sig = new AbortSignal();
      sig._fireAbort(reason);
      return sig;
    }
    static timeout(ms) {
      const sig = new AbortSignal();
      sig._timeoutMs = Math.max(0, Number(ms) || 0);
      const t = global.setTimeout(() => {
        sig._fireAbort(new DOMException(`The operation timed out after ${sig._timeoutMs}ms.`, 'TimeoutError'));
      }, sig._timeoutMs);
      sig._timer = t;
      return sig;
    }
    static any(signals) {
      const out = new AbortSignal();
      for (const s of signals || []) {
        if (!s) continue;
        if (s.aborted) {
          out._fireAbort(s.reason);
          return out;
        }
        s.addEventListener('abort', () => out._fireAbort(s.reason), { once: true });
      }
      return out;
    }
  }
  class AbortController {
    constructor() {
      this.signal = new AbortSignal();
    }
    abort(reason) {
      this.signal._fireAbort(reason);
    }
  }
  global.AbortSignal = AbortSignal;
  global.AbortController = AbortController;

  // ── URLSearchParams / URL ──────────────────────────────────────────────────
  function decodeQueryPart(s) {
    return decodeURIComponent(String(s).replace(/\+/g, ' '));
  }
  function encodeQueryPart(s) {
    return encodeURIComponent(String(s))
      .replace(/%20/g, '+')
      .replace(/[!'()*~]/g, (c) => '%' + c.charCodeAt(0).toString(16).toUpperCase());
  }

  class URLSearchParams {
    constructor(init = '') {
      this._entries = [];
      this._onChange = null;
      if (init instanceof URLSearchParams) {
        for (const [k, v] of init._entries) this._entries.push([k, v]);
      } else if (typeof init === 'string') {
        const s = init.startsWith('?') ? init.slice(1) : init;
        if (s) {
          for (const part of s.split('&')) {
            if (!part) continue;
            const eq = part.indexOf('=');
            const rawK = eq >= 0 ? part.slice(0, eq) : part;
            const rawV = eq >= 0 ? part.slice(eq + 1) : '';
            try { this._entries.push([decodeQueryPart(rawK), decodeQueryPart(rawV)]); }
            catch (_) { this._entries.push([rawK, rawV]); }
          }
        }
      } else if (Array.isArray(init)) {
        for (const pair of init) {
          if (pair && pair.length >= 2) this._entries.push([String(pair[0]), String(pair[1])]);
        }
      } else if (init && typeof init === 'object') {
        for (const [k, v] of Object.entries(init)) {
          this._entries.push([String(k), String(v)]);
        }
      }
    }
    _notify() { if (this._onChange) this._onChange(); }
    append(name, value) {
      this._entries.push([String(name), String(value)]);
      this._notify();
    }
    delete(name) {
      const key = String(name);
      this._entries = this._entries.filter(([k]) => k !== key);
      this._notify();
    }
    get(name) {
      const key = String(name);
      for (const [k, v] of this._entries) if (k === key) return v;
      return null;
    }
    getAll(name) {
      const key = String(name);
      return this._entries.filter(([k]) => k === key).map(([, v]) => v);
    }
    has(name) {
      const key = String(name);
      return this._entries.some(([k]) => k === key);
    }
    set(name, value) {
      const key = String(name);
      const val = String(value);
      let found = false;
      const next = [];
      for (const [k, v] of this._entries) {
        if (k === key) {
          if (!found) {
            next.push([key, val]);
            found = true;
          }
        } else {
          next.push([k, v]);
        }
      }
      if (!found) next.push([key, val]);
      this._entries = next;
      this._notify();
    }
    sort() {
      this._entries.sort((a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0));
      this._notify();
    }
    get size() { return this._entries.length; }
    entries() { return this._entries.map(([k, v]) => [k, v])[Symbol.iterator](); }
    keys() { return this._entries.map(([k]) => k)[Symbol.iterator](); }
    values() { return this._entries.map(([, v]) => v)[Symbol.iterator](); }
    forEach(cb, thisArg) {
      for (const [k, v] of this._entries) cb.call(thisArg, v, k, this);
    }
    [Symbol.iterator]() { return this.entries(); }
    toString() {
      return this._entries.map(([k, v]) => `${encodeQueryPart(k)}=${encodeQueryPart(v)}`).join('&');
    }
  }

  class URL {
    constructor(input, base) {
      const parsed = JSON.parse(global.__webcli_parse_url(String(input), base === undefined ? '' : String(base)));
      if (!parsed.ok) throw new TypeError(parsed.error || `Invalid URL: ${input}`);
      this._protocol = parsed.protocol;
      this._username = parsed.username;
      this._password = parsed.password;
      this._hostname = parsed.hostname;
      this._port = parsed.port;
      this._pathname = parsed.pathname;
      this._search = parsed.search;
      this._hash = parsed.hash;
      this._origin = parsed.origin;
      this._searchParams = new URLSearchParams(this._search);
      this._searchParams._onChange = () => {
        const s = this._searchParams.toString();
        this._search = s ? `?${s}` : '';
      };
    }
    static canParse(input, base) {
      try {
        const parsed = JSON.parse(global.__webcli_parse_url(String(input), base === undefined ? '' : String(base)));
        return !!parsed.ok;
      } catch (_) {
        return false;
      }
    }
    static parse(input, base) {
      try { return new URL(input, base); } catch (_) { return null; }
    }
    get protocol() { return this._protocol; }
    set protocol(v) { this._reparse({ protocol: String(v) }); }
    get username() { return this._username; }
    set username(v) { this._username = String(v); }
    get password() { return this._password; }
    set password(v) { this._password = String(v); }
    get hostname() { return this._hostname; }
    set hostname(v) { this._hostname = String(v); }
    get port() { return this._port; }
    set port(v) { this._port = String(v); }
    get host() { return this._port ? `${this._hostname}:${this._port}` : this._hostname; }
    set host(v) {
      const s = String(v);
      const idx = s.lastIndexOf(':');
      if (idx >= 0 && !s.endsWith(']')) {
        this._hostname = s.slice(0, idx);
        this._port = s.slice(idx + 1);
      } else {
        this._hostname = s;
        this._port = '';
      }
    }
    get origin() {
      if (this._protocol === 'http:' || this._protocol === 'https:' || this._protocol === 'ws:' || this._protocol === 'wss:') {
        return `${this._protocol}//${this.host}`;
      }
      return this._origin || 'null';
    }
    get pathname() { return this._pathname; }
    set pathname(v) { this._pathname = String(v).startsWith('/') ? String(v) : '/' + String(v); }
    get search() { return this._search; }
    set search(v) {
      const s = String(v || '');
      this._search = s ? (s.startsWith('?') ? s : `?${s}`) : '';
      const sp = new URLSearchParams(this._search);
      this._searchParams._entries = sp._entries;
    }
    get searchParams() { return this._searchParams; }
    get hash() { return this._hash; }
    set hash(v) {
      const s = String(v || '');
      this._hash = s ? (s.startsWith('#') ? s : `#${s}`) : '';
    }
    get href() {
      const auth = this._username
        ? (this._password ? `${this._username}:${this._password}@` : `${this._username}@`)
        : '';
      const authority = this._hostname || this._protocol === 'file:' ? `//${auth}${this.host}` : '';
      return `${this._protocol}${authority}${this._pathname}${this._search}${this._hash}`;
    }
    set href(v) {
      const next = new URL(String(v));
      this._protocol = next._protocol;
      this._username = next._username;
      this._password = next._password;
      this._hostname = next._hostname;
      this._port = next._port;
      this._pathname = next._pathname;
      this._search = next._search;
      this._hash = next._hash;
      this._origin = next._origin;
      this._searchParams._entries = next._searchParams._entries;
    }
    _reparse(patch) {
      if (patch.protocol) this._protocol = patch.protocol.endsWith(':') ? patch.protocol : `${patch.protocol}:`;
    }
    toString() { return this.href; }
    toJSON() { return this.href; }
  }
  global.URL = URL;
  global.URLSearchParams = URLSearchParams;

  // ── Blob / File / FormData ─────────────────────────────────────────────────
  class Blob {
    constructor(parts = [], options = {}) {
      const chunks = [];
      let total = 0;
      for (const p of parts || []) {
        let bytes;
        if (p instanceof Blob) bytes = p._bytes;
        else if (p instanceof ArrayBuffer) bytes = new Uint8Array(p);
        else if (ArrayBuffer.isView(p)) bytes = new Uint8Array(p.buffer, p.byteOffset, p.byteLength);
        else bytes = utf8Encode(String(p));
        chunks.push(bytes);
        total += bytes.length;
      }
      const merged = new Uint8Array(total);
      let off = 0;
      for (const c of chunks) { merged.set(c, off); off += c.length; }
      this._bytes = merged;
      this.type = String(options?.type || '').toLowerCase();
    }
    get size() { return this._bytes.length; }
    async arrayBuffer() { return this._bytes.slice().buffer; }
    async bytes() { return this._bytes.slice(); }
    async text() { return decodeBytes(this._bytes, 'utf-8', false, false); }
    slice(start = 0, end = this.size, contentType = '') {
      return new Blob([this._bytes.slice(start, end)], { type: contentType });
    }
  }
  class File extends Blob {
    constructor(parts, name, options = {}) {
      super(parts, options);
      this.name = String(name);
      this.lastModified = options.lastModified ?? Date.now();
    }
  }
  class FormData {
    constructor() { this._entries = []; }
    append(name, value, filename) {
      const k = String(name);
      if (value instanceof Blob) {
        const fname = filename !== undefined ? String(filename) : (value instanceof File ? value.name : 'blob');
        this._entries.push([k, value, fname]);
      } else {
        this._entries.push([k, String(value), undefined]);
      }
    }
    set(name, value, filename) {
      const k = String(name);
      this.delete(k);
      this.append(k, value, filename);
    }
    delete(name) {
      const k = String(name);
      this._entries = this._entries.filter(([ek]) => ek !== k);
    }
    get(name) {
      const k = String(name);
      const found = this._entries.find(([ek]) => ek === k);
      return found ? found[1] : null;
    }
    getAll(name) {
      const k = String(name);
      return this._entries.filter(([ek]) => ek === k).map(([, v]) => v);
    }
    has(name) {
      const k = String(name);
      return this._entries.some(([ek]) => ek === k);
    }
    entries() { return this._entries.map(([k, v]) => [k, v])[Symbol.iterator](); }
    keys() { return this._entries.map(([k]) => k)[Symbol.iterator](); }
    values() { return this._entries.map(([, v]) => v)[Symbol.iterator](); }
    forEach(cb, thisArg) { for (const [k, v] of this._entries) cb.call(thisArg, v, k, this); }
    [Symbol.iterator]() { return this.entries(); }
  }
  global.Blob = Blob;
  global.File = File;
  global.FormData = FormData;

  // ── Headers / Request / Response / fetch ───────────────────────────────────
  class Headers {
    constructor(init) {
      this._list = [];
      if (init instanceof Headers) {
        for (const [k, v] of init._list) this._list.push([k, v]);
      } else if (Array.isArray(init)) {
        for (const pair of init) {
          if (pair && pair.length >= 2) this.append(pair[0], pair[1]);
        }
      } else if (init && typeof init === 'object') {
        for (const [k, v] of Object.entries(init)) {
          if (v !== undefined) this.append(k, v);
        }
      }
    }
    append(name, value) {
      this._list.push([String(name).toLowerCase(), String(value)]);
    }
    set(name, value) {
      const key = String(name).toLowerCase();
      const val = String(value);
      this._list = this._list.filter(([k]) => k !== key);
      this._list.push([key, val]);
    }
    delete(name) {
      const key = String(name).toLowerCase();
      this._list = this._list.filter(([k]) => k !== key);
    }
    has(name) {
      const key = String(name).toLowerCase();
      return this._list.some(([k]) => k === key);
    }
    get(name) {
      const key = String(name).toLowerCase();
      const vals = this._list.filter(([k]) => k === key).map(([, v]) => v);
      return vals.length ? vals.join(', ') : null;
    }
    getSetCookie() {
      return this._list.filter(([k]) => k === 'set-cookie').map(([, v]) => v);
    }
    entries() {
      const merged = new Map();
      const setCookies = [];
      for (const [k, v] of this._list) {
        if (k === 'set-cookie') {
          setCookies.push([k, v]);
        } else {
          merged.set(k, merged.has(k) ? `${merged.get(k)}, ${v}` : v);
        }
      }
      return [...merged.entries(), ...setCookies][Symbol.iterator]();
    }
    keys() { return Array.from(this.entries(), ([k]) => k)[Symbol.iterator](); }
    values() { return Array.from(this.entries(), ([, v]) => v)[Symbol.iterator](); }
    forEach(cb, thisArg) {
      for (const [k, v] of this.entries()) cb.call(thisArg, v, k, this);
    }
    [Symbol.iterator]() { return this.entries(); }
  }

  class Request {
    constructor(input, init = {}) {
      if (input instanceof Request) {
        this.url = input.url;
        this.method = (init.method || input.method || 'GET').toUpperCase();
        this.headers = new Headers(init.headers !== undefined ? init.headers : input.headers);
        this.body = init.body !== undefined ? init.body : input.body;
        this.redirect = init.redirect || input.redirect || 'follow';
        this.signal = init.signal || input.signal || null;
      } else {
        this.url = String(input instanceof URL ? input.href : input);
        this.method = (init.method || 'GET').toUpperCase();
        this.headers = new Headers(init.headers);
        this.body = init.body !== undefined ? init.body : null;
        this.redirect = init.redirect || 'follow';
        this.signal = init.signal || null;
      }
    }
    clone() {
      return new Request(this);
    }
  }

  class Response {
    constructor(body = null, init = {}) {
      this.status = init.status !== undefined ? Number(init.status) : 200;
      this.statusText = init.statusText !== undefined ? String(init.statusText) : '';
      this.ok = this.status >= 200 && this.status < 300;
      this.url = init.url || '';
      this.redirected = !!init.redirected;
      this.type = init.type || 'default';
      this.headers = new Headers(init.headers);
      this.bodyUsed = false;

      if (body === null || body === undefined) {
        this._bytes = new Uint8Array(0);
      } else if (body instanceof Uint8Array) {
        this._bytes = body;
      } else if (body instanceof ArrayBuffer) {
        this._bytes = new Uint8Array(body);
      } else if (body instanceof Blob) {
        this._bytes = body._bytes;
      } else {
        this._bytes = utf8Encode(String(body));
      }

      const self = this;
      this.body = {
        locked: false,
        async cancel() {
          self.bodyUsed = true;
          return undefined;
        },
        getReader() {
          let done = false;
          return {
            async read() {
              if (done || self.bodyUsed) return { done: true, value: undefined };
              done = true;
              self.bodyUsed = true;
              if (self._bytes.length === 0) return { done: true, value: undefined };
              return { done: false, value: self._bytes.slice() };
            },
            releaseLock() {},
            async cancel() { done = true; self.bodyUsed = true; },
          };
        },
        async *[Symbol.asyncIterator]() {
          if (!self.bodyUsed && self._bytes.length > 0) {
            self.bodyUsed = true;
            yield self._bytes.slice();
          }
        },
      };
    }
    _consumeBytes() {
      if (this.bodyUsed) throw new TypeError('Body has already been consumed');
      this.bodyUsed = true;
      return this._bytes;
    }
    async arrayBuffer() {
      return this._consumeBytes().slice().buffer;
    }
    async bytes() {
      return this._consumeBytes().slice();
    }
    async text() {
      return decodeBytes(this._consumeBytes(), 'utf-8', false, false);
    }
    async json() {
      return JSON.parse(await this.text());
    }
    async blob() {
      return new Blob([this._consumeBytes().slice()], { type: this.headers.get('content-type') || '' });
    }
    clone() {
      if (this.bodyUsed) throw new TypeError('Response body is already used');
      return new Response(this._bytes.slice(), {
        status: this.status,
        statusText: this.statusText,
        headers: this.headers,
        url: this.url,
        redirected: this.redirected,
        type: this.type,
      });
    }
    static json(data, init = {}) {
      const headers = new Headers(init.headers);
      if (!headers.has('content-type')) headers.set('content-type', 'application/json');
      return new Response(JSON.stringify(data), { ...init, headers });
    }
    static redirect(url, status = 302) {
      return new Response(null, { status, headers: { location: String(url) } });
    }
    static error() {
      return new Response(null, { status: 0, type: 'error' });
    }
  }

  global.Headers = Headers;
  global.Request = Request;
  global.Response = Response;

  global.fetch = async function fetch(input, init = {}) {
    const req = input instanceof Request && Object.keys(init).length === 0
      ? input
      : new Request(input, init);
    const signal = req.signal;
    if (signal && signal.aborted) {
      throw signal.reason || new DOMException('The operation was aborted.', 'AbortError');
    }

    const headersList = req.headers._list.slice();
    const payload = {
      url: req.url,
      method: req.method,
      headers: headersList,
      redirect: req.redirect || 'follow',
      timeoutMs: signal && typeof signal._timeoutMs === 'number' ? signal._timeoutMs : undefined,
    };

    const body = req.body;
    if (body !== null && body !== undefined) {
      if (body instanceof FormData) {
        // Strip manual content-type so reqwest sets multipart boundary
        payload.headers = payload.headers.filter(([k]) => k !== 'content-type');
        payload.multipart = body._entries.map(([name, val, filename]) => {
          if (val instanceof Blob) {
            return {
              name,
              bytesBase64: bytesToBase64(val._bytes, false),
              filename: filename || 'blob',
              contentType: val.type || undefined,
            };
          }
          return { name, value: String(val) };
        });
      } else if (body instanceof URLSearchParams) {
        if (!req.headers.has('content-type')) {
          payload.headers.push(['content-type', 'application/x-www-form-urlencoded;charset=UTF-8']);
        }
        payload.bodyBase64 = bytesToBase64(utf8Encode(body.toString()), false);
      } else if (body instanceof Blob) {
        if (!req.headers.has('content-type') && body.type) {
          payload.headers.push(['content-type', body.type]);
        }
        payload.bodyBase64 = bytesToBase64(body._bytes, false);
      } else if (body instanceof ArrayBuffer) {
        payload.bodyBase64 = bytesToBase64(new Uint8Array(body), false);
      } else if (ArrayBuffer.isView(body)) {
        payload.bodyBase64 = bytesToBase64(new Uint8Array(body.buffer, body.byteOffset, body.byteLength), false);
      } else {
        payload.bodyBase64 = bytesToBase64(utf8Encode(String(body)), false);
      }
    }

    const fetchPromise = global.__webcli_fetch(JSON.stringify(payload)).then((raw) => {
      const res = JSON.parse(raw);
      if (!res.ok) {
        if (res.errorName === 'TimeoutError') throw new DOMException(res.error || 'Timeout', 'TimeoutError');
        throw new TypeError(res.error || 'fetch failed');
      }
      const bytes = res.bodyBase64 ? base64ToBytes(res.bodyBase64) : new Uint8Array(0);
      return new Response(bytes, {
        status: res.status,
        statusText: res.statusText,
        headers: res.headers || [],
        url: res.url || req.url,
        redirected: !!res.redirected,
      });
    });

    if (!signal) return fetchPromise;

    return await new Promise((resolve, reject) => {
      const onAbort = () => reject(signal.reason || new DOMException('The operation was aborted.', 'AbortError'));
      if (signal.aborted) { onAbort(); return; }
      signal.addEventListener('abort', onAbort, { once: true });
      fetchPromise.then(
        (r) => { signal.removeEventListener('abort', onAbort); resolve(r); },
        (e) => { signal.removeEventListener('abort', onAbort); reject(e); }
      );
    });
  };

  // ── Web Crypto global ──────────────────────────────────────────────────────
  global.crypto = {
    randomUUID() {
      return global.__webcli_crypto_uuid();
    },
    getRandomValues(typedArray) {
      if (!ArrayBuffer.isView(typedArray)) throw new TypeError('Argument must be a TypedArray');
      const b64 = global.__webcli_crypto_random_bytes(typedArray.byteLength);
      const bytes = base64ToBytes(b64);
      const target = new Uint8Array(typedArray.buffer, typedArray.byteOffset, typedArray.byteLength);
      target.set(bytes);
      return typedArray;
    },
    subtle: {
      async digest(algorithm, data) {
        const algo = typeof algorithm === 'string' ? algorithm : algorithm?.name;
        let bytes;
        if (data instanceof ArrayBuffer) bytes = new Uint8Array(data);
        else if (ArrayBuffer.isView(data)) bytes = new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
        else throw new TypeError('crypto.subtle.digest data must be BufferSource');
        const res = JSON.parse(global.__webcli_crypto_hash(String(algo), bytesToBase64(bytes, false)));
        if (!res.ok) throw new DOMException(res.error || 'Digest failed', 'NotSupportedError');
        return base64ToBytes(res.base64).buffer;
      },
    },
  };

  // ── Intl.DateTimeFormat, Date.prototype.toLocale*, String.prototype.localeCompare ─
  function normalizeLocale(locales) {
    if (Array.isArray(locales)) return locales.length ? String(locales[0]) : 'en-US';
    if (typeof locales === 'string' && locales.trim()) return locales;
    return 'en-US';
  }

  class DateTimeFormat {
    constructor(locales, options = {}) {
      this._locale = normalizeLocale(locales);
      this._options = options ? { ...options } : {};
      // Validate timezone eagerly if specified (module top-level safe)
      if (!this._options.timeZone) {
        this._options.timeZone = global.__webcli_intl_default_tz();
      }
      this._payloadOptions = { ...this._options, locale: this._locale };
    }
    _run(date) {
      const ms = date === undefined ? Date.now() : (date instanceof Date ? date.getTime() : Number(date));
      const res = JSON.parse(global.__webcli_intl_format(ms, JSON.stringify(this._payloadOptions)));
      if (!res.ok) throw new RangeError(res.error || 'Invalid date/time format');
      return res;
    }
    format(date) {
      return this._run(date).formatted;
    }
    formatToParts(date) {
      return this._run(date).parts;
    }
    resolvedOptions() {
      return {
        locale: this._locale,
        timeZone: this._options.timeZone || global.__webcli_intl_default_tz(),
        ...(this._options.year ? { year: this._options.year } : {}),
        ...(this._options.month ? { month: this._options.month } : {}),
        ...(this._options.day ? { day: this._options.day } : {}),
        ...(this._options.hour ? { hour: this._options.hour } : {}),
        ...(this._options.minute ? { minute: this._options.minute } : {}),
        ...(this._options.second ? { second: this._options.second } : {}),
        ...(this._options.hour12 !== undefined ? { hour12: this._options.hour12 } : {}),
      };
    }
  }

  global.Intl = global.Intl || {};
  global.Intl.DateTimeFormat = DateTimeFormat;
  if (!global.Intl.NumberFormat) {
    global.Intl.NumberFormat = class NumberFormat {
      constructor(locales, options = {}) { this._locale = normalizeLocale(locales); this._options = options; }
      format(n) { return String(n); }
      resolvedOptions() { return { locale: this._locale, ...this._options }; }
    };
  }
  if (!global.Intl.Collator) {
    global.Intl.Collator = class Collator {
      constructor(locales, options = {}) { this._locale = normalizeLocale(locales); this._options = options || {}; }
      compare(a, b) { return String(a).localeCompare(String(b), this._locale, this._options); }
    };
  }

  Date.prototype.toLocaleString = function toLocaleString(locales, options) {
    const opts = options && Object.keys(options).length > 0
      ? options
      : { year: 'numeric', month: 'numeric', day: 'numeric', hour: '2-digit', minute: '2-digit', second: '2-digit' };
    return new DateTimeFormat(locales, opts).format(this);
  };
  Date.prototype.toLocaleDateString = function toLocaleDateString(locales, options) {
    const opts = options && Object.keys(options).length > 0
      ? options
      : { year: 'numeric', month: 'numeric', day: 'numeric' };
    return new DateTimeFormat(locales, opts).format(this);
  };
  Date.prototype.toLocaleTimeString = function toLocaleTimeString(locales, options) {
    const opts = options && Object.keys(options).length > 0
      ? options
      : { hour: '2-digit', minute: '2-digit', second: '2-digit' };
    return new DateTimeFormat(locales, opts).format(this);
  };

  String.prototype.localeCompare = function localeCompare(compareString, _locales, options) {
    const numeric = !!(options && options.numeric);
    const caseInsensitive = !!(options && (options.sensitivity === 'base' || options.sensitivity === 'accent'));
    return global.__webcli_locale_compare(String(this), String(compareString), numeric, caseInsensitive);
  };

  // ── process & console & performance ────────────────────────────────────────
  const envObj = JSON.parse(global.__webcli_get_env());
  const procInfo = JSON.parse(global.__webcli_get_process_info());
  const _startTime = Date.now();

  global.process = {
    env: envObj,
    platform: procInfo.platform,
    arch: procInfo.arch,
    pid: procInfo.pid,
    version: 'v22.0.0',
    versions: { node: '22.0.0' },
    argv: ['webcli'],
    cwd() { return global.__webcli_cwd(); },
    nextTick(fn, ...args) { Promise.resolve().then(() => fn(...args)); },
    stdout: {
      isTTY: false,
      write(chunk) {
        global.__webcli_log('info', String(chunk));
        return true;
      },
    },
    stderr: {
      isTTY: false,
      write(chunk) {
        global.__webcli_log('debug', String(chunk));
        return true;
      },
    },
    exit(code) {
      throw new Error(`process.exit(${code ?? 0}) is not supported in embedded runtime`);
    },
    hrtime: Object.assign(
      function hrtime(prev) {
        const ms = Date.now() - _startTime;
        const sec = Math.floor(ms / 1000);
        const ns = (ms % 1000) * 1e6;
        if (!prev) return [sec, ns];
        let ds = sec - prev[0];
        let dn = ns - prev[1];
        if (dn < 0) { ds -= 1; dn += 1e9; }
        return [ds, dn];
      },
      { bigint() { return BigInt(Date.now() - _startTime) * 1000000n; } }
    ),
  };

  function fmtArgs(args) {
    return args.map((a) => {
      if (typeof a === 'string') return a;
      if (a instanceof Error) return a.stack || a.message;
      try { return JSON.stringify(a); } catch (_) { return String(a); }
    }).join(' ');
  }

  global.console = {
    log(...args) { global.__webcli_log('info', fmtArgs(args)); },
    info(...args) { global.__webcli_log('info', fmtArgs(args)); },
    warn(...args) { global.__webcli_log('warn', fmtArgs(args)); },
    error(...args) { global.__webcli_log('error', fmtArgs(args)); },
    debug(...args) { global.__webcli_log('debug', fmtArgs(args)); },
  };

  global.performance = global.performance || {
    now() { return Date.now() - _startTime; },
  };

  if (typeof global.structuredClone !== 'function') {
    global.structuredClone = function structuredClone(val) {
      if (val === null || typeof val !== 'object') return val;
      if (val instanceof Date) return new Date(val.getTime());
      if (val instanceof RegExp) return new RegExp(val.source, val.flags);
      if (val instanceof Uint8Array) return new Uint8Array(val);
      return JSON.parse(JSON.stringify(val));
    };
  }
})(globalThis);

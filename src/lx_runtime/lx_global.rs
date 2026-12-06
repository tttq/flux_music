//! JavaScript prelude that emulates the LX Music 2.0 host environment.
//!
//! The prelude is evaluated inside a fresh QuickJS context before every source
//! operation. It exposes `globalThis.lx` with `on`, `send`, `request`, `utils`,
//! `env` and `currentScriptInfo`, plus a small CommonJS-ish `Buffer` shim.
//! All network access is routed through the Rust host function `__lx_http`.

pub const LX_PRELUDE: &str = r#"
(function () {
  'use strict';

  var EVENT_NAMES = {
    request: 'request',
    inited: 'inited',
    error: 'error',
    updateAlert: 'updateAlert'
  };

  var handlers = {};
  // LX treats an `inited` event without an explicit status as success; many
  // public scripts only send `{ sources }`.
  var inited = { status: true, sources: {}, qualitys: {}, message: '' };
  var initResolved = false;
  var resolveInit = null;
  var initPromise = new Promise(function (resolve) { resolveInit = resolve; });

  function on(name, handler) {
    if (typeof handler !== 'function') return function () {};
    if (!handlers[name]) handlers[name] = [];
    handlers[name].push(handler);
    return function () {
      var list = handlers[name] || [];
      var index = list.indexOf(handler);
      if (index >= 0) list.splice(index, 1);
    };
  }

  function send(name, data) {
    if (name === EVENT_NAMES.inited) {
      if (data && typeof data === 'object') {
        if (data.status !== undefined) inited.status = !!data.status;
        if (data.sources) inited.sources = data.sources;
        if (data.qualitys) inited.qualitys = data.qualitys;
        if (data.message) inited.message = String(data.message);
      }
      if (!initResolved) {
        initResolved = true;
        resolveInit(inited);
      }
      return;
    }
    var list = handlers[name] || [];
    for (var i = 0; i < list.length; i++) {
      try { list[i](data); } catch (error) { /* ignored, LX does the same */ }
    }
  }

  var B64 = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/';

  function b64encode(bytes) {
    var out = '';
    for (var i = 0; i < bytes.length; i += 3) {
      var a = bytes[i] & 255;
      var b = (i + 1 < bytes.length) ? (bytes[i + 1] & 255) : 0;
      var c = (i + 2 < bytes.length) ? (bytes[i + 2] & 255) : 0;
      out += B64.charAt(a >> 2);
      out += B64.charAt(((a & 3) << 4) | (b >> 4));
      out += (i + 1 < bytes.length) ? B64.charAt(((b & 15) << 2) | (c >> 6)) : '=';
      out += (i + 2 < bytes.length) ? B64.charAt(c & 63) : '=';
    }
    return out;
  }

  function b64decode(text) {
    var str = String(text).replace(/[-_]/g, function (ch) { return ch === '-' ? '+' : '/'; })
      .replace(/[^A-Za-z0-9+/=]/g, '');
    var out = [];
    var i = 0;
    while (i < str.length) {
      var e1 = B64.indexOf(str.charAt(i++));
      var e2 = B64.indexOf(str.charAt(i++));
      var c3 = str.charAt(i++);
      var c4 = str.charAt(i++);
      var e3 = c3 === '=' ? -1 : B64.indexOf(c3);
      var e4 = c4 === '=' ? -1 : B64.indexOf(c4);
      if (e1 < 0 || e2 < 0) break;
      out.push(((e1 << 2) | (e2 >> 4)) & 255);
      if (e3 >= 0) out.push(((e2 << 4) | (e3 >> 2)) & 255);
      if (e4 >= 0) out.push(((e3 << 6) | e4) & 255);
    }
    return out;
  }

  function utf8Bytes(text) {
    return unescape(encodeURIComponent(String(text))).split('').map(function (ch) {
      return ch.charCodeAt(0) & 255;
    });
  }

  function binaryString(bytes) {
    var out = '';
    for (var i = 0; i < bytes.length; i += 4096) {
      out += String.fromCharCode.apply(null, bytes.slice(i, i + 4096));
    }
    return out;
  }

  function utf8Decode(bytes) {
    try {
      return decodeURIComponent(escape(binaryString(bytes)));
    } catch (error) {
      return binaryString(bytes);
    }
  }

  function hexEncode(bytes) {
    var out = '';
    for (var i = 0; i < bytes.length; i++) {
      var value = bytes[i] & 255;
      out += (value < 16 ? '0' : '') + value.toString(16);
    }
    return out;
  }

  function hexDecode(text) {
    var clean = String(text).replace(/[^0-9a-fA-F]/g, '');
    var out = [];
    for (var i = 0; i + 1 < clean.length; i += 2) {
      out.push(parseInt(clean.substr(i, 2), 16));
    }
    return out;
  }

  class LxBuffer extends Uint8Array {
    constructor(value) {
      if (typeof value === 'number') {
        super(value);
      } else if (value instanceof Uint8Array) {
        super(value);
      } else if (Array.isArray(value)) {
        super(value);
      } else {
        super(0);
      }
    }

    static from(data, encoding) {
      if (data instanceof Uint8Array) return new LxBuffer(data);
      if (typeof data === 'string') {
        var enc = (encoding || 'utf8').toLowerCase();
        if (enc === 'base64') return new LxBuffer(b64decode(data));
        if (enc === 'hex') return new LxBuffer(hexDecode(data));
        if (enc === 'latin1' || enc === 'binary' || enc === 'ascii') {
          return new LxBuffer(data.split('').map(function (ch) { return ch.charCodeAt(0) & 255; }));
        }
        return new LxBuffer(utf8Bytes(data));
      }
      if (data && typeof data.length === 'number') {
        return new LxBuffer(Array.prototype.slice.call(data));
      }
      return new LxBuffer(0);
    }

    static alloc(size) {
      return new LxBuffer(size | 0);
    }

    static concat(list) {
      var arrays = list || [];
      var total = 0;
      for (var i = 0; i < arrays.length; i++) total += arrays[i].length || 0;
      var out = new LxBuffer(total);
      var offset = 0;
      for (var j = 0; j < arrays.length; j++) {
        out.set(arrays[j], offset);
        offset += arrays[j].length || 0;
      }
      return out;
    }

    static isBuffer(value) {
      return value instanceof LxBuffer;
    }

    toString(encoding, start, end) {
      var bytes = Array.prototype.slice.call(
        this,
        start === undefined ? 0 : start,
        end === undefined ? this.length : end
      );
      var enc = (encoding || 'utf8').toLowerCase();
      if (enc === 'base64') return b64encode(bytes);
      if (enc === 'hex') return hexEncode(bytes);
      if (enc === 'latin1' || enc === 'binary' || enc === 'ascii') return binaryString(bytes);
      return utf8Decode(bytes);
    }

    toJSON() {
      return { type: 'Buffer', data: Array.prototype.slice.call(this) };
    }
  }

  function doRequest(url, options, callback) {
    try {
      var payload = JSON.stringify({ url: String(url), options: options || {} });
      var raw = __lx_http(payload);
      var response = JSON.parse(raw);
      if (response.error) {
        callback(new Error(response.error), null);
        return;
      }
      var body = response.body || '';
      callback(null, {
        statusCode: response.statusCode || 0,
        statusMessage: response.statusMessage || '',
        headers: response.headers || {},
        bytes: response.bytes || 0,
        raw: body,
        body: body
      });
    } catch (error) {
      callback(error, null);
    }
  }

  function request(url, options, callback) {
    if (typeof options === 'function') {
      callback = options;
      options = {};
    }
    if (typeof callback === 'function') {
      doRequest(url, options || {}, callback);
      return;
    }
    return new Promise(function (resolve, reject) {
      doRequest(url, options || {}, function (error, response) {
        if (error) reject(error); else resolve(response);
      });
    });
  }

  var utils = {
    buffer: {
      from: function (data, encoding) { return LxBuffer.from(data, encoding); },
      bufToString: function (buffer, encoding) { return LxBuffer.from(buffer).toString(encoding || 'utf8'); }
    },
    crypto: {
      md5: function (text) { return __lx_md5(String(text)); },
      randomBytes: function (size) { return LxBuffer.from(__lx_random(size | 0), 'base64'); },
      aesEncrypt: function () { throw new Error('lx.utils.crypto.aesEncrypt is not supported by this host'); },
      rsaEncrypt: function () { throw new Error('lx.utils.crypto.rsaEncrypt is not supported by this host'); }
    },
    zlib: {
      inflate: function () { throw new Error('lx.utils.zlib.inflate is not supported by this host'); },
      deflate: function () { throw new Error('lx.utils.zlib.deflate is not supported by this host'); }
    }
  };

  globalThis.Buffer = LxBuffer;

  // QuickJS has no host event loop, but LX scripts rely on setTimeout for
  // HTTP racing and retry delays. Keep a real timer queue; the Rust side
  // drains due timers while waiting for the script promise to settle.
  var timerSeq = 0;
  var timers = {};
  function scheduleTimer(handler, delay, args) {
    if (typeof handler !== 'function') return 0;
    var id = ++timerSeq;
    var wait = Number(delay);
    if (!isFinite(wait) || wait < 0) wait = 0;
    timers[id] = {
      due: Date.now() + wait,
      handler: handler,
      args: args || []
    };
    return id;
  }
  globalThis.setTimeout = function (handler, delay) {
    return scheduleTimer(handler, delay, Array.prototype.slice.call(arguments, 2));
  };
  globalThis.clearTimeout = function (id) {
    delete timers[id];
  };
  // Intervals are used by a few scripts for polling. Running one tick per
  // due time is enough for request/response flows; the sandbox deadline stops
  // scripts that keep polling forever.
  globalThis.setInterval = globalThis.setTimeout;
  globalThis.clearInterval = globalThis.clearTimeout;
  globalThis.__lx_run_timers = function () {
    var now = Date.now();
    var ids = Object.keys(timers);
    var ran = 0;
    for (var i = 0; i < ids.length; i++) {
      var id = ids[i];
      var timer = timers[id];
      if (!timer || timer.due > now) continue;
      delete timers[id];
      ran++;
      try {
        timer.handler.apply(null, timer.args);
      } catch (error) {
        try { globalThis.console.error(error); } catch (ignored) {}
      }
    }
    return ran;
  };
  globalThis.queueMicrotask = function (handler) {
    Promise.resolve().then(function () {
      try { handler(); } catch (error) { try { globalThis.console.error(error); } catch (ignored) {} }
    });
  };
  globalThis.requestAnimationFrame = function (handler) {
    return scheduleTimer(handler, 16, []);
  };
  globalThis.cancelAnimationFrame = globalThis.clearTimeout;

  var noop = function () {};
  globalThis.console = {
    log: noop,
    debug: noop,
    info: noop,
    warn: noop,
    error: noop,
    trace: noop,
    time: noop,
    timeEnd: noop,
    group: noop,
    groupEnd: noop
  };

  globalThis.lx = {
    EVENT_NAMES: EVENT_NAMES,
    on: on,
    send: send,
    request: request,
    utils: utils,
    version: '2.0.0',
    env: 'desktop',
    currentScriptInfo: (function () {
      try { return JSON.parse(__lx_script_info_json); } catch (error) { return {}; }
    })()
  };

  globalThis.__lx_init = function () { return initPromise; };
  globalThis.__lx_has_handler = function () {
    return (handlers[EVENT_NAMES.request] || []).length > 0;
  };

  globalThis.__lx_call = async function (payloadJson) {
    var payload = typeof payloadJson === 'string' ? JSON.parse(payloadJson) : payloadJson;
    var list = handlers[EVENT_NAMES.request] || [];
    if (!list.length) {
      throw new Error('源脚本未注册 request 事件');
    }
    var lastError = null;
    for (var i = 0; i < list.length; i++) {
      try {
        var result = await list[i](payload);
        if (result !== undefined && result !== null) return result;
      } catch (error) {
        lastError = error;
      }
    }
    if (lastError) throw lastError;
    return null;
  };

  globalThis.__lx_json = function (value) {
    try { return JSON.stringify(value); }
    catch (error) { return JSON.stringify({ __lx_error: String(error) }); }
  };

  globalThis.__lx_error_text = function (value) {
    try {
      if (value instanceof Error) {
        var name = value.name || 'Error';
        var message = value.message || '';
        return message ? name + ': ' + message : name;
      }
      if (typeof value === 'string') return value;
      var text = JSON.stringify(value);
      if (text && text !== '{}' && text !== 'null') return text;
      return String(value);
    } catch (error) {
      return String(value);
    }
  };
})();
"#;

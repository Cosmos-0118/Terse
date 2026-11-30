// Injected into the Terse Start Page before any page script runs: defines `window.terse`
// and the always-present corner button that opens Customize.
(() => {
  if (window.terse || !window.chrome || !window.chrome.webview) return;
  const wv = window.chrome.webview;
  let init;
  const ready = new Promise((r) => { init = r; });
  let state = { shortcuts: [], theme: {}, vars: {}, visible: true };
  const visListeners = new Set();
  const fsPending = new Map();
  let fsId = 0;
  // File access for the theme editor page only; Terse ignores these from any other page.
  const fsCall = (op, path, text) => new Promise((resolve, reject) => {
    const id = ++fsId;
    fsPending.set(id, { resolve, reject });
    wv.postMessage({ type: 'fs', op, id, path: String(path ?? '').slice(0, 300), text: text == null ? undefined : String(text) });
  });

  wv.addEventListener('message', (e) => {
    const m = e.data || {};
    if (m.type === 'init') {
      state = Object.assign(state, m);
      const root = document.documentElement;
      for (const [k, v] of Object.entries(state.vars || {})) root.style.setProperty(k, v);
      root.style.colorScheme = state.dark ? 'dark' : 'light';
      init(state);
    } else if (m.type === 'fs') {
      const p = fsPending.get(m.id);
      if (p) { fsPending.delete(m.id); m.ok ? p.resolve(m.data) : p.reject(new Error(m.error || 'failed')); }
    } else if (m.type === 'visibility') {
      state.visible = !!m.visible;
      const detail = { visible: state.visible };
      window.dispatchEvent(new CustomEvent('terse:visibility', { detail }));
      for (const cb of visListeners) { try { cb(state.visible); } catch (_) {} }
    }
  });

  const post = (msg) => wv.postMessage(msg);
  const str = (v, max) => String(v ?? '').slice(0, max);
  let chromeSent = 0;

  const terse = Object.freeze({
    version: 1,
    ready,
    search: (query) => post({ type: 'search', query: str(query, 2000) }),
    navigate: (url, opts = {}) => post({ type: 'navigate', url: str(url, 4000), newTab: !!opts.newTab }),
    openCustomize: () => post({ type: 'customize' }),
    getShortcuts: async () => (await ready, state.shortcuts),
    getTheme: async () => (await ready, state.theme),
    onVisibility(cb) { visListeners.add(cb); return () => visListeners.delete(cb); },
    // Ask the browser to recolour its own top bar (validated and rate-limited by Terse).
    setChrome(overrides) {
      const now = performance.now();
      if (now - chromeSent < 50) return;
      chromeSent = now;
      post({ type: 'chrome', overrides: JSON.stringify(overrides ?? {}).slice(0, 4000) });
    },
    fs: Object.freeze({
      list: () => fsCall('list'),
      read: (path) => fsCall('read', path),
      write: (path, text) => fsCall('write', path, text),
    }),
    storage: Object.freeze({
      get: (k) => { try { return JSON.parse(localStorage.getItem('terse:' + k)); } catch { return null; } },
      set: (k, v) => { try { localStorage.setItem('terse:' + k, JSON.stringify(v)); } catch (_) {} },
    }),
  });
  Object.defineProperty(window, 'terse', { value: terse, configurable: false, writable: false });

  // Corner button in a closed shadow root so page CSS/JS can't reach it; it is re-attached
  // if the page removes it. (Ctrl+, always opens Settings regardless of the page.)
  const mountButton = () => {
    if (location.hostname === 'editor.terse.local') return; // the editor has its own chrome
    if (!document.documentElement || document.getElementById('__terse_edit')) return;
    const host = document.createElement('div');
    host.id = '__terse_edit';
    const root = host.attachShadow({ mode: 'closed' });
    root.innerHTML = `<style>
      :host{all:initial}
      .z{position:fixed;right:0;bottom:0;width:96px;height:96px;z-index:2147483647}
      button{position:absolute;right:16px;bottom:16px;width:36px;height:36px;border-radius:50%;border:0;
        background:rgba(30,30,34,.78);color:#fff;cursor:pointer;opacity:0;transition:opacity .18s;
        display:grid;place-items:center;backdrop-filter:blur(8px)}
      .z:hover button,button:focus-visible{opacity:1}
      svg{width:18px;height:18px;fill:none;stroke:currentColor;stroke-width:2;stroke-linecap:round;stroke-linejoin:round}
    </style><div class="z"><button title="Customize this page" aria-label="Customize">
      <svg viewBox="0 0 24 24"><path d="M12 20h9"/><path d="M16.5 3.5a2.1 2.1 0 0 1 3 3L7 19l-4 1 1-4Z"/></svg>
    </button></div>`;
    root.querySelector('button').addEventListener('click', () => post({ type: 'customize' }));
    document.documentElement.appendChild(host);
  };
  mountButton();
  new MutationObserver(mountButton).observe(document, { childList: true, subtree: true });
  document.addEventListener('DOMContentLoaded', mountButton);
})();

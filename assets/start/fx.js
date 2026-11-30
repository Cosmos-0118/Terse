// Terse effects runtime (https://sdk.terse.local/fx.js).
//
//   import { fx } from 'https://sdk.terse.local/fx.js';
//   fx.snow({ density: 90 });                 // built-in effect
//   await fx.use('pulse', { color: '#fff' }); // your own effect from <data>/effects/pulse.js
//
// An effect is a function `(api, options) => { frame?, resize?, destroy? } | void`.
// `api` = { canvas, ctx, width, height, dpr, random(min, max) }; sizes are in CSS pixels.
// The runtime owns the canvas, the animation loop, DPI scaling, and pausing when the Start
// Page is hidden (`terse:visibility`) or the user prefers reduced motion.

const MAX_DT = 0.05;
const registry = new Map();
const running = new Set();
let visible = true;

window.addEventListener('terse:visibility', (e) => {
  visible = !!(e.detail && e.detail.visible);
  for (const r of running) visible ? r.resume() : r.pause();
});

function rand(min, max) {
  return min + Math.random() * (max - min);
}

function mount(factory, options = {}) {
  const canvas = document.createElement('canvas');
  Object.assign(canvas.style, {
    position: 'fixed', inset: '0', width: '100%', height: '100%',
    pointerEvents: 'none', zIndex: options.zIndex ?? 0,
  });
  (options.parent || document.body).appendChild(canvas);
  const ctx = canvas.getContext('2d');
  const api = { canvas, ctx, width: 0, height: 0, dpr: 1, random: rand };
  let inst = null;
  let raf = 0;
  let last = 0;
  let time = 0;
  let dead = false;

  const resize = () => {
    api.dpr = Math.min(window.devicePixelRatio || 1, options.maxDpr ?? 2);
    api.width = window.innerWidth;
    api.height = window.innerHeight;
    canvas.width = Math.round(api.width * api.dpr);
    canvas.height = Math.round(api.height * api.dpr);
    ctx.setTransform(api.dpr, 0, 0, api.dpr, 0, 0);
    inst && inst.resize && inst.resize(api.width, api.height);
  };
  const loop = (now) => {
    raf = 0;
    if (dead || !visible) return;
    const dt = Math.min((now - last) / 1000 || 0, MAX_DT);
    last = now;
    time += dt;
    ctx.clearRect(0, 0, api.width, api.height);
    inst && inst.frame && inst.frame(dt, time);
    raf = requestAnimationFrame(loop);
  };
  const handle = {
    canvas,
    pause() { if (raf) cancelAnimationFrame(raf); raf = 0; },
    resume() { if (!raf && !dead) { last = performance.now(); raf = requestAnimationFrame(loop); } },
    destroy() {
      dead = true; handle.pause(); running.delete(handle);
      window.removeEventListener('resize', resize);
      inst && inst.destroy && inst.destroy();
      canvas.remove();
    },
  };
  window.addEventListener('resize', resize);
  resize();
  inst = factory(api, options) || {};
  if (inst.resize) inst.resize(api.width, api.height);
  running.add(handle);
  const still = window.matchMedia && matchMedia('(prefers-reduced-motion: reduce)').matches;
  if (still) { inst.frame && inst.frame(0, 0); } else if (visible) handle.resume();
  return handle;
}

// ------------------------------------------------------------------ built-in effects

function snow(api, o) {
  const density = o.density ?? 80, wind = o.wind ?? 0.3, color = o.color ?? '255,255,255';
  let flakes = [];
  const make = (top) => ({
    x: rand(0, api.width), y: top ? -10 : rand(0, api.height),
    r: rand(1, 3.2), v: rand(20, 60), p: rand(0, Math.PI * 2),
  });
  const fill = () => { flakes = Array.from({ length: Math.round(density * api.width / 1280) }, () => make(false)); };
  fill();
  return {
    resize: fill,
    frame(dt, t) {
      for (const f of flakes) {
        f.y += f.v * f.r * 0.4 * dt;
        f.x += (Math.sin(t + f.p) * 12 + wind * 40) * dt;
        if (f.y > api.height + 10 || f.x > api.width + 10) Object.assign(f, make(true));
        api.ctx.fillStyle = `rgba(${color},${0.35 + f.r / 6})`;
        api.ctx.beginPath(); api.ctx.arc(f.x, f.y, f.r, 0, 6.2832); api.ctx.fill();
      }
    },
  };
}

function rain(api, o) {
  const density = o.density ?? 140, wind = o.wind ?? 0.15, color = o.color ?? '180,200,255';
  let drops = [];
  const make = (top) => ({ x: rand(0, api.width), y: top ? -20 : rand(0, api.height), l: rand(10, 22), v: rand(600, 900) });
  const fill = () => { drops = Array.from({ length: Math.round(density * api.width / 1280) }, () => make(false)); };
  fill();
  return {
    resize: fill,
    frame(dt) {
      api.ctx.strokeStyle = `rgba(${color},0.45)`; api.ctx.lineWidth = 1;
      api.ctx.beginPath();
      for (const d of drops) {
        d.y += d.v * dt; d.x += d.v * wind * dt;
        if (d.y > api.height) Object.assign(d, make(true));
        api.ctx.moveTo(d.x, d.y); api.ctx.lineTo(d.x - d.l * wind, d.y - d.l);
      }
      api.ctx.stroke();
    },
  };
}

function vignette(api, o) {
  const strength = o.strength ?? 0.55;
  return {
    frame() {
      const { ctx, width: w, height: h } = api;
      const g = ctx.createRadialGradient(w / 2, h / 2, Math.min(w, h) * 0.35, w / 2, h / 2, Math.max(w, h) * 0.75);
      g.addColorStop(0, 'rgba(0,0,0,0)'); g.addColorStop(1, `rgba(0,0,0,${strength})`);
      ctx.fillStyle = g; ctx.fillRect(0, 0, w, h);
    },
  };
}

function clock(_api, o) {
  const el = document.createElement('div');
  el.className = 'terse-clock';
  Object.assign(el.style, {
    position: 'fixed', left: '50%', top: o.top ?? '22%', transform: 'translateX(-50%)',
    font: `300 ${o.size ?? 88}px system-ui, sans-serif`, color: o.color ?? '#fff',
    textShadow: '0 2px 24px rgba(0,0,0,.35)', pointerEvents: 'none', zIndex: 1,
  });
  document.body.appendChild(el);
  let acc = 1;
  const tick = () => {
    el.textContent = new Date().toLocaleTimeString([], { hour: 'numeric', minute: '2-digit', hour12: o.hour12 ?? undefined });
  };
  return { frame(dt) { acc += dt; if (acc >= 1) { acc = 0; tick(); } }, destroy() { el.remove(); } };
}

registry.set('snow', snow);
registry.set('rain', rain);
registry.set('vignette', vignette);
registry.set('clock', clock);

// ------------------------------------------------------------------ public API

export const fx = {
  /** Register an effect factory under `name` (also callable as `fx.name(options)`). */
  register(name, factory) {
    if (typeof factory !== 'function') throw new TypeError('effect must be a function');
    registry.set(name, factory);
    fx[name] = (options) => mount(factory, options);
  },
  /** Start a registered effect, or load `<data>/effects/<name>.js` (then the theme's own
   *  `effects/<name>.js`) as an ES module whose default export is the factory. */
  async use(name, options = {}) {
    if (!/^[A-Za-z0-9_-]{1,64}$/.test(name)) throw new Error('bad effect name');
    if (!registry.has(name)) {
      let mod;
      try { mod = await import(`https://effects.terse.local/${name}.js`); }
      catch { mod = await import(new URL(`/effects/${name}.js`, document.baseURI).href); }
      fx.register(name, mod.default);
    }
    return mount(registry.get(name), options);
  },
  list: () => [...registry.keys()],
  stopAll() { for (const r of [...running]) r.destroy(); },
};

for (const name of ['snow', 'rain', 'vignette', 'clock']) fx[name] = (options) => mount(registry.get(name), options);

// Example custom effect. Copy this file, rename it, and edit.
// Use it from a theme with:  await fx.use('example-pulse', { color: '255,255,255' });
//
// The runtime hands you a canvas context and calls `frame` every animation frame, and it
// pauses automatically when the Start Page is hidden. Sizes are CSS pixels.
export default function (api, options) {
  const color = options.color ?? '255,255,255';
  return {
    frame(dt, t) {
      const { ctx, width, height } = api;
      const r = 60 + Math.sin(t * 1.5) * 20;
      const g = ctx.createRadialGradient(width / 2, height / 2, 0, width / 2, height / 2, r * 4);
      g.addColorStop(0, `rgba(${color},0.25)`);
      g.addColorStop(1, `rgba(${color},0)`);
      ctx.fillStyle = g;
      ctx.fillRect(0, 0, width, height);
    },
    // resize(width, height) { ... }   called when the window size changes
    // destroy() { ... }                called when the effect is removed
  };
}

import { fx } from 'https://sdk.terse.local/fx.js';

// Effects: try fx.snow({ density: 90 }), fx.rain(), fx.vignette(), fx.clock(),
// or your own from the effects folder: await fx.use('example-pulse');
fx.clock();

// A video wallpaper (picked in Settings > Customize) plays muted and loops; the poster is
// already the CSS background, and playback pauses whenever the New Tab is hidden.
const { wallpaper } = await terse.getTheme();
if (wallpaper && wallpaper.kind === 'video') {
  const video = document.createElement('video');
  video.id = 'wall-video';
  video.src = '/' + wallpaper.file;
  if (wallpaper.poster) video.poster = '/' + wallpaper.poster;
  Object.assign(video, { muted: true, loop: true, autoplay: true, playsInline: true });
  document.body.prepend(video);
  terse.onVisibility((visible) => (visible ? video.play() : video.pause()));
}

document.getElementById('search').addEventListener('submit', (e) => {
  e.preventDefault();
  const q = document.getElementById('q').value.trim();
  if (q) terse.search(q);
});

const tiles = document.getElementById('tiles');
for (const s of await terse.getShortcuts()) {
  const a = document.createElement('a');
  a.href = s.url;
  a.addEventListener('click', (e) => { e.preventDefault(); terse.navigate(s.url); });
  const badge = document.createElement('b');
  badge.textContent = (s.title || s.url).replace(/^https?:\/\/(www\.)?/, '')[0]?.toUpperCase() ?? '?';
  const label = document.createElement('span');
  label.textContent = s.title;
  a.append(badge, label);
  tiles.appendChild(a);
}

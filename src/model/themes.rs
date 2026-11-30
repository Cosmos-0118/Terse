//! Start Page theme bundles: folders under `<data dir>/themes/<id>/` holding an HTML start page
//! (`index.html`, `style.css`, `script.js`) and a `theme.json` with top-bar colour overrides.
//! The built-in SDK (`fx.js`, the page bridge) and the user's own effects live beside them.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::storage::data_dir;

/// Virtual host names the Start Page web view maps to local folders.
pub const START_HOST: &str = "start.terse.local";
pub const SDK_HOST: &str = "sdk.terse.local";
pub const EFFECTS_HOST: &str = "effects.terse.local";

/// Most snapshots kept per theme.
const MAX_SNAPSHOTS: usize = 10;
/// Files a snapshot covers (the theme's own source, not its media).
const SOURCE_FILES: [&str; 4] = ["theme.json", "index.html", "style.css", "script.js"];

pub const BRIDGE_JS: &str = include_str!("../../assets/start/bridge.js");
pub const FX_JS: &str = include_str!("../../assets/start/fx.js");
const EXAMPLE_EFFECT: &str = include_str!("../../assets/start/example-effect.js");
const EFFECTS_MD: &str = include_str!("../../assets/start/EFFECTS.md");
const STARTER: [(&str, &str); 4] = [
    ("index.html", include_str!("../../assets/start/starter/index.html")),
    ("style.css", include_str!("../../assets/start/starter/style.css")),
    ("script.js", include_str!("../../assets/start/starter/script.js")),
    ("theme.json", include_str!("../../assets/start/starter/theme.json")),
];

/// Top-bar colours a theme may override, as `#rrggbb`. Unset fields keep the browser theme's.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChromeOverrides {
    pub frame: Option<String>,
    pub toolbar: Option<String>,
    pub tab_hover: Option<String>,
    pub field: Option<String>,
    pub page: Option<String>,
    pub text: Option<String>,
    pub accent: Option<String>,
}

impl ChromeOverrides {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Fields that hold a valid colour; anything else is dropped.
    pub fn sanitized(&self) -> Self {
        let ok = |v: &Option<String>| v.clone().filter(|s| parse_hex(s).is_some());
        Self {
            frame: ok(&self.frame),
            toolbar: ok(&self.toolbar),
            tab_hover: ok(&self.tab_hover),
            field: ok(&self.field),
            page: ok(&self.page),
            text: ok(&self.text),
            accent: ok(&self.accent),
        }
    }
}

/// The wallpaper a theme shows, as stored in `theme.json` after ingestion (see `engine::media`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Wallpaper {
    /// Path inside the theme folder, e.g. `assets/<hash>.jpg`.
    pub file: String,
    /// `image` or `video`.
    pub kind: String,
    /// Still frame shown before a video plays (and in battery saver).
    pub poster: Option<String>,
    /// Dominant colours as `#rrggbb`, most common first.
    pub palette: Vec<String>,
    /// Anything the user should know (e.g. the original was kept).
    pub note: Option<String>,
}

/// Contents of a theme's `theme.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Manifest {
    pub name: String,
    /// Let the page talk to the internet (otherwise every request outside the theme is blocked).
    pub allow_network: bool,
    pub chrome: ChromeOverrides,
    pub wallpaper: Option<Wallpaper>,
}

/// `#rgb` or `#rrggbb` to bytes.
pub fn parse_hex(s: &str) -> Option<[u8; 3]> {
    let h = s.trim().strip_prefix('#')?;
    let v = |i: usize, n: usize| u8::from_str_radix(h.get(i..i + n)?, 16).ok();
    match h.len() {
        6 => Some([v(0, 2)?, v(2, 2)?, v(4, 2)?]),
        3 => Some([v(0, 1)? * 17, v(1, 1)? * 17, v(2, 1)? * 17]),
        _ => None,
    }
}

/// A theme id usable as a folder name: letters, digits, `-` and `_`, at most 40 characters.
pub fn sanitize_id(raw: &str) -> Option<String> {
    let id: String = raw
        .trim()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c.to_ascii_lowercase() } else { '-' })
        .collect();
    let id = id.trim_matches('-').to_string();
    (!id.is_empty() && id.len() <= 40).then_some(id)
}

pub fn root() -> PathBuf {
    data_dir().join("themes")
}

pub fn dir(id: &str) -> PathBuf {
    root().join(id)
}

/// Built-in scripts served at `sdk.terse.local`.
pub fn sdk_dir() -> PathBuf {
    data_dir().join("sdk")
}

/// The user's own effect library, served at `effects.terse.local`.
pub fn effects_dir() -> PathBuf {
    data_dir().join("effects")
}

/// Installed theme ids, sorted.
pub fn list() -> Vec<String> {
    let mut ids: Vec<String> = fs::read_dir(root())
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().join("index.html").is_file())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| sanitize_id(n).as_deref() == Some(n.as_str()))
        .collect();
    ids.sort();
    ids
}

/// A theme's manifest; missing or malformed files give the defaults.
pub fn manifest(id: &str) -> Manifest {
    fs::read_to_string(dir(id).join("theme.json"))
        .ok()
        .and_then(|raw| serde_json::from_str::<Manifest>(&raw).ok())
        .map(|mut m| {
            m.chrome = m.chrome.sanitized();
            m
        })
        .unwrap_or_default()
}

/// Edits `theme.json` in place, keeping keys this version doesn't know about.
fn edit_manifest(id: &str, f: impl FnOnce(&mut serde_json::Map<String, serde_json::Value>)) -> io::Result<()> {
    let path = dir(id).join("theme.json");
    let mut value: serde_json::Value = fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .filter(serde_json::Value::is_object)
        .unwrap_or_else(|| serde_json::json!({}));
    f(value.as_object_mut().expect("checked above"));
    let json = serde_json::to_string_pretty(&value).map_err(io::Error::other)?;
    fs::write(path, json + "\n")
}

/// Records `wallpaper` in the theme (after snapshotting, so it can be undone).
pub fn set_wallpaper(id: &str, wallpaper: Option<&Wallpaper>) -> io::Result<()> {
    snapshot(id)?;
    edit_manifest(id, |m| match wallpaper {
        Some(w) => {
            m.insert("wallpaper".into(), serde_json::to_value(w).unwrap_or_default());
        }
        None => {
            m.remove("wallpaper");
        }
    })
}

fn mix(a: [u8; 3], b: [u8; 3], t: f32) -> [u8; 3] {
    let f = |i: usize| (a[i] as f32 * (1.0 - t) + b[i] as f32 * t).round() as u8;
    [f(0), f(1), f(2)]
}

fn hex(c: [u8; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2])
}

fn saturation(c: [u8; 3]) -> f32 {
    let (mx, mn) = (c.iter().max().copied().unwrap_or(0) as f32, c.iter().min().copied().unwrap_or(0) as f32);
    if mx == 0.0 { 0.0 } else { (mx - mn) / mx }
}

/// Chrome colours derived from a wallpaper palette: dark bars tinted by the dominant colour,
/// light text, and the most saturated palette colour as the accent.
pub fn chrome_from_palette(palette: &[String]) -> Option<ChromeOverrides> {
    let colours: Vec<[u8; 3]> = palette.iter().filter_map(|c| parse_hex(c)).collect();
    let dominant = *colours.first()?;
    let mut accent = colours
        .iter()
        .copied()
        .max_by(|a, b| saturation(*a).total_cmp(&saturation(*b)))
        .unwrap_or(dominant);
    // Keep the accent readable on dark bars.
    let lum = |c: [u8; 3]| 0.2126 * c[0] as f32 + 0.7152 * c[1] as f32 + 0.0722 * c[2] as f32;
    if lum(accent) < 110.0 {
        accent = mix(accent, [255, 255, 255], 0.45);
    }
    let black = [0, 0, 0];
    Some(ChromeOverrides {
        frame: Some(hex(mix(dominant, black, 0.78))),
        toolbar: Some(hex(mix(dominant, black, 0.66))),
        tab_hover: Some(hex(mix(dominant, [255, 255, 255], 0.18))),
        field: Some(hex(mix(dominant, black, 0.82))),
        page: None,
        text: Some("#f1f3f4".into()),
        accent: Some(hex(accent)),
    })
}

/// Sets the theme's top-bar colours from its wallpaper. False when it has no palette.
pub fn match_chrome(id: &str) -> io::Result<bool> {
    let Some(chrome) = manifest(id).wallpaper.and_then(|w| chrome_from_palette(&w.palette)) else {
        return Ok(false);
    };
    snapshot(id)?;
    edit_manifest(id, |m| {
        m.insert("chrome".into(), serde_json::to_value(chrome).unwrap_or_default());
    })?;
    Ok(true)
}

// ------------------------------------------------------------------ editor file access

/// Host the code editor page is served from.
pub const EDITOR_HOST: &str = "editor.terse.local";
pub const EDITOR_HTML: &str = include_str!("../../assets/start/editor.html");
/// Prefix that addresses the shared effect library instead of the theme folder.
pub const EFFECTS_PREFIX: &str = "@effects/";
const EDITABLE_EXTS: [&str; 7] = ["html", "css", "js", "json", "txt", "md", "svg"];
const MAX_FILE: usize = 512 * 1024;

/// A file the editor can show.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FileEntry {
    pub path: String,
    pub size: u64,
    pub editable: bool,
}

fn is_text_name(name: &str) -> bool {
    Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| EDITABLE_EXTS.contains(&e.to_ascii_lowercase().as_str()))
}

/// Maps an editor path (`index.html`, `effects/a.js`, `@effects/b.js`) to a file on disk.
/// Only plain relative names up to three levels deep and with a text extension are accepted.
pub fn resolve(id: &str, path: &str) -> Result<PathBuf, String> {
    if sanitize_id(id).as_deref() != Some(id) {
        return Err("bad theme".into());
    }
    let (base, rest) = match path.strip_prefix(EFFECTS_PREFIX) {
        Some(rest) => (effects_dir(), rest),
        None => (dir(id), path),
    };
    let parts: Vec<&str> = rest.split('/').collect();
    let plain = |p: &&str| {
        !p.is_empty()
            && !p.starts_with('.')
            && p.chars().all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | ' '))
    };
    if parts.len() > 3 || !parts.iter().all(plain) {
        return Err("invalid file name".into());
    }
    if !is_text_name(rest) {
        return Err("only text files can be edited".into());
    }
    Ok(parts.iter().fold(base, |p, part| p.join(part)))
}

fn collect_files(base: &Path, rel: &str, depth: usize, prefix: &str, out: &mut Vec<FileEntry>) {
    let Ok(read) = fs::read_dir(base.join(rel)) else { return };
    let mut entries: Vec<_> = read.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let Ok(name) = e.file_name().into_string() else { continue };
        if name.starts_with('.') {
            continue;
        }
        let path = if rel.is_empty() { name.clone() } else { format!("{rel}/{name}") };
        let Ok(meta) = e.metadata() else { continue };
        if meta.is_dir() {
            if depth > 0 {
                collect_files(base, &path, depth - 1, prefix, out);
            }
        } else {
            let full = format!("{prefix}{path}");
            let editable = is_text_name(&name) && meta.len() as usize <= MAX_FILE;
            out.push(FileEntry { path: full, size: meta.len(), editable });
        }
    }
}

/// Files of theme `id` (two levels deep) followed by the shared effect library.
pub fn list_files(id: &str) -> Vec<FileEntry> {
    let mut out = Vec::new();
    collect_files(&dir(id), "", 1, "", &mut out);
    collect_files(&effects_dir(), "", 0, EFFECTS_PREFIX, &mut out);
    out
}

pub fn read_text(id: &str, path: &str) -> Result<String, String> {
    let file = resolve(id, path)?;
    let meta = fs::metadata(&file).map_err(|e| e.to_string())?;
    if meta.len() as usize > MAX_FILE {
        return Err("file is too large to edit here".into());
    }
    fs::read_to_string(&file).map_err(|_| "not a UTF-8 text file".to_string())
}

/// Saves a text file. `theme.json` must stay valid JSON so a typo can't hide the theme.
pub fn write_text(id: &str, path: &str, text: &str) -> Result<(), String> {
    if text.len() > MAX_FILE {
        return Err("file is too large".into());
    }
    let file = resolve(id, path)?;
    if path == "theme.json" {
        serde_json::from_str::<serde_json::Value>(text).map_err(|e| format!("invalid JSON: {e}"))?;
    }
    if let Some(parent) = file.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    fs::write(file, text).map_err(|e| e.to_string())
}

/// Changes whenever a file of the theme or the effect library is added, removed or saved.
pub fn fingerprint(id: &str) -> u64 {
    fn walk(path: &Path, depth: usize, acc: &mut u64) {
        let Ok(read) = fs::read_dir(path) else { return };
        for e in read.flatten() {
            if e.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            let Ok(meta) = e.metadata() else { continue };
            if meta.is_dir() {
                if depth > 0 {
                    walk(&e.path(), depth - 1, acc);
                }
                continue;
            }
            let t = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos() as u64);
            *acc = acc.wrapping_mul(0x0000_0100_0000_01b3).wrapping_add(t ^ meta.len());
        }
    }
    let mut acc = 0xcbf2_9ce4_8422_2325u64;
    walk(&dir(id), 1, &mut acc);
    walk(&effects_dir(), 0, &mut acc);
    acc
}

/// Permanently removes theme `id` and everything in its folder (snapshots and assets too).
pub fn delete(id: &str) -> io::Result<()> {
    if sanitize_id(id).as_deref() != Some(id) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "bad theme id"));
    }
    let d = dir(id);
    // Only ever a direct child of the themes folder.
    if d.parent() != Some(root().as_path()) || !d.is_dir() {
        return Err(io::Error::new(io::ErrorKind::NotFound, "no such theme"));
    }
    fs::remove_dir_all(d)
}

/// A ready-to-paste briefing for an AI coding agent: how Terse's Start Page works, where the
/// files are, and what is allowed. The user adds their request after it.
pub fn agent_prompt(id: &str) -> String {
    let theme = dir(id);
    let theme = theme.display();
    let effects = effects_dir();
    let effects = effects.display();
    format!(
        r##"You are customizing the New Tab page ("Start Page") of Terse, a Windows web browser. The page is ordinary HTML/CSS/JS shown in a sandboxed WebView2. Edit the files directly; Terse reloads the page by itself when a file is saved (the user can also press Reload in Settings > Customize).

## Files
Theme folder (edit these): {theme}
- index.html, style.css, script.js: the page. ES modules and relative URLs work.
- theme.json: {{ "name": "...", "allow_network": false, "chrome": {{ "frame", "toolbar", "tab_hover", "field", "page", "text", "accent": "#rrggbb" }} }}
  `chrome` recolours the browser's own top bar (omit a key to keep the default; text must stay readable). The "wallpaper" key is managed by Terse, do not edit it.
- assets/: images and videos. For a wallpaper the user should pick it in Settings > Customize (Terse resizes, converts GIF/video to H.264 MP4, and makes a poster). If you add media yourself, keep it small: images up to 2560x1440 as JPEG/WebP, video as muted H.264 MP4 <= 1080p30, and never a raw GIF full screen.
Your own effect library: {effects}\<name>.js (shared by all themes; read README.md and example-pulse.js there). Built-in runtime: https://sdk.terse.local/fx.js

## Served at
https://start.terse.local/ = the theme folder, https://sdk.terse.local/ = built-in scripts, https://effects.terse.local/ = the effect library. Use only these origins. Without "allow_network": true in theme.json every request to the internet is blocked (fonts, CDNs, APIs, remote images), so put everything in the folder.

## window.terse (already defined, frozen)
- terse.search(text): search or open a URL in the current tab with the user's search engine.
- terse.navigate(url, {{ newTab }}): open an http(s) URL.
- await terse.getShortcuts(): [{{ url, title }}] the user pinned.
- await terse.getTheme(): {{ id, name, wallpaper: {{ file, kind: "image"|"video", poster, palette[] }} | null }}.
- terse.onVisibility(cb): cb(visible) when the New Tab is shown/hidden; the DOM event `terse:visibility` ({{ detail: {{ visible }} }}) fires on window too. Pause video, timers and animation when hidden.
- terse.setChrome({{ frame, toolbar, ... }}): live-recolour the top bar (same keys as theme.json "chrome"; rate limited).
- terse.openCustomize(); terse.storage.get(key) / set(key, value) (JSON values, persisted).
A small edit button is added to the bottom-right corner by Terse and cannot be removed; leave that corner free of important controls.

## CSS variables set by Terse on :root (they follow the browser theme)
--terse-page, --terse-frame, --terse-toolbar, --terse-card, --terse-field, --terse-border, --terse-text, --terse-text-dim, --terse-accent, --terse-tab-hover, plus --terse-wallpaper (a url(...) value or none), --terse-wallpaper-poster, --terse-wallpaper-kind ("image", "video" or "none"). The starter page already shows the wallpaper: an image through `background-image`, a video through a muted looping <video> using the poster.

## Effects
```js
import {{ fx }} from 'https://sdk.terse.local/fx.js';
fx.snow({{ density: 90 }}); fx.rain(); fx.vignette(); fx.clock();   // built in
await fx.use('my-effect', {{ any: 'options' }});                  // loads {effects}\my-effect.js, or <theme>/effects/my-effect.js
```
An effect file is an ES module: `export default function (api, options) {{ return {{ frame(dt, t) {{}}, resize(w, h) {{}}, destroy() {{}} }}; }}` where api = {{ canvas, ctx, width, height, dpr, random(min, max) }} (CSS pixels; Terse owns the canvas, the loop, DPI scaling, and pauses it when hidden). Create new effects as new files in the effect library folder; do not edit fx.js.

## Rules
- Keep it fast: no busy loops, cap particles, use requestAnimationFrame (fx does), pause when hidden. Respect prefers-reduced-motion.
- Keep text readable on the wallpaper; use the --terse-* variables so the page follows light/dark themes.
- Do not touch files outside the theme folder and the effect library. Do not add network calls unless the user asks, then set "allow_network": true and say so.
- Keyboard shortcuts of the browser (Ctrl+T, Ctrl+L, Ctrl+,) keep working inside the page; do not capture them.
- Make small, working edits and check your HTML/JS is valid; a broken page can always be reset from Settings > Customize (Undo change / Reset to starter) or with Ctrl+Shift+Alt+R.

Reply with one short line saying you're ready, then wait. I will tell you what I want to customize."##
    )
}

fn write_if_changed(path: &Path, content: &str) -> io::Result<()> {
    if fs::read_to_string(path).is_ok_and(|old| old == content) {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, content)
}

/// Writes the built-in scripts and, on first run, the user effect folder's readme and example.
pub fn install_sdk() -> io::Result<()> {
    write_if_changed(&sdk_dir().join("fx.js"), FX_JS)?;
    write_if_changed(&sdk_dir().join("editor").join("index.html"), EDITOR_HTML)?;
    let effects = effects_dir();
    fs::create_dir_all(&effects)?;
    let readme = effects.join("README.md");
    if !readme.exists() {
        fs::write(readme, EFFECTS_MD)?;
        fs::write(effects.join("example-pulse.js"), EXAMPLE_EFFECT)?;
    }
    Ok(())
}

/// Creates theme `id` from the starter template. An existing theme is left alone.
pub fn create(id: &str) -> io::Result<()> {
    let d = dir(id);
    if d.join("index.html").exists() {
        return Ok(());
    }
    fs::create_dir_all(&d)?;
    for (name, content) in STARTER {
        fs::write(d.join(name), content)?;
    }
    Ok(())
}

/// Restores the starter files into theme `id` after snapshotting what was there.
pub fn reset(id: &str) -> io::Result<()> {
    snapshot(id)?;
    let d = dir(id);
    fs::create_dir_all(&d)?;
    for (name, content) in STARTER {
        fs::write(d.join(name), content)?;
    }
    Ok(())
}

/// Copies the theme's source files to `.history/<millis>/` and prunes old snapshots.
pub fn snapshot(id: &str) -> io::Result<()> {
    let d = dir(id);
    if !d.is_dir() {
        return Ok(());
    }
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |t| t.as_millis());
    let snap = d.join(".history").join(format!("{stamp:020}"));
    fs::create_dir_all(&snap)?;
    for name in SOURCE_FILES {
        let src = d.join(name);
        if src.is_file() {
            fs::copy(&src, snap.join(name))?;
        }
    }
    let mut all = snapshots(id);
    while all.len() > MAX_SNAPSHOTS {
        let _ = fs::remove_dir_all(d.join(".history").join(all.remove(0)));
    }
    Ok(())
}

/// Snapshot names, oldest first.
pub fn snapshots(id: &str) -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(dir(id).join(".history"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    v.sort();
    v
}

/// Restores the newest snapshot (the snapshot itself is consumed). False when there is none.
pub fn undo(id: &str) -> io::Result<bool> {
    let Some(name) = snapshots(id).pop() else { return Ok(false) };
    let d = dir(id);
    let snap = d.join(".history").join(&name);
    for file in SOURCE_FILES {
        let src = snap.join(file);
        if src.is_file() {
            fs::copy(&src, d.join(file))?;
        }
    }
    fs::remove_dir_all(snap)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hex_colours() {
        assert_eq!(parse_hex("#102030"), Some([0x10, 0x20, 0x30]));
        assert_eq!(parse_hex("#fff"), Some([255, 255, 255]));
        assert_eq!(parse_hex("fff"), None);
        assert_eq!(parse_hex("#12345"), None);
        assert_eq!(parse_hex("#gggggg"), None);
    }

    #[test]
    fn sanitizes_ids() {
        assert_eq!(sanitize_id(" My Theme! "), Some("my-theme".into()));
        assert_eq!(sanitize_id("../etc"), Some("etc".into()));
        assert_eq!(sanitize_id("..."), None);
        assert_eq!(sanitize_id(&"a".repeat(41)), None);
    }

    #[test]
    fn editor_paths_are_confined() {
        for ok in ["index.html", "style.css", "effects/a.js", "@effects/b.js", "assets/notes.txt"] {
            assert!(resolve("starter", ok).is_ok(), "{ok} should resolve");
        }
        for bad in [
            "../x.js", "a/../x.js", "a/b/c/d.js", ".hidden.js", "x.exe", "noext", "C:/x.js", "a\\b.js",
            "/etc/x.js", "", "@effects/../x.js", "index.html/", "a//b.js", "con:.js",
        ] {
            assert!(resolve("starter", bad).is_err(), "{bad:?} must be rejected");
        }
        assert!(resolve("../other", "index.html").is_err(), "theme ids are validated too");
        let p = resolve("starter", "effects/a.js").unwrap();
        assert!(p.starts_with(dir("starter")));
        assert!(resolve("starter", "@effects/b.js").unwrap().starts_with(effects_dir()));
    }

    #[test]
    fn agent_prompt_describes_the_real_setup() {
        let p = agent_prompt("starter");
        for needle in [
            "start.terse.local", "sdk.terse.local", "effects.terse.local", "terse.getShortcuts", "terse.setChrome",
            "--terse-wallpaper", "allow_network", "fx.use", "export default function", "Ctrl+Shift+Alt+R",
            "wait. I will tell you what I want",
        ] {
            assert!(p.contains(needle), "prompt should mention {needle}");
        }
        assert!(p.contains(&dir("starter").display().to_string()));
        assert!(p.contains(&effects_dir().display().to_string()));
        assert!(!p.contains("{{") && !p.contains("}}"), "format escapes leaked into the prompt");
    }

    /// Create, edit, snapshot, undo, fingerprint and delete a theme on disk (unique id, cleaned up).
    #[test]
    fn theme_lifecycle_on_disk() {
        let id = format!("zz-test-{}", std::process::id());
        create(&id).unwrap();
        assert!(list().contains(&id));
        let before = fingerprint(&id);
        assert_eq!(read_text(&id, "index.html").unwrap(), STARTER[0].1);

        write_text(&id, "style.css", "body{color:red}").unwrap();
        assert_eq!(read_text(&id, "style.css").unwrap(), "body{color:red}");
        assert_ne!(fingerprint(&id), before, "an edit changes the fingerprint");
        assert!(write_text(&id, "theme.json", "{ not json").is_err(), "theme.json must stay valid");
        assert!(write_text(&id, "../escape.js", "x").is_err());
        assert!(write_text(&id, "big.txt", &"x".repeat(MAX_FILE + 1)).is_err());

        snapshot(&id).unwrap();
        write_text(&id, "style.css", "body{color:blue}").unwrap();
        assert!(undo(&id).unwrap());
        assert_eq!(read_text(&id, "style.css").unwrap(), "body{color:red}", "undo restores the snapshot");
        assert!(!undo(&id).unwrap(), "nothing left to undo");

        reset(&id).unwrap();
        assert_eq!(read_text(&id, "style.css").unwrap(), STARTER[1].1);
        assert!(snapshots(&id).len() == 1, "reset keeps what it replaced");

        let files = list_files(&id);
        assert!(files.iter().any(|f| f.path == "index.html" && f.editable));
        assert!(files.iter().all(|f| !f.path.contains(".history")));

        delete(&id).unwrap();
        assert!(!dir(&id).exists() && !list().contains(&id));
        assert!(delete(&id).is_err(), "deleting twice is an error");
        assert!(delete("..").is_err() && delete("a/b").is_err(), "only plain ids are deletable");
    }

    #[test]
    fn palette_makes_readable_chrome() {
        let c = chrome_from_palette(&["#c81e1e".into(), "#1414dc".into()]).unwrap();
        for v in [&c.frame, &c.toolbar, &c.tab_hover, &c.field, &c.text, &c.accent] {
            assert!(v.as_deref().and_then(parse_hex).is_some());
        }
        let [fr, ..] = parse_hex(c.frame.as_deref().unwrap()).unwrap();
        assert!(fr < 80, "bars are darkened");
        assert!(chrome_from_palette(&[]).is_none());
    }

    #[test]
    fn manifest_drops_bad_colours() {
        let m: Manifest = serde_json::from_str(r##"{"chrome":{"frame":"#112233","accent":"red"}}"##).unwrap();
        let s = m.chrome.sanitized();
        assert_eq!(s.frame.as_deref(), Some("#112233"));
        assert_eq!(s.accent, None);
        assert!(!m.allow_network);
    }
}

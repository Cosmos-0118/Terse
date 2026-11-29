# Terse

A clean, lightweight web browser for Windows: a native Rust UI (Win32 + Direct2D) wrapped around Microsoft Edge **WebView2**, so it renders every site Edge can.

## Features

- Chrome-style tab strip: favicons, loading spinners, close buttons, middle-click to close, drag to reorder.
- One address bar for URLs and searches (Google, DuckDuckGo, Bing, Brave Search, or Startpage).
- New Tab page with a search box and your most visited sites (right-click a tile to remove it).
- Built-in ad and tracker blocking (Brave's `adblock-rust`). Download the full community lists (EasyList, EasyPrivacy, uBlock filters) from Settings. Network, cosmetic and scriptlet rules are applied; regenerate the `$redirect`/scriptlet resources with `tools/gen_resources.mjs`.
- Restores your tabs on startup. Tabs that aren't open on screen load only when you select them.
- Each tab has its own WebView2, so switching tabs keeps page state. Background tabs keep their caches for a short while, then drop to a low memory target.
- Opens pages fast: the WebView2 engine starts at launch and a spare tab view is kept ready for the next page.
- Pages can go full screen (video), and `target=_blank` links open as new tabs.

## Build

```powershell
.\build.ps1            # clean, build (debug) and launch
.\build.ps1 -Release   # same, optimized
.\build.ps1 -Full      # wipe all of target\ first (slow rebuild)
.\build.ps1 -NoRun     # clean and build only
.\build.ps1 -Test      # unit tests
```

You need the [WebView2 Runtime](https://developer.microsoft.com/microsoft-edge/webview2/), which comes with Windows 11.

## Keyboard shortcuts

| Shortcut | Action |
| :--- | :--- |
| `Ctrl+T` / `Ctrl+W` | New tab / close tab |
| `Ctrl+Shift+T` | Reopen closed tab |
| `Ctrl+L` / `F6` | Focus address bar |
| `Ctrl+Tab` / `Ctrl+Shift+Tab` | Next / previous tab |
| `Ctrl+1` … `Ctrl+9` | Jump to tab |
| `Ctrl+R` / `F5` | Reload |
| `Alt+←` / `Alt+→` | Back / forward |
| `F11` | Full screen |
| `Ctrl+,` | Settings |

Find (`Ctrl+F`), zoom (`Ctrl` `+`/`-`), print (`Ctrl+P`), and dev tools (`F12`) are provided by WebView2.

Settings, your session, and the browsing profile (cookies, logins) are stored in `%LOCALAPPDATA%\terse\Terse\data`.

## Source layout

```text
src/
├── main.rs      logging, async runtime, starts the window
├── model/       pure data & rules: tabs, settings, session, omnibox/URL parsing, shortcuts, storage
├── platform/    Win32 / Direct2D: main window, address-bar EDIT control, UI-thread wake, canvas (gfx/)
├── engine/      WebView2 host (webview/), ad blocking (adblock), favicon cache
├── ui/          immediate-mode UI: widgets, icons, theme, chrome/ (tab strip, toolbar), pages/ (new tab, settings, error)
└── app/         browser controller: actions, tab management, frame layout
assets/filters/  built-in ad/tracker rules (compiled into the binary)
```

Dependencies point one way: `app` → `engine` / `ui` / `platform` → `model`.

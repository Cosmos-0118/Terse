# Terse

A lightweight web browser for Windows. The interface is native Rust (Win32 + Direct2D) and pages render in Microsoft Edge WebView2, so sites work the same as in Edge.

![Terse New Tab page](docs/screenshot.png)

## Install

Download the latest build from [Releases](https://github.com/Cosmos-0118/Terse/releases/latest):

- `Terse-Setup-<version>.exe`: installer. Installs for the current user by default, no admin rights needed. If the [WebView2 Runtime](https://developer.microsoft.com/microsoft-edge/webview2/) is missing, it installs it.
- `Terse-<version>-win-x64.zip`: portable. Unzip and run `terse.exe`. Needs the WebView2 Runtime, which comes with Windows 11.

Requires Windows 10 (2004) or later on x64. `terse.exe` is a single file with everything else built in; no Visual C++ runtime needed. Builds are not code-signed yet, so SmartScreen may warn on first run. Each release lists SHA-256 checksums in `SHA256SUMS.txt`.

## Features

- Tabs with favicons, drag to reorder, middle-click to close, reopen closed tabs.
- One address bar for URLs and searches (Google, DuckDuckGo, Bing, Brave Search or Startpage).
- Built-in ad and tracker blocking using Brave's `adblock-rust`, with optional EasyList, EasyPrivacy and uBlock lists from Settings.
- Themes and a customizable Start Page: image or video wallpaper, or your own HTML, CSS and JavaScript.
- Bookmarks, a bookmarks bar, history and a downloads page.
- Restores your tabs on startup. Background tabs load only when you open them and release memory when idle.

## Keyboard shortcuts

| Shortcut | Action |
| :--- | :--- |
| `Ctrl+T` / `Ctrl+W` | New tab / close tab |
| `Ctrl+Shift+T` | Reopen closed tab |
| `Ctrl+L` / `F6` | Focus address bar |
| `Ctrl+Tab` / `Ctrl+Shift+Tab` | Next / previous tab |
| `Ctrl+1` … `Ctrl+8`, `Ctrl+9` | Go to tab N, last tab |
| `Ctrl+R` / `F5` | Reload |
| `Alt+←` / `Alt+→` | Back / forward |
| `Ctrl+D` | Bookmark this page |
| `Ctrl+Shift+B` / `Ctrl+Shift+O` | Bookmarks bar / bookmarks |
| `Ctrl+H` / `Ctrl+J` | History / downloads |
| `Ctrl+M` | Mute tab |
| `F11` | Full screen |
| `Ctrl+,` | Settings |

Find (`Ctrl+F`), zoom (`Ctrl` `+`/`-`/`0`), print (`Ctrl+P`) and DevTools (`F12`) come from WebView2.

## Your data

Settings, session, bookmarks, history and the browsing profile (cookies, logins) are stored in `%LOCALAPPDATA%\terse\Terse\data`. Uninstalling keeps them unless you choose to delete them.

## Build from source

Needs the [Rust toolchain](https://rustup.rs/) (stable, MSVC) and Visual Studio Build Tools with the *Desktop development with C++* workload.

```powershell
.\build.ps1            # build (debug) and launch
.\build.ps1 -Release   # optimized build and launch
.\build.ps1 -Test      # unit tests
```

See [CONTRIBUTING.md](CONTRIBUTING.md) for the source layout and how releases are made.

## License & notices

Copyright (c) 2026 Dhanush S. Terse is licensed under the [Mozilla Public License Version 2.0](LICENSE).

- **Microsoft Edge WebView2:** Terse renders pages using the Microsoft Edge WebView2 Runtime, which is proprietary Microsoft software governed by Microsoft's own license terms and excluded from Terse's MPL-2.0 license. Microsoft, Windows, Microsoft Edge, and WebView2 are trademarks of Microsoft Corporation. Terse is not affiliated with or endorsed by Microsoft.
- **Tor network:** Optional *Incognito with Tor* windows download the official Tor Expert Bundle directly from `archive.torproject.org` on demand (Tor is not bundled in `terse.exe` or the installer). "Tor" is a trademark of The Tor Project, Inc. (<https://www.torproject.org/>). Terse is not affiliated with or endorsed by The Tor Project, and routing traffic over the Tor network in Terse does not provide the full anti-fingerprinting protections of Tor Browser.
- **Third-party software & filter lists:** See [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) for bundled Rust crate licenses and on-demand adblock resources/filter lists.

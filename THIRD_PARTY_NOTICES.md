# Third-Party Notices & Trademarks

Terse is Copyright (c) 2026 Dhanush S and is licensed under the **Mozilla Public License Version 2.0** (see [`LICENSE`](LICENSE)).

Terse integrates or interacts with third-party software, runtimes, and community lists listed below. Their respective licenses and trademark notices apply independently of Terse's MPL-2.0 license.

---

## Microsoft Edge WebView2 Runtime

- **Copyright:** Microsoft Corporation
- **License:** Proprietary — governed by the [Microsoft Software License Terms for Microsoft Edge WebView2 Runtime](https://developer.microsoft.com/microsoft-edge/webview2/).
- **How Terse uses it:** Terse uses the system-installed Evergreen Microsoft Edge WebView2 Runtime to render web pages. The Windows installer (`Terse-Setup-*.exe`) embeds Microsoft's official, unmodified Evergreen WebView2 Runtime Bootstrapper (`MicrosoftEdgeWebview2Setup.exe`, downloaded directly from Microsoft and verified via Authenticode signature) and runs it only if the WebView2 Runtime is not already installed.
- **License scope:** The Microsoft Edge WebView2 Runtime and its bootstrapper are **not** covered by Terse's MPL-2.0 license; they remain subject solely to Microsoft's software license terms.
- **Trademarks:** Microsoft, Windows, Microsoft Edge, and WebView2 are trademarks or registered trademarks of Microsoft Corporation. Terse is an independent project and is not affiliated with, sponsored by, or endorsed by Microsoft Corporation.

---

## Tor Expert Bundle & Tor Network

- **Copyright:** The Tor Project, Inc. and contributors
- **License:** 3-Clause BSD License (with bundled dependencies such as OpenSSL, libevent, zlib, and zstd under their respective permissive open-source licenses included inside the official bundle).
- **How Terse uses it:** Terse does **not** bundle Tor binaries inside `terse.exe` or the installer. When a user opens an "Incognito with Tor" window, Terse downloads the official, unmodified Tor Expert Bundle directly from `https://archive.torproject.org/`, verifies its pinned SHA-256 checksum, and runs `tor.exe` locally as a SOCKS5 proxy.
- **Trademarks & non-affiliation:** "Tor" is a registered trademark of The Tor Project, Inc. (<https://www.torproject.org/>). **Terse is not affiliated with, sponsored by, or endorsed by The Tor Project.** Routing traffic through the Tor network in Terse hides destination IPs from your ISP and local network, but does **not** provide the full browser fingerprinting protections of the official Tor Browser.

---

## Ad & Tracker Blocking

### `adblock-rust`
- **Source:** <https://github.com/brave/adblock-rust>
- **License:** Mozilla Public License Version 2.0 (MPL-2.0)

### Adblock Resources (downloaded on demand)
- **Source:** `brave/adblock-resources` (<https://github.com/brave/adblock-resources>)
- **License:** Mozilla Public License Version 2.0 (MPL-2.0)
- **How Terse uses it:** Downloaded on demand when the user fetches or updates community filter lists in Settings. Built-in fallback no-op redirect surrogates compiled into `terse.exe` are original to Terse and licensed under MPL-2.0.

### Community Filter Lists (downloaded on demand)
When the user updates community filter lists in Settings, Terse downloads filter lists directly from their upstream maintainers into the user's local data directory (they are not bundled in `terse.exe`):
- **EasyList & EasyPrivacy** (<https://easylist.to/>) — dual-licensed under CC BY-SA 3.0 and GPL-3.0
- **uBlock Origin Filter Lists (`uAssets`)** (<https://github.com/uBlockOrigin/uAssets>) — GPL-3.0
- **AdGuard Filters** (<https://github.com/AdguardTeam/AdguardFilters>) — GPL-3.0
- **Peter Lowe's Ad and Tracking Server List** (<https://pgl.yoyo.org/adservers/>) — permissive with attribution

---

## Rust Crates Statically Linked in `terse.exe`

Terse statically links Rust open-source crates listed in [`Cargo.toml`](Cargo.toml) and [`Cargo.lock`](Cargo.lock), including:

| Direct Crate | License |
| :--- | :--- |
| `adblock` | MPL-2.0 |
| `base64` | MIT OR Apache-2.0 |
| `directories` | MIT OR Apache-2.0 |
| `image` | MIT OR Apache-2.0 |
| `reqwest` | MIT OR Apache-2.0 |
| `serde`, `serde_json` | MIT OR Apache-2.0 |
| `tokio` | MIT |
| `tracing`, `tracing-subscriber` | MIT |
| `url`, `urlencoding` | MIT OR Apache-2.0 / MIT |
| `webview2-com` | MIT |
| `windows`, `windows-core`, `windows-numerics` | MIT OR Apache-2.0 |

Transitive crates in `Cargo.lock` are licensed under permissive or file-level copyleft open-source licenses: MIT, Apache-2.0, BSD-3-Clause, ISC, Zlib, Unicode-3.0, 0BSD, Unlicense, BSL-1.0, CDLA-Permissive-2.0 (`webpki-roots`), and MPL-2.0 (`adblock`, `option-ext`). Full crate versions and source repositories are recorded in `Cargo.lock`.

---

## Installer Tooling

- **Inno Setup** (<https://jrsoftware.org/isinfo.php>) — used at build time to produce `Terse-Setup-*.exe` under the Inno Setup License.

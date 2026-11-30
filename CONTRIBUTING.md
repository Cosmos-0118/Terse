# Contributing to Terse

Bug reports, ideas and pull requests are welcome. By taking part you agree to follow the [Code of Conduct](CODE_OF_CONDUCT.md). Report security problems as described in [SECURITY.md](SECURITY.md), not in a public issue.

Terse is meant to stay a plain, fast browser in the style of Chrome and Edge. For anything larger than a small fix, open an issue first so we can agree on the approach.

## Development setup

- Windows 10 (2004) or later, x64, with the WebView2 Runtime.
- [Rust](https://rustup.rs/) stable with the MSVC toolchain.
- Visual Studio Build Tools with the *Desktop development with C++* workload. The build also needs `rc.exe` from the Windows SDK, which that workload installs.

```powershell
.\build.ps1            # stop a running Terse, build (debug) and launch
.\build.ps1 -Release   # optimized build
.\build.ps1 -NoRun     # build only
.\build.ps1 -Full      # wipe target\ first (slow rebuild)
.\build.ps1 -Test      # cargo test
```

`build.ps1` loads the MSVC environment itself. To run `cargo` directly, use a *Developer PowerShell for VS* prompt.

Set `TERSE_DATA_DIR` to a scratch folder to run Terse without touching your real profile.

`terse.exe` ships as a single file, so keep it that way:

- Assets are compiled in with `include_str!` / `include_bytes!`, never read from disk next to the exe.
- The C runtime is linked statically (`.cargo/config.toml`), so no Visual C++ Redistributable is needed.
- Media Foundation is delay-loaded (`build.rs`) because Windows N and Server editions lack it.
- The only external dependency is the WebView2 Runtime. The installer embeds Microsoft's bootstrapper (`scripts/fetch-webview2.ps1`) and runs it when the runtime is missing.

## Source layout

```text
src/
├── main.rs      logging, async runtime, starts the window
├── app/         browser controller: actions, tab management, frame layout
├── model/       pure data and rules: tabs, settings, session, omnibox, shortcuts, storage
├── platform/    Win32 / Direct2D: main window, address-bar edit control, UI-thread wake, canvas
├── engine/      WebView2 host, ad blocking, favicon cache, media
└── ui/          immediate-mode UI: widgets, icons, theme, tab strip, toolbar, built-in pages
assets/          filter rules, Start Page files and icons (compiled into the binary)
installer/       Inno Setup script, installer build script and smoke test
scripts/         release staging and the WebView2 bootstrapper download
```

Dependencies point one way: `app` → `engine` / `ui` / `platform` → `model`.

## Pull requests

1. Branch from `main`, for example `fix/tab-drag` or `feat/reader-mode`.
2. Keep each pull request to one change.
3. Follow [`.editorconfig`](.editorconfig): 4 spaces for Rust and PowerShell, 2 for YAML, JSON, HTML, CSS and JavaScript.
4. If you change `Cargo.toml` dependencies, commit the updated `Cargo.lock`.
5. Run `cargo test --locked` and check the change in the running browser.
6. Use a conventional commit prefix (`feat:`, `fix:`, `docs:`, `chore:`).

## Continuous integration

Every pull request and push to `main` runs the **CI** workflow on Windows:

- **Build & Tests**: `cargo test --locked`, then an optimized build of `terse.exe`.
- **Installer & Smoke Test**: builds the installer, installs it silently, launches Terse with a scratch profile, checks that the window opens and stays up, then uninstalls.

Make **CI result** the required check in branch protection. CodeQL scans the Rust code once the repository is public.

## Releases

1. Bump `version` in `Cargo.toml`, run `cargo check` so `Cargo.lock` follows, and merge to `main`.
2. Optionally add release notes at `.github/release-notes/vX.Y.Z.md`. Without them GitHub generates notes from the merged pull requests.
3. Tag and push: `git tag v0.4.0 && git push origin v0.4.0`.

The **Release** workflow checks that the tag matches `Cargo.toml`, runs the tests, builds `terse.exe` with LTO, smoke-tests the installer and publishes a GitHub Release with:

- `Terse-Setup-<version>.exe`
- `Terse-<version>-win-x64.zip`
- `SHA256SUMS.txt`

Tags with a suffix such as `v0.4.0-rc.1` are published as pre-releases. To rebuild an existing tag, run the workflow manually and enter the tag.

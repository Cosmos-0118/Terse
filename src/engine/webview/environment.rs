//! WebView2 environment bootstrap and the controller factory, including the spare-controller pool.

use std::rc::Rc;

use crate::engine::adblock::AdblockShield;
use super::{WebEvent, EventTx};
use std::cell::RefCell;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_TRACKING_PREVENTION_LEVEL_STRICT, CreateCoreWebView2EnvironmentWithOptions,
    ICoreWebView2_13, ICoreWebView2Controller, ICoreWebView2Controller2,
    ICoreWebView2CreateCoreWebView2ControllerCompletedHandler, ICoreWebView2Environment,
    ICoreWebView2Environment5, ICoreWebView2Environment10, ICoreWebView2EnvironmentOptions,
    ICoreWebView2Profile3, ICoreWebView2Settings8,
};
use webview2_com::{
    BrowserProcessExitedEventHandler, CoreWebView2EnvironmentOptions,
    CreateCoreWebView2ControllerCompletedHandler, CreateCoreWebView2EnvironmentCompletedHandler,
};
use windows::Win32::Foundation::{CloseHandle, HWND};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows_core::{HSTRING, Interface, PCWSTR, PWSTR};

use super::{IncognitoNetConfig, WebViewHost};
use crate::model::settings::EngineFlags;
use super::controller::*;

/// Switches every launch gets. Component updates stay on: they keep CRLSets (revoked
/// certificates) fresh and let bundled components such as Widevine initialise.
const BASE_SWITCHES: &[&str] = &[
    "--disable-domain-reliability",
    "--disable-breakpad",
    "--disable-sync",
    "--disable-default-apps",
    "--no-pings",
    "--no-default-browser-check",
    "--no-first-run",
    "--enable-quic",
];

/// Features that are always off: ad measurement, server hints / on-device models, time-server
/// queries, autofill crowdsourcing, and Edge UI features WebView2 doesn't ship.
const ALWAYS_DISABLED: &[&str] = &[
    "OptimizationGuideModelDownloading",
    "OptimizationHints",
    "OptimizationTargetPrediction",
    "Translate",
    "NetworkTimeServiceQuerying",
    "AutofillServerCommunication",
    "AttributionReporting",
    "PrivacySandboxSettings4",
    "InterestFeedContentSuggestions",
];

/// Command line for the browser process. WebView2 doesn't merge repeated switches (the last
/// `--enable-features=` wins), so each feature list is emitted exactly once.
pub(super) fn browser_args(f: EngineFlags, net: &IncognitoNetConfig) -> String {
    let proxied = net.tor || net.proxy.is_some();
    let mut switches: Vec<String> = BASE_SWITCHES
        .iter()
        .filter(|&&s| !(proxied && s == "--enable-quic"))
        .map(|s| (*s).to_string())
        .collect();
    if f.gpu_rasterization {
        switches.push("--enable-gpu-rasterization".into());
        switches.push("--enable-zero-copy".into());
    }
    if proxied {
        // Prevent HTTP/3 UDP and WebRTC UDP from bypassing Tor or a SOCKS5/HTTP proxy.
        switches.push("--disable-quic".into());
        switches.push("--force-webrtc-ip-handling-policy=disable_non_proxied_udp".into());
        if let Some(proxy) = &net.proxy {
            switches.push(format!("--proxy-server={}", proxy.chromium_arg()));
            switches.push(format!("--host-resolver-rules=\"{}\"", proxy.host_resolver_rules()));
            switches.push("--proxy-bypass-list=\"<-loopback>\"".into());
        }
    } else if net.incognito && net.webrtc_block {
        switches.push("--force-webrtc-ip-handling-policy=disable_non_proxied_udp".into());
    }

    let mut disabled = ALWAYS_DISABLED.to_vec();
    if !f.preload_pages {
        disabled.push("Prerender2");
    }
    if !f.casting {
        disabled.extend(["MediaRouter", "DialMediaRouteProvider"]);
    }
    if proxied {
        // Never allow out-of-band DoH lookups to bypass Tor or a custom proxy.
        disabled.push("DnsOverHttps");
    }
    let mut enabled = Vec::new();
    if f.parallel_downloads {
        enabled.push("ParallelDownloading");
    }
    if net.incognito && !proxied && net.doh_templates.is_some() {
        enabled.push("EncryptedClientHello");
    }

    let mut args = switches.join(" ");
    args.push_str(" --disable-features=");
    args.push_str(&disabled.join(","));
    if !enabled.is_empty() {
        args.push_str(" --enable-features=");
        args.push_str(&enabled.join(","));
    }
    args
}

/// Builds Chromium's `Local State` JSON fragment for Secure DNS (DoH) inside `<udd>\EBWebView`.
pub(super) fn local_state_doh_json(net: &IncognitoNetConfig) -> String {
    if net.tor || net.proxy.is_some() {
        return r#"{"dns_over_https":{"mode":"off"}}"#.to_string();
    }
    match (net.doh_mode, net.doh_templates.as_deref()) {
        (Some(mode), Some(tmpl)) if !tmpl.trim().is_empty() => serde_json::json!({
            "dns_over_https": {
                "mode": mode,
                "templates": tmpl.trim(),
            }
        })
        .to_string(),
        _ => r#"{"dns_over_https":{"mode":"off"}}"#.to_string(),
    }
}

/// Pre-seeds `<user_data_dir>\EBWebView\Local State` before WebView2 boots so DoH is active
/// from the very first DNS lookup (or forced off when routing through Tor/custom proxy).
fn seed_local_state(user_data_dir: &Path, net: &IncognitoNetConfig) {
    if !net.incognito {
        return;
    }
    let eb = user_data_dir.join("EBWebView");
    if std::fs::create_dir_all(&eb).is_ok() {
        let _ = std::fs::write(eb.join("Local State"), local_state_doh_json(net));
    }
}

/// Everything a controller-completion callback needs, cloned out of the host.
#[derive(Clone)]
pub(super) struct ControllerCtx {
    pub(super) parent: isize,
    pub(super) shared: Rc<RefCell<Shared>>,
    pub(super) shield: Rc<AdblockShield>,
    pub(super) tx: EventTx,
    pub(super) net: IncognitoNetConfig,
}

/// Parent directory for ephemeral incognito WebView2 user-data folders.
pub(super) fn incognito_udd_root() -> PathBuf {
    std::env::temp_dir().join("TerseIncognito")
}

/// Allocates a unique ephemeral user-data folder for one incognito window process.
pub(super) fn make_incognito_udd() -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let pid = std::process::id();
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    incognito_udd_root().join(format!("p{pid}-{ms}-{n}"))
}

/// Best-effort cleanup of orphaned incognito WebView2 temp folders left behind by crashed runs.
/// Verifies PID ownership against our executable name so PID reuse never removes a live window.
pub(super) fn sweep_stale_incognito_udds(current: &Path) {
    let root = incognito_udd_root();
    let Ok(entries) = std::fs::read_dir(&root) else {
        return;
    };
    let my_pid = std::process::id();
    let my_exe = std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|f| f.to_string_lossy().to_ascii_lowercase()));

    for entry in entries.flatten() {
        let path = entry.path();
        if path == current || !path.is_dir() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Some(pid_str) = name.strip_prefix('p').and_then(|s| s.split('-').next()) else {
            continue;
        };
        let Ok(pid) = pid_str.parse::<u32>() else {
            continue;
        };
        if pid == my_pid {
            continue;
        }
        if !is_live_terse_process(pid, my_exe.as_deref()) {
            let _ = std::fs::remove_dir_all(&path);
        }
    }
}

fn is_live_terse_process(pid: u32, my_exe_name: Option<&str>) -> bool {
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(handle);
        if !ok || len == 0 {
            return false;
        }
        let img = String::from_utf16_lossy(&buf[..len as usize]);
        let Some(expected) = my_exe_name else {
            return true;
        };
        Path::new(&img)
            .file_name()
            .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(expected))
    }
}

impl WebViewHost {
    pub(super) fn create_environment(&mut self) {
        let user_data_dir = if let Some(dir) = &self.ephemeral_udd {
            sweep_stale_incognito_udds(dir);
            dir.clone()
        } else {
            crate::model::storage::data_dir().join("WebView2Profile")
        };
        let _ = std::fs::create_dir_all(&user_data_dir);
        seed_local_state(&user_data_dir, &self.net);
        let user_data = HSTRING::from(user_data_dir.as_os_str());
        let env_options = CoreWebView2EnvironmentOptions::default();
        // Drop what a plain browser shell doesn't need: crash/domain-reliability reporting,
        // hyperlink-audit pings, sync, on-device ML model downloads, translate and
        // ads-measurement APIs. Prerender and Cast discovery are opt-in (Settings) and always
        // disabled in incognito mode to prevent speculative prefetch or LAN broadcasts.
        // Component updates, SmartScreen and the background networking it depends on stay on.
        // Custom crash reporting keeps crash dumps on this machine instead of sending them
        // to Microsoft through Windows Error Reporting.
        let mut engine = self.engine;
        if self.net.incognito {
            engine.preload_pages = false;
            engine.casting = false;
        }
        unsafe {
            env_options.set_additional_browser_arguments(browser_args(engine, &self.net));
            env_options.set_is_custom_crash_reporting_enabled(true);
            env_options.set_enable_tracking_prevention(true);
        }
        let options: ICoreWebView2EnvironmentOptions = env_options.into();
        // Controllers' child windows exist before their completion callback runs; this makes
        // them start on the chrome colour instead of WebView2's white.
        // SAFETY: called on the UI thread before any WebView2 work; nothing else touches env.
        unsafe {
            std::env::set_var("WEBVIEW2_DEFAULT_BACKGROUND_COLOR", blank_canvas_env());
        }

        let shared = Rc::clone(&self.shared);
        let ctx = self.ctx();
        let handler = CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(
            move |res, env| {
                let env = match (res, env) {
                    (Ok(()), Some(env)) => env,
                    (res, _) => {
                        let mut sh = shared.borrow_mut();
                        sh.env = EnvState::Idle;
                        sh.queued.clear();
                        sh.slots.clear();
                        let reason = res.err().map(|e| e.to_string()).unwrap_or_default();
                        let _ = ctx.tx.send(WebEvent::InitFailed(format!(
                            "Couldn't start Microsoft Edge WebView2. Make sure the WebView2 Runtime is installed. {reason}"
                        )));
                        return Ok(());
                    }
                };
                let queued = {
                    let mut sh = shared.borrow_mut();
                    sh.env = EnvState::Ready(env.clone());
                    std::mem::take(&mut sh.queued)
                };
                if ctx.net.incognito
                    && let Ok(env5) = env.cast::<ICoreWebView2Environment5>()
                {
                    let exited_shared = Rc::clone(&shared);
                    let mut token = 0i64;
                    let _ = unsafe {
                        env5.add_BrowserProcessExited(
                            &BrowserProcessExitedEventHandler::create(Box::new(move |_, _| {
                                exited_shared.borrow().browser_exited.set(true);
                                Ok(())
                            })),
                            &mut token,
                        )
                    };
                }
                for tab in queued {
                    // Skip tabs closed while the environment was starting.
                    if shared.borrow().slots.contains_key(&tab) {
                        ctx.create_controller(&env, tab);
                    }
                }
                ctx.ensure_spare(&env);
                Ok(())
            },
        ));

        unsafe {
            if let Err(e) = CreateCoreWebView2EnvironmentWithOptions(
                PCWSTR::null(),
                PCWSTR(user_data.as_ptr()),
                &options,
                &handler,
            ) {
                let mut sh = self.shared.borrow_mut();
                sh.env = EnvState::Idle;
                sh.queued.clear();
                sh.slots.clear();
                let _ = self.tx.send(WebEvent::InitFailed(format!(
                    "Couldn't start Microsoft Edge WebView2. Make sure the WebView2 Runtime is installed. {e}"
                )));
            }
        }
    }
}

impl ControllerCtx {
    /// Creates a raw WebView2 controller. In incognito mode, **fails closed** using
    /// `ICoreWebView2Environment10::CreateCoreWebView2ControllerWithOptions` with
    /// `SetIsInPrivateModeEnabled(true)` so tabs, spare controllers, and popups always share
    /// the exact same InPrivate profile and never silently downgrade to normal mode.
    pub(super) fn create_raw_controller(
        &self,
        env: &ICoreWebView2Environment,
        handler: &ICoreWebView2CreateCoreWebView2ControllerCompletedHandler,
    ) -> windows_core::Result<()> {
        let hwnd = HWND(self.parent as *mut c_void);
        unsafe {
            if self.net.incognito {
                let env10: ICoreWebView2Environment10 = env.cast()?;
                let opts = env10.CreateCoreWebView2ControllerOptions()?;
                opts.SetIsInPrivateModeEnabled(true)?;
                env10.CreateCoreWebView2ControllerWithOptions(hwnd, &opts, handler)
            } else {
                env.CreateCoreWebView2Controller(hwnd, handler)
            }
        }
    }

    /// Use the pre-created spare controller if there is one, otherwise create a new one.
    pub(super) fn claim_or_create(&self, env: &ICoreWebView2Environment, tab: u64) {
        let spare = {
            let mut sh = self.shared.borrow_mut();
            match std::mem::replace(&mut sh.spare, Spare::None) {
                Spare::Ready(c) => Some(c),
                other => {
                    sh.spare = other;
                    None
                }
            }
        };
        match spare {
            Some(controller) => {
                self.attach(env, tab, controller);
                self.ensure_spare(env);
            }
            None => self.create_controller(env, tab),
        }
    }

    /// Create the next hidden spare controller if none exists or is being created.
    pub(super) fn ensure_spare(&self, env: &ICoreWebView2Environment) {
        {
            let mut sh = self.shared.borrow_mut();
            if !matches!(sh.spare, Spare::None) {
                return;
            }
            sh.spare = Spare::Creating;
        }
        let shared = Rc::clone(&self.shared);
        let parent = HWND(self.parent as *mut c_void);
        // Only remember a host child control (the address-bar edit box), never `parent` itself:
        // the edit box hides as soon as editing ends, so restoring it on async completion can
        // never pull focus out of a web page the user clicked in the meantime.
        let edit_focus = super::controller::host_focus(parent).filter(|&h| h != parent);
        let handler = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(
            move |res, controller| {
                let mut sh = shared.borrow_mut();
                match (res, controller) {
                    (Ok(()), Some(c)) => {
                        super::controller::keep_host_focus(parent, || unsafe {
                            let _ = c.SetIsVisible(false);
                        });
                        // Creating the controller may have pulled focus into WebView2; give it
                        // back to the edit box if it is still open and visible.
                        if let Some(prev) = edit_focus
                            && super::controller::host_focus(parent).is_none()
                        {
                            super::controller::restore_host_focus(parent, prev);
                        }
                        sh.spare = Spare::Ready(c);
                    }
                    _ => sh.spare = Spare::None,
                }
                Ok(())
            },
        ));
        if self.create_raw_controller(env, &handler).is_err() {
            self.shared.borrow_mut().spare = Spare::None;
        }
    }

    pub(super) fn create_controller(&self, env: &ICoreWebView2Environment, tab: u64) {
        let ctx = self.clone();
        let env_for_cb = env.clone();
        let handler = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(
            move |res, controller| {
                let controller = match (res, controller) {
                    (Ok(()), Some(c)) => c,
                    (res, _) => {
                        ctx.shared.borrow_mut().slots.remove(&tab);
                        let reason = res.err().map(|e| e.to_string()).unwrap_or_default();
                        let _ = ctx
                            .tx
                            .send(WebEvent::InitFailed(format!("Couldn't open tab: {reason}")));
                        return Ok(());
                    }
                };
                ctx.attach(&env_for_cb, tab, controller);
                Ok(())
            },
        ));
        if let Err(e) = self.create_raw_controller(env, &handler) {
            self.shared.borrow_mut().slots.remove(&tab);
            let _ = self.tx.send(WebEvent::InitFailed(format!(
                "Couldn't start InPrivate WebView2 tab: {e}"
            )));
        }
    }

    pub(super) fn attach(
        &self,
        env: &ICoreWebView2Environment,
        tab: u64,
        controller: ICoreWebView2Controller,
    ) {
        let Some((source, nav)) = self
            .shared
            .borrow()
            .slots
            .get(&tab)
            .map(|s| (Rc::clone(&s.source), Rc::clone(&s.nav)))
        else {
            // Tab was closed while its webview was being created.
            unsafe {
                let _ = controller.Close();
            }
            return;
        };

        let Ok(webview) = (unsafe { controller.CoreWebView2() }) else {
            unsafe {
                let _ = controller.Close();
            }
            self.shared.borrow_mut().slots.remove(&tab);
            let _ = self
                .tx
                .send(WebEvent::InitFailed("WebView2 returned no view".into()));
            return;
        };

        unsafe {
            let mut pid = 0u32;
            if webview.BrowserProcessId(&mut pid).is_ok() && pid != 0 {
                self.shared.borrow().browser_pid.set(pid);
            }
            if let Ok(settings) = webview.Settings() {
                let _ = settings.SetIsStatusBarEnabled(true);
                let _ = settings.SetAreDefaultContextMenusEnabled(true);
                let _ = settings.SetIsZoomControlEnabled(true);
                // Password saving and form autofill are opt-in; SmartScreen stays on.
                apply_autofill(&settings);
                if let Ok(s8) = settings.cast::<ICoreWebView2Settings8>() {
                    // Disable SmartScreen pings when routing through Tor or a custom proxy so
                    // visited URLs/hashes are never sent to Microsoft outside the tunnel.
                    let smartscreen = !(self.net.tor || self.net.proxy.is_some());
                    let _ = s8.SetIsReputationCheckingRequired(smartscreen);
                }
            }
            if self.net.incognito
                && self.net.strict_tracking
                && let Ok(wv13) = webview.cast::<ICoreWebView2_13>()
                && let Ok(profile) = wv13.Profile()
                && let Ok(profile3) = profile.cast::<ICoreWebView2Profile3>()
            {
                let _ = profile3.SetPreferredTrackingPreventionLevel(
                    COREWEBVIEW2_TRACKING_PREVENTION_LEVEL_STRICT,
                );
            }
            if let Ok(c2) = controller.cast::<ICoreWebView2Controller2>() {
                let _ = c2.SetDefaultBackgroundColor(blank_canvas());
            }
            apply_appearance(&webview, tab);
            let download_dir = self.shared.borrow().downloads.default_dir.clone();
            super::downloads::apply_profile_download_dir(&webview, download_dir.as_deref());
            self.register_handlers(env, tab, &controller, &webview, source, nav);
        }

        let live = Live {
            controller,
            webview,
        };
        {
            let mut sh = self.shared.borrow_mut();
            // A discarded tab coming back keeps the zoom and mute it had.
            let parked = sh.parked.remove(&tab);
            let Some(slot) = sh.slots.get_mut(&tab) else {
                unsafe {
                    let _ = live.controller.Close();
                }
                return;
            };
            if let Some((zoom, muted)) = parked {
                unsafe {
                    let _ = live.controller.SetZoomFactor(zoom);
                }
                if muted
                    && let Ok(wv8) = live
                        .webview
                        .cast::<webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2_8>()
                {
                    unsafe {
                        let _ = wv8.SetIsMuted(true);
                    }
                }
            }
            if let Some(rect) = slot.bounds {
                apply_bounds(&live, rect);
            }
            // A visible tab about to load a page stays hidden until the page starts loading, so
            // the window shows the chrome's page colour rather than an empty web view.
            let hold = slot.visible && slot.pending_url.is_some();
            slot.hold = hold.then(std::time::Instant::now);
            apply_visibility(&live, slot.visible && !hold);
            if let Some(url) = slot.pending_url.take() {
                slot.nav.host_nav.set(true);
                navigate_live(&live, &url);
            }
            slot.live = Some(live);
        }
        let _ = self.tx.send(WebEvent::Ready(tab));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn count(args: &str, prefix: &str) -> usize {
        args.split(' ').filter(|a| a.starts_with(prefix)).count()
    }

    #[test]
    fn defaults_keep_component_updates_and_block_optional_features() {
        let args = browser_args(
            EngineFlags { parallel_downloads: true, ..Default::default() },
            &IncognitoNetConfig::default(),
        );
        assert!(!args.contains("--disable-component-update"));
        assert!(args.contains("Prerender2"));
        assert!(args.contains("MediaRouter,DialMediaRouteProvider"));
        assert!(!args.contains("--enable-gpu-rasterization"));
        assert!(args.contains("--enable-features=ParallelDownloading"));
        assert_eq!(count(&args, "--disable-features="), 1);
        assert_eq!(count(&args, "--enable-features="), 1);
    }

    #[test]
    fn opting_in_lifts_the_matching_blocks() {
        let args = browser_args(
            EngineFlags {
                parallel_downloads: false,
                casting: true,
                preload_pages: true,
                gpu_rasterization: true,
            },
            &IncognitoNetConfig::default(),
        );
        assert!(!args.contains("Prerender2"));
        assert!(!args.contains("MediaRouter"));
        assert!(args.contains("--enable-gpu-rasterization --enable-zero-copy"));
        assert!(args.contains("AttributionReporting"));
        assert_eq!(count(&args, "--enable-features="), 0);
    }

    #[test]
    fn incognito_doh_and_tor_switches_are_leak_proof() {
        let doh_net = IncognitoNetConfig {
            incognito: true,
            doh_mode: Some("secure"),
            doh_templates: Some("https://cloudflare-dns.com/dns-query".into()),
            webrtc_block: true,
            ..Default::default()
        };
        let doh_args = browser_args(EngineFlags::default(), &doh_net);
        assert!(doh_args.contains("--force-webrtc-ip-handling-policy=disable_non_proxied_udp"));
        assert!(doh_args.contains("--enable-features=EncryptedClientHello"));
        assert!(doh_args.contains("--enable-quic"));
        assert_eq!(count(&doh_args, "--enable-features="), 1);
        let ls = local_state_doh_json(&doh_net);
        assert!(ls.contains("\"mode\":\"secure\""));
        assert!(ls.contains("cloudflare-dns.com"));

        let tor_net = IncognitoNetConfig {
            incognito: true,
            tor: true,
            proxy: Some(crate::model::settings::ParsedProxy {
                scheme: "socks5".into(),
                host: "127.0.0.1".into(),
                port: 54321,
                auth: None,
            }),
            ..Default::default()
        };
        let tor_args = browser_args(EngineFlags::default(), &tor_net);
        assert!(!tor_args.contains("--enable-quic"));
        assert!(tor_args.contains("--disable-quic"));
        assert!(tor_args.contains("--proxy-server=socks5://127.0.0.1:54321"));
        assert!(tor_args.contains("--host-resolver-rules=\"MAP * ~NOTFOUND, EXCLUDE 127.0.0.1\""));
        assert!(tor_args.contains("DnsOverHttps"));
        assert!(!tor_args.contains("EncryptedClientHello"));
        assert_eq!(local_state_doh_json(&tor_net), r#"{"dns_over_https":{"mode":"off"}}"#);
    }
}

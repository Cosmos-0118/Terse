//! WebView2 environment bootstrap and the controller factory, including the spare-controller pool.

use std::rc::Rc;

use crate::engine::adblock::AdblockShield;
use super::{WebEvent, EventTx};
use std::cell::RefCell;
use std::ffi::c_void;

use webview2_com::Microsoft::Web::WebView2::Win32::{
    CreateCoreWebView2EnvironmentWithOptions, ICoreWebView2Controller, ICoreWebView2Controller2,
    ICoreWebView2Environment,
    ICoreWebView2EnvironmentOptions, ICoreWebView2Settings8,
};
use webview2_com::{
    CoreWebView2EnvironmentOptions, CreateCoreWebView2ControllerCompletedHandler,
    CreateCoreWebView2EnvironmentCompletedHandler,
};
use windows::Win32::Foundation::HWND;
use windows_core::{HSTRING, Interface, PCWSTR};

use super::WebViewHost;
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
pub(super) fn browser_args(f: EngineFlags) -> String {
    let mut switches = BASE_SWITCHES.to_vec();
    if f.gpu_rasterization {
        switches.extend(["--enable-gpu-rasterization", "--enable-zero-copy"]);
    }
    let mut disabled = ALWAYS_DISABLED.to_vec();
    if !f.preload_pages {
        disabled.push("Prerender2");
    }
    if !f.casting {
        disabled.extend(["MediaRouter", "DialMediaRouteProvider"]);
    }
    let mut enabled = Vec::new();
    if f.parallel_downloads {
        enabled.push("ParallelDownloading");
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

/// Everything a controller-completion callback needs, cloned out of the host.
#[derive(Clone)]
pub(super) struct ControllerCtx {
    pub(super) parent: isize,
    pub(super) shared: Rc<RefCell<Shared>>,
    pub(super) shield: Rc<AdblockShield>,
    pub(super) tx: EventTx,
}

impl WebViewHost {
    pub(super) fn create_environment(&mut self) {
        let user_data_dir = crate::model::storage::data_dir().join("WebView2Profile");
        let _ = std::fs::create_dir_all(&user_data_dir);
        let user_data = HSTRING::from(user_data_dir.as_os_str());
        let env_options = CoreWebView2EnvironmentOptions::default();
        // Drop what a plain browser shell doesn't need: crash/domain-reliability reporting,
        // hyperlink-audit pings, sync, on-device ML model downloads, translate and
        // ads-measurement APIs. Prerender and Cast discovery are opt-in (Settings). Component
        // updates, SmartScreen and the background networking it depends on stay on.
        // Back/forward cache and autoplay stay at Chromium defaults.
        // Custom crash reporting keeps crash dumps on this machine instead of sending them
        // to Microsoft through Windows Error Reporting.
        unsafe {
            env_options.set_additional_browser_arguments(browser_args(self.engine));
            env_options.set_is_custom_crash_reporting_enabled(true);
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
        let handler = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(
            move |res, controller| {
                let mut sh = shared.borrow_mut();
                match (res, controller) {
                    (Ok(()), Some(c)) => {
                        unsafe {
                            let _ = c.SetIsVisible(false);
                        }
                        sh.spare = Spare::Ready(c);
                    }
                    _ => sh.spare = Spare::None,
                }
                Ok(())
            },
        ));
        unsafe {
            if env
                .CreateCoreWebView2Controller(HWND(self.parent as *mut c_void), &handler)
                .is_err()
            {
                self.shared.borrow_mut().spare = Spare::None;
            }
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
        unsafe {
            let _ =
                env.CreateCoreWebView2Controller(HWND(self.parent as *mut c_void), &handler);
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
            if let Ok(settings) = webview.Settings() {
                let _ = settings.SetIsStatusBarEnabled(true);
                let _ = settings.SetAreDefaultContextMenusEnabled(true);
                let _ = settings.SetIsZoomControlEnabled(true);
                // Password saving and form autofill are opt-in; SmartScreen stays on.
                apply_autofill(&settings);
                if let Ok(s8) = settings.cast::<ICoreWebView2Settings8>() {
                    let _ = s8.SetIsReputationCheckingRequired(true);
                }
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
            let Some(slot) = sh.slots.get_mut(&tab) else {
                unsafe {
                    let _ = live.controller.Close();
                }
                return;
            };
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
        let args = browser_args(EngineFlags { parallel_downloads: true, ..Default::default() });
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
        let args = browser_args(EngineFlags {
            parallel_downloads: false,
            casting: true,
            preload_pages: true,
            gpu_rasterization: true,
        });
        assert!(!args.contains("Prerender2"));
        assert!(!args.contains("MediaRouter"));
        assert!(args.contains("--enable-gpu-rasterization --enable-zero-copy"));
        assert!(args.contains("AttributionReporting"));
        assert_eq!(count(&args, "--enable-features="), 0);
    }
}

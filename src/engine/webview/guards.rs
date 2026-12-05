//! Anti-redirect guards that sit beside the navigation handler: windows pages open (hosted as
//! tabs so `window.opener` works but redirects stay filterable), `$csp=sandbox` bookkeeping and
//! embedded-frame hooks, the in-page guard script, and drive-by downloads / notification
//! prompts / external-app launches.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_PERMISSION_KIND, COREWEBVIEW2_PERMISSION_KIND_CLIPBOARD_READ,
    COREWEBVIEW2_PERMISSION_KIND_FILE_READ_WRITE, COREWEBVIEW2_PERMISSION_KIND_GEOLOCATION,
    COREWEBVIEW2_PERMISSION_KIND_LOCAL_FONTS,
    COREWEBVIEW2_PERMISSION_KIND_MIDI_SYSTEM_EXCLUSIVE_MESSAGES,
    COREWEBVIEW2_PERMISSION_KIND_MULTIPLE_AUTOMATIC_DOWNLOADS,
    COREWEBVIEW2_PERMISSION_KIND_NOTIFICATIONS, COREWEBVIEW2_PERMISSION_KIND_OTHER_SENSORS,
    COREWEBVIEW2_PERMISSION_KIND_WINDOW_MANAGEMENT, COREWEBVIEW2_PERMISSION_STATE_DENY,
    ICoreWebView2, ICoreWebView2_4, ICoreWebView2_18, ICoreWebView2Controller,
    ICoreWebView2Environment, ICoreWebView2Frame, ICoreWebView2Frame2, ICoreWebView2Frame7,
    ICoreWebView2NavigationStartingEventArgs, ICoreWebView2NewWindowRequestedEventArgs,
};
use webview2_com::{
    AddScriptToExecuteOnDocumentCreatedCompletedHandler,
    CreateCoreWebView2ControllerCompletedHandler,
    FrameChildFrameCreatedEventHandler, FrameCreatedEventHandler,
    FrameNavigationStartingEventHandler, LaunchingExternalUriSchemeEventHandler,
    PermissionRequestedEventHandler, take_pwstr,
};
use windows_core::{BOOL, HSTRING, Interface, PCWSTR, PWSTR};

use super::controller::{POPUP_ID_BASE, Slot, Spare, TabNav};
use super::environment::ControllerCtx;
use super::handlers::remove_script;
use super::{EventTx, WebEvent};
use crate::model::permissions::PermKind;
use crate::engine::adblock::{AdblockShield, Verdict};

/// See `assets/filters/guard.js`.
const GUARD_JS: &str = include_str!("../../../assets/filters/guard.js");
/// See `assets/filters/media.js`: reports the main video's playback position to the host.
pub(super) const MEDIA_JS: &str = include_str!("../../../assets/filters/media.js");
use crate::engine::telemetry;

/// A click this recent is what a script-opened window is compared against.
pub(super) const CLICK_WINDOW: Duration = Duration::from_millis(600);
/// A popup followed by a cross-site navigation of the opener within this long is a tab-under.
pub(super) const TAB_UNDER_WINDOW: Duration = Duration::from_millis(500);

pub(super) fn host_of(url: &str) -> Option<String> {
    url::Url::parse(url).ok()?.host_str().map(str::to_ascii_lowercase)
}

pub(super) fn is_web(url: &str) -> bool {
    let lower = url.trim_start().to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

pub(super) fn within(at: Option<Instant>, window: Duration) -> bool {
    at.is_some_and(|t| t.elapsed() < window)
}

/// Registers `script` for every new document; `done` gets the script id (or `None`).
pub(super) fn add_script(
    webview: &ICoreWebView2,
    script: &str,
    done: impl FnOnce(Option<String>) + 'static,
) {
    let mut done = Some(done);
    let handler = AddScriptToExecuteOnDocumentCreatedCompletedHandler::create(Box::new(
        move |res, id| {
            if let Some(done) = done.take() {
                done(res.is_ok().then_some(id));
            }
            Ok(())
        },
    ));
    let script = HSTRING::from(script);
    unsafe {
        let _ = webview.AddScriptToExecuteOnDocumentCreated(PCWSTR(script.as_ptr()), &handler);
    }
}

/// Adds or removes the page guard script (history-flood, dialog-loop and click reporting).
pub(super) fn set_guard_script(webview: &ICoreWebView2, nav: &Rc<TabNav>, enabled: bool) {
    nav.guard_on.set(enabled);
    if let Some(id) = nav.guard_script.borrow_mut().take() {
        remove_script(webview, &id);
    }
    if !enabled {
        return;
    }
    let nav = Rc::clone(nav);
    let wv = webview.clone();
    let script = GUARD_JS.replace("__TELEMETRY__", if telemetry::enabled() { "true" } else { "false" });
    add_script(webview, &script, move |id| {
        let Some(id) = id else { return };
        if nav.guard_on.get() && nav.guard_script.borrow().is_none() {
            *nav.guard_script.borrow_mut() = Some(id);
        } else {
            remove_script(&wv, &id);
        }
    });
}

/// A new top-level page starts: forget the previous page's frames and their scripts.
pub(super) fn reset_page_state(nav: &TabNav) {
    nav.sandbox.borrow_mut().clear();
    nav.frame_gen.set(nav.frame_gen.get() + 1);
    let scripts = std::mem::take(&mut *nav.frame_scripts.borrow_mut());
    if let Some(wv) = nav.webview.borrow().clone() {
        for (_, id) in scripts.iter().filter(|(_, id)| !id.is_empty()) {
            remove_script(&wv, id);
        }
    }
}

/// Everything a frame event needs; cloned into each frame's handlers.
#[derive(Clone)]
pub(super) struct FrameCtx {
    pub(super) shield: Rc<AdblockShield>,
    pub(super) nav: Rc<TabNav>,
    pub(super) source: Rc<RefCell<String>>,
    pub(super) tab: u64,
}

/// Watches every embedded frame (recursively): filters its navigations as sub-documents,
/// records `$csp=sandbox` policies, and gives it its own site's scriptlets and cosmetic rules.
pub(super) fn hook_frames(webview: &ICoreWebView2, cx: FrameCtx) {
    let Ok(wv4) = webview.cast::<ICoreWebView2_4>() else {
        return;
    };
    let mut token = 0i64;
    let handler = FrameCreatedEventHandler::create(Box::new(move |_, args| {
        if let Some(frame) = args.and_then(|a| unsafe { a.Frame() }.ok()) {
            hook_frame(&frame, &cx);
        }
        Ok(())
    }));
    unsafe {
        let _ = wv4.add_FrameCreated(&handler, &mut token);
    }
}

fn hook_frame(frame: &ICoreWebView2Frame, cx: &FrameCtx) {
    let mut token = 0i64;
    if let Ok(frame2) = frame.cast::<ICoreWebView2Frame2>() {
        let cx = cx.clone();
        let handler = FrameNavigationStartingEventHandler::create(Box::new(move |_, args| {
            if let Some(args) = args {
                frame_navigating(&cx, &args);
            }
            Ok(())
        }));
        unsafe {
            let _ = frame2.add_NavigationStarting(&handler, &mut token);
        }
    }
    if let Ok(frame7) = frame.cast::<ICoreWebView2Frame7>() {
        let cx = cx.clone();
        let handler = FrameChildFrameCreatedEventHandler::create(Box::new(move |_, args| {
            if let Some(child) = args.and_then(|a| unsafe { a.Frame() }.ok()) {
                hook_frame(&child, &cx);
            }
            Ok(())
        }));
        unsafe {
            let _ = frame7.add_FrameCreated(&handler, &mut token);
        }
    }
}

fn frame_navigating(cx: &FrameCtx, args: &ICoreWebView2NavigationStartingEventArgs) {
    let mut uri = PWSTR::null();
    if unsafe { args.Uri(&mut uri) }.is_err() {
        return;
    }
    let uri = take_pwstr(uri);
    let page = cx.source.borrow().clone();
    if !is_web(&uri) || !cx.shield.is_enabled() || cx.shield.site_disabled(&page) {
        return;
    }
    let verdict = cx.shield.check(&uri, &page, "subdocument", "GET");
    telemetry::log!(
        cx.tab,
        "FRAME-NAV",
        format_args!("uri={uri:?} page={page:?} => {}", if verdict == Verdict::Block { "BLOCK" } else { "allow" }),
    );
    if verdict == Verdict::Block {
        unsafe {
            let _ = args.SetCancel(true);
        }
        return;
    }
    let Some(host) = host_of(&uri) else { return };
    if let Some(policy) = cx.shield.sandbox_policy(&uri, &page, true) {
        cx.nav.sandbox.borrow_mut().insert(host.clone(), policy);
    }
    let Some(cosmetic) = cx.shield.cosmetic_page(&uri, true) else {
        return;
    };
    {
        let mut scripts = cx.nav.frame_scripts.borrow_mut();
        if scripts.len() >= 16 || scripts.iter().any(|(h, _)| *h == host) {
            return;
        }
        scripts.push((host.clone(), String::new()));
    }
    let Some(wv) = cx.nav.webview.borrow().clone() else {
        return;
    };
    let nav = Rc::clone(&cx.nav);
    let generation = nav.frame_gen.get();
    let wv2 = wv.clone();
    add_script(&wv, &cosmetic.script, move |id| {
        let mut scripts = nav.frame_scripts.borrow_mut();
        match id {
            Some(id) if nav.frame_gen.get() == generation => {
                if let Some(entry) = scripts.iter_mut().find(|(h, _)| *h == host) {
                    entry.1 = id;
                }
            }
            Some(id) => remove_script(&wv2, &id),
            None => scripts.retain(|(h, _)| *h != host),
        }
    });
}

/// Schemes pages may open without a gesture (app launchers people expect to start by themselves).
const AUTO_LAUNCH_OK: [&str; 8] = [
    "mailto", "tel", "sms", "zoommtg", "zoomus", "msteams", "slack", "webex",
];

const RISKY_DOWNLOADS: [&str; 18] = [
    "exe", "msi", "bat", "cmd", "ps1", "scr", "iso", "zip", "jar", "apk", "dmg", "vbs", "lnk",
    "hta", "msix", "appx", "rar", "7z",
];

pub(super) fn risky_download(url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(url) else {
        return false;
    };
    let name = parsed.path().rsplit('/').next().unwrap_or("");
    name.rsplit_once('.')
        .is_some_and(|(_, ext)| RISKY_DOWNLOADS.contains(&ext.to_ascii_lowercase().as_str()))
}

/// Builds lightweight per-frame JS privacy hardening injected in Incognito documents.
fn incognito_privacy_script(gpc: bool, anti_fp: bool) -> String {
    let mut body = String::from("(function(){if(document.contentType==='application/pdf')return;try{");
    if gpc {
        body.push_str(
            "Object.defineProperty(Navigator.prototype,'globalPrivacyControl',{get:function(){return true;},configurable:true});",
        );
    }
    if anti_fp {
        body.push_str(
            "Object.defineProperty(Navigator.prototype,'hardwareConcurrency',{get:function(){return 4;},configurable:true});\
             if('deviceMemory' in Navigator.prototype){Object.defineProperty(Navigator.prototype,'deviceMemory',{get:function(){return 4;},configurable:true});}\
             if('getBattery' in Navigator.prototype){Navigator.prototype.getBattery=function(){return Promise.reject(new DOMException('Blocked in Incognito','NotAllowedError'));};}\
             ['usb','bluetooth','hid','serial'].forEach(function(k){if(k in Navigator.prototype){try{Object.defineProperty(Navigator.prototype,k,{get:function(){return undefined;},configurable:true});}catch(_){}}});",
        );
    }
    body.push_str("}catch(_){}})();");
    body
}

/// Notification prompts nobody asked for, sensitive permissions in Incognito, external-app
/// launches, and lightweight anti-fingerprinting / GPC JS injection.
pub(super) fn register_extra_guards(
    webview: &ICoreWebView2,
    shield: &Rc<AdblockShield>,
    source: &Rc<RefCell<String>>,
    net: &super::IncognitoNetConfig,
    tab: u64,
    tx: &EventTx,
) {
    super::permissions::clear_legacy_denials(webview);
    super::permissions::hook_notifications(webview, tab, tx);
    let mut token = 0i64;
    let incognito = net.incognito;
    let proxied = net.tor || net.proxy.is_some();
    unsafe {
        if incognito && (net.gpc_and_referer || net.anti_fingerprint) {
            let js = HSTRING::from(incognito_privacy_script(
                net.gpc_and_referer,
                net.anti_fingerprint,
            ));
            let handler =
                AddScriptToExecuteOnDocumentCreatedCompletedHandler::create(Box::new(|_, _| {
                    Ok(())
                }));
            let _ = webview.AddScriptToExecuteOnDocumentCreated(PCWSTR(js.as_ptr()), &handler);
        }

        {
            let shield = Rc::clone(shield);
            let source = Rc::clone(source);
            let tx = tx.clone();
            let handler = PermissionRequestedEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else { return Ok(()) };
                let mut kind = COREWEBVIEW2_PERMISSION_KIND::default();
                let mut user = BOOL(0);
                let _ = args.PermissionKind(&mut kind);
                let _ = args.IsUserInitiated(&mut user);
                if incognito
                    && matches!(
                        kind,
                        COREWEBVIEW2_PERMISSION_KIND_NOTIFICATIONS
                            | COREWEBVIEW2_PERMISSION_KIND_GEOLOCATION
                            | COREWEBVIEW2_PERMISSION_KIND_CLIPBOARD_READ
                            | COREWEBVIEW2_PERMISSION_KIND_LOCAL_FONTS
                            | COREWEBVIEW2_PERMISSION_KIND_OTHER_SENSORS
                            | COREWEBVIEW2_PERMISSION_KIND_MIDI_SYSTEM_EXCLUSIVE_MESSAGES
                            | COREWEBVIEW2_PERMISSION_KIND_FILE_READ_WRITE
                            | COREWEBVIEW2_PERMISSION_KIND_MULTIPLE_AUTOMATIC_DOWNLOADS
                            | COREWEBVIEW2_PERMISSION_KIND_WINDOW_MANAGEMENT
                    )
                {
                    let _ = args.SetState(COREWEBVIEW2_PERMISSION_STATE_DENY);
                    return Ok(());
                }
                // Everything else the browser can ask about goes to the user (or to what they
                // saved). A notification request nobody clicked for ("Click Allow to continue"
                // traps) waits quietly instead of being refused: refusing is remembered by the
                // engine, which left sites like WhatsApp unable to ask again.
                if let Some(kind) = super::permissions::kind_from_web(kind) {
                    let quiet = kind == PermKind::Notifications
                        && !user.as_bool()
                        && shield.is_enabled()
                        && !shield.site_disabled(&source.borrow());
                    super::permissions::on_request(tab, &tx, kind, quiet, &args);
                }
                Ok(())
            }));
            let _ = webview.add_PermissionRequested(&handler, &mut token);
        }

        if let Ok(wv18) = webview.cast::<ICoreWebView2_18>() {
            let shield = Rc::clone(shield);
            let source = Rc::clone(source);
            let handler = LaunchingExternalUriSchemeEventHandler::create(Box::new(
                move |_, args| {
                    let Some(args) = args else { return Ok(()) };
                    // Never allow external apps to launch from a Tor or proxied window: they
                    // bypass the browser tunnel and can leak the user's real IP address.
                    if proxied {
                        let _ = args.SetCancel(true);
                        return Ok(());
                    }
                    let mut user = BOOL(0);
                    let mut uri = PWSTR::null();
                    let _ = args.IsUserInitiated(&mut user);
                    if args.Uri(&mut uri).is_err() || user.as_bool() {
                        return Ok(());
                    }
                    let uri = take_pwstr(uri);
                    let scheme = uri.split(':').next().unwrap_or("").to_ascii_lowercase();
                    if shield.is_enabled()
                        && !shield.site_disabled(&source.borrow())
                        && !AUTO_LAUNCH_OK.contains(&scheme.as_str())
                    {
                        let _ = args.SetCancel(true);
                    }
                    Ok(())
                },
            ));
            let _ = wv18.add_LaunchingExternalUriScheme(&handler, &mut token);
        }
    }
}

impl ControllerCtx {
    /// Hosts the window `args` asks for as a new tab of its own, so `window.opener` keeps
    /// working (OAuth, payment, print windows) while every navigation in it still goes
    /// through the redirect guard with the opener as the initiator. `false` means nothing was
    /// taken over and the caller falls back to opening a plain tab.
    pub(super) fn host_popup(
        &self,
        env: &ICoreWebView2Environment,
        opener: u64,
        opener_url: &str,
        uri: &str,
        args: &ICoreWebView2NewWindowRequestedEventArgs,
    ) -> bool {
        let Ok(deferral) = (unsafe { args.GetDeferral() }) else {
            return false;
        };
        let web = is_web(uri);
        let id = {
            let mut sh = self.shared.borrow_mut();
            sh.next_popup += 1;
            POPUP_ID_BASE + sh.next_popup
        };
        telemetry::log!(
            opener,
            "POPUP-HOSTED",
            format_args!("new_tab={id} uri={uri:?} opener_url={opener_url:?}"),
        );
        let nav = Rc::new(TabNav::default());
        nav.popup_child.set(true);
        // The runtime loads the (already vetted) target itself, so that first hop is let
        // through; its redirect hops and any later navigation are guarded.
        if web {
            *nav.popup_first.borrow_mut() = Some(uri.to_string());
        }
        self.shared.borrow_mut().slots.insert(
            id,
            Slot {
                live: None,
                pending_url: None,
                bounds: None,
                visible: false,
                hold: None,
                hidden_since: Some(Instant::now()),
                demoted: false,
                suspended: false,
                source: Rc::new(RefCell::new(opener_url.to_string())),
                nav,
            },
        );
        let _ = self.tx.send(WebEvent::PopupOpened {
            tab: id,
            opener,
            url: if web { uri.to_string() } else { "about:blank".into() },
        });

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
        if let Some(controller) = spare {
            self.finish_popup(env, id, args, &deferral, Some(controller));
            self.ensure_spare(env);
            return true;
        }
        let ctx = self.clone();
        let env2 = env.clone();
        let args2 = args.clone();
        let spare_deferral = deferral.clone();
        let handler = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(
            move |res, controller| {
                let controller = if res.is_ok() { controller } else { None };
                ctx.finish_popup(&env2, id, &args2, &deferral, controller);
                Ok(())
            },
        ));
        let started = self.create_raw_controller(env, &handler);
        if started.is_err() {
            // The handler never runs: release the event ourselves; the page gets no window.
            self.shared.borrow_mut().slots.remove(&id);
            let _ = self.tx.send(WebEvent::CloseRequested(id));
            unsafe {
                let _ = args.SetHandled(true);
                let _ = spare_deferral.Complete();
            }
        }
        true
    }

    fn finish_popup(
        &self,
        env: &ICoreWebView2Environment,
        id: u64,
        args: &ICoreWebView2NewWindowRequestedEventArgs,
        deferral: &webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Deferral,
        controller: Option<ICoreWebView2Controller>,
    ) {
        let mut hosted = false;
        if let Some(controller) = controller {
            // `attach` registers every handler before the page gets the window.
            self.attach(env, id, controller.clone());
            if self.shared.borrow().slots.contains_key(&id)
                && let Ok(webview) = unsafe { controller.CoreWebView2() }
            {
                unsafe {
                    hosted = args.SetNewWindow(&webview).is_ok();
                    let _ = args.SetHandled(true);
                }
            }
        }
        if !hosted {
            if let Some(slot) = self.shared.borrow_mut().slots.remove(&id)
                && let Some(live) = slot.live
            {
                unsafe {
                    let _ = live.controller.Close();
                }
            }
            let _ = self.tx.send(WebEvent::CloseRequested(id));
            unsafe {
                let _ = args.SetHandled(true);
            }
        }
        unsafe {
            let _ = deferral.Complete();
        }
    }
}

#[cfg(test)]
mod tests {
    /// Runs the behavioural tests for `assets/filters/guard.js` (`tools/guard.test.mjs`, a fake DOM
    /// under Node's built-in test runner). They are skipped when Node is not installed, except
    /// in CI where it must be present.
    #[test]
    fn guard_js_behaviour() {
        let root = env!("CARGO_MANIFEST_DIR");
        let out = std::process::Command::new("node")
            .args(["--test", &format!("{root}/tools/guard.test.mjs")])
            .output();
        match out {
            Ok(out) => assert!(
                out.status.success(),
                "guard.js tests failed:\n{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            ),
            Err(e) if std::env::var_os("CI").is_none() => {
                eprintln!("skipping guard.js tests: node not available ({e})");
            }
            Err(e) => panic!("node is required for the guard.js tests in CI: {e}"),
        }
    }
}

//! Chrome DevTools Protocol tap, with two jobs:
//!
//! - Network blocking: every web request of a tab, including those of cross-process iframes and
//!   workers (auto-attached as child sessions), is paused with `Fetch.requestPaused` and answered
//!   from the ad shield. This works at the browser level, so it does not depend on WebView2's own
//!   `WebResourceRequested` event (which some runtimes never raise).
//! - Telemetry (only while `telemetry::enabled()`): every request (with the script that started
//!   it), frame, popup, dialog, download, lifecycle and console event.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use std::borrow::Cow;

use serde::Deserialize;
use serde_json::{Value, json};
use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_WEB_RESOURCE_CONTEXT, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT,
    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_EVENT_SOURCE, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FETCH,
    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_IMAGE, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_OTHER,
    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_PING, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_SCRIPT,
    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_XML_HTTP_REQUEST, ICoreWebView2, ICoreWebView2_11,
    ICoreWebView2DevToolsProtocolEventReceivedEventArgs2,
};
use webview2_com::{
    CallDevToolsProtocolMethodCompletedHandler, DevToolsProtocolEventReceivedEventHandler,
    take_pwstr,
};
use windows_core::{HSTRING, Interface, PCWSTR, PWSTR};

use super::{EventTx, WebEvent};
use crate::engine::adblock::{AdblockShield, Verdict};
use crate::engine::telemetry;
use crate::model::blocklog::BlockKind;

/// What the network blocker needs for one tab.
pub(super) struct NetShield {
    pub shield: Rc<AdblockShield>,
    /// URL of the page the tab is showing (what requests are judged against).
    pub source: Rc<RefCell<String>>,
    pub tx: EventTx,
    /// Frame ids of sub-frames, so their documents are filtered but the page itself never is.
    subframes: RefCell<HashSet<String>>,
    /// Attached child sessions (frames, workers) and whether each is a frame, so the tap's
    /// domains can be switched on or off for them at runtime.
    sessions: RefCell<HashMap<String, bool>>,
}

impl NetShield {
    pub fn new(shield: Rc<AdblockShield>, source: Rc<RefCell<String>>, tx: EventTx) -> Self {
        Self {
            shield,
            source,
            tx,
            subframes: RefCell::new(HashSet::new()),
            sessions: RefCell::new(HashMap::new()),
        }
    }
}

thread_local! {
    static NET: RefCell<HashMap<u64, Rc<NetShield>>> = RefCell::new(HashMap::new());
    /// Listeners of the telemetry-only events, per tab; present only while telemetry is on.
    static TAP_TOKENS: RefCell<HashMap<u64, Vec<(&'static str, i64)>>> = RefCell::new(HashMap::new());
}

fn net_for(tab: u64) -> Option<Rc<NetShield>> {
    NET.with(|n| n.borrow().get(&tab).cloned())
}

const EVENTS: [&str; 31] = [
    "Fetch.requestPaused",
    "Target.attachedToTarget",
    "Target.detachedFromTarget",
    "Target.targetCreated",
    "Target.targetDestroyed",
    "Target.targetInfoChanged",
    "Network.requestWillBeSent",
    "Network.responseReceived",
    "Network.loadingFailed",
    "Page.frameAttached",
    "Page.frameDetached",
    "Page.frameNavigated",
    "Page.frameRequestedNavigation",
    "Page.frameStartedLoading",
    "Page.frameStoppedLoading",
    "Page.frameScheduledNavigation",
    "Page.frameClearedScheduledNavigation",
    "Page.navigatedWithinDocument",
    "Page.windowOpen",
    "Page.javascriptDialogOpening",
    "Page.downloadWillBegin",
    "Page.lifecycleEvent",
    "Page.documentOpened",
    "Page.fileChooserOpened",
    "Runtime.consoleAPICalled",
    "Runtime.exceptionThrown",
    "Log.entryAdded",
    "Inspector.targetCrashed",
    "Network.webSocketCreated",
    "Network.eventSourceMessageReceived",
    "Page.interstitialShown",
];

/// The only events the blocker itself needs.
const NET_EVENTS: [&str; 5] = [
    "Target.attachedToTarget",
    "Target.detachedFromTarget",
    "Page.frameAttached",
    "Page.frameDetached",
    "Fetch.requestPaused",
];

/// Only the resource types a filter list can act on are held for a verdict. Stylesheets, fonts,
/// media and the like are the bulk of a page's requests and each held request is a UI-thread
/// round trip, so they go straight to the network.
const FETCH_ENABLE: (&str, &str) = (
    "Fetch.enable",
    r#"{"patterns":[
{"urlPattern":"http*","resourceType":"Document"},
{"urlPattern":"http*","resourceType":"Script"},
{"urlPattern":"http*","resourceType":"XHR"},
{"urlPattern":"http*","resourceType":"Fetch"},
{"urlPattern":"http*","resourceType":"Image"},
{"urlPattern":"http*","resourceType":"Ping"},
{"urlPattern":"http*","resourceType":"EventSource"},
{"urlPattern":"http*","resourceType":"Other"}]}"#,
);

/// Whether the CDP blocker already judges requests of this `WebResourceRequested` context, so
/// the event handler must not run the shield on them a second time. False when CDP is turned
/// off (`TERSE_NO_CDP`) so the event keeps blocking on its own.
pub(super) fn covers(ctx: COREWEBVIEW2_WEB_RESOURCE_CONTEXT) -> bool {
    static CDP_ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *CDP_ON.get_or_init(|| std::env::var_os("TERSE_NO_CDP").is_none())
        && matches!(
            ctx,
            COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT
                | COREWEBVIEW2_WEB_RESOURCE_CONTEXT_SCRIPT
                | COREWEBVIEW2_WEB_RESOURCE_CONTEXT_XML_HTTP_REQUEST
                | COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FETCH
                | COREWEBVIEW2_WEB_RESOURCE_CONTEXT_IMAGE
                | COREWEBVIEW2_WEB_RESOURCE_CONTEXT_PING
                | COREWEBVIEW2_WEB_RESOURCE_CONTEXT_EVENT_SOURCE
                | COREWEBVIEW2_WEB_RESOURCE_CONTEXT_OTHER
        )
}

/// The few fields of a `Fetch.requestPaused` event the blocker reads. These events fire for
/// every held request on the UI thread, so they are parsed straight into this instead of a
/// full `serde_json::Value` tree.
#[derive(Deserialize)]
struct Paused<'a> {
    #[serde(rename = "requestId", borrow, default)]
    request_id: Cow<'a, str>,
    #[serde(rename = "frameId", borrow, default)]
    frame_id: Cow<'a, str>,
    #[serde(rename = "resourceType", borrow, default)]
    resource_type: Cow<'a, str>,
    #[serde(borrow)]
    request: PausedRequest<'a>,
}

#[derive(Deserialize)]
struct PausedRequest<'a> {
    #[serde(borrow, default)]
    url: Cow<'a, str>,
    #[serde(borrow, default)]
    method: Cow<'a, str>,
}

/// `{"requestId":..}` plus an optional extra member, without building a `Value`.
fn request_params(rid: &str, extra: &str) -> String {
    let rid = serde_json::to_string(rid).unwrap_or_else(|_| "\"\"".into());
    format!(r#"{{"requestId":{rid}{extra}}}"#)
}

/// Failures that are expected races, not bugs: a page that aborts or navigates cancels its
/// paused requests before the answer arrives (`Invalid InterceptionId`), and a short-lived
/// target can detach before a call reaches it (`Session with given id not found`).
fn is_benign_race(method: &str, out: &str) -> bool {
    out.contains("Session with given id not found")
        || out.contains("-32001")
        || (matches!(
            method,
            "Fetch.continueRequest" | "Fetch.failRequest" | "Fetch.fulfillRequest"
        ) && (out.contains("Invalid InterceptionId") || out.contains("-32602")))
}

/// Extra domains the telemetry tap needs on the page and on every auto-attached frame session.
const TAP_ON: [(&str, &str); 4] = [
    ("Network.enable", "{}"),
    ("Page.setLifecycleEventsEnabled", r#"{"enabled":true}"#),
    ("Runtime.enable", "{}"),
    ("Log.enable", "{}"),
];

const TAP_OFF: [(&str, &str); 4] = [
    ("Network.disable", "{}"),
    ("Page.setLifecycleEventsEnabled", r#"{"enabled":false}"#),
    ("Runtime.disable", "{}"),
    ("Log.disable", "{}"),
];

/// New frames and workers start paused so the blocker is in place before their first request;
/// each is resumed with `Runtime.runIfWaitingForDebugger` once set up.
const AUTO_ATTACH: &str =
    r#"{"autoAttach":true,"waitForDebuggerOnStart":true,"flatten":true}"#;

fn call(wv: &ICoreWebView2, session: &str, tab: u64, method: &'static str, params: &str) {
    call_then(wv, session, tab, method, params, || {});
}

fn call_then(
    wv: &ICoreWebView2,
    session: &str,
    tab: u64,
    method: &'static str,
    params: &str,
    after: impl FnOnce() + 'static,
) {
    let m = HSTRING::from(method);
    let p = HSTRING::from(params);
    let mut after = Some(after);
    let done = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |res, out| {
        if res.is_err() {
            // Races stay in the context ring (a dump still shows them) but never reach disk.
            let kind = if is_benign_race(method, &out) { "CDP-RACE" } else { "CDP-ERR" };
            telemetry::log!(tab, kind, format_args!("{method} failed: {out}"));
        }
        if let Some(f) = after.take() {
            f();
        }
        Ok(())
    }));
    let sent = unsafe {
        if session.is_empty() {
            wv.CallDevToolsProtocolMethod(PCWSTR(m.as_ptr()), PCWSTR(p.as_ptr()), &done)
        } else if let Ok(wv11) = wv.cast::<ICoreWebView2_11>() {
            let s = HSTRING::from(session);
            wv11.CallDevToolsProtocolMethodForSession(
                PCWSTR(s.as_ptr()),
                PCWSTR(m.as_ptr()),
                PCWSTR(p.as_ptr()),
                &done,
            )
        } else {
            return;
        }
    };
    if sent.is_err() {
        telemetry::log!(tab, "CDP-ERR", format_args!("{method} dispatch failed"));
    }
}

/// Turns Chromium's automatic dark rendering of light pages on or off for one tab.
pub(super) fn set_auto_dark(webview: &ICoreWebView2, tab: u64, on: bool) {
    if std::env::var_os("TERSE_NO_CDP").is_some() {
        return;
    }
    let params = if on { r#"{"enabled":true}"# } else { "{}" };
    call(webview, "", tab, "Emulation.setAutoDarkModeOverride", params);
}

/// Listens to one DevTools event of a tab; returns the token that removes the listener.
fn subscribe(webview: &ICoreWebView2, tab: u64, name: &'static str) -> Option<i64> {
    let receiver = unsafe {
        let n = HSTRING::from(name);
        webview.GetDevToolsProtocolEventReceiver(PCWSTR(n.as_ptr()))
    }
    .ok()?;
    let handler = DevToolsProtocolEventReceivedEventHandler::create(Box::new(move |sender, args| {
        let (Some(wv), Some(args)) = (sender, args) else {
            return Ok(());
        };
        let _perf = crate::perf::scope(name, 0);
        let tap = telemetry::enabled();
        if !tap && !NET_EVENTS.contains(&name) {
            return Ok(());
        }
        let hot = name == "Fetch.requestPaused";
        let mut json = PWSTR::null();
        let _pj = crate::perf::scope("cdp.read-json", 0);
        if unsafe { args.ParameterObjectAsJson(&mut json) }.is_err() {
            return Ok(());
        }
        let json = take_pwstr(json);
        drop(_pj);
        let mut session = String::new();
        if let Ok(a2) = args.cast::<ICoreWebView2DevToolsProtocolEventReceivedEventArgs2>() {
            let mut s = PWSTR::null();
            if unsafe { a2.SessionId(&mut s) }.is_ok() {
                session = take_pwstr(s);
            }
        }
        if hot {
            let paused = {
                let _p = crate::perf::scope("cdp.parse", json.len() as u32);
                serde_json::from_str::<Paused>(&json)
            };
            if let Ok(paused) = paused {
                on_request_paused(&wv, tab, &session, &paused);
            }
            return Ok(());
        }
        let parsed = {
            let _p = crate::perf::scope("cdp.parse", json.len() as u32);
            serde_json::from_str::<Value>(&json)
        };
        if let Ok(v) = parsed {
            on_event(&wv, tab, name, &session, &v, tap);
        }
        Ok(())
    }));
    let mut token = 0i64;
    unsafe { receiver.add_DevToolsProtocolEventReceived(&handler, &mut token) }.ok()?;
    Some(token)
}

/// Subscribes the telemetry-only events of a tab (idempotent).
fn subscribe_tap(webview: &ICoreWebView2, tab: u64) {
    if TAP_TOKENS.with(|t| t.borrow().contains_key(&tab)) {
        return;
    }
    let tokens: Vec<(&'static str, i64)> = EVENTS
        .iter()
        .filter(|n| !NET_EVENTS.contains(n))
        .filter_map(|&n| subscribe(webview, tab, n).map(|t| (n, t)))
        .collect();
    TAP_TOKENS.with(|t| t.borrow_mut().insert(tab, tokens));
}

/// Removes the telemetry-only listeners of a tab, so those events are no longer delivered.
fn unsubscribe_tap(webview: &ICoreWebView2, tab: u64) {
    let Some(tokens) = TAP_TOKENS.with(|t| t.borrow_mut().remove(&tab)) else { return };
    for (name, token) in tokens {
        unsafe {
            let n = HSTRING::from(name);
            if let Ok(receiver) = webview.GetDevToolsProtocolEventReceiver(PCWSTR(n.as_ptr())) {
                let _ = receiver.remove_DevToolsProtocolEventReceived(token);
            }
        }
    }
}

/// Starts the tap for one tab's WebView.
pub(super) fn attach(webview: &ICoreWebView2, tab: u64, net: NetShield) {
    let tap_allowed = std::env::var_os("TERSE_NO_CDP").is_none();
    let tap = telemetry::enabled() && tap_allowed;
    NET.with(|n| n.borrow_mut().insert(tab, Rc::new(net)));
    // Only the blocker's events are subscribed while telemetry is off, so the tap costs the
    // browser nothing: no callbacks, no JSON, no parsing.
    for &name in &NET_EVENTS {
        subscribe(webview, tab, name);
    }
    if tap {
        subscribe_tap(webview, tab);
    }
    if tap {
        call(webview, "", tab, "Target.setDiscoverTargets", r#"{"discover":true}"#);
    }
    call(webview, "", tab, "Target.setAutoAttach", AUTO_ATTACH);
    enable_domains(webview, "", tab, tap);
}

/// Switches on the domains a session needs: the blocker's own, plus the tap's when telemetry is on.
fn enable_domains(wv: &ICoreWebView2, session: &str, tab: u64, tap: bool) {
    call(wv, session, tab, FETCH_ENABLE.0, FETCH_ENABLE.1);
    call(wv, session, tab, "Page.enable", "{}");
    if tap {
        for (method, params) in TAP_ON {
            call(wv, session, tab, method, params);
        }
    }
}

/// Switches the telemetry tap on or off for a tab that is already attached, including its
/// frame and worker sessions. The blocker's own domains stay on.
pub(super) fn set_tap(webview: &ICoreWebView2, tab: u64, on: bool) {
    if std::env::var_os("TERSE_NO_CDP").is_some() {
        return;
    }
    let Some(net) = net_for(tab) else { return };
    if on {
        subscribe_tap(webview, tab);
    } else {
        unsubscribe_tap(webview, tab);
    }
    let discover = if on { r#"{"discover":true}"# } else { r#"{"discover":false}"# };
    call(webview, "", tab, "Target.setDiscoverTargets", discover);
    tap_domains(webview, "", tab, true, on);
    for (sid, frame) in net.sessions.borrow().iter() {
        tap_domains(webview, sid, tab, *frame, on);
    }
}

fn tap_domains(wv: &ICoreWebView2, session: &str, tab: u64, frame: bool, on: bool) {
    if !frame {
        call(wv, session, tab, if on { "Network.enable" } else { "Network.disable" }, "{}");
        return;
    }
    for (method, params) in if on { TAP_ON } else { TAP_OFF } {
        call(wv, session, tab, method, params);
    }
}

/// CDP resource type to the names the filter engine knows.
fn engine_type(cdp: &str) -> &'static str {
    match cdp {
        "Stylesheet" => "stylesheet",
        "Image" => "image",
        "Media" => "media",
        "Font" => "font",
        "Script" => "script",
        "XHR" | "Fetch" | "EventSource" | "Prefetch" => "xmlhttprequest",
        "Ping" | "CSPViolationReport" => "ping",
        "WebSocket" => "websocket",
        "Document" => "subdocument",
        _ => "other",
    }
}

/// Answers one paused request: pass it on, fail it, or fulfil it with a neutered stand-in.
fn on_request_paused(wv: &ICoreWebView2, tab: u64, session: &str, v: &Paused) {
    let rid = &*v.request_id;
    if rid.is_empty() {
        return;
    }
    let proceed = |wv: &ICoreWebView2| {
        call(wv, session, tab, "Fetch.continueRequest", &request_params(rid, ""));
    };
    let Some(net) = net_for(tab) else { return proceed(wv) };
    let url = &*v.request.url;
    let rtype = &*v.resource_type;
    // The page itself, internal schemes, and any top-level document are never blocked. (It must
    // not be held either: WebView2 completes script registrations only while that request runs.)
    if rtype == "Preflight"
        || (!url.starts_with("http://") && !url.starts_with("https://"))
        || (rtype == "Document" && !net.subframes.borrow().contains(&*v.frame_id))
    {
        return proceed(wv);
    }
    let page = net.source.borrow().clone();
    if page.is_empty() || url == page {
        return proceed(wv);
    }
    let method = match &*v.request.method {
        "" => "GET",
        m => m,
    };
    let verdict = {
        let _p = crate::perf::scope("shield.check", url.len() as u32);
        net.shield.check(url, &page, engine_type(rtype), method)
    };
    if telemetry::enabled() {
        static EVENTS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = EVENTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if n < 30 || n % 200 == 0 {
            telemetry::log!(
                tab,
                "SHIELD-EVT",
                format_args!(
                    "n={n} rules={} verdict={} type={rtype} url={:?} page={page:?}",
                    net.shield.rule_count(),
                    match &verdict {
                        Verdict::Allow => "allow",
                        Verdict::Block => "block",
                        Verdict::Redirect { .. } => "redirect",
                    },
                    cut(url, 200)
                ),
            );
        }
    }
    let _p = crate::perf::scope("cdp.respond", 0);
    match verdict {
        Verdict::Allow => proceed(wv),
        Verdict::Block => {
            telemetry::log!(
                tab,
                "SHIELD-BLOCK",
                format_args!("{method} type={rtype} url={:?} page={page:?}", cut(url, 300)),
            );
            let _ = net.tx.send(WebEvent::AdBlocked(tab));
            log_block(&net, BlockKind::Blocked, url, rtype, &page);
            call(
                wv,
                session,
                tab,
                "Fetch.failRequest",
                &request_params(rid, r#","errorReason":"BlockedByClient""#),
            );
        }
        Verdict::Redirect { mime, body } => {
            telemetry::log!(
                tab,
                "SHIELD-BLOCK",
                format_args!("{method} type={rtype} surrogate={mime} url={:?}", cut(url, 300)),
            );
            let _ = net.tx.send(WebEvent::AdBlocked(tab));
            log_block(&net, BlockKind::Replaced, url, rtype, &page);
            call(
                wv,
                session,
                tab,
                "Fetch.fulfillRequest",
                &json!({
                    "requestId": rid,
                    "responseCode": 200,
                    "responseHeaders": [
                        { "name": "Content-Type", "value": mime },
                        { "name": "Access-Control-Allow-Origin", "value": "*" },
                        { "name": "Cache-Control", "value": "no-store" }
                    ],
                    "body": BASE64.encode(body),
                })
                .to_string(),
            );
        }
    }
}

/// Tells the Ad blocking page what was stopped.
fn log_block(net: &NetShield, kind: BlockKind, url: &str, rtype: &str, page: &str) {
    let _ = net.tx.send(WebEvent::BlockLog {
        kind,
        url: url.to_string(),
        resource: engine_type(rtype),
        page: page.to_string(),
    });
}

fn cut(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        let head: String = s.chars().take(n).collect();
        format!("{head}…(+{})", s.chars().count() - n)
    }
}

fn st<'a>(v: &'a Value, path: &str) -> &'a str {
    v.pointer(path).and_then(Value::as_str).unwrap_or("")
}

fn num(v: &Value, path: &str) -> i64 {
    v.pointer(path).and_then(Value::as_i64).unwrap_or(-1)
}

fn flag(v: &Value, path: &str) -> bool {
    v.pointer(path).and_then(Value::as_bool).unwrap_or(false)
}

/// `fn@url:line` for the first few frames of a DevTools stack trace (follows async parents).
fn stack(v: &Value) -> String {
    let mut out = Vec::new();
    let mut cur = Some(v);
    while let Some(s) = cur {
        if let Some(frames) = s.get("callFrames").and_then(Value::as_array) {
            for f in frames.iter().take(4) {
                out.push(format!(
                    "{}@{}:{}",
                    f.get("functionName").and_then(Value::as_str).filter(|n| !n.is_empty()).unwrap_or("(anon)"),
                    cut(f.get("url").and_then(Value::as_str).unwrap_or("?"), 90),
                    f.get("lineNumber").and_then(Value::as_i64).unwrap_or(-1)
                ));
            }
        }
        if out.len() >= 6 {
            break;
        }
        cur = s.get("parent");
    }
    if out.is_empty() { "-".into() } else { out.join(" <- ") }
}

fn on_event(wv: &ICoreWebView2, tab: u64, name: &str, session: &str, v: &Value, tap: bool) {
    let ses = if session.is_empty() { "main" } else { &session[..session.len().min(6)] };
    match name {
        "Page.frameAttached" => {
            if let Some(net) = net_for(tab) {
                net.subframes.borrow_mut().insert(st(v, "/frameId").to_string());
            }
        }
        "Page.frameDetached" => {
            if let Some(net) = net_for(tab) {
                net.subframes.borrow_mut().remove(st(v, "/frameId"));
            }
        }
        _ => {}
    }
    match name {
        "Target.attachedToTarget" => {
            let kind = st(v, "/targetInfo/type");
            let sid = st(v, "/sessionId");
            let target_url = st(v, "/targetInfo/url");
            telemetry::log!(
                tab,
                "CDP-ATTACH",
                format_args!(
                    "type={kind} target={} url={:?} opener={:?} from_session={ses}",
                    cut(st(v, "/targetInfo/targetId"), 8),
                    cut(target_url, 200),
                    cut(st(v, "/targetInfo/openerId"), 8)
                ),
            );
            if sid.is_empty() {
                return;
            }
            // Built-in browser targets (most notably Edge's PDF viewer extension / MimeHandlerView
            // guest) must not have `Fetch.enable` or recursive `Target.setAutoAttach` enabled on
            // them, or the PDF viewer stalls on a blank grey viewport. Resume and detach right away.
            let is_pdf_subframe = kind == "iframe"
                && net_for(tab).is_some_and(|n| {
                    let src = n.source.borrow();
                    !src.is_empty() && target_url == *src
                });
            if is_internal_target(kind, target_url) || is_pdf_subframe {
                let wv2 = wv.clone();
                let parent_session = session.to_string();
                let child_sid = sid.to_string();
                call_then(wv, sid, tab, "Runtime.runIfWaitingForDebugger", "{}", move || {
                    call(
                        &wv2,
                        &parent_session,
                        tab,
                        "Target.detachFromTarget",
                        &json!({ "sessionId": child_sid }).to_string(),
                    );
                });
                return;
            }
            if let Some(net) = net_for(tab) {
                net.sessions.borrow_mut().insert(sid.to_string(), matches!(kind, "iframe" | "page"));
            }
            if kind == "iframe" {
                if let Some(net) = net_for(tab) {
                    net.subframes.borrow_mut().insert(st(v, "/targetInfo/targetId").to_string());
                }
            }
            // The target starts paused; set it up, then let it run.
            match kind {
                "iframe" | "page" => {
                    call(wv, sid, tab, "Target.setAutoAttach", AUTO_ATTACH);
                    enable_domains(wv, sid, tab, tap);
                }
                _ => {
                    // Dedicated workers have no `Fetch` domain (`'Fetch.enable' wasn't found`);
                    // only service / shared workers can be paused. Every one still resumes below.
                    if matches!(kind, "service_worker" | "shared_worker") {
                        call(wv, sid, tab, FETCH_ENABLE.0, FETCH_ENABLE.1);
                    }
                    if tap {
                        call(wv, sid, tab, "Network.enable", "{}");
                    }
                }
            }
            call(wv, sid, tab, "Runtime.runIfWaitingForDebugger", "{}");
        }
        "Target.detachedFromTarget" => {
            if let Some(net) = net_for(tab) {
                net.sessions.borrow_mut().remove(st(v, "/sessionId"));
            }
            telemetry::log!(tab, "CDP-DETACH", format_args!("session={}", cut(st(v, "/sessionId"), 6)));
        }
        "Target.targetCreated" | "Target.targetInfoChanged" | "Target.targetDestroyed" => {
            telemetry::log!(
                tab,
                "CDP-TARGET",
                format_args!(
                    "{name} type={} url={:?} opener={:?} attached={} id={}",
                    st(v, "/targetInfo/type"),
                    cut(st(v, "/targetInfo/url"), 200),
                    cut(st(v, "/targetInfo/openerId"), 8),
                    flag(v, "/targetInfo/attached"),
                    cut(st(v, "/targetInfo/targetId").max(st(v, "/targetId")), 8)
                ),
            );
        }
        "Network.requestWillBeSent" => {
            let redirect = if v.get("redirectResponse").is_some() {
                format!(
                    " REDIRECT-FROM status={} {:?}",
                    num(v, "/redirectResponse/status"),
                    cut(st(v, "/redirectResponse/url"), 160)
                )
            } else {
                String::new()
            };
            let init = v.pointer("/initiator/stack").map(stack).unwrap_or_else(|| "-".into());
            telemetry::log!(
                tab,
                "NET-REQ",
                format_args!(
                    "[{ses}] {} {} type={} gesture={} frame={} doc={:?} initiator={} {}{redirect} stack={init} url={:?}",
                    st(v, "/request/method"),
                    cut(st(v, "/requestId"), 8),
                    st(v, "/type"),
                    flag(v, "/hasUserGesture"),
                    cut(st(v, "/frameId"), 8),
                    cut(st(v, "/documentURL"), 120),
                    st(v, "/initiator/type"),
                    cut(st(v, "/initiator/url"), 100),
                    cut(st(v, "/request/url"), 300)
                ),
            );
        }
        "Network.responseReceived" => {
            let status = num(v, "/response/status");
            let loc = if (300..400).contains(&status) {
                let h = v.pointer("/response/headers");
                let loc = h
                    .and_then(|h| h.get("location").or_else(|| h.get("Location")))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                format!(" location={:?}", cut(loc, 300))
            } else {
                String::new()
            };
            telemetry::log!(
                tab,
                "NET-RES",
                format_args!(
                    "[{ses}] {} status={status} mime={} type={} cache={} ip={}{loc} url={:?}",
                    cut(st(v, "/requestId"), 8),
                    st(v, "/response/mimeType"),
                    st(v, "/type"),
                    flag(v, "/response/fromDiskCache"),
                    st(v, "/response/remoteIPAddress"),
                    cut(st(v, "/response/url"), 200)
                ),
            );
        }
        "Network.loadingFailed" => {
            telemetry::log!(
                tab,
                "NET-FAIL",
                format_args!(
                    "[{ses}] {} type={} error={} blocked={} canceled={}",
                    cut(st(v, "/requestId"), 8),
                    st(v, "/type"),
                    st(v, "/errorText"),
                    st(v, "/blockedReason"),
                    flag(v, "/canceled")
                ),
            );
        }
        "Page.windowOpen" => {
            telemetry::log!(
                tab,
                "CDP-WINDOW-OPEN",
                format_args!(
                    "[{ses}] url={:?} name={:?} features={:?} user_gesture={}",
                    cut(st(v, "/url"), 300),
                    st(v, "/windowName"),
                    cut(&v.pointer("/windowFeatures").map(Value::to_string).unwrap_or_default(), 120),
                    flag(v, "/userGesture")
                ),
            );
        }
        "Page.frameRequestedNavigation" => {
            telemetry::log!(
                tab,
                "FRAME-REQ-NAV",
                format_args!(
                    "[{ses}] frame={} reason={} disposition={} url={:?}",
                    cut(st(v, "/frameId"), 8),
                    st(v, "/reason"),
                    st(v, "/disposition"),
                    cut(st(v, "/url"), 300)
                ),
            );
        }
        "Page.frameScheduledNavigation" => {
            telemetry::log!(
                tab,
                "FRAME-SCHED-NAV",
                format_args!(
                    "[{ses}] frame={} reason={} delay={} url={:?}",
                    cut(st(v, "/frameId"), 8),
                    st(v, "/reason"),
                    v.pointer("/delay").map(Value::to_string).unwrap_or_default(),
                    cut(st(v, "/url"), 300)
                ),
            );
        }
        "Page.frameAttached" => {
            telemetry::log!(
                tab,
                "FRAME-ATTACHED",
                format_args!(
                    "[{ses}] frame={} parent={} stack={}",
                    cut(st(v, "/frameId"), 8),
                    cut(st(v, "/parentFrameId"), 8),
                    v.get("stack").map(stack).unwrap_or_else(|| "-".into())
                ),
            );
        }
        "Page.frameNavigated" => {
            telemetry::log!(
                tab,
                "FRAME-NAVIGATED",
                format_args!(
                    "[{ses}] frame={} parent={} url={:?} origin={:?} mime={} unreachable={:?}",
                    cut(st(v, "/frame/id"), 8),
                    cut(st(v, "/frame/parentId"), 8),
                    cut(st(v, "/frame/url"), 300),
                    cut(st(v, "/frame/securityOrigin"), 100),
                    st(v, "/frame/mimeType"),
                    cut(st(v, "/frame/unreachableUrl"), 100)
                ),
            );
        }
        "Page.frameDetached" => {
            telemetry::log!(
                tab,
                "FRAME-DETACHED",
                format_args!("[{ses}] frame={} reason={}", cut(st(v, "/frameId"), 8), st(v, "/reason")),
            );
        }
        "Page.navigatedWithinDocument" => {
            telemetry::log!(
                tab,
                "NAV-IN-DOC",
                format_args!("[{ses}] frame={} url={:?}", cut(st(v, "/frameId"), 8), cut(st(v, "/url"), 300)),
            );
        }
        "Page.javascriptDialogOpening" => {
            telemetry::log!(
                tab,
                "DIALOG",
                format_args!(
                    "[{ses}] type={} url={:?} message={:?}",
                    st(v, "/type"),
                    cut(st(v, "/url"), 160),
                    cut(st(v, "/message"), 200)
                ),
            );
        }
        "Page.downloadWillBegin" => {
            telemetry::log!(
                tab,
                "CDP-DOWNLOAD",
                format_args!("[{ses}] url={:?} file={:?}", cut(st(v, "/url"), 300), st(v, "/suggestedFilename")),
            );
        }
        "Page.lifecycleEvent" => {
            telemetry::log!(
                tab,
                "LIFECYCLE",
                format_args!("[{ses}] frame={} {}", cut(st(v, "/frameId"), 8), st(v, "/name")),
            );
        }
        "Runtime.consoleAPICalled" => {
            let ty = st(v, "/type");
            if matches!(ty, "error" | "warning" | "assert" | "trace") {
                let args = v
                    .get("args")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .map(|x| {
                                x.get("value")
                                    .map(|v| v.to_string())
                                    .or_else(|| x.get("description").and_then(Value::as_str).map(str::to_string))
                                    .unwrap_or_default()
                            })
                            .collect::<Vec<_>>()
                            .join(" ")
                    })
                    .unwrap_or_default();
                telemetry::log!(
                    tab,
                    "CONSOLE",
                    format_args!(
                        "[{ses}] {ty}: {} stack={}",
                        cut(&args, 300),
                        v.get("stackTrace").map(stack).unwrap_or_else(|| "-".into())
                    ),
                );
            }
        }
        "Runtime.exceptionThrown" => {
            telemetry::log!(
                tab,
                "EXCEPTION",
                format_args!(
                    "[{ses}] {} {} at {}:{}",
                    cut(st(v, "/exceptionDetails/text"), 80),
                    cut(st(v, "/exceptionDetails/exception/description"), 240),
                    cut(st(v, "/exceptionDetails/url"), 100),
                    num(v, "/exceptionDetails/lineNumber")
                ),
            );
        }
        "Log.entryAdded" => {
            telemetry::log!(
                tab,
                "BROWSER-LOG",
                format_args!(
                    "[{ses}] {} {}: {} url={:?}",
                    st(v, "/entry/source"),
                    st(v, "/entry/level"),
                    cut(st(v, "/entry/text"), 240),
                    cut(st(v, "/entry/url"), 160)
                ),
            );
        }
        _ => {
            telemetry::log!(tab, "CDP", format_args!("[{ses}] {name} {}", cut(&v.to_string(), 300)));
        }
    }
}
/// Reloads a web view ignoring the HTTP cache via CDP `Page.reload`.
pub(super) fn hard_reload(webview: &ICoreWebView2) {
    let m = HSTRING::from("Page.reload");
    let p = HSTRING::from(r#"{"ignoreCache":true}"#);
    let done = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(|_, _| Ok(())));
    unsafe {
        if webview
            .CallDevToolsProtocolMethod(PCWSTR(m.as_ptr()), PCWSTR(p.as_ptr()), &done)
            .is_err()
        {
            let _ = webview.Reload();
        }
    }
}

/// Queries the tab's Chromium navigation history via CDP and opens the entry at
/// `currentIndex + delta` (e.g. `-1` for Back, `+1` for Forward) in a new tab.
pub(super) fn open_history_entry_in_new_tab(webview: &ICoreWebView2, delta: isize, tx: EventTx) {
    let m = HSTRING::from("Page.getNavigationHistory");
    let p = HSTRING::from("{}");
    let done = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |res, out| {
        if res.is_ok()
            && let Ok(v) = serde_json::from_str::<Value>(&out)
            && let Some(cur) = v.get("currentIndex").and_then(Value::as_i64)
            && let Ok(target) = usize::try_from(cur + delta as i64)
            && let Some(url) = v
                .get("entries")
                .and_then(Value::as_array)
                .and_then(|arr| arr.get(target))
                .and_then(|e| e.get("url"))
                .and_then(Value::as_str)
            && !url.is_empty()
            && url != "about:blank"
        {
            let _ = tx.send(WebEvent::OpenInNewTab(url.to_string()));
        }
        Ok(())
    }));
    unsafe {
        let _ = webview.CallDevToolsProtocolMethod(PCWSTR(m.as_ptr()), PCWSTR(p.as_ptr()), &done);
    }
}

/// Targets owned by Chromium/Edge itself (PDF viewer extension, MimeHandlerView guest, internal
/// pages) rather than web content. Attaching CDP `Fetch` / `AutoAttach` to them breaks rendering.
fn is_internal_target(kind: &str, url: &str) -> bool {
    matches!(kind, "webview" | "other" | "browser" | "background_page")
        || url.starts_with("chrome-extension://")
        || url.starts_with("extension://")
        || url.starts_with("edge://")
        || url.starts_with("chrome://")
        || url.starts_with("devtools://")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paused_event_parses_without_a_value_tree() {
        let json = r#"{"requestId":"interception-job-1.0","request":{"url":"https://a.test/x?q=\u0026r","method":"POST","headers":{"A":"b"},"initialPriority":"High"},"frameId":"F1","resourceType":"XHR","networkId":"9"}"#;
        let p: Paused = serde_json::from_str(json).unwrap();
        assert_eq!(&*p.request_id, "interception-job-1.0");
        assert_eq!(&*p.frame_id, "F1");
        assert_eq!(&*p.resource_type, "XHR");
        assert_eq!(&*p.request.url, "https://a.test/x?q=&r");
        assert_eq!(&*p.request.method, "POST");
    }

    #[test]
    fn request_params_are_valid_json() {
        let v: Value = serde_json::from_str(&request_params("a\"b", "")).unwrap();
        assert_eq!(v["requestId"], "a\"b");
        let v: Value =
            serde_json::from_str(&request_params("r1", r#","errorReason":"BlockedByClient""#)).unwrap();
        assert_eq!(v["errorReason"], "BlockedByClient");
        assert_eq!(v["requestId"], "r1");
    }

    #[test]
    fn expected_races_are_not_errors() {
        let bad_id = r#"{"code":-32602,"message":"Invalid InterceptionId."}"#;
        assert!(is_benign_race("Fetch.continueRequest", bad_id));
        assert!(is_benign_race("Fetch.failRequest", bad_id));
        assert!(!is_benign_race("Page.enable", bad_id));
        let gone = r#"{"code":-32001,"message":"Session with given id not found."}"#;
        assert!(is_benign_race("Page.enable", gone));
        assert!(!is_benign_race("Fetch.enable", r#"{"code":-32601,"message":"x"}"#));
    }

    #[test]
    fn only_requests_the_blocker_holds_are_covered() {
        use webview2_com::Microsoft::Web::WebView2::Win32::{
            COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FONT, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_STYLESHEET,
            COREWEBVIEW2_WEB_RESOURCE_CONTEXT_WEBSOCKET,
        };
        if std::env::var_os("TERSE_NO_CDP").is_none() {
            assert!(covers(COREWEBVIEW2_WEB_RESOURCE_CONTEXT_SCRIPT));
            assert!(covers(COREWEBVIEW2_WEB_RESOURCE_CONTEXT_IMAGE));
        }
        assert!(!covers(COREWEBVIEW2_WEB_RESOURCE_CONTEXT_STYLESHEET));
        assert!(!covers(COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FONT));
        assert!(!covers(COREWEBVIEW2_WEB_RESOURCE_CONTEXT_WEBSOCKET));
    }
}

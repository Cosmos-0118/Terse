//! Telemetry-only tap on the Chrome DevTools Protocol: every request (with the script that
//! started it), frame, popup, dialog, download, lifecycle and console event of a tab, including
//! those inside cross-process ad iframes (auto-attached as child sessions). Nothing here changes
//! behaviour; it only runs while `telemetry::enabled()`.

use serde_json::Value;
use webview2_com::Microsoft::Web::WebView2::Win32::{
    ICoreWebView2, ICoreWebView2_11, ICoreWebView2DevToolsProtocolEventReceivedEventArgs2,
};
use webview2_com::{
    CallDevToolsProtocolMethodCompletedHandler, DevToolsProtocolEventReceivedEventHandler,
    take_pwstr,
};
use windows_core::{HSTRING, Interface, PCWSTR, PWSTR};

use crate::engine::telemetry;

const EVENTS: [&str; 30] = [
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

/// Domains switched on for the page and for every auto-attached frame session.
const FRAME_ENABLE: [(&str, &str); 5] = [
    ("Network.enable", "{}"),
    ("Page.enable", "{}"),
    ("Page.setLifecycleEventsEnabled", r#"{"enabled":true}"#),
    ("Runtime.enable", "{}"),
    ("Log.enable", "{}"),
];

const AUTO_ATTACH: &str =
    r#"{"autoAttach":true,"waitForDebuggerOnStart":false,"flatten":true}"#;

fn call(wv: &ICoreWebView2, session: &str, tab: u64, method: &'static str, params: &str) {
    let m = HSTRING::from(method);
    let p = HSTRING::from(params);
    let done = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |res, out| {
        if res.is_err() {
            telemetry::log(tab, "CDP-ERR", format_args!("{method} failed: {out}"));
        }
        Ok(())
    }));
    unsafe {
        if session.is_empty() {
            let _ = wv.CallDevToolsProtocolMethod(PCWSTR(m.as_ptr()), PCWSTR(p.as_ptr()), &done);
        } else if let Ok(wv11) = wv.cast::<ICoreWebView2_11>() {
            let s = HSTRING::from(session);
            let _ = wv11.CallDevToolsProtocolMethodForSession(
                PCWSTR(s.as_ptr()),
                PCWSTR(m.as_ptr()),
                PCWSTR(p.as_ptr()),
                &done,
            );
        }
    }
}

/// Starts the tap for one tab's WebView.
pub(super) fn attach(webview: &ICoreWebView2, tab: u64) {
    if !telemetry::enabled() {
        return;
    }
    for name in EVENTS {
        let Ok(receiver) = (unsafe {
            let n = HSTRING::from(name);
            webview.GetDevToolsProtocolEventReceiver(PCWSTR(n.as_ptr()))
        }) else {
            continue;
        };
        let handler = DevToolsProtocolEventReceivedEventHandler::create(Box::new(
            move |sender, args| {
                let (Some(wv), Some(args)) = (sender, args) else {
                    return Ok(());
                };
                let mut json = PWSTR::null();
                if unsafe { args.ParameterObjectAsJson(&mut json) }.is_err() {
                    return Ok(());
                }
                let json = take_pwstr(json);
                let mut session = String::new();
                if let Ok(a2) = args.cast::<ICoreWebView2DevToolsProtocolEventReceivedEventArgs2>() {
                    let mut s = PWSTR::null();
                    if unsafe { a2.SessionId(&mut s) }.is_ok() {
                        session = take_pwstr(s);
                    }
                }
                if let Ok(v) = serde_json::from_str::<Value>(&json) {
                    on_event(&wv, tab, name, &session, &v);
                }
                Ok(())
            },
        ));
        let mut token = 0i64;
        unsafe {
            let _ = receiver.add_DevToolsProtocolEventReceived(&handler, &mut token);
        }
    }
    call(webview, "", tab, "Target.setDiscoverTargets", r#"{"discover":true}"#);
    call(webview, "", tab, "Target.setAutoAttach", AUTO_ATTACH);
    for (method, params) in FRAME_ENABLE {
        call(webview, "", tab, method, params);
    }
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

fn on_event(wv: &ICoreWebView2, tab: u64, name: &str, session: &str, v: &Value) {
    let ses = if session.is_empty() { "main" } else { &session[..session.len().min(6)] };
    match name {
        "Target.attachedToTarget" => {
            let kind = st(v, "/targetInfo/type");
            let sid = st(v, "/sessionId");
            telemetry::log(
                tab,
                "CDP-ATTACH",
                format_args!(
                    "type={kind} target={} url={:?} opener={:?} from_session={ses}",
                    cut(st(v, "/targetInfo/targetId"), 8),
                    cut(st(v, "/targetInfo/url"), 200),
                    cut(st(v, "/targetInfo/openerId"), 8)
                ),
            );
            if sid.is_empty() {
                return;
            }
            match kind {
                "iframe" | "page" => {
                    call(wv, sid, tab, "Target.setAutoAttach", AUTO_ATTACH);
                    for (method, params) in FRAME_ENABLE {
                        call(wv, sid, tab, method, params);
                    }
                }
                _ => call(wv, sid, tab, "Network.enable", "{}"),
            }
        }
        "Target.detachedFromTarget" => {
            telemetry::log(tab, "CDP-DETACH", format_args!("session={}", cut(st(v, "/sessionId"), 6)));
        }
        "Target.targetCreated" | "Target.targetInfoChanged" | "Target.targetDestroyed" => {
            telemetry::log(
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
            telemetry::log(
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
            telemetry::log(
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
            telemetry::log(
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
            telemetry::log(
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
            telemetry::log(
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
            telemetry::log(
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
            telemetry::log(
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
            telemetry::log(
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
            telemetry::log(
                tab,
                "FRAME-DETACHED",
                format_args!("[{ses}] frame={} reason={}", cut(st(v, "/frameId"), 8), st(v, "/reason")),
            );
        }
        "Page.navigatedWithinDocument" => {
            telemetry::log(
                tab,
                "NAV-IN-DOC",
                format_args!("[{ses}] frame={} url={:?}", cut(st(v, "/frameId"), 8), cut(st(v, "/url"), 300)),
            );
        }
        "Page.javascriptDialogOpening" => {
            telemetry::log(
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
            telemetry::log(
                tab,
                "CDP-DOWNLOAD",
                format_args!("[{ses}] url={:?} file={:?}", cut(st(v, "/url"), 300), st(v, "/suggestedFilename")),
            );
        }
        "Page.lifecycleEvent" => {
            telemetry::log(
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
                telemetry::log(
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
            telemetry::log(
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
            telemetry::log(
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
            telemetry::log(tab, "CDP", format_args!("[{ses}] {name} {}", cut(&v.to_string(), 300)));
        }
    }
}

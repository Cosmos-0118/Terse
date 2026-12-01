//! Site permission prompts (notifications, location, camera, microphone, clipboard).
//!
//! A request is answered from the saved decisions when there is one; otherwise it is held (the
//! WebView2 deferral stays open) and handed to the shell, which asks the user in the toolbar and
//! calls back with the answer. Decisions the user changes later are pushed into the WebView2
//! profile too, because the engine remembers its own copy and answers some requests without
//! raising an event at all.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_PERMISSION_KIND, COREWEBVIEW2_PERMISSION_KIND_CAMERA,
    COREWEBVIEW2_PERMISSION_KIND_CLIPBOARD_READ, COREWEBVIEW2_PERMISSION_KIND_GEOLOCATION,
    COREWEBVIEW2_PERMISSION_KIND_MICROPHONE, COREWEBVIEW2_PERMISSION_KIND_NOTIFICATIONS,
    COREWEBVIEW2_PERMISSION_STATE, COREWEBVIEW2_PERMISSION_STATE_ALLOW,
    COREWEBVIEW2_PERMISSION_STATE_DEFAULT, COREWEBVIEW2_PERMISSION_STATE_DENY, ICoreWebView2,
    ICoreWebView2_13, ICoreWebView2_24, ICoreWebView2Deferral, ICoreWebView2Notification,
    ICoreWebView2PermissionRequestedEventArgs, ICoreWebView2Profile4,
};
use webview2_com::{
    GetNonDefaultPermissionSettingsCompletedHandler, NotificationCloseRequestedEventHandler,
    NotificationReceivedEventHandler, SetPermissionStateCompletedHandler, take_pwstr,
};
use windows_core::{HSTRING, Interface, PCWSTR, PWSTR};

use super::{EventTx, WebEvent};
use crate::model::omnibox::origin_of;
use crate::model::permissions::{self, PermKind};

struct Pending {
    tab: u64,
    origin: String,
    kind: PermKind,
    args: ICoreWebView2PermissionRequestedEventArgs,
    deferral: ICoreWebView2Deferral,
}

thread_local! {
    static PENDING: RefCell<HashMap<u64, Pending>> = RefCell::new(HashMap::new());
    static NEXT_ID: Cell<u64> = const { Cell::new(1) };
    /// Notifications on screen, kept so the page hears whether they were clicked or closed.
    static NOTES: RefCell<HashMap<u64, ICoreWebView2Notification>> = RefCell::new(HashMap::new());
    static NEXT_NOTE: Cell<u64> = const { Cell::new(1) };
}

/// More than this many unanswered notifications and the oldest are forgotten.
const MAX_NOTES: usize = 32;

pub(super) fn kind_from_web(kind: COREWEBVIEW2_PERMISSION_KIND) -> Option<PermKind> {
    Some(match kind {
        COREWEBVIEW2_PERMISSION_KIND_NOTIFICATIONS => PermKind::Notifications,
        COREWEBVIEW2_PERMISSION_KIND_GEOLOCATION => PermKind::Location,
        COREWEBVIEW2_PERMISSION_KIND_CAMERA => PermKind::Camera,
        COREWEBVIEW2_PERMISSION_KIND_MICROPHONE => PermKind::Microphone,
        COREWEBVIEW2_PERMISSION_KIND_CLIPBOARD_READ => PermKind::Clipboard,
        _ => return None,
    })
}

fn kind_to_web(kind: PermKind) -> COREWEBVIEW2_PERMISSION_KIND {
    match kind {
        PermKind::Notifications => COREWEBVIEW2_PERMISSION_KIND_NOTIFICATIONS,
        PermKind::Location => COREWEBVIEW2_PERMISSION_KIND_GEOLOCATION,
        PermKind::Camera => COREWEBVIEW2_PERMISSION_KIND_CAMERA,
        PermKind::Microphone => COREWEBVIEW2_PERMISSION_KIND_MICROPHONE,
        PermKind::Clipboard => COREWEBVIEW2_PERMISSION_KIND_CLIPBOARD_READ,
    }
}

fn state_of(allow: bool) -> COREWEBVIEW2_PERMISSION_STATE {
    if allow {
        COREWEBVIEW2_PERMISSION_STATE_ALLOW
    } else {
        COREWEBVIEW2_PERMISSION_STATE_DENY
    }
}

/// Answers a request that kind of permission supports prompting for. `quiet` requests (a page
/// asking for notifications without any click) wait without interrupting the user.
pub(super) fn on_request(
    tab: u64,
    tx: &EventTx,
    kind: PermKind,
    quiet: bool,
    args: &ICoreWebView2PermissionRequestedEventArgs,
) {
    let mut uri = PWSTR::null();
    if unsafe { args.Uri(&mut uri) }.is_err() {
        return;
    }
    let url = take_pwstr(uri);
    if !super::guards::is_web(&url) {
        return;
    }
    if let Some(allow) = permissions::get(&url, kind) {
        unsafe {
            let _ = args.SetState(state_of(allow));
        }
        return;
    }
    let Ok(deferral) = (unsafe { args.GetDeferral() }) else {
        return;
    };
    let origin = origin_of(&url);
    let id = NEXT_ID.with(|n| {
        let id = n.get();
        n.set(id + 1);
        id
    });
    PENDING.with(|m| {
        let mut m = m.borrow_mut();
        // The page asked again: the older request is superseded, not answered.
        m.retain(|_, p| !(p.tab == tab && p.origin == origin && p.kind == kind));
        m.insert(
            id,
            Pending {
                tab,
                origin,
                kind,
                args: args.clone(),
                deferral,
            },
        );
    });
    let _ = tx.send(WebEvent::Permission {
        tab,
        id,
        url,
        kind,
        quiet,
    });
}

/// Completes request `id` with the user's answer.
pub(super) fn answer(id: u64, allow: bool) {
    if let Some(p) = PENDING.with(|m| m.borrow_mut().remove(&id)) {
        unsafe {
            let _ = p.args.SetState(state_of(allow));
            let _ = p.deferral.Complete();
        }
    }
}

/// Answers whatever is waiting for `kind` on `url` (the user decided from the site menu).
pub(super) fn answer_matching(url: &str, kind: PermKind, allow: bool) {
    let origin = origin_of(url);
    let ids: Vec<u64> = PENDING.with(|m| {
        m.borrow()
            .iter()
            .filter(|(_, p)| p.origin == origin && p.kind == kind)
            .map(|(id, _)| *id)
            .collect()
    });
    for id in ids {
        answer(id, allow);
    }
}

/// Requests of a tab that navigated away or closed can no longer be answered.
pub(super) fn forget_tab(tab: u64) {
    PENDING.with(|m| m.borrow_mut().retain(|_, p| p.tab != tab));
}

/// Tabs (and what) have something waiting, for the shell to list.
pub(super) fn waiting_for(url: &str) -> Vec<PermKind> {
    let origin = origin_of(url);
    PENDING.with(|m| {
        let mut kinds: Vec<PermKind> = m
            .borrow()
            .values()
            .filter(|p| p.origin == origin)
            .map(|p| p.kind)
            .collect();
        kinds.dedup();
        kinds
    })
}

/// Writes a decision into the engine's own profile (`None` = ask again).
pub(super) fn sync_profile(webview: &ICoreWebView2, url: &str, kind: PermKind, allow: Option<bool>) {
    let Some(profile) = profile4(webview) else {
        return;
    };
    let origin = HSTRING::from(origin_of(url));
    let state = allow.map_or(COREWEBVIEW2_PERMISSION_STATE_DEFAULT, state_of);
    let done = SetPermissionStateCompletedHandler::create(Box::new(|_| Ok(())));
    unsafe {
        let _ = profile.SetPermissionState(kind_to_web(kind), PCWSTR(origin.as_ptr()), state, &done);
    }
}

fn profile4(webview: &ICoreWebView2) -> Option<ICoreWebView2Profile4> {
    let wv13 = webview.cast::<ICoreWebView2_13>().ok()?;
    let profile = unsafe { wv13.Profile() }.ok()?;
    profile.cast::<ICoreWebView2Profile4>().ok()
}

/// Earlier builds refused notification requests that came without a click and the engine kept
/// that refusal, so sites like WhatsApp were stuck on "denied" with nothing to undo it. Puts
/// those back to "ask" (once; anything chosen since then is in our own store and wins).
pub(super) fn clear_legacy_denials(webview: &ICoreWebView2) {
    if !permissions::take_legacy_cleanup() {
        return;
    }
    let Some(profile) = profile4(webview) else {
        return;
    };
    let writer = profile.clone();
    let handler = GetNonDefaultPermissionSettingsCompletedHandler::create(Box::new(
        move |res, list| {
            let (Ok(()), Some(list)) = (res, list) else {
                return Ok(());
            };
            unsafe {
                let mut count = 0u32;
                if list.Count(&mut count).is_err() {
                    return Ok(());
                }
                for i in 0..count {
                    let Ok(setting) = list.GetValueAtIndex(i) else {
                        continue;
                    };
                    let mut kind = COREWEBVIEW2_PERMISSION_KIND::default();
                    let mut state = COREWEBVIEW2_PERMISSION_STATE::default();
                    let mut origin = PWSTR::null();
                    if setting.PermissionKind(&mut kind).is_err()
                        || setting.PermissionState(&mut state).is_err()
                        || setting.PermissionOrigin(&mut origin).is_err()
                    {
                        continue;
                    }
                    let origin = HSTRING::from(take_pwstr(origin));
                    if kind == COREWEBVIEW2_PERMISSION_KIND_NOTIFICATIONS
                        && state == COREWEBVIEW2_PERMISSION_STATE_DENY
                    {
                        let done = SetPermissionStateCompletedHandler::create(Box::new(|_| Ok(())));
                        let _ = writer.SetPermissionState(
                            kind,
                            PCWSTR(origin.as_ptr()),
                            COREWEBVIEW2_PERMISSION_STATE_DEFAULT,
                            &done,
                        );
                    }
                }
            }
            Ok(())
        },
    ));
    unsafe {
        let _ = profile.GetNonDefaultPermissionSettings(&handler);
    }
}

/// Takes over the page's notifications (`new Notification(...)`, service-worker pushes) so
/// Terse shows them itself, in its own toast, and only for sites the user allowed.
pub(super) fn hook_notifications(webview: &ICoreWebView2, tab: u64, tx: &EventTx) {
    let Ok(wv24) = webview.cast::<ICoreWebView2_24>() else {
        return;
    };
    let tx = tx.clone();
    let handler = NotificationReceivedEventHandler::create(Box::new(move |_, args| {
        let Some(args) = args else { return Ok(()) };
        unsafe {
            // Handled either way: the default Windows toast is never shown.
            let _ = args.SetHandled(true);
            let mut origin = PWSTR::null();
            if args.SenderOrigin(&mut origin).is_err() {
                return Ok(());
            }
            let origin = take_pwstr(origin);
            if permissions::get(&origin, PermKind::Notifications) != Some(true) {
                return Ok(());
            }
            let Ok(note) = args.Notification() else {
                return Ok(());
            };
            let text = |read: &dyn Fn(*mut PWSTR) -> windows_core::Result<()>| {
                let mut p = PWSTR::null();
                if read(&mut p).is_ok() {
                    take_pwstr(p)
                } else {
                    String::new()
                }
            };
            let title = text(&|p| note.Title(p));
            let body = text(&|p| note.Body(p));
            let tag = text(&|p| note.Tag(p));

            let id = NEXT_NOTE.with(|n| {
                let id = n.get();
                n.set(id + 1);
                id
            });
            NOTES.with(|m| {
                let mut m = m.borrow_mut();
                if m.len() >= MAX_NOTES {
                    m.clear();
                }
                m.insert(id, note.clone());
            });
            // The page called `notification.close()`.
            let close_tx = tx.clone();
            let mut token = 0i64;
            let _ = note.add_CloseRequested(
                &NotificationCloseRequestedEventHandler::create(Box::new(move |_, _| {
                    let _ = close_tx.send(WebEvent::NotificationClosed(id));
                    Ok(())
                })),
                &mut token,
            );
            let _ = note.ReportShown();
            let _ = tx.send(WebEvent::Notification {
                tab,
                id,
                origin,
                title,
                body,
                tag,
            });
        }
        Ok(())
    }));
    let mut token = 0i64;
    unsafe {
        let _ = wv24.add_NotificationReceived(&handler, &mut token);
    }
}

/// The user clicked the toast (`clicked`) or it went away; tells the page either way.
pub(super) fn report_notification(id: u64, clicked: bool) {
    if let Some(note) = NOTES.with(|m| m.borrow_mut().remove(&id)) {
        unsafe {
            if clicked {
                let _ = note.ReportClicked();
            }
            let _ = note.ReportClosed();
        }
    }
}

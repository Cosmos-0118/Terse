//! Dedicated Incognito details page (`terse://incognito`), reached from the eye icon on the
//! Incognito New Tab page or from the toolbar Incognito/Tor menu.

use super::kit::{self, Scroll};
use crate::app::actions::AppAction;
use crate::engine::tor::TorState;
use crate::engine::webview::IncognitoNetConfig;
use crate::model::tab::PRIVACY_URL;
use crate::platform::gfx::{Align, Color, Rect, pt};
use crate::ui::widgets::button;
use crate::ui::{Ui, icons, id_of, theme};

const CONTENT_MAX: f32 = 760.0;
const ROW_H: f32 = 58.0;
const PAD_X: f32 = 18.0;

pub struct IncognitoData<'a> {
    pub adblock_on: bool,
    pub net: &'a IncognitoNetConfig,
    pub tor_state: Option<&'a TorState>,
    pub can_new_circuit: bool,
}

#[derive(Default)]
pub struct IncognitoState {
    scroll: Scroll,
}

struct Row {
    title: String,
    detail: String,
}

impl Row {
    fn new(title: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            detail: detail.into(),
        }
    }
}

pub fn render(
    ui: &mut Ui,
    full: Rect,
    state: &mut IncognitoState,
    data: IncognitoData<'_>,
    actions: &mut Vec<AppAction>,
) {
    let real = state.scroll.begin(ui, full);
    let (x, w) = kit::column(full, CONTENT_MAX);
    let top = full.t + kit::TOP_PAD - state.scroll.offset;
    let mut y = top;

    let head_title = if data.net.tor {
        "Incognito with Tor details"
    } else {
        "Incognito details"
    };
    let head_b = kit::header(
        ui,
        x,
        w,
        y,
        0.0,
        head_title,
        "Active network protections, what is discarded on close, and what remains visible",
        |g, c, col| icons::incognito(g, c, 22.0, col),
    );
    y = head_b + 24.0;

    // 1. Live network routing & hardening
    let proxied = data.net.tor || data.net.proxy.is_some();
    let route_row = if data.net.tor {
        match data.tor_state {
            Some(TorState::Ready { socks_port, managed }) => Row::new(
                format!(
                    "Tor network active (127.0.0.1:{socks_port}{})",
                    if *managed { "" } else { ", external" }
                ),
                "All traffic & DNS tunnel through Tor. QUIC/UDP, WebRTC UDP, SmartScreen, and external URI launches are blocked.",
            ),
            Some(TorState::Failed(err)) => Row::new("Tor connection failed", err.clone()),
            _ => Row::new(
                "Connecting to Tor network",
                "WebView2 stays offline until Tor reaches 100% bootstrap so zero traffic leaks directly.",
            ),
        }
    } else if let Some(proxy) = &data.net.proxy {
        Row::new(
            format!("Custom Incognito proxy ({})", proxy.display()),
            "Traffic & DNS route exclusively through your proxy. QUIC/UDP, WebRTC UDP, SmartScreen, and external launches are blocked.",
        )
    } else if let Some(tmpl) = &data.net.doh_templates {
        let mode = data.net.doh_mode.unwrap_or("automatic");
        Row::new(
            format!("Encrypted DNS ({mode}) + ECH"),
            format!("Resolver: {tmpl}. Hides DNS lookups and ECH-supported TLS hostnames from your ISP."),
        )
    } else {
        Row::new(
            "Direct connection (System DNS)",
            "Enable Encrypted DNS (DoH), a custom proxy, or Tor in Privacy settings for stronger network privacy.",
        )
    };

    let mut active_rows = vec![route_row];
    active_rows.push(Row::new(
        if data.net.https_first {
            "HTTPS-First enabled"
        } else {
            "HTTPS-First paused"
        },
        "Public http:// navigations auto-upgrade to https:// with automatic session fallback for HTTP-only sites.",
    ));
    active_rows.push(Row::new(
        if data.net.strict_tracking {
            "Strict tracking prevention active"
        } else {
            "Balanced tracking prevention"
        },
        "Blocks third-party trackers and restricts cross-site cookies, localStorage, and IndexedDB.",
    ));
    active_rows.push(Row::new(
        if proxied || data.net.webrtc_block {
            "WebRTC IP leak protection active"
        } else {
            "WebRTC IP leak protection off"
        },
        "Non-proxied UDP is disabled so WebRTC STUN cannot expose your local LAN or real IP.",
    ));
    active_rows.push(Row::new(
        if data.net.gpc_and_referer {
            "Sec-GPC: 1 & cross-origin Referer trimming active"
        } else {
            "GPC & Referer trimming off"
        },
        "Sends Global Privacy Control headers/JS signal and strips paths from cross-site Referer headers.",
    ));
    active_rows.push(Row::new(
        if data.net.anti_fingerprint {
            "Anti-fingerprinting & permission lockdown active"
        } else {
            "Permission lockdown active"
        },
        "Auto-denies geolocation, notifications, clipboard, sensors, and clamps hardware/battery APIs.",
    ));

    y = draw_section(ui, full, x, w, y, "Active session protections", theme::accent(), &active_rows);
    y += 14.0;

    // Quick action bar (New Tor circuit / Open Privacy settings)
    let bar = Rect::xywh(x, y, w, ROW_H);
    if bar.b >= full.t && bar.t <= full.b {
        kit::panel(ui, bar);
        let mut right_x = bar.r - PAD_X;
        let priv_btn = Rect::xywh(right_x - 128.0, bar.center().y - 16.0, 128.0, 32.0);
        if button(ui, id_of("incog-privacy-btn"), priv_btn, "Privacy settings", true) {
            actions.push(AppAction::Open(PRIVACY_URL.to_string()));
        }
        right_x = priv_btn.l - 8.0;
        if data.net.tor {
            let circ_btn = Rect::xywh(right_x - 132.0, bar.center().y - 16.0, 132.0, 32.0);
            if button(
                ui,
                id_of("incog-new-circuit"),
                circ_btn,
                "New Tor circuit",
                data.can_new_circuit,
            ) {
                actions.push(AppAction::NewTorCircuit);
            }
            right_x = circ_btn.l - 12.0;
        }
        let icon_c = pt(bar.l + PAD_X + 10.0, bar.center().y);
        let col = if data.adblock_on { theme::accent() } else { theme::text_dim() };
        icons::shield(&mut ui.g, icon_c, 16.0, col, data.adblock_on);
        let tx = bar.l + PAD_X + 30.0;
        let tr = (right_x - 8.0).max(tx + 80.0);
        let status = if data.adblock_on {
            "Ad & tracker shields are active"
        } else {
            "Ad & tracker shields are paused"
        };
        ui.g.text_ex(
            Rect::ltrb(tx, bar.t + 10.0, tr, bar.t + 30.0),
            status,
            13.5,
            theme::text(),
            Align::Left,
            true,
            true,
        );
        ui.g.text_ex(
            Rect::ltrb(tx, bar.t + 30.0, tr, bar.t + 48.0),
            "Site-trust changes stay in memory for this window and are never saved to settings.json.",
            12.0,
            theme::text_dim(),
            Align::Left,
            false,
            true,
        );
    }
    y = bar.b + 22.0;

    let discarded = [
        Row::new(
            "Browsing history, tabs & downloads list",
            "Never written to history.json, session.json, or downloads.json; Ctrl+Shift+T is disabled.",
        ),
        Row::new(
            "Cookies, cache & site storage",
            "Isolated in a WebView2 InPrivate profile inside a temp folder deleted when the window closes.",
        ),
        Row::new(
            "Passwords, autofill, favicons & logs",
            "Password save, autofill, disk favicons, telemetry, perf profiler, and live search suggestions are off.",
        ),
    ];
    y = draw_section(ui, full, x, w, y, "Cleared when this window closes", theme::accent(), &discarded);
    y += 22.0;

    let kept = [
        Row::new(
            "Downloaded files",
            "Files you explicitly download remain in your Downloads folder.",
        ),
        Row::new(
            "Bookmarks you create",
            "Pages you deliberately star (Ctrl+D) are saved to your bookmarks.",
        ),
    ];
    y = draw_section(ui, full, x, w, y, "Kept on this device", theme::success(), &kept);
    y += 22.0;

    let isp_detail = if data.net.tor {
        "Your ISP only sees an encrypted connection to a Tor entry guard — not the websites or IPs you visit."
    } else if data.net.proxy.is_some() {
        "Your ISP sees traffic to your configured proxy server rather than destination websites."
    } else if data.net.doh_templates.is_some() {
        "DNS lookups (and ECH hostnames) are encrypted, but destination IP addresses are still visible without Tor or a proxy."
    } else {
        "Without DoH, Tor, or a proxy, your router/ISP can see the domains and IPs you connect to."
    };
    let mut external = vec![
        Row::new(
            "Websites & signed-in accounts",
            "Sites you log into can still associate activity with your account.",
        ),
        Row::new("Network & ISP", isp_detail),
    ];
    if data.net.tor {
        external.push(Row::new(
            "Browser fingerprinting & Tor Project",
            "Routing via the Tor network lacks Tor Browser's full anti-fingerprinting. Not affiliated with The Tor Project.",
        ));
    }
    y = draw_section(ui, full, x, w, y, "Network & external visibility", theme::warn(), &external);

    state.scroll.end(ui, full, y - top + 2.0 * kit::TOP_PAD, real);
}

#[allow(clippy::too_many_arguments)]
fn draw_section(
    ui: &mut Ui,
    full: Rect,
    x: f32,
    w: f32,
    mut y: f32,
    heading: &str,
    dot_col: Color,
    rows: &[Row],
) -> f32 {
    ui.g.text_ex(
        Rect::ltrb(x + 4.0, y, x + w, y + 20.0),
        heading,
        13.0,
        theme::text_dim(),
        Align::Left,
        true,
        true,
    );
    y += 28.0;
    let card = Rect::xywh(x, y, w, rows.len() as f32 * ROW_H);
    if card.b >= full.t && card.t <= full.b {
        kit::panel(ui, card);
        for (i, row) in rows.iter().enumerate() {
            let r = Rect::xywh(card.l, card.t + i as f32 * ROW_H, card.w(), ROW_H);
            if r.b < full.t || r.t > full.b {
                continue;
            }
            if i > 0 {
                let ly = r.t.round() + 0.5;
                ui.g.line(pt(r.l + PAD_X, ly), pt(r.r - PAD_X, ly), theme::divider(), 1.0);
            }
            ui.g.fill_circle(pt(r.l + PAD_X + 4.0, r.t + 20.0), 3.0, dot_col);
            let tx = r.l + PAD_X + 18.0;
            let tr = r.r - PAD_X;
            ui.g.text_ex(
                Rect::ltrb(tx, r.t + 10.0, tr, r.t + 30.0),
                &row.title,
                13.5,
                theme::text(),
                Align::Left,
                true,
                true,
            );
            ui.g.text_ex(
                Rect::ltrb(tx, r.t + 30.0, tr, r.t + 48.0),
                &row.detail,
                12.0,
                theme::text_dim(),
                Align::Left,
                false,
                true,
            );
        }
    }
    card.b
}

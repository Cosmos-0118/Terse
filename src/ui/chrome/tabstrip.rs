//! Horizontal tab strip (Chrome / Edge style): shrinking tabs, favicons, close buttons,
//! middle-click to close, drag to reorder, and a "+" new-tab button.
//!
//! The strip doubles as the window's title bar (the native one is removed): any empty space
//! is reported to Windows as caption area (drag, double-click to maximize), and the caption
//! buttons sit on the right.

use crate::engine::favicon::FaviconCache;
use crate::platform::gfx::{Align, Color, Pt, Rect, pt};
use crate::model::tab::{Page, Tab};
use crate::app::actions::AppAction;
use crate::ui::widgets::wash;
use crate::ui::{Ui, icons, id_of, theme};

pub const HEIGHT: f32 = 40.0;
const TAB_H: f32 = 34.0;
const MAX_W: f32 = 240.0;
const MIN_W: f32 = 40.0;
const PINNED_W: f32 = 40.0;
const NEW_BTN: f32 = 28.0;
/// Width of each window caption button (minimize / maximize / close).
pub const CAPTION_W: f32 = 46.0;
/// Empty strip space always left free so the window can be grabbed and dragged.
const DRAG_MIN: f32 = 48.0;
const CLOSE_HOVER: Color = Color::rgb(196, 43, 28);
const CLOSE_PRESS: Color = Color::rgb(160, 36, 24);

#[derive(Default)]
pub struct TabStripState {
    /// Tab being dragged and the pointer's x offset inside it.
    drag: Option<(u64, f32)>,
}

pub fn render(
    ui: &mut Ui,
    full: Rect,
    state: &mut TabStripState,
    tabs: &[Tab],
    active: u64,
    favicons: &mut FaviconCache,
    actions: &mut Vec<AppAction>,
) {
    ui.g.fill_rect(full, 0.0, theme::frame());

    let left = full.l + 8.0;
    let captions_left = full.r - 3.0 * CAPTION_W;
    let avail = (captions_left - left - 8.0 - NEW_BTN - 8.0 - DRAG_MIN).max(MIN_W);
    let pinned_count = tabs.iter().take_while(|t| t.pinned).count();
    let normal_count = tabs.len().saturating_sub(pinned_count);
    let pinned_total = pinned_count as f32 * PINNED_W;
    let tab_w = if normal_count > 0 {
        ((avail - pinned_total).max(MIN_W) / normal_count as f32).clamp(MIN_W, MAX_W)
    } else {
        MAX_W
    };
    let top = full.b - TAB_H;
    // Shared vertical centre for tab content, the new-tab button and caption glyphs.
    let line_y = (top + TAB_H / 2.0 - 1.0).round();
    let mouse = ui.input.mouse;

    if !ui.input.down {
        state.drag = None;
    }
    if state.drag.is_some_and(|(id, _)| !tabs.iter().any(|t| t.id == id)) {
        state.drag = None;
    }

    struct Item<'a> {
        tab: &'a Tab,
        rect: Rect,
        index: usize,
    }
    let items: Vec<Item> = tabs
        .iter()
        .enumerate()
        .map(|(i, tab)| {
            let (mut x, w) = if tab.pinned {
                let base = left + i as f32 * PINNED_W;
                (base, PINNED_W)
            } else {
                let base = left + pinned_total + (i - pinned_count) as f32 * tab_w;
                (base, tab_w)
            };
            if let Some((id, grab)) = state.drag
                && id == tab.id
            {
                if tab.pinned {
                    let max_x = left + pinned_count.saturating_sub(1) as f32 * PINNED_W;
                    x = (mouse.x - grab).clamp(left, max_x);
                } else {
                    let min_x = left + pinned_total;
                    let max_x = min_x + normal_count.saturating_sub(1) as f32 * tab_w;
                    x = (mouse.x - grab).clamp(min_x, max_x);
                }
            }
            Item {
                tab,
                rect: Rect::xywh(x, top, w, TAB_H),
                index: i,
            }
        })
        .collect();

    // Hover is purely geometric so close buttons can claim presses before their tab does.
    let mouse_in = ui.input.mouse_in;
    let over = |r: Rect| mouse_in && r.contains(mouse);
    let lit = |idx: usize| {
        items
            .get(idx)
            .is_some_and(|it| it.tab.id == active || over(it.rect))
    };

    // Separators between quiet tabs (and a stronger boundary after pinned tabs).
    for (idx, item) in items.iter().enumerate().skip(1) {
        let pin_boundary = idx == pinned_count && pinned_count > 0 && normal_count > 0;
        if (!lit(idx) && !lit(idx - 1) && state.drag.is_none()) || pin_boundary {
            let x = item.rect.l;
            ui.g.line(
                pt(x, top + if pin_boundary { 7.0 } else { 10.0 }),
                pt(x, top + TAB_H - if pin_boundary { 7.0 } else { 10.0 }),
                theme::divider(),
                1.0,
            );
        }
    }

    // Paint the dragged tab last so it floats above its neighbours.
    let mut order: Vec<usize> = (0..items.len()).collect();
    if let Some((drag_id, _)) = state.drag {
        order.sort_by_key(|&i| items[i].tab.id == drag_id);
    }

    ui.g.push_clip(full);
    for &idx in &order {
        let Item { tab, rect, index } = &items[idx];
        let (tab, rect, index) = (*tab, *rect, *index);
        let active_tab = tab.id == active;
        let dragging = state.drag.is_some_and(|(id, _)| id == tab.id);
        let hovered = over(rect);
        let tab_id = id_of(("tab", tab.id));

        let h = ui.anim(tab_id, (hovered || dragging) as u8 as f32, 0.14);
        if active_tab {
            let r = Rect::ltrb(rect.l, rect.t, rect.r, rect.b + 1.0);
            ui.g.fill_rect_top_rounded(r, 9.0, theme::toolbar());
        } else if h > 0.0 {
            let r = Rect::ltrb(rect.l + 2.0, rect.t + 2.0, rect.r - 2.0, rect.b - 4.0);
            ui.g.fill_rect(r, 8.0, theme::frame().lerp(theme::tab_hover(), h));
        }

        let cy = line_y;
        let w = rect.w();
        let show_close = active_tab || hovered || w >= 110.0;
        let compact = tab.pinned || w < 64.0;
        let has_audio = tab.page() == Page::Web && (tab.playing_audio || tab.muted);
        let has_close = !tab.pinned && show_close && !(compact && !active_tab);
        let icon_c = if compact && !has_close {
            pt(rect.center().x, cy)
        } else {
            pt(rect.l + 20.0, cy)
        };

        // Close button (registered before the tab so it wins presses over it).
        let close_rect = Rect::center_size(pt(rect.r - 18.0, cy), 20.0, 20.0);
        let mut close_clicked = false;
        if has_close {
            let cid = id_of(("tab-close", tab.id));
            let close = ui.interact(cid, close_rect);
            let (ch, cp) = ui.hover_press(cid, &close);
            if ch > 0.0 {
                ui.g.fill_circle(close_rect.center(), 10.0, wash(ch, cp * 1.6));
            }
            let col = theme::text_dim().lerp(theme::text(), ch);
            icons::close(&mut ui.g, close_rect.center(), 7.5, col);
            close_clicked = close.clicked;
        }

        // Audio / mute button (registered before the tab so clicking mutes without selecting).
        let mut mute_clicked = false;
        let audio_in_icon_slot = compact && has_audio;
        let mute_rect = if has_audio {
            if audio_in_icon_slot {
                Some(Rect::center_size(icon_c, 20.0, 20.0))
            } else {
                let mx = if has_close { close_rect.l - 11.0 } else { rect.r - 18.0 };
                Some(Rect::center_size(pt(mx, cy), 20.0, 20.0))
            }
        } else {
            None
        };
        if let Some(mrect) = mute_rect {
            let mid = id_of(("tab-mute", tab.id));
            let mute = ui.interact(mid, mrect);
            let (mh, mp) = ui.hover_press(mid, &mute);
            if mh > 0.0 {
                ui.g.fill_circle(mrect.center(), 10.0, wash(mh, mp * 1.6));
            }
            let base = if tab.muted { theme::text_dim() } else { theme::accent() };
            let col = base.lerp(theme::text(), mh * 0.45);
            if tab.muted {
                icons::volume_muted(&mut ui.g, mrect.center(), 12.0, col);
            } else {
                icons::volume_on(&mut ui.g, mrect.center(), 12.0, col);
            }
            mute_clicked = mute.clicked;
        }

        // Icon: spinner while loading, else favicon, else a placeholder.
        if !audio_in_icon_slot {
            if tab.loading && tab.page() == Page::Web {
                icons::spinner(&mut ui.g, icon_c, 14.0, theme::accent(), ui.time);
                ui.request_animation();
            } else {
                match tab.page() {
                    Page::NewTab => icons::app_icon(&mut ui.g, Rect::center_size(icon_c, 16.0, 16.0)),
                    Page::Settings => icons::gear(&mut ui.g, icon_c, 14.0, theme::text_dim()),
                    Page::History => icons::clock(&mut ui.g, icon_c, 14.0, theme::text_dim()),
                    Page::Downloads => icons::download(&mut ui.g, icon_c, 14.0, theme::text_dim()),
                    Page::Bookmarks => icons::star(&mut ui.g, icon_c, 14.0, theme::text_dim(), true),
                    Page::Incognito => icons::incognito(&mut ui.g, icon_c, 14.0, theme::accent()),
                    Page::Editor => icons::pencil(&mut ui.g, icon_c, 14.0, theme::text_dim()),
                    Page::Web => {
                        let icon = tab.favicon_url.as_deref().and_then(|u| favicons.get(u).map(|i| (u, i)));
                        match icon {
                            Some((url, icon)) => ui.g.image(
                                url,
                                icon.w,
                                icon.h,
                                &icon.rgba,
                                Rect::center_size(icon_c, 16.0, 16.0),
                            ),
                            None => icons::letter_badge(&mut ui.g, icon_c, 16.0, &tab.fallback_title()),
                        }
                    }
                }
            }
        }

        // Title, truncated with an ellipsis.
        let text_left = icon_c.x + 14.0;
        let text_right = if let Some(mrect) = mute_rect.filter(|_| !audio_in_icon_slot) {
            mrect.l - 3.0
        } else if has_close {
            close_rect.l - 4.0
        } else {
            rect.r - 10.0
        };
        let title = tab.display_title();
        let avail_text_w = (text_right - text_left).max(0.0);
        let truncated = compact || ui.g.measure(title, 12.5, false) > avail_text_w;
        if !compact && avail_text_w > 8.0 {
            let col = if active_tab {
                theme::text()
            } else {
                theme::text_dim().lerp(theme::text(), h)
            };
            let r = Rect::ltrb(text_left, cy - 12.0, text_right, cy + 12.0);
            ui.g.text_ex(r, title, 12.5, col, Align::Left, false, true);
        }
        if truncated {
            ui.tooltip(tab_id, rect, title);
        }
        if let Some(mrect) = mute_rect {
            let label = match (tab.muted, active_tab) {
                (true, true) => "Unmute tab (Ctrl+M)",
                (true, false) => "Unmute tab",
                (false, true) => "Mute tab (Ctrl+M)",
                (false, false) => "Mute tab",
            };
            ui.tooltip(id_of(("tab-mute", tab.id)), mrect, label);
        }
        if has_close {
            ui.tooltip(
                id_of(("tab-close", tab.id)),
                close_rect,
                if active_tab { "Close tab (Ctrl+W)" } else { "Close tab" },
            );
        }

        // Interaction.
        let resp = ui.interact(tab_id, rect);
        if resp.right_clicked {
            actions.push(AppAction::TabContextMenu {
                id: tab.id,
                pos: ui.input.mouse,
            });
        } else if close_clicked || (resp.middle_clicked && !tab.pinned) {
            actions.push(AppAction::CloseTab(tab.id));
        } else if mute_clicked {
            actions.push(AppAction::ToggleMuteTab(tab.id));
        } else if resp.just_pressed {
            if !active_tab {
                actions.push(AppAction::SelectTab(tab.id));
            }
            state.drag = Some((tab.id, mouse.x - rect.l));
        }
        if dragging {
            // Slot the dragged tab into whichever position it now overlaps most (within its zone).
            let (_, grab) = state.drag.unwrap();
            let to = if tab.pinned {
                (((mouse.x - grab + PINNED_W / 2.0 - left) / PINNED_W)
                    .floor()
                    .max(0.0) as usize)
                    .min(pinned_count.saturating_sub(1))
            } else {
                let rel = (((mouse.x - grab + tab_w / 2.0 - (left + pinned_total)) / tab_w)
                    .floor()
                    .max(0.0) as usize)
                    .min(normal_count.saturating_sub(1));
                pinned_count + rel
            };
            if to != index {
                actions.push(AppAction::MoveTab { id: tab.id, to });
            }
        }
        ui.caption_blockers.push(rect);
    }
    ui.g.pop_clip();

    // New-tab button right after the last tab.
    let plus_x = left + pinned_total + normal_count as f32 * tab_w + 4.0;
    let plus_rect = Rect::center_size(pt(plus_x + NEW_BTN / 2.0, line_y), NEW_BTN, NEW_BTN);
    if crate::ui::widgets::icon_button(ui, id_of("new-tab"), plus_rect, true, |g, c, col| {
        icons::plus(g, c, 11.0, col)
    })
    .clicked
    {
        actions.push(AppAction::NewTab);
    }
    ui.tooltip(id_of("new-tab"), plus_rect, "New tab (Ctrl+T)");
    ui.caption_blockers.push(plus_rect);

    // Window caption buttons.
    let maximized = ui.maximized;
    let buttons: [(&str, bool); 3] = [("cap-min", false), ("cap-max", false), ("cap-close", true)];
    for (i, (name, is_close)) in buttons.into_iter().enumerate() {
        let rect = Rect::xywh(captions_left + i as f32 * CAPTION_W, full.t, CAPTION_W, full.h());
        let id = id_of(name);
        let resp = ui.interact(id, rect);
        let (h, p) = ui.hover_press(id, &resp);
        if h > 0.0 {
            let fill = if is_close {
                Color::rgba(196, 43, 28, 0.0).lerp(CLOSE_HOVER.lerp(CLOSE_PRESS, p), 1.0).mul_alpha(h)
            } else {
                wash(h, p)
            };
            ui.g.fill_rect(rect, 0.0, fill);
        }
        let col = if is_close && h > 0.0 {
            Color::WHITE
        } else {
            theme::icon().lerp(theme::text(), h)
        };
        let c: Pt = pt(rect.center().x, line_y);
        match i {
            0 => icons::minimize(&mut ui.g, c, 10.0, col),
            1 if maximized => icons::restore(&mut ui.g, c, 10.0, col),
            1 => icons::maximize(&mut ui.g, c, 10.0, col),
            _ => icons::caption_close(&mut ui.g, c, 10.0, col),
        }
        if resp.clicked {
            actions.push(match i {
                0 => AppAction::Minimize,
                1 => AppAction::ToggleMaximize,
                _ => AppAction::CloseWindow,
            });
        }
        ui.tooltip(
            id,
            rect,
            match i {
                0 => "Minimize",
                1 if maximized => "Restore",
                1 => "Maximize",
                _ => "Close",
            },
        );
        ui.caption_blockers.push(rect);
    }
}

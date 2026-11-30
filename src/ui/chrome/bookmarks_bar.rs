//! Slim bookmarks bar rendered below the toolbar when enabled (`Ctrl+Shift+B`).

use crate::app::actions::AppAction;
use crate::engine::favicon::FaviconCache;
use crate::model::bookmarks::Bookmarks;
use crate::model::omnibox::host_of;
use crate::platform::gfx::{Align, Rect, pt};
use crate::ui::widgets::{icon_button, wash};
use crate::ui::{Ui, icons, id_of, theme};

pub const HEIGHT: f32 = 30.0;
const PAD_X: f32 = 10.0;
const ITEM_H: f32 = 24.0;
const ITEM_GAP: f32 = 4.0;
const MAX_ITEM_W: f32 = 152.0;
const TEXT_SIZE: f32 = 12.0;
const RIGHT_BTN: f32 = 24.0;

pub fn render(
    ui: &mut Ui,
    full: Rect,
    bookmarks: &Bookmarks,
    favicons: &mut FaviconCache,
    actions: &mut Vec<AppAction>,
) {
    ui.g.fill_rect(full, 0.0, theme::toolbar());
    let cy = full.center().y;
    let mgr_rect = Rect::xywh(full.r - PAD_X - RIGHT_BTN, cy - RIGHT_BTN / 2.0, RIGHT_BTN, RIGHT_BTN);
    let overflow_rect = Rect::xywh(mgr_rect.l - 4.0 - RIGHT_BTN, cy - RIGHT_BTN / 2.0, RIGHT_BTN, RIGHT_BTN);

    let mut x = full.l + PAD_X;
    let max_x_no_overflow = mgr_rect.l - 8.0;
    let max_x_with_overflow = overflow_rect.l - 6.0;

    let folders = &bookmarks.folders;
    let root: Vec<_> = bookmarks.root_items().collect();
    let total_entries = folders.len() + root.len();

    let mut hit_any_item = false;
    let mut shown_folders = 0usize;
    let mut shown_items = 0usize;
    let mut overflowed = false;

    if total_entries == 0 {
        let hint = Rect::ltrb(x, full.t, max_x_no_overflow, full.b);
        ui.g.text_ex(
            hint,
            "Press Ctrl+D to bookmark a page",
            12.0,
            theme::text_faint(),
            Align::Left,
            false,
            true,
        );
    } else {
        ui.g.push_clip(Rect::ltrb(full.l, full.t, max_x_no_overflow, full.b));
        // Folders first, then root bookmarks.
        for (idx, folder) in folders.iter().enumerate() {
            let label_w = ui.g.measure(folder, TEXT_SIZE, false);
            let w = (28.0 + label_w + 8.0).clamp(52.0, MAX_ITEM_W);
            let remaining = total_entries - (idx + 1);
            let limit = if remaining > 0 { max_x_with_overflow } else { max_x_no_overflow };
            if x + w > limit {
                overflowed = true;
                break;
            }
            let r = Rect::xywh(x, cy - ITEM_H / 2.0, w, ITEM_H);
            let id = id_of(("bm-bar-folder", folder.as_str()));
            let resp = ui.interact(id, r);
            if resp.hovered || resp.clicked || resp.right_clicked {
                hit_any_item = true;
            }
            let (h, p) = ui.hover_press(id, &resp);
            if h > 0.0 {
                ui.g.fill_rect(r, 6.0, wash(h, p));
            }
            icons::folder(&mut ui.g, pt(r.l + 13.0, cy), 13.0, theme::text_dim().lerp(theme::text(), h));
            let tr = Rect::ltrb(r.l + 24.0, r.t, r.r - 6.0, r.b);
            ui.g.text_ex(
                tr,
                folder,
                TEXT_SIZE,
                theme::text_dim().lerp(theme::text(), h),
                Align::Left,
                false,
                true,
            );
            ui.tooltip(id, r, folder.as_str());
            if resp.clicked {
                actions.push(AppAction::OpenBookmarkFolderMenu {
                    folder: folder.clone(),
                    pos: pt(r.l, r.b + 2.0),
                });
            }
            x += w + ITEM_GAP;
            shown_folders += 1;
        }

        if !overflowed {
            for (idx, bm) in root.iter().enumerate() {
                let title = bm.title.as_str();
                let label_w = ui.g.measure(title, TEXT_SIZE, false);
                let w = (28.0 + label_w + 8.0).clamp(56.0, MAX_ITEM_W);
                let remaining = root.len() - (idx + 1);
                let limit = if remaining > 0 { max_x_with_overflow } else { max_x_no_overflow };
                if x + w > limit {
                    overflowed = true;
                    break;
                }
                let r = Rect::xywh(x, cy - ITEM_H / 2.0, w, ITEM_H);
                let id = id_of(("bm-bar-item", bm.id));
                let resp = ui.interact(id, r);
                if resp.hovered || resp.clicked || resp.middle_clicked || resp.right_clicked {
                    hit_any_item = true;
                }
                let (h, p) = ui.hover_press(id, &resp);
                if h > 0.0 {
                    ui.g.fill_rect(r, 6.0, wash(h, p));
                }
                let ic = pt(r.l + 13.0, cy);
                let icon = bm
                    .favicon_url
                    .as_deref()
                    .and_then(|u| favicons.get(u).map(|i| (u, i)));
                match icon {
                    Some((url, icon)) => ui.g.image(
                        url,
                        icon.w,
                        icon.h,
                        &icon.rgba,
                        Rect::center_size(ic, 14.0, 14.0),
                    ),
                    None => {
                        let fallback = host_of(&bm.url).unwrap_or_else(|| bm.title.clone());
                        icons::letter_badge(&mut ui.g, ic, 14.0, &fallback);
                    }
                }
                let tr = Rect::ltrb(r.l + 24.0, r.t, r.r - 6.0, r.b);
                ui.g.text_ex(
                    tr,
                    title,
                    TEXT_SIZE,
                    theme::text_dim().lerp(theme::text(), h),
                    Align::Left,
                    false,
                    true,
                );
                let tip = match host_of(&bm.url) {
                    Some(host) if !title.eq_ignore_ascii_case(&host) => format!("{title} — {host}"),
                    _ => title.to_string(),
                };
                ui.tooltip(id, r, tip);
                if resp.clicked {
                    actions.push(AppAction::Open(bm.url.clone()));
                } else if resp.middle_clicked {
                    actions.push(AppAction::OpenNewTab(bm.url.clone()));
                } else if resp.right_clicked {
                    actions.push(AppAction::BookmarkContextMenu {
                        id: bm.id,
                        pos: ui.input.mouse,
                    });
                }
                x += w + ITEM_GAP;
                shown_items += 1;
            }
        }
        ui.g.pop_clip();
    }

    if overflowed {
        let ov_id = id_of("bm-bar-overflow");
        let ov = icon_button(ui, ov_id, overflow_rect, true, |g, c, col| {
            icons::chevrons_right(g, c, 12.0, col)
        });
        ui.tooltip(ov_id, overflow_rect, "More bookmarks");
        if ov.hovered || ov.clicked || ov.right_clicked {
            hit_any_item = true;
        }
        if ov.clicked {
            actions.push(AppAction::OpenBookmarkOverflowMenu {
                skip_folders: shown_folders,
                skip_items: shown_items,
                pos: pt(overflow_rect.l, overflow_rect.b + 2.0),
            });
        }
    }

    let mgr_id = id_of("bm-bar-manager");
    let mgr = icon_button(ui, mgr_id, mgr_rect, true, |g, c, col| {
        icons::star(g, c, 13.0, col, false)
    });
    ui.tooltip(mgr_id, mgr_rect, "Bookmarks manager (Ctrl+Shift+O)");
    if mgr.hovered || mgr.clicked || mgr.right_clicked {
        hit_any_item = true;
    }
    if mgr.clicked {
        actions.push(AppAction::OpenBookmarks);
    }

    // Right-clicking empty space on the bar opens bar actions.
    if !hit_any_item && ui.input.right_released && ui.input.mouse_in && full.contains(ui.input.mouse) {
        actions.push(AppAction::BookmarksBarContextMenu {
            pos: ui.input.mouse,
        });
    }

    let bottom = full.b - 0.5;
    ui.g.line(pt(full.l, bottom), pt(full.r, bottom), theme::frame(), 1.0);
}

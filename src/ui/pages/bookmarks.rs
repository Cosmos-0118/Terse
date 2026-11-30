//! Bookmarks manager page (`terse://bookmarks`), reusing the native page kit:
//! type-to-search, folder filter chips, inline folder creation, per-row copy/move/remove,
//! and right-click context menus.

use std::time::{Duration, Instant};

use super::kit::{self, Scroll};
use crate::app::actions::AppAction;
use crate::engine::favicon::FaviconCache;
use crate::model::bookmarks::{Bookmark, Bookmarks};
use crate::model::omnibox::host_of;
use crate::platform::gfx::{Align, Rect, pt};
use crate::ui::widgets::{button, wash};
use crate::ui::{Ui, icons, id_of, theme};

const CONTENT_MAX: f32 = 860.0;
const ROW_H: f32 = 52.0;
const PAD_X: f32 = 16.0;
const COPIED_TTL: Duration = Duration::from_millis(1500);

pub struct BookmarksData<'a> {
    pub bookmarks: &'a Bookmarks,
    pub show_bar: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
enum Filter {
    #[default]
    All,
    Root,
    Folder(String),
}

#[derive(Default)]
pub struct BookmarksState {
    scroll: Scroll,
    query: String,
    filter: Filter,
    creating_folder: bool,
    new_folder: String,
    renaming: Option<(u64, String)>,
    copied: Option<(u64, Instant)>,
}

impl BookmarksState {
    pub fn mark_copied(&mut self, id: u64) {
        self.copied = Some((id, Instant::now()));
    }

    pub fn begin_rename(&mut self, id: u64, current_title: String) {
        self.creating_folder = false;
        self.new_folder.clear();
        self.query.clear();
        self.filter = Filter::All;
        self.renaming = Some((id, current_title));
    }
}

pub fn render(
    ui: &mut Ui,
    pane: Rect,
    state: &mut BookmarksState,
    data: BookmarksData<'_>,
    favicons: &mut FaviconCache,
    actions: &mut Vec<AppAction>,
) {
    let real = state.scroll.begin(ui, pane);
    let (x, w) = kit::column(pane, CONTENT_MAX);
    let top = pane.t + kit::TOP_PAD - state.scroll.offset;
    let mut y = top;

    // Drop inline rename if its bookmark was deleted.
    if state
        .renaming
        .as_ref()
        .is_some_and(|(id, _)| data.bookmarks.get(*id).is_none())
    {
        state.renaming = None;
    }

    // While renaming inline, consume typed characters before `search_field` sees them.
    if let Some((rid, ref mut draft)) = state.renaming {
        let mut commit = false;
        let mut cancel = false;
        for ch in std::mem::take(&mut ui.typed).chars() {
            match ch {
                '\r' | '\n' => commit = true,
                '\u{8}' => {
                    draft.pop();
                }
                '\u{1b}' => cancel = true,
                c if !c.is_control() && draft.chars().count() < 120 => draft.push(c),
                _ => {}
            }
        }
        if cancel {
            state.renaming = None;
        } else if commit {
            let trimmed = draft.trim().to_string();
            if !trimmed.is_empty() {
                actions.push(AppAction::RenameBookmark {
                    id: rid,
                    title: trimmed,
                });
                state.renaming = None;
            }
        }
    }

    // Keep the selected folder filter valid if that folder was removed.
    if let Filter::Folder(ref f) = state.filter
        && !data
            .bookmarks
            .folders
            .iter()
            .any(|name| name.eq_ignore_ascii_case(f))
    {
        state.filter = Filter::All;
    }

    let total = data.bookmarks.items.len();
    let folder_count = data.bookmarks.folders.len();
    let subtitle = match (total, folder_count) {
        (0, 0) => "No bookmarks saved yet".to_string(),
        (n, 0) => format!("{n} {}", if n == 1 { "bookmark" } else { "bookmarks" }),
        (n, f) => format!(
            "{n} {} · {f} {}",
            if n == 1 { "bookmark" } else { "bookmarks" },
            if f == 1 { "folder" } else { "folders" }
        ),
    };

    let reserve = if w < 560.0 { 0.0 } else { 236.0 };
    let head_b = kit::header(ui, x, w, y, reserve, "Bookmarks", &subtitle, |g, c, col| {
        icons::star(g, c, 22.0, col, true)
    });
    if w >= 560.0 {
        let bar_label = if data.show_bar { "Hide bar" } else { "Show bar" };
        let bar_w = 96.0;
        let folder_w = 114.0;
        let bar_r = Rect::xywh(x + w - bar_w, y + 6.0, bar_w, 32.0);
        let folder_r = Rect::xywh(bar_r.l - 8.0 - folder_w, y + 6.0, folder_w, 32.0);
        if button(ui, id_of("bm-new-folder-btn"), folder_r, "+ New folder", true) {
            state.creating_folder = !state.creating_folder;
            state.new_folder.clear();
            state.renaming = None;
        }
        if button(ui, id_of("bm-toggle-bar-btn"), bar_r, bar_label, true) {
            actions.push(AppAction::SetShowBookmarksBar(!data.show_bar));
        }
    }
    y = head_b + 20.0;

    // Inline new-folder prompt (captures typing while open).
    if state.creating_folder {
        let prompt_r = Rect::xywh(x, y, w, 42.0);
        let submit = folder_prompt(ui, prompt_r, &mut state.new_folder, &mut state.creating_folder);
        if let Some(name) = submit {
            actions.push(AppAction::AddBookmarkFolder(name));
            state.creating_folder = false;
            state.new_folder.clear();
        }
        y += 42.0 + 14.0;
    } else {
        kit::search_field(
            ui,
            id_of("bm-search"),
            Rect::xywh(x, y, w, 42.0),
            &mut state.query,
            "Search bookmarks",
        );
        y += 42.0 + 14.0;
    }

    // Folder filter chips: All, Bookmarks bar (root), and each folder.
    let mut chips: Vec<(String, bool)> = Vec::with_capacity(2 + data.bookmarks.folders.len());
    chips.push(("All".to_string(), state.filter == Filter::All));
    chips.push(("Bookmarks bar".to_string(), state.filter == Filter::Root));
    for f in &data.bookmarks.folders {
        let active = matches!(&state.filter, Filter::Folder(cur) if cur.eq_ignore_ascii_case(f));
        chips.push((f.clone(), active));
    }
    let (chips_b, hit) = kit::chip_row(ui, "bm-folder-chips", x, y, w, &chips);
    if let Some(i) = hit {
        state.filter = match i {
            0 => Filter::All,
            1 => Filter::Root,
            idx => Filter::Folder(data.bookmarks.folders[idx - 2].clone()),
        };
    }
    y = chips_b + 10.0;

    // If viewing a specific folder, offer a safe "Remove folder" action (items return to root).
    if let Filter::Folder(ref folder_name) = state.filter {
        let row_r = Rect::xywh(x, y, w, 28.0);
        ui.g.text_ex(
            Rect::ltrb(x + 4.0, row_r.t, x + w - 120.0, row_r.b),
            &format!("Folder: {folder_name}"),
            13.0,
            theme::text_dim(),
            Align::Left,
            false,
            true,
        );
        let rm_r = Rect::xywh(x + w - 116.0, row_r.t, 116.0, 26.0);
        if button(ui, id_of("bm-rm-folder"), rm_r, "Remove folder", true) {
            actions.push(AppAction::RemoveBookmarkFolder(folder_name.clone()));
            state.filter = Filter::All;
        }
        y += 34.0;
    }

    let q = state.query.trim().to_ascii_lowercase();
    let matches: Vec<&Bookmark> = data
        .bookmarks
        .items
        .iter()
        .filter(|b| match &state.filter {
            Filter::All => true,
            Filter::Root => b.folder.is_none(),
            Filter::Folder(f) => b
                .folder
                .as_deref()
                .is_some_and(|bf| bf.eq_ignore_ascii_case(f)),
        })
        .filter(|b| {
            q.is_empty()
                || b.title.to_ascii_lowercase().contains(&q)
                || b.url.to_ascii_lowercase().contains(&q)
                || b.folder
                    .as_deref()
                    .is_some_and(|f| f.to_ascii_lowercase().contains(&q))
        })
        .collect();

    if matches.is_empty() {
        let (title, note) = if total == 0 {
            (
                "No bookmarks yet",
                "Press Ctrl+D or click the star in the address bar to save a page.".to_string(),
            )
        } else if !q.is_empty() {
            (
                "No matching bookmarks",
                format!("Nothing matches \u{201c}{}\u{201d}.", state.query.trim()),
            )
        } else {
            (
                "This folder is empty",
                "Right-click any bookmark to move it into this folder.".to_string(),
            )
        };
        let mid = y + 90.0;
        icons::star(&mut ui.g, pt(x + w / 2.0, mid - 36.0), 30.0, theme::text_faint(), false);
        ui.g.text_ex(
            Rect::ltrb(x, mid - 8.0, x + w, mid + 14.0),
            title,
            15.0,
            theme::text(),
            Align::Center,
            true,
            true,
        );
        ui.g.text_ex(
            Rect::ltrb(x, mid + 14.0, x + w, mid + 34.0),
            &note,
            13.0,
            theme::text_dim(),
            Align::Center,
            false,
            true,
        );
        y = mid + 60.0;
    } else {
        let card_h = matches.len() as f32 * ROW_H;
        let card = Rect::xywh(x, y, w, card_h);
        kit::panel(ui, card);

        for (i, bm) in matches.iter().enumerate() {
            let ry = y + i as f32 * ROW_H;
            let row = Rect::xywh(x, ry, w, ROW_H);
            if i > 0 {
                ui.g.line(
                    pt(x + PAD_X, ry),
                    pt(x + w - PAD_X, ry),
                    theme::divider(),
                    1.0,
                );
            }
            if row.b < pane.t || row.t > pane.b {
                continue;
            }
            let cy = row.center().y;
            let row_id = id_of(("bm-row", bm.id));
            let ic = pt(row.l + PAD_X + 10.0, cy);
            let paint_favicon = |ui: &mut Ui, favicons: &mut FaviconCache| {
                let icon = bm
                    .favicon_url
                    .as_deref()
                    .and_then(|u| favicons.get(u).map(|ic| (u, ic)));
                match icon {
                    Some((url, icon)) => ui.g.image(
                        url,
                        icon.w,
                        icon.h,
                        &icon.rgba,
                        Rect::center_size(ic, 16.0, 16.0),
                    ),
                    None => {
                        let fallback = host_of(&bm.url).unwrap_or_else(|| bm.title.clone());
                        icons::letter_badge(&mut ui.g, ic, 18.0, &fallback);
                    }
                }
            };

            // Inline rename editor for this bookmark.
            if state.renaming.as_ref().is_some_and(|(rid, _)| *rid == bm.id) {
                paint_favicon(ui, favicons);
                let draft = state
                    .renaming
                    .as_ref()
                    .map(|(_, d)| d.as_str())
                    .unwrap_or("");
                let cancel_w = 68.0;
                let save_w = 60.0;
                let cancel_r = Rect::xywh(row.r - PAD_X - cancel_w, cy - 15.0, cancel_w, 30.0);
                let save_r = Rect::xywh(cancel_r.l - 6.0 - save_w, cy - 15.0, save_w, 30.0);
                let field_l = row.l + PAD_X + 32.0;
                let field_r = (save_r.l - 8.0).max(field_l + 80.0);
                let field = Rect::ltrb(field_l, cy - 16.0, field_r, cy + 16.0);

                ui.g.fill_rect(field, 8.0, theme::field());
                ui.g.stroke_rect(field, 8.0, theme::accent().mul_alpha(0.85), 1.5);
                let inner_l = field.l + 10.0;
                let inner_r = field.r - 10.0;
                let line = Rect::ltrb(inner_l, cy - 11.0, inner_r, cy + 11.0);
                if draft.is_empty() {
                    ui.g.text_ex(line, "Bookmark name…", 13.5, theme::text_faint(), Align::Left, false, true);
                } else {
                    ui.g.text_ex(line, draft, 13.5, theme::text(), Align::Left, false, true);
                }
                let caret_x = (inner_l + ui.g.measure(draft, 13.5, false)).min(inner_r);
                if ((ui.time / 0.5) as u64).is_multiple_of(2) {
                    ui.g.line(pt(caret_x + 1.0, cy - 8.0), pt(caret_x + 1.0, cy + 8.0), theme::text(), 1.2);
                }
                ui.request_frame_after(Duration::from_millis(500));

                let can_save = !draft.trim().is_empty();
                if button(ui, id_of(("bm-rename-save", bm.id)), save_r, "Save", can_save) {
                    actions.push(AppAction::RenameBookmark {
                        id: bm.id,
                        title: draft.trim().to_string(),
                    });
                    state.renaming = None;
                }
                if button(ui, id_of(("bm-rename-cancel", bm.id)), cancel_r, "Cancel", true) {
                    state.renaming = None;
                }
                continue;
            }

            // Action buttons on the right (registered before the row so clicks don't open the URL).
            let del_r = Rect::center_size(pt(row.r - 24.0, cy), 28.0, 28.0);
            let copy_r = Rect::center_size(pt(del_r.l - 18.0, cy), 28.0, 28.0);
            let rename_r = Rect::center_size(pt(copy_r.l - 18.0, cy), 28.0, 28.0);
            let menu_r = Rect::center_size(pt(rename_r.l - 18.0, cy), 28.0, 28.0);

            let del_id = id_of(("bm-del", bm.id));
            let copy_id = id_of(("bm-copy", bm.id));
            let rename_id = id_of(("bm-rename", bm.id));
            let menu_id = id_of(("bm-menu", bm.id));

            let del_resp = ui.interact(del_id, del_r);
            let copy_resp = ui.interact(copy_id, copy_r);
            let rename_resp = ui.interact(rename_id, rename_r);
            let menu_resp = ui.interact(menu_id, menu_r);

            let row_resp = ui.interact(row_id, row);
            let (rh, rp) = ui.hover_press(row_id, &row_resp);
            let any_hover = row_resp.hovered
                || del_resp.hovered
                || copy_resp.hovered
                || rename_resp.hovered
                || menu_resp.hovered;
            if rh > 0.0 || any_hover {
                let inset = Rect::ltrb(row.l + 4.0, row.t + 3.0, row.r - 4.0, row.b - 3.0);
                ui.g.fill_rect(inset, 8.0, wash(rh.max(if any_hover { 0.8 } else { 0.0 }), rp));
            }
            paint_favicon(ui, favicons);

            // Optional folder tag pill when viewing "All".
            let mut text_r = menu_r.l - 12.0;
            if state.filter == Filter::All
                && let Some(ref folder) = bm.folder
            {
                let fw = (ui.g.measure(folder, 11.5, false) + 16.0).min(120.0);
                let pill = Rect::xywh(text_r - fw, cy - 11.0, fw, 22.0);
                ui.g.fill_rect(pill, 11.0, theme::chip());
                ui.g.text_ex(pill, folder, 11.5, theme::text_dim(), Align::Center, false, true);
                text_r = pill.l - 10.0;
            }

            // Title and URL.
            let text_l = row.l + PAD_X + 32.0;
            if text_r > text_l + 40.0 {
                ui.g.text_ex(
                    Rect::ltrb(text_l, ry + 7.0, text_r, ry + 27.0),
                    &bm.title,
                    13.5,
                    theme::text(),
                    Align::Left,
                    false,
                    true,
                );
                ui.g.text_ex(
                    Rect::ltrb(text_l, ry + 26.0, text_r, ry + 44.0),
                    &bm.url,
                    12.0,
                    theme::text_dim(),
                    Align::Left,
                    false,
                    true,
                );
            }

            // Paint right-hand action icons.
            let show_copied = state
                .copied
                .is_some_and(|(cid, at)| cid == bm.id && at.elapsed() < COPIED_TTL);
            if show_copied
                && let Some((_, at)) = state.copied
            {
                ui.request_frame_after(COPIED_TTL.saturating_sub(at.elapsed()));
            }
            if any_hover || show_copied {
                let (mh, mp) = ui.hover_press(menu_id, &menu_resp);
                if mh > 0.0 {
                    ui.g.fill_circle(menu_r.center(), 13.0, wash(mh, mp));
                }
                icons::folder(&mut ui.g, menu_r.center(), 13.0, theme::text_dim().lerp(theme::text(), mh));
                ui.tooltip(menu_id, menu_r, "Move to folder / actions");

                let (enh, enp) = ui.hover_press(rename_id, &rename_resp);
                if enh > 0.0 {
                    ui.g.fill_circle(rename_r.center(), 13.0, wash(enh, enp));
                }
                icons::pencil(&mut ui.g, rename_r.center(), 13.0, theme::text_dim().lerp(theme::text(), enh));
                ui.tooltip(rename_id, rename_r, "Rename");

                let (ch, cp) = ui.hover_press(copy_id, &copy_resp);
                if ch > 0.0 {
                    ui.g.fill_circle(copy_r.center(), 13.0, wash(ch, cp));
                }
                if show_copied {
                    icons::check(&mut ui.g, copy_r.center(), 13.0, theme::accent());
                } else {
                    icons::copy(&mut ui.g, copy_r.center(), 13.0, theme::text_dim().lerp(theme::text(), ch));
                }
                ui.tooltip(copy_id, copy_r, "Copy URL");

                let (dh, dp) = ui.hover_press(del_id, &del_resp);
                if dh > 0.0 {
                    ui.g.fill_circle(del_r.center(), 13.0, wash(dh, dp));
                }
                icons::close(&mut ui.g, del_r.center(), 9.0, theme::text_dim().lerp(theme::text(), dh));
                ui.tooltip(del_id, del_r, "Remove bookmark");
            }

            if del_resp.clicked {
                actions.push(AppAction::RemoveBookmark(bm.id));
            } else if copy_resp.clicked {
                actions.push(AppAction::CopyBookmarkUrl(bm.id));
            } else if rename_resp.clicked {
                state.creating_folder = false;
                state.new_folder.clear();
                state.renaming = Some((bm.id, bm.title.clone()));
            } else if menu_resp.clicked {
                actions.push(AppAction::BookmarkContextMenu {
                    id: bm.id,
                    pos: pt(menu_r.l, menu_r.b + 2.0),
                });
            } else if row_resp.clicked {
                actions.push(AppAction::Open(bm.url.clone()));
            } else if row_resp.middle_clicked {
                actions.push(AppAction::OpenNewTab(bm.url.clone()));
            } else if row_resp.right_clicked {
                actions.push(AppAction::BookmarkContextMenu {
                    id: bm.id,
                    pos: ui.input.mouse,
                });
            }
        }
        y += card_h + 24.0;
    }

    let content_h = (y - top) + kit::TOP_PAD;
    state.scroll.end(ui, pane, content_h, real);
}

fn folder_prompt(ui: &mut Ui, rect: Rect, text: &mut String, open: &mut bool) -> Option<String> {
    let mut submitted = false;
    for ch in std::mem::take(&mut ui.typed).chars() {
        match ch {
            '\r' | '\n' => submitted = true,
            '\u{8}' => {
                text.pop();
            }
            '\u{1b}' => {
                *open = false;
                text.clear();
                return None;
            }
            c if !c.is_control() && text.chars().count() < 48 => text.push(c),
            _ => {}
        }
    }

    let cy = rect.center().y;
    let cancel_w = 72.0;
    let add_w = 76.0;
    let cancel_r = Rect::xywh(rect.r - cancel_w, cy - 16.0, cancel_w, 32.0);
    let add_r = Rect::xywh(cancel_r.l - 6.0 - add_w, cy - 16.0, add_w, 32.0);
    let field = Rect::ltrb(rect.l, rect.t, (add_r.l - 8.0).max(rect.l + 120.0), rect.b);

    ui.g.fill_rect(field, field.h() / 2.0, theme::field());
    ui.g.stroke_rect(field, field.h() / 2.0, theme::accent().mul_alpha(0.8), 1.5);
    icons::folder(&mut ui.g, pt(field.l + 20.0, cy), 14.0, theme::accent());

    let left = field.l + 38.0;
    let right = field.r - 14.0;
    let line = Rect::ltrb(left, cy - 12.0, right, cy + 12.0);
    if text.is_empty() {
        ui.g.text_ex(line, "Folder name…", 14.0, theme::text_faint(), Align::Left, false, true);
    } else {
        ui.g.text_ex(line, text, 14.0, theme::text(), Align::Left, false, true);
    }
    let caret_x = (left + ui.g.measure(text, 14.0, false)).min(right);
    if ((ui.time / 0.5) as u64).is_multiple_of(2) {
        ui.g.line(pt(caret_x + 1.0, cy - 9.0), pt(caret_x + 1.0, cy + 9.0), theme::text(), 1.2);
    }
    ui.request_frame_after(Duration::from_millis(500));

    let can_add = !text.trim().is_empty();
    if button(ui, id_of("bm-folder-create"), add_r, "Create", can_add) {
        submitted = true;
    }
    if button(ui, id_of("bm-folder-cancel"), cancel_r, "Cancel", true) {
        *open = false;
        text.clear();
        return None;
    }
    if submitted && can_add {
        Some(text.trim().to_string())
    } else {
        None
    }
}

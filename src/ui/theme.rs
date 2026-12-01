//! Colour themes for the browser chrome and native pages. Every colour is read through a
//! lowercase accessor (`theme::text()`), so switching theme only changes one index.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use crate::model::settings::ThemeId;
use crate::platform::gfx::Color;

/// Index into [`palettes`] of the active theme.
static CURRENT: AtomicU8 = AtomicU8::new(0);
/// When true, locks the UI to the dedicated Incognito dark palette.
static INCOGNITO: AtomicBool = AtomicBool::new(false);

pub struct Palette {
    pub dark: bool,
    pub frame: Color,
    pub toolbar: Color,
    pub tab_hover: Color,
    pub field: Color,
    pub page: Color,
    pub card: Color,
    pub text: Color,
    pub accent: Color,
    pub accent_strong: Color,
    pub danger: Color,
    pub success: Color,
    pub warn: Color,
}

/// The handful of colours a theme is described by; the rest is derived from them.
struct Spec {
    dark: bool,
    frame: Color,
    toolbar: Color,
    page: Color,
    card: Color,
    field: Color,
    text: Color,
    accent: Color,
    accent_strong: Color,
    danger: Color,
    success: Color,
    warn: Color,
}

const fn c(r: u8, g: u8, b: u8) -> Color {
    Color::rgb(r, g, b)
}

impl Spec {
    fn build(&self) -> Palette {
        let Spec { dark, frame, toolbar, page, card, field, text, .. } = *self;
        Palette {
            dark,
            frame,
            toolbar,
            tab_hover: frame.lerp(toolbar, 0.5),
            field,
            page,
            card,
            text,
            accent: self.accent,
            accent_strong: self.accent_strong,
            danger: self.danger,
            success: self.success,
            warn: self.warn,
        }
    }
}

const DARK: Spec = Spec {
    dark: true,
    frame: c(28, 29, 32),
    toolbar: c(43, 44, 48),
    page: c(32, 33, 36),
    card: c(41, 42, 46),
    field: c(30, 31, 34),
    text: c(232, 234, 237),
    accent: c(138, 180, 248),
    accent_strong: c(66, 133, 244),
    danger: c(242, 139, 130),
    success: c(129, 201, 149),
    warn: c(253, 214, 99),
};

const LIGHT: Spec = Spec {
    dark: false,
    frame: c(222, 225, 230),
    toolbar: c(255, 255, 255),
    page: c(248, 249, 250),
    card: c(255, 255, 255),
    field: c(241, 243, 244),
    text: c(32, 33, 36),
    accent: c(26, 115, 232),
    accent_strong: c(26, 115, 232),
    danger: c(217, 48, 37),
    success: c(24, 128, 56),
    warn: c(176, 96, 0),
};

const CATPPUCCIN: Spec = Spec {
    dark: true,
    frame: c(17, 17, 27),
    toolbar: c(30, 30, 46),
    page: c(24, 24, 37),
    card: c(49, 50, 68),
    field: c(24, 24, 37),
    text: c(205, 214, 244),
    accent: c(137, 180, 250),
    accent_strong: c(110, 152, 236),
    danger: c(243, 139, 168),
    success: c(166, 227, 161),
    warn: c(249, 226, 175),
};

const NORD: Spec = Spec {
    dark: true,
    frame: c(34, 39, 49),
    toolbar: c(46, 52, 64),
    page: c(41, 46, 57),
    card: c(59, 66, 82),
    field: c(36, 41, 51),
    text: c(216, 222, 233),
    accent: c(136, 192, 208),
    accent_strong: c(94, 129, 172),
    danger: c(191, 97, 106),
    success: c(163, 190, 140),
    warn: c(235, 203, 139),
};

const TOKYO_NIGHT: Spec = Spec {
    dark: true,
    frame: c(22, 22, 30),
    toolbar: c(36, 40, 59),
    page: c(26, 27, 38),
    card: c(41, 46, 66),
    field: c(26, 27, 38),
    text: c(192, 202, 245),
    accent: c(122, 162, 247),
    accent_strong: c(61, 89, 161),
    danger: c(247, 118, 142),
    success: c(158, 206, 106),
    warn: c(224, 175, 104),
};

const GRUVBOX: Spec = Spec {
    dark: true,
    frame: c(29, 32, 33),
    toolbar: c(60, 56, 54),
    page: c(40, 40, 40),
    card: c(50, 48, 47),
    field: c(40, 40, 40),
    text: c(235, 219, 178),
    accent: c(250, 189, 47),
    accent_strong: c(215, 153, 33),
    danger: c(251, 73, 52),
    success: c(184, 187, 38),
    warn: c(254, 128, 25),
};

const ROSE_PINE: Spec = Spec {
    dark: true,
    frame: c(21, 19, 32),
    toolbar: c(31, 29, 46),
    page: c(25, 23, 36),
    card: c(38, 35, 58),
    field: c(21, 19, 32),
    text: c(224, 222, 244),
    accent: c(196, 167, 231),
    accent_strong: c(156, 125, 200),
    danger: c(235, 111, 146),
    success: c(156, 207, 216),
    warn: c(246, 193, 119),
};

const DRACULA: Spec = Spec {
    dark: true,
    frame: c(25, 26, 33),
    toolbar: c(40, 42, 54),
    page: c(33, 34, 44),
    card: c(52, 55, 70),
    field: c(33, 34, 44),
    text: c(248, 248, 242),
    accent: c(189, 147, 249),
    accent_strong: c(139, 98, 224),
    danger: c(255, 85, 85),
    success: c(80, 250, 123),
    warn: c(255, 184, 108),
};

/// Concrete themes, in the order of [`index_of`]. `System` is resolved to one of the first two.
fn palettes() -> &'static [Palette; 8] {
    static ALL: OnceLock<[Palette; 8]> = OnceLock::new();
    ALL.get_or_init(|| {
        [
            LIGHT.build(),
            DARK.build(),
            CATPPUCCIN.build(),
            NORD.build(),
            TOKYO_NIGHT.build(),
            GRUVBOX.build(),
            ROSE_PINE.build(),
            DRACULA.build(),
        ]
    })
}

fn index_of(id: ThemeId) -> u8 {
    match id {
        ThemeId::System => {
            if system_prefers_dark() {
                1
            } else {
                0
            }
        }
        ThemeId::Light => 0,
        ThemeId::Dark => 1,
        ThemeId::CatppuccinMocha => 2,
        ThemeId::Nord => 3,
        ThemeId::TokyoNight => 4,
        ThemeId::Gruvbox => 5,
        ThemeId::RosePine => 6,
        ThemeId::Dracula => 7,
    }
}

/// Whether Windows is set to dark app mode (`AppsUseLightTheme` = 0).
fn system_prefers_dark() -> bool {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    use windows_core::w;

    let mut data: u32 = 1;
    let mut size = size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut data as *mut u32).cast()),
            Some(&mut size),
        )
    };
    status.is_err() || data == 0
}

const INCOGNITO_SPEC: Spec = Spec {
    dark: true,
    frame: c(20, 20, 27),
    toolbar: c(34, 34, 44),
    page: c(24, 24, 32),
    card: c(36, 36, 48),
    field: c(23, 23, 31),
    text: c(235, 236, 245),
    accent: c(179, 157, 255),
    accent_strong: c(139, 108, 246),
    danger: c(242, 139, 130),
    success: c(129, 201, 149),
    warn: c(253, 214, 99),
};

fn incognito_palette() -> &'static Palette {
    static PAL: OnceLock<Palette> = OnceLock::new();
    PAL.get_or_init(|| INCOGNITO_SPEC.build())
}

/// Locks or unlocks the dedicated Incognito dark theme.
pub fn set_incognito(on: bool) {
    INCOGNITO.store(on, Ordering::Relaxed);
}

pub fn is_incognito() -> bool {
    INCOGNITO.load(Ordering::Relaxed)
}

/// Activates `id` (resolving `System` against the current Windows mode). Returns whether the
/// palette actually changed.
pub fn set(id: ThemeId) -> bool {
    let next = index_of(id);
    CURRENT.swap(next, Ordering::Relaxed) != next
}

/// The active palette.
pub fn palette() -> &'static Palette {
    if is_incognito() {
        incognito_palette()
    } else {
        &palettes()[CURRENT.load(Ordering::Relaxed) as usize]
    }
}

/// True when the active theme is dark (drives the page colour scheme).
pub fn is_dark() -> bool {
    palette().dark
}

/// Palette of a specific theme, for previews in the settings page.
pub fn preview(id: ThemeId) -> &'static Palette {
    &palettes()[index_of(id) as usize]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_theme_resolves_and_text_contrasts_with_the_page() {
        let lum = |c: Color| 0.2126 * c.r + 0.7152 * c.g + 0.0722 * c.b;
        for id in ThemeId::ALL {
            let p = preview(id);
            assert!((lum(p.text) - lum(p.page)).abs() > 0.5, "{id:?} text is hard to read");
            assert_eq!(p.dark, lum(p.page) < 0.5, "{id:?} dark flag disagrees with its page colour");
        }
        let incog = incognito_palette();
        assert!(incog.dark);
        assert!((lum(incog.text) - lum(incog.page)).abs() > 0.5, "incognito text is hard to read");
        assert!(lum(incog.page) < 0.5);
    }
}

macro_rules! accessors {
    ($($name:ident),* $(,)?) => {
        $(
            #[inline]
            pub fn $name() -> Color {
                palette().$name
            }
        )*
    };
}
accessors!(danger, success, warn);

/// Strong accent used by switches and focus fills; follows Start Page accent overrides when set.
#[inline]
pub fn accent_strong() -> Color {
    if is_incognito() {
        return palette().accent_strong;
    }
    unpacked(OVERRIDES[6].load(Ordering::Relaxed)).unwrap_or_else(|| palette().accent_strong)
}

/// Colours a Start Page theme (`theme.json` > `chrome`) may replace, one lock-free slot each:
/// `0` is unset, otherwise `0xFF000000 | 0xRRGGBB`.
const OVERRIDE_SLOTS: usize = 7;
static OVERRIDES: [std::sync::atomic::AtomicU32; OVERRIDE_SLOTS] =
    [const { std::sync::atomic::AtomicU32::new(0) }; OVERRIDE_SLOTS];

fn unpacked(v: u32) -> Option<Color> {
    (v != 0).then(|| Color::rgb((v >> 16) as u8, (v >> 8) as u8, v as u8))
}

macro_rules! overridable {
    ($($slot:literal => $name:ident),* $(,)?) => {
        $(
            #[inline]
            pub fn $name() -> Color {
                if is_incognito() {
                    return palette().$name;
                }
                unpacked(OVERRIDES[$slot].load(Ordering::Relaxed)).unwrap_or_else(|| palette().$name)
            }
        )*
    };
}

overridable!(0 => frame, 1 => toolbar, 2 => tab_hover, 3 => field, 4 => page, 5 => text, 6 => accent);

// Derived colours. They use the same formulas as `Spec::build` but start from the overridable
// colours above, so a custom Start Page theme re-tints every surface built on them.

/// Card surface: the palette's, unless the theme replaces the page, then a step off the page.
pub fn card() -> Color {
    if is_incognito() {
        return palette().card;
    }
    match unpacked(OVERRIDES[4].load(Ordering::Relaxed)) {
        Some(page) => page.lerp(text(), 0.06),
        None => palette().card,
    }
}
pub fn field_hover() -> Color {
    field().lerp(text(), 0.04)
}
pub fn button_hover() -> Color {
    text().mul_alpha(0.07)
}
pub fn button_press() -> Color {
    text().mul_alpha(0.12)
}
pub fn border() -> Color {
    toolbar().lerp(text(), 0.14)
}
pub fn divider() -> Color {
    toolbar().lerp(text(), 0.09)
}
pub fn text_dim() -> Color {
    text().lerp(toolbar(), 0.38)
}
pub fn text_faint() -> Color {
    text().lerp(toolbar(), 0.58)
}
pub fn icon() -> Color {
    text().lerp(toolbar(), 0.14)
}
pub fn toggle_off() -> Color {
    toolbar().lerp(text(), 0.2)
}
pub fn chip() -> Color {
    card().lerp(text(), 0.09)
}
pub fn chip_hover() -> Color {
    card().lerp(text(), 0.15)
}
pub fn card_border() -> Color {
    text().mul_alpha(0.06)
}
pub fn selected() -> Color {
    accent().mul_alpha(0.14)
}
pub fn scroll_thumb() -> Color {
    text().mul_alpha(0.16)
}
pub fn keycap() -> Color {
    card().lerp(text(), 0.08)
}
pub fn keycap_edge() -> Color {
    keycap().lerp(Color::rgb(0, 0, 0), if palette().dark { 0.55 } else { 0.2 })
}

fn luminance(c: Color) -> f32 {
    0.2126 * c.r + 0.7152 * c.g + 0.0722 * c.b
}

/// True while a Start Page theme replaces any of the browser theme's colours.
pub fn has_overrides() -> bool {
    OVERRIDES.iter().any(|o| o.load(Ordering::Relaxed) != 0)
}

/// Applies a theme's colour overrides (`None` clears them). A text colour that would be hard to
/// read on the toolbar or page is ignored. Returns whether anything changed.
pub fn set_overrides(o: Option<&crate::model::themes::ChromeOverrides>) -> bool {
    let o = o.map(|o| o.sanitized()).unwrap_or_default();
    let pack = |v: &Option<String>| {
        v.as_deref()
            .and_then(crate::model::themes::parse_hex)
            .map_or(0, |[r, g, b]| 0xFF00_0000 | (r as u32) << 16 | (g as u32) << 8 | b as u32)
    };
    let mut next = [
        pack(&o.frame),
        pack(&o.toolbar),
        pack(&o.tab_hover),
        pack(&o.field),
        pack(&o.page),
        pack(&o.text),
        pack(&o.accent),
    ];
    if let Some(text) = unpacked(next[5]) {
        let base = |slot: usize, fallback: Color| unpacked(next[slot]).unwrap_or(fallback);
        let p = palette();
        let worst = (luminance(text) - luminance(base(1, p.toolbar)))
            .abs()
            .min((luminance(text) - luminance(base(4, p.page))).abs());
        if worst < 0.35 {
            next[5] = 0;
        }
    }
    let mut changed = false;
    for (slot, v) in OVERRIDES.iter().zip(next) {
        changed |= slot.swap(v, Ordering::Relaxed) != v;
    }
    changed
}

/// Colour as `#rrggbb`, for the Start Page's CSS variables.
pub fn hex(c: Color) -> String {
    let b = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    format!("#{:02x}{:02x}{:02x}", b(c.r), b(c.g), b(c.b))
}

//! Colours, sizes and fonts of HifiMule, as a CPUI theme. `DESIGN.md` says what they are for.

use cpui::{Color, FontSet, FontSpec, Theme};

pub const APP_BG: Color = Color::hex(0x0b1020);
pub const APP_BG_START: Color = Color::hex(0x101827);
pub const APP_BG_END: Color = Color::hex(0x0a0d16);
pub const LIBRARY_BG: Color = Color::hex(0x151d31).alpha(0.86);
pub const HEADER_BG: Color = Color::hex(0x141d31).alpha(0.95);
pub const BROWSE_BAR_BG: Color = Color::hex(0x1a273b).alpha(0.96);
pub const BAR_BG: Color = Color::hex(0x151d31).alpha(0.96);
pub const QUICK_NAV_BG: Color = Color::hex(0x1e293b).alpha(0.92);
pub const BASKET_BG: Color = Color::hex(0x0c1221).alpha(0.94);
pub const SURFACE: Color = Color::hex(0x24252b);
pub const ARTWORK_BG: Color = Color::hex(0x2a2b31);
pub const ACCENT: Color = Color::hex(0x22b8f0);
pub const PRIMARY: Color = Color::hex(0x27bafd);
pub const INK: Color = Color::hex(0xf1f5f9);
pub const INK_DIM: Color = Color::hex(0xb0bac6);
/// Small actions beside a name.
pub const QUIET: Color = Color::hex(0x8e8e9a);
pub const CHIP_BG: Color = Color::hex(0x0a101e).alpha(0.62);
pub const DANGER: Color = Color::hex(0xef4444);
pub const AMBER: Color = Color::hex(0xebb334);
pub const BORDER: Color = WHITE.alpha(0.1);
pub const BORDER_SOFT: Color = WHITE.alpha(0.08);
pub const BORDER_FAINT: Color = WHITE.alpha(0.06);
pub const FILL: Color = WHITE.alpha(0.03);
pub const FILL_HOVER: Color = WHITE.alpha(0.06);
/// The same as an opaque color, for the `muted` of toggles and of what folds: there, CPUI fades it
/// in by setting its opacity, and would end with plain white under white words.
pub const HOVER: Color = Color::hex(0x2c3344);
pub const SPLASH_PRIMARY: Color = Color::hex(0x8b5cf6);
pub const SPLASH_BG: Color = Color::hex(0x1a2336).alpha(0.97);
const WHITE: Color = Color::hex(0xffffff);

pub fn theme() -> Theme {
    let theme = Theme::dark().with_font_size(16);
    Theme {
        background: APP_BG,
        foreground: INK,
        surface: SURFACE,
        muted: FILL_HOVER,
        muted_foreground: INK_DIM,
        border: BORDER,
        border_strong: WHITE.alpha(0.2),
        accent: PRIMARY,
        accent_hover: Color::hex(0x52c9fe),
        accent_active: Color::hex(0x0ea5e9),
        accent_foreground: APP_BG,
        danger: DANGER,
        danger_foreground: WHITE,
        ring: ACCENT,
        selection: ACCENT.alpha(0.4),
        shadow: Color::hex(0x000000).alpha(0.35),
        font_size_sm: 13.0,
        font_size_heading: 24.0,
        font_size_title: 32.0,
        radius_sm: 3.0,
        radius: 4.0,
        radius_lg: 8.0,
        control_height_sm: 30.0,
        control_height: 40.0,
        control_height_lg: 48.0,
        ..theme
    }
}

/// Inter, built in, with the system's fonts after it for the scripts it lacks.
pub fn fonts() -> FontSet {
    let mut fonts = FontSet::default();
    let inter = [
        FontSpec::Bytes(include_bytes!("../assets/fonts/Inter-Regular.ttf")),
        FontSpec::Bytes(include_bytes!("../assets/fonts/Inter-SemiBold.ttf")),
    ];
    fonts.ui.splice(0..0, inter);
    fonts
}

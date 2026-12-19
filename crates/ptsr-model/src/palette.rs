//! Exact palette tokens of the reference PTSR renderer. Values are 0xRRGGBB.
use super::Theme;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    pub bg: u32,
    pub panel: u32,
    pub border: u32,
    pub text: u32,
    pub muted: u32,
    pub accent: u32,
    pub tab_active: u32,
    pub tab_inactive: u32,
    pub hover: u32,
    pub toolbar_bg: u32,
}
pub const LIGHT: Palette = Palette {
    bg: 0xf0f0f0,
    panel: 0xffffff,
    border: 0xc8c8c8,
    text: 0x1e1e1e,
    muted: 0x666666,
    accent: 0x0451a5,
    tab_active: 0xffffff,
    tab_inactive: 0xe4e4e4,
    hover: 0xe8e8e8,
    toolbar_bg: 0xfafafa,
};
pub const DARK: Palette = Palette {
    bg: 0x111820,
    panel: 0x18212d,
    border: 0x35455a,
    text: 0xe6edf5,
    muted: 0xacbdd2,
    accent: 0x2ce4cc,
    tab_active: 0x18212d,
    tab_inactive: 0x202b39,
    hover: 0x32485c,
    toolbar_bg: 0x202b39,
};
pub const BLACK_GREEN: Palette = Palette {
    bg: 0x000000,
    panel: 0x000000,
    toolbar_bg: 0x000000,
    text: 0x32965a,
    muted: 0x559263,
    accent: 0x72d996,
    border: 0x39784c,
    tab_active: 0x091b0d,
    tab_inactive: 0x020803,
    hover: 0x071708,
};
impl Theme {
    pub fn palette(self) -> Palette {
        match self {
            Self::Light => LIGHT,
            Self::Dark => DARK,
            Self::BlackGreen => BLACK_GREEN,
        }
    }
}

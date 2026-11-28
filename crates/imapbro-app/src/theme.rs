//! The app's own colours on top of gpui-kit's theme.
//!
//! Greys, borders and backgrounds are the theme's. What is ours is one accent
//! colour, used for the main action, for what is selected and for what is
//! unread, and a small palette that tells senders and accounts apart.

use gpui_kit::component::Theme;
use gpui_kit::{App, Hsla, rgb};

/// The accent. Change it here and everything that uses it follows.
pub const ACCENT: u32 = 0x2F5FD0;
/// The accent under the pointer and while pressed.
const ACCENT_HOVER: u32 = 0x2853B8;
const ACCENT_ACTIVE: u32 = 0x2148A3;

/// Puts the accent into the theme. Loading a theme or changing between light
/// and dark replaces the theme's colours, so call this again after either.
pub fn apply(cx: &mut App) {
    Theme::update(cx, |theme| {
        let accent: Hsla = rgb(ACCENT).into();
        let white: Hsla = rgb(0xFFFFFF).into();
        theme.primary = accent;
        theme.primary_hover = rgb(ACCENT_HOVER).into();
        theme.primary_active = rgb(ACCENT_ACTIVE).into();
        theme.primary_foreground = white;
        theme.button_primary = accent;
        theme.button_primary_hover = rgb(ACCENT_HOVER).into();
        theme.button_primary_active = rgb(ACCENT_ACTIVE).into();
        theme.button_primary_foreground = white;
        theme.ring = accent;
        theme.link = accent;
        theme.progress_bar = accent;
        // What is selected is tinted, not filled: the text on it stays the
        // ordinary text colour, in light and dark alike.
        theme.list_active = accent.opacity(0.12);
        theme.list_active_border = accent;
        theme.sidebar_accent = accent.opacity(0.12);
    });
}

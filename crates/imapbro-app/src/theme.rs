//! The app's own colours on top of gpui-kit's theme, and the choice between
//! its light and dark looks.
//!
//! Greys, borders and backgrounds are the theme's. What is ours is one accent
//! colour, used for the main action, for what is selected and for what is
//! unread, and a small palette that tells senders and accounts apart.

use std::sync::atomic::{AtomicU8, Ordering};

use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::{App, Hsla, Window, rgb};

/// The accent. Change it here and everything that uses it follows.
pub const ACCENT: u32 = 0x2F5FD0;
/// The accent under the pointer and while pressed.
const ACCENT_HOVER: u32 = 0x2853B8;
const ACCENT_ACTIVE: u32 = 0x2148A3;
/// The accent on a dark background: lighter, so that an icon or a word in it
/// can still be read, and still dark enough for white text on a button.
const ACCENT_ON_DARK: u32 = 0x6E7EF5;
const ACCENT_ON_DARK_HOVER: u32 = 0x8090F8;
const ACCENT_ON_DARK_ACTIVE: u32 = 0x6272E6;
/// What fills the main button of a screen: the accent with less of its
/// colour, so that a button is found without shouting over what is read.
pub const BUTTON: u32 = 0x3659AB;
const BUTTON_HOVER: u32 = 0x2F4F99;
const BUTTON_ACTIVE: u32 = 0x294688;
const BUTTON_ON_DARK: u32 = 0x5F6EE6;
const BUTTON_ON_DARK_HOVER: u32 = 0x6C7BEF;
const BUTTON_ON_DARK_ACTIVE: u32 = 0x5463D6;

/// The dark look is a deep indigo, not black: every grey of the theme's
/// dark surfaces takes this hue and this much of it, and is lifted from
/// near black to where the window's background is `NIGHT_FLOOR` light.
const NIGHT_HUE: f32 = 238. / 360.;
const NIGHT_SATURATION: f32 = 0.26;
const NIGHT_FLOOR: f32 = 0.19;
/// The theme's own darkest grey, which becomes the floor.
const THEME_FLOOR: f32 = 0.04;

/// A grey surface of the dark theme in the indigo of the dark look. A
/// colour that has a hue already is left alone, so doing this twice changes
/// nothing; so is one that is fully transparent.
fn night(colour: Hsla) -> Hsla {
    if colour.s > 0.1 || colour.l > 0.5 || colour.a == 0. {
        return colour;
    }
    Hsla {
        h: NIGHT_HUE,
        s: NIGHT_SATURATION,
        l: NIGHT_FLOOR + (colour.l - THEME_FLOOR).max(0.) * 0.9,
        a: colour.a,
    }
}

/// Grey text of the dark theme with a little of the same hue.
fn night_text(colour: Hsla) -> Hsla {
    if colour.s > 0.1 || colour.l <= 0.5 {
        return colour;
    }
    Hsla {
        h: NIGHT_HUE,
        s: 0.18,
        ..colour
    }
}

/// Whether the app is drawn light or dark.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Appearance {
    /// As the system is.
    System,
    Light,
    Dark,
}

impl Appearance {
    pub const ALL: [Self; 3] = [Self::System, Self::Light, Self::Dark];

    /// What the choice is stored as in the settings; the system's is the
    /// absence of a choice.
    pub fn code(self) -> Option<&'static str> {
        match self {
            Self::System => None,
            Self::Light => Some("light"),
            Self::Dark => Some("dark"),
        }
    }

    pub fn from_code(code: Option<&str>) -> Self {
        match code {
            Some("light") => Self::Light,
            Some("dark") => Self::Dark,
            _ => Self::System,
        }
    }
}

static CHOSEN: AtomicU8 = AtomicU8::new(0);

/// The appearance the user chose.
pub fn appearance() -> Appearance {
    match CHOSEN.load(Ordering::Relaxed) {
        1 => Appearance::Light,
        2 => Appearance::Dark,
        _ => Appearance::System,
    }
}

/// Draws the app light, dark or as the system is, with our accent.
pub fn set(appearance: Appearance, window: Option<&mut Window>, cx: &mut App) {
    let number = match appearance {
        Appearance::System => 0,
        Appearance::Light => 1,
        Appearance::Dark => 2,
    };
    CHOSEN.store(number, Ordering::Relaxed);
    match appearance {
        Appearance::System => Theme::sync_system_appearance(window, cx),
        Appearance::Light => Theme::change(ThemeMode::Light, window, cx),
        Appearance::Dark => Theme::change(ThemeMode::Dark, window, cx),
    }
    apply(cx);
}

/// The system went light or dark; follow it if that is the user's choice.
pub fn system_changed(window: &mut Window, cx: &mut App) {
    if appearance() == Appearance::System {
        set(Appearance::System, Some(window), cx);
    }
}

/// Puts the accent into the theme. Loading a theme or changing between light
/// and dark replaces the theme's colours, so this runs again after either.
fn apply(cx: &mut App) {
    Theme::update(cx, |theme| {
        let (accent, hover, active) = if theme.mode.is_dark() {
            (ACCENT_ON_DARK, ACCENT_ON_DARK_HOVER, ACCENT_ON_DARK_ACTIVE)
        } else {
            (ACCENT, ACCENT_HOVER, ACCENT_ACTIVE)
        };
        let (button, button_hover, button_active) = if theme.mode.is_dark() {
            (BUTTON_ON_DARK, BUTTON_ON_DARK_HOVER, BUTTON_ON_DARK_ACTIVE)
        } else {
            (BUTTON, BUTTON_HOVER, BUTTON_ACTIVE)
        };
        let button: Hsla = rgb(button).into();
        let button_hover: Hsla = rgb(button_hover).into();
        let button_active: Hsla = rgb(button_active).into();
        let accent: Hsla = rgb(accent).into();
        let hover: Hsla = rgb(hover).into();
        let active: Hsla = rgb(active).into();
        let white: Hsla = rgb(0xFFFFFF).into();
        theme.primary = accent;
        theme.primary_hover = hover;
        theme.primary_active = active;
        theme.primary_foreground = white;
        theme.button_primary = button;
        theme.button_primary_hover = button_hover;
        theme.button_primary_active = button_active;
        theme.button_primary_foreground = white;
        theme.ring = accent;
        theme.link = accent;
        theme.progress_bar = accent;
        // What is selected is tinted, not filled: the text on it stays the
        // ordinary text colour, in light and dark alike.
        let tint = if theme.mode.is_dark() { 0.22 } else { 0.12 };
        theme.list_active = accent.opacity(tint);
        theme.list_active_border = accent;
        theme.sidebar_accent = accent.opacity(tint);
        if theme.mode.is_dark() {
            for surface in [
                &mut theme.colors.background,
                &mut theme.colors.border,
                &mut theme.colors.accent,
                &mut theme.colors.accordion,
                &mut theme.colors.button,
                &mut theme.colors.button_hover,
                &mut theme.colors.button_active,
                &mut theme.colors.button_secondary,
                &mut theme.colors.button_secondary_hover,
                &mut theme.colors.button_secondary_active,
                &mut theme.colors.group_box,
                &mut theme.colors.description_list_label,
                &mut theme.colors.input,
                &mut theme.colors.list,
                &mut theme.colors.list_even,
                &mut theme.colors.list_head,
                &mut theme.colors.list_hover,
                &mut theme.colors.muted,
                &mut theme.colors.popover,
                &mut theme.colors.secondary,
                &mut theme.colors.secondary_hover,
                &mut theme.colors.secondary_active,
                &mut theme.colors.sidebar,
                &mut theme.colors.sidebar_border,
                &mut theme.colors.skeleton,
                &mut theme.colors.switch,
                &mut theme.colors.tab_active,
                &mut theme.colors.tab_bar,
                &mut theme.colors.tab_bar_segmented,
                &mut theme.colors.table,
                &mut theme.colors.table_even,
                &mut theme.colors.table_head,
                &mut theme.colors.table_hover,
                &mut theme.colors.table_row_border,
                &mut theme.colors.title_bar,
                &mut theme.colors.title_bar_border,
                &mut theme.colors.status_bar,
                &mut theme.colors.status_bar_border,
                &mut theme.colors.window_border,
                &mut theme.colors.scrollbar_thumb,
                &mut theme.colors.scrollbar_thumb_hover,
                &mut theme.colors.slider_thumb,
            ] {
                *surface = night(*surface);
            }
            theme.muted_foreground = night_text(theme.muted_foreground);
            theme.table_head_foreground = night_text(theme.table_head_foreground);
        }
    });
}

#[cfg(test)]
mod tests {
    use gpui_kit::hsla;

    use super::{Appearance, NIGHT_FLOOR, night};

    #[test]
    fn the_greys_of_the_dark_look_turn_indigo_once() {
        let black = hsla(0., 0., 0.04, 1.);
        let once = night(black);
        assert!((once.l - NIGHT_FLOOR).abs() < 0.001 && once.s > 0.2);
        assert_eq!(night(once), once);
        // A colour and white are not surfaces of the night.
        let red = hsla(0., 0.8, 0.4, 1.);
        assert_eq!(night(red), red);
        let white = hsla(0., 0., 0.98, 1.);
        assert_eq!(night(white), white);
    }

    #[test]
    fn the_choice_of_appearance_survives_the_settings() {
        for choice in Appearance::ALL {
            assert_eq!(Appearance::from_code(choice.code()), choice);
        }
        assert_eq!(Appearance::from_code(Some("purple")), Appearance::System);
    }
}

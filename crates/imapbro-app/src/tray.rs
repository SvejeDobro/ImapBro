//! The icon in the notification area (the "tray"), for a window that is
//! minimized there instead of to the taskbar.
//!
//! It is the user's choice, on the settings screen. While it is on the icon
//! is there for as long as the app runs; a minimized window leaves the
//! taskbar, and the app goes on as it does behind any minimized window,
//! syncing by the clock included. A click on the icon brings the window
//! back; its menu also starts a sync and closes the app. Closing the window
//! closes the app, as it always did.
//!
//! The icon and its menu are the system's own, so they ask through a
//! channel (`listen`, `Asked`) and never touch the app themselves: they are
//! called by Windows in the middle of whatever the app was doing.
//!
//! Only on Windows; elsewhere there is no icon and nothing is ever hidden.

use std::sync::Mutex;

use futures::channel::mpsc;
use gpui_kit::{App, Global, Window};

use crate::settings::Settings;

/// What the icon or its menu asks the app to do. A second start of the app
/// asks for the window the same way (`instance.rs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Asked {
    /// Bring the window back.
    Show,
    /// Start a sync of every account.
    Archive,
    /// Close the app.
    Quit,
}

impl Asked {
    /// By the name the test driver knows it under.
    #[cfg(feature = "test-driver")]
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "show" => Some(Self::Show),
            "archive" => Some(Self::Archive),
            "quit" => Some(Self::Quit),
            _ => None,
        }
    }
}

static ASKED: Mutex<Option<mpsc::UnboundedSender<Asked>>> = Mutex::new(None);

/// Where what the icon asks for arrives. Called once, when the app starts.
pub fn listen() -> mpsc::UnboundedReceiver<Asked> {
    let (sender, receiver) = mpsc::unbounded();
    if let Ok(mut asked) = ASKED.lock() {
        *asked = Some(sender);
    }
    receiver
}

/// Hands a wish to whoever listens.
pub fn ask(asked: Asked) {
    if let Ok(sender) = ASKED.lock()
        && let Some(sender) = sender.as_ref()
    {
        let _ = sender.unbounded_send(asked);
    }
}

/// The icon, while there is one.
#[derive(Default)]
struct Holder(Option<imp::Icon>);

impl Global for Holder {}

/// Puts the icon there or takes it away, as the settings say. An icon that
/// is there is made again, so that its menu speaks the language of now.
pub fn apply(cx: &mut App) {
    // The old one goes first: two icons at once would be one too many.
    cx.set_global(Holder(None));
    if !Settings::load().minimize_to_tray {
        return;
    }
    match imp::Icon::new() {
        Ok(icon) => cx.set_global(Holder(Some(icon))),
        Err(error) => crate::log::problem("notification area", &error),
    }
}

/// Whether there is an icon to bring the window back with.
pub fn is_on(cx: &App) -> bool {
    cx.try_global::<Holder>()
        .is_some_and(|holder| holder.0.is_some())
}

/// Says in the icon's tooltip what the app is doing; `None` when nothing.
pub fn describe(doing: Option<&str>, cx: &App) {
    if let Some(Holder(Some(icon))) = cx.try_global::<Holder>() {
        icon.describe(doing);
    }
}

/// Takes a minimized window off the taskbar, if there is an icon to bring
/// it back with. Says whether it did.
pub fn put_away(window: &Window, cx: &App) -> bool {
    is_on(cx) && imp::hide_if_minimized(window)
}

/// Whether the window, minimized now, was maximized before and will be
/// again when it comes back.
pub fn comes_back_maximized(window: &Window) -> bool {
    imp::comes_back_maximized(window)
}

/// Whether the window has not been on the screen yet: the app was started
/// by Windows and went straight to the notification area.
pub fn never_shown(window: &Window) -> bool {
    imp::never_shown(window)
}

/// Brings the window back to where it was and in front. A window that was
/// never shown is shown by `activate_window`, at the place it was opened
/// for.
pub fn bring_back(window: &mut Window) {
    imp::show(window);
    window.activate_window();
}

#[cfg(windows)]
mod imp {
    use std::sync::Arc;

    use gpui_kit::Window;
    use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
    use tray_icon::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
    use wry::raw_window_handle::{HasWindowHandle, RawWindowHandle};

    use super::{Asked, ask};
    use crate::i18n::t;

    /// The app's icon among the program's resources; `build.rs` puts it
    /// there under this number.
    const ICON_RESOURCE: u16 = 1;

    const NAME: &str = "ImapBro";
    const OPEN: &str = "open";
    const ARCHIVE: &str = "archive";
    const QUIT: &str = "quit";

    pub struct Icon {
        icon: TrayIcon,
    }

    impl Icon {
        pub fn new() -> Result<Self, String> {
            let failed = |error: &dyn std::fmt::Display| format!("no icon: {error}");
            let menu = Menu::new();
            menu.append_items(&[
                &MenuItem::with_id(OPEN, t!("Open ImapBro"), true, None),
                &MenuItem::with_id(ARCHIVE, t!("Archive mail"), true, None),
                &PredefinedMenuItem::separator(),
                &MenuItem::with_id(QUIT, t!("Close ImapBro"), true, None),
            ])
            .map_err(|error| failed(&error))?;
            let picture = tray_icon::Icon::from_resource(ICON_RESOURCE, None)
                .map_err(|error| failed(&error))?;
            // Both are called by Windows on the main thread, in the middle
            // of whatever the app was doing: they only pass the wish on.
            TrayIconEvent::set_event_handler(Some(|event| {
                if let TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                } = event
                {
                    ask(Asked::Show);
                }
            }));
            MenuEvent::set_event_handler(Some(Arc::new(|event: MenuEvent| {
                match event.id.as_ref() {
                    OPEN => ask(Asked::Show),
                    ARCHIVE => ask(Asked::Archive),
                    QUIT => ask(Asked::Quit),
                    _ => {}
                }
            })));
            let icon = TrayIconBuilder::new()
                .with_icon(picture)
                .with_tooltip(NAME)
                .with_menu(Box::new(menu))
                .with_menu_on_left_click(false)
                .build()
                .map_err(|error| failed(&error))?;
            Ok(Self { icon })
        }

        pub fn describe(&self, doing: Option<&str>) {
            let text = match doing {
                Some(doing) => format!("{NAME} – {doing}"),
                None => NAME.to_owned(),
            };
            let _ = self.icon.set_tooltip(Some(text));
        }
    }

    /// Does `act` with the system's handle of the window. The handle GPUI
    /// gives is a bare number; the system's own list of this thread's
    /// windows turns it into one that can be used without `unsafe`.
    fn with_handle(window: &Window, mut act: impl FnMut(&winsafe::HWND)) {
        let Ok(handle) = HasWindowHandle::window_handle(window) else {
            return;
        };
        let RawWindowHandle::Win32(handle) = handle.as_raw() else {
            return;
        };
        let wanted = handle.hwnd.get();
        // Stopping at the window we want reads as an error; it is not one.
        let _ = winsafe::EnumThreadWindows(winsafe::GetCurrentThreadId(), |found| {
            if found.ptr() as isize == wanted {
                act(&found);
                false
            } else {
                true
            }
        });
    }

    pub fn hide_if_minimized(window: &Window) -> bool {
        let mut hidden = false;
        with_handle(window, |handle| {
            if handle.IsIconic() {
                handle.ShowWindow(winsafe::co::SW::HIDE);
                hidden = true;
            }
        });
        hidden
    }

    pub fn show(window: &Window) {
        with_handle(window, |handle| {
            if handle.IsIconic() {
                handle.ShowWindow(winsafe::co::SW::RESTORE);
            }
        });
    }

    pub fn never_shown(window: &Window) -> bool {
        let mut unseen = false;
        with_handle(window, |handle| {
            unseen = !handle.IsWindowVisible() && !handle.IsIconic();
        });
        unseen
    }

    pub fn comes_back_maximized(window: &Window) -> bool {
        let mut maximized = false;
        with_handle(window, |handle| {
            let mut placement = winsafe::WINDOWPLACEMENT::default();
            if handle.GetWindowPlacement(&mut placement).is_ok() {
                maximized = placement.showCmd == winsafe::co::SW::SHOWMINIMIZED
                    && placement.flags.has(winsafe::co::WPF::RESTORETOMAXIMIZED);
            }
        });
        maximized
    }
}

#[cfg(not(windows))]
mod imp {
    use gpui_kit::Window;

    pub struct Icon;

    impl Icon {
        pub fn new() -> Result<Self, String> {
            Err("there is no notification area here".to_owned())
        }

        pub fn describe(&self, _: Option<&str>) {}
    }

    pub fn hide_if_minimized(_: &Window) -> bool {
        false
    }

    pub fn show(_: &Window) {}

    pub fn never_shown(_: &Window) -> bool {
        false
    }

    pub fn comes_back_maximized(_: &Window) -> bool {
        false
    }
}

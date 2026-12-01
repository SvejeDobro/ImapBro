//! What the window shows while no archive is open: the first start, or an
//! archive that could not be opened. It asks where the archive is to live
//! and either creates one there or opens the one that is there.

use std::path::PathBuf;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Icon, TitleBar};
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, FontWeight, IntoElement, ParentElement as _,
    PathPromptOptions, Render, SharedString, Styled as _, Subscription, Window, div, px,
};

use crate::driver::{self, Spot as _};
use crate::i18n::t;

pub enum WelcomeEvent {
    /// The user named a folder, to make a new archive in or to open the
    /// archive that is in it.
    Chosen { path: PathBuf, create: bool },
}

pub struct Welcome {
    path: Entity<InputState>,
    problem: Option<SharedString>,
    _subscription: Subscription,
}

impl EventEmitter<WelcomeEvent> for Welcome {}

/// Where a first archive is offered to be made: a folder of its own among
/// the user's documents.
fn suggested_folder() -> String {
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"));
    home.map(|home| {
        PathBuf::from(home)
            .join("Documents")
            .join("ImapBro")
            .to_string_lossy()
            .into_owned()
    })
    .unwrap_or_default()
}

/// The folder that was typed, if it can be one.
pub fn typed_folder(text: &str) -> Result<PathBuf, &'static str> {
    let text = text.trim();
    if text.is_empty() {
        return Err(t!("Enter or choose a folder."));
    }
    let path = PathBuf::from(text);
    if !path.is_absolute() {
        return Err(t!(
            "Enter the whole path of the folder, e.g. E:\\Mail archive."
        ));
    }
    Ok(path)
}

impl Welcome {
    /// `problem` says why the archive the app meant to open is not open.
    pub fn new(problem: Option<SharedString>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let path = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t!("e.g. E:\\Mail archive"))
                .default_value(suggested_folder())
        });
        let subscription = cx.subscribe(&path, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) && this.problem.take().is_some() {
                cx.notify();
            }
        });
        Self {
            path,
            problem,
            _subscription: subscription,
        }
    }

    /// Says why what was chosen did not work.
    pub fn failed(&mut self, problem: SharedString, cx: &mut Context<Self>) {
        self.problem = Some(problem);
        cx.notify();
    }

    fn choose(&mut self, create: bool, cx: &mut Context<Self>) {
        match typed_folder(&self.path.read(cx).value()) {
            Ok(path) => cx.emit(WelcomeEvent::Chosen { path, create }),
            Err(problem) => {
                self.problem = Some(problem.into());
                cx.notify();
            }
        }
    }

    /// Lets the user pick the folder in the system's folder dialog.
    fn pick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(t!("Choose folder").into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            this.update_in(cx, |this, window, cx| {
                let text = path.to_string_lossy().into_owned();
                this.path
                    .update(cx, |field, cx| field.set_value(text, window, cx));
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

impl Render for Welcome {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let mut card = div()
            .w(px(600.))
            .max_w_full()
            .p_6()
            .flex()
            .flex_col()
            .gap_4()
            .rounded_lg()
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().background)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(crate::brand::mark(40., cx.theme().mode.is_dark()))
                    .child(
                        div()
                            .text_size(px(22.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("ImapBro"),
                    ),
            )
            .child(div().text_sm().text_color(muted).child(t!(
                "An archive is a folder on this computer that keeps your mail: every message \
                 as it was received, searchable, and ready to be put back on a mail server. \
                 Choose where it lives. A local disk is the place for it; a network drive is \
                 a place for a backup."
            )))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .spot("welcome-path")
                            .child(Input::new(&self.path)),
                    )
                    .child(driver::named(
                        "welcome-pick",
                        Button::new("welcome-pick")
                            .outline()
                            .icon(Icon::new(IconName::FolderOpen))
                            .label(t!("Choose…"))
                            .on_click(cx.listener(|this, _, window, cx| this.pick(window, cx))),
                    )),
            );
        if let Some(problem) = &self.problem {
            driver::say("welcome-problem", problem);
            card = card.child(
                div()
                    .text_sm()
                    .text_color(cx.theme().red)
                    .child(problem.clone()),
            );
        }
        card = card.child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(driver::named(
                    "welcome-help",
                    Button::new("welcome-help")
                        .ghost()
                        .icon(Icon::new(IconName::CircleQuestionMark))
                        .label(t!("Help"))
                        .on_click(|_, _, cx| crate::brand::open_help(cx)),
                ))
                .child(div().flex_1())
                .child(driver::named(
                    "welcome-open",
                    Button::new("welcome-open")
                        .outline()
                        .icon(Icon::new(IconName::FolderOpen))
                        .label(t!("Open the archive in this folder"))
                        .on_click(cx.listener(|this, _, _, cx| this.choose(false, cx))),
                ))
                .child(driver::named(
                    "welcome-create",
                    Button::new("welcome-create")
                        .primary()
                        .icon(Icon::new(IconName::FolderPlus))
                        .label(t!("Create a new archive here"))
                        .on_click(cx.listener(|this, _, _, cx| this.choose(true, cx))),
                )),
        );

        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(cx.theme().secondary.opacity(0.45))
            .text_color(cx.theme().foreground)
            .child(
                TitleBar::new()
                    .h(px(crate::brand::TITLE_BAR_HEIGHT))
                    .child("ImapBro"),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .p_6()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(card),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::typed_folder;

    #[test]
    fn a_folder_is_taken_only_as_a_whole_path() {
        assert!(typed_folder("").is_err());
        assert!(typed_folder("   ").is_err());
        assert!(typed_folder("Arhiva").is_err());
        let root = if cfg!(windows) {
            "C:\\Arhiva"
        } else {
            "/arhiva"
        };
        assert_eq!(
            typed_folder(&format!("  {root} ")).unwrap(),
            std::path::PathBuf::from(root)
        );
    }
}

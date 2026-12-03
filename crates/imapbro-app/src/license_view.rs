//! The license screen, drawn over the window: which edition this computer
//! runs, which mailboxes have the places of ImapBro Home, and a key of
//! ImapBro Pro entered, or taken off again.
//!
//! The rules are the core's (`imapbro_core::license`); this is their face.

use std::path::PathBuf;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::tag::Tag;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon};
use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, EventEmitter, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString, Styled as _,
    Subscription, Task, Window, div,
};
use imapbro_core::license::{self, HOME_MAILBOXES, LicenseError, Places, State};

use crate::dialog::{self, Width};
use crate::i18n::t;
use crate::{SharedArchive, brand, driver, jobs, local_time};

pub enum LicenseEvent {
    Closed,
    /// The edition changed: a key was activated or taken off.
    Changed,
}

pub struct LicenseView {
    dir: PathBuf,
    archive: SharedArchive,
    state: State,
    places: Places,
    key: Entity<InputState>,
    /// The user is being asked whether to take the license off.
    removing: bool,
    /// What is running, in a few words; nothing else can be done meanwhile.
    busy: Option<&'static str>,
    problem: Option<SharedString>,
    note: Option<SharedString>,
    _task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<LicenseEvent> for LicenseView {}

/// What went wrong with a key, in the user's words.
pub fn problem_text(error: &LicenseError) -> String {
    match error {
        LicenseError::NoShop => {
            t!("This build of ImapBro cannot activate a license key.").to_owned()
        }
        LicenseError::NoKey => t!("Enter the license key.").to_owned(),
        LicenseError::AlreadyActive => {
            t!("A license key is already active on this computer.").to_owned()
        }
        LicenseError::UnknownKey => t!(
            "The license server does not know this key. Check that it is entered as it came with the purchase."
        )
        .to_owned(),
        LicenseError::Inactive => t!("This license key is no longer active.").to_owned(),
        LicenseError::TooManyComputers => t!(
            "This key is already active on as many computers as it allows. Take it off one of them, on its License screen, and try again."
        )
        .to_owned(),
        LicenseError::OtherProduct => {
            t!("This key is for another product, not for ImapBro Pro.").to_owned()
        }
        LicenseError::Unreachable(error) => t!(
            "The license server could not be reached. Check the internet connection and try again. ({error})",
            error = error
        ),
        LicenseError::Refused(error) => t!(
            "The license server gave an answer that was not expected: {error}",
            error = error
        ),
        LicenseError::Store(error) => t!(
            "Cannot use the system credential store: {error}",
            error = imapbro_core::error_chain(error)
        ),
    }
}

/// The edition by its name, as the screens and "About" show it.
pub fn edition_name(state: &State) -> &'static str {
    if state.is_pro() {
        "ImapBro Pro"
    } else {
        "ImapBro Home"
    }
}

impl LicenseView {
    pub fn new(
        dir: PathBuf,
        archive: SharedArchive,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let key = cx.new(|cx| {
            InputState::new(window, cx).placeholder("xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx")
        });
        let _subscriptions =
            vec![
                cx.subscribe_in(&key, window, |this, _, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        this.activate(window, cx);
                    }
                }),
            ];
        let mut view = Self {
            dir,
            archive,
            state: license::state(),
            places: license::known_places(),
            key,
            removing: false,
            busy: None,
            problem: None,
            note: None,
            _task: None,
            _subscriptions,
        };
        view.reload();
        if !view.state.is_pro() {
            view.key.update(cx, |field, cx| field.focus(window, cx));
        }
        view
    }

    /// Reads the edition and the computer's mailboxes again.
    fn reload(&mut self) {
        self.state = license::state();
        let accounts = self.archive.borrow().accounts().unwrap_or_default();
        self.places = license::places(&self.dir, &accounts);
    }

    fn activate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() || self.state.is_pro() {
            return;
        }
        let key = self.key.read(cx).value().to_string();
        if key.trim().is_empty() {
            self.problem = Some(problem_text(&LicenseError::NoKey).into());
            cx.notify();
            return;
        }
        self.busy = Some(t!("Asking the license server…"));
        self.problem = None;
        self.note = None;
        let asking =
            jobs::in_background(move || license::activate(&key, imapbro_core::archive::now()));
        self._task = Some(cx.spawn_in(window, async move |this, cx| {
            let answer = asking.await;
            this.update_in(cx, |this, window, cx| {
                this.busy = None;
                match answer {
                    Ok(Ok(_)) => {
                        crate::log::note("license", "a key was activated");
                        // The key is in the credential store now, and
                        // nowhere on the screen.
                        this.key
                            .update(cx, |field, cx| field.set_value("", window, cx));
                        this.reload();
                        this.note = Some(
                            t!("The key is active. This computer now runs ImapBro Pro.").into(),
                        );
                        cx.emit(LicenseEvent::Changed);
                    }
                    Ok(Err(error)) => {
                        crate::log::problem("license", &error.to_string());
                        this.problem = Some(problem_text(&error).into());
                    }
                    Err(_) => {
                        this.problem = Some(t!("The activation was interrupted.").into());
                    }
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    /// Takes the license off this computer, as the user confirmed.
    fn remove(&mut self, cx: &mut Context<Self>) {
        self.removing = false;
        if self.busy.is_some() {
            return;
        }
        self.busy = Some(t!("Asking the license server…"));
        self.problem = None;
        self.note = None;
        let asking = jobs::in_background(license::deactivate);
        self._task = Some(cx.spawn(async move |this, cx| {
            let answer = asking.await;
            this.update(cx, |this, cx| {
                this.busy = None;
                match answer {
                    Ok(Ok(())) => {
                        crate::log::note("license", "the key was taken off this computer");
                        this.reload();
                        this.note = Some(
                            t!("The license was taken off this computer. Its key can now be activated on another.")
                                .into(),
                        );
                        cx.emit(LicenseEvent::Changed);
                    }
                    Ok(Err(error)) => {
                        crate::log::problem("license", &error.to_string());
                        this.problem = Some(
                            t!(
                                "The license was not removed: it is removed only once the license server knows, so that the key can be used elsewhere. {problem}",
                                problem = problem_text(&error)
                            )
                            .into(),
                        );
                    }
                    Err(_) => {
                        this.problem = Some(t!("The removal was interrupted.").into());
                    }
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    /// The edition: its name, and what there is to say of it.
    fn render_edition(&self, cx: &mut Context<Self>) -> AnyElement {
        let (said, text): (&str, String) = match &self.state {
            State::Home => (
                "home",
                t!(
                    "Free for private, non-commercial use. It archives up to {limit} mailboxes on one computer.",
                    limit = HOME_MAILBOXES
                ),
            ),
            State::Pro {
                key_end,
                activated_at,
                checked_at,
            } => (
                "pro",
                t!(
                    "License key ending in {end} · activated {activated} · last confirmed {checked}",
                    end = key_end,
                    activated = local_time(Some(*activated_at)),
                    checked = local_time(Some(*checked_at))
                ),
            ),
            State::Lapsed { key_end, at } => (
                "lapsed",
                t!(
                    "The license key ending in {end} is no longer valid; the license server said so on {date}. This computer runs ImapBro Home again. Everything archived stays readable.",
                    end = key_end,
                    date = local_time(Some(*at))
                ),
            ),
        };
        driver::say("edition", said);
        let tag = if self.state.is_pro() {
            Tag::success().outline().child(t!("Active"))
        } else {
            Tag::secondary().child(t!("No license key"))
        };
        dialog::group(cx)
            .child(
                div()
                    .px_4()
                    .py_3()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(brand::mark(32., cx.theme().mode.is_dark()))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_size(gpui_kit::px(16.))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child(edition_name(&self.state)),
                                    )
                                    .child(tag),
                            )
                            .child(if matches!(self.state, State::Lapsed { .. }) {
                                div().text_xs().text_color(cx.theme().red).child(text)
                            } else {
                                dialog::hint(text, cx)
                            }),
                    ),
            )
            .into_any_element()
    }

    /// The mailboxes this computer archives, and which of them wait.
    fn render_places(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let pro = self.places.is_pro();
        let title = if pro {
            t!(
                "Mailboxes on this computer: {count}",
                count = self.places.mailboxes()
            )
        } else {
            t!(
                "Mailboxes on this computer: {count} of {limit}",
                count = self.places.mailboxes().min(HOME_MAILBOXES),
                limit = HOME_MAILBOXES
            )
        };
        driver::say("places", &title);
        let mut section = dialog::section(title);
        if self.places.all().is_empty() {
            return section
                .child(dialog::hint(
                    t!("No mailbox is archived on this computer yet."),
                    cx,
                ))
                .into_any_element();
        }
        let mut list = dialog::group(cx);
        let here = self.dir.to_string_lossy().to_lowercase();
        for (position, held) in self.places.all().iter().enumerate() {
            let waits = !pro && position >= HOME_MAILBOXES;
            driver::say(
                "place",
                format!(
                    "{}|{}",
                    held.mailbox,
                    if waits { "waits" } else { "archived" }
                ),
            );
            // Where the mailbox is, if not only in the archive that is open.
            let elsewhere: Vec<&str> = held
                .archives
                .iter()
                .filter(|archive| archive.to_lowercase() != here)
                .map(String::as_str)
                .collect();
            let mut row = div()
                .px_4()
                .py_2()
                .flex()
                .items_center()
                .gap_3()
                .text_sm()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .flex()
                                .items_baseline()
                                .gap_2()
                                .child(div().truncate().child(held.parts().0.to_owned()))
                                .child(
                                    div()
                                        .flex_none()
                                        .text_xs()
                                        .text_color(muted)
                                        .child(held.parts().1.to_owned()),
                                ),
                        )
                        .children((!elsewhere.is_empty()).then(|| {
                            div().truncate().text_xs().text_color(muted).child(t!(
                                "in the archive {archives}",
                                archives = elsewhere.join(", ")
                            ))
                        })),
                )
                .children(waits.then(|| Tag::warning().outline().child(t!("Not archived"))));
            if position > 0 {
                row = row.border_t_1().border_color(dialog::edge(cx));
            }
            list = list.child(row);
        }
        section = section.child(list);
        if !pro && self.places.mailboxes() > HOME_MAILBOXES {
            section = section.child(dialog::hint(
                t!("A mailbox marked \"Not archived\" came after the mailboxes of ImapBro Home. What is archived of it can be read, searched, exported and restored; new mail is fetched from it again with ImapBro Pro."),
                cx,
            ));
        }
        section.into_any_element()
    }

    /// Where a key is entered, for a computer that has none.
    fn render_key(&self, cx: &mut Context<Self>) -> AnyElement {
        let busy = self.busy.is_some();
        dialog::section(t!("ImapBro Pro"))
            .child(dialog::hint(
                t!("ImapBro Pro archives any number of mailboxes and may be used for work. It is bought once; its key is activated here."),
                cx,
            ))
            .child(dialog::field_with_hint(
                t!("License key"),
                Input::new(&self.key).disabled(busy),
                t!("Activating asks the license server, and so does a check about once a week. Only the key is sent: nothing about your mail, your mailboxes or this computer."),
                cx,
            ))
            .child(
                div().flex().child(driver::named(
                    "license-buy",
                    dialog::helper("license-buy", t!("Buy ImapBro Pro…")).on_click(|_, _, cx| {
                        if std::env::var_os(crate::NO_OPEN_VARIABLE).is_none() {
                            cx.open_url(brand::BUY_URL);
                        }
                    }),
                )),
            )
            .into_any_element()
    }

    fn render_state(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        match (self.busy, &self.problem, &self.note) {
            (Some(busy), ..) => driver::say("license-busy", busy),
            (None, Some(problem), _) => driver::say("license-problem", problem),
            (None, None, Some(note)) => driver::say("license-note", note),
            (None, None, None) => {}
        }
        let (text, colour) = match (self.busy, &self.problem, &self.note) {
            (Some(busy), ..) => (busy.into(), cx.theme().muted_foreground),
            (None, Some(problem), _) => (problem.clone(), cx.theme().red),
            (None, None, Some(note)) => (note.clone(), cx.theme().green),
            (None, None, None) => return None,
        };
        Some(
            div()
                .text_sm()
                .text_color(colour)
                .child(text)
                .into_any_element(),
        )
    }

    /// The question before the license is taken off, over the screen.
    fn render_removal(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.removing {
            return None;
        }
        Some(dialog::confirm(
            "remove-license",
            t!("Take the license off this computer?"),
            None,
            t!(
                "This computer goes back to ImapBro Home, and the key can be activated on another computer. Everything archived stays; new mail is then fetched only from the mailboxes of ImapBro Home."
            ),
            t!("Remove the license"),
            cx.listener(|this, _, _, cx| {
                this.removing = false;
                cx.notify();
            }),
            cx.listener(|this, _, _, cx| this.remove(cx)),
            cx,
        ))
    }
}

impl Render for LicenseView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let busy = self.busy.is_some();
        let pro = self.state.is_pro();
        let red = cx.theme().red;
        let mut body = dialog::sections()
            .child(self.render_edition(cx))
            .child(self.render_places(cx));
        if !pro {
            body = body.child(self.render_key(cx));
        }
        body = body.children(self.render_state(cx));

        let mut frame = dialog::frame("license", Width::M, IconName::KeyRound, t!("License"))
            .on_close(cx.listener(|_, _, _, cx| cx.emit(LicenseEvent::Closed)))
            .close_disabled(busy)
            .body(body);
        frame = if pro {
            frame.action(driver::named(
                "license-remove",
                Button::new("license-remove")
                    .outline()
                    .icon(Icon::new(IconName::Trash).text_color(red))
                    .label(t!("Remove from this computer…"))
                    .text_color(red)
                    .disabled(busy)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.problem = None;
                        this.note = None;
                        this.removing = true;
                        cx.notify();
                    })),
            ))
        } else {
            frame.action(driver::named(
                "license-activate",
                Button::new("license-activate")
                    .primary()
                    .icon(Icon::new(IconName::Check))
                    .label(t!("Activate"))
                    .disabled(busy)
                    .on_click(cx.listener(|this, _, window, cx| this.activate(window, cx))),
            ))
        };

        div()
            .id("license-screen")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .child(frame)
            .children(self.render_removal(cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_refusal_of_a_key_has_words_of_its_own() {
        let texts = [
            problem_text(&LicenseError::NoShop),
            problem_text(&LicenseError::NoKey),
            problem_text(&LicenseError::AlreadyActive),
            problem_text(&LicenseError::UnknownKey),
            problem_text(&LicenseError::Inactive),
            problem_text(&LicenseError::TooManyComputers),
            problem_text(&LicenseError::OtherProduct),
            problem_text(&LicenseError::Unreachable("no route".to_owned())),
            problem_text(&LicenseError::Refused("HTTP 500".to_owned())),
        ];
        for (index, text) in texts.iter().enumerate() {
            assert!(!text.is_empty());
            assert!(!texts[..index].contains(text), "{text}");
        }
        assert!(texts[7].contains("no route"));
        assert!(texts[8].contains("HTTP 500"));
    }

    #[test]
    fn an_edition_is_home_unless_a_key_is_active() {
        assert_eq!(edition_name(&State::Home), "ImapBro Home");
        assert_eq!(
            edition_name(&State::Lapsed {
                key_end: "abcd".to_owned(),
                at: 0
            }),
            "ImapBro Home"
        );
        assert_eq!(
            edition_name(&State::Pro {
                key_end: "abcd".to_owned(),
                activated_at: 0,
                checked_at: 0
            }),
            "ImapBro Pro"
        );
    }
}

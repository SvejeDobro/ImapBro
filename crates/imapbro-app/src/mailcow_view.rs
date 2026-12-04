//! Adding the mailboxes of a mailcow server, drawn over the window.
//!
//! For the server's administrator: the server's address and the key to its
//! API, then the list of its mailboxes to tick, and each ticked one becomes
//! an account with an app password of its own (`imapbro_core::mailcow`).
//! The key is held only while this screen is open; when the accounts are
//! added the screen offers to make it read-only.

use std::collections::BTreeSet;
use std::path::PathBuf;

use futures::StreamExt as _;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::tag::Tag;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon};
use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, EventEmitter, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, div,
};
use imapbro_core::mailcow::{self, Mailbox};

use crate::dialog::{self, Width};
use crate::i18n::t;
use crate::jobs::{self, MailcowFound, MailcowStep};
use crate::{SharedArchive, driver};

pub enum MailcowEvent {
    /// The screen was closed; this many accounts were added while it was open.
    Closed { added: usize },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    /// The server's address and its key are asked for.
    Connect,
    /// The server's mailboxes are listed, to be ticked.
    Choose,
    /// The ticked mailboxes are being added.
    Adding,
    /// How it went, and what becomes of the key.
    Done,
}

/// How far a mailbox that is being added has got.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Outcome {
    Waiting,
    Running,
    Added,
    Failed(SharedString),
}

/// Why a mailbox of the server cannot be ticked, if it cannot.
fn closed(mailbox: &Mailbox, known: bool) -> Option<&'static str> {
    if known {
        Some(t!("Already an account"))
    } else if !mailbox.active {
        Some(t!("Inactive"))
    } else if !mailbox.imap {
        Some(t!("No IMAP access"))
    } else {
        None
    }
}

/// A size as people read it.
fn megabytes(bytes: u64) -> String {
    if bytes >= 1_000_000_000 {
        format!("{:.1} GB", bytes as f64 / 1_000_000_000.0)
    } else {
        format!("{:.1} MB", bytes as f64 / 1_000_000.0)
    }
}

pub struct MailcowView {
    dir: PathBuf,
    archive: SharedArchive,
    address: Entity<InputState>,
    key: Entity<InputState>,
    step: Step,
    /// The server and its key, from a connection that worked until the
    /// screen closes. Nothing else holds the key.
    server: Option<mailcow::Server>,
    found: Option<MailcowFound>,
    /// The mailboxes the archive already has as accounts, by their place
    /// in the list.
    known: BTreeSet<usize>,
    ticked: BTreeSet<usize>,
    /// Decide the folders of the new accounts as a new account's are to
    /// begin with, or leave them for the user to decide one by one.
    decide: bool,
    /// The mailboxes being added, in order, and how far each has got.
    outcomes: Vec<(String, Outcome)>,
    /// Make the key read-only when the user finishes.
    read_only: bool,
    added: usize,
    /// What is running, in a few words; nothing else can be done meanwhile.
    busy: Option<&'static str>,
    problem: Option<SharedString>,
    _task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<MailcowEvent> for MailcowView {}

impl MailcowView {
    pub fn new(
        dir: PathBuf,
        archive: SharedArchive,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let address = cx.new(|cx| InputState::new(window, cx).placeholder("mail.example.com"));
        let key = cx.new(|cx| InputState::new(window, cx).masked(true));
        let connect_on_enter = |this: &mut Self,
                                _: &Entity<InputState>,
                                event: &InputEvent,
                                window: &mut Window,
                                cx: &mut Context<Self>| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.connect(window, cx);
            }
        };
        let _subscriptions = vec![
            cx.subscribe_in(&address, window, connect_on_enter),
            cx.subscribe_in(&key, window, connect_on_enter),
        ];
        address.update(cx, |field, cx| field.focus(window, cx));
        Self {
            dir,
            archive,
            address,
            key,
            step: Step::Connect,
            server: None,
            found: None,
            known: BTreeSet::new(),
            ticked: BTreeSet::new(),
            decide: true,
            outcomes: Vec::new(),
            read_only: true,
            added: 0,
            busy: None,
            problem: None,
            _task: None,
            _subscriptions,
        }
    }

    /// Asks the server who it is and which mailboxes it has.
    fn connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() || self.step != Step::Connect {
            return;
        }
        let address = self.address.read(cx).value().to_string();
        let key = self.key.read(cx).value().to_string();
        self.busy = Some(t!("Asking the server…"));
        self.problem = None;
        let asking = jobs::spawn_mailcow_list(address, key);
        self._task = Some(cx.spawn_in(window, async move |this, cx| {
            let answer = asking.await;
            this.update_in(cx, |this, window, cx| {
                this.busy = None;
                match answer {
                    Ok(Ok((server, found))) => {
                        // The key is with the server now, and nowhere on
                        // the screen.
                        this.key
                            .update(cx, |field, cx| field.set_value("", window, cx));
                        let accounts = this.archive.borrow().accounts().unwrap_or_default();
                        this.known = found
                            .mailboxes
                            .iter()
                            .enumerate()
                            .filter(|(_, mailbox)| {
                                let account = jobs::mailcow_account(&server, mailbox);
                                accounts.iter().any(|known| {
                                    known.host.eq_ignore_ascii_case(&account.host)
                                        && known.port == account.port
                                        && known.username == account.username
                                })
                            })
                            .map(|(index, _)| index)
                            .collect();
                        this.ticked.clear();
                        this.server = Some(server);
                        this.found = Some(found);
                        this.step = Step::Choose;
                    }
                    Ok(Err(problem)) => this.problem = Some(problem.into()),
                    Err(_) => this.problem = Some(t!("The connection was interrupted.").into()),
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    /// Back to the first step, for another server or another key.
    fn start_over(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        self.server = None;
        self.found = None;
        self.ticked.clear();
        self.problem = None;
        self.step = Step::Connect;
        cx.notify();
    }

    /// The mailboxes that can be ticked, by their place in the list.
    fn open_mailboxes(&self) -> Vec<usize> {
        self.found
            .iter()
            .flat_map(|found| found.mailboxes.iter().enumerate())
            .filter(|(index, mailbox)| closed(mailbox, self.known.contains(index)).is_none())
            .map(|(index, _)| index)
            .collect()
    }

    fn tick_all(&mut self, ticked: bool, cx: &mut Context<Self>) {
        self.ticked = if ticked {
            self.open_mailboxes().into_iter().collect()
        } else {
            BTreeSet::new()
        };
        cx.notify();
    }

    /// Adds the ticked mailboxes, one after another.
    fn add(&mut self, cx: &mut Context<Self>) {
        let (Some(server), Some(found)) = (self.server.clone(), &self.found) else {
            return;
        };
        if self.busy.is_some() || self.ticked.is_empty() || !found.writes {
            return;
        }
        let chosen: Vec<Mailbox> = self
            .ticked
            .iter()
            .filter_map(|index| found.mailboxes.get(*index).cloned())
            .collect();
        self.outcomes = chosen
            .iter()
            .map(|mailbox| (mailbox.address.clone(), Outcome::Waiting))
            .collect();
        self.step = Step::Adding;
        self.problem = None;
        self.busy = Some(t!("Adding the mailboxes…"));
        let mut steps = jobs::spawn_mailcow_add(self.dir.clone(), server, chosen, self.decide);
        self._task = Some(cx.spawn(async move |this, cx| {
            while let Some(step) = steps.next().await {
                let over = step == MailcowStep::Done;
                this.update(cx, |this, cx| {
                    let mut set = |address: &str, outcome: Outcome| {
                        if let Some(row) = this.outcomes.iter_mut().find(|row| row.0 == address) {
                            row.1 = outcome;
                        }
                    };
                    match step {
                        MailcowStep::Started(address) => set(&address, Outcome::Running),
                        MailcowStep::Added(address) => {
                            set(&address, Outcome::Added);
                            this.added += 1;
                        }
                        MailcowStep::Failed { address, problem } => {
                            set(&address, Outcome::Failed(problem.into()))
                        }
                        MailcowStep::Done => {
                            this.busy = None;
                            this.step = Step::Done;
                        }
                    }
                    cx.notify();
                })
                .ok();
                if over {
                    break;
                }
            }
        }));
        cx.notify();
    }

    /// The key can be made read-only by this screen: it may write, and it
    /// is not the server's own service key.
    fn key_can_change(&self) -> bool {
        self.found
            .as_ref()
            .is_some_and(|found| found.writes && !found.service)
    }

    /// Ends the screen, first making the key read-only if the user chose so.
    fn finish(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let added = self.added;
        let server = match &self.server {
            Some(server) if self.read_only && self.key_can_change() => server.clone(),
            _ => {
                cx.emit(MailcowEvent::Closed { added });
                return;
            }
        };
        self.busy = Some(t!("Making the key read-only…"));
        self.problem = None;
        let changing = jobs::spawn_mailcow_read_only(server);
        self._task = Some(cx.spawn(async move |this, cx| {
            let answer = changing.await;
            this.update(cx, |this, cx| {
                this.busy = None;
                match answer {
                    Ok(Ok(())) => cx.emit(MailcowEvent::Closed { added }),
                    Ok(Err(problem)) => {
                        this.problem = Some(
                            t!(
                                "The key was not made read-only. {problem}",
                                problem = problem
                            )
                            .into(),
                        )
                    }
                    Err(_) => this.problem = Some(t!("The change was interrupted.").into()),
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn render_connect(&self, cx: &mut Context<Self>) -> AnyElement {
        let busy = self.busy.is_some();
        dialog::sections()
            .child(dialog::note(
                t!("For the administrator of a mailcow server. With the server's API key ImapBro lists its mailboxes and gives itself a way in to the ones you tick: an app password for each, made up here, good for reading mail over IMAP and nothing else. No password of a user is needed or changed."),
                cx,
            ))
            .child(
                dialog::section(t!("Server"))
                    .child(dialog::field(
                        t!("Server address"),
                        Input::new(&self.address).disabled(busy),
                    ))
                    .child(dialog::field_with_hint(
                        t!("API key"),
                        Input::new(&self.key).disabled(busy),
                        t!("In mailcow: System, Configuration, Access, API. Adding mailboxes needs the key that may read and write. The key is not kept: it is used while this screen is open and then forgotten."),
                        cx,
                    )),
            )
            .into_any_element()
    }

    fn render_choose(&self, found: &MailcowFound, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let host = self
            .server
            .as_ref()
            .map(|server| server.host().to_owned())
            .unwrap_or_default();
        let summary = t!(
            "mailcow {version} at {host} · mailboxes: {count}",
            version = found.version,
            host = host,
            count = found.mailboxes.len()
        );
        driver::say("mailcow-server", &summary);
        let mut body = dialog::sections().child(dialog::hint(summary, cx));
        if !found.writes {
            body = body.child(dialog::note(
                t!("This API key may only read, so it can list the mailboxes and add none. Adding a mailbox makes an app password on the server, which needs the key that may also write."),
                cx,
            ));
        }

        let mut list = dialog::group(cx);
        let mut domain = "";
        for (index, mailbox) in found.mailboxes.iter().enumerate() {
            if mailbox.domain != domain {
                domain = &mailbox.domain;
                let mut head = div()
                    .px_4()
                    .py_1()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(muted)
                    .bg(cx.theme().secondary.opacity(0.5))
                    .child(domain.to_owned());
                if index > 0 {
                    head = head.border_t_1().border_color(dialog::edge(cx));
                }
                list = list.child(head);
            }
            let closed = closed(mailbox, self.known.contains(&index));
            driver::say(
                "mailbox",
                format!(
                    "{}|{}|{}",
                    mailbox.address,
                    closed.unwrap_or("open"),
                    if self.ticked.contains(&index) {
                        "ticked"
                    } else {
                        "-"
                    }
                ),
            );
            let tick: AnyElement = match closed {
                Some(_) => div().w(gpui_kit::px(16.)).flex_none().into_any_element(),
                None => driver::named(
                    format!("mailbox:{}", mailbox.address),
                    Checkbox::new(SharedString::from(format!("mailbox-{index}")))
                        .checked(self.ticked.contains(&index))
                        .disabled(!found.writes)
                        .on_click(cx.listener(move |this, ticked: &bool, _, cx| {
                            if *ticked {
                                this.ticked.insert(index);
                            } else {
                                this.ticked.remove(&index);
                            }
                            cx.notify();
                        })),
                ),
            };
            list = list.child(
                div()
                    .px_4()
                    .py_2()
                    .flex()
                    .items_center()
                    .gap_3()
                    .text_sm()
                    .border_t_1()
                    .border_color(dialog::edge(cx))
                    .child(tick)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_baseline()
                            .gap_2()
                            .child(div().truncate().child(mailbox.address.clone()))
                            .child(
                                div()
                                    .truncate()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(mailbox.name.clone()),
                            ),
                    )
                    .child(match closed {
                        Some(why) => Tag::secondary().child(why).into_any_element(),
                        None => div()
                            .flex_none()
                            .text_xs()
                            .text_color(muted)
                            .child(t!(
                                "Messages: {count} · {size}",
                                count = mailbox.messages,
                                size = megabytes(mailbox.bytes)
                            ))
                            .into_any_element(),
                    }),
            );
        }
        let title = t!("Mailboxes to add: {count}", count = self.ticked.len());
        driver::say("mailcow-ticked", self.ticked.len().to_string());
        let mut mailboxes = dialog::section(title);
        if found.mailboxes.is_empty() {
            mailboxes = mailboxes.child(dialog::hint(t!("The server has no mailboxes."), cx));
        } else {
            if found.writes {
                mailboxes = mailboxes.child(
                    div()
                        .flex()
                        .gap_3()
                        .child(driver::named(
                            "mailcow-all",
                            dialog::helper("mailcow-all", t!("All"))
                                .on_click(cx.listener(|this, _, _, cx| this.tick_all(true, cx))),
                        ))
                        .child(driver::named(
                            "mailcow-none",
                            dialog::helper("mailcow-none", t!("None"))
                                .on_click(cx.listener(|this, _, _, cx| this.tick_all(false, cx))),
                        )),
                );
            }
            mailboxes = mailboxes.child(list);
        }
        body = body.child(mailboxes);

        if found.writes {
            let choice =
                |id: &'static str, value: bool, title: &'static str, text: &'static str| {
                    driver::named(
                        id,
                        dialog::radio_card(id, title, text, self.decide == value, cx).on_click(
                            cx.listener(move |this, _, _, cx| {
                                this.decide = value;
                                cx.notify();
                            }),
                        ),
                    )
                };
            body = body.child(
                dialog::section(t!("Folders of the new accounts"))
                    .child(choice(
                        "mailcow-folders-usual",
                        true,
                        t!("Archive every folder except spam and deleted mail"),
                        t!("As for an account added by hand. The choice can be changed for each account in Accounts."),
                    ))
                    .child(choice(
                        "mailcow-folders-later",
                        false,
                        t!("Let me choose the folders of each account"),
                        t!("Nothing is archived from an account until its folders are ticked in Accounts."),
                    )),
            );
        }
        body.into_any_element()
    }

    /// The mailboxes being added or just added, each with how it went.
    fn render_outcomes(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let mut list = dialog::group(cx);
        for (position, (address, outcome)) in self.outcomes.iter().enumerate() {
            let (said, text, colour): (&str, SharedString, _) = match outcome {
                Outcome::Waiting => ("waiting", t!("waiting").into(), muted),
                Outcome::Running => ("running", t!("being added…").into(), cx.theme().foreground),
                Outcome::Added => ("added", t!("added").into(), cx.theme().green),
                Outcome::Failed(problem) => ("failed", problem.clone(), cx.theme().red),
            };
            driver::say("mailcow-outcome", format!("{address}|{said}|{text}"));
            let mut row = div()
                .px_4()
                .py_2()
                .flex()
                .flex_col()
                .gap_1()
                .text_sm()
                .child(div().truncate().child(address.clone()))
                .child(div().text_xs().text_color(colour).child(text));
            if position > 0 {
                row = row.border_t_1().border_color(dialog::edge(cx));
            }
            list = list.child(row);
        }
        list.into_any_element()
    }

    fn render_done(&self, cx: &mut Context<Self>) -> AnyElement {
        let summary = t!("Accounts added: {count}", count = self.added);
        driver::say("mailcow-added", self.added.to_string());
        let mut body = dialog::sections().child(
            dialog::section(summary)
                .child(self.render_outcomes(cx))
                .children((self.added > 0).then(|| {
                    dialog::hint(
                        t!("The accounts are in the archive, each with a password of its own in this computer's credential store. Archive the mail to fetch it."),
                        cx,
                    )
                })),
        );
        let found = self.found.as_ref();
        if found.is_some_and(|found| found.service) {
            driver::say("mailcow-key", "service");
            body = body.child(dialog::section(t!("The API key")).child(dialog::hint(
                t!("This is the server's own service key, which cannot be changed from here. It is not kept by ImapBro; archiving does not need it."),
                cx,
            )));
        } else if self.key_can_change() {
            driver::say(
                "mailcow-key",
                if self.read_only {
                    "read-only"
                } else {
                    "as it is"
                },
            );
            let choice =
                |id: &'static str, value: bool, title: &'static str, text: &'static str| {
                    driver::named(
                        id,
                        dialog::radio_card(id, title, text, self.read_only == value, cx).on_click(
                            cx.listener(move |this, _, _, cx| {
                                if this.busy.is_none() {
                                    this.read_only = value;
                                    cx.notify();
                                }
                            }),
                        ),
                    )
                };
            body = body.child(
                dialog::section(t!("The API key"))
                    .child(dialog::hint(
                        t!("Archiving does not need the key any more, and ImapBro does not keep it. A key that may write opens the whole server to whoever holds it."),
                        cx,
                    ))
                    .child(choice(
                        "mailcow-key-read-only",
                        true,
                        t!("Make the key read-only"),
                        t!("It can then list mailboxes and change nothing. The key cannot undo this itself: only the server's administrator can, in mailcow. Other programs that use the same key can no longer change anything either."),
                    ))
                    .child(choice(
                        "mailcow-key-as-it-is",
                        false,
                        t!("Leave the key as it is"),
                        t!("The key stays able to change everything on the server."),
                    )),
            );
        }
        body.into_any_element()
    }

    fn render_state(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (text, colour): (SharedString, _) = match (self.busy, &self.problem) {
            (Some(busy), _) => {
                driver::say("mailcow-busy", busy);
                (busy.into(), cx.theme().muted_foreground)
            }
            (None, Some(problem)) => {
                driver::say("mailcow-problem", problem);
                (problem.clone(), cx.theme().red)
            }
            (None, None) => return None,
        };
        Some(
            div()
                .text_sm()
                .text_color(colour)
                .child(text)
                .into_any_element(),
        )
    }
}

impl Render for MailcowView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let busy = self.busy.is_some();
        driver::say(
            "mailcow-step",
            match self.step {
                Step::Connect => "connect",
                Step::Choose => "choose",
                Step::Adding => "adding",
                Step::Done => "done",
            },
        );
        let found = self.found.clone();
        let body = match (self.step, &found) {
            (Step::Choose, Some(found)) => self.render_choose(found, cx),
            (Step::Adding, _) => dialog::sections()
                .child(dialog::section(t!("Adding the mailboxes")).child(self.render_outcomes(cx)))
                .into_any_element(),
            (Step::Done, _) => self.render_done(cx),
            _ => self.render_connect(cx),
        };
        let body = div()
            .flex()
            .flex_col()
            .gap_4()
            .child(body)
            .children(self.render_state(cx));

        let added = self.added;
        let mut frame = dialog::frame(
            "mailcow",
            Width::M,
            IconName::Server,
            t!("Add from a mailcow server"),
        )
        .on_close(cx.listener(move |_, _, _, cx| cx.emit(MailcowEvent::Closed { added })))
        .close_disabled(busy)
        .body(body);
        frame = match self.step {
            Step::Connect => frame.action(driver::named(
                "mailcow-connect",
                Button::new("mailcow-connect")
                    .primary()
                    .icon(Icon::new(IconName::LogIn))
                    .label(t!("Connect"))
                    .disabled(busy)
                    .on_click(cx.listener(|this, _, window, cx| this.connect(window, cx))),
            )),
            Step::Choose => frame
                .action(driver::named(
                    "mailcow-back",
                    Button::new("mailcow-back")
                        .outline()
                        .icon(Icon::new(IconName::ArrowLeft))
                        .label(t!("Another server"))
                        .disabled(busy)
                        .on_click(cx.listener(|this, _, _, cx| this.start_over(cx))),
                ))
                .action(driver::named(
                    "mailcow-add",
                    Button::new("mailcow-add")
                        .primary()
                        .icon(Icon::new(IconName::Check))
                        .label(t!("Add the mailboxes"))
                        .disabled(
                            busy || self.ticked.is_empty()
                                || !found.as_ref().is_some_and(|found| found.writes),
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.add(cx))),
                )),
            Step::Adding => frame,
            Step::Done => frame.action(driver::named(
                "mailcow-finish",
                Button::new("mailcow-finish")
                    .primary()
                    .icon(Icon::new(IconName::Check))
                    .label(t!("Finish"))
                    .disabled(busy)
                    .on_click(cx.listener(|this, _, _, cx| this.finish(cx))),
            )),
        };

        div()
            .id("mailcow-screen")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .child(frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mailbox(active: bool, imap: bool) -> Mailbox {
        Mailbox {
            address: "ana@example.com".to_owned(),
            domain: "example.com".to_owned(),
            name: "Ana".to_owned(),
            active,
            imap,
            messages: 3,
            bytes: 2_500_000,
        }
    }

    #[test]
    fn a_mailbox_is_open_unless_there_is_a_reason() {
        assert_eq!(closed(&mailbox(true, true), false), None);
        assert!(closed(&mailbox(true, true), true).is_some());
        assert!(closed(&mailbox(false, true), false).is_some());
        assert!(closed(&mailbox(true, false), false).is_some());
        // The account that is there already is the reason that matters.
        assert_eq!(
            closed(&mailbox(false, false), true),
            closed(&mailbox(true, true), true)
        );
    }

    #[test]
    fn a_size_is_in_megabytes_or_gigabytes() {
        assert_eq!(megabytes(2_500_000), "2.5 MB");
        assert_eq!(megabytes(0), "0.0 MB");
        assert_eq!(megabytes(6_920_000_000), "6.9 GB");
    }
}

//! Adding the mailboxes of a mailcow server, drawn over the window.
//!
//! For the server's administrator: the server's address and the key to its
//! API, then the list of its mailboxes to tick, and each ticked one becomes
//! an account with an app password of its own (`imapbro_core::mailcow`),
//! once the folders to archive from it are ticked too.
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
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, Sizable as _};
use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, EventEmitter, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, div,
};
use imapbro_core::mailcow::{self, Mailbox};

use crate::dialog::{self, Width};
use crate::driver::Spot as _;
use crate::folders::FolderNode;
use crate::i18n::t;
use crate::jobs::{self, MailcowFound, MailcowOpened, MailcowStep};
use crate::{SharedArchive, account_view, driver};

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
    /// The ticked mailboxes are given their app passwords and logged in to.
    Opening,
    /// The folders of each opened mailbox are listed, to be ticked.
    Folders,
    /// What becomes of the key is asked; the next click adds the accounts.
    Key,
    /// The opened mailboxes are being added, and the key then changed.
    Adding,
    /// How it went, and what becomes of the key.
    Done,
}

/// How far a mailbox that is being added has got.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Outcome {
    Waiting,
    Running,
    /// Opened: it has its app password and its folders are known.
    Ready,
    Added,
    Failed(SharedString),
}

/// What became of the key when the mailboxes were added.
#[derive(Debug, Clone, PartialEq, Eq)]
enum KeyOutcome {
    ReadOnly,
    /// The user chose to leave it.
    AsItIs,
    /// Left although the user chose otherwise: not every mailbox was
    /// added, and trying those again needs a key that may write.
    Left,
    /// The server's own key, which cannot be changed.
    Service,
    Failed(SharedString),
}

/// A mailbox that was opened, with its folders as a tree and the ticked ones
/// by their place among the folders the server listed.
struct Opened {
    opened: MailcowOpened,
    nodes: Vec<FolderNode>,
    ticked: BTreeSet<i64>,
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
    /// The mailboxes that have their app passwords and are not accounts
    /// yet. They are added, or their passwords are taken away again.
    opened: Vec<Opened>,
    /// The mailboxes being added, in order, and how far each has got.
    outcomes: Vec<(String, Outcome)>,
    /// Make the key read-only once the mailboxes are added.
    read_only: bool,
    key_outcome: Option<KeyOutcome>,
    added: usize,
    /// What is running, in a few words; nothing else can be done meanwhile.
    busy: Option<&'static str>,
    problem: Option<SharedString>,
    _task: Option<Task<()>>,
    _key_task: Option<Task<()>>,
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
            opened: Vec::new(),
            outcomes: Vec::new(),
            read_only: true,
            key_outcome: None,
            added: 0,
            busy: None,
            problem: None,
            _task: None,
            _key_task: None,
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
    /// Mailboxes that were opened lose their app passwords: nothing would
    /// use them.
    fn start_over(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        if let Some(server) = self.server.clone()
            && !self.opened.is_empty()
        {
            let mailboxes = std::mem::take(&mut self.opened)
                .into_iter()
                .map(|mailbox| mailbox.opened.mailbox.address)
                .collect();
            self.busy = Some(t!("Taking the app passwords away…"));
            let revoking = jobs::spawn_mailcow_revoke(server, mailboxes);
            self._task = Some(cx.spawn(async move |this, cx| {
                let _ = revoking.await;
                this.update(cx, |this, cx| {
                    this.busy = None;
                    this.start_over(cx);
                })
                .ok();
            }));
            cx.notify();
            return;
        }
        self.outcomes.clear();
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

    /// Gives the ticked mailboxes their app passwords and reads their
    /// folders, one after another. Coming back here from the folders, a
    /// mailbox that is open already stays as it is, with its ticks, and
    /// one that was unticked meanwhile loses its app password.
    fn open(&mut self, cx: &mut Context<Self>) {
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
        let wanted = |address: &str| chosen.iter().any(|mailbox| mailbox.address == address);
        let (kept, dropped): (Vec<_>, Vec<_>) = std::mem::take(&mut self.opened)
            .into_iter()
            .partition(|mailbox| wanted(&mailbox.opened.mailbox.address));
        self.opened = kept;
        let no_longer = dropped
            .into_iter()
            .map(|mailbox| mailbox.opened.mailbox.address)
            .collect();
        let open = |address: &str| {
            self.opened
                .iter()
                .any(|mailbox| mailbox.opened.mailbox.address == address)
        };
        self.outcomes = chosen
            .iter()
            .map(|mailbox| {
                let outcome = if open(&mailbox.address) {
                    Outcome::Ready
                } else {
                    Outcome::Waiting
                };
                (mailbox.address.clone(), outcome)
            })
            .collect();
        let to_open = chosen
            .into_iter()
            .filter(|mailbox| !open(&mailbox.address))
            .collect();
        self.step = Step::Opening;
        self.problem = None;
        self.busy = Some(t!("Opening the mailboxes…"));
        let steps = jobs::spawn_mailcow_open(self.dir.clone(), server, to_open, no_longer);
        self.follow(steps, cx);
        cx.notify();
    }

    /// Adds the opened mailboxes, each with the folders ticked for it.
    fn add(&mut self, cx: &mut Context<Self>) {
        let Some(server) = self.server.clone() else {
            return;
        };
        if self.busy.is_some() || self.step != Step::Key || self.opened.is_empty() {
            return;
        }
        let mailboxes: Vec<_> = std::mem::take(&mut self.opened)
            .into_iter()
            .map(|mailbox| {
                let ticked = mailbox.ticked.iter().map(|id| *id as usize).collect();
                (mailbox.opened, ticked)
            })
            .collect();
        for (address, outcome) in &mut self.outcomes {
            if mailboxes
                .iter()
                .any(|(opened, _)| &opened.mailbox.address == address)
            {
                *outcome = Outcome::Waiting;
            }
        }
        self.step = Step::Adding;
        self.problem = None;
        self.busy = Some(t!("Adding the mailboxes…"));
        let steps = jobs::spawn_mailcow_add(self.dir.clone(), server, mailboxes);
        self.follow(steps, cx);
        cx.notify();
    }

    /// Shows what a job that opens or adds mailboxes says, until it ends.
    fn follow(
        &mut self,
        mut steps: futures::channel::mpsc::UnboundedReceiver<MailcowStep>,
        cx: &mut Context<Self>,
    ) {
        self._task = Some(cx.spawn(async move |this, cx| {
            while let Some(step) = steps.next().await {
                let over = matches!(step, MailcowStep::Done);
                this.update(cx, |this, cx| {
                    this.step_of_job(step);
                    if over && this.step == Step::Adding {
                        this.settle_the_key(cx);
                    }
                    cx.notify();
                })
                .ok();
                if over {
                    break;
                }
            }
        }));
    }

    fn step_of_job(&mut self, step: MailcowStep) {
        let mut set = |address: &str, outcome: Outcome| {
            if let Some(row) = self.outcomes.iter_mut().find(|row| row.0 == address) {
                row.1 = outcome;
            }
        };
        match step {
            MailcowStep::Started(address) => set(&address, Outcome::Running),
            MailcowStep::Opened(opened) => {
                set(&opened.mailbox.address, Outcome::Ready);
                let (nodes, ticked) = account_view::server_tree(&opened.folders);
                self.opened.push(Opened {
                    opened: *opened,
                    nodes,
                    ticked,
                });
            }
            MailcowStep::Added(address) => {
                set(&address, Outcome::Added);
                self.added += 1;
            }
            MailcowStep::Failed { address, problem } => {
                set(&address, Outcome::Failed(problem.into()))
            }
            MailcowStep::Done => {
                self.busy = None;
                // In the order the mailboxes were listed, whenever opened.
                let place = |address: &str| {
                    self.outcomes
                        .iter()
                        .position(|row| row.0 == address)
                        .unwrap_or(usize::MAX)
                };
                let mut opened = std::mem::take(&mut self.opened);
                opened.sort_by_key(|mailbox| place(&mailbox.opened.mailbox.address));
                self.opened = opened;
                self.step = match self.step {
                    Step::Opening if !self.opened.is_empty() => Step::Folders,
                    // With no mailbox open there are no folders to choose.
                    Step::Opening => Step::Done,
                    // The key comes next: `settle_the_key`.
                    other => other,
                };
            }
        }
    }

    /// Ticks or unticks a folder of an opened mailbox.
    fn tick_folder(&mut self, mailbox: usize, folder: i64, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        if let Some(mailbox) = self.opened.get_mut(mailbox)
            && !mailbox.ticked.remove(&folder)
        {
            mailbox.ticked.insert(folder);
        }
        cx.notify();
    }

    fn tick_folders(&mut self, mailbox: usize, ticked: bool, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        if let Some(mailbox) = self.opened.get_mut(mailbox) {
            mailbox.ticked = if ticked {
                mailbox.nodes.iter().filter_map(|node| node.id).collect()
            } else {
                BTreeSet::new()
            };
        }
        cx.notify();
    }

    /// Closes the screen. Mailboxes that were opened and not added lose
    /// their app passwords first: nothing would use them.
    fn close(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let added = self.added;
        let server = match &self.server {
            Some(server) if !self.opened.is_empty() => server.clone(),
            _ => {
                cx.emit(MailcowEvent::Closed { added });
                return;
            }
        };
        let mailboxes = std::mem::take(&mut self.opened)
            .into_iter()
            .map(|mailbox| mailbox.opened.mailbox.address)
            .collect();
        self.busy = Some(t!("Taking the app passwords away…"));
        self.problem = None;
        let revoking = jobs::spawn_mailcow_revoke(server, mailboxes);
        self._task = Some(cx.spawn(async move |this, cx| {
            let _ = revoking.await;
            this.update(cx, |this, cx| {
                this.busy = None;
                cx.emit(MailcowEvent::Closed { added });
            })
            .ok();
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

    /// The accounts are added: now the key, as the user chose, and then
    /// the last step. A key that was to be made read-only is left as it is
    /// if a mailbox was not added, for trying that one again needs it.
    fn settle_the_key(&mut self, cx: &mut Context<Self>) {
        let failed = self
            .outcomes
            .iter()
            .any(|(_, outcome)| matches!(outcome, Outcome::Failed(_)));
        let service = self.found.as_ref().is_some_and(|found| found.service);
        let server = match &self.server {
            Some(server) if self.read_only && !service && !failed && self.added > 0 => {
                server.clone()
            }
            _ => {
                self.key_outcome = Some(if service {
                    KeyOutcome::Service
                } else if self.read_only {
                    KeyOutcome::Left
                } else {
                    KeyOutcome::AsItIs
                });
                self.step = Step::Done;
                return;
            }
        };
        self.busy = Some(t!("Making the key read-only…"));
        let changing = jobs::spawn_mailcow_read_only(server);
        self._key_task = Some(cx.spawn(async move |this, cx| {
            let answer = changing.await;
            this.update(cx, |this, cx| {
                this.busy = None;
                this.key_outcome = Some(match answer {
                    Ok(Ok(())) => KeyOutcome::ReadOnly,
                    Ok(Err(problem)) => KeyOutcome::Failed(problem.into()),
                    Err(_) => KeyOutcome::Failed(t!("The change was interrupted.").into()),
                });
                this.step = Step::Done;
                cx.notify();
            })
            .ok();
        }));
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
                Outcome::Ready => ("ready", t!("ready").into(), cx.theme().foreground),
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

    /// The folders of each opened mailbox, to be ticked.
    fn render_folders(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let hover = cx.theme().border;
        let busy = self.busy.is_some();
        let mut body = dialog::sections().child(dialog::hint(
            t!("The mailboxes are open: each has its app password and the login with it worked. Nothing is in the archive yet. Tick the folders to archive from each mailbox; the choice can be changed later in Accounts. Closing this screen now takes the app passwords away again."),
            cx,
        ));
        let failed: Vec<_> = self
            .outcomes
            .iter()
            .filter_map(|(address, outcome)| match outcome {
                Outcome::Failed(problem) => Some((address, problem)),
                _ => None,
            })
            .collect();
        if !failed.is_empty() {
            let mut list = dialog::group(cx);
            for (position, (address, problem)) in failed.iter().enumerate() {
                driver::say("mailcow-outcome", format!("{address}|failed|{problem}"));
                let mut row = div()
                    .px_4()
                    .py_2()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .text_sm()
                    .child(div().truncate().child((*address).clone()))
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().red)
                            .child((*problem).clone()),
                    );
                if position > 0 {
                    row = row.border_t_1().border_color(dialog::edge(cx));
                }
                list = list.child(row);
            }
            body = body.child(
                dialog::section(t!("Could not be opened: {count}", count = failed.len()))
                    .child(list),
            );
        }
        for (place, mailbox) in self.opened.iter().enumerate() {
            let address = mailbox.opened.mailbox.address.clone();
            let total = mailbox
                .nodes
                .iter()
                .filter(|node| node.id.is_some())
                .count();
            let head = div()
                .px_3()
                .py_2()
                .flex()
                .items_center()
                .gap_3()
                .bg(cx.theme().secondary.opacity(0.5))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_baseline()
                        .gap_2()
                        .child(
                            div()
                                .truncate()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(address.clone()),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_xs()
                                .text_color(muted)
                                .child(mailbox.opened.mailbox.name.clone()),
                        ),
                )
                .child(div().flex_none().text_xs().text_color(muted).child(t!(
                    "{ticked} of {total}",
                    ticked = mailbox.ticked.len(),
                    total = total
                )))
                .child(driver::named(
                    format!("mailcow-folders-all:{address}"),
                    dialog::helper(
                        SharedString::from(format!("mailcow-folders-all-{place}")),
                        t!("All"),
                    )
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.tick_folders(place, true, cx)),
                    ),
                ))
                .child(driver::named(
                    format!("mailcow-folders-none:{address}"),
                    dialog::helper(
                        SharedString::from(format!("mailcow-folders-none-{place}")),
                        t!("None"),
                    )
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.tick_folders(place, false, cx)),
                    ),
                ));
            let mut list = dialog::group(cx).overflow_hidden().child(head);
            for (index, node) in mailbox.nodes.iter().enumerate() {
                let ticked = node.id.is_some_and(|id| mailbox.ticked.contains(&id));
                let row = div()
                    .h(gpui_kit::px(30.))
                    .pl(gpui_kit::px(12. + 18. * node.depth as f32))
                    .pr_3()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_sm()
                    .border_t_1()
                    .border_color(dialog::edge(cx));
                let row = match node.id {
                    // A level that only groups folders has nothing to tick.
                    None => row
                        .child(div().w(gpui_kit::px(16.)).flex_none())
                        .child(Icon::new(node.role.icon()).small())
                        .child(div().flex_1().truncate().child(node.name.clone()))
                        .into_any_element(),
                    Some(id) => {
                        driver::say(
                            "mailcow-folder",
                            format!(
                                "{address}|{}|{}",
                                node.path,
                                if ticked { "ticked" } else { "-" }
                            ),
                        );
                        // The whole row is the tick: a click anywhere on it
                        // counts, and the row under the pointer stands out.
                        row.id(SharedString::from(format!(
                            "mailcow-folder-{place}-{index}"
                        )))
                        .spot(format!("mailcow-folder:{address}:{}", node.path))
                        .cursor_pointer()
                        .hover(move |style| style.bg(hover))
                        .child(
                            Checkbox::new(SharedString::from(format!(
                                "mailcow-folder-tick-{place}-{index}"
                            )))
                            .checked(ticked)
                            .disabled(busy),
                        )
                        .child(Icon::new(node.role.icon()).small())
                        .child(div().flex_1().truncate().child(node.name.clone()))
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.tick_folder(place, id, cx)),
                        )
                        .into_any_element()
                    }
                };
                list = list.child(row);
            }
            body = body.child(list);
        }
        body.into_any_element()
    }

    /// The last question before anything is kept: what becomes of the key.
    fn render_key(&self, cx: &mut Context<Self>) -> AnyElement {
        let folders: usize = self.opened.iter().map(|mailbox| mailbox.ticked.len()).sum();
        let summary = t!(
            "Mailboxes to add: {count} · folders to archive: {folders}",
            count = self.opened.len(),
            folders = folders
        );
        driver::say("mailcow-summary", &summary);
        let mut body = dialog::sections().child(dialog::section(summary).child(dialog::hint(
            t!("Nothing is in the archive yet. \"Add the mailboxes\" adds the accounts with the folders you ticked and puts their passwords in this computer's credential store."),
            cx,
        )));
        if self.found.as_ref().is_some_and(|found| found.service) {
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
                        t!("Once the mailboxes are added, archiving does not need the key any more, and ImapBro does not keep it. A key that may write opens the whole server to whoever holds it."),
                        cx,
                    ))
                    .child(choice(
                        "mailcow-key-read-only",
                        true,
                        t!("Make the key read-only"),
                        t!("When every mailbox is added, the key is changed so that it can list mailboxes and change nothing. The key cannot undo this itself: only the server's administrator can, in mailcow. Other programs that use the same key can no longer change anything either."),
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
        if let Some(outcome) = &self.key_outcome {
            let (said, text, bad): (&str, SharedString, bool) = match outcome {
                KeyOutcome::ReadOnly => (
                    "read-only",
                    t!("The API key is read-only now. Only the server's administrator can change that, in mailcow.").into(),
                    false,
                ),
                KeyOutcome::AsItIs => (
                    "as it is",
                    t!("The API key was left as it is. ImapBro does not keep it.").into(),
                    false,
                ),
                KeyOutcome::Left => (
                    "left",
                    t!("The API key was left as it is, because not every mailbox was added: trying those again needs it.").into(),
                    false,
                ),
                KeyOutcome::Service => (
                    "service",
                    t!("This is the server's own service key, which cannot be changed from here. It is not kept by ImapBro; archiving does not need it.").into(),
                    false,
                ),
                KeyOutcome::Failed(problem) => (
                    "failed",
                    t!(
                        "The key was not made read-only. {problem}",
                        problem = problem
                    )
                    .into(),
                    true,
                ),
            };
            driver::say("mailcow-key-outcome", said);
            body = body.child(dialog::section(t!("The API key")).child(if bad {
                div().text_xs().text_color(cx.theme().red).child(text)
            } else {
                dialog::hint(text, cx)
            }));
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
                Step::Opening => "opening",
                Step::Folders => "folders",
                Step::Key => "key",
                Step::Adding => "adding",
                Step::Done => "done",
            },
        );
        let found = self.found.clone();
        let body = match (self.step, &found) {
            (Step::Choose, Some(found)) => self.render_choose(found, cx),
            (Step::Opening, _) => dialog::sections()
                .child(dialog::section(t!("Opening the mailboxes")).child(self.render_outcomes(cx)))
                .into_any_element(),
            (Step::Folders, _) => self.render_folders(cx),
            (Step::Key, _) => self.render_key(cx),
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

        let mut frame = dialog::frame(
            "mailcow",
            Width::M,
            IconName::Server,
            t!("Add from a mailcow server"),
        )
        .on_close(cx.listener(|this, _, _, cx| this.close(cx)))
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
                    "mailcow-open",
                    Button::new("mailcow-open")
                        .primary()
                        .icon(Icon::new(IconName::ArrowRight))
                        .label(t!("Choose the folders"))
                        .disabled(
                            busy || self.ticked.is_empty()
                                || !found.as_ref().is_some_and(|found| found.writes),
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.open(cx))),
                )),
            Step::Folders => frame
                .action(driver::named(
                    "mailcow-to-mailboxes",
                    Button::new("mailcow-to-mailboxes")
                        .outline()
                        .icon(Icon::new(IconName::ArrowLeft))
                        .label(t!("Back"))
                        .disabled(busy)
                        .on_click(cx.listener(|this, _, _, cx| {
                            if this.busy.is_none() {
                                this.step = Step::Choose;
                                cx.notify();
                            }
                        })),
                ))
                .action(driver::named(
                    "mailcow-next",
                    Button::new("mailcow-next")
                        .primary()
                        .icon(Icon::new(IconName::ArrowRight))
                        .label(t!("Next"))
                        .disabled(busy || self.opened.is_empty())
                        .on_click(cx.listener(|this, _, _, cx| {
                            if this.busy.is_none() {
                                this.step = Step::Key;
                                cx.notify();
                            }
                        })),
                )),
            Step::Key => frame
                .action(driver::named(
                    "mailcow-to-folders",
                    Button::new("mailcow-to-folders")
                        .outline()
                        .icon(Icon::new(IconName::ArrowLeft))
                        .label(t!("Back"))
                        .disabled(busy)
                        .on_click(cx.listener(|this, _, _, cx| {
                            if this.busy.is_none() {
                                this.step = Step::Folders;
                                cx.notify();
                            }
                        })),
                ))
                .action(driver::named(
                    "mailcow-add",
                    Button::new("mailcow-add")
                        .primary()
                        .icon(Icon::new(IconName::Check))
                        .label(t!("Add the mailboxes"))
                        .disabled(busy)
                        .on_click(cx.listener(|this, _, _, cx| this.add(cx))),
                )),
            Step::Opening => frame,
            Step::Adding => frame,
            Step::Done => frame.action(driver::named(
                "mailcow-finish",
                Button::new("mailcow-finish")
                    .primary()
                    .icon(Icon::new(IconName::Check))
                    .label(t!("Close"))
                    .disabled(busy)
                    .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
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

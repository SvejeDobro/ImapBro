//! The accounts screen, drawn over the window: the archive's accounts, which
//! folders of each are archived, and adding an account.
//!
//! An account is added in two steps. The first takes the address, password
//! and server and tries the login; the second shows the folders the server
//! has, and the user ticks the ones to archive. Nothing is kept until both
//! are done: only then does the password go to the system's credential store
//! and the account, with a decision for every folder, to the archive. A
//! server whose certificate cannot be verified is not refused outright and
//! not accepted silently either: the user is shown its fingerprint and may
//! choose to trust that one certificate.

use std::collections::BTreeSet;
use std::path::PathBuf;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, Sizable as _};
use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, EventEmitter, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, div, hsla, px,
};
use imapbro_core::ContentHash;
use imapbro_core::archive::{Account, AuthKind, NewAccount, Security};
use imapbro_core::imap::{self, ServerFolder};
use imapbro_core::search::Query;

use crate::SharedArchive;
use crate::discover::{self, Found};
use crate::folders::{self, FolderInfo, FolderNode};
use crate::i18n::t;
use crate::jobs::{self, CheckOutcome};

pub enum AccountsEvent {
    Closed,
    /// Folders or the choice of which are archived changed; the screen stays.
    Changed,
    /// An account was added, with this many of its folders to be archived.
    Added {
        archived: usize,
    },
}

/// What the right side of the screen shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pane {
    /// An account of the archive and its folders.
    Account(i64),
    /// Adding an account, first step: where and who.
    Form,
    /// Adding an account, second step: which folders.
    NewFolders,
}

/// A login that worked, waiting for the choice of folders.
struct Checked {
    account: NewAccount,
    password: String,
    pin: Option<ContentHash>,
    folders: Vec<ServerFolder>,
}

pub struct AccountsView {
    dir: PathBuf,
    archive: SharedArchive,
    accounts: Vec<Account>,
    pane: Pane,
    /// The folders being chosen from: an account's, or a new account's.
    nodes: Vec<FolderNode>,
    /// The ticked ones, by `FolderNode::id`.
    ticked: BTreeSet<i64>,
    /// What the archive holds as ticked, to tell whether anything changed.
    saved: BTreeSet<i64>,
    /// Folders of the account nobody has decided about yet.
    undecided: BTreeSet<i64>,
    name: Entity<InputState>,
    username: Entity<InputState>,
    password: Entity<InputState>,
    host: Entity<InputState>,
    port: Entity<InputState>,
    security: Security,
    /// The server name the form last filled in by itself; while the field
    /// still holds it, the form may replace it.
    host_guess: String,
    /// The fingerprint of a certificate the system does not trust, shown to
    /// the user for a decision.
    untrusted: Option<ContentHash>,
    checked: Option<Checked>,
    /// The account the form holds new settings for; `None` while it is for a
    /// new account.
    editing: Option<i64>,
    /// The account the user is being asked about removing, and how many
    /// messages would go with it.
    removing: Option<(i64, u64)>,
    /// What is running, in a few words; nothing else can be done meanwhile.
    busy: Option<&'static str>,
    problem: Option<SharedString>,
    note: Option<SharedString>,
    _task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<AccountsEvent> for AccountsView {}

/// The usual name of a mail server for an address: `mail.` and its domain.
fn guess_host(username: &str) -> Option<String> {
    let (_, domain) = username.trim().rsplit_once('@')?;
    (domain.contains('.') && !domain.ends_with('.')).then(|| format!("mail.{domain}"))
}

/// What the form holds, checked and ready to try.
fn account_from(
    name: &str,
    username: &str,
    host: &str,
    port: &str,
    security: Security,
) -> Result<NewAccount, &'static str> {
    let username = username.trim();
    let host = host.trim();
    if username.is_empty() {
        return Err(t!("Enter the e-mail address or user name."));
    }
    if host.is_empty() || host.contains(char::is_whitespace) {
        return Err(t!("Enter the server name, e.g. mail.example.com."));
    }
    let port: u16 = match port.trim().parse() {
        Ok(port) if port > 0 => port,
        _ => return Err(t!("The port must be a number between 1 and 65535.")),
    };
    let name = name.trim();
    Ok(NewAccount {
        name: if name.is_empty() { username } else { name }.to_owned(),
        host: host.to_owned(),
        port,
        username: username.to_owned(),
        security,
        auth: AuthKind::Password,
    })
}

/// The folders of a server as a tree, each numbered by its place in `found`,
/// and the ones ticked to begin with: everything but spam and deleted mail.
fn server_tree(found: &[ServerFolder]) -> (Vec<FolderNode>, BTreeSet<i64>) {
    let nodes = folders::arrange(
        found
            .iter()
            .enumerate()
            .map(|(index, folder)| FolderInfo {
                id: index as i64,
                path: folder.name.clone(),
                shown: folder.display_name.clone(),
                delimiter: folder.delimiter.clone(),
                special_use: folder.special_use.map(str::to_owned),
                messages: 0,
            })
            .collect(),
    );
    let ticked = nodes
        .iter()
        .filter(|node| !node.role.off_by_default())
        .filter_map(|node| node.id)
        .collect();
    (nodes, ticked)
}

fn security_name(security: Security) -> &'static str {
    match security {
        Security::Tls => "SSL/TLS",
        Security::StartTls => "STARTTLS",
        Security::Plain => t!("no encryption"),
    }
}

impl AccountsView {
    pub fn new(
        dir: PathBuf,
        archive: SharedArchive,
        selected: Option<i64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = |placeholder: &'static str,
                     value: &'static str,
                     window: &mut Window,
                     cx: &mut Context<Self>| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(placeholder)
                    .default_value(value)
            })
        };
        let name = input(t!("e.g. Office (optional)"), "", window, cx);
        let username = input(t!("name@example.com"), "", window, cx);
        let host = input(t!("mail.example.com"), "", window, cx);
        let port = input("993", "993", window, cx);
        let password = cx.new(|cx| InputState::new(window, cx).masked(true));

        let mut subscriptions = vec![cx.subscribe_in(
            &username,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::Change) {
                    this.suggest_host(window, cx);
                }
            },
        )];
        // Another server is another certificate.
        for field in [&host, &port] {
            subscriptions.push(cx.subscribe(field, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) && this.untrusted.take().is_some() {
                    cx.notify();
                }
            }));
        }
        for field in [&name, &username, &password, &host, &port] {
            subscriptions.push(cx.subscribe(field, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) && this.pane == Pane::Form {
                    this.check(cx);
                }
            }));
        }

        let mut view = Self {
            dir,
            archive,
            accounts: Vec::new(),
            pane: Pane::Form,
            nodes: Vec::new(),
            ticked: BTreeSet::new(),
            saved: BTreeSet::new(),
            undecided: BTreeSet::new(),
            name,
            username,
            password,
            host,
            port,
            security: Security::Tls,
            host_guess: String::new(),
            untrusted: None,
            checked: None,
            editing: None,
            removing: None,
            busy: None,
            problem: None,
            note: None,
            _task: None,
            _subscriptions: subscriptions,
        };
        view.accounts = view.archive.borrow().accounts().unwrap_or_default();
        let first = selected
            .filter(|selected| view.accounts.iter().any(|account| account.id == *selected))
            .or_else(|| view.accounts.first().map(|account| account.id));
        match first {
            Some(account) => view.load_account(account, false),
            // An archive without accounts has nothing to show but the form.
            None => view
                .username
                .update(cx, |field, cx| field.focus(window, cx)),
        }
        view
    }

    /// Shows an account and its folders as the archive has them.
    /// `keep_ticks` leaves what the user has ticked but not saved.
    fn load_account(&mut self, account: i64, keep_ticks: bool) {
        let folders = {
            let archive = self.archive.borrow();
            self.accounts = archive.accounts().unwrap_or_default();
            archive.folders(account).unwrap_or_default()
        };
        self.saved = folders
            .iter()
            .filter(|folder| folder.selected)
            .map(|folder| folder.id)
            .collect();
        self.undecided = folders
            .iter()
            .filter(|folder| !folder.decided)
            .map(|folder| folder.id)
            .collect();
        if !keep_ticks {
            self.ticked = self.saved.clone();
        }
        let archive = self.archive.borrow();
        self.nodes = folders::arrange(
            folders
                .into_iter()
                .map(|folder| FolderInfo {
                    id: folder.id,
                    messages: archive
                        .count(&Query {
                            folder: Some(folder.id),
                            ..Query::default()
                        })
                        .unwrap_or(0),
                    shown: imap::display_name(&folder.path),
                    path: folder.path,
                    delimiter: folder.delimiter,
                    special_use: folder.special_use,
                })
                .collect(),
        );
        self.pane = Pane::Account(account);
    }

    fn select_account(&mut self, account: i64, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        self.problem = None;
        self.note = None;
        self.removing = None;
        self.editing = None;
        self.load_account(account, false);
        cx.notify();
    }

    /// Opens the form with an account's settings, to change them.
    fn edit_account(&mut self, id: i64, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let Some(account) = self
            .accounts
            .iter()
            .find(|account| account.id == id)
            .cloned()
        else {
            return;
        };
        // A local account has no server, address or password to change.
        if account.is_local() {
            return;
        }
        let fill = |field: &Entity<InputState>,
                    value: String,
                    window: &mut Window,
                    cx: &mut Context<Self>| {
            field.update(cx, |field, cx| field.set_value(value, window, cx));
        };
        fill(&self.name, account.name.clone(), window, cx);
        fill(&self.username, account.username.clone(), window, cx);
        fill(&self.password, String::new(), window, cx);
        fill(&self.host, account.host.clone(), window, cx);
        fill(&self.port, account.port.to_string(), window, cx);
        self.security = account.security;
        // The server is the account's own, not a guess to be replaced.
        self.host_guess = "\u{0}".to_owned();
        self.untrusted = None;
        self.checked = None;
        self.problem = None;
        self.note = None;
        self.removing = None;
        self.editing = Some(id);
        self.pane = Pane::Form;
        cx.notify();
    }

    /// Asks whether to remove an account, saying what goes with it.
    fn ask_remove(&mut self, id: i64, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let messages = self.archive.borrow().messages_only_in(id).unwrap_or(0);
        self.problem = None;
        self.note = None;
        self.removing = Some((id, messages));
        cx.notify();
    }

    /// Removes the account the user was asked about.
    fn remove(&mut self, cx: &mut Context<Self>) {
        let Some((id, _)) = self.removing.take() else {
            return;
        };
        if self.busy.is_some() {
            return;
        }
        self.busy = Some(t!("Removing the account…"));
        self.problem = None;
        let removing = jobs::spawn_remove_account(self.dir.clone(), id);
        self._task = Some(cx.spawn(async move |this, cx| {
            let removed = removing
                .await
                .unwrap_or_else(|_| Err(t!("The removal was interrupted.").to_owned()));
            this.update(cx, |this, cx| {
                this.busy = None;
                match removed {
                    Ok(note) => {
                        this.accounts = this.archive.borrow().accounts().unwrap_or_default();
                        match this.accounts.first().map(|account| account.id) {
                            Some(first) => this.load_account(first, false),
                            None => {
                                this.nodes.clear();
                                this.editing = None;
                                this.pane = Pane::Form;
                            }
                        }
                        this.note = Some(note.into());
                        cx.emit(AccountsEvent::Changed);
                    }
                    Err(problem) => this.problem = Some(problem.into()),
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    /// Saves the settings in the form for the account being edited, after a
    /// login with them has worked.
    fn update_account(
        &mut self,
        id: i64,
        account: NewAccount,
        password: Option<String>,
        pin: Option<ContentHash>,
        cx: &mut Context<Self>,
    ) {
        self.busy = Some(t!("Saving the account…"));
        let saving = jobs::spawn_update_account(self.dir.clone(), id, account, password, pin);
        self._task = Some(cx.spawn(async move |this, cx| {
            let saved = saving
                .await
                .unwrap_or_else(|_| Err(t!("Saving was interrupted.").to_owned()));
            this.update(cx, |this, cx| {
                this.busy = None;
                match saved {
                    Ok(()) => {
                        this.editing = None;
                        this.untrusted = None;
                        this.load_account(id, false);
                        this.note = Some(t!("The account was saved.").into());
                        cx.emit(AccountsEvent::Changed);
                    }
                    Err(problem) => this.problem = Some(problem.into()),
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    /// Opens the empty form for a new account.
    fn show_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        for field in [&self.name, &self.username, &self.password, &self.host] {
            field.update(cx, |field, cx| field.set_value("", window, cx));
        }
        self.port
            .update(cx, |field, cx| field.set_value("993", window, cx));
        self.security = Security::Tls;
        self.host_guess.clear();
        self.untrusted = None;
        self.checked = None;
        self.editing = None;
        self.removing = None;
        self.problem = None;
        self.note = None;
        self.pane = Pane::Form;
        self.username
            .update(cx, |field, cx| field.focus(window, cx));
        cx.notify();
    }

    /// Fills in the server for the address being typed, unless the user has
    /// written a server of their own.
    fn suggest_host(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.host.read(cx).value().as_ref() != self.host_guess {
            return;
        }
        let guess = guess_host(&self.username.read(cx).value()).unwrap_or_default();
        if guess != self.host_guess {
            self.host_guess = guess.clone();
            self.host
                .update(cx, |field, cx| field.set_value(guess, window, cx));
        }
    }

    fn set_security(&mut self, security: Security, window: &mut Window, cx: &mut Context<Self>) {
        if self.security == security || self.busy.is_some() {
            return;
        }
        self.security = security;
        self.untrusted = None;
        // Follow with the usual port, unless the user wrote another one.
        let port = self.port.read(cx).value();
        if matches!(port.trim(), "" | "993" | "143") {
            let usual = if security == Security::Tls {
                "993"
            } else {
                "143"
            };
            self.port
                .update(cx, |field, cx| field.set_value(usual, window, cx));
        }
        cx.notify();
    }

    /// Looks on the internet for the server of the address in the form.
    fn discover(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        self.note = None;
        let Some(domain) = discover::domain_of(&self.username.read(cx).value()) else {
            self.problem = Some(t!("Enter the whole e-mail address first.").into());
            cx.notify();
            return;
        };
        self.problem = None;
        self.busy = Some(t!("Looking for the server…"));
        let finding = jobs::in_background(move || discover::find(&domain));
        self._task = Some(cx.spawn_in(window, async move |this, cx| {
            let found = finding.await.ok().flatten();
            this.update_in(cx, |this, window, cx| this.discovered(found, window, cx))
                .ok();
        }));
        cx.notify();
    }

    fn discovered(&mut self, found: Option<Found>, window: &mut Window, cx: &mut Context<Self>) {
        self.busy = None;
        match found {
            Some(found) => {
                self.security = found.security;
                self.untrusted = None;
                self.note = Some(
                    t!(
                        "Found: {host}:{port} ({security}). Source: {source}.",
                        host = found.host,
                        port = found.port,
                        security = security_name(found.security),
                        source = found.source
                    )
                    .into(),
                );
                self.port.update(cx, |field, cx| {
                    field.set_value(found.port.to_string(), window, cx)
                });
                self.host
                    .update(cx, |field, cx| field.set_value(found.host, window, cx));
            }
            None => {
                self.problem = Some(
                    t!(
                        "The server was not found automatically; enter it by hand. Its name is \
                         usually in the mail provider's instructions."
                    )
                    .into(),
                );
            }
        }
        cx.notify();
    }

    /// First step done: tries the login and reads the server's folders.
    fn check(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        self.note = None;
        let account = account_from(
            &self.name.read(cx).value(),
            &self.username.read(cx).value(),
            &self.host.read(cx).value(),
            &self.port.read(cx).value(),
            self.security,
        );
        let account = match account {
            Ok(account) => account,
            Err(problem) => {
                self.problem = Some(problem.into());
                cx.notify();
                return;
            }
        };
        let typed = self.password.read(cx).value().to_string();
        let editing = self.editing;
        if typed.is_empty() && editing.is_none() {
            self.problem = Some(t!("Enter the password.").into());
            cx.notify();
            return;
        }
        // An account being edited keeps its saved password unless a new one
        // is typed, and the certificate it trusts while its server stays.
        let password = (!typed.is_empty()).then_some(typed);
        let remembered = self
            .accounts
            .iter()
            .find(|known| Some(known.id) == editing)
            .filter(|known| {
                known.host.eq_ignore_ascii_case(&account.host) && known.port == account.port
            })
            .and_then(|known| known.certificate_pin);
        self.busy = Some(t!("Checking the login…"));
        self.problem = None;
        let pin = self.untrusted.or(remembered);
        let checking = jobs::spawn_check_account(
            self.dir.clone(),
            account.clone(),
            password.clone(),
            pin,
            editing,
        );
        self._task = Some(cx.spawn(async move |this, cx| {
            let outcome = checking.await.unwrap_or_else(|_| {
                CheckOutcome::Failed(t!("The check was interrupted.").to_owned())
            });
            this.update(cx, |this, cx| {
                this.busy = None;
                match (outcome, editing) {
                    (CheckOutcome::Works(_), Some(id)) => {
                        this.update_account(id, account, password, pin, cx);
                    }
                    (CheckOutcome::Works(folders), None) => {
                        (this.nodes, this.ticked) = server_tree(&folders);
                        this.checked = Some(Checked {
                            account,
                            password: password.unwrap_or_default(),
                            pin,
                            folders,
                        });
                        this.pane = Pane::NewFolders;
                    }
                    (CheckOutcome::Untrusted(fingerprint), _) => {
                        this.untrusted = Some(fingerprint);
                    }
                    (CheckOutcome::Failed(problem), _) => this.problem = Some(problem.into()),
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    /// Second step done: adds the account with the folders as ticked.
    fn add(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let Some(checked) = &self.checked else {
            return;
        };
        let folders: Vec<(ServerFolder, bool)> = checked
            .folders
            .iter()
            .enumerate()
            .map(|(index, folder)| (folder.clone(), self.ticked.contains(&(index as i64))))
            .collect();
        let archived = folders.iter().filter(|(_, archived)| *archived).count();
        self.busy = Some(t!("Adding the account…"));
        self.problem = None;
        let adding = jobs::spawn_add_account(
            self.dir.clone(),
            checked.account.clone(),
            checked.password.clone(),
            checked.pin,
            folders,
        );
        self._task = Some(cx.spawn(async move |this, cx| {
            let added = adding
                .await
                .unwrap_or_else(|_| Err(t!("Adding was interrupted.").to_owned()));
            this.update(cx, |this, cx| {
                this.busy = None;
                match added {
                    Ok(()) => cx.emit(AccountsEvent::Added { archived }),
                    Err(problem) => this.problem = Some(problem.into()),
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn tick(&mut self, folder: i64, ticked: bool, cx: &mut Context<Self>) {
        if ticked {
            self.ticked.insert(folder);
        } else {
            self.ticked.remove(&folder);
        }
        self.note = None;
        cx.notify();
    }

    fn tick_all(&mut self, ticked: bool, cx: &mut Context<Self>) {
        self.ticked = if ticked {
            self.nodes.iter().filter_map(|node| node.id).collect()
        } else {
            BTreeSet::new()
        };
        self.note = None;
        cx.notify();
    }

    /// Whether an account's folders differ from what the archive holds.
    fn unsaved(&self) -> bool {
        self.ticked != self.saved || !self.undecided.is_empty()
    }

    /// Records the choice of folders of the account that is shown.
    fn save(&mut self, cx: &mut Context<Self>) {
        let Pane::Account(account) = self.pane else {
            return;
        };
        if self.busy.is_some() {
            return;
        }
        let choices: Vec<(i64, bool)> = self
            .nodes
            .iter()
            .filter_map(|node| node.id)
            .filter(|id| {
                self.undecided.contains(id) || self.ticked.contains(id) != self.saved.contains(id)
            })
            .map(|id| (id, self.ticked.contains(&id)))
            .collect();
        match jobs::save_folder_choices(&self.dir, &choices) {
            Ok(()) => {
                self.problem = None;
                self.note = Some(
                    t!(
                        "Saved. Folders archived: {count}; the change applies from the next sync.",
                        count = self.ticked.len()
                    )
                    .into(),
                );
                self.load_account(account, false);
                cx.emit(AccountsEvent::Changed);
            }
            Err(problem) => self.problem = Some(problem.into()),
        }
        cx.notify();
    }

    /// Asks the server which folders the shown account has now.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        let Pane::Account(account) = self.pane else {
            return;
        };
        if self.busy.is_some() {
            return;
        }
        self.busy = Some(t!("Reading folders from the server…"));
        self.problem = None;
        self.note = None;
        let refreshing = jobs::spawn_refresh_folders(self.dir.clone(), account);
        self._task = Some(cx.spawn(async move |this, cx| {
            let refreshed = refreshing
                .await
                .unwrap_or_else(|_| Err(t!("Reading was interrupted.").to_owned()));
            this.update(cx, |this, cx| {
                this.busy = None;
                match refreshed {
                    Ok(new) => {
                        this.note = Some(if new == 0 {
                            t!("There are no new folders on the server.").into()
                        } else {
                            t!(
                                "New folders on the server: {count}. Tick the ones to archive.",
                                count = new
                            )
                            .into()
                        });
                        if this.pane == Pane::Account(account) {
                            this.load_account(account, true);
                        }
                        cx.emit(AccountsEvent::Changed);
                    }
                    Err(problem) => this.problem = Some(problem.into()),
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    /// The folders, scrolling in what room there is, with a tick box each if
    /// `ticks` is set.
    fn render_folders(&self, ticks: bool, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let busy = self.busy.is_some();
        let rows = self.nodes.iter().enumerate().map(|(index, node)| {
            let mut row = div()
                .flex()
                .items_center()
                .gap_2()
                .h(px(26.))
                .pl(px(8. + 18. * node.depth as f32))
                .pr_3();
            row = match node.id {
                // The folders of a local account are only listed: there is
                // no sync for a tick to switch on or off.
                _ if !ticks => row,
                Some(id) => row.child(
                    Checkbox::new(SharedString::from(format!("tick-{index}")))
                        .checked(self.ticked.contains(&id))
                        .disabled(busy)
                        .on_click(cx.listener(move |this, ticked: &bool, _, cx| {
                            this.tick(id, *ticked, cx)
                        })),
                ),
                // A level that only groups folders has nothing to tick.
                None => row.child(div().w(px(16.)).flex_none()),
            };
            row = row
                .child(Icon::new(node.role.icon()).small())
                .child(div().flex_1().truncate().child(node.name.clone()));
            if node.id.is_some_and(|id| self.undecided.contains(&id)) {
                row = row.child(
                    div()
                        .flex_none()
                        .px_1()
                        .rounded_sm()
                        .bg(cx.theme().yellow.opacity(0.25))
                        .text_xs()
                        .child(t!("new")),
                );
            }
            if node.messages > 0 {
                row = row.child(
                    div()
                        .flex_none()
                        .text_xs()
                        .text_color(muted)
                        .child(t!("{count} archived", count = node.messages)),
                );
            }
            row
        });
        let list = div()
            .id("account-folders")
            .size_full()
            .py_1()
            .text_sm()
            .children(rows);
        div()
            .flex_1()
            .min_h_0()
            .rounded_md()
            .border_1()
            .border_color(cx.theme().border)
            .overflow_hidden()
            .child(if self.nodes.is_empty() {
                div()
                    .p_3()
                    .text_sm()
                    .text_color(muted)
                    .child(if ticks {
                        t!("The server has no folders.")
                    } else {
                        t!("Nothing has been imported into this account yet.")
                    })
                    .into_any_element()
            } else {
                list.overflow_y_scrollbar().into_any_element()
            })
            .into_any_element()
    }

    /// The line above the folders: what they are, and the quick choices.
    fn render_folders_title(&self, refresh: bool, cx: &mut Context<Self>) -> AnyElement {
        let busy = self.busy.is_some();
        let total = self.nodes.iter().filter(|node| node.id.is_some()).count();
        let mut line = div()
            .flex()
            .items_center()
            .gap_2()
            .child(div().flex_1().font_weight(FontWeight::SEMIBOLD).child(t!(
                "Archived folders ({ticked} of {total})",
                ticked = self.ticked.len(),
                total = total
            )))
            .child(
                Button::new("tick-all")
                    .xsmall()
                    .label(t!("All"))
                    .disabled(busy)
                    .on_click(cx.listener(|this, _, _, cx| this.tick_all(true, cx))),
            )
            .child(
                Button::new("tick-none")
                    .xsmall()
                    .label(t!("None"))
                    .disabled(busy)
                    .on_click(cx.listener(|this, _, _, cx| this.tick_all(false, cx))),
            );
        if refresh {
            line = line.child(
                Button::new("refresh-folders")
                    .xsmall()
                    .icon(Icon::new(IconName::RefreshCw))
                    .label(t!("Refresh from server"))
                    .disabled(busy)
                    .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
            );
        }
        line.into_any_element()
    }

    /// What is running, what went wrong or what was done, left of the buttons.
    fn render_state(&self, cx: &mut Context<Self>) -> AnyElement {
        let (text, colour) = match (self.busy, &self.problem, &self.note) {
            (Some(busy), ..) => (busy.into(), cx.theme().muted_foreground),
            (None, Some(problem), _) => (problem.clone(), cx.theme().red),
            (None, None, Some(note)) => (note.clone(), cx.theme().green),
            (None, None, None) => (SharedString::default(), cx.theme().muted_foreground),
        };
        div()
            .flex_1()
            .min_w_0()
            .text_sm()
            .text_color(colour)
            .child(text)
            .into_any_element()
    }

    /// The question before an account is removed.
    fn render_removal(&self, account: &Account, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (_, messages) = self.removing.filter(|(id, _)| *id == account.id)?;
        Some(
            div()
                .p_3()
                .flex()
                .items_center()
                .gap_2()
                .rounded_md()
                .border_1()
                .border_color(cx.theme().red)
                .text_sm()
                .child(div().flex_1().min_w_0().child(t!(
                    "Remove the account {name} from the archive? Messages that are only in this account ({count}) are erased from the archive and from the disk. Nothing changes on the server. This cannot be undone.",
                    count = messages,
                    name = account.name
                )))
                .child(
                    Button::new("remove-cancel")
                        .small()
                        .label(t!("Cancel"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.removing = None;
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("remove-go")
                        .small()
                        .danger()
                        .label(t!("Remove the account"))
                        .on_click(cx.listener(|this, _, _, cx| this.remove(cx))),
                )
                .into_any_element(),
        )
    }

    /// A local account: what it is, removing it, and the folders it holds.
    /// There is no server, so nothing to edit, refresh or choose for syncing.
    fn render_local_account(&self, account: &Account, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let id = account.id;
        let folders = self.nodes.iter().filter(|node| node.id.is_some()).count();
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_lg()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(account.name.clone()),
                    )
                    .child(
                        Button::new("account-remove")
                            .small()
                            .outline()
                            .icon(Icon::new(IconName::Trash))
                            .label(t!("Remove…"))
                            .disabled(self.busy.is_some())
                            .on_click(cx.listener(move |this, _, _, cx| this.ask_remove(id, cx))),
                    ),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(muted)
                    .child(t!("Local account for imported mail; it is never synced.")),
            )
            .children(self.render_removal(account, cx))
            .child(div().h(px(4.)))
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(t!("Folders ({total})", total = folders)),
            )
            .child(self.render_folders(false, cx))
            .child(self.render_state(cx))
            .into_any_element()
    }

    fn render_account(&self, account: &Account, cx: &mut Context<Self>) -> AnyElement {
        if account.is_local() {
            return self.render_local_account(account, cx);
        }
        let muted = cx.theme().muted_foreground;
        let busy = self.busy.is_some();
        let id = account.id;
        let mut details = format!(
            "{} · {}:{} · {}",
            account.username,
            account.host,
            account.port,
            security_name(account.security)
        );
        if account.certificate_pin.is_some() {
            details.push_str(" · ");
            details.push_str(t!("only the remembered certificate is accepted"));
        }
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_lg()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(account.name.clone()),
                    )
                    .child(
                        Button::new("account-edit")
                            .small()
                            .outline()
                            .icon(Icon::new(IconName::Pencil))
                            .label(t!("Edit…"))
                            .tooltip(t!("Name, server and password"))
                            .disabled(busy)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.edit_account(id, window, cx)
                            })),
                    )
                    .child(
                        Button::new("account-remove")
                            .small()
                            .outline()
                            .icon(Icon::new(IconName::Trash))
                            .label(t!("Remove…"))
                            .disabled(busy)
                            .on_click(cx.listener(move |this, _, _, cx| this.ask_remove(id, cx))),
                    ),
            )
            .child(div().text_sm().text_color(muted).child(details))
            .children(self.render_removal(account, cx))
            .child(div().h(px(4.)))
            .child(self.render_folders_title(true, cx))
            .child(self.render_folders(true, cx))
            .child(div().text_xs().text_color(muted).child(t!(
                "A folder without a tick is no longer downloaded; messages already archived from \
                 it stay in the archive."
            )))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(self.render_state(cx))
                    .child(
                        Button::new("save-folders")
                            .primary()
                            .label(t!("Save"))
                            .disabled(self.busy.is_some() || !self.unsaved())
                            .on_click(cx.listener(|this, _, _, cx| this.save(cx))),
                    ),
            )
            .into_any_element()
    }

    fn render_new_folders(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let busy = self.busy.is_some();
        let who = self
            .checked
            .as_ref()
            .map(|checked| checked.account.username.clone())
            .unwrap_or_default();
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .text_lg()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(t!("Add account · step 2: folders")),
            )
            .child(div().text_sm().text_color(muted).child(t!(
                "The login for {who} worked. Tick the folders you want to archive; you can \
                 change the choice later here, in Accounts.",
                who = who
            )))
            .child(div().h(px(4.)))
            .child(self.render_folders_title(false, cx))
            .child(self.render_folders(true, cx))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(self.render_state(cx))
                    .child(
                        Button::new("account-back")
                            .label(t!("Back"))
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.pane = Pane::Form;
                                this.checked = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("account-add")
                            .primary()
                            .label(t!("Add account"))
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, _, cx| this.add(cx))),
                    ),
            )
            .into_any_element()
    }

    fn render_form(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let editing = self.editing.is_some();
        let row = |label: &'static str, field: AnyElement| {
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(
                    div()
                        .w(px(130.))
                        .flex_none()
                        .text_sm()
                        .text_color(muted)
                        .child(label),
                )
                .child(div().flex_1().child(field))
        };
        let busy = self.busy.is_some();
        let security = |id: &'static str, value: Security| {
            let button = Button::new(id)
                .small()
                .label(security_name(value))
                .disabled(busy);
            if self.security == value {
                button.primary()
            } else {
                button
            }
            .on_click(cx.listener(move |this, _, window, cx| this.set_security(value, window, cx)))
        };

        let mut form = div()
            .size_full()
            .flex()
            .flex_col()
            .gap_3()
            .child(div().text_lg().font_weight(FontWeight::SEMIBOLD).child(
                if self.editing.is_some() {
                    t!("Edit account")
                } else {
                    t!("Add account · step 1: login")
                },
            ))
            .child(row(
                t!("E-mail address:"),
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            // An account is its mailbox; another address is
                            // another account.
                            .child(Input::new(&self.username).disabled(busy || editing)),
                    )
                    .children((!editing).then(|| {
                        Button::new("discover")
                            .small()
                            .icon(Icon::new(IconName::Search))
                            .label(t!("Find server"))
                            .tooltip(t!(
                                "Looks for the IMAP server of the address's domain: in the \
                                 settings the domain publishes, in Mozilla's list and under the \
                                 usual names"
                            ))
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, window, cx| this.discover(window, cx)))
                    }))
                    .into_any_element(),
            ))
            .child(row(
                t!("Password:"),
                Input::new(&self.password)
                    .mask_toggle()
                    .disabled(busy)
                    .into_any_element(),
            ))
            .child(row(
                t!("IMAP server:"),
                Input::new(&self.host).disabled(busy).into_any_element(),
            ))
            .child(row(
                t!("Connection security:"),
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(security("security-tls", Security::Tls))
                    .child(security("security-starttls", Security::StartTls))
                    .child(div().ml_2().text_sm().text_color(muted).child(t!("Port:")))
                    .child(
                        div()
                            .w(px(80.))
                            .child(Input::new(&self.port).disabled(busy)),
                    )
                    .into_any_element(),
            ))
            .child(row(
                t!("Account name:"),
                Input::new(&self.name).disabled(busy).into_any_element(),
            ))
            .child(div().text_xs().text_color(muted).child(if editing {
                t!(
                    "Leave the password empty to keep the saved one. The changes are saved \
                     only after a login with them has worked."
                )
            } else {
                t!(
                    "The password is stored in the system's credential store, not in the \
                     archive. After a successful login you choose the folders to archive; the \
                     account is added only then."
                )
            }));

        if let Some(fingerprint) = self.untrusted {
            form = form.child(
                div()
                    .p_3()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .rounded_md()
                    .border_1()
                    .border_color(cx.theme().yellow)
                    .text_sm()
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(t!("The server's certificate cannot be verified")),
                    )
                    .child(t!(
                        "It is self-signed, expired or issued for another name. If this is your \
                         server and you trust it, ImapBro will accept only this certificate for \
                         this account."
                    ))
                    .child(div().text_xs().text_color(muted).child(t!(
                        "SHA-256 fingerprint: {fingerprint}",
                        fingerprint = fingerprint
                    ))),
            );
        }
        let go = match (self.untrusted.is_some(), editing) {
            (true, false) => t!("Trust the certificate and continue"),
            (false, false) => t!("Check the login and continue"),
            (true, true) => t!("Trust the certificate and save"),
            (false, true) => t!("Check the login and save"),
        };
        form.child(div().flex_1())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(self.render_state(cx))
                    .children(self.editing.map(|id| {
                        Button::new("edit-cancel")
                            .label(t!("Cancel"))
                            .disabled(busy)
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.select_account(id, cx)),
                            )
                    }))
                    .child(
                        Button::new("account-check")
                            .primary()
                            .label(go)
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, _, cx| this.check(cx))),
                    ),
            )
            .into_any_element()
    }
}

impl Render for AccountsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let busy = self.busy.is_some();

        let mut accounts = div().flex_1().min_h_0().flex().flex_col().gap_0p5();
        for account in &self.accounts {
            let id = account.id;
            let mut row = div()
                .id(SharedString::from(format!("account-{id}")))
                .px_2()
                .py_1()
                .rounded_md()
                .cursor_pointer()
                .child(
                    div()
                        .truncate()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(account.name.clone()),
                )
                .on_click(cx.listener(move |this, _, _, cx| this.select_account(id, cx)));
            if account.is_local() {
                row = row.child(
                    div()
                        .truncate()
                        .text_xs()
                        .text_color(muted)
                        .child(t!("Imported mail")),
                );
            } else if account.username != account.name {
                row = row.child(
                    div()
                        .truncate()
                        .text_xs()
                        .text_color(muted)
                        .child(account.username.clone()),
                );
            }
            row = if self.pane == Pane::Account(id) {
                row.bg(cx.theme().list_active)
            } else {
                row.hover(|style| style.bg(cx.theme().border))
            };
            accounts = accounts.child(row);
        }
        if self.accounts.is_empty() {
            accounts = accounts.child(
                div()
                    .px_2()
                    .py_1()
                    .text_sm()
                    .text_color(muted)
                    .child(t!("The archive has no accounts yet.")),
            );
        }

        let pane = match self.pane {
            Pane::Account(id) => match self.accounts.iter().find(|account| account.id == id) {
                Some(account) => self.render_account(account, cx),
                None => div().into_any_element(),
            },
            Pane::Form => self.render_form(cx),
            Pane::NewFolders => self.render_new_folders(cx),
        };
        let adding = matches!(self.pane, Pane::Form | Pane::NewFolders) && self.editing.is_none();

        let card = div()
            .w(px(880.))
            .h(px(600.))
            .max_w_full()
            .max_h_full()
            .flex()
            .flex_col()
            .rounded_lg()
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().background)
            .overflow_hidden()
            .child(
                div()
                    .flex()
                    .items_center()
                    .px_4()
                    .py_2()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().secondary)
                    .child(
                        div()
                            .flex_1()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(t!("Accounts")),
                    )
                    .child(
                        Button::new("accounts-close")
                            .xsmall()
                            .icon(Icon::new(IconName::X))
                            .label(t!("Close"))
                            .disabled(busy)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(AccountsEvent::Closed))),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(
                        div()
                            .w(px(240.))
                            .flex_none()
                            .p_2()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .text_sm()
                            .border_r_1()
                            .border_color(cx.theme().border)
                            .bg(cx.theme().secondary.opacity(0.45))
                            .child(accounts)
                            .child({
                                let button = Button::new("account-new")
                                    .icon(Icon::new(IconName::Plus))
                                    .label(t!("Add account"))
                                    .disabled(busy || adding)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.show_form(window, cx)
                                    }));
                                if adding { button } else { button.primary() }
                            }),
                    )
                    .child(div().flex_1().min_w_0().p_4().child(pane)),
            );

        div()
            .id("accounts")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .p_4()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .bg(hsla(0., 0., 0., 0.35))
            .child(card)
    }
}

#[cfg(test)]
mod tests {
    use super::{Security, ServerFolder, account_from, guess_host, server_tree};

    #[test]
    fn the_server_is_guessed_from_a_whole_address_only() {
        assert_eq!(
            guess_host("ana@primjer.hr").as_deref(),
            Some("mail.primjer.hr")
        );
        assert_eq!(guess_host(" ana@primjer.hr "), guess_host("ana@primjer.hr"));
        assert_eq!(guess_host("ana"), None);
        assert_eq!(guess_host("ana@primjer"), None);
        assert_eq!(guess_host("ana@primjer."), None);
    }

    #[test]
    fn a_form_becomes_an_account_only_when_it_is_complete() {
        let account = account_from(
            "",
            " ana@primjer.hr ",
            "mail.primjer.hr",
            "993",
            Security::Tls,
        )
        .unwrap();
        assert_eq!(account.name, "ana@primjer.hr");
        assert_eq!(account.username, "ana@primjer.hr");
        assert_eq!(account.port, 993);

        let named = account_from("Ured", "ana", "imap.primjer.hr", "143", Security::StartTls);
        assert_eq!(named.unwrap().name, "Ured");

        assert!(account_from("", "", "mail.primjer.hr", "993", Security::Tls).is_err());
        assert!(account_from("", "ana", "", "993", Security::Tls).is_err());
        assert!(account_from("", "ana", "mail primjer", "993", Security::Tls).is_err());
        assert!(account_from("", "ana", "mail.primjer.hr", "0", Security::Tls).is_err());
        assert!(account_from("", "ana", "mail.primjer.hr", "imap", Security::Tls).is_err());
    }

    #[test]
    fn a_new_account_starts_with_everything_ticked_but_spam_and_deleted_mail() {
        let folder = |name: &str, special_use| ServerFolder {
            name: name.to_owned(),
            display_name: name.to_owned(),
            delimiter: Some("/".to_owned()),
            special_use,
            selectable: true,
        };
        let found = [
            folder("Trash", Some("\\Trash")),
            folder("INBOX", None),
            folder("Spam", None),
            folder("Projekti/Kuća", None),
            folder("Sent", Some("\\Sent")),
        ];
        let (nodes, ticked) = server_tree(&found);
        // Each row leads back to the folder it came from.
        let inbox = nodes.iter().find(|node| node.name == "INBOX").unwrap();
        assert_eq!(inbox.id, Some(1));
        // "Projekti" only groups; it is listed but is not a folder.
        assert!(
            nodes
                .iter()
                .any(|node| node.name == "Projekti" && node.id.is_none())
        );
        assert_eq!(ticked.into_iter().collect::<Vec<_>>(), vec![1, 3, 4]);
    }
}

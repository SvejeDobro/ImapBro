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
//!
//! A mailbox at Google takes no password of the account's own. There the
//! first step is a sign-in on Google's page in the browser (`oauth` in the
//! core), and what is kept is the permission that gives, not a password. An
//! app password stays possible for those who would rather have that.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use futures::StreamExt as _;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::tag::Tag;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, Sizable as _};
use gpui_kit::{
    AnyElement, App, AppContext as _, ClipboardItem, Context, Entity, EventEmitter, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, div, px,
};
use imapbro_core::archive::{Account, AuthKind, NewAccount, Security};
use imapbro_core::imap::{self, ServerFolder};
use imapbro_core::search::Query;
use imapbro_core::{ContentHash, oauth};

use crate::SharedArchive;
use crate::avatar;
use crate::dialog::{self, Width};
use crate::discover::{self, Found};
use crate::driver::{self, Spot as _};
use crate::folders::{self, FolderInfo, FolderNode};
use crate::i18n::t;
use crate::jobs::{self, CheckOutcome, Secret, SignInStep};

pub enum AccountsEvent {
    Closed,
    /// Folders or the choice of which are archived changed; the screen stays.
    Changed,
    /// An account was added, with this many of its folders to be archived.
    Added {
        archived: usize,
    },
    /// The user asked to add mailboxes of a mailcow server.
    Mailcow,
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
    secret: Secret,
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
    /// Folders that are no longer on the server. They are listed for the
    /// mail archived from them and have nothing to tick.
    gone: BTreeSet<i64>,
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
    /// Whether this program is registered with Google, so that it can sign
    /// in on Google's page at all.
    google: bool,
    /// The user would rather type an app password than sign in on the page.
    app_password: bool,
    /// A sign-in that waits for the browser; setting it ends the wait.
    signing_in: Option<Arc<AtomicBool>>,
    /// The page of that sign-in, for a browser that did not open by itself.
    sign_in_url: Option<String>,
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

/// The usual name of a mail server for an address: `mail.` and its domain,
/// or the one server of a provider everybody knows.
fn guess_host(username: &str) -> Option<String> {
    let (_, domain) = username.trim().rsplit_once('@')?;
    if domain.eq_ignore_ascii_case("gmail.com") || domain.eq_ignore_ascii_case("googlemail.com") {
        return Some("imap.gmail.com".to_owned());
    }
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
/// and the ones ticked to begin with: everything but spam and deleted mail,
/// and but the folder of flagged mail, which is a second view of messages
/// that are in other folders (Gmail's "Starred").
pub fn server_tree(found: &[ServerFolder]) -> (Vec<FolderNode>, BTreeSet<i64>) {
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
        .filter(|id| found[*id as usize].special_use != Some("\\Flagged"))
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
                    this.go(cx);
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
            gone: BTreeSet::new(),
            name,
            username,
            password,
            host,
            port,
            security: Security::Tls,
            host_guess: String::new(),
            untrusted: None,
            checked: None,
            google: oauth::Client::google().is_some(),
            app_password: false,
            signing_in: None,
            sign_in_url: None,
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
            .filter(|folder| !folder.decided && folder.gone_at.is_none())
            .map(|folder| folder.id)
            .collect();
        self.gone = folders
            .iter()
            .filter(|folder| folder.gone_at.is_some())
            .map(|folder| folder.id)
            .collect();
        if !keep_ticks {
            self.ticked = self.saved.clone();
        }
        let archive = self.archive.borrow();
        self.nodes = folders::arrange(
            folders
                .into_iter()
                .filter_map(|folder| {
                    let messages = archive
                        .count(&Query {
                            folder: Some(folder.id),
                            ..Query::default()
                        })
                        .unwrap_or(0);
                    // A folder that left the server with nothing archived
                    // from it has nothing to show.
                    (folder.gone_at.is_none() || messages > 0).then(|| FolderInfo {
                        id: folder.id,
                        messages,
                        shown: imap::display_name(&folder.path),
                        path: folder.path,
                        delimiter: folder.delimiter,
                        special_use: folder.special_use,
                    })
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
        self.app_password = false;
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

    /// Whether the server in the form is one of Google's.
    fn at_google(&self, cx: &App) -> bool {
        oauth::Provider::for_host(&self.host.read(cx).value()).is_some()
    }

    /// Whether the account in the form signs in on its provider's page
    /// instead of with a password: a new one at Google, unless the user
    /// asked for an app password, or an account that was added that way.
    fn signs_in(&self, cx: &App) -> bool {
        match self.editing {
            Some(id) => self
                .accounts
                .iter()
                .any(|account| account.id == id && account.auth == AuthKind::OAuth2),
            None => self.google && !self.app_password && self.at_google(cx),
        }
    }

    /// The form's main action: the sign-in for a new account that has one,
    /// the check of the login otherwise.
    fn go(&mut self, cx: &mut Context<Self>) {
        if self.editing.is_none() && self.signs_in(cx) {
            self.sign_in(cx);
        } else {
            self.check(cx);
        }
    }

    /// First step done, for a mailbox that is signed in to on a web page:
    /// opens the page, waits for the user there and reads the server's
    /// folders. For an account being edited it signs in again instead, and
    /// the new sign-in is kept at once.
    fn sign_in(&mut self, cx: &mut Context<Self>) {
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
        let mut account = match account {
            Ok(account) => account,
            Err(problem) => {
                self.problem = Some(problem.into());
                cx.notify();
                return;
            }
        };
        account.auth = AuthKind::OAuth2;
        let editing = self.editing;
        let cancel = Arc::new(AtomicBool::new(false));
        self.signing_in = Some(cancel.clone());
        self.sign_in_url = None;
        self.busy = Some(t!("Waiting for the sign-in in the browser…"));
        self.problem = None;
        let mut steps = jobs::spawn_sign_in(self.dir.clone(), account.clone(), editing, cancel);
        self._task = Some(cx.spawn(async move |this, cx| {
            let mut ended = false;
            while let Some(step) = steps.next().await {
                ended = !matches!(step, SignInStep::Open(_));
                this.update(cx, |this, cx| this.signed_in(step, &account, editing, cx))
                    .ok();
                if ended {
                    break;
                }
            }
            if !ended {
                let lost = SignInStep::Failed(t!("The sign-in was interrupted.").to_owned());
                this.update(cx, |this, cx| this.signed_in(lost, &account, editing, cx))
                    .ok();
            }
        }));
        cx.notify();
    }

    /// Takes what the sign-in job says.
    fn signed_in(
        &mut self,
        step: SignInStep,
        account: &NewAccount,
        editing: Option<i64>,
        cx: &mut Context<Self>,
    ) {
        if let SignInStep::Open(url) = step {
            if std::env::var_os(crate::NO_OPEN_VARIABLE).is_none() {
                cx.open_url(&url);
            }
            self.sign_in_url = Some(url);
            cx.notify();
            return;
        }
        self.busy = None;
        self.signing_in = None;
        self.sign_in_url = None;
        match step {
            SignInStep::Works { .. } if editing.is_some() => {
                self.note = Some(t!("Signed in again.").into());
            }
            SignInStep::Works { refresh, folders } => {
                (self.nodes, self.ticked) = server_tree(&folders);
                self.checked = Some(Checked {
                    account: account.clone(),
                    secret: Secret::SignIn(refresh),
                    pin: None,
                    folders,
                });
                self.pane = Pane::NewFolders;
            }
            SignInStep::Failed(problem) => self.problem = Some(problem.into()),
            SignInStep::Cancelled | SignInStep::Open(_) => {}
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
        if oauth::is_microsoft(&account.host) {
            self.problem = Some(t!("Microsoft 365 and Outlook.com mailboxes cannot be added yet. Microsoft accepts only its own sign-in there, which is planned for a later version of ImapBro.").into());
            cx.notify();
            return;
        }
        let typed = self.password.read(cx).value().to_string();
        let editing = self.editing;
        let typed = if self.signs_in(cx) {
            String::new()
        } else {
            typed
        };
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
                            secret: Secret::Password(password.unwrap_or_default()),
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
            checked.secret.clone(),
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
                        "Saved. Folders archived: {count}; the change applies from the next archiving.",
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
        let hover = cx.theme().border;
        let busy = self.busy.is_some();
        let rows = self.nodes.iter().enumerate().map(|(index, node)| {
            if cfg!(feature = "test-driver") {
                let has = |set: &BTreeSet<i64>| node.id.is_some_and(|id| set.contains(&id));
                driver::say(
                    "account-folder",
                    format!(
                        "{index}|{}|{}|{}|{}|{}",
                        node.name,
                        if has(&self.ticked) { "ticked" } else { "" },
                        if has(&self.undecided) { "new" } else { "" },
                        if has(&self.gone) { "gone" } else { "" },
                        node.messages
                    ),
                );
            }
            let mut row = div()
                .id(SharedString::from(format!("folder-row-{index}")))
                .flex()
                .items_center()
                .gap_2()
                .h(px(30.))
                .pl(px(12. + 18. * node.depth as f32))
                .pr_3();
            // The whole row is the tick: a click anywhere on it counts, and
            // the row under the pointer stands out, so that the right one
            // is hit in a long list.
            if let Some(id) = node.id
                && ticks
                && !self.gone.contains(&id)
            {
                row = row
                    .cursor_pointer()
                    .hover(move |style| style.bg(hover))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.busy.is_none() {
                            let ticked = !this.ticked.contains(&id);
                            this.tick(id, ticked, cx);
                        }
                    }));
            }
            row = match node.id {
                // The folders of a local account are only listed: there is
                // no sync for a tick to switch on or off.
                _ if !ticks => row,
                // Nor is there one for a folder the server no longer has.
                Some(id) if self.gone.contains(&id) => row.child(div().w(px(16.)).flex_none()),
                Some(id) => row.child(driver::named(
                    format!("tick:{index}"),
                    Checkbox::new(SharedString::from(format!("tick-{index}")))
                        .checked(self.ticked.contains(&id))
                        .disabled(busy),
                )),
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
            if node.id.is_some_and(|id| self.gone.contains(&id)) {
                row = row.child(
                    div()
                        .flex_none()
                        .text_xs()
                        .text_color(muted)
                        .child(t!("not on the server")),
                );
            }
            row.child(div().flex_none().child(if node.messages > 0 {
                div().child(node.messages.to_string())
            } else {
                div().text_color(muted).child("–")
            }))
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
            .flex()
            .flex_col()
            .rounded(px(8.))
            .border_1()
            .border_color(dialog::edge(cx))
            .overflow_hidden()
            .child(
                div()
                    .flex_none()
                    .px_3()
                    .py_1()
                    .flex()
                    .items_center()
                    .border_b_1()
                    .border_color(dialog::edge(cx))
                    .bg(cx.theme().secondary.opacity(0.6))
                    .text_xs()
                    .text_color(muted)
                    .child(div().flex_1().child(t!("Folder")))
                    .child(t!("Messages archived")),
            )
            .child(div().flex_1().min_h_0().child(if self.nodes.is_empty() {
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
            }))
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
            .child(dialog::section_title(t!("Archived folders")))
            .child(
                div()
                    .flex_1()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(t!(
                        "{ticked} of {total}",
                        ticked = self.ticked.len(),
                        total = total
                    )),
            )
            .child(
                dialog::helper("tick-all", t!("All"))
                    .disabled(busy)
                    .on_click(cx.listener(|this, _, _, cx| this.tick_all(true, cx))),
            )
            .child(
                dialog::helper("tick-none", t!("None"))
                    .disabled(busy)
                    .on_click(cx.listener(|this, _, _, cx| this.tick_all(false, cx))),
            );
        if refresh {
            line = line.child(
                dialog::helper("refresh-folders", t!("Refresh from server"))
                    .icon(Icon::new(IconName::RefreshCw))
                    .disabled(busy)
                    .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
            );
        }
        line.into_any_element()
    }

    /// What is running, what went wrong or what was done, in full, at the
    /// foot of a pane; nothing while there is nothing to say.
    fn render_state(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        match (self.busy, &self.problem, &self.note) {
            (Some(busy), ..) => driver::say("accounts-busy", busy),
            (None, Some(problem), _) => driver::say("accounts-problem", problem),
            (None, None, Some(note)) => driver::say("accounts-note", note),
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
                .flex_none()
                .text_sm()
                .text_color(colour)
                .child(text)
                .into_any_element(),
        )
    }

    /// The question before an account is removed, over the screen.
    fn render_removal(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (id, messages) = self.removing?;
        let account = self.accounts.iter().find(|account| account.id == id)?;
        let count = t!("messages only in this account: {count}", count = messages);
        let detail = if account.is_local() {
            count
        } else {
            format!("{} · {count}", account.username)
        };
        Some(dialog::confirm(
            "remove-account",
            t!("Remove the account from the archive?"),
            Some(dialog::Subject {
                name: account.name.clone().into(),
                detail: Some(detail.into()),
            }),
            t!(
                "Messages that are only in this account are erased from the archive and from \
                 the disk. Nothing changes on the server. This cannot be undone."
            ),
            t!("Remove the account"),
            cx.listener(|this, _, _, cx| {
                this.removing = None;
                cx.notify();
            }),
            cx.listener(|this, _, _, cx| this.remove(cx)),
            cx,
        ))
    }

    /// The top of an account's pane: its letter, name and address, and what
    /// can be done with it.
    fn render_account_head(&self, account: &Account, cx: &mut Context<Self>) -> AnyElement {
        let busy = self.busy.is_some();
        let id = account.id;
        let red = cx.theme().red;
        let mut head = div()
            .flex()
            .items_center()
            .gap_3()
            .child(avatar::account(&account.name, &account.username, 40.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .truncate()
                            .text_size(px(16.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(account.name.clone()),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(if account.is_local() {
                                t!("Imported mail").to_owned()
                            } else {
                                account.username.clone()
                            }),
                    ),
            );
        if !account.is_local() {
            head = head.child(driver::named(
                "account-edit",
                Button::new("account-edit")
                    .outline()
                    .icon(Icon::new(IconName::Pencil))
                    .label(t!("Edit…"))
                    .tooltip(t!("Name, server and password"))
                    .disabled(busy)
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.edit_account(id, window, cx)),
                    ),
            ));
        }
        head.child(driver::named(
            "account-remove",
            Button::new("account-remove")
                .outline()
                .icon(Icon::new(IconName::Trash).text_color(red))
                .label(t!("Remove…"))
                .text_color(red)
                .disabled(busy)
                .on_click(cx.listener(move |this, _, _, cx| this.ask_remove(id, cx))),
        ))
        .into_any_element()
    }

    /// A local account: what it is, removing it, and the folders it holds.
    /// There is no server, so nothing to edit, refresh or choose for syncing.
    fn render_local_account(&self, account: &Account, cx: &mut Context<Self>) -> AnyElement {
        let folders = self.nodes.iter().filter(|node| node.id.is_some()).count();
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_3()
            .child(self.render_account_head(account, cx))
            .child(dialog::hint(
                t!("Local account for imported mail; it has no server to archive from."),
                cx,
            ))
            .child(dialog::section_title(t!(
                "Folders ({total})",
                total = folders
            )))
            .child(self.render_folders(false, cx))
            .children(self.render_state(cx))
            .into_any_element()
    }

    fn render_account(&self, account: &Account, cx: &mut Context<Self>) -> AnyElement {
        if account.is_local() {
            return self.render_local_account(account, cx);
        }
        let mut tags = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(Tag::secondary().child(format!("{}:{}", account.host, account.port)))
            .child(Tag::secondary().child(security_name(account.security)));
        if account.certificate_pin.is_some() {
            tags = tags.child(
                Tag::warning()
                    .outline()
                    .child(t!("Only the remembered certificate is accepted")),
            );
        }
        if let Some(server) = &account.mailcow {
            tags = tags.child(Tag::secondary().child(t!(
                "Added from the mailcow server {server}",
                server = server
            )));
        }
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_3()
            .child(self.render_account_head(account, cx))
            .child(tags)
            .child(self.render_folders_title(true, cx))
            .child(self.render_folders(true, cx))
            .children(self.render_state(cx))
            .into_any_element()
    }

    fn render_new_folders(&self, cx: &mut Context<Self>) -> AnyElement {
        let who = self
            .checked
            .as_ref()
            .map(|checked| checked.account.username.clone())
            .unwrap_or_default();
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .text_size(px(16.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(t!("Add account · step 2: folders")),
            )
            .child(dialog::hint(
                t!(
                    "The login for {who} worked. Tick the folders you want to archive; you can \
                     change the choice later here, in Accounts.",
                    who = who
                ),
                cx,
            ))
            .child(self.render_folders_title(false, cx))
            .child(self.render_folders(true, cx))
            .children(self.render_state(cx))
            .into_any_element()
    }

    fn render_form(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let editing = self.editing.is_some();
        let busy = self.busy.is_some();
        let signs_in = self.signs_in(cx);
        let at_google = self.at_google(cx);
        let view = cx.entity().downgrade();
        let method = (!editing && self.google && at_google).then(|| {
            let view = view.clone();
            dialog::segmented(
                "sign-in-method",
                [
                    (t!("On Google's page").into(), !self.app_password),
                    (t!("App password").into(), self.app_password),
                ],
                move |index, _, cx| {
                    view.update(cx, |this, cx| {
                        if this.busy.is_none() {
                            this.app_password = index == 1;
                            this.problem = None;
                            cx.notify();
                        }
                    })
                    .ok();
                },
                cx,
            )
        });
        let security = dialog::segmented(
            "security",
            [Security::Tls, Security::StartTls]
                .into_iter()
                .map(|value| (security_name(value).into(), self.security == value)),
            move |index, window, cx| {
                let value = if index == 0 {
                    Security::Tls
                } else {
                    Security::StartTls
                };
                view.update(cx, |this, cx| {
                    if this.busy.is_none() {
                        this.set_security(value, window, cx);
                    }
                })
                .ok();
            },
            cx,
        );

        let mut form = div()
            .size_full()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .text_size(px(16.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(if self.editing.is_some() {
                        t!("Edit account")
                    } else {
                        t!("Add account · step 1: login")
                    }),
            )
            .child(dialog::field(
                t!("E-mail address"),
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            // An account is its mailbox; another address is
                            // another account.
                            .child(Input::new(&self.username).disabled(busy || editing)),
                    )
                    .children((!editing).then(|| {
                        driver::named("discover", Button::new("discover")
                            .outline()
                            .icon(Icon::new(IconName::Search))
                            .label(t!("Find server"))
                            .tooltip(t!(
                                "Looks for the IMAP server of the address's domain: in the \
                                 settings the domain publishes, in Mozilla's list and under the \
                                 usual names"
                            ))
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, window, cx| this.discover(window, cx))))
                    })),
            ))
            .children(method.map(|method| dialog::field(t!("Sign in"), div().flex().child(method))))
            .children((editing && signs_in).then(|| {
                dialog::field(
                    t!("Sign in"),
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .child(div().text_sm().child(t!("On Google's page")))
                        .child(
                            driver::named("sign-in-again", Button::new("sign-in-again")
                                .outline()
                                .icon(Icon::new(IconName::LogIn)).label(t!("Sign in again…"))
                                .tooltip(t!(
                                    "For when Google no longer accepts the saved sign-in: after a changed password or a withdrawn permission"
                                ))
                                .disabled(busy)
                                .on_click(cx.listener(|this, _, _, cx| this.sign_in(cx)))),
                        ),
                )
            }))
            .children((!signs_in).then(|| {
                let password = Input::new(&self.password).mask_toggle().disabled(busy);
                if at_google {
                    dialog::field_with_hint(
                        t!("Password"),
                        password,
                        t!(
                            "Google takes an app password here, not the account's own: turn on 2-Step Verification in the Google account and make one under \"App passwords\"."
                        ),
                        cx,
                    )
                } else {
                    dialog::field(t!("Password"), password)
                }
            }))
            // The server of an account that signs in on a page is the
            // provider's; another server would be another kind of account.
            .children((!(editing && signs_in)).then(|| {
                dialog::field(t!("IMAP server"), Input::new(&self.host).disabled(busy))
            }))
            .children(
                oauth::is_microsoft(&self.host.read(cx).value())
                    .then(|| dialog::hint(t!("Microsoft 365 and Outlook.com mailboxes cannot be added yet. Microsoft accepts only its own sign-in there, which is planned for a later version of ImapBro."), cx)),
            )
            .children((!(editing && signs_in)).then(|| {
                dialog::field(
                    t!("Connection security"),
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .child(security)
                        .child(div().text_sm().text_color(muted).child(t!("Port")))
                        .child(
                            div()
                                .w(px(80.))
                                .spot("port")
                                .child(Input::new(&self.port).disabled(busy)),
                        ),
                )
            }))
            .child(dialog::field(
                t!("Account name"),
                Input::new(&self.name).disabled(busy),
            ))
            .child(dialog::hint(
                if editing && signs_in {
                    t!(
                        "The changes are saved only after a login has worked. Sign in again if \
                         Google no longer accepts the saved sign-in."
                    )
                } else if signs_in {
                    t!(
                        "You sign in on Google's page in your browser; ImapBro never sees the \
                         password. What it keeps, in the system's credential store, is a \
                         permission that you can withdraw in your Google account at any time. \
                         After the sign-in you choose the folders to archive; the account is \
                         added only then."
                    )
                } else if editing {
                    t!(
                        "Leave the password empty to keep the saved one. The changes are saved \
                         only after a login with them has worked."
                    )
                } else {
                    t!(
                        "The password is stored in the system's credential store, not in the \
                         archive. After a successful login you choose the folders to archive; \
                         the account is added only then."
                    )
                },
                cx,
            ));

        if let Some(fingerprint) = self.untrusted {
            form = form.child(
                div()
                    .p_3()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .rounded(px(8.))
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
                    .child(dialog::hint(
                        t!(
                            "SHA-256 fingerprint: {fingerprint}",
                            fingerprint = fingerprint
                        ),
                        cx,
                    )),
            );
        }
        form = form.children(self.render_state(cx));
        if let Some(url) = self.sign_in_url.clone() {
            driver::say("sign-in-url", &url);
            form = form.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(dialog::hint(
                        t!("If the browser did not open, open the sign-in page yourself:"),
                        cx,
                    ))
                    .child(
                        dialog::helper("sign-in-copy", t!("Copy the link")).on_click(cx.listener(
                            move |this, _, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(url.clone()));
                                this.note = None;
                                cx.notify();
                            },
                        )),
                    ),
            );
        }
        form.into_any_element()
    }
}

impl Render for AccountsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let busy = self.busy.is_some();

        let mut accounts = div()
            .id("account-list")
            .size_full()
            .flex()
            .flex_col()
            .gap_1();
        for account in &self.accounts {
            let id = account.id;
            let mut row = div()
                .id(SharedString::from(format!("account-{id}")))
                .spot(format!("account:{}", account.name))
                .p_2()
                .flex()
                .items_center()
                .gap_2()
                .rounded(px(8.))
                .cursor_pointer()
                .child(avatar::account(&account.name, &account.username, 28.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .truncate()
                                .font_weight(FontWeight::MEDIUM)
                                .child(account.name.clone()),
                        )
                        .child(div().truncate().text_xs().text_color(muted).child(
                            if account.is_local() {
                                t!("Imported mail").to_owned()
                            } else {
                                account.username.clone()
                            },
                        )),
                )
                .children(account.mailcow.as_ref().map(|_| {
                    // Added with the key of a mailcow server.
                    driver::say("account-from-mailcow", &account.username);
                    div()
                        .flex_none()
                        .child(Icon::new(IconName::Server).small().text_color(muted))
                }))
                .on_click(cx.listener(move |this, _, _, cx| this.select_account(id, cx)));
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
                    .p_2()
                    .text_sm()
                    .text_color(muted)
                    .child(t!("The archive has no accounts yet.")),
            );
        }

        let shown = match self.pane {
            Pane::Account(id) => self.accounts.iter().find(|account| account.id == id),
            _ => None,
        };
        let pane = match self.pane {
            Pane::Account(_) => match shown {
                Some(account) => self.render_account(account, cx),
                None => div().into_any_element(),
            },
            Pane::Form => self.render_form(cx),
            Pane::NewFolders => self.render_new_folders(cx),
        };
        let adding = matches!(self.pane, Pane::Form | Pane::NewFolders) && self.editing.is_none();

        let panes =
            div()
                .size_full()
                .flex()
                .child(
                    div()
                        .w(px(260.))
                        .flex_none()
                        .p_2()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .text_sm()
                        .border_r_1()
                        .border_color(dialog::edge(cx))
                        .bg(cx.theme().secondary.opacity(0.45))
                        .child(
                            div()
                                .flex_1()
                                .min_h_0()
                                .child(accounts.overflow_y_scrollbar()),
                        )
                        // The usual way is the button; the arrow beside it drops
                        // down the other ways of adding accounts.
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .child(
                                    div().flex_1().min_w_0().flex().flex_col().child(
                                        driver::named(
                                            "account-new",
                                            Button::new("account-new")
                                                .outline()
                                                .icon(Icon::new(IconName::Plus))
                                                .label(t!("Add account"))
                                                .disabled(busy || adding)
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.show_form(window, cx)
                                                })),
                                        ),
                                    ),
                                )
                                .child(
                                    div().flex_none().child(driver::named(
                                        "account-more",
                                        Button::new("account-more")
                                            .outline()
                                            .icon(Icon::new(IconName::ChevronDown))
                                            .tooltip(t!("Other ways to add accounts"))
                                            .disabled(busy)
                                            .dropdown_menu({
                                                let view = cx.entity().downgrade();
                                                move |menu, _, _| {
                                                    let view = view.clone();
                                                    menu.item(
                                                        PopupMenuItem::new(t!(
                                                            "From a mailcow server…"
                                                        ))
                                                        .icon(Icon::new(IconName::Server))
                                                        .on_click(move |_, _, cx| {
                                                            view.update(cx, |_, cx| {
                                                                cx.emit(AccountsEvent::Mailcow)
                                                            })
                                                            .ok();
                                                        }),
                                                    )
                                                }
                                            }),
                                    )),
                                ),
                        ),
                )
                .child(div().flex_1().min_w_0().p(px(dialog::PADDING)).child(pane));

        let mut frame = dialog::frame("accounts", Width::L, IconName::Users, t!("Accounts"))
            .on_close(cx.listener(|_, _, _, cx| cx.emit(AccountsEvent::Closed)))
            .close_disabled(busy)
            .height(600.)
            .panes(panes);
        // The footer belongs to what the right pane shows.
        match self.pane {
            Pane::Account(_) if shown.is_some_and(|account| !account.is_local()) => {
                frame = frame
                    .note(t!(
                        "A folder without a tick is no longer downloaded; messages already \
                         archived from it stay in the archive."
                    ))
                    .action(driver::named(
                        "save-folders",
                        Button::new("save-folders")
                            .primary()
                            .icon(Icon::new(IconName::Check))
                            .label(t!("Save"))
                            .disabled(busy || !self.unsaved())
                            .on_click(cx.listener(|this, _, _, cx| this.save(cx))),
                    ));
            }
            Pane::Account(_) => {}
            Pane::Form if self.signing_in.is_some() => {
                // The one thing left to do while the browser has the user.
                let cancel = self.signing_in.clone();
                frame = frame.action(driver::named(
                    "sign-in-cancel",
                    Button::new("sign-in-cancel")
                        .outline()
                        .icon(Icon::new(IconName::X))
                        .label(t!("Cancel the sign-in"))
                        .on_click(cx.listener(move |_, _, _, _| {
                            if let Some(cancel) = &cancel {
                                cancel.store(true, Ordering::Relaxed);
                            }
                        })),
                ));
            }
            Pane::Form => {
                let editing = self.editing.is_some();
                let go = match (self.untrusted.is_some(), editing) {
                    (true, false) => t!("Trust the certificate and continue"),
                    (false, false) if self.signs_in(cx) => t!("Sign in with Google and continue"),
                    (false, false) => t!("Check the login and continue"),
                    (true, true) => t!("Trust the certificate and save"),
                    (false, true) => t!("Check the login and save"),
                };
                if let Some(id) = self.editing {
                    frame = frame.action(driver::named(
                        "edit-cancel",
                        Button::new("edit-cancel")
                            .outline()
                            .icon(Icon::new(IconName::X))
                            .label(t!("Cancel"))
                            .disabled(busy)
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.select_account(id, cx)),
                            ),
                    ));
                }
                frame = frame.action(driver::named(
                    "account-check",
                    Button::new("account-check")
                        .primary()
                        .icon(Icon::new(IconName::ArrowRight))
                        .label(go)
                        .disabled(busy)
                        .on_click(cx.listener(|this, _, _, cx| this.go(cx))),
                ));
            }
            Pane::NewFolders => {
                frame = frame
                    .action(driver::named(
                        "account-back",
                        Button::new("account-back")
                            .outline()
                            .icon(Icon::new(IconName::ArrowLeft))
                            .label(t!("Back"))
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.pane = Pane::Form;
                                this.checked = None;
                                cx.notify();
                            })),
                    ))
                    .action(driver::named(
                        "account-add",
                        Button::new("account-add")
                            .primary()
                            .icon(Icon::new(IconName::Check))
                            .label(t!("Add account"))
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, _, cx| this.add(cx))),
                    ));
            }
        }

        // The question about removing an account stands over the screen.
        div()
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
    use super::{Security, ServerFolder, account_from, guess_host, server_tree};

    #[test]
    fn the_server_is_guessed_from_a_whole_address_only() {
        assert_eq!(
            guess_host("ana@primjer.hr").as_deref(),
            Some("mail.primjer.hr")
        );
        assert_eq!(guess_host(" ana@primjer.hr "), guess_host("ana@primjer.hr"));
        assert_eq!(
            guess_host("Ana@Gmail.com").as_deref(),
            Some("imap.gmail.com")
        );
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

//! The restore screen: choose what goes where, look at the plan, run it.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use chrono::{NaiveDate, NaiveDateTime, NaiveTime};
use futures::StreamExt as _;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::progress::Progress;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, Sizable as _};
use gpui_kit::*;
use imapbro_core::archive::{Account, Scope};
use imapbro_core::restore::Request;

use crate::dialog::{self, Width};
use crate::driver::{self, Spot as _};
use crate::folders::FolderNode;
use crate::i18n::t;
use crate::jobs::{self, JobUpdate, PlanRow};
use crate::{account_label, avatar, readable_size};

pub enum RestoreEvent {
    /// The user is done with the screen.
    Closed,
    /// A restore ran, so the archive has new entries in its restore log.
    Restored,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScopeChoice {
    Current,
    Everything,
    At,
}

pub struct RestoreView {
    dir: PathBuf,
    accounts: Vec<Account>,
    /// The folders of each account, by account id.
    folders: HashMap<i64, Vec<FolderNode>>,
    source: i64,
    /// `None` while the archive has no account with a server.
    destination: Option<i64>,
    /// The folders of the source account to restore, by stored name.
    chosen: BTreeSet<String>,
    scope: ScopeChoice,
    /// The date for [`ScopeChoice::At`].
    at: Entity<InputState>,
    /// Destination folder to restore below, if not empty.
    into: Entity<InputState>,
    plan: Option<Vec<PlanRow>>,
    /// The destination of each row of `plan`, for the user to change.
    destinations: Vec<DestinationField>,
    /// Destinations the user typed, by the source folder's shown name. They
    /// outlive the plan, which most changes to the form throw away.
    mapped: BTreeMap<String, String>,
    /// What `mapped` was when the shown plan was asked for.
    planned_with: BTreeMap<String, String>,
    status: Option<SharedString>,
    problems: Vec<SharedString>,
    working: bool,
    /// The job under way is a restore, not only a plan.
    executing: bool,
    /// How far the restore is: the row of the plan it is on, and how many
    /// of that row's messages are at the destination.
    progress: Option<(usize, u64)>,
    /// Set to stop the restore after the message under way.
    cancel: Arc<AtomicBool>,
    /// Whether the last job was a real restore that has finished.
    restored: bool,
    _job: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<RestoreEvent> for RestoreView {}

/// The field a plan row's destination is edited in.
struct DestinationField {
    /// The source folder as the plan shows it.
    source: String,
    /// The destination the plan chose by itself; `None` if the plan was made
    /// with the user's own destination for this folder, so the usual one is
    /// not known.
    proposed: Option<String>,
    input: Entity<InputState>,
    _subscription: Subscription,
}

/// The destination the user wants for a folder, given what its field holds:
/// none for an empty field or for the plan's own proposal left as it was.
fn typed_destination(proposed: Option<&str>, typed: &str) -> Option<String> {
    let typed = typed.trim();
    if typed.is_empty() || proposed == Some(typed) {
        None
    } else {
        Some(typed.to_owned())
    }
}

/// Reads `31.12.2026.`, `31.12.2026. 14:30` or the same with `2026-12-31`, as
/// local time. A date alone means the end of that day.
fn parse_local_time(text: &str) -> Option<i64> {
    let text = text.trim();
    let (date_text, time_text) = match text.split_once(' ') {
        Some((date, time)) => (date.trim(), Some(time.trim())),
        None => (text, None),
    };
    let date = crate::when::typed_date_formats()
        .iter()
        .find_map(|format| NaiveDate::parse_from_str(date_text, format).ok())?;
    let time = match time_text {
        Some(time) => NaiveTime::parse_from_str(time, "%H:%M").ok()?,
        None => NaiveTime::from_hms_opt(23, 59, 59)?,
    };
    crate::when::from_wall(NaiveDateTime::new(date, time))
}

/// The folders restored unless the user changes the selection: all but the
/// ones for spam and deleted mail.
fn default_choice(folders: &[FolderNode]) -> BTreeSet<String> {
    folders
        .iter()
        .filter(|folder| folder.id.is_some() && !folder.role.off_by_default())
        .map(|folder| folder.path.clone())
        .collect()
}

/// Where mail from `source` goes unless the user says otherwise: back where it
/// came from, or, for a local account, which has no server, to the first
/// account that has one.
fn default_destination(accounts: &[Account], source: i64) -> Option<i64> {
    let on_a_server = |account: &&Account| !account.is_local();
    accounts
        .iter()
        .filter(on_a_server)
        .find(|account| account.id == source)
        .or_else(|| accounts.iter().find(on_a_server))
        .map(|account| account.id)
}

impl RestoreView {
    /// `folder` is the stored name of a folder of `account` to start with as
    /// the only one chosen.
    pub fn new(
        dir: PathBuf,
        accounts: Vec<Account>,
        folders: HashMap<i64, Vec<FolderNode>>,
        account: Option<i64>,
        folder: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let source = account
            .or_else(|| accounts.first().map(|account| account.id))
            .unwrap_or_default();
        let at = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t!("e.g. 2026-10-31 or 2026-10-31 14:30"))
        });
        let into = cx.new(|cx| InputState::new(window, cx).placeholder(t!("e.g. Restored")));
        // Any change to what is asked for makes a shown plan stale.
        let forget_plan = |this: &mut Self,
                           _: &Entity<InputState>,
                           event: &InputEvent,
                           _: &mut Window,
                           cx: &mut Context<Self>| {
            if matches!(event, InputEvent::Change) {
                this.changed(cx);
            }
        };
        let subscriptions = vec![
            cx.subscribe_in(&at, window, forget_plan),
            cx.subscribe_in(&into, window, forget_plan),
        ];
        let chosen = match folder {
            Some(only) => BTreeSet::from([only]),
            None => default_choice(folders.get(&source).map_or(&[], Vec::as_slice)),
        };
        let destination = default_destination(&accounts, source);
        Self {
            dir,
            accounts,
            folders,
            source,
            destination,
            chosen,
            scope: ScopeChoice::Current,
            at,
            into,
            plan: None,
            destinations: Vec::new(),
            mapped: BTreeMap::new(),
            planned_with: BTreeMap::new(),
            status: None,
            problems: Vec::new(),
            working: false,
            executing: false,
            progress: None,
            cancel: Arc::new(AtomicBool::new(false)),
            restored: false,
            _job: None,
            _subscriptions: subscriptions,
        }
    }

    fn source_folders(&self) -> &[FolderNode] {
        self.folders.get(&self.source).map_or(&[], Vec::as_slice)
    }

    /// The typed destinations stay in `mapped` for the next plan.
    fn forget_plan(&mut self) {
        self.plan = None;
        self.destinations.clear();
    }

    /// Whether a destination was changed after the shown plan was made, so
    /// that the plan no longer says what a restore would do.
    fn plan_is_stale(&self) -> bool {
        self.mapped != self.planned_with
    }

    /// Shows a plan, with a field for each row's destination.
    fn show_plan(&mut self, rows: Vec<PlanRow>, window: &mut Window, cx: &mut Context<Self>) {
        self.destinations = rows
            .iter()
            .map(|row| {
                let input = cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder(t!("proposed folder"))
                        .default_value(row.destination.clone())
                });
                let subscription = cx.subscribe_in(&input, window, Self::destination_edited);
                DestinationField {
                    source: row.source.clone(),
                    proposed: (!self.mapped.contains_key(&row.source))
                        .then(|| row.destination.clone()),
                    input,
                    _subscription: subscription,
                }
            })
            .collect();
        self.plan = Some(rows);
    }

    fn destination_edited(
        &mut self,
        input: &Entity<InputState>,
        event: &InputEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !matches!(event, InputEvent::Change) || self.working {
            return;
        }
        let Some(field) = self.destinations.iter().find(|field| field.input == *input) else {
            return;
        };
        let wanted = typed_destination(field.proposed.as_deref(), &input.read(cx).value());
        if self.mapped.get(&field.source) == wanted.as_ref() {
            return;
        }
        let source = field.source.clone();
        match wanted {
            Some(destination) => self.mapped.insert(source, destination),
            None => self.mapped.remove(&source),
        };
        self.restored = false;
        cx.notify();
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        self.forget_plan();
        self.restored = false;
        if !self.working {
            self.status = None;
            self.problems.clear();
        }
        cx.notify();
    }

    fn set_source(&mut self, account: i64) {
        if self.source != account {
            self.source = account;
            // Mail usually goes back where it came from; the user can still
            // pick another destination afterwards.
            self.destination = default_destination(&self.accounts, account);
            self.chosen = default_choice(self.source_folders());
            // Other folders: what was typed for the old ones means nothing.
            self.mapped.clear();
        }
    }

    fn set_destination(&mut self, account: i64) {
        if self.destination != Some(account) {
            self.destination = Some(account);
            // Another server may name and nest its folders differently.
            self.mapped.clear();
        }
    }

    fn request(&self, cx: &App) -> Result<Request, String> {
        let destination = self.destination.ok_or(t!(
            "The archive has no account on a mail server to restore to. Add one on the \
             accounts screen."
        ))?;
        let scope = match self.scope {
            ScopeChoice::Current => Scope::Current,
            ScopeChoice::Everything => Scope::Everything,
            ScopeChoice::At => {
                let text = self.at.read(cx).value().to_string();
                Scope::At(
                    parse_local_time(&text)
                        .ok_or(t!("Enter a date, e.g. 2026-10-31 or 2026-10-31 14:30"))?,
                )
            }
        };
        // In the order the folders are listed, not the order of clicking.
        let folders: Vec<String> = self
            .source_folders()
            .iter()
            .filter(|folder| folder.id.is_some() && self.chosen.contains(&folder.path))
            .map(|folder| folder.path.clone())
            .collect();
        if folders.is_empty() {
            return Err(t!("Choose at least one folder to restore.").to_owned());
        }
        let into = self.into.read(cx).value().trim().to_owned();
        Ok(Request {
            source_account: self.source,
            destination_account: destination,
            folders,
            scope,
            into: (!into.is_empty()).then_some(into),
            mappings: self
                .mapped
                .iter()
                .map(|(source, destination)| (source.clone(), destination.clone()))
                .collect(),
        })
    }

    /// Works out the plan, and with `execute` carries it out.
    fn start(&mut self, execute: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.working {
            return;
        }
        let request = match self.request(cx) {
            Ok(request) => request,
            Err(problem) => {
                self.status = None;
                self.problems = vec![problem.into()];
                cx.notify();
                return;
            }
        };
        self.working = true;
        if self.plan_is_stale() {
            // Should the new plan fail, the old one must not pass for it.
            self.forget_plan();
        }
        self.planned_with = self.mapped.clone();
        self.restored = false;
        self.problems.clear();
        self.status = Some(t!("Preparing…").into());
        self.executing = execute;
        self.progress = None;
        self.cancel = Arc::new(AtomicBool::new(false));
        let mut updates =
            jobs::spawn_restore(self.dir.clone(), request, execute, self.cancel.clone());
        self._job = Some(cx.spawn_in(window, async move |this, cx| {
            while let Some(update) = updates.next().await {
                let delivered = this.update_in(cx, |this, window, cx| {
                    match update {
                        JobUpdate::Status(status) => this.status = Some(status.into()),
                        JobUpdate::Problem(problem) => this.problems.push(problem.into()),
                        JobUpdate::Plan(rows) => this.show_plan(rows, window, cx),
                        JobUpdate::Sync(_) => {}
                        JobUpdate::Restore { folder, restored } => {
                            this.progress = Some((folder, restored))
                        }
                        JobUpdate::Finished(summary) => {
                            this.working = false;
                            this.executing = false;
                            this.progress = None;
                            this.status = Some(summary.into());
                            if execute {
                                this.restored = true;
                                // What was planned is on the server now.
                                this.forget_plan();
                                cx.emit(RestoreEvent::Restored);
                            }
                        }
                    }
                    cx.notify();
                });
                if delivered.is_err() {
                    break;
                }
            }
        }));
        cx.notify();
    }

    /// Asks the restore under way to stop after the message it is on.
    fn stop(&mut self, cx: &mut Context<Self>) {
        if self.working && self.executing {
            self.cancel.store(true, Ordering::Relaxed);
            cx.notify();
        }
    }

    /// How far the restore under way is: a bar for all of it, and the
    /// folder it is on. Nothing while it still connects and plans.
    fn render_progress(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !(self.working && self.executing) {
            return None;
        }
        let (rows, (row, in_row)) = (self.plan.as_ref()?, self.progress?);
        let total: u64 = rows.iter().map(|row| row.to_restore).sum();
        let before: u64 = rows.iter().take(row).map(|row| row.to_restore).sum();
        let done = (before + in_row).min(total);
        let percent = if total == 0 {
            100.
        } else {
            done as f32 * 100. / total as f32
        };
        let stopping = self.cancel.load(Ordering::Relaxed);
        driver::say("restore-progress", format!("{done}|{total}"));
        let folder = rows.get(row).map(|row| {
            t!(
                "{folder}: {restored} of {total}",
                folder = row.destination,
                restored = in_row,
                total = row.to_restore
            )
        });
        Some(
            dialog::group(cx)
                .p_4()
                .gap_2()
                .border_color(cx.theme().green.opacity(0.6))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(Spinner::new().small())
                        .child(
                            div()
                                .flex_1()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(if stopping {
                                    t!("Stopping after the message under way…").to_owned()
                                } else {
                                    t!("Restoring: {done} of {total}", done = done, total = total)
                                }),
                        )
                        .child(
                            div()
                                .flex_none()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child(format!("{percent:.0} %")),
                        ),
                )
                .child(
                    Progress::new("restore-progress")
                        .color(cx.theme().green)
                        .value(percent),
                )
                .children(folder.map(|folder| dialog::hint(folder, cx)))
                .into_any_element(),
        )
    }

    /// A row of a tree: something to click, indented by its depth.
    fn tree_row(
        &self,
        id: impl Into<ElementId>,
        depth: usize,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        div()
            .id(id)
            .flex()
            .items_center()
            .gap_2()
            .h(px(30.))
            .pl(px(10. + 20. * depth as f32))
            .pr_3()
            .rounded(px(6.))
            .hover(|style| style.bg(cx.theme().secondary))
    }

    /// The accounts with a mark on the chosen one. As sources (`with_folders`)
    /// all of them are listed, the chosen one with its folders below it; as
    /// destinations only those with a server, since nothing can be restored
    /// into a local account.
    fn render_accounts(
        &self,
        prefix: &'static str,
        chosen: Option<i64>,
        set: fn(&mut Self, i64),
        with_folders: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let muted = cx.theme().muted_foreground;
        let accent = cx.theme().primary;
        let mut list = div()
            .flex()
            .flex_col()
            .p_1()
            .border_1()
            .border_color(dialog::edge(cx))
            .rounded(px(8.))
            .text_sm();
        for account in &self.accounts {
            if !with_folders && account.is_local() {
                continue;
            }
            let id = account.id;
            let is_chosen = Some(id) == chosen;
            let mark = div()
                .flex_none()
                .size(px(16.))
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .border_1()
                .border_color(if is_chosen {
                    accent
                } else {
                    muted.opacity(0.6)
                })
                .children(is_chosen.then(|| div().size(px(8.)).rounded_full().bg(accent)));
            let mut name = div().flex_1().truncate().child(account_label(account));
            if is_chosen {
                name = name.font_weight(FontWeight::MEDIUM);
            }
            if is_chosen {
                driver::say(prefix, &account.name);
            }
            let mut row = self
                .tree_row(SharedString::from(format!("{prefix}-{id}")), 0, cx)
                .spot(format!("{prefix}:{}", account.name))
                .child(mark)
                .child(avatar::account(&account.name, &account.username, 20.))
                .child(name);
            if !self.working {
                row = row
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        set(this, id);
                        this.changed(cx);
                    }));
            }
            list = list.child(row);
            if with_folders && is_chosen {
                list = list.children(self.render_folder_rows(cx));
            }
        }
        list
    }

    /// The source account's folders as a tree with a tick box each.
    fn render_folder_rows(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let muted = cx.theme().muted_foreground;
        let folders = self.source_folders();
        if folders.is_empty() {
            return vec![
                div()
                    .pl(px(48.))
                    .py_1()
                    .text_color(muted)
                    .child(t!("Nothing has been archived from this account yet."))
                    .into_any_element(),
            ];
        }
        folders
            .iter()
            .enumerate()
            .map(|(index, folder)| {
                let mut row = self.tree_row(
                    SharedString::from(format!("folder-row-{index}")),
                    folder.depth + 1,
                    cx,
                );
                if folder.id.is_some() {
                    let path = folder.path.clone();
                    driver::say(
                        "restore-folder",
                        format!(
                            "{index}|{}|{}",
                            folder.name,
                            if self.chosen.contains(&folder.path) {
                                "ticked"
                            } else {
                                ""
                            }
                        ),
                    );
                    row = row.child(driver::named(
                        format!("restore-tick:{index}"),
                        Checkbox::new(SharedString::from(format!("folder-{index}")))
                            .checked(self.chosen.contains(&folder.path))
                            .disabled(self.working)
                            .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                                if *checked {
                                    this.chosen.insert(path.clone());
                                } else {
                                    this.chosen.remove(&path);
                                }
                                this.changed(cx);
                            })),
                    ));
                } else {
                    // A level that only groups folders has nothing to tick.
                    row = row.child(div().w(px(16.)).flex_none());
                }
                row = row
                    .child(Icon::new(folder.role.icon()).small())
                    .child(div().flex_1().truncate().child(folder.name.clone()));
                if folder.id.is_some() {
                    row = row.child(div().flex_none().child(folder.messages.to_string()));
                }
                row.into_any_element()
            })
            .collect()
    }

    /// The title of the folder tree: how many are chosen, and all or none.
    fn render_folder_tools(&self, cx: &mut Context<Self>) -> Div {
        let folders = self.source_folders();
        let all: BTreeSet<String> = folders
            .iter()
            .filter(|folder| folder.id.is_some())
            .map(|folder| folder.path.clone())
            .collect();
        let total = all.len();
        div()
            .flex()
            .items_center()
            .gap_2()
            .child(dialog::section_title(t!("What is restored")))
            .child(
                div()
                    .flex_1()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(t!(
                        "folders: {chosen} of {total}",
                        chosen = self.chosen.len(),
                        total = total
                    )),
            )
            .child(
                dialog::helper("folders-all", t!("Select all"))
                    .disabled(self.working)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.chosen = all.clone();
                        this.changed(cx);
                    })),
            )
            .child(
                dialog::helper("folders-none", t!("Clear all"))
                    .disabled(self.working)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.chosen.clear();
                        this.changed(cx);
                    })),
            )
    }

    /// How many messages a fresh plan would restore, and their size; `None`
    /// while there is no plan to run.
    fn runnable(&self) -> Option<(u64, u64)> {
        let rows = self.plan.as_ref()?;
        let total: u64 = rows.iter().map(|row| row.to_restore).sum();
        let bytes: u64 = rows.iter().map(|row| row.bytes).sum();
        (!self.plan_is_stale() && total > 0).then_some((total, bytes))
    }

    fn render_plan(&self, rows: &[PlanRow], cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        let total: u64 = rows.iter().map(|row| row.to_restore).sum();
        let mut table = div()
            .flex()
            .flex_col()
            .border_1()
            .border_color(dialog::edge(cx))
            .rounded(px(8.))
            .text_sm();
        if rows.is_empty() {
            table = table.child(
                div()
                    .p_3()
                    .text_color(muted)
                    .child(t!("The archive has no messages for this selection.")),
            );
        }
        for (index, row) in rows.iter().enumerate() {
            let mut destination = div().flex_1().min_w_0().flex().items_center().gap_2();
            destination = match self.destinations.get(index) {
                Some(field) => destination.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .spot(format!("restore-to:{index}"))
                        .child(Input::new(&field.input).disabled(self.working)),
                ),
                None => destination.child(row.destination.clone()),
            };
            if row.new_folder {
                destination = destination.child(
                    div()
                        .flex_none()
                        .text_xs()
                        .text_color(muted)
                        .child(t!("new folder")),
                );
            }
            let line = div()
                .flex()
                .items_center()
                .gap_3()
                .px_3()
                .py_1()
                .child(
                    div()
                        .w(px(190.))
                        .flex_none()
                        .truncate()
                        .child(row.source.clone()),
                )
                .child(div().flex_none().text_color(muted).child("→"))
                .child(destination)
                .child(div().w(px(210.)).flex_none().child(t!(
                    "to restore: {count} ({size})",
                    count = row.to_restore,
                    size = readable_size(row.bytes)
                )))
                .child(
                    div()
                        .w(px(140.))
                        .flex_none()
                        .text_color(muted)
                        .child(t!("already there: {count}", count = row.already_there)),
                );
            table = table.child(if index == 0 {
                line
            } else {
                line.border_t_1().border_color(dialog::edge(cx))
            });
        }
        let mut block = dialog::section(t!("Plan"));
        if self.plan_is_stale() {
            block = block.child(div().text_sm().text_color(cx.theme().red).child(t!(
                "A destination folder was changed. Prepare the plan again to see and run the restore."
            )));
        } else if total == 0 && !rows.is_empty() {
            block = block.child(div().text_sm().text_color(muted).child(t!(
                "Everything is already at the destination; there is nothing to restore."
            )));
        }
        if !rows.is_empty() {
            block = block.child(dialog::hint(
                t!(
                    "A destination folder can be changed: type its full name as the server writes it, e.g. Archive/2026. Then prepare the plan again. An empty field brings back the proposed folder."
                ),
                cx,
            ));
        }
        block.child(table)
    }
}

impl Render for RestoreView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if cfg!(feature = "test-driver") {
            driver::say("restore-working", if self.working { "yes" } else { "no" });
            if let Some(status) = &self.status {
                driver::say("restore-status", status);
            }
            for problem in &self.problems {
                driver::say("restore-problem", problem);
            }
            for row in self.plan.iter().flatten() {
                driver::say("restore-plan", format!("{row:?}"));
            }
        }
        let muted = cx.theme().muted_foreground;

        let what = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_2()
            .child(self.render_folder_tools(cx))
            .child(self.render_accounts("source", Some(self.source), Self::set_source, true, cx))
            .child(dialog::hint(
                t!("Junk and trash are not selected until you tick them yourself."),
                cx,
            ));

        let scope =
            |id: &'static str, value: ScopeChoice, title: &'static str, text: &'static str| {
                dialog::radio_card(id, title, text, self.scope == value, cx).on_click(cx.listener(
                    move |this, _, _, cx| {
                        if !this.working {
                            this.scope = value;
                            this.changed(cx);
                        }
                    },
                ))
            };
        let mut scopes = dialog::section(t!("What to restore"))
            .child(scope(
                "scope-current",
                ScopeChoice::Current,
                t!("State when last archived"),
                t!("Only the messages that were on the server when mail was last archived."),
            ))
            .child(scope(
                "scope-everything",
                ScopeChoice::Everything,
                t!("Everything, including mail deleted on the server"),
                t!("Also the messages that have since been deleted on the server."),
            ))
            .child(scope(
                "scope-at",
                ScopeChoice::At,
                t!("State on a date…"),
                t!("The messages that were on the server at the end of the chosen day."),
            ));
        if self.scope == ScopeChoice::At {
            scopes = scopes.child(div().spot("restore-at").child(Input::new(&self.at)));
        }

        let wher = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(20.))
            .child(dialog::section(t!("To account")).child(
                if self.accounts.iter().any(|account| !account.is_local()) {
                    self.render_accounts(
                        "destination",
                        self.destination,
                        Self::set_destination,
                        false,
                        cx,
                    )
                } else {
                    div().text_sm().text_color(cx.theme().red).child(t!(
                        "The archive has no account on a mail server to restore to. Add one on the \
                         accounts screen."
                    ))
                },
            ))
            .child(scopes)
            .child(
                dialog::section(t!("Restore into a subfolder (optional)"))
                    .child(div().spot("restore-into").child(Input::new(&self.into)))
                    .child(dialog::hint(
                        t!(
                            "Leave empty to restore into the original folders. A folder entered here receives all restored folders as subfolders."
                        ),
                        cx,
                    )),
            );

        let mut body = dialog::sections().child(
            div()
                .flex()
                .items_start()
                .gap(px(24.))
                .child(what)
                .child(wher),
        );
        let progress = self.render_progress(cx);
        let shows_progress = progress.is_some();
        body = body.children(progress);
        if (self.status.is_some() && !shows_progress) || !self.problems.is_empty() {
            let mut state = div().flex().flex_col().gap_1().text_sm();
            if let Some(status) = self.status.as_ref().filter(|_| !shows_progress) {
                state = state.child(if self.restored && !self.working {
                    // How a restore ended is the thing to read now.
                    dialog::group(cx)
                        .p_3()
                        .flex_row()
                        .items_start()
                        .gap_2()
                        .child(
                            div().flex_none().pt(px(2.)).child(
                                Icon::new(IconName::CircleCheck)
                                    .small()
                                    .text_color(cx.theme().green),
                            ),
                        )
                        .child(div().flex_1().child(status.clone()))
                } else {
                    div().text_color(muted).child(status.clone())
                });
            }
            for problem in &self.problems {
                state = state.child(div().text_color(cx.theme().red).child(problem.clone()));
            }
            body = body.child(state);
        }
        if let Some(rows) = self.plan.clone() {
            body = body.child(self.render_plan(&rows, cx));
        }

        let runnable = self.runnable();
        let plan = Button::new("plan")
            .icon(Icon::new(IconName::ListChecks))
            .label(t!("Prepare plan"))
            .disabled(self.working)
            .on_click(cx.listener(|this, _, window, cx| this.start(false, window, cx)));
        let mut frame = dialog::frame(
            "restore-overlay",
            Width::L,
            assets::IconName::Undo2,
            t!("Restore mail to the server"),
        )
        .on_close(cx.listener(|_, _, _, cx| cx.emit(RestoreEvent::Closed)))
        .close_disabled(self.working)
        .body(body)
        .note(t!(
            "Messages already at the destination are skipped, so a restore can be repeated."
        ));
        // A restore under way has one thing to offer: stopping it.
        if self.working && self.executing {
            let stopping = self.cancel.load(Ordering::Relaxed);
            return frame.action(driver::named(
                "restore-stop",
                Button::new("restore-stop")
                    .outline()
                    .icon(Icon::new(IconName::Square))
                    .label(if stopping {
                        t!("Stopping…")
                    } else {
                        t!("Stop")
                    })
                    .disabled(stopping)
                    .on_click(cx.listener(|this, _, _, cx| this.stop(cx))),
            ));
        }
        frame = frame.action(driver::named(
            "close",
            Button::new("close")
                .outline()
                .icon(Icon::new(IconName::X))
                .label(if self.restored {
                    t!("Close")
                } else {
                    t!("Cancel")
                })
                .disabled(self.working)
                .on_click(cx.listener(|_, _, _, cx| cx.emit(RestoreEvent::Closed))),
        ));
        // Once there is a plan to run, running it is the main thing to do.
        frame = match runnable {
            Some((total, bytes)) => {
                frame
                    .action(driver::named("plan", plan.outline()))
                    .action(driver::named(
                        "run",
                        Button::new("run")
                            .primary()
                            .icon(Icon::new(IconName::Undo2))
                            .label(t!(
                                "Restore {total} messages ({size})",
                                total = total,
                                size = readable_size(bytes)
                            ))
                            .disabled(self.working)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.start(true, window, cx)),
                            ),
                    ))
            }
            None => frame.action(driver::named("plan", plan.primary())),
        };
        frame
    }
}

#[cfg(test)]
mod tests {
    // Not `super::*`: that would bring in GPUI's own `test` attribute.
    use imapbro_core::archive::{Account, AuthKind, Security};

    use super::{default_choice, default_destination, parse_local_time, typed_destination};

    #[test]
    fn mail_is_never_sent_back_to_a_local_account() {
        let account = |id, auth| Account {
            id,
            name: format!("account {id}"),
            host: String::new(),
            port: 0,
            username: String::new(),
            security: Security::Tls,
            auth,
            created_at: 0,
            certificate_pin: None,
            mailcow: None,
        };
        let accounts = [
            account(1, AuthKind::Local),
            account(2, AuthKind::Password),
            account(3, AuthKind::Password),
        ];
        // Mail goes back where it came from, if that is a server.
        assert_eq!(default_destination(&accounts, 3), Some(3));
        assert_eq!(default_destination(&accounts, 1), Some(2));
        assert_eq!(default_destination(&accounts[..1], 1), None);
        assert_eq!(default_destination(&[], 0), None);
    }
    use crate::folders::{FolderInfo, arrange};
    use chrono::{Local, TimeZone};

    #[test]
    fn dates_are_read_in_the_local_and_the_iso_form() {
        let local = |y, m, d, h, min, s| {
            Local
                .with_ymd_and_hms(y, m, d, h, min, s)
                .unwrap()
                .timestamp()
        };
        assert_eq!(
            parse_local_time("31.10.2026."),
            Some(local(2026, 10, 31, 23, 59, 59))
        );
        assert_eq!(
            parse_local_time(" 31.10.2026 "),
            Some(local(2026, 10, 31, 23, 59, 59))
        );
        assert_eq!(
            parse_local_time("2026-10-31"),
            Some(local(2026, 10, 31, 23, 59, 59))
        );
        assert_eq!(
            parse_local_time("31.10.2026. 14:30"),
            Some(local(2026, 10, 31, 14, 30, 0))
        );
        assert_eq!(parse_local_time("jučer"), None);
        assert_eq!(parse_local_time("31.13.2026."), None);
        assert_eq!(parse_local_time(""), None);
    }

    #[test]
    fn a_destination_is_a_mapping_only_if_it_differs_from_the_proposal() {
        // Left alone, or typed back to what was proposed.
        assert_eq!(typed_destination(Some("Sent"), "Sent"), None);
        assert_eq!(typed_destination(Some("Sent"), " Sent "), None);
        // Emptied: back to the usual mapping.
        assert_eq!(typed_destination(Some("Sent"), "  "), None);
        assert_eq!(typed_destination(None, ""), None);
        assert_eq!(
            typed_destination(Some("Sent"), " Arhiva/Poslano "),
            Some("Arhiva/Poslano".to_owned())
        );
        // A plan made with the user's destination proposes nothing itself, so
        // what the field holds stays the user's choice.
        assert_eq!(
            typed_destination(None, "Arhiva/Poslano"),
            Some("Arhiva/Poslano".to_owned())
        );
    }

    #[test]
    fn junk_and_trash_are_left_out_unless_asked_for() {
        let folder = |id: i64, path: &str, role: Option<&str>| FolderInfo {
            id,
            path: path.to_owned(),
            shown: path.to_owned(),
            delimiter: Some("/".to_owned()),
            special_use: role.map(str::to_owned),
            messages: 1,
        };
        let folders = arrange(vec![
            folder(1, "INBOX", None),
            folder(2, "Poslano", Some("\\Sent")),
            folder(3, "Kanta", Some("\\Junk")),
            folder(4, "Trash", None),
            folder(5, "Projekti/Kuća", None),
        ]);
        let chosen: Vec<String> = default_choice(&folders).into_iter().collect();
        // "Projekti" only groups a folder, so it is not something to restore.
        assert_eq!(chosen, vec!["INBOX", "Poslano", "Projekti/Kuća"]);
    }
}

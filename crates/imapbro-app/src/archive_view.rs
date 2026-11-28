//! The archive screen, drawn over the window: where the archive is and how
//! big, moving it somewhere else, checking it, and how recent syncs went.

use std::collections::HashMap;
use std::path::PathBuf;

use futures::StreamExt as _;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::progress::Progress;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, Sizable as _};
use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, EventEmitter, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, PathPromptOptions, Render,
    SharedString, Styled as _, Task, Window, div, hsla, px,
};
use imapbro_core::archive::{Stats, SyncRun};

use crate::i18n::{self, Language, t};
use crate::jobs::{self, MoveStep, VerifyStep};
use crate::settings::Settings;
use crate::{NO_OPEN_VARIABLE, SharedArchive, local_time, readable_size};

/// How many syncs the log shows.
const RUNS_SHOWN: u32 = 60;

pub enum ArchiveEvent {
    Closed,
    /// The archive has been copied to this directory and checked there. The
    /// window is to switch to it and remove the old one.
    Moved(PathBuf),
    /// The user wants this window to show another archive: the one in this
    /// folder, or a new one made there.
    Other {
        path: PathBuf,
        create: bool,
    },
}

/// What is running; nothing else can be started meanwhile.
#[derive(Debug, Clone, PartialEq)]
enum Busy {
    Copying { copied: u64, total: u64 },
    CheckingCopy,
    Verifying { read: u64, total: u64 },
}

pub struct ArchiveView {
    dir: PathBuf,
    archive: SharedArchive,
    stats: Option<Stats>,
    disk_bytes: Option<u64>,
    runs: Vec<SyncRun>,
    account_names: HashMap<i64, SharedString>,
    destination: Entity<InputState>,
    /// The folder of another archive to open or make.
    other: Entity<InputState>,
    /// The user pressed "move" and is being asked whether they mean it.
    confirming: Option<PathBuf>,
    busy: Option<Busy>,
    problem: Option<SharedString>,
    note: Option<SharedString>,
    /// How the last integrity check ended, and whether that is good news.
    verified: Option<(SharedString, bool)>,
    _task: Option<Task<()>>,
}

impl EventEmitter<ArchiveEvent> for ArchiveView {}

/// How long something took, in a few characters.
fn duration(seconds: i64) -> String {
    match seconds.max(0) {
        seconds if seconds < 60 => format!("{seconds} s"),
        seconds if seconds < 3600 => format!("{} min {} s", seconds / 60, seconds % 60),
        seconds => format!("{} h {} min", seconds / 3600, seconds % 3600 / 60),
    }
}

/// How a sync ended, in the user's words, and whether that is good news.
fn outcome(run: &SyncRun) -> (String, bool) {
    if let Some(error) = &run.error {
        return (t!("Failed: {error}", error = error), false);
    }
    let mut parts = Vec::new();
    if run.cancelled {
        parts.push(t!("Cancelled").to_owned());
    } else if run.failed_folders == 0 {
        parts.push(t!("Succeeded").to_owned());
    }
    if run.failed_folders > 0 {
        parts.push(t!(
            "Folders with errors: {count}",
            count = run.failed_folders
        ));
    }
    if run.flags_changed > 0 {
        parts.push(t!("flag changes: {count}", count = run.flags_changed));
    }
    if run.gone > 0 {
        parts.push(t!("deleted on the server: {count}", count = run.gone));
    }
    (parts.join(" · "), !run.cancelled && run.failed_folders == 0)
}

impl ArchiveView {
    pub fn new(
        dir: PathBuf,
        archive: SharedArchive,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let destination =
            cx.new(|cx| InputState::new(window, cx).placeholder(t!("e.g. E:\\Mail archive")));
        let other =
            cx.new(|cx| InputState::new(window, cx).placeholder(t!("e.g. E:\\Mail archive")));
        let mut view = Self {
            dir,
            archive,
            stats: None,
            disk_bytes: None,
            runs: Vec::new(),
            account_names: HashMap::new(),
            destination,
            other,
            confirming: None,
            busy: None,
            problem: None,
            note: None,
            verified: None,
            _task: None,
        };
        view.reload();
        view
    }

    fn reload(&mut self) {
        let archive = self.archive.borrow();
        self.stats = archive.stats().ok();
        self.disk_bytes = archive.disk_bytes().ok();
        self.runs = archive.sync_runs(RUNS_SHOWN).unwrap_or_default();
        self.account_names = archive
            .accounts()
            .unwrap_or_default()
            .into_iter()
            .map(|account| (account.id, account.name.into()))
            .collect();
    }

    /// Asks the window to show the archive in the folder that was typed, or
    /// a new one made there.
    fn open_other(&mut self, create: bool, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        self.note = None;
        self.confirming = None;
        match crate::welcome::typed_folder(&self.other.read(cx).value()) {
            Ok(path) if path == self.dir => {
                self.problem = Some(t!("That archive is the one that is open.").into());
            }
            Ok(path) => {
                self.problem = None;
                cx.emit(ArchiveEvent::Other { path, create });
            }
            Err(problem) => self.problem = Some(problem.into()),
        }
        cx.notify();
    }

    /// The window could not do what this screen asked of it.
    pub fn failed(&mut self, problem: SharedString, cx: &mut Context<Self>) {
        self.problem = Some(problem);
        cx.notify();
    }

    /// Lets the user pick a folder for `field` in the system's folder dialog.
    fn pick_folder(
        &mut self,
        field: Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy.is_some() {
            return;
        }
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
                field.update(cx, |field, cx| field.set_value(text, window, cx));
                this.confirming = None;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Checks the destination that was typed and asks whether to go ahead.
    fn ask_move(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        self.note = None;
        self.confirming = None;
        let text = self.destination.read(cx).value().trim().to_owned();
        let destination = PathBuf::from(&text);
        self.problem = if text.is_empty() {
            Some(t!("Enter or choose the folder to move the archive to.").into())
        } else if !destination.is_absolute() {
            Some(t!("Enter the full path of the folder, e.g. E:\\Mail archive.").into())
        } else if destination == self.dir || destination.starts_with(&self.dir) {
            Some(
                t!("The destination is the archive's current folder or a folder inside it.").into(),
            )
        } else if std::fs::read_dir(&destination).is_ok_and(|mut entries| entries.next().is_some())
        {
            Some(
                t!("The destination folder is not empty. The archive needs an empty folder of its own.")
                    .into(),
            )
        } else {
            self.confirming = Some(destination);
            None
        };
        cx.notify();
    }

    fn start_move(&mut self, cx: &mut Context<Self>) {
        let Some(destination) = self.confirming.take() else {
            return;
        };
        if self.busy.is_some() {
            return;
        }
        self.problem = None;
        self.busy = Some(Busy::Copying {
            copied: 0,
            total: 0,
        });
        let mut steps = jobs::spawn_move_archive(self.dir.clone(), destination.clone());
        self._task = Some(cx.spawn(async move |this, cx| {
            while let Some(step) = steps.next().await {
                let done = this
                    .update(cx, |this, cx| {
                        let done = match step {
                            MoveStep::Copied { copied, total } => {
                                this.busy = Some(Busy::Copying { copied, total });
                                false
                            }
                            MoveStep::Checking => {
                                this.busy = Some(Busy::CheckingCopy);
                                false
                            }
                            MoveStep::Done(Ok(())) => {
                                this.busy = None;
                                cx.emit(ArchiveEvent::Moved(destination.clone()));
                                true
                            }
                            MoveStep::Done(Err(problem)) => {
                                this.busy = None;
                                this.problem = Some(problem.into());
                                true
                            }
                        };
                        cx.notify();
                        done
                    })
                    .unwrap_or(true);
                if done {
                    break;
                }
            }
        }));
        cx.notify();
    }

    /// The window has switched to the archive's new place.
    pub fn moved(&mut self, dir: PathBuf, note: SharedString, cx: &mut Context<Self>) {
        self.dir = dir;
        self.note = Some(note);
        self.reload();
        cx.notify();
    }

    /// Reads every record of the archive and checks it against its hash.
    fn verify(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        self.problem = None;
        self.note = None;
        self.verified = None;
        self.confirming = None;
        self.busy = Some(Busy::Verifying { read: 0, total: 0 });
        let mut steps = jobs::spawn_verify(self.dir.clone());
        self._task = Some(cx.spawn(async move |this, cx| {
            while let Some(step) = steps.next().await {
                let updated = this.update(cx, |this, cx| {
                    match step {
                        VerifyStep::Read { read, total } => {
                            this.busy = Some(Busy::Verifying { read, total });
                        }
                        VerifyStep::Done(verified) => {
                            this.busy = None;
                            match verified {
                                Ok(note) => this.verified = Some((note.into(), true)),
                                Err(problem) => this.verified = Some((problem.into(), false)),
                            }
                        }
                    }
                    cx.notify();
                });
                if updated.is_err() {
                    break;
                }
            }
        }));
        cx.notify();
    }

    fn render_runs(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        if self.runs.is_empty() {
            return div()
                .text_sm()
                .text_color(muted)
                .child(t!("No syncs have been recorded yet."))
                .into_any_element();
        }
        let cell = |width: f32| div().w(px(width)).flex_none();
        let mut table = div()
            .flex()
            .flex_col()
            .rounded_md()
            .border_1()
            .border_color(cx.theme().border)
            .text_sm()
            .child(
                div()
                    .flex()
                    .gap_3()
                    .px_3()
                    .py_1()
                    .bg(cx.theme().secondary)
                    .text_xs()
                    .text_color(muted)
                    .child(cell(130.).child(t!("Started")))
                    .child(cell(190.).child(t!("Account")))
                    .child(cell(90.).child(t!("New messages")))
                    .child(cell(80.).child(t!("Duration")))
                    .child(div().flex_1().child(t!("Outcome"))),
            );
        for run in &self.runs {
            let (text, good) = outcome(run);
            let name = self
                .account_names
                .get(&run.account_id)
                .cloned()
                .unwrap_or_else(|| t!("account {id}", id = run.account_id).into());
            table = table.child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_3()
                    .py_1()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .child(cell(130.).child(local_time(Some(run.started_at))))
                    .child(cell(190.).truncate().child(name))
                    .child(cell(90.).child(run.fetched.to_string()))
                    .child(
                        cell(80.)
                            .text_color(muted)
                            .child(duration(run.finished_at - run.started_at)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(
                                Icon::new(if good {
                                    IconName::CircleCheck
                                } else {
                                    IconName::CircleAlert
                                })
                                .small()
                                .text_color(if good {
                                    cx.theme().green
                                } else {
                                    cx.theme().red
                                }),
                            )
                            .child(div().flex_1().min_w_0().child(text)),
                    ),
            );
        }
        table.into_any_element()
    }
}

impl Render for ArchiveView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let busy = self.busy.is_some();
        let section =
            |title: &'static str| div().pt_2().font_weight(FontWeight::SEMIBOLD).child(title);
        let line = |label: &'static str, value: String| {
            div()
                .flex()
                .gap_3()
                .text_sm()
                .child(div().w(px(150.)).flex_none().text_color(muted).child(label))
                .child(div().flex_1().min_w_0().child(value))
        };
        let number = |value: Option<u64>| value.map_or("—".to_owned(), |value| value.to_string());
        let size = |value: Option<u64>| value.map_or("—".to_owned(), readable_size);

        let dir = self.dir.clone();
        let mut body = div()
            .id("archive-body")
            .size_full()
            .p_4()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .text_sm()
                    .child(
                        div()
                            .w(px(150.))
                            .flex_none()
                            .text_color(muted)
                            .child(t!("Location:")),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(self.dir.display().to_string()),
                    )
                    .child(
                        Button::new("archive-reveal")
                            .xsmall()
                            .icon(Icon::new(IconName::FolderOpen))
                            .label(t!("Open folder"))
                            .on_click(move |_, _, cx| {
                                if std::env::var_os(NO_OPEN_VARIABLE).is_none() {
                                    cx.open_with_system(&dir);
                                }
                            }),
                    ),
            )
            .child(line(
                t!("Messages:"),
                number(self.stats.map(|stats| stats.messages)),
            ))
            .child(line(
                t!("Size of messages:"),
                size(self.stats.map(|stats| stats.message_bytes)),
            ))
            .child(line(t!("Size on disk:"), size(self.disk_bytes)))
            .child(line(
                t!("Accounts / folders:"),
                format!(
                    "{} / {}",
                    number(self.stats.map(|stats| stats.accounts)),
                    number(self.stats.map(|stats| stats.folders))
                ),
            ));

        body = body
            .child(section(t!("Moving the archive")))
            .child(div().text_xs().text_color(muted).child(t!(
                "The archive is copied to a new, empty folder, the copy is read and checked, \
                     and only then is the old folder deleted. Syncing is not possible meanwhile. \
                     The archive should be on a local disk; a network drive is a place for a \
                     backup."
            )))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .child(Input::new(&self.destination).disabled(busy)),
                    )
                    .child(
                        Button::new("move-pick")
                            .icon(Icon::new(IconName::FolderOpen))
                            .label(t!("Choose…"))
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.pick_folder(this.destination.clone(), window, cx)
                            })),
                    )
                    .child(
                        Button::new("move-ask")
                            .label(t!("Move"))
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, _, cx| this.ask_move(cx))),
                    ),
            );
        if let Some(destination) = &self.confirming {
            body = body.child(
                div()
                    .p_3()
                    .flex()
                    .items_center()
                    .gap_2()
                    .rounded_md()
                    .border_1()
                    .border_color(cx.theme().yellow)
                    .text_sm()
                    .child(div().flex_1().min_w_0().child(t!(
                        "Move the archive to {destination}? Once the copy has been checked, \
                         the folder {old} is deleted.",
                        destination = destination.display(),
                        old = self.dir.display()
                    )))
                    .child(
                        Button::new("move-cancel")
                            .small()
                            .label(t!("Cancel"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.confirming = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("move-go")
                            .small()
                            .primary()
                            .label(t!("Yes, move"))
                            .on_click(cx.listener(|this, _, _, cx| this.start_move(cx))),
                    ),
            );
        }
        match &self.busy {
            Some(Busy::Copying { copied, total }) => {
                let percent = if *total == 0 {
                    0.
                } else {
                    *copied as f32 * 100. / *total as f32
                };
                body = body
                    .child(
                        Progress::new("move-progress")
                            .color(cx.theme().green)
                            .value(percent),
                    )
                    .child(div().text_xs().text_color(muted).child(t!(
                        "Copying: {copied} of {total}",
                        copied = readable_size(*copied),
                        total = readable_size(*total)
                    )));
            }
            Some(Busy::CheckingCopy) => {
                body = body.child(
                    div()
                        .text_sm()
                        .text_color(muted)
                        .child(t!("Checking the copy; the old folder is still untouched…")),
                );
            }
            Some(Busy::Verifying { .. }) | None => {}
        }
        if let Some(problem) = &self.problem {
            body = body.child(
                div()
                    .text_sm()
                    .text_color(cx.theme().red)
                    .child(problem.clone()),
            );
        }
        if let Some(note) = &self.note {
            body = body.child(
                div()
                    .text_sm()
                    .text_color(cx.theme().green)
                    .child(note.clone()),
            );
        }

        body = body
            .child(section(t!("Another archive")))
            .child(div().text_xs().text_color(muted).child(t!(
                "This window can show another archive: one that is already in a folder, or \
                 a new, empty one. The archive that is open now stays where it is."
            )))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().child(Input::new(&self.other).disabled(busy)))
                    .child(
                        Button::new("other-pick")
                            .icon(Icon::new(IconName::FolderOpen))
                            .label(t!("Choose…"))
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.pick_folder(this.other.clone(), window, cx)
                            })),
                    )
                    .child(
                        Button::new("other-open")
                            .label(t!("Open"))
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, _, cx| this.open_other(false, cx))),
                    )
                    .child(
                        Button::new("other-create")
                            .label(t!("Create new"))
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, _, cx| this.open_other(true, cx))),
                    ),
            )
            .child(section(t!("Maintenance")))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        Button::new("archive-verify")
                            .icon(Icon::new(IconName::ShieldCheck))
                            .label(t!("Check integrity"))
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, _, cx| this.verify(cx))),
                    )
                    .child(div().flex_1().text_xs().text_color(muted).child(t!(
                        "Reads every stored message and compares it with its fingerprint. \
                         On a large archive this takes a few minutes."
                    ))),
            )
            .children(match (&self.busy, &self.verified) {
                // Right under the button that started it.
                (Some(Busy::Verifying { read, total }), _) => {
                    let percent = if *total == 0 {
                        0.
                    } else {
                        *read as f32 * 100. / *total as f32
                    };
                    Some(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                Progress::new("verify-progress")
                                    .color(cx.theme().green)
                                    .value(percent),
                            )
                            .child(div().text_xs().text_color(muted).child(t!(
                                "Checking: {read} of {total}",
                                read = readable_size(*read),
                                total = readable_size(*total)
                            )))
                            .into_any_element(),
                    )
                }
                (_, Some((text, good))) => Some(
                    div()
                        .text_sm()
                        .text_color(if *good {
                            cx.theme().green
                        } else {
                            cx.theme().red
                        })
                        .child(text.clone())
                        .into_any_element(),
                ),
                _ => None,
            })
            .child(section(t!("Recent syncs")))
            .child(self.render_runs(cx));

        let current = i18n::language();
        let mut languages = div().flex().items_center().gap_2();
        for language in Language::ALL {
            let button = Button::new(SharedString::from(format!("language-{}", language.code())))
                .small()
                .label(language.name());
            languages = languages.child(
                if language == current {
                    button.primary()
                } else {
                    button
                }
                .on_click(move |_, _, cx| {
                    i18n::set_language(language);
                    let mut settings = Settings::load();
                    settings.language = Some(language.code().to_owned());
                    settings.save();
                    cx.refresh_windows();
                }),
            );
        }
        // Syncing by the clock, for this archive.
        let mut settings = crate::settings::Settings::load();
        let chosen = settings.archive(&self.dir).clone();
        let mut clock = div().flex().flex_wrap().items_center().gap_2();
        for (minutes, label) in [
            (None, t!("Off")),
            (Some(15), t!("Every 15 minutes")),
            (Some(30), t!("Every 30 minutes")),
            (Some(60), t!("Every hour")),
            (Some(180), t!("Every 3 hours")),
        ] {
            let button = Button::new(SharedString::from(format!(
                "auto-sync-{}",
                minutes.unwrap_or(0)
            )))
            .small()
            .label(label);
            let dir = self.dir.clone();
            clock = clock.child(
                if chosen.auto_sync_minutes == minutes {
                    button.primary()
                } else {
                    button
                }
                .on_click(cx.listener(move |_, _, _, cx| {
                    let mut settings = crate::settings::Settings::load();
                    settings.archive(&dir).auto_sync_minutes = minutes;
                    settings.save();
                    cx.notify();
                })),
            );
        }
        let dir = self.dir.clone();
        body = body
            .child(section(t!("Automatic sync")))
            .child(clock)
            .child(
                Checkbox::new("sync-on-start")
                    .label(t!("Also sync when the app starts"))
                    .checked(chosen.sync_on_start)
                    .on_click(cx.listener(move |_, checked: &bool, _, cx| {
                        let mut settings = crate::settings::Settings::load();
                        settings.archive(&dir).sync_on_start = *checked;
                        settings.save();
                        cx.notify();
                    })),
            )
            .child(div().text_xs().text_color(muted).child(t!(
                "The archive is synced by itself only while ImapBro is open. A sync that \
                 starts by itself shows its progress in the bar at the bottom of the window."
            )));

        // Light or dark.
        let mut looks = div().flex().items_center().gap_2();
        for choice in crate::theme::Appearance::ALL {
            let label = match choice {
                crate::theme::Appearance::System => t!("As the system"),
                crate::theme::Appearance::Light => t!("Light"),
                crate::theme::Appearance::Dark => t!("Dark"),
            };
            let button = Button::new(SharedString::from(format!(
                "appearance-{}",
                choice.code().unwrap_or("system")
            )))
            .small()
            .label(label);
            looks = looks.child(
                if crate::theme::appearance() == choice {
                    button.primary()
                } else {
                    button
                }
                .on_click(cx.listener(move |_, _, window, cx| {
                    crate::theme::set(choice, Some(window), cx);
                    let mut settings = crate::settings::Settings::load();
                    settings.appearance = choice.code().map(str::to_owned);
                    settings.save();
                    cx.notify();
                })),
            );
        }
        body = body.child(section(t!("Appearance"))).child(looks);

        body = body.child(section(t!("Language"))).child(languages).child(
            div()
                .text_xs()
                .text_color(muted)
                .child(t!("Some texts change only after the app is restarted.")),
        );

        let card = div()
            .w(px(940.))
            .h(px(680.))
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
                            .child(t!("Archive")),
                    )
                    .child(
                        Button::new("archive-close")
                            .xsmall()
                            .icon(Icon::new(IconName::X))
                            .label(t!("Close"))
                            .disabled(busy)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(ArchiveEvent::Closed))),
                    ),
            )
            .child(div().flex_1().min_h_0().child(body.overflow_y_scrollbar()));

        div()
            .id("archive")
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
    use super::{SyncRun, duration, outcome};

    #[test]
    fn durations_are_short_to_read() {
        assert_eq!(duration(0), "0 s");
        assert_eq!(duration(59), "59 s");
        assert_eq!(duration(135), "2 min 15 s");
        assert_eq!(duration(3 * 3600 + 120), "3 h 2 min");
        assert_eq!(duration(-5), "0 s");
    }

    #[test]
    fn a_sync_is_good_news_only_if_all_of_it_went_through() {
        let run = SyncRun {
            fetched: 5,
            ..SyncRun::default()
        };
        assert_eq!(outcome(&run), ("Succeeded".to_owned(), true));
        let changed = SyncRun {
            flags_changed: 2,
            gone: 1,
            ..run.clone()
        };
        assert_eq!(
            outcome(&changed).0,
            "Succeeded · flag changes: 2 · deleted on the server: 1"
        );
        let cancelled = SyncRun {
            cancelled: true,
            ..run.clone()
        };
        assert_eq!(outcome(&cancelled), ("Cancelled".to_owned(), false));
        let partly = SyncRun {
            failed_folders: 2,
            ..run.clone()
        };
        assert_eq!(
            outcome(&partly),
            ("Folders with errors: 2".to_owned(), false)
        );
        let refused = SyncRun {
            error: Some("odbijeno".to_owned()),
            ..run
        };
        assert_eq!(outcome(&refused), ("Failed: odbijeno".to_owned(), false));
    }
}

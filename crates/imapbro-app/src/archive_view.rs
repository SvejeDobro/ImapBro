//! The archive screen, drawn over the window: where the archive is and how
//! big, moving it somewhere else, and checking it.

use std::path::PathBuf;

use futures::StreamExt as _;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::progress::Progress;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, Sizable as _};
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, FontWeight, InteractiveElement as _,
    IntoElement, ParentElement as _, PathPromptOptions, Render, SharedString, Styled as _, Task,
    Window, div, hsla, px,
};
use imapbro_core::archive::Stats;

use crate::i18n::t;
use crate::jobs::{self, MoveStep, VerifyStep};
use crate::{NO_OPEN_VARIABLE, SharedArchive, readable_size};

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
            });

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

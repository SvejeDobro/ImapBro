//! The import and export screen, drawn over the window: mail files into the
//! archive, and the archive's mail out into files.
//!
//! Imported mail has no server, so it goes into a local account, which this
//! screen makes when the archive has none by the name that was typed.

use std::path::PathBuf;

use futures::StreamExt as _;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::progress::Progress;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, Sizable as _};
use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, EventEmitter, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, PathPromptOptions, Render,
    SharedString, Styled as _, Task, Window, div, hsla, px,
};
use imapbro_core::ContentHash;
use imapbro_core::transfer::ExportScope;

use crate::i18n::t;
use crate::jobs::{self, TransferStep, TransferSummary};
use crate::{NO_OPEN_VARIABLE, readable_size};

pub enum TransferEvent {
    Closed,
    /// An import has ended and may have brought mail into the archive; into
    /// this local account, if it got as far as having one.
    Imported(Option<i64>),
}

/// What the main window had selected when the screen was opened; an export
/// can be narrowed to it.
pub struct Selection {
    /// The account or folder chosen in the folder column, and its name.
    pub place: Option<(ExportScope, SharedString)>,
    /// The messages marked in the list.
    pub marked: Vec<ContentHash>,
    /// The name of the archive's local account, if it has one: an import
    /// goes there unless the user names another.
    pub local_account: Option<String>,
}

/// Which messages an export writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum What {
    Everything,
    Place,
    Marked,
}

/// What is running; nothing else can be started meanwhile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Busy {
    /// `bytes` is set for an mbox file, whose progress is counted in bytes.
    Importing {
        done: u64,
        total: u64,
        indexing: bool,
        bytes: bool,
    },
    Exporting {
        done: u64,
        total: u64,
    },
}

/// How an import or an export ended.
type Outcome = Result<TransferSummary, SharedString>;

pub struct TransferView {
    dir: PathBuf,
    selection: Selection,
    /// The folder of `.eml` files or the mbox file to import.
    source: Entity<InputState>,
    /// The name of the local account to import into.
    account: Entity<InputState>,
    /// The folder an mbox file is imported into.
    folder: Entity<InputState>,
    what: What,
    mbox: bool,
    /// The folder to export into.
    destination: Entity<InputState>,
    busy: Option<Busy>,
    imported: Option<Outcome>,
    exported: Option<Outcome>,
    /// Where the last export that worked wrote its files.
    exported_to: Option<PathBuf>,
    /// The tab that is shown.
    pane: Pane,
    _task: Option<Task<()>>,
}

impl EventEmitter<TransferEvent> for TransferView {}

/// The screen's two tabs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pane {
    Import,
    Export,
}

/// The most specific of the choices the main window's selection allows.
fn default_what(has_place: bool, marked: usize) -> What {
    if marked > 1 {
        What::Marked
    } else if has_place {
        What::Place
    } else {
        What::Everything
    }
}

/// The folder or file that was typed for an import, if it can be one.
fn typed_source(text: &str) -> Result<PathBuf, &'static str> {
    let text = text.trim();
    if text.is_empty() {
        return Err(t!("Enter or choose the folder or the file to import."));
    }
    let path = PathBuf::from(text);
    if !path.is_absolute() {
        return Err(t!("Enter the whole path of the folder or the file."));
    }
    Ok(path)
}

/// How much of the work is done, for a progress bar.
fn percent(done: u64, total: u64) -> f32 {
    if total == 0 {
        0.
    } else {
        (done as f32 * 100. / total as f32).min(100.)
    }
}

impl TransferView {
    pub fn new(
        dir: PathBuf,
        selection: Selection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let source = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t!("e.g. D:\\Old mail or D:\\Old mail\\Inbox.mbox"))
        });
        let known = selection.local_account.clone();
        let account = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(known.unwrap_or_else(|| t!("Imported").to_owned()))
        });
        let folder = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t!("The file's name, if left empty"))
        });
        let destination =
            cx.new(|cx| InputState::new(window, cx).placeholder(t!("e.g. D:\\Exported mail")));
        let what = default_what(selection.place.is_some(), selection.marked.len());
        Self {
            dir,
            selection,
            source,
            account,
            folder,
            what,
            mbox: false,
            destination,
            busy: None,
            imported: None,
            exported: None,
            exported_to: None,
            // Someone who marked messages and came here wants them out.
            pane: if what == What::Marked {
                Pane::Export
            } else {
                Pane::Import
            },
            _task: None,
        }
    }

    /// Lets the user pick a folder, or a file, for `field` in the system's
    /// dialog.
    fn pick(
        &mut self,
        field: Entity<InputState>,
        file: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy.is_some() {
            return;
        }
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: file,
            directories: !file,
            multiple: false,
            prompt: Some(if file {
                t!("Choose file").into()
            } else {
                t!("Choose folder").into()
            }),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            this.update_in(cx, |_, window, cx| {
                let text = path.to_string_lossy().into_owned();
                field.update(cx, |field, cx| field.set_value(text, window, cx));
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn start_import(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let path = match typed_source(&self.source.read(cx).value()) {
            Ok(path) => path,
            Err(problem) => {
                self.imported = Some(Err(problem.into()));
                cx.notify();
                return;
            }
        };
        let typed = self.account.read(cx).value().trim().to_owned();
        let account = if typed.is_empty() {
            t!("Imported").to_owned()
        } else {
            typed
        };
        let folder = self.folder.read(cx).value().trim().to_owned();
        let folder = (!folder.is_empty()).then_some(folder);
        let bytes = path.is_file();
        self.imported = None;
        self.busy = Some(Busy::Importing {
            done: 0,
            total: 0,
            indexing: false,
            bytes,
        });
        let mut steps = jobs::spawn_import(self.dir.clone(), path, account, folder);
        self._task = Some(cx.spawn(async move |this, cx| {
            while let Some(step) = steps.next().await {
                let updated = this.update(cx, |this, cx| {
                    match step {
                        TransferStep::Progress {
                            done,
                            total,
                            indexing,
                        } => {
                            this.busy = Some(Busy::Importing {
                                done,
                                total,
                                indexing,
                                bytes,
                            });
                        }
                        TransferStep::Done(done) => {
                            this.busy = None;
                            // An import that stopped half way has still
                            // brought in what it read before that.
                            let account = done.as_ref().ok().and_then(|summary| summary.account);
                            this.imported = Some(done.map_err(SharedString::from));
                            cx.emit(TransferEvent::Imported(account));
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

    /// The messages the chosen "what" stands for.
    fn scope(&self) -> ExportScope {
        match (self.what, &self.selection.place) {
            (What::Marked, _) => ExportScope::Messages(self.selection.marked.clone()),
            (What::Place, Some((scope, _))) => scope.clone(),
            _ => ExportScope::All,
        }
    }

    fn start_export(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        self.exported_to = None;
        let destination = match crate::welcome::typed_folder(&self.destination.read(cx).value()) {
            Ok(path) => path,
            Err(problem) => {
                self.exported = Some(Err(problem.into()));
                cx.notify();
                return;
            }
        };
        self.exported = None;
        self.busy = Some(Busy::Exporting { done: 0, total: 0 });
        let mut steps = jobs::spawn_export(
            self.dir.clone(),
            self.scope(),
            destination.clone(),
            self.mbox,
        );
        self._task = Some(cx.spawn(async move |this, cx| {
            while let Some(step) = steps.next().await {
                let updated = this.update(cx, |this, cx| {
                    match step {
                        TransferStep::Progress { done, total, .. } => {
                            this.busy = Some(Busy::Exporting { done, total });
                        }
                        TransferStep::Done(done) => {
                            this.busy = None;
                            if done.is_ok() {
                                this.exported_to = Some(destination.clone());
                            }
                            this.exported = Some(done.map_err(SharedString::from));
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

    /// A progress bar with what it counts below it.
    fn render_progress(
        &self,
        id: &'static str,
        done: u64,
        total: u64,
        text: String,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                Progress::new(id)
                    .color(cx.theme().green)
                    .value(percent(done, total)),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(text),
            )
            .into_any_element()
    }

    /// How an import or an export ended: the counts, and what was left out.
    fn render_outcome(&self, outcome: &Outcome, cx: &mut Context<Self>) -> AnyElement {
        match outcome {
            Ok(summary) => {
                let mut lines = div().flex().flex_col().gap_1().child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().green)
                        .child(summary.text.clone()),
                );
                for problem in &summary.problems {
                    lines = lines.child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().red)
                            .child(problem.clone()),
                    );
                }
                lines.into_any_element()
            }
            Err(problem) => div()
                .text_sm()
                .text_color(cx.theme().red)
                .child(problem.clone())
                .into_any_element(),
        }
    }

    /// A row of buttons of which one is chosen.
    fn choice<T: Copy + PartialEq + 'static>(
        &self,
        prefix: &'static str,
        options: Vec<(T, SharedString)>,
        chosen: T,
        set: fn(&mut Self, T),
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut row = div().flex_1().min_w_0().flex().flex_wrap().gap_2();
        for (index, (value, label)) in options.into_iter().enumerate() {
            let mut button = Button::new(SharedString::from(format!("{prefix}-{index}")))
                .small()
                .label(label)
                .disabled(self.busy.is_some())
                .on_click(cx.listener(move |this, _, _, cx| {
                    set(this, value);
                    cx.notify();
                }));
            if value == chosen {
                button = button.primary();
            }
            row = row.child(button);
        }
        row.into_any_element()
    }
}

impl Render for TransferView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let busy = self.busy.is_some();
        let note = |text: &'static str| div().text_xs().text_color(muted).child(text);
        let labelled = |label: &'static str| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .text_sm()
                .child(div().w(px(150.)).flex_none().text_color(muted).child(label))
        };

        let mut import = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(note(t!(
                "A folder is read as a tree of .eml files, each subfolder becoming a folder; \
                 a file is read as an MBOX file. Imported mail goes into a local account: it \
                 is never synced, and it can be restored to a mail server like any other \
                 mail. Importing the same files again adds nothing."
            )))
            .child(
                labelled(t!("Folder or file:"))
                    .child(
                        div()
                            .flex_1()
                            .child(Input::new(&self.source).disabled(busy)),
                    )
                    .child(
                        Button::new("import-pick-folder")
                            .icon(Icon::new(IconName::FolderOpen))
                            .label(t!("Choose folder…"))
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.pick(this.source.clone(), false, window, cx)
                            })),
                    )
                    .child(
                        Button::new("import-pick-file")
                            .icon(Icon::new(IconName::File))
                            .label(t!("Choose file…"))
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.pick(this.source.clone(), true, window, cx)
                            })),
                    ),
            )
            .child(
                labelled(t!("Into account:")).child(
                    div()
                        .w(px(360.))
                        .child(Input::new(&self.account).disabled(busy)),
                ),
            )
            .child(
                labelled(t!("Folder name:"))
                    .child(
                        div()
                            .w(px(360.))
                            .child(Input::new(&self.folder).disabled(busy)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(muted)
                            .child(t!("Used for an MBOX file only.")),
                    ),
            )
            .child(
                div().flex().child(
                    Button::new("import-go")
                        .primary()
                        .icon(Icon::new(IconName::Download))
                        .label(t!("Import"))
                        .disabled(busy)
                        .on_click(cx.listener(|this, _, _, cx| this.start_import(cx))),
                ),
            );
        match (self.busy, &self.imported) {
            (
                Some(Busy::Importing {
                    done,
                    total,
                    indexing,
                    bytes,
                }),
                _,
            ) => {
                let text = if indexing {
                    t!("Indexing: {done} of {total}", done = done, total = total)
                } else if bytes {
                    t!(
                        "Reading: {done} of {total}",
                        done = readable_size(done),
                        total = readable_size(total)
                    )
                } else {
                    t!("Reading: {done} of {total}", done = done, total = total)
                };
                import =
                    import.child(self.render_progress("import-progress", done, total, text, cx));
            }
            (_, Some(outcome)) => import = import.child(self.render_outcome(outcome, cx)),
            _ => {}
        }

        let mut what = vec![(What::Everything, SharedString::from(t!("Everything")))];
        if let Some((_, name)) = &self.selection.place {
            what.push((What::Place, name.clone()));
        }
        if self.selection.marked.len() > 1 {
            what.push((
                What::Marked,
                t!(
                    "Marked messages ({count})",
                    count = self.selection.marked.len()
                )
                .into(),
            ));
        }
        let mut export = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(labelled(t!("What:")).child(self.choice(
                "export-what",
                what,
                self.what,
                |this, what| this.what = what,
                cx,
            )))
            .child(labelled(t!("Format:")).child(self.choice(
                "export-format",
                vec![(false, t!("EML files").into()), (true, "MBOX".into())],
                self.mbox,
                |this, mbox| this.mbox = mbox,
                cx,
            )))
            .child(note(if self.mbox {
                t!(
                    "MBOX: one file per folder, holding all its messages; for mail programs \
                     that import MBOX."
                )
            } else {
                t!(
                    "EML: one file per message, in a folder per mail folder; opens in any \
                     mail program."
                )
            }))
            .child(
                labelled(t!("Destination folder:"))
                    .child(
                        div()
                            .flex_1()
                            .child(Input::new(&self.destination).disabled(busy)),
                    )
                    .child(
                        Button::new("export-pick")
                            .icon(Icon::new(IconName::FolderOpen))
                            .label(t!("Choose…"))
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.pick(this.destination.clone(), false, window, cx)
                            })),
                    ),
            )
            .child(note(t!(
                "The folder need not be empty: existing files are never overwritten, a new \
                 file gets a number added to its name instead."
            )))
            .child(
                div().flex().child(
                    Button::new("export-go")
                        .primary()
                        .icon(Icon::new(IconName::Upload))
                        .label(t!("Export"))
                        .disabled(busy)
                        .on_click(cx.listener(|this, _, _, cx| this.start_export(cx))),
                ),
            );
        match (self.busy, &self.exported) {
            (Some(Busy::Exporting { done, total }), _) => {
                let text = t!("Exporting: {done} of {total}", done = done, total = total);
                export =
                    export.child(self.render_progress("export-progress", done, total, text, cx));
            }
            (_, Some(outcome)) => {
                let mut line = div().flex().items_center().gap_3().child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(self.render_outcome(outcome, cx)),
                );
                if let Some(folder) = self.exported_to.clone() {
                    line = line.child(
                        Button::new("export-reveal")
                            .xsmall()
                            .icon(Icon::new(IconName::FolderOpen))
                            .label(t!("Open folder"))
                            .on_click(move |_, _, cx| {
                                if std::env::var_os(NO_OPEN_VARIABLE).is_none() {
                                    cx.open_with_system(&folder);
                                }
                            }),
                    );
                }
                export = export.child(line);
            }
            _ => {}
        }

        // One thing at a time: importing and exporting are separate tabs.
        let tabs = [
            (Pane::Import, t!("Import mail")),
            (Pane::Export, t!("Export mail")),
        ];
        let selected = tabs
            .iter()
            .position(|(pane, _)| *pane == self.pane)
            .unwrap_or(0);
        let tab_bar = TabBar::new("transfer-tabs")
            .underline()
            .selected_index(selected)
            .children(tabs.iter().map(|(_, label)| Tab::new().label(*label)))
            .on_click(cx.listener(move |this, index: &usize, _, cx| {
                // A job belongs to the tab it was started on.
                if this.busy.is_none()
                    && let Some((pane, _)) = tabs.get(*index)
                {
                    this.pane = *pane;
                    cx.notify();
                }
            }));
        let body = div()
            .id("transfer-body")
            .size_full()
            .p_4()
            .child(match self.pane {
                Pane::Import => import,
                Pane::Export => export,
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
                            .child(t!("Import / export")),
                    )
                    .child(
                        Button::new("transfer-close")
                            .xsmall()
                            .icon(Icon::new(IconName::X))
                            .label(t!("Close"))
                            .disabled(busy)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(TransferEvent::Closed))),
                    ),
            )
            .child(div().px_4().pt_1().child(tab_bar))
            .child(div().flex_1().min_h_0().child(body.overflow_y_scrollbar()));

        div()
            .id("transfer")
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
    use super::{What, default_what, percent, typed_source};

    #[test]
    fn an_export_starts_from_the_narrowest_selection_there_is() {
        assert_eq!(default_what(false, 0), What::Everything);
        // One marked message is just the open one, not a choice of several.
        assert_eq!(default_what(false, 1), What::Everything);
        assert_eq!(default_what(true, 1), What::Place);
        assert_eq!(default_what(true, 3), What::Marked);
        assert_eq!(default_what(false, 2), What::Marked);
    }

    #[test]
    fn an_import_needs_a_whole_path() {
        assert!(typed_source("  ").is_err());
        assert!(typed_source("stara-posta").is_err());
        let whole = std::env::temp_dir().join("stara pošta");
        assert_eq!(typed_source(&format!("  {}  ", whole.display())), Ok(whole));
    }

    #[test]
    fn progress_is_a_share_of_a_hundred() {
        assert_eq!(percent(0, 0), 0.);
        assert_eq!(percent(1, 4), 25.);
        assert_eq!(percent(9, 4), 100.);
    }
}

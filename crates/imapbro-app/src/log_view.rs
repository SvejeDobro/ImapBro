//! The log, drawn over the window: how the recent syncs of each account went.

use std::collections::HashMap;

use gpui_kit::assets::IconName;
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::tag::Tag;
use gpui_kit::{
    AnyElement, Context, EventEmitter, IntoElement, ParentElement as _, Render, SharedString,
    Styled as _, Window, div, px,
};
use imapbro_core::archive::SyncRun;

use crate::dialog::{self, Width};
use crate::i18n::t;
use crate::{SharedArchive, local_time};

/// How many syncs the log shows.
const RUNS_SHOWN: u32 = 200;

pub enum LogEvent {
    Closed,
}

pub struct LogView {
    runs: Vec<SyncRun>,
    account_names: HashMap<i64, SharedString>,
}

impl EventEmitter<LogEvent> for LogView {}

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

impl LogView {
    pub fn new(archive: &SharedArchive) -> Self {
        let archive = archive.borrow();
        Self {
            runs: archive.sync_runs(RUNS_SHOWN).unwrap_or_default(),
            account_names: archive
                .accounts()
                .unwrap_or_default()
                .into_iter()
                .map(|account| (account.id, account.name.into()))
                .collect(),
        }
    }

    fn render_runs(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        if self.runs.is_empty() {
            return div()
                .text_sm()
                .text_color(muted)
                .child(t!("No archiving has been recorded yet."))
                .into_any_element();
        }
        let cell = |width: f32| div().w(px(width)).flex_none();
        let mut table = div()
            .flex()
            .flex_col()
            .rounded_md()
            .border_1()
            .border_color(dialog::edge(cx))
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
                    .child(cell(80.).flex().justify_end().child(t!("Duration")))
                    .child(div().flex_1().child(t!("Outcome"))),
            );
        for run in &self.runs {
            let (text, good) = outcome(run);
            let name = self
                .account_names
                .get(&run.account_id)
                .cloned()
                .unwrap_or_else(|| t!("account {id}", id = run.account_id).into());
            crate::driver::say(
                "log-run",
                format!(
                    "{name}|{}|{}|{text}",
                    run.fetched,
                    if good { "good" } else { "bad" }
                ),
            );
            table = table.child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_3()
                    .py_1()
                    .border_t_1()
                    .border_color(dialog::edge(cx))
                    .child(cell(130.).child(local_time(Some(run.started_at))))
                    .child(cell(190.).truncate().child(name))
                    .child(cell(90.).child(run.fetched.to_string()))
                    .child(
                        cell(80.)
                            .flex()
                            .justify_end()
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
                            .gap_2()
                            .child({
                                // The word that says how it went, then the
                                // rest of what there is to say.
                                let (word, rest) = match text.split_once(" · ") {
                                    Some((word, rest)) => (word.to_owned(), rest.to_owned()),
                                    None => (text, String::new()),
                                };
                                let tag = if good {
                                    Tag::success().outline()
                                } else {
                                    Tag::danger().outline()
                                };
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(div().min_w_0().child(tag.child(word)))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_color(muted)
                                            .child(rest),
                                    )
                            }),
                    ),
            );
        }
        table.into_any_element()
    }
}

impl Render for LogView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        dialog::frame("log", Width::L, IconName::ScrollText, t!("Archiving log"))
            .on_close(cx.listener(|_, _, _, cx| cx.emit(LogEvent::Closed)))
            .body(self.render_runs(cx))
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

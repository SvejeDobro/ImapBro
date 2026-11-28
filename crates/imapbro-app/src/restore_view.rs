//! The restore screen: choose what goes where, look at the plan, run it.

use std::path::PathBuf;

use chrono::{Local, NaiveDate, NaiveDateTime, NaiveTime};
use futures::StreamExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Disableable as _};
use gpui_kit::*;
use imapbro_core::archive::{Account, Scope};
use imapbro_core::restore::Request;

use crate::jobs::{self, JobUpdate, PlanRow};
use crate::readable_size;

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
    source: i64,
    destination: i64,
    scope: ScopeChoice,
    /// The date for [`ScopeChoice::At`].
    at: Entity<InputState>,
    /// Destination folder to restore below, if not empty.
    into: Entity<InputState>,
    /// The folder that was selected when the screen opened: name as stored
    /// and as shown.
    folder: Option<(String, String)>,
    only_folder: bool,
    plan: Option<Vec<PlanRow>>,
    status: Option<SharedString>,
    problems: Vec<SharedString>,
    working: bool,
    /// Whether the last job was a real restore that has finished.
    restored: bool,
    _job: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<RestoreEvent> for RestoreView {}

/// Reads `31.12.2026.`, `31.12.2026. 14:30` or the same with `2026-12-31`, as
/// local time. A date alone means the end of that day.
fn parse_local_time(text: &str) -> Option<i64> {
    let text = text.trim();
    let (date_text, time_text) = match text.split_once(' ') {
        Some((date, time)) => (date.trim(), Some(time.trim())),
        None => (text, None),
    };
    let date = ["%d.%m.%Y.", "%d.%m.%Y", "%Y-%m-%d"]
        .iter()
        .find_map(|format| NaiveDate::parse_from_str(date_text, format).ok())?;
    let time = match time_text {
        Some(time) => NaiveTime::parse_from_str(time, "%H:%M").ok()?,
        None => NaiveTime::from_hms_opt(23, 59, 59)?,
    };
    NaiveDateTime::new(date, time)
        .and_local_timezone(Local)
        .earliest()
        .map(|local| local.timestamp())
}

impl RestoreView {
    pub fn new(
        dir: PathBuf,
        accounts: Vec<Account>,
        account: Option<i64>,
        folder: Option<(String, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let source = account
            .or_else(|| accounts.first().map(|account| account.id))
            .unwrap_or_default();
        let at = cx.new(|cx| {
            InputState::new(window, cx).placeholder("npr. 31.10.2026. ili 31.10.2026. 14:30")
        });
        let into = cx.new(|cx| InputState::new(window, cx).placeholder("npr. Vraćeno"));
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
        Self {
            dir,
            accounts,
            source,
            destination: source,
            scope: ScopeChoice::Current,
            at,
            into,
            only_folder: folder.is_some(),
            folder,
            plan: None,
            status: None,
            problems: Vec::new(),
            working: false,
            restored: false,
            _job: None,
            _subscriptions: subscriptions,
        }
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        self.plan = None;
        self.restored = false;
        if !self.working {
            self.status = None;
            self.problems.clear();
        }
        cx.notify();
    }

    fn request(&self, cx: &App) -> Result<Request, String> {
        let scope = match self.scope {
            ScopeChoice::Current => Scope::Current,
            ScopeChoice::Everything => Scope::Everything,
            ScopeChoice::At => {
                let text = self.at.read(cx).value().to_string();
                Scope::At(
                    parse_local_time(&text)
                        .ok_or("Upišite datum, npr. 31.10.2026. ili 31.10.2026. 14:30")?,
                )
            }
        };
        let into = self.into.read(cx).value().trim().to_owned();
        let folders = match (&self.folder, self.only_folder) {
            (Some((stored, _)), true) => vec![stored.clone()],
            _ => Vec::new(),
        };
        Ok(Request {
            source_account: self.source,
            destination_account: self.destination,
            folders,
            scope,
            into: (!into.is_empty()).then_some(into),
            mappings: Vec::new(),
        })
    }

    /// Works out the plan, and with `execute` carries it out.
    fn start(&mut self, execute: bool, cx: &mut Context<Self>) {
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
        self.restored = false;
        self.problems.clear();
        self.status = Some("Pripremam…".into());
        let mut updates = jobs::spawn_restore(self.dir.clone(), request, execute);
        self._job = Some(cx.spawn(async move |this, cx| {
            while let Some(update) = updates.next().await {
                let delivered = this.update(cx, |this, cx| {
                    match update {
                        JobUpdate::Status(status) => this.status = Some(status.into()),
                        JobUpdate::Problem(problem) => this.problems.push(problem.into()),
                        JobUpdate::Plan(rows) => this.plan = Some(rows),
                        JobUpdate::Finished(summary) => {
                            this.working = false;
                            this.status = Some(summary.into());
                            if execute {
                                this.restored = true;
                                // What was planned is on the server now.
                                this.plan = None;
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

    /// A row of buttons of which one is chosen.
    fn choice<T: Copy + PartialEq + 'static>(
        &self,
        prefix: &'static str,
        options: Vec<(T, SharedString)>,
        chosen: T,
        set: fn(&mut Self, T),
        cx: &mut Context<Self>,
    ) -> Div {
        let mut row = div().flex().flex_wrap().gap_2();
        for (index, (value, label)) in options.into_iter().enumerate() {
            let mut button = Button::new(SharedString::from(format!("{prefix}-{index}")))
                .label(label)
                .disabled(self.working)
                .on_click(cx.listener(move |this, _, _, cx| {
                    set(this, value);
                    this.changed(cx);
                }));
            if value == chosen {
                button = button.primary();
            }
            row = row.child(button);
        }
        row
    }

    fn render_plan(&self, rows: &[PlanRow], cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        let total: u64 = rows.iter().map(|row| row.to_restore).sum();
        let bytes: u64 = rows.iter().map(|row| row.bytes).sum();
        let mut table = div()
            .flex()
            .flex_col()
            .border_1()
            .border_color(cx.theme().border)
            .rounded_md();
        if rows.is_empty() {
            table = table.child(
                div()
                    .p_3()
                    .text_color(muted)
                    .child("U arhivi nema poruka za ovaj odabir."),
            );
        }
        for row in rows {
            let destination = if row.new_folder {
                format!("{} (nova mapa)", row.destination)
            } else {
                row.destination.clone()
            };
            table = table.child(
                div()
                    .flex()
                    .gap_3()
                    .px_3()
                    .py_1()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(div().w(px(220.)).flex_none().child(row.source.clone()))
                    .child(div().flex_none().text_color(muted).child("→"))
                    .child(div().flex_1().child(destination))
                    .child(div().w(px(230.)).flex_none().child(format!(
                        "vratiti {} ({})",
                        row.to_restore,
                        readable_size(row.bytes)
                    )))
                    .child(
                        div()
                            .w(px(150.))
                            .flex_none()
                            .text_color(muted)
                            .child(format!("već tamo: {}", row.already_there)),
                    ),
            );
        }
        let mut block = div().flex().flex_col().gap_2().child(table);
        if total > 0 {
            block = block.child(
                div().flex().child(
                    Button::new("run")
                        .primary()
                        .label(format!("Vrati {total} poruka ({})", readable_size(bytes)))
                        .disabled(self.working)
                        .on_click(cx.listener(|this, _, _, cx| this.start(true, cx))),
                ),
            );
        } else if !rows.is_empty() {
            block = block.child(
                div()
                    .text_color(muted)
                    .child("Sve je već na odredištu; nema se što vratiti."),
            );
        }
        block
    }
}

impl Render for RestoreView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let accounts: Vec<(i64, SharedString)> = self
            .accounts
            .iter()
            .map(|account| (account.id, account.name.clone().into()))
            .collect();
        let section = |title: &'static str| div().font_weight(FontWeight::SEMIBOLD).child(title);

        let mut form = div()
            .id("restore")
            .size_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .child(
                div()
                    .text_xl()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Vraćanje pošte na poslužitelj"),
            )
            .child(section("Iz arhive računa"))
            .child(self.choice(
                "source",
                accounts.clone(),
                self.source,
                |this, id| this.source = id,
                cx,
            ))
            .child(section("Na račun"))
            .child(self.choice(
                "destination",
                accounts,
                self.destination,
                |this, id| this.destination = id,
                cx,
            ))
            .child(div().text_sm().text_color(muted).child(
                "Poruke koje su već na odredištu se preskaču, pa se vraćanje može ponoviti.",
            ))
            .child(section("Što vratiti"))
            .child(self.choice(
                "scope",
                vec![
                    (
                        ScopeChoice::Current,
                        "Stanje pri zadnjoj sinkronizaciji".into(),
                    ),
                    (
                        ScopeChoice::Everything,
                        "Sve, i obrisano na poslužitelju".into(),
                    ),
                    (ScopeChoice::At, "Stanje na dan…".into()),
                ],
                self.scope,
                |this, scope| this.scope = scope,
                cx,
            ));
        if self.scope == ScopeChoice::At {
            form = form.child(div().w(px(360.)).child(Input::new(&self.at)));
        }
        if let Some((_, shown)) = &self.folder {
            form = form.child(section("Mape")).child(self.choice(
                "folders",
                vec![
                    (true, format!("Samo mapa {shown}").into()),
                    (false, "Sve mape računa".into()),
                ],
                self.only_folder,
                |this, only| this.only_folder = only,
                cx,
            ));
        }
        form = form
            .child(section("Vrati u podmapu (neobavezno)"))
            .child(div().w(px(360.)).child(Input::new(&self.into)))
            .child(div().text_sm().text_color(muted).child(
                "Prazno vraća u izvorne mape. Upisana mapa prima sve vraćene mape kao podmape.",
            ))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        Button::new("plan")
                            .label("Pripremi plan")
                            .disabled(self.working)
                            .on_click(cx.listener(|this, _, _, cx| this.start(false, cx))),
                    )
                    .child(
                        Button::new("close")
                            .ghost()
                            .label(if self.restored { "Zatvori" } else { "Odustani" })
                            .disabled(self.working)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(RestoreEvent::Closed))),
                    ),
            );
        if let Some(status) = &self.status {
            form = form.child(div().text_color(muted).child(status.clone()));
        }
        for problem in &self.problems {
            form = form.child(div().text_color(cx.theme().red).child(problem.clone()));
        }
        if let Some(rows) = self.plan.clone() {
            form = form.child(self.render_plan(&rows, cx));
        }
        form
    }
}

#[cfg(test)]
mod tests {
    // Not `super::*`: that would bring in GPUI's own `test` attribute.
    use super::parse_local_time;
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
}

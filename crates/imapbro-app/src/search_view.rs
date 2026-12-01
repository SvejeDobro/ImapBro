//! The advanced search, drawn over the window: the filters of a query as
//! fields to fill in, for those who would rather not type `from:` and
//! `since:`. What it makes is the same query text the search box takes.

use chrono::Datelike as _;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::date_picker::{DatePicker, DatePickerState};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{ActiveTheme as _, Icon};
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, IntoElement, ParentElement as _, Render,
    Styled as _, Window, div, px,
};
use imapbro_core::search::{Query, Term};
use jiff::civil::Date;

use crate::dialog::{self, Width};
use crate::driver::{self, Spot as _};
use crate::i18n::t;
use crate::when;

pub enum SearchEvent {
    /// Run this query: put it into the search box.
    Apply(String),
    Closed,
}

/// What the form holds, as text.
#[derive(Debug, Clone, Default, PartialEq)]
struct Fields {
    words: String,
    from: String,
    to: String,
    subject: String,
    file: String,
    has_attachment: bool,
    /// The first day wanted, already written as a query takes it.
    since: Option<String>,
    /// The day after the last one wanted, likewise.
    before: Option<String>,
}

/// Splits what was typed into a field into words, keeping a quoted phrase
/// whole.
fn pieces(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut piece = String::new();
    let mut quoted = false;
    for character in text.chars() {
        match character {
            '"' => {
                quoted = !quoted;
                piece.push(character);
            }
            space if space.is_whitespace() && !quoted => {
                if !piece.is_empty() {
                    found.push(std::mem::take(&mut piece));
                }
            }
            other => piece.push(other),
        }
    }
    if quoted {
        piece.push('"');
    }
    if !piece.is_empty() {
        found.push(piece);
    }
    found
}

/// The query text that asks for what the fields say.
fn compose(fields: &Fields) -> String {
    let mut parts = pieces(&fields.words);
    for (key, text) in [
        ("from", &fields.from),
        ("to", &fields.to),
        ("subject", &fields.subject),
        ("file", &fields.file),
    ] {
        parts.extend(
            pieces(text)
                .into_iter()
                .map(|piece| format!("{key}:{piece}")),
        );
    }
    if fields.has_attachment {
        parts.push("has:attachment".to_owned());
    }
    if let Some(day) = &fields.since {
        parts.push(format!("since:{day}"));
    }
    if let Some(day) = &fields.before {
        parts.push(format!("before:{day}"));
    }
    parts.join(" ")
}

/// Terms of a query as they are typed into a field.
fn typed(terms: &[Term]) -> String {
    terms
        .iter()
        .map(|term| {
            if term.exact {
                format!("\"{}\"", term.text)
            } else {
                term.text.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The day a query's midnight-UTC moment stands for.
fn day_of(utc_midnight: i64) -> Option<Date> {
    let day = chrono::DateTime::from_timestamp(utc_midnight, 0)?.date_naive();
    Date::new(
        i16::try_from(day.year()).ok()?,
        i8::try_from(day.month()).ok()?,
        i8::try_from(day.day()).ok()?,
    )
    .ok()
}

fn query_day(day: Date) -> String {
    when::query_date(
        i32::from(day.year()),
        day.month().unsigned_abs().into(),
        day.day().unsigned_abs().into(),
    )
}

/// Today on the user's wall.
fn today() -> Option<Date> {
    let now = when::now().date_naive();
    Date::new(
        i16::try_from(now.year()).ok()?,
        i8::try_from(now.month()).ok()?,
        i8::try_from(now.day()).ok()?,
    )
    .ok()
}

pub struct SearchView {
    words: Entity<InputState>,
    from: Entity<InputState>,
    to: Entity<InputState>,
    subject: Entity<InputState>,
    file: Entity<InputState>,
    has_attachment: bool,
    since: Entity<DatePickerState>,
    /// The last day wanted, itself included.
    until: Entity<DatePickerState>,
}

impl EventEmitter<SearchEvent> for SearchView {}

impl SearchView {
    /// `current` is what the search box holds; the form starts from it.
    pub fn new(current: &str, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let query = Query::parse(current).unwrap_or_default();
        let field =
            |text: String, hint: &'static str, window: &mut Window, cx: &mut Context<Self>| {
                cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder(hint)
                        .default_value(text)
                })
            };
        let words = field(
            typed(&query.anywhere),
            t!("words in the message"),
            window,
            cx,
        );
        let from = field(typed(&query.from), t!("name or address"), window, cx);
        let to = field(typed(&query.to), t!("name or address"), window, cx);
        let subject = field(
            typed(&query.subject),
            t!("words in the subject"),
            window,
            cx,
        );
        let file = field(typed(&query.file), t!("e.g. pdf, price list"), window, cx);
        let picker = |day: Option<Date>, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| {
                let mut state = DatePickerState::new(window, cx)
                    .date_format(when::date_format())
                    .first_day_of_week(jiff::civil::Weekday::Monday);
                if let Some(day) = day {
                    state.set_date(day, window, cx);
                }
                state
            })
        };
        let since = picker(query.since.and_then(day_of), window, cx);
        // The query says "before", the form says "to": a day earlier.
        let last = query
            .before
            .and_then(day_of)
            .and_then(|day| day.yesterday().ok());
        let until = picker(last, window, cx);
        Self {
            words,
            from,
            to,
            subject,
            file,
            has_attachment: query.has_attachment,
            since,
            until,
        }
    }

    fn fields(&self, cx: &Context<Self>) -> Fields {
        let text = |field: &Entity<InputState>| field.read(cx).value().trim().to_owned();
        let day = |picker: &Entity<DatePickerState>| {
            picker
                .read(cx)
                .date_time()
                .start()
                .map(|chosen| chosen.date())
        };
        Fields {
            words: text(&self.words),
            from: text(&self.from),
            to: text(&self.to),
            subject: text(&self.subject),
            file: text(&self.file),
            has_attachment: self.has_attachment,
            since: day(&self.since).map(query_day),
            before: day(&self.until)
                .and_then(|last| last.tomorrow().ok())
                .map(query_day),
        }
    }

    /// Sets the period to the days from `first` until today.
    fn period(&mut self, first: Option<Date>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(first) = first else {
            return;
        };
        self.since
            .update(cx, |since, cx| since.set_date(first, window, cx));
        // No last day: until now, whenever the search is run again.
        self.until = cx.new(|cx| {
            DatePickerState::new(window, cx)
                .date_format(when::date_format())
                .first_day_of_week(jiff::civil::Weekday::Monday)
        });
        cx.notify();
    }
}

impl Render for SearchView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let today = today();
        let quick = |id: &'static str, label: &'static str, first: Option<Date>| {
            driver::named(
                id,
                dialog::helper(id, label).on_click(
                    cx.listener(move |this, _, window, cx| this.period(first, window, cx)),
                ),
            )
        };
        let chosen = |picker: &Entity<DatePickerState>| {
            let day = picker.read(cx).date_time().start();
            day.map(|day| day.date().to_string()).unwrap_or_default()
        };
        driver::say("search-since", chosen(&self.since));
        driver::say("search-until", chosen(&self.until));
        let periods = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_3()
            .child(quick(
                "period-week",
                t!("Last 7 days"),
                today.and_then(|day| day.checked_sub(jiff::Span::new().days(6)).ok()),
            ))
            .child(quick(
                "period-month",
                t!("Last 30 days"),
                today.and_then(|day| day.checked_sub(jiff::Span::new().days(29)).ok()),
            ))
            .child(quick(
                "period-year",
                t!("This year"),
                today.and_then(|day| Date::new(day.year(), 1, 1).ok()),
            ));
        let dates = div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div().w(px(170.)).spot("search-since").child(
                            DatePicker::new(&self.since)
                                .cleanable(true)
                                .placeholder(t!("any day")),
                        ),
                    )
                    .child(div().text_sm().text_color(muted).child(t!("to")))
                    .child(
                        div().w(px(170.)).spot("search-until").child(
                            DatePicker::new(&self.until)
                                .cleanable(true)
                                .placeholder(t!("any day")),
                        ),
                    ),
            )
            .child(periods);

        let body = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(dialog::field(t!("Words"), Input::new(&self.words)))
            .child(dialog::field(t!("From"), Input::new(&self.from)))
            .child(dialog::field(t!("To or Cc"), Input::new(&self.to)))
            .child(dialog::field(t!("Subject"), Input::new(&self.subject)))
            .child(dialog::field(t!("Attachment name"), Input::new(&self.file)))
            .child(dialog::field(
                "",
                div().h(px(32.)).flex().items_center().child(driver::named(
                    "search-has-attachment",
                    Checkbox::new("search-has-attachment")
                        .label(t!("Only messages with an attachment"))
                        .checked(self.has_attachment)
                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                            this.has_attachment = *checked;
                            cx.notify();
                        })),
                )),
            ))
            .child(dialog::field(t!("Date from"), dates))
            .child(dialog::hint(
                t!(
                    "A message must match everything that is filled in. A word matches words \
                     that begin with it; put a phrase in quotes to find it as written."
                ),
                cx,
            ));

        dialog::frame(
            "advanced-search",
            Width::M,
            IconName::SlidersHorizontal,
            t!("Advanced search"),
        )
        .on_close(cx.listener(|_, _, _, cx| cx.emit(SearchEvent::Closed)))
        .body(body)
        .action(driver::named(
            "search-clear",
            Button::new("search-clear")
                .outline()
                .icon(Icon::new(IconName::Eraser))
                .label(t!("Clear the search"))
                .on_click(cx.listener(|_, _, _, cx| cx.emit(SearchEvent::Apply(String::new())))),
        ))
        .action(driver::named(
            "search-go",
            Button::new("search-go")
                .primary()
                .icon(Icon::new(IconName::Search))
                .label(t!("Search"))
                .on_click(cx.listener(|this, _, _, cx| {
                    let query = compose(&this.fields(cx));
                    cx.emit(SearchEvent::Apply(query));
                })),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::{Fields, compose, pieces, typed};
    use imapbro_core::search::Query;

    #[test]
    fn a_field_is_split_into_words_and_quoted_phrases() {
        assert_eq!(pieces("  ivan   horvat "), ["ivan", "horvat"]);
        assert_eq!(
            pieces("\"ponuda za servis\" hitno"),
            ["\"ponuda za servis\"", "hitno"]
        );
        // A quote left open is closed.
        assert_eq!(pieces("\"ponuda za"), ["\"ponuda za\""]);
        assert!(pieces("   ").is_empty());
    }

    #[test]
    fn the_form_writes_a_query_the_search_reads_back() {
        let fields = Fields {
            words: "ponuda".to_owned(),
            from: "ivan horvat".to_owned(),
            to: String::new(),
            subject: "\"godišnji izvještaj\"".to_owned(),
            file: "pdf".to_owned(),
            has_attachment: true,
            since: Some("1.10.2026".to_owned()),
            before: Some("2026-11-01".to_owned()),
        };
        let text = compose(&fields);
        assert_eq!(
            text,
            "ponuda from:ivan from:horvat subject:\"godišnji izvještaj\" file:pdf \
             has:attachment since:1.10.2026 before:2026-11-01"
        );
        let query = Query::parse(&text).unwrap();
        assert_eq!(typed(&query.anywhere), fields.words);
        assert_eq!(typed(&query.from), fields.from);
        assert_eq!(typed(&query.subject), fields.subject);
        assert_eq!(typed(&query.file), fields.file);
        assert!(query.has_attachment);
        assert!(query.since.is_some() && query.before.is_some());
        assert_eq!(compose(&Fields::default()), "");
    }
}

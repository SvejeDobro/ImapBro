//! The settings screen, drawn over the window: how the app looks, which
//! language it speaks, how it writes dates, and whether the open archive
//! syncs by itself.

use std::path::PathBuf;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::searchable_list::SearchableVec;
use gpui_kit::component::select::{Select, SelectEvent, SelectState};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _};
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, FontWeight, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, Styled as _, Subscription, Window, div,
    hsla, px,
};

use crate::i18n::{self, Language, t};
use crate::settings::Settings;
use crate::theme::{self, Appearance};
use crate::when::{self, DateStyle};

type Zones = SearchableVec<SharedString>;

pub enum SettingsEvent {
    Closed,
}

pub struct SettingsView {
    /// The open archive: syncing by the clock is set for each archive.
    dir: PathBuf,
    /// The time zones to choose from; the first stands for the system's.
    zones: Entity<SelectState<Zones>>,
    _subscription: Subscription,
}

impl EventEmitter<SettingsEvent> for SettingsView {}

impl SettingsView {
    pub fn new(dir: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let system: SharedString = t!("As the system").into();
        let mut names = vec![system.clone()];
        names.extend(when::zone_names().into_iter().map(SharedString::from));
        let chosen = when::zone_name()
            .and_then(|name| names.iter().position(|known| known.as_ref() == name))
            .unwrap_or(0);
        let zones = cx.new(|cx| {
            SelectState::new(
                Zones::new(names),
                Some(gpui_kit::component::IndexPath::default().row(chosen)),
                window,
                cx,
            )
            .searchable(true)
        });
        let _subscription = cx.subscribe(&zones, move |_, _, event: &SelectEvent<Zones>, cx| {
            let SelectEvent::Confirm(choice) = event;
            let name = choice
                .as_ref()
                .filter(|choice| **choice != system)
                .map(|choice| choice.to_string());
            when::set_zone(name.as_deref());
            let mut settings = Settings::load();
            settings.time_zone = name;
            settings.save();
            cx.refresh_windows();
        });
        Self {
            dir,
            zones,
            _subscription,
        }
    }
}

impl Render for SettingsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let section =
            |title: &'static str| div().pt_2().font_weight(FontWeight::SEMIBOLD).child(title);

        // Light or dark.
        let mut looks = div().flex().items_center().gap_2();
        for choice in Appearance::ALL {
            let label = match choice {
                Appearance::System => t!("As the system"),
                Appearance::Light => t!("Light"),
                Appearance::Dark => t!("Dark"),
            };
            let button = Button::new(SharedString::from(format!(
                "appearance-{}",
                choice.code().unwrap_or("system")
            )))
            .small()
            .label(label);
            looks = looks.child(
                if theme::appearance() == choice {
                    button.primary()
                } else {
                    button
                }
                .on_click(cx.listener(move |_, _, window, cx| {
                    theme::set(choice, Some(window), cx);
                    let mut settings = Settings::load();
                    settings.appearance = choice.code().map(str::to_owned);
                    settings.save();
                    cx.notify();
                })),
            );
        }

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

        let mut dates = div().flex().flex_wrap().items_center().gap_2();
        for choice in DateStyle::ALL {
            let label = choice.example().unwrap_or(t!("As the language"));
            let button = Button::new(SharedString::from(format!(
                "date-style-{}",
                choice.code().unwrap_or("language")
            )))
            .small()
            .label(label);
            dates = dates.child(
                if when::style() == choice {
                    button.primary()
                } else {
                    button
                }
                .on_click(move |_, _, cx| {
                    when::set_style(choice);
                    let mut settings = Settings::load();
                    settings.date_format = choice.code().map(str::to_owned);
                    settings.save();
                    cx.refresh_windows();
                }),
            );
        }

        // Syncing by the clock, for this archive.
        let mut settings = Settings::load();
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
                    let mut settings = Settings::load();
                    settings.archive(&dir).auto_sync_minutes = minutes;
                    settings.save();
                    cx.notify();
                })),
            );
        }
        let dir = self.dir.clone();

        let body = div()
            .id("settings-body")
            .size_full()
            .p_4()
            .flex()
            .flex_col()
            .gap_2()
            .child(section(t!("Appearance")).pt_0())
            .child(looks)
            .child(section(t!("Language")))
            .child(languages)
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(t!("Some texts change only after the app is restarted.")),
            )
            .child(section(t!("Dates")))
            .child(dates)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .flex_none()
                            .text_sm()
                            .text_color(muted)
                            .child(t!("Time zone:")),
                    )
                    .child(
                        div().w(px(300.)).child(
                            Select::new(&self.zones)
                                .search_placeholder(t!("Find a time zone"))
                                .menu_max_h(px(260.)),
                        ),
                    ),
            )
            .child(div().text_xs().text_color(muted).child(t!(
                "Dates are shown, and read where you type them, in this form and in this time zone."
            )))
            .child(section(t!("Automatic sync")))
            .child(clock)
            .child(
                Checkbox::new("sync-on-start")
                    .label(t!("Also sync when the app starts"))
                    .checked(chosen.sync_on_start)
                    .on_click(cx.listener(move |_, checked: &bool, _, cx| {
                        let mut settings = Settings::load();
                        settings.archive(&dir).sync_on_start = *checked;
                        settings.save();
                        cx.notify();
                    })),
            )
            .child(div().text_xs().text_color(muted).child(t!(
                "This is set for the archive that is open. The archive is synced by itself \
                 only while ImapBro is open. A sync that starts by itself shows its progress \
                 in the bar at the bottom of the window."
            )));

        let card = div()
            .w(px(620.))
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
                            .child(t!("Settings")),
                    )
                    .child(
                        Button::new("settings-close")
                            .xsmall()
                            .icon(Icon::new(IconName::X))
                            .label(t!("Close"))
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(SettingsEvent::Closed))),
                    ),
            )
            .child(div().flex_1().min_h_0().child(body.overflow_y_scrollbar()));

        div()
            .id("settings")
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

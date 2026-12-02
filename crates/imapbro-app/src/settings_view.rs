//! The settings screen, drawn over the window: how the app looks, which
//! language it speaks, how it writes dates, and whether the open archive
//! syncs by itself. Every change applies at once; there is nothing to save.

use std::path::PathBuf;

use gpui_kit::assets::IconName;
use gpui_kit::component::searchable_list::SearchableVec;
use gpui_kit::component::select::{Select, SelectEvent, SelectState};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{ActiveTheme as _, IndexPath};
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, IntoElement, ParentElement as _, Render,
    SharedString, Styled as _, Subscription, Window, div, px,
};

use crate::dialog::{self, Width};
use crate::i18n::{self, Language, t};
use crate::settings::Settings;
use crate::theme::{self, Appearance};
use crate::when::{self, DateStyle};

type Zones = SearchableVec<SharedString>;
type Choices = Vec<SharedString>;

/// How wide the selects at the right of a row are.
const SELECT_WIDTH: f32 = 240.;

/// How often an archive can sync by itself, in minutes; `None` is never.
const INTERVALS: [Option<u32>; 5] = [None, Some(15), Some(30), Some(60), Some(180)];

fn interval_label(minutes: Option<u32>) -> &'static str {
    match minutes {
        None => t!("Off"),
        Some(15) => t!("Every 15 minutes"),
        Some(30) => t!("Every 30 minutes"),
        Some(60) => t!("Every hour"),
        Some(_) => t!("Every 3 hours"),
    }
}

/// A date style as its entry in the list names it: by an example.
fn style_label(style: DateStyle) -> SharedString {
    match style.example() {
        Some(example) => example.into(),
        None => {
            let example = match i18n::language() {
                Language::English => "2026-11-28",
                Language::Croatian => "28.11.2026.",
                Language::German => "28.11.2026",
            };
            format!("{} · {example}", t!("As the language")).into()
        }
    }
}

pub enum SettingsEvent {
    Closed,
}

pub struct SettingsView {
    /// The open archive: syncing by the clock is set for each archive.
    dir: PathBuf,
    /// The time zones to choose from; the first stands for the system's.
    zones: Entity<SelectState<Zones>>,
    styles: Entity<SelectState<Choices>>,
    intervals: Entity<SelectState<Choices>>,
    /// The languages, each by its own name: a list, since there will be
    /// more of them than fit side by side.
    languages: Entity<SelectState<Choices>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<SettingsEvent> for SettingsView {}

impl SettingsView {
    pub fn new(dir: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let row = |row: usize| Some(IndexPath::default().row(row));

        let system: SharedString = t!("As the system").into();
        let mut names = vec![system.clone()];
        names.extend(when::zone_names().into_iter().map(SharedString::from));
        let chosen = when::zone_name()
            .and_then(|name| names.iter().position(|known| known.as_ref() == name))
            .unwrap_or(0);
        let zones = cx.new(|cx| {
            SelectState::new(Zones::new(names), row(chosen), window, cx).searchable(true)
        });

        let style_labels: Choices = DateStyle::ALL.into_iter().map(style_label).collect();
        let chosen = DateStyle::ALL
            .iter()
            .position(|style| *style == when::style())
            .unwrap_or(0);
        let styles = cx.new(|cx| SelectState::new(style_labels.clone(), row(chosen), window, cx));

        let interval_labels: Choices = INTERVALS
            .into_iter()
            .map(|minutes| interval_label(minutes).into())
            .collect();
        let current = Settings::load().archive(&dir).auto_sync_minutes;
        let chosen = INTERVALS
            .iter()
            .position(|minutes| *minutes == current)
            .unwrap_or(0);
        let intervals =
            cx.new(|cx| SelectState::new(interval_labels.clone(), row(chosen), window, cx));

        let language_names: Choices = Language::ALL
            .into_iter()
            .map(|language| language.name().into())
            .collect();
        let chosen = Language::ALL
            .iter()
            .position(|language| *language == i18n::language())
            .unwrap_or(0);
        let languages =
            cx.new(|cx| SelectState::new(language_names.clone(), row(chosen), window, cx));

        let _subscriptions = vec![
            cx.subscribe(&languages, move |_, _, event: &SelectEvent<Choices>, cx| {
                let SelectEvent::Confirm(Some(choice)) = event else {
                    return;
                };
                let Some(language) = Language::ALL
                    .into_iter()
                    .find(|language| language.name() == choice.as_ref())
                else {
                    return;
                };
                i18n::set_language(language);
                let mut settings = Settings::load();
                settings.language = Some(language.code().to_owned());
                settings.save();
                // The menu of the icon in the notification area is the
                // system's and has to be made again to change its words.
                crate::tray::apply(cx);
                cx.refresh_windows();
            }),
            cx.subscribe(&zones, move |_, _, event: &SelectEvent<Zones>, cx| {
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
            }),
            cx.subscribe(&styles, move |_, _, event: &SelectEvent<Choices>, cx| {
                let SelectEvent::Confirm(Some(choice)) = event else {
                    return;
                };
                let Some(style) = style_labels
                    .iter()
                    .position(|label| label == choice)
                    .and_then(|index| DateStyle::ALL.get(index).copied())
                else {
                    return;
                };
                when::set_style(style);
                let mut settings = Settings::load();
                settings.date_format = style.code().map(str::to_owned);
                settings.save();
                cx.refresh_windows();
            }),
            cx.subscribe(
                &intervals,
                move |this, _, event: &SelectEvent<Choices>, cx| {
                    let SelectEvent::Confirm(Some(choice)) = event else {
                        return;
                    };
                    let Some(minutes) = interval_labels
                        .iter()
                        .position(|label| label == choice)
                        .and_then(|index| INTERVALS.get(index).copied())
                    else {
                        return;
                    };
                    let mut settings = Settings::load();
                    settings.archive(&this.dir).auto_sync_minutes = minutes;
                    settings.save();
                    cx.notify();
                },
            ),
        ];
        Self {
            dir,
            zones,
            styles,
            intervals,
            languages,
            _subscriptions,
        }
    }
}

impl Render for SettingsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let chosen_look = theme::appearance();
        let looks = dialog::segmented(
            "appearance",
            Appearance::ALL.into_iter().map(|choice| {
                let label = match choice {
                    Appearance::System => t!("As the system"),
                    Appearance::Light => t!("Light"),
                    Appearance::Dark => t!("Dark"),
                };
                (label.into(), choice == chosen_look)
            }),
            |index, window, cx| {
                let Some(choice) = Appearance::ALL.get(index).copied() else {
                    return;
                };
                theme::set(choice, Some(window), cx);
                let mut settings = Settings::load();
                settings.appearance = choice.code().map(str::to_owned);
                settings.save();
                cx.refresh_windows();
            },
            cx,
        );

        let on_start = Settings::load().archive(&self.dir).sync_on_start;
        let dir = self.dir.clone();
        let start_switch = Switch::new("sync-on-start")
            .checked(on_start)
            .on_click(cx.listener(move |_, checked: &bool, _, cx| {
                let mut settings = Settings::load();
                settings.archive(&dir).sync_on_start = *checked;
                settings.save();
                cx.notify();
            }));

        let to_tray = Settings::load().minimize_to_tray;
        let tray_switch = Switch::new("minimize-to-tray")
            .checked(to_tray)
            .on_click(cx.listener(|_, checked: &bool, _, cx| {
                let mut settings = Settings::load();
                settings.minimize_to_tray = *checked;
                settings.save();
                crate::tray::apply(cx);
                cx.notify();
            }));
        // The registry says whether it is on; see `autostart.rs`.
        let with_windows = Switch::new("start-with-windows")
            .checked(crate::autostart::is_on())
            .on_click(cx.listener(|_, checked: &bool, _, cx| {
                if let Err(error) = crate::autostart::set(*checked) {
                    crate::log::problem("starting with Windows", &error);
                }
                cx.notify();
            }));
        // Only Windows has the notification area the icon lives in.
        let window_section = cfg!(windows).then(|| {
            dialog::section(t!("Window")).child(
                dialog::group(cx)
                    .child(dialog::group_row(
                        t!("Minimize to the notification area"),
                        Some(
                            t!("A minimized window leaves the taskbar and stays as an icon beside the clock. Mail is still archived by itself, as set above.")
                                .into(),
                        ),
                        tray_switch,
                        true,
                        cx,
                    ))
                    .child(dialog::group_row(
                        t!("Start with Windows"),
                        Some(
                            t!("ImapBro starts when you sign in to Windows. With the icon in the notification area it starts there, without a window.")
                                .into(),
                        ),
                        with_windows,
                        false,
                        cx,
                    )),
            )
        });

        let muted = cx.theme().muted_foreground;
        let body = dialog::sections()
            .child(
                dialog::section(t!("Appearance and language")).child(
                    dialog::group(cx)
                        .child(dialog::group_row(t!("Theme"), None, looks, true, cx))
                        .child(dialog::group_row(
                            t!("Language"),
                            Some(t!("Some texts change only after the app is restarted.").into()),
                            div()
                                .w(px(SELECT_WIDTH))
                                .child(Select::new(&self.languages)),
                            false,
                            cx,
                        )),
                ),
            )
            .child(
                dialog::section(t!("Dates")).child(
                    dialog::group(cx)
                        .child(dialog::group_row(
                            t!("Date form"),
                            Some(
                                t!("Dates are shown this way, and read so where you type them.")
                                    .into(),
                            ),
                            div().w(px(SELECT_WIDTH)).child(Select::new(&self.styles)),
                            true,
                            cx,
                        ))
                        .child(dialog::group_row(
                            t!("Time zone"),
                            None,
                            div().w(px(SELECT_WIDTH)).child(
                                Select::new(&self.zones)
                                    .search_placeholder(t!("Find a time zone"))
                                    .menu_max_h(px(260.)),
                            ),
                            false,
                            cx,
                        )),
                ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_baseline()
                            .gap_2()
                            .child(dialog::section_title(t!("Automatic archiving")))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(t!("for the archive that is open")),
                            ),
                    )
                    .child(
                        dialog::group(cx)
                            .child(dialog::group_row(
                                t!("How often"),
                                Some(
                                    t!("Mail is archived by itself only while ImapBro is open.")
                                        .into(),
                                ),
                                div()
                                    .w(px(SELECT_WIDTH))
                                    .child(Select::new(&self.intervals)),
                                true,
                                cx,
                            ))
                            .child(dialog::group_row(
                                t!("Also archive mail when the app starts"),
                                Some(
                                    t!("Progress is shown in the bar at the bottom of the window.")
                                        .into(),
                                ),
                                start_switch,
                                false,
                                cx,
                            )),
                    ),
            )
            .children(window_section);

        dialog::frame("settings", Width::M, IconName::Settings, t!("Settings"))
            .on_close(cx.listener(|_, _, _, cx| cx.emit(SettingsEvent::Closed)))
            .body(body)
    }
}

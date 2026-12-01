//! How the app writes and reads dates: in the form and in the time zone the
//! user chose on the settings screen, or else as the language and the system
//! have it.

use std::sync::RwLock;
use std::sync::atomic::{AtomicU8, Ordering};

use chrono::{DateTime, FixedOffset, Local, NaiveDateTime, TimeZone as _};

use crate::i18n::{self, Language};

/// The order and the separators of a written date.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DateStyle {
    /// As the app's language writes dates.
    Language,
    /// 28.11.2026
    Dots,
    /// 2026-11-28
    Iso,
    /// 28/11/2026
    Slashes,
    /// 11/28/2026
    American,
}

impl DateStyle {
    pub const ALL: [Self; 5] = [
        Self::Language,
        Self::Dots,
        Self::Iso,
        Self::Slashes,
        Self::American,
    ];

    /// The code the style goes by in the settings; `None` is the language's.
    pub fn code(self) -> Option<&'static str> {
        match self {
            Self::Language => None,
            Self::Dots => Some("dmy-dots"),
            Self::Iso => Some("iso"),
            Self::Slashes => Some("dmy-slashes"),
            Self::American => Some("mdy-slashes"),
        }
    }

    pub fn from_code(code: Option<&str>) -> Self {
        Self::ALL
            .into_iter()
            .find(|style| style.code() == code)
            .unwrap_or(Self::Language)
    }

    /// What the style looks like, for where it is chosen. The language's own
    /// has no example: its name says what it is.
    pub fn example(self) -> Option<&'static str> {
        match self {
            Self::Language => None,
            Self::Dots => Some("28.11.2026"),
            Self::Iso => Some("2026-11-28"),
            Self::Slashes => Some("28/11/2026"),
            Self::American => Some("11/28/2026"),
        }
    }
}

static STYLE: AtomicU8 = AtomicU8::new(0);

pub fn style() -> DateStyle {
    DateStyle::ALL
        .get(usize::from(STYLE.load(Ordering::Relaxed)))
        .copied()
        .unwrap_or(DateStyle::Language)
}

pub fn set_style(style: DateStyle) {
    let number = DateStyle::ALL
        .iter()
        .position(|known| *known == style)
        .unwrap_or(0);
    STYLE.store(number as u8, Ordering::Relaxed);
}

/// How a day is written, for `chrono` and for the date picker alike.
pub fn date_format() -> &'static str {
    match style() {
        DateStyle::Language => match i18n::language() {
            Language::English => "%Y-%m-%d",
            Language::Croatian => "%d.%m.%Y.",
            Language::German => "%d.%m.%Y",
        },
        DateStyle::Dots => "%d.%m.%Y",
        DateStyle::Iso => "%Y-%m-%d",
        DateStyle::Slashes => "%d/%m/%Y",
        DateStyle::American => "%m/%d/%Y",
    }
}

/// How a date and time are written, for `chrono`.
pub fn date_time_format() -> &'static str {
    match style() {
        DateStyle::Language => i18n::date_time_format(),
        DateStyle::Dots => "%d.%m.%Y %H:%M",
        DateStyle::Iso => "%Y-%m-%d %H:%M",
        DateStyle::Slashes => "%d/%m/%Y %H:%M",
        DateStyle::American => "%m/%d/%Y %H:%M",
    }
}

/// How a date and time of the current year are written where room is
/// short: without the year.
pub fn short_date_time_format() -> &'static str {
    match style() {
        DateStyle::Language => i18n::short_date_time_format(),
        DateStyle::Dots => "%d.%m. %H:%M",
        DateStyle::Iso => "%m-%d %H:%M",
        DateStyle::Slashes => "%d/%m %H:%M",
        DateStyle::American => "%m/%d %H:%M",
    }
}

/// The forms in which a typed day is understood: the chosen one first, then
/// the ones that cannot be mistaken for another.
pub fn typed_date_formats() -> Vec<&'static str> {
    let mut formats = vec![date_format(), "%d.%m.%Y.", "%d.%m.%Y", "%Y-%m-%d"];
    formats.dedup();
    formats
}

/// A day as the search understands it in a query. A day written with
/// slashes could be read two ways, so those styles write it the ISO way.
pub fn query_date(year: i32, month: u32, day: u32) -> String {
    match style() {
        DateStyle::Iso | DateStyle::Slashes | DateStyle::American => {
            format!("{year:04}-{month:02}-{day:02}")
        }
        DateStyle::Language | DateStyle::Dots => format!("{day}.{month}.{year}"),
    }
}

/// The chosen time zone; `None` is the system's.
static ZONE: RwLock<Option<(String, jiff::tz::TimeZone)>> = RwLock::new(None);

/// Chooses the time zone by its name, such as `Europe/Zagreb`. `None`, or a
/// name that is not known, is the system's zone.
pub fn set_zone(name: Option<&str>) {
    let zone = name.and_then(|name| {
        jiff::tz::TimeZone::get(name)
            .ok()
            .map(|zone| (name.to_owned(), zone))
    });
    if let Ok(mut chosen) = ZONE.write() {
        *chosen = zone;
    }
}

/// The name of the chosen zone; `None` is the system's.
pub fn zone_name() -> Option<String> {
    ZONE.read()
        .ok()
        .and_then(|chosen| chosen.as_ref().map(|(name, _)| name.clone()))
}

/// The time zones that can be chosen, by name.
pub fn zone_names() -> Vec<String> {
    let mut names: Vec<String> = jiff::tz::db()
        .available()
        .map(|name| name.as_str().to_owned())
        .filter(|name| name.contains('/') || name == "UTC")
        .collect();
    names.sort();
    names
}

fn chosen_zone() -> Option<jiff::tz::TimeZone> {
    ZONE.read()
        .ok()
        .and_then(|chosen| chosen.as_ref().map(|(_, zone)| zone.clone()))
}

/// A moment as the clock on the user's wall shows it.
pub fn at(unix_seconds: i64) -> Option<DateTime<FixedOffset>> {
    match chosen_zone() {
        None => Local
            .timestamp_opt(unix_seconds, 0)
            .single()
            .map(|time| time.fixed_offset()),
        Some(zone) => {
            let offset = jiff::Timestamp::from_second(unix_seconds)
                .ok()?
                .to_zoned_datetime(zone)
                .offset()
                .seconds();
            FixedOffset::east_opt(offset)?
                .timestamp_opt(unix_seconds, 0)
                .single()
        }
    }
}

pub fn now() -> DateTime<FixedOffset> {
    let now = Local::now();
    at(now.timestamp()).unwrap_or_else(|| now.fixed_offset())
}

/// The moment a clock on the user's wall shows this date and time; the
/// earlier one where a clock shows it twice.
pub fn from_wall(time: NaiveDateTime) -> Option<i64> {
    use chrono::{Datelike as _, Timelike as _};
    match chosen_zone() {
        None => time
            .and_local_timezone(Local)
            .earliest()
            .map(|local| local.timestamp()),
        Some(zone) => {
            let date = jiff::civil::Date::new(
                i16::try_from(time.year()).ok()?,
                i8::try_from(time.month()).ok()?,
                i8::try_from(time.day()).ok()?,
            )
            .ok()?;
            let clock = jiff::civil::Time::new(
                i8::try_from(time.hour()).ok()?,
                i8::try_from(time.minute()).ok()?,
                i8::try_from(time.second()).ok()?,
                0,
            )
            .ok()?;
            let zoned = date.to_datetime(clock).to_zoned_datetime(zone).ok()?;
            Some(zoned.timestamp().as_second())
        }
    }
}

/// The search reads a day in a query as midnight UTC; this moves such a
/// moment to the start of the same day on the user's wall.
pub fn day_from_utc(utc_midnight: i64) -> Option<i64> {
    from_wall(DateTime::from_timestamp(utc_midnight, 0)?.naive_utc())
}

#[cfg(test)]
mod tests {
    use super::{DateStyle, at, day_from_utc, set_zone, zone_names};

    #[test]
    fn the_choice_of_date_style_survives_the_settings() {
        for style in DateStyle::ALL {
            assert_eq!(DateStyle::from_code(style.code()), style);
        }
        assert_eq!(DateStyle::from_code(Some("runes")), DateStyle::Language);
    }

    /// One test for everything that sets the zone, which is one for the
    /// whole program.
    #[test]
    fn a_chosen_zone_decides_what_the_clock_shows_and_when_a_day_starts() {
        assert!(zone_names().iter().any(|name| name == "Europe/Zagreb"));

        set_zone(Some("Europe/Zagreb"));
        // 2026-07-01 10:00 UTC is noon in Zagreb in summer.
        let summer = at(1_782_900_000).unwrap();
        assert_eq!(
            summer.format("%Y-%m-%d %H:%M").to_string(),
            "2026-07-01 12:00"
        );
        // Midnight in Zagreb on 1 January is 23:00 UTC the day before.
        assert_eq!(day_from_utc(1_767_225_600), Some(1_767_222_000));

        set_zone(Some("UTC"));
        assert_eq!(day_from_utc(1_767_225_600), Some(1_767_225_600));

        // An unknown name falls back to the system's zone.
        set_zone(Some("Mars/Olympus"));
        assert_eq!(super::zone_name(), None);
        set_zone(None);
    }
}

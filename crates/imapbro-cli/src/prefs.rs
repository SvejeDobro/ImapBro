//! The date form and the time zone the user chose in the desktop app, so
//! that this program writes and reads dates the same way.
//!
//! They live in the app's settings file, which this program only reads. A
//! file that is missing or cannot be read means the defaults: dates as
//! `2026-11-28` and the system's time zone.

use std::path::PathBuf;
use std::sync::OnceLock;

use chrono::{DateTime, FixedOffset, Local, NaiveDateTime, TimeZone as _};

/// Environment variable naming the settings file, as the app has it.
const SETTINGS_VARIABLE: &str = "IMAPBRO_SETTINGS";

struct Prefs {
    /// How a date and time are written, for `chrono`. Every form is as wide
    /// as the others, so columns line up whichever is chosen.
    date_time_format: &'static str,
    /// `None` is the system's zone.
    zone: Option<jiff::tz::TimeZone>,
}

fn settings_path() -> PathBuf {
    if let Some(path) = std::env::var_os(SETTINGS_VARIABLE) {
        return PathBuf::from(path);
    }
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .unwrap_or_else(std::env::temp_dir);
    base.join("ImapBro").join("settings.json")
}

/// The form a code of the app's `when::DateStyle` stands for. The app's
/// "as the language" is this program's English: the ISO form.
fn format_of(code: Option<&str>) -> &'static str {
    match code {
        Some("dmy-dots") => "%d.%m.%Y %H:%M",
        Some("dmy-slashes") => "%d/%m/%Y %H:%M",
        Some("mdy-slashes") => "%m/%d/%Y %H:%M",
        _ => "%Y-%m-%d %H:%M",
    }
}

fn read(json: &[u8]) -> Prefs {
    let settings: serde_json::Value = serde_json::from_slice(json).unwrap_or_default();
    let text = |key: &str| settings.get(key).and_then(|value| value.as_str());
    Prefs {
        date_time_format: format_of(text("date_format")),
        zone: text("time_zone").and_then(|name| jiff::tz::TimeZone::get(name).ok()),
    }
}

fn prefs() -> &'static Prefs {
    static PREFS: OnceLock<Prefs> = OnceLock::new();
    PREFS.get_or_init(|| read(&std::fs::read(settings_path()).unwrap_or_default()))
}

fn at_in(prefs: &Prefs, unix_seconds: i64) -> Option<DateTime<FixedOffset>> {
    match &prefs.zone {
        None => Local
            .timestamp_opt(unix_seconds, 0)
            .single()
            .map(|time| time.fixed_offset()),
        Some(zone) => {
            let offset = jiff::Timestamp::from_second(unix_seconds)
                .ok()?
                .to_zoned_datetime(zone.clone())
                .offset()
                .seconds();
            FixedOffset::east_opt(offset)?
                .timestamp_opt(unix_seconds, 0)
                .single()
        }
    }
}

fn from_wall_in(prefs: &Prefs, time: NaiveDateTime) -> Option<i64> {
    use chrono::{Datelike as _, Timelike as _};
    match &prefs.zone {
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
            let zoned = date
                .to_datetime(clock)
                .to_zoned_datetime(zone.clone())
                .ok()?;
            Some(zoned.timestamp().as_second())
        }
    }
}

/// A moment as the user's clock shows it, written in the user's form.
pub fn written(unix_seconds: i64) -> Option<String> {
    let prefs = prefs();
    at_in(prefs, unix_seconds).map(|time| time.format(prefs.date_time_format).to_string())
}

/// The moment the user's clock shows this date and time; the earlier one
/// where a clock shows it twice.
pub fn from_wall(time: NaiveDateTime) -> Option<i64> {
    from_wall_in(prefs(), time)
}

/// The search reads a day in a query as midnight UTC; this moves such a
/// moment to the start of the same day on the user's clock.
pub fn day_from_utc(utc_midnight: i64) -> Option<i64> {
    from_wall(DateTime::from_timestamp(utc_midnight, 0)?.naive_utc())
}

#[cfg(test)]
mod tests {
    use super::{at_in, from_wall_in, read};

    #[test]
    fn the_apps_settings_decide_the_form_and_the_zone() {
        let prefs = read(br#"{"date_format": "dmy-dots", "time_zone": "Europe/Zagreb"}"#);
        // 2026-07-01 10:00 UTC is noon in Zagreb in summer.
        let summer = at_in(&prefs, 1_782_900_000).unwrap();
        assert_eq!(
            summer.format(prefs.date_time_format).to_string(),
            "01.07.2026 12:00"
        );
        // Midnight in Zagreb on 1 January is 23:00 UTC the day before.
        let midnight = chrono::DateTime::from_timestamp(1_767_225_600, 0)
            .unwrap()
            .naive_utc();
        assert_eq!(from_wall_in(&prefs, midnight), Some(1_767_222_000));
    }

    #[test]
    fn settings_that_say_nothing_or_nonsense_mean_the_defaults() {
        for json in [
            &b""[..],
            b"not json",
            br#"{"date_format": null, "time_zone": "Mars/Olympus"}"#,
        ] {
            let prefs = read(json);
            assert_eq!(prefs.date_time_format, "%Y-%m-%d %H:%M");
            assert!(prefs.zone.is_none());
        }
    }
}

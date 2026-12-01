//! The app's text in the user's language.
//!
//! Text is written in the code in English, inside `t!`, and that English is
//! also the key under which a translation is looked up:
//!
//! ```ignore
//! t!("Close")
//! t!("Copying: {copied} of {total}", copied = a, total = b)
//! ```
//!
//! A translation is a JSON file of `"English": "translation"` pairs in
//! `locales/<language>/`, built into the program. A text without a
//! translation is shown in English; a test keeps every language's files
//! complete and free of leftovers. Values are put in by name, so a translation may
//! order them as its grammar likes.

use std::collections::HashMap;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, Ordering};

/// Environment variable that sets the language (`en`, `hr`, `de`), for trying the
/// app in one without changing the settings.
const LANGUAGE_VARIABLE: &str = "IMAPBRO_LANG";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Language {
    English,
    Croatian,
    German,
}

impl Language {
    /// In the order of their own names, as a list to choose from shows them.
    pub const ALL: [Self; 3] = [Self::German, Self::English, Self::Croatian];

    /// The code the language goes by in settings and locale names.
    pub fn code(self) -> &'static str {
        match self {
            Self::English => "en",
            Self::Croatian => "hr",
            Self::German => "de",
        }
    }

    /// The language's own name, as shown where it is chosen.
    pub fn name(self) -> &'static str {
        match self {
            Self::English => "English",
            Self::Croatian => "Hrvatski",
            Self::German => "Deutsch",
        }
    }

    /// The language a code or a locale name such as `hr-HR` stands for.
    pub fn from_code(code: &str) -> Option<Self> {
        let language = code
            .split(['-', '_', '.'])
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        Self::ALL.into_iter().find(|known| known.code() == language)
    }
}

static CURRENT: AtomicU8 = AtomicU8::new(0);

pub fn language() -> Language {
    match CURRENT.load(Ordering::Relaxed) {
        1 => Language::Croatian,
        2 => Language::German,
        _ => Language::English,
    }
}

pub fn set_language(language: Language) {
    let number = match language {
        Language::English => 0,
        Language::Croatian => 1,
        Language::German => 2,
    };
    CURRENT.store(number, Ordering::Relaxed);
}

/// Picks the language at start-up: the one asked for in the environment, or
/// the one in the settings, or the system's if the app speaks it, or English.
pub fn choose_language(from_settings: Option<&str>) {
    let from_environment = std::env::var(LANGUAGE_VARIABLE).ok();
    let chosen = from_environment
        .as_deref()
        .and_then(Language::from_code)
        .or_else(|| from_settings.and_then(Language::from_code))
        .or_else(|| {
            sys_locale::get_locale()
                .as_deref()
                .and_then(Language::from_code)
        })
        .unwrap_or(Language::English);
    set_language(chosen);
}

/// The Croatian files. A text may be in more than one of them, as long as
/// they agree.
const CROATIAN: [&str; 6] = [
    include_str!("../locales/hr/transfer.json"),
    include_str!("../locales/hr/main.json"),
    include_str!("../locales/hr/accounts.json"),
    include_str!("../locales/hr/archive.json"),
    include_str!("../locales/hr/restore.json"),
    include_str!("../locales/hr/jobs.json"),
];

/// The German files, as the Croatian ones.
const GERMAN: [&str; 6] = [
    include_str!("../locales/de/transfer.json"),
    include_str!("../locales/de/main.json"),
    include_str!("../locales/de/accounts.json"),
    include_str!("../locales/de/archive.json"),
    include_str!("../locales/de/restore.json"),
    include_str!("../locales/de/jobs.json"),
];

/// The files of a language that is a translation.
fn files(language: Language) -> Option<&'static [&'static str]> {
    match language {
        Language::English => None,
        Language::Croatian => Some(&CROATIAN),
        Language::German => Some(&GERMAN),
    }
}

fn read(files: &[&str]) -> HashMap<String, String> {
    let mut table = HashMap::new();
    for file in files {
        let pairs: HashMap<String, String> =
            serde_json::from_str(file).expect("a translation file is not valid JSON");
        table.extend(pairs);
    }
    table
}

type Table = HashMap<&'static str, &'static str>;

fn table(files: &[&str]) -> Table {
    read(files)
        .into_iter()
        // Built once and needed for as long as the program runs.
        .map(|(english, translation)| (&*english.leak(), &*translation.leak()))
        .collect()
}

/// The texts of a language that is a translation, read when first asked for.
fn translation(language: Language) -> Option<&'static Table> {
    static CROATIAN_TABLE: OnceLock<Table> = OnceLock::new();
    static GERMAN_TABLE: OnceLock<Table> = OnceLock::new();
    let files = files(language)?;
    let kept = match language {
        Language::English => return None,
        Language::Croatian => &CROATIAN_TABLE,
        Language::German => &GERMAN_TABLE,
    };
    Some(kept.get_or_init(|| table(files)))
}

/// `text` in the current language, or as it is if there is no translation.
pub fn tr(text: &'static str) -> &'static str {
    translation(language())
        .and_then(|table| table.get(text).copied())
        .unwrap_or(text)
}

/// Puts `values` into `text` where it names them in braces. The text is
/// gone through once, so a value that itself holds braces stays as it is.
pub fn fill(text: &str, values: &[(&str, String)]) -> String {
    let mut filled = String::with_capacity(text.len() + 16);
    let mut rest = text;
    while let Some(start) = rest.find('{') {
        filled.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let named = after.find('}').and_then(|end| {
            let value = values.iter().find(|(name, _)| *name == &after[..end])?;
            Some((end, &value.1))
        });
        match named {
            Some((end, value)) => {
                filled.push_str(value);
                rest = &after[end + 1..];
            }
            None => {
                filled.push('{');
                rest = after;
            }
        }
    }
    filled.push_str(rest);
    filled
}

/// How a date and time are written, for `chrono`.
pub fn date_time_format() -> &'static str {
    match language() {
        Language::English => "%Y-%m-%d %H:%M",
        Language::Croatian => "%d.%m.%Y. %H:%M",
        Language::German => "%d.%m.%Y %H:%M",
    }
}

/// How a date and time of the current year are written where room is
/// short: without the year.
pub fn short_date_time_format() -> &'static str {
    match language() {
        Language::English => "%b %-d, %H:%M",
        Language::Croatian | Language::German => "%d.%m. %H:%M",
    }
}

/// Text in the user's language; see the module's description.
macro_rules! t {
    ($text:literal) => {
        $crate::i18n::tr($text)
    };
    ($text:literal, $($name:ident = $value:expr),+ $(,)?) => {
        $crate::i18n::fill(
            $crate::i18n::tr($text),
            &[$((stringify!($name), $value.to_string())),+],
        )
    };
}
pub(crate) use t;

#[cfg(test)]
mod tests {
    use std::collections::{BTreeSet, HashMap};

    use super::{Language, files, read};

    /// The languages that are translations, with their files.
    fn translations() -> Vec<(Language, &'static [&'static str])> {
        Language::ALL
            .into_iter()
            .filter_map(|language| Some((language, files(language)?)))
            .collect()
    }

    /// The text of every `t!` in `source`, as the compiler reads it.
    fn texts(source: &str) -> Vec<String> {
        let mut found = Vec::new();
        let mut rest = source;
        while let Some(at) = rest.find("t!(") {
            // `t!(` and not the tail of another macro such as `assert!(`.
            let own = !rest[..at]
                .chars()
                .next_back()
                .is_some_and(|before| before.is_alphanumeric() || before == '_');
            rest = &rest[at + 3..];
            let literal = rest.trim_start();
            if !own || !literal.starts_with('"') {
                continue;
            }
            let mut text = String::new();
            let mut characters = literal[1..].chars();
            while let Some(character) = characters.next() {
                match character {
                    '"' => break,
                    '\\' => match characters.next() {
                        Some('n') => text.push('\n'),
                        Some('\n') | Some('\r') => {
                            // A line continuation swallows the next line's indent.
                            let tail = characters.as_str().trim_start();
                            characters = tail.chars();
                        }
                        Some(other) => text.push(other),
                        None => break,
                    },
                    other => text.push(other),
                }
            }
            found.push(text);
        }
        found
    }

    /// The names in braces a text expects values for.
    fn placeholders(text: &str) -> BTreeSet<String> {
        let mut names = BTreeSet::new();
        let mut rest = text;
        while let Some(start) = rest.find('{') {
            rest = &rest[start + 1..];
            if let Some(end) = rest.find('}') {
                names.insert(rest[..end].to_owned());
            }
        }
        names
    }

    /// The texts of every source file in `directory` and below it.
    fn texts_below(directory: &std::path::Path, used: &mut BTreeSet<String>) {
        for entry in std::fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                texts_below(&path, used);
            } else if path.file_name().is_some_and(|name| name != "i18n.rs") {
                used.extend(texts(&std::fs::read_to_string(path).unwrap()));
            }
        }
    }

    fn used_texts() -> BTreeSet<String> {
        let sources = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut used = BTreeSet::new();
        texts_below(&sources, &mut used);
        used
    }

    #[test]
    fn texts_are_read_out_of_source_as_the_compiler_reads_them() {
        let source = r#"
            t!("Close"); assert!("not this");
            format(t!(
                "A long text \
                 over two lines with \"quotes\"",
                count = 3
            ));
            let n = t!(  "{copied} of {total}", copied = a, total = b);
        "#;
        assert_eq!(
            texts(source),
            vec![
                "Close",
                "A long text over two lines with \"quotes\"",
                "{copied} of {total}"
            ]
        );
        assert_eq!(
            placeholders("{copied} of {total}")
                .into_iter()
                .collect::<Vec<_>>(),
            vec!["copied", "total"]
        );
    }

    #[test]
    fn every_translation_covers_every_text_and_nothing_else() {
        let used = used_texts();
        for (language, files) in translations() {
            let translated = read(files);
            let missing: Vec<&String> = used
                .iter()
                .filter(|text| !translated.contains_key(*text))
                .collect();
            assert!(
                missing.is_empty(),
                "{language:?}: without a translation: {missing:#?}"
            );
            let unused: Vec<&String> = translated
                .keys()
                .filter(|key| !used.contains(*key))
                .collect();
            assert!(
                unused.is_empty(),
                "{language:?}: translated but not used: {unused:#?}"
            );
            for (english, translation) in &translated {
                assert_eq!(
                    placeholders(english),
                    placeholders(translation),
                    "{language:?}: values differ in the translation of {english:?}"
                );
                assert!(
                    !translation.trim().is_empty(),
                    "{language:?}: empty: {english:?}"
                );
            }
        }
    }

    #[test]
    fn a_text_translated_in_two_files_says_the_same_in_both() {
        for (language, files) in translations() {
            let mut seen: HashMap<String, String> = HashMap::new();
            for file in files {
                for (english, translation) in read(&[file]) {
                    if let Some(earlier) = seen.insert(english.clone(), translation.clone()) {
                        assert_eq!(
                            earlier, translation,
                            "{language:?}: two translations of {english:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn values_are_put_in_by_name_and_only_once() {
        let values = [("a", "1".to_owned()), ("b", "{a}".to_owned())];
        assert_eq!(
            super::fill("{b} and {a}, {c} {", &values),
            "{a} and 1, {c} {"
        );
        assert_eq!(super::fill("plain", &values), "plain");
    }

    #[test]
    fn a_language_is_known_by_its_code_or_a_locale_name() {
        assert_eq!(Language::from_code("hr"), Some(Language::Croatian));
        assert_eq!(Language::from_code("hr-HR"), Some(Language::Croatian));
        assert_eq!(Language::from_code("en_US.UTF-8"), Some(Language::English));
        assert_eq!(Language::from_code("de-DE"), Some(Language::German));
        assert_eq!(Language::from_code("fr-FR"), None);
        assert_eq!(Language::from_code(""), None);
    }
}

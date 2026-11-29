//! Finding messages: the index over message content and the queries on it.
//!
//! Each stored message is parsed once and its sender, subject, date and text
//! go into two tables: `message_meta` for listing and `message_text`, an FTS5
//! index, for searching. Both are derived from the packs and are filled by
//! [`Archive::index_pending`], never by replaying the journal: after a rebuild
//! of the database the next indexing pass simply indexes everything again.
//!
//! Search ignores case and diacritics, so `racun` finds `Račun`, and matches
//! word beginnings, so results narrow while the query is being typed.

use mail_parser::DateTime;
use rusqlite::types::Value;
use rusqlite::{OptionalExtension, params, params_from_iter};

use crate::archive::Result;
use crate::message::{self, Parsed, Person};
use crate::pack::RecordLocation;
use crate::{Archive, ContentHash};

/// Raise when what gets indexed changes; older rows are then indexed again.
const INDEXER_VERSION: i64 = 2;
const INDEX_BATCH: usize = 100;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum QueryError {
    #[error("{0:?} is not a date; write it as 28.11.2026 or 2026-11-28")]
    BadDate(String),
}

/// One search word or phrase.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Term {
    pub text: String,
    /// A quoted phrase matches as written; anything else matches words that
    /// begin with it.
    pub exact: bool,
}

/// What to look for. An empty query matches every indexed message.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Query {
    /// Words to find anywhere: subject, people, attachment names or text.
    pub anywhere: Vec<Term>,
    pub from: Vec<Term>,
    pub to: Vec<Term>,
    pub subject: Vec<Term>,
    /// Words in attachment file names.
    pub file: Vec<Term>,
    pub has_attachment: bool,
    /// Messages dated at or after this time (Unix seconds).
    pub since: Option<i64>,
    /// Messages dated before this time (Unix seconds).
    pub before: Option<i64>,
    /// Only messages that are or were in a folder of this account.
    pub account: Option<i64>,
    /// Only messages that are or were in this folder.
    pub folder: Option<i64>,
}

impl Query {
    /// Reads a query as people type it:
    ///
    /// ```text
    /// ponuda from:ivan subject:"godišnji izvještaj" file:pdf has:attachment
    /// since:2026-01-01 before:2026-02-01
    /// ```
    ///
    /// Dates are days in UTC. A word with an unknown `key:` is searched for
    /// as it stands.
    pub fn parse(input: &str) -> std::result::Result<Self, QueryError> {
        let mut query = Self::default();
        for (key, value, exact) in tokens(input) {
            let term = Term {
                text: value.clone(),
                exact,
            };
            match key.as_deref() {
                Some("from") => query.from.push(term),
                Some("to") | Some("cc") => query.to.push(term),
                Some("subject") => query.subject.push(term),
                Some("file") => query.file.push(term),
                Some("has") if value.eq_ignore_ascii_case("attachment") => {
                    query.has_attachment = true;
                }
                Some("since") => query.since = Some(day(&value)?),
                Some("before") => query.before = Some(day(&value)?),
                Some(other) => query.anywhere.push(Term {
                    text: format!("{other}:{value}"),
                    exact,
                }),
                None => query.anywhere.push(term),
            }
        }
        Ok(query)
    }

    /// The FTS5 expression for the words of the query, if it has any.
    fn match_expression(&self) -> Option<String> {
        let columns: [(&str, &[Term]); 5] = [
            ("", &self.anywhere),
            ("sender : ", &self.from),
            ("recipients : ", &self.to),
            ("subject : ", &self.subject),
            ("attachments : ", &self.file),
        ];
        let parts: Vec<String> = columns
            .iter()
            .flat_map(|(column, terms)| {
                terms
                    .iter()
                    .filter(|term| term.text.chars().any(char::is_alphanumeric))
                    .map(move |term| {
                        let quoted = fold(&term.text).replace('"', "\"\"");
                        let prefix = if term.exact { "" } else { "*" };
                        format!("{column}\"{quoted}\"{prefix}")
                    })
            })
            .collect();
        (!parts.is_empty()).then(|| parts.join(" AND "))
    }
}

/// Splits a query into `(key, value, quoted)` tokens.
fn tokens(input: &str) -> Vec<(Option<String>, String, bool)> {
    let mut found = Vec::new();
    let mut characters = input.chars().peekable();
    loop {
        while characters
            .next_if(|character| character.is_whitespace())
            .is_some()
        {}
        if characters.peek().is_none() {
            return found;
        }
        let mut key = None;
        let mut value = String::new();
        let mut quoted = false;
        while let Some(character) = characters.next_if(|character| !character.is_whitespace()) {
            match character {
                '"' => {
                    quoted = true;
                    for inner in characters.by_ref() {
                        if inner == '"' {
                            break;
                        }
                        value.push(inner);
                    }
                }
                ':' if key.is_none()
                    && !quoted
                    && !value.is_empty()
                    && value.chars().all(|letter| letter.is_ascii_alphabetic()) =>
                {
                    key = Some(std::mem::take(&mut value).to_ascii_lowercase());
                }
                other => value.push(other),
            }
        }
        match key {
            // "from:" with nothing after it is not a filter yet.
            Some(key) if value.is_empty() => found.push((None, key, false)),
            key => {
                if !value.is_empty() {
                    found.push((key, value, quoted));
                }
            }
        }
    }
}

/// A day written as `28.11.2026` (a dot after the year is fine, and so are
/// single digits), as `YYYY-MM-DD`.
fn day_first(text: &str) -> Option<String> {
    let mut parts = text.strip_suffix('.').unwrap_or(text).split('.');
    let (day, month, year) = (parts.next()?, parts.next()?, parts.next()?);
    let digits = |part: &str, most: usize| {
        (1..=most).contains(&part.len()) && part.bytes().all(|byte| byte.is_ascii_digit())
    };
    (parts.next().is_none() && digits(day, 2) && digits(month, 2) && year.len() == 4)
        .then(|| format!("{year}-{month:0>2}-{day:0>2}"))
        .filter(|_| digits(year, 4))
}

/// Midnight UTC at the start of a day, as Unix seconds. The day is written
/// `YYYY-MM-DD` or, as the app shows dates, `DD.MM.YYYY`.
fn day(text: &str) -> std::result::Result<i64, QueryError> {
    let iso = day_first(text).unwrap_or_else(|| text.to_owned());
    let well_formed = iso.len() == 10
        && iso.bytes().enumerate().all(|(index, byte)| match index {
            4 | 7 => byte == b'-',
            _ => byte.is_ascii_digit(),
        });
    // The parser lets 31 February through as a day of March.
    let in_month = well_formed && {
        let number = |range: std::ops::Range<usize>| iso[range].parse::<u32>().unwrap_or(0);
        let (year, month, day) = (number(0..4), number(5..7), number(8..10));
        let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
        let days = match month {
            2 if leap => 29,
            2 => 28,
            4 | 6 | 9 | 11 => 30,
            _ => 31,
        };
        (1..=days).contains(&day)
    };
    in_month
        .then(|| DateTime::parse_rfc3339(&format!("{iso}T00:00:00Z")))
        .flatten()
        .filter(DateTime::is_valid)
        .map(|date| date.to_timestamp())
        .ok_or_else(|| QueryError::BadDate(text.to_owned()))
}

/// Maps the letters the FTS tokenizer does not fold on its own. `č`, `ć`, `š`
/// and `ž` are a base letter plus a mark and are handled there; `đ` is not.
fn fold(text: &str) -> String {
    text.chars()
        .map(|character| match character {
            'đ' => 'd',
            'Đ' => 'D',
            other => other,
        })
        .collect()
}

/// A message in a result list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub hash: ContentHash,
    /// The Date header, or the server's received date if there is none.
    pub date: Option<i64>,
    pub from: Person,
    pub subject: Option<String>,
    pub attachments: u32,
    pub size: u64,
    /// Whether the message was unread on the server at the last sync: none
    /// of the places it is in carries `\Seen`.
    pub unread: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IndexProgress {
    pub indexed: u64,
    pub to_index: u64,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct IndexReport {
    pub indexed: u64,
    /// Messages that could not be read from the packs. They are listed
    /// without sender, subject or text.
    pub unreadable: u64,
}

impl Archive {
    /// Number of stored messages that are not in the index yet.
    pub fn unindexed(&self) -> Result<u64> {
        Ok(self.db.query_row(
            "SELECT COUNT(*) FROM messages m
             LEFT JOIN message_meta t ON t.hash = m.hash
             WHERE t.hash IS NULL OR t.indexer < ?1",
            [INDEXER_VERSION],
            |row| row.get::<_, i64>(0),
        )? as u64)
    }

    /// Parses and indexes every message that is not in the index yet.
    pub fn index_pending(
        &mut self,
        progress: &mut dyn FnMut(IndexProgress),
    ) -> Result<IndexReport> {
        let to_index = self.unindexed()?;
        let mut report = IndexReport::default();
        loop {
            let pending: Vec<(ContentHash, RecordLocation)> = {
                let mut statement = self.db.prepare(
                    "SELECT m.hash, m.pack_id, m.pack_offset FROM messages m
                     LEFT JOIN message_meta t ON t.hash = m.hash
                     WHERE t.hash IS NULL OR t.indexer < ?1
                     LIMIT ?2",
                )?;
                let rows =
                    statement.query_map(params![INDEXER_VERSION, INDEX_BATCH as i64], |row| {
                        Ok((
                            ContentHash::from_bytes(row.get(0)?),
                            RecordLocation {
                                pack_id: row.get(1)?,
                                offset: row.get::<_, i64>(2)? as u64,
                            },
                        ))
                    })?;
                rows.collect::<rusqlite::Result<_>>()?
            };
            if pending.is_empty() {
                return Ok(report);
            }

            // Parsing is the slow part; do it outside the transaction.
            let parsed: Vec<(ContentHash, Parsed)> = pending
                .into_iter()
                .map(|(hash, location)| match self.packs.read(location) {
                    Ok(record) => (hash, message::parse(&record.data)),
                    Err(_) => {
                        report.unreadable += 1;
                        (hash, Parsed::default())
                    }
                })
                .collect();

            let tx = self.db.transaction()?;
            for (hash, parsed) in &parsed {
                let key = hash.as_bytes().as_slice();
                let stale: Option<i64> = tx
                    .query_row(
                        "SELECT id FROM message_meta WHERE hash = ?1",
                        [key],
                        |row| row.get(0),
                    )
                    .optional()?;
                if let Some(id) = stale {
                    tx.execute("DELETE FROM message_text WHERE rowid = ?1", [id])?;
                    tx.execute("DELETE FROM message_meta WHERE id = ?1", [id])?;
                }
                // A message without a usable Date header is dated by when the
                // server received it.
                let received: Option<i64> = tx.query_row(
                    "SELECT MIN(internal_date) FROM locations WHERE message_hash = ?1",
                    [key],
                    |row| row.get(0),
                )?;
                let sender = parsed.from.first().cloned().unwrap_or_default();
                tx.execute(
                    "INSERT INTO message_meta
                        (hash, message_id, date, from_name, from_address, subject,
                         attachments, indexer)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    params![
                        key,
                        parsed.message_id,
                        parsed.date.or(received),
                        sender.name,
                        sender.address,
                        parsed.subject,
                        parsed.attachments.len() as i64,
                        INDEXER_VERSION
                    ],
                )?;
                let recipients: Vec<String> = parsed
                    .to
                    .iter()
                    .chain(&parsed.cc)
                    .map(Person::display)
                    .collect();
                let senders: Vec<String> = parsed.from.iter().map(Person::display).collect();
                tx.execute(
                    "INSERT INTO message_text
                        (rowid, subject, sender, recipients, attachments, body)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![
                        tx.last_insert_rowid(),
                        fold(parsed.subject.as_deref().unwrap_or_default()),
                        fold(&senders.join(", ")),
                        fold(&recipients.join(", ")),
                        fold(&parsed.attachments.join(", ")),
                        fold(&parsed.text)
                    ],
                )?;
            }
            tx.commit()?;

            report.indexed += parsed.len() as u64;
            progress(IndexProgress {
                indexed: report.indexed,
                to_index,
            });
        }
    }

    /// Empties the index, so that the next indexing pass builds it afresh.
    pub fn reset_index(&mut self) -> Result<()> {
        let tx = self.db.transaction()?;
        tx.execute("DELETE FROM message_text", [])?;
        tx.execute("DELETE FROM message_meta", [])?;
        tx.commit()?;
        Ok(())
    }

    /// Messages matching the query, newest first.
    pub fn search(&self, query: &Query, limit: u32, offset: u32) -> Result<Vec<Hit>> {
        let (conditions, mut values) = conditions(query);
        values.push(Value::Integer(i64::from(limit)));
        values.push(Value::Integer(i64::from(offset)));
        let mut statement = self.db.prepare(&format!(
            "SELECT t.hash, t.date, t.from_name, t.from_address, t.subject, t.attachments, m.size,
                    NOT EXISTS (SELECT 1 FROM locations s
                                WHERE s.message_hash = t.hash AND s.flags LIKE '%\\Seen%')
             FROM message_meta t JOIN messages m ON m.hash = t.hash
             WHERE {conditions}
             ORDER BY t.date DESC NULLS LAST, t.id DESC
             LIMIT ? OFFSET ?"
        ))?;
        let rows = statement.query_map(params_from_iter(values), |row| {
            Ok(Hit {
                hash: ContentHash::from_bytes(row.get(0)?),
                date: row.get(1)?,
                from: Person {
                    name: row.get(2)?,
                    address: row.get(3)?,
                },
                subject: row.get(4)?,
                attachments: row.get(5)?,
                size: row.get::<_, i64>(6)? as u64,
                unread: row.get(7)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Number of messages matching the query.
    pub fn count(&self, query: &Query) -> Result<u64> {
        let (conditions, values) = conditions(query);
        Ok(self.db.query_row(
            &format!("SELECT COUNT(*) FROM message_meta t WHERE {conditions}"),
            params_from_iter(values),
            |row| row.get::<_, i64>(0),
        )? as u64)
    }

    /// Stored messages whose hash, written in hexadecimal, starts with `prefix`.
    pub fn find_messages(&self, prefix: &str) -> Result<Vec<ContentHash>> {
        if prefix.is_empty() || !prefix.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Ok(Vec::new());
        }
        let mut statement = self
            .db
            .prepare("SELECT hash FROM messages WHERE lower(hex(hash)) LIKE ?1 || '%' LIMIT 10")?;
        let rows = statement.query_map([prefix.to_ascii_lowercase()], |row| {
            Ok(ContentHash::from_bytes(row.get(0)?))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

/// The WHERE clause for a query, over `message_meta t`, and its parameters.
fn conditions(query: &Query) -> (String, Vec<Value>) {
    let mut clauses = vec!["1 = 1".to_owned()];
    let mut values = Vec::new();
    if let Some(expression) = query.match_expression() {
        clauses
            .push("t.id IN (SELECT rowid FROM message_text WHERE message_text MATCH ?)".to_owned());
        values.push(Value::Text(expression));
    }
    if query.has_attachment {
        clauses.push("t.attachments > 0".to_owned());
    }
    if let Some(since) = query.since {
        clauses.push("t.date >= ?".to_owned());
        values.push(Value::Integer(since));
    }
    if let Some(before) = query.before {
        clauses.push("t.date < ?".to_owned());
        values.push(Value::Integer(before));
    }
    if query.account.is_some() || query.folder.is_some() {
        let mut place = vec!["l.message_hash = t.hash".to_owned()];
        if let Some(folder) = query.folder {
            place.push("l.folder_id = ?".to_owned());
            values.push(Value::Integer(folder));
        }
        if let Some(account) = query.account {
            place.push("f.account_id = ?".to_owned());
            values.push(Value::Integer(account));
        }
        clauses.push(format!(
            "EXISTS (SELECT 1 FROM locations l JOIN folders f ON f.id = l.folder_id WHERE {})",
            place.join(" AND ")
        ));
    }
    (clauses.join(" AND "), values)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::{AuthKind, Batch, Event, NewAccount, Security};

    fn term(text: &str) -> Term {
        Term {
            text: text.to_owned(),
            exact: false,
        }
    }

    #[test]
    fn queries_are_read_the_way_people_type_them() {
        let query = Query::parse(
            "ponuda from:ivan SUBJECT:\"godišnji izvještaj\" file:pdf has:attachment \
             since:2026-01-01 before:2026-02-01 to:ana",
        )
        .unwrap();

        assert_eq!(query.anywhere, vec![term("ponuda")]);
        assert_eq!(query.from, vec![term("ivan")]);
        assert_eq!(query.to, vec![term("ana")]);
        assert_eq!(
            query.subject,
            vec![Term {
                text: "godišnji izvještaj".to_owned(),
                exact: true
            }]
        );
        assert_eq!(query.file, vec![term("pdf")]);
        assert!(query.has_attachment);
        assert_eq!(query.since, Some(1_767_225_600));
        assert_eq!(query.before, Some(1_769_904_000));
    }

    #[test]
    fn odd_input_is_searched_for_rather_than_rejected() {
        let query = Query::parse("  re:ponuda http://example.com from: \"\" 12:30 ").unwrap();
        assert_eq!(
            query.anywhere,
            vec![
                term("re:ponuda"),
                term("http://example.com"),
                term("from"),
                term("12:30")
            ]
        );
        assert_eq!(Query::parse("").unwrap(), Query::default());
        assert_eq!(
            Query::parse("since:jučer"),
            Err(QueryError::BadDate("jučer".to_owned()))
        );
        assert_eq!(
            Query::parse("since:6.1.2026. before:01.02.2026"),
            Query::parse("since:2026-01-06 before:2026-02-01")
        );
        assert_eq!(
            Query::parse("since:31.2.2026"),
            Err(QueryError::BadDate("31.2.2026".to_owned()))
        );
        assert_eq!(
            Query::parse("before:2026-13-45"),
            Err(QueryError::BadDate("2026-13-45".to_owned()))
        );
    }

    #[test]
    fn the_match_expression_quotes_everything_the_user_typed() {
        let mut query = Query::parse("from:đuro \"točno ovo\" -- * ").unwrap();
        query.anywhere.push(term("ra\"čun"));
        assert_eq!(
            query.match_expression().as_deref(),
            Some("\"točno ovo\" AND \"ra\"\"čun\"* AND sender : \"duro\"*")
        );
        assert_eq!(Query::parse("-- ** ()").unwrap().match_expression(), None);
    }

    fn mail(
        from: &str,
        subject: &str,
        date: &str,
        body: &str,
        attachment: Option<&str>,
    ) -> Vec<u8> {
        let mut raw = format!(
            "From: {from}\r\nTo: Ured <ured@example.com>\r\nSubject: {subject}\r\nDate: {date}\r\n\
             Message-ID: <{subject}@example.com>\r\nMIME-Version: 1.0\r\n"
        );
        match attachment {
            None => raw.push_str(&format!(
                "Content-Type: text/plain; charset=utf-8\r\n\r\n{body}\r\n"
            )),
            Some(name) => raw.push_str(&format!(
                "Content-Type: multipart/mixed; boundary=\"b\"\r\n\r\n--b\r\n\
                 Content-Type: text/plain; charset=utf-8\r\n\r\n{body}\r\n--b\r\n\
                 Content-Type: application/pdf; name=\"{name}\"\r\n\
                 Content-Disposition: attachment; filename=\"{name}\"\r\n\
                 Content-Transfer-Encoding: base64\r\n\r\nJVBERi0xLjQK\r\n--b--\r\n"
            )),
        }
        raw.into_bytes()
    }

    /// An archive with two folders and four indexed messages.
    fn indexed_archive(dir: &std::path::Path) -> (Archive, i64, i64) {
        let mut archive = Archive::create(dir).unwrap();
        let account = archive
            .add_account(
                NewAccount {
                    name: "Ured".into(),
                    host: "mail.example.com".into(),
                    port: 993,
                    username: "ured@example.com".into(),
                    security: Security::Tls,
                    auth: AuthKind::Password,
                },
                100,
            )
            .unwrap();
        let inbox = archive
            .see_folder(account, "INBOX", Some("/"), None)
            .unwrap();
        let sent = archive
            .see_folder(account, "Sent", Some("/"), Some("\\Sent"))
            .unwrap();
        let messages = [
            (
                inbox,
                mail(
                    "Ivan Horvat <ivan@example.com>",
                    "Ponuda za servis",
                    "Mon, 5 Jan 2026 10:00:00 +0000",
                    "U privitku je račun i ponuda.",
                    Some("Ponuda 17.pdf"),
                ),
            ),
            (
                inbox,
                mail(
                    "Đuro Šimić <djuro@example.com>",
                    "Godišnji izvještaj",
                    "Tue, 10 Feb 2026 10:00:00 +0000",
                    "Šaljem izvještaj za prošlu godinu.",
                    None,
                ),
            ),
            (
                sent,
                mail(
                    "Ured <ured@example.com>",
                    "Re: Ponuda za servis",
                    "Tue, 6 Jan 2026 09:00:00 +0000",
                    "Prihvaćamo ponudu.",
                    None,
                ),
            ),
            (
                sent,
                mail(
                    "Ured <ured@example.com>",
                    "Bez datuma",
                    "nije datum",
                    "Tekst.",
                    None,
                ),
            ),
        ];
        let mut batch = Batch::new();
        for folder_id in [inbox, sent] {
            batch.push(Event::UidValiditySet {
                folder_id,
                uidvalidity: 1,
                at: 100,
            });
        }
        for (uid, (folder_id, raw)) in messages.into_iter().enumerate() {
            let hash = batch.add_message(raw);
            batch.push(Event::LocationSeen {
                folder_id,
                uidvalidity: 1,
                uid: uid as u32 + 1,
                hash,
                // The first message has been read; the rest have not.
                flags: if uid == 0 {
                    vec!["\\Seen".to_owned()]
                } else {
                    Vec::new()
                },
                internal_date: Some(1_600_000_000),
                at: 200,
            });
        }
        archive.commit(batch).unwrap();
        archive.index_pending(&mut |_| {}).unwrap();
        (archive, inbox, sent)
    }

    fn subjects(archive: &Archive, input: &str) -> Vec<String> {
        archive
            .search(&Query::parse(input).unwrap(), 50, 0)
            .unwrap()
            .into_iter()
            .map(|hit| hit.subject.unwrap_or_default())
            .collect()
    }

    #[test]
    fn indexing_covers_every_message_once() {
        let dir = tempfile::tempdir().unwrap();
        let archive = Archive::create(dir.path()).unwrap();
        assert_eq!(archive.unindexed().unwrap(), 0);
        drop(archive);
        let dir = tempfile::tempdir().unwrap();
        let (mut archive, ..) = indexed_archive(dir.path());

        assert_eq!(archive.unindexed().unwrap(), 0);
        assert_eq!(archive.count(&Query::default()).unwrap(), 4);
        assert_eq!(
            archive.index_pending(&mut |_| {}).unwrap(),
            IndexReport::default()
        );

        archive.reset_index().unwrap();
        assert_eq!(archive.unindexed().unwrap(), 4);
        let mut updates = Vec::new();
        let report = archive
            .index_pending(&mut |update| updates.push(update))
            .unwrap();
        assert_eq!(report.indexed, 4);
        assert_eq!(
            updates,
            vec![IndexProgress {
                indexed: 4,
                to_index: 4
            }]
        );
        assert_eq!(subjects(&archive, "ponuda").len(), 2);
    }

    #[test]
    fn a_message_is_unread_until_some_place_of_it_is_seen() {
        let dir = tempfile::tempdir().unwrap();
        let (archive, ..) = indexed_archive(dir.path());
        let hits = archive.search(&Query::default(), 50, 0).unwrap();
        assert_eq!(hits.len(), 4);
        assert_eq!(hits.iter().filter(|hit| hit.unread).count(), 3);
    }

    #[test]
    fn listing_is_newest_first_and_falls_back_to_the_received_date() {
        let dir = tempfile::tempdir().unwrap();
        let (archive, inbox, _) = indexed_archive(dir.path());

        assert_eq!(
            subjects(&archive, ""),
            vec![
                "Godišnji izvještaj",
                "Re: Ponuda za servis",
                "Ponuda za servis",
                "Bez datuma"
            ]
        );
        let hits = archive.search(&Query::default(), 50, 0).unwrap();
        assert_eq!(hits[3].date, Some(1_600_000_000));
        assert_eq!(hits[2].attachments, 1);
        assert_eq!(hits[2].from.display(), "Ivan Horvat <ivan@example.com>");

        let in_inbox = Query {
            folder: Some(inbox),
            ..Query::default()
        };
        assert_eq!(archive.count(&in_inbox).unwrap(), 2);
        let page = archive.search(&Query::default(), 2, 1).unwrap();
        assert_eq!(page.len(), 2);
        assert_eq!(page[0].subject.as_deref(), Some("Re: Ponuda za servis"));
    }

    #[test]
    fn search_ignores_case_and_diacritics_and_matches_word_beginnings() {
        let dir = tempfile::tempdir().unwrap();
        let (archive, ..) = indexed_archive(dir.path());

        assert_eq!(subjects(&archive, "racun"), vec!["Ponuda za servis"]);
        assert_eq!(subjects(&archive, "RAČUN"), vec!["Ponuda za servis"]);
        assert_eq!(subjects(&archive, "izvj"), vec!["Godišnji izvještaj"]);
        assert_eq!(
            subjects(&archive, "godisnji izvjestaj"),
            vec!["Godišnji izvještaj"]
        );
        // đ is found as d, in the index and in the query alike.
        assert_eq!(subjects(&archive, "from:duro"), vec!["Godišnji izvještaj"]);
        assert_eq!(subjects(&archive, "from:Đuro"), vec!["Godišnji izvještaj"]);
        assert_eq!(subjects(&archive, "simic"), vec!["Godišnji izvještaj"]);
        // A phrase needs its words next to each other; plain words do not.
        assert_eq!(
            subjects(&archive, "\"ponuda servis\""),
            Vec::<String>::new()
        );
        assert_eq!(subjects(&archive, "servis ponuda").len(), 2);
        assert_eq!(subjects(&archive, "nepostojece"), Vec::<String>::new());
    }

    #[test]
    fn filters_narrow_by_field_attachment_date_and_place() {
        let dir = tempfile::tempdir().unwrap();
        let (archive, _, sent) = indexed_archive(dir.path());

        assert_eq!(
            subjects(&archive, "from:ivan@example.com"),
            vec!["Ponuda za servis"]
        );
        assert_eq!(
            subjects(&archive, "subject:ponuda from:ured"),
            vec!["Re: Ponuda za servis"]
        );
        assert_eq!(subjects(&archive, "file:pdf"), vec!["Ponuda za servis"]);
        assert_eq!(
            subjects(&archive, "has:attachment"),
            vec!["Ponuda za servis"]
        );
        assert_eq!(subjects(&archive, "to:ured").len(), 4);
        assert_eq!(
            subjects(&archive, "since:2026-01-06 before:2026-02-01"),
            vec!["Re: Ponuda za servis"]
        );

        let mut in_sent = Query::parse("ponuda").unwrap();
        in_sent.folder = Some(sent);
        assert_eq!(archive.count(&in_sent).unwrap(), 1);
        let mut other_account = Query::parse("ponuda").unwrap();
        other_account.account = Some(99);
        assert_eq!(archive.count(&other_account).unwrap(), 0);
    }

    #[test]
    fn a_deleted_message_leaves_search_and_listing() {
        let dir = tempfile::tempdir().unwrap();
        let (mut archive, inbox, _) = indexed_archive(dir.path());
        let hit = archive
            .search(&Query::parse("racun").unwrap(), 10, 0)
            .unwrap()
            .remove(0);

        archive.delete_message(&hit.hash, 500).unwrap();

        assert_eq!(subjects(&archive, "racun"), Vec::<String>::new());
        assert_eq!(archive.count(&Query::default()).unwrap(), 3);
        let in_inbox = Query {
            folder: Some(inbox),
            ..Query::default()
        };
        assert_eq!(archive.count(&in_inbox).unwrap(), 1);
        // Nothing is left for the indexer to pick up again.
        assert_eq!(archive.unindexed().unwrap(), 0);
        assert!(
            archive
                .find_messages(&hit.hash.to_string()[..12])
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn the_index_is_rebuilt_after_the_database_is() {
        let dir = tempfile::tempdir().unwrap();
        let (archive, ..) = indexed_archive(dir.path());
        let hash = archive.search(&Query::default(), 1, 0).unwrap()[0].hash;
        drop(archive);

        let mut rebuilt = Archive::rebuild(dir.path()).unwrap();
        assert_eq!(rebuilt.unindexed().unwrap(), 4);
        assert_eq!(rebuilt.count(&Query::default()).unwrap(), 0);
        rebuilt.index_pending(&mut |_| {}).unwrap();
        assert_eq!(subjects(&rebuilt, "racun"), vec!["Ponuda za servis"]);

        let prefix = &hash.to_string()[..10];
        assert_eq!(rebuilt.find_messages(prefix).unwrap(), vec![hash]);
        assert_eq!(
            rebuilt.find_messages(&prefix.to_uppercase()).unwrap(),
            vec![hash]
        );
        assert!(rebuilt.find_messages("xyz").unwrap().is_empty());
        assert!(rebuilt.find_messages("").unwrap().is_empty());
    }
}

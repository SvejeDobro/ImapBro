//! An archive written by version 1, kept as files, and the proof that this
//! version still reads it.
//!
//! `tests/frozen/v1` holds an archive directory as version 1 wrote it and
//! `described.txt`, what that version said the archive holds. The test
//! opens a copy, as the program would after an update, and says the same;
//! then it throws the database away, rebuilds it from the packs, and says
//! the same again. So a change to the schema, to an event or to the pack
//! format that an archive in the field would not survive fails here first.
//!
//! The directory is written once, when the version is released, with
//!
//! ```text
//! IMAPBRO_FREEZE=v1 cargo test -p imapbro-core --test frozen -- --ignored
//! ```
//!
//! and never again: a later version gets a directory of its own beside it,
//! and the test reads them all. `described.txt` changes only when
//! `describe` learns to say more, and then only by adding lines.

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use imapbro_core::archive::{Archive, AuthKind, Batch, Event, NewAccount, Security, SyncRun};
use imapbro_core::search::Query;
use imapbro_core::{ContentHash, PACKS_DIR};

fn frozen() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/frozen")
}

fn message(number: u32, subject: &str, body: &str) -> Vec<u8> {
    format!(
        "From: Ana Kovačić <ana@example.com>\r\nTo: Ured <ured@example.com>\r\n\
         Subject: {subject}\r\nMessage-ID: <frozen-{number}@example.com>\r\n\
         Date: Tue, {} Mar 2026 10:00:00 +0100\r\nMIME-Version: 1.0\r\n\
         Content-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: 8bit\r\n\r\n\
         {body}\r\n",
        number % 27 + 1
    )
    .into_bytes()
}

fn with_file(number: u32) -> Vec<u8> {
    format!(
        "From: Ivo <ivo@example.com>\r\nTo: ured@example.com\r\nSubject: Ponuda s privitkom\r\n\
         Message-ID: <frozen-{number}@example.com>\r\nDate: Mon, 2 Mar 2026 08:30:00 +0100\r\n\
         MIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"x\"\r\n\r\n\
         --x\r\nContent-Type: text/html; charset=utf-8\r\n\r\n<p>Šaljem <b>ponudu</b>.</p>\r\n\
         --x\r\nContent-Type: application/pdf; name=\"ponuda.pdf\"\r\n\
         Content-Disposition: attachment; filename=\"ponuda.pdf\"\r\n\
         Content-Transfer-Encoding: base64\r\n\r\nJVBERi0xLjQK\r\n--x--\r\n"
    )
    .into_bytes()
}

/// Makes an archive that has been through everything an archive can go
/// through: every kind of event at least once, a deleted message, a
/// compaction. Times and ids are fixed, so it is the same every time.
fn build(dir: &Path) {
    let mut archive = Archive::create(dir).unwrap();
    let account = |name: &str, user: &str, auth| NewAccount {
        name: name.to_owned(),
        host: "imap.example.com".to_owned(),
        port: 993,
        username: user.to_owned(),
        security: Security::Tls,
        auth,
    };
    let office = archive
        .add_account(
            account("Ured", "ured@example.com", AuthKind::Password),
            1000,
        )
        .unwrap();
    let google = archive
        .add_account(account("Gmail", "ana@example.com", AuthKind::OAuth2), 1001)
        .unwrap();
    let passing = archive
        .add_account(
            account("Privremeni", "kratko@example.com", AuthKind::Password),
            1002,
        )
        .unwrap();
    let local = archive.add_local_account("Uvezeno", 1003).unwrap();

    let inbox = archive
        .see_folder(office, "INBOX", Some("/"), None)
        .unwrap();
    let sent = archive
        .see_folder(office, "Poslano", Some("/"), Some("\\Sent"))
        .unwrap();
    // "Računi" in modified UTF-7, as a server sends it.
    let named = archive
        .see_folder(office, "Ra&AQ0-uni", Some("/"), None)
        .unwrap();
    let spam = archive
        .see_folder(office, "Junk", Some("/"), Some("\\Junk"))
        .unwrap();
    let undecided = archive.see_folder(office, "Novo", Some("/"), None).unwrap();
    let all_mail = archive
        .see_folder(google, "[Gmail]/All Mail", Some("/"), Some("\\All"))
        .unwrap();
    let brief = archive
        .see_folder(passing, "INBOX", Some("."), None)
        .unwrap();
    let imported = archive
        .see_folder(local, "Stara pošta", Some("/"), None)
        .unwrap();
    let _ = undecided;
    for folder in [inbox, sent, named, all_mail, brief, imported] {
        archive.select_folder(folder, true).unwrap();
    }
    archive.select_folder(spam, false).unwrap();

    let mut batch = Batch::new();
    for (folder, uidvalidity) in [
        (inbox, 7),
        (sent, 8),
        (named, 9),
        (all_mail, 3),
        (brief, 1),
        (imported, 1),
    ] {
        batch.push(Event::UidValiditySet {
            folder_id: folder,
            uidvalidity,
            at: 1100,
        });
    }
    let seen = |batch: &mut Batch, folder, uidvalidity, uid, raw: Vec<u8>, flags: &[&str]| {
        let hash = batch.add_message(raw);
        batch.push(Event::LocationSeen {
            folder_id: folder,
            uidvalidity,
            uid,
            hash,
            flags: flags.iter().map(|flag| (*flag).to_owned()).collect(),
            internal_date: Some(1_772_000_000 + i64::from(uid) * 3600),
            at: 1200,
        });
        hash
    };
    let first = seen(
        &mut batch,
        inbox,
        7,
        1,
        message(1, "Prva poruka", "Dobar dan, šaljem račun."),
        &["\\Seen"],
    );
    let second = seen(
        &mut batch,
        inbox,
        7,
        2,
        message(2, "Druga", "Čekam odgovor do đurđevdana."),
        &[],
    );
    let third = seen(
        &mut batch,
        inbox,
        7,
        3,
        with_file(3),
        &["\\Flagged", "\\Seen"],
    );
    let doomed = seen(
        &mut batch,
        inbox,
        7,
        4,
        message(4, "Za brisanje", "Ovo korisnik briše iz arhive."),
        &[],
    );
    // The same message in two folders and in two accounts: stored once.
    seen(
        &mut batch,
        sent,
        8,
        1,
        message(2, "Druga", "Čekam odgovor do đurđevdana."),
        &["\\Seen"],
    );
    seen(
        &mut batch,
        all_mail,
        3,
        10,
        message(1, "Prva poruka", "Dobar dan, šaljem račun."),
        &["\\Seen", "Oznaka"],
    );
    seen(
        &mut batch,
        named,
        9,
        1,
        message(5, "Račun 2026-014", "Iznos: 125,00 EUR"),
        &["$Forwarded"],
    );
    seen(
        &mut batch,
        brief,
        1,
        1,
        message(6, "Samo ovdje", "Odlazi s računom."),
        &[],
    );
    seen(
        &mut batch,
        brief,
        1,
        2,
        message(5, "Račun 2026-014", "Iznos: 125,00 EUR"),
        &[],
    );
    seen(
        &mut batch,
        imported,
        1,
        1,
        message(7, "Iz datoteke", "Uvezeno iz mbox datoteke."),
        &[],
    );
    archive.commit(batch).unwrap();

    let mut batch = Batch::new();
    batch.push(Event::FlagsChanged {
        folder_id: inbox,
        uidvalidity: 7,
        uid: 2,
        flags: vec!["\\Answered".to_owned(), "\\Seen".to_owned()],
    });
    batch.push(Event::LocationGone {
        folder_id: inbox,
        uidvalidity: 7,
        uid: 1,
        at: 1300,
    });
    batch.push(Event::Restored {
        account_id: google,
        folder: "Vraćeno".to_owned(),
        uidvalidity: 44,
        uid: Some(5),
        hash: third,
        at: 1310,
    });
    batch.push(Event::Restored {
        account_id: google,
        folder: "Vraćeno".to_owned(),
        uidvalidity: 44,
        uid: None,
        hash: second,
        at: 1311,
    });
    archive.commit(batch).unwrap();
    let _ = first;

    // The server gave the folder a new UIDVALIDITY and its mail new UIDs.
    let mut batch = Batch::new();
    batch.push(Event::UidValiditySet {
        folder_id: sent,
        uidvalidity: 80,
        at: 1400,
    });
    seen(
        &mut batch,
        sent,
        80,
        5,
        message(2, "Druga", "Čekam odgovor do đurđevdana."),
        &["\\Seen"],
    );
    archive.commit(batch).unwrap();

    archive.folder_left_server(named, 1500).unwrap();
    archive
        .pin_certificate(office, Some(ContentHash::of(b"a certificate")))
        .unwrap();
    archive
        .pin_certificate(google, Some(ContentHash::of(b"another")))
        .unwrap();
    archive.pin_certificate(google, None).unwrap();
    archive
        .mark_from_mailcow(office, "mail.example.com")
        .unwrap();
    archive
        .update_account(
            office,
            "Ured d.o.o.",
            "mail.example.com",
            143,
            Security::StartTls,
        )
        .unwrap();
    for (account_id, fetched, error) in [
        (office, 5, None),
        (google, 1, None),
        (office, 0, Some("the server closed the connection")),
    ] {
        archive
            .record_sync(&SyncRun {
                account_id,
                started_at: 1600 + account_id,
                finished_at: 1700 + account_id,
                fetched,
                flags_changed: 1,
                gone: 1,
                failed_folders: u64::from(error.is_some()),
                cancelled: error.is_some(),
                error: error.map(str::to_owned),
            })
            .unwrap();
    }
    archive.delete_message(&doomed, 1800).unwrap();
    archive.remove_account(passing).unwrap();
    archive.compact().unwrap();
    archive.index_pending(&mut |_| {}).unwrap();
}

/// What an archive holds, in words that do not change when the code does:
/// every value is named here, one by one, and none is printed as the
/// program happens to print it today.
fn describe(archive: &Archive) -> String {
    let mut text = String::new();
    let stats = archive.stats().unwrap();
    writeln!(
        text,
        "accounts {} folders {} messages {} bytes {} locations {} live {}",
        stats.accounts,
        stats.folders,
        stats.messages,
        stats.message_bytes,
        stats.locations,
        stats.live_locations
    )
    .unwrap();
    let mut hashes = Vec::new();
    for account in archive.accounts().unwrap() {
        writeln!(
            text,
            "account {} name={:?} host={:?} port={} user={:?} security={} auth={} created={} pin={} mailcow={}",
            account.id,
            account.name,
            account.host,
            account.port,
            account.username,
            match account.security {
                Security::Tls => "tls",
                Security::StartTls => "starttls",
                Security::Plain => "plain",
            },
            match account.auth {
                AuthKind::Password => "password",
                AuthKind::OAuth2 => "oauth2",
                AuthKind::Local => "local",
            },
            account.created_at,
            account
                .certificate_pin
                .map_or("none".to_owned(), |pin| pin.to_string()),
            account.mailcow.as_deref().unwrap_or("none"),
        )
        .unwrap();
        for folder in archive.folders(account.id).unwrap() {
            writeln!(
                text,
                "  folder {} path={:?} delimiter={:?} role={:?} selected={} decided={} \
                 uidvalidity={:?} last_uid={} gone={:?}",
                folder.id,
                folder.path,
                folder.delimiter,
                folder.special_use,
                folder.selected,
                folder.decided,
                folder.uidvalidity,
                folder.last_uid,
                folder.gone_at,
            )
            .unwrap();
            let mut locations = archive.locations(folder.id).unwrap();
            locations.sort_by_key(|location| (location.uidvalidity, location.uid));
            for location in locations {
                writeln!(
                    text,
                    "    at {}/{} {} flags={:?} date={:?} seen={} gone={:?}",
                    location.uidvalidity,
                    location.uid,
                    location.hash,
                    location.flags,
                    location.internal_date,
                    location.first_seen_at,
                    location.gone_at,
                )
                .unwrap();
                hashes.push(location.hash);
            }
        }
    }
    hashes.sort_by_key(|hash| hash.to_string());
    hashes.dedup();
    for hash in hashes {
        // A message the user deleted keeps its places, so that a sync
        // knows those UIDs, and nothing else.
        if archive.is_deleted(&hash).unwrap() {
            assert!(archive.read_message(&hash).is_err());
            writeln!(text, "message {hash} deleted").unwrap();
            continue;
        }
        // The bytes read back are the bytes the hash was taken of.
        let raw = archive.read_message(&hash).unwrap();
        assert_eq!(ContentHash::of(&raw), hash);
        writeln!(text, "message {hash} bytes={}", raw.len()).unwrap();
    }
    let mut runs = archive.sync_runs(100).unwrap();
    runs.sort_by_key(|run| (run.started_at, run.account_id, run.fetched));
    for run in runs {
        writeln!(
            text,
            "sync account={} from={} to={} fetched={} flags={} gone={} failed={} cancelled={} error={:?}",
            run.account_id,
            run.started_at,
            run.finished_at,
            run.fetched,
            run.flags_changed,
            run.gone,
            run.failed_folders,
            run.cancelled,
            run.error,
        )
        .unwrap();
    }
    for query in [
        "",
        "racun",
        "đurđevdana",
        "\"saljem racun\"",
        "from:ivo",
        "subject:druga",
        "has:attachment",
        "file:pdf",
        "ponudu",
        "brisanje",
        "odlazi",
        "since:2026-03-03",
        "before:2026-03-03",
    ] {
        let parsed = Query::parse(query).unwrap();
        let mut found: Vec<String> = archive
            .search(&parsed, 100, 0)
            .unwrap()
            .into_iter()
            .map(|hit| {
                format!(
                    "{} subject={:?} from={:?} files={} unread={}",
                    hit.hash, hit.subject, hit.from.address, hit.attachments, hit.unread
                )
            })
            .collect();
        found.sort();
        writeln!(
            text,
            "search {query:?} count={}",
            archive.count(&parsed).unwrap()
        )
        .unwrap();
        for line in found {
            writeln!(text, "  {line}").unwrap();
        }
    }
    text
}

fn copy(from: &Path, to: &Path) {
    fs::create_dir_all(to.join(PACKS_DIR)).unwrap();
    fs::copy(from.join("archive.db"), to.join("archive.db")).unwrap();
    for pack in fs::read_dir(from.join(PACKS_DIR)).unwrap() {
        let pack = pack.unwrap();
        fs::copy(pack.path(), to.join(PACKS_DIR).join(pack.file_name())).unwrap();
    }
}

/// Writes the frozen archive of the version named in `IMAPBRO_FREEZE`.
/// Refuses to write over one that is there: a frozen archive is what a
/// released version wrote, and that cannot be written again.
#[test]
#[ignore = "writes the frozen archive; run once per released version"]
fn freeze() {
    // Run with the other ignored tests, it has nothing to do.
    let Ok(version) = std::env::var("IMAPBRO_FREEZE") else {
        return;
    };
    let home = frozen().join(&version);
    assert!(!home.exists(), "{} is already frozen", home.display());
    let scratch = tempfile::tempdir().unwrap();
    let dir = scratch.path().join("arhiva");
    build(&dir);
    let described = describe(&Archive::open(&dir).unwrap());
    copy(&dir, &home);
    fs::write(home.join("described.txt"), described).unwrap();
}

#[test]
fn the_archive_built_here_is_the_same_every_time() {
    // What `freeze` writes does not depend on the day it is run.
    let scratch = tempfile::tempdir().unwrap();
    let (one, two) = (scratch.path().join("a"), scratch.path().join("b"));
    build(&one);
    build(&two);
    let (one, two) = (Archive::open(&one).unwrap(), Archive::open(&two).unwrap());
    assert_eq!(describe(&one), describe(&two));
}

#[test]
fn every_frozen_archive_opens_and_says_what_it_said() {
    let mut versions = 0;
    for entry in fs::read_dir(frozen()).unwrap() {
        let home = entry.unwrap().path();
        if !home.is_dir() {
            continue;
        }
        versions += 1;
        let said = fs::read_to_string(home.join("described.txt"))
            .unwrap()
            .replace("\r\n", "\n");
        let scratch = tempfile::tempdir().unwrap();
        let dir = scratch.path().join("arhiva");
        copy(&home, &dir);

        // As after an update: opened for writing, which brings the schema
        // up to date, and indexed again if the index is of an older make.
        let mut archive = Archive::open(&dir).unwrap();
        assert!(
            archive.replay_report().problems.is_empty(),
            "{}: {:?}",
            home.display(),
            archive.replay_report().problems
        );
        archive.index_pending(&mut |_| {}).unwrap();
        assert_eq!(
            describe(&archive),
            said,
            "{} as it was opened",
            home.display()
        );
        let verified = archive.packs().verify().unwrap();
        assert!(
            verified.is_ok(),
            "{}: {:?}",
            home.display(),
            verified.problems
        );
        drop(archive);

        // And from the packs alone.
        let mut archive = Archive::rebuild(&dir).unwrap();
        assert!(archive.replay_report().problems.is_empty());
        archive.index_pending(&mut |_| {}).unwrap();
        assert_eq!(
            describe(&archive),
            said,
            "{} rebuilt from its packs",
            home.display()
        );
    }
    assert!(versions > 0, "no frozen archive in {}", frozen().display());
}

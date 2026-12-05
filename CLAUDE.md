# ImapBro

Desktop e-mail archive: IMAP → local archive → search → restore to IMAP.
Rust core, CLI, and (later) a GPUI desktop app. Single user per installation,
multiple IMAP accounts per archive.

The original concept document is in `docs/` (local only, not in the repo).

## Layout

- `crates/imapbro-core` — everything that touches the archive: storage, sync,
  search, restore. No UI dependencies. The only code that writes to an archive.
- `crates/imapbro-cli` — the `imapbro` binary, a thin front end over the core.
- `crates/imapbro-app` — the desktop app (`imapbro-app <archive-dir>`), built on
  `gpui-kit` 0.11 (GPUI plus the gpui-component library; import everything
  through `gpui_kit::`, never `gpui::`). Its text is English in the source
  and translated to Croatian; see "Text and languages" below.

## Commands

```
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all
cargo run -p imapbro-cli -- init|info|verify|rebuild <archive-dir>
cargo run -p imapbro-cli -- import <archive-dir> <eml-dir|mbox-file> [--account NAME] [--folder NAME]
cargo run -p imapbro-cli -- export <archive-dir> <dir> [--account ID] [--folder NAME|ID] [--mbox]
cargo run -p imapbro-cli -- export-imap <archive-dir> --host H --username U [--port N] [--into FOLDER] [--dry-run]
cargo run -p imapbro-cli -- mailcow list|add|revoke --server H …   # the key in IMAPBRO_MAILCOW_KEY
```

Tests that need an IMAP server or the system credential store are `#[ignore]`d:

```
docker compose -f dev/docker-compose.yml up -d
cargo test --workspace -- --ignored
```

The test Dovecot accepts any user name with the password `tajna123`, so a test
gets a fresh mailbox by inventing a user name. Use `IMAPBRO_PASSWORD` and
`account add --accept-invalid-certs` to drive the CLI against it.

Whole-program scenarios drive the `imapbro` binary against that server and
compare the archive with what the server holds, byte for byte:

```
python -I dev/scenarios/run.py                 # all but the slow ones, about a minute
python -I dev/scenarios/run.py restore kill    # those with one of the words in the name
python -I dev/scenarios/run.py --seed 2 --repeat 5
python -I dev/scenarios/run.py --list
```

`cases.py` holds the scenarios, `corpus.py` invents awkward mail (the same
for the same seed), `kit.py` has the mailbox, the archive, a proxy that cuts
or stalls a connection, and the shared checks (`mirror`, `sound`).
`--server cyrus` runs them against the second server of the compose file,
another implementation of IMAP (the window scenarios stay with Dovecot).
`cases_fake.py` runs against a made-up server, `fakeimap.py`, for what no
tidy server does: Gmail's folders, a server that rewrites what it is given,
answers in an odd but legal shape, folders that may not be opened, a
connection closed at a chosen command. It keeps every command it is sent,
so a scenario can also say what the program must never send. A new way a
server may misbehave is a new quirk there and a scenario.
`cases_commands.py` is about the command line itself: every command and
option a person may type has a scenario that reads what it prints (lists,
marks, dates, counts) and tries what it refuses. A new command or option
gets one there in the same change. With the test hooks,
`IMAPBRO_TEST_LEAVE_ON_DISK` makes `account remove` stop before it erases
the mail, the state `compact` is for.
`cases_window.py` and `cases_window_more.py` hold the scenarios that work
the app's window (their names begin with `window_`; `--no-window` leaves
them out): they click and type through the app's test driver and check what
the window says against the archive and the server. `cases_google.py` signs
in to a mailbox at Google without Google: `fakegoogle.py` is the sign-in
page and the token endpoint, the made-up IMAP server is Gmail, and the
scenario is the browser and the person in front of it. The program goes
there only when it is built with the `test-hooks` feature of the core
(which the app's `test-driver` turns on, and the runner builds the command
line with it beside the app, in `target/driver`) and `IMAPBRO_TEST_GOOGLE`
and `IMAPBRO_TEST_GMAIL` say where; everything above the connection is then
as with Google. Never in a release. `--slow` adds the scenarios that take
minutes: a large mailbox, the sync by the clock, and `window_a_long_day`,
which reads messages by the hundred with searches, screens and syncs in
between and holds the memory of the app and of its web view to where it
settled (`IMAPBRO_SOAK_CYCLES` says how many; 3000 take twenty minutes). Each run
writes `target/scenarios/<name>-<seed>/log.txt`: every command, its output
and every check. A scenario states what must hold; when one fails, either
the program is fixed or the owner agrees the expectation was wrong. Never
loosen a check to make it pass. `ctx.known` marks something the program is
known not to do yet: it is reported and does not fail the run. After adding
a scenario, break the code it covers on purpose and see it fail. Run the
scenarios after any change to sync, restore, import, export or the archive.
Every run of the program is logged with how long it took and the most
memory it held (`Ran.peak_mb`); `fake_a_folder_of_twenty_thousand` holds a
sync of a large folder to what a sync of a small one takes. An answer from
async-imap keeps a block of the connection's buffer, so a list from the
server is read answer by answer and never collected whole.
`IMAPBRO_SILENCE_SECONDS` shortens how long a silent connection is waited
for (five minutes otherwise).

The app's API docs are at https://gpui-kit.com (`/component/<name>`); they are
not always in step with 0.11, so check signatures in the crate source under
`~/.cargo/registry/src/*/gpui-component-0.11.0` and `gpui-base-0.11.0`. 

The test driver (`imapbro-app/src/driver.rs`, client
`dev/scenarios/window.py`) is in the app only when it is built with
`--features test-driver`, which the runner does into `target/driver`, and
listens only if `IMAPBRO_TEST_DRIVER` names a file. A view names what a
script may click, `.spot("name")` on an element that takes children and
`driver::named("name", button)` round one that must not get a child, and
says what it shows with `driver::say("key", text)`; `dialog.rs` does both
for every screen's fields, notes, hints, choices and questions. Without the
feature all three do nothing, so the released app is the same tree of
elements minus the wrappers. The driver answers `state` with the spots and
the sayings of the frame just drawn, and sends clicks and keys the way the
user's arrive, inside the process: no real pointer, no need for the window
to be in front. A menu's entries have no names; open it with a right click
and go down it with the arrow keys. The web view of a message is out of the
driver's reach, so the window says what it handed to it (`page`): a
scenario checks that page, and that a web server of its own was asked for
nothing. The icon in the notification area and its menu are the system's
too: the driver's `tray` asks what the menu would, and `Desktop` in
`window.py` asks Windows itself whether the window is on the taskbar,
minimizes it as a click would, and sends the icon the click Windows would
send. A new control that a person can click gets a name in the
same change, and a new screen a scenario.

To look at the app without a person at the mouse (for how it looks; for
whether it works, write a scenario):

```
python dev/fixture.py some-user@example.com --messages 1500   # invented mail on the test Dovecot
pwsh -File dev/window/drive.ps1 -Archive <scratch-archive> -Steps "click:67,208;text:racun;shot:out.png"
```

`drive.ps1` starts the app, posts clicks, right clicks (`context:x,y`), wheel
turns and keys to its window,
captures only that window, and closes it. Coordinates are client coordinates;
a capture is offset from them by what each `shot` line prints (x=8, y=0 here).
Posted messages cannot carry modifier keys or drags; for those the script has
`rclick`, `rdrag` and `chord:ctrl+a`, which use the real pointer and keyboard
(the user has allowed this and does not use the computer during tests). Start
real-pointer runs with an `rclick` on something harmless: the first real action
after start-up can be lost. Build scratch archives from invented mail only;
never point it at an archive of real mail.

Pass `-ErrorLog <file>` to keep what the app prints to standard error, which
is where a panic says why the window went away.

For screenshots that are shown to others, and for showing the app to
someone, `python -I -X utf8 dev/demo.py <directory>` builds the demo: the
mail of an invented design studio in English, three mailboxes on the test
Dovecot and an archive of them made by the command line, with mail and a
folder since deleted on the server, a new folder waiting for a decision,
new mail for the next sync to find, an account of imported mail, and a
settings file of its own (start the app with `IMAPBRO_SETTINGS` naming it,
so the user's settings stay as they are). Every address is under
`.example`. Its passwords stay in the credential store so that the app can
sync; `--forget` removes them.

Set `IMAPBRO_SAVE_DIR` to make the app save attachments and messages there
instead of opening the save dialog, which a script cannot drive, and
`IMAPBRO_NO_OPEN=1` to keep it from launching other programs (attachment
viewers, the browser for printing).

When patching files from the shell, put the patch in a script file first:
backslash escapes inside a heredoc do not survive.

## Design decisions

- An archive is one directory the user picks: `archive.db` (SQLite) and
  `packs/`. It lives on a local disk; a NAS is a copy target, not a
  place for the live archive.
- Messages are stored as unmodified RFC 822 bytes in append-only pack files
  (`core::pack`), zstd-compressed, addressed by SHA-256 of the whole message.
  No MIME-part deduplication.
- Packs are the source of truth. SQLite and the search index are derived and
  must stay rebuildable from packs alone; anything the database needs to
  recover goes into the packs as journal records.
- Packs are append-only, with one exception: `Archive::compact` rewrites the
  packs that hold deleted messages, without them. A pack file is replaced in
  one step, so it is always whole. While a compaction runs the database has a
  row in `maintenance`; an archive opened with that row present rebuilds its
  database, because record offsets may have moved without it knowing.
  Recovery otherwise only cuts off an unfinished record at the end of the
  newest pack.
- The user can delete a message from the archive (`Event::MessageDeleted`,
  right click in the app). It leaves the database, search and restores, and
  `deleted_messages` keeps a sync from storing the same message again; its
  locations stay so that sync still knows those UIDs. The app compacts right
  after deleting, so the message's bytes leave the pack file too; the journal
  keeps only its hash.
- All state changes go through `Archive::commit` as `Event`s. `archive::apply`
  is the only code that changes the account, folder and location tables, for
  live commits and replay alike. A new kind of state change means a new `Event`
  variant, never a direct SQL write.
- Events carry their own ids and timestamps; `apply` must not read the clock or
  generate ids, or replay stops being deterministic.
- Write order: append to pack, `sync`, then commit to SQLite. The database
  stores how far into the packs it has got and catches up on open.
- A commit that fails after it put records into the packs (the disk was
  full, the database could not grow) leaves the database behind the packs,
  as a crash would. The archive remembers that (`Archive::behind`) and the
  next commit first replays what the database has not seen; otherwise its
  own place in the packs would be written over the gap and hide those
  records for good. A sync ends at the first failure of the archive
  itself: that is no folder's fault and the next folder would meet it too.
- A full disk is told apart from other failures (`imapbro_core::disk_full`:
  the system's refusal of a write, or SQLite's `SQLITE_FULL`). `error_chain`
  says so in plain words, the command line adds what to do, and the app's
  sync ends with a sentence of its own. With the `test-hooks` feature
  `IMAPBRO_TEST_DISK_BYTES` lets the packs take that many bytes more and
  then refuses, part of a record written, and `IMAPBRO_TEST_DB_PAGES` lets
  the database grow by that many pages; the scenarios `the_disk_fills_up`,
  `the_database_cannot_grow` and `window_the_disk_fills_up` use them.
- Schema changes are new entries in `archive::MIGRATIONS`; shipped entries and
  shipped `Event` variants are never edited.
- `crates/imapbro-core/tests/frozen/v1` is an archive as version 1 writes
  it, with every kind of event in its journal, a deleted message and a
  compaction, and `described.txt`, what it holds. `tests/frozen.rs` opens a
  copy and rebuilds it from its packs, and both must say the same as that
  file. It is frozen for good when version 1 is released; until then a
  change to the format that is meant is followed by deleting the directory
  and `IMAPBRO_FREEZE=v1 cargo test -p imapbro-core --test frozen --
  --ignored`. After the release it is never written again: a later version
  gets a directory beside it, and a failure of this test means archives in
  the field would not open.
- Search is SQLite FTS5 inside `archive.db` (`search` module), not tantivy:
  one store, so text search joins directly with folders and locations and
  cannot drift out of step with them. Text is indexed with `unicode61
  remove_diacritics 2` plus our own đ→d fold; apply `search::fold` to both
  sides.
- `message_meta` and `message_text` are filled by `Archive::index_pending`,
  never by `archive::apply`. They do not survive a rebuild and do not need to.
- A folder found on the server is never archived on its own. It stays
  undecided (`Folder::decided`) until the user approves or declines it in the
  app (or with `imapbro select`); both answers are `Event::FolderSelected`.
  This is the user's explicit decision: no "archive new folders automatically"
  switch.
- Sync lists every UID with flags and size (`UID FETCH 1:* (UID FLAGS
  RFC822.SIZE)`) and diffs that against the archive: unknown UIDs are fetched,
  changed flags updated, missing UIDs marked gone. `last_uid` is informational.
  CONDSTORE/QRESYNC may later make the listing cheaper but never replaces it.
- Folders are opened with EXAMINE and messages fetched with `BODY.PEEK[]`; a
  sync must not change anything on the server.
- A connection that stays silent for five minutes while something is awaited
  is given up (`imap::Watched`), so a server that went away without closing
  it cannot hold a sync or a restore for ever.
- An answer that comes as a list (folders, UIDs, messages) counts only if
  the connection was still open when it ended (`imap::Heard`,
  `Connection::whole`). async-imap ends such a list quietly when the server
  closes the connection in the middle of it; taken for complete, a short
  list of folders or UIDs would mark the rest as gone from the server.
- What a server says of one message may come in several FETCH answers;
  `list_messages` and `fetch_messages` put them together by UID. A folder
  name comes from the parser with the escapes of its quoted form and is
  unescaped in `imap::server_folder`.
- A folder the server no longer lists has left it (`Event::FolderGone`,
  `sync::record_folders`): deleted there, or renamed, which to IMAP is one
  folder gone and another appeared. That is not a failed sync. The folder
  keeps its mail, its locations are marked gone as for mail deleted on the
  server, a sync says so once and then passes it by, and it stops waiting
  for a decision. If the server lists the name again it is the same folder,
  archived or not as it was. The new name of a renamed folder is a new
  folder for the user to approve; its mail is stored once either way.
- A message deleted on the server stays in the archive. Locations carry
  `first_seen_at` / `gone_at` so restore can target a point in time; the
  default restore is the state at the last sync.
- Restore is planned, then executed; the plan is the dry run. A message is
  already in a destination folder if the restore log put it at a UID that still
  exists, if a sync saw it at a UID that still exists, or, for mail the archive
  knows nothing about, if the Message-ID matches or, where there is none, the
  bytes do (compared only for messages of the same size). Never trust the log
  alone: the user may have deleted what was restored. Each message at the
  destination answers for one wanted message (`restore::Held`), the one with
  its flags first: a folder that held a message twice gets it back twice
  (`Archive::copies`), and two messages with one Message-ID both arrive. A
  server may store a message otherwise than it was given it (Exchange does):
  once such a folder has been synced, its messages are known under other
  bytes and answer by their Message-ID too. An export to a mailbox follows
  the same rules.
- A restore under way shows on its screen a bar for all of the plan and the
  folder it is on, counted message by message (`JobUpdate::Restore`), and
  the screen then offers one button, "Stop" (`restore::execute_until`):
  the message under way is finished, what was sent is recorded, and
  preparing the plan again finds it there, so stopping and going on later
  is the pause. How a restore ended stands in a box of its own.
- Restore appends oldest first, keeps flags and INTERNALDATE, drops `\Deleted`,
  and maps folders by explicit mapping, then SPECIAL-USE role, then name
  (translating separator and the `INBOX.` prefix).
- APPEND is spoken by hand in `imap::Connection::append` because async-imap
  drops the APPENDUID response code.
- A folder is identified by its name exactly as the server sends it (modified
  UTF-7); that is what `folders.path` holds. Decode only for display
  (`imap::display_name`).
- Certificate checking is strict by default. A server whose certificate cannot
  be verified is trusted by pinning: the SHA-256 of the certificate it shows is
  stored with the account (`Event::CertificatePinned`) and from then on that
  one certificate is accepted (`CertificateCheck::Pinned`, used by
  `Server::for_account`). `AcceptAny` is only for reading a fingerprint and for
  tests. `account add --accept-invalid-certs` pins; `account trust` re-pins.
- `Archive::open_read_only` takes no lock and follows what a writer commits.
  The app browses through a read-only archive and takes the writer only while
  it syncs, restores or indexes, so the CLI can run next to an open window.
- A message's HTML is shown in the system web view (`imapbro-app/src/page.rs`,
  gpui-webview / WebView2), because only a browser engine lays mail out as
  its sender meant it. The web view is locked down: scripting off, HTML
  cleaned by `message::styled_html` (keeps styling, drops what runs or
  submits, and what the styling would fetch: `url(…)`, `@import`), the page and its pictures served from memory through our own
  protocol under a Content-Security-Policy that allows pictures from that
  address and nothing else, navigation and downloads refused. So opening a
  message still never tells its sender anything. Links are handed to the app
  and open in the system browser.
- Images on the internet are fetched by our own code
  (`imapbro-app/src/images.rs`) only after the user clicks "Preuzmi slike" for
  that message, and are then served to the web view as bytes; the web view
  never fetches anything itself.
- The web view is a native child window: on Windows it covers anything GPUI
  draws over it. `MainView::shows_page` hides it while a menu, the delete
  question or the restore screen is up, and the message is then drawn by
  gpui-kit's `TextView::html`, which is also the fallback where no web view
  can be built. Posted clicks from `drive.ps1` do not reach the web view; use
  `rclick` there.
- On a computer without WebView2 (or where it will not start) the app
  works without it: every message is drawn by `TextView::html`, a line
  above a message with HTML says why it looks plainer, and the reason is
  in the log. `window_without_a_web_view` starts the app with
  `WEBVIEW2_BROWSER_EXECUTABLE_FOLDER` pointing at nothing, which is how
  Windows is told where the component is, and reads every message that
  way; the fallback fetches nothing either.
- Printing goes through the web browser: the app writes a page of the message
  to the temp folder and opens it. That page is the one place where a
  message's HTML reaches a browser, so it is cleaned with `message::safe_html`
  (ammonia) and carries a Content-Security-Policy that allows nothing but
  images.
- An image with a Content-ID that is not marked as an attachment is part of
  the body, not a file (`message::is_inline_image`); it is not listed, counted
  or searched as an attachment.
- A click opens an attachment only if it is a document, picture or media file
  (`opens_directly`); anything that could run something is offered for saving.
  Every file the app writes for the user is marked as downloaded from the
  internet (`Zone.Identifier`).
- "Open" beside a message, and the first entry of the menu of one row,
  hand the message to the program the computer opens mail files with
  (`hand_to_mail_program`): the archived bytes as an `.eml` in the temp
  folder of opened attachments, marked as downloaded. The menu of several
  marked rows has no such entry.
- The window has three columns: folders, the message list, the message. The
  list is gpui-kit's `List` with two-line rows (`Messages: ListDelegate`), not
  a table; per-message actions hang off its right-click menu, and anything
  destructive asks first in an overlay drawn by the app itself, which a script
  can click, unlike a system dialog.
- Every screen over the window is drawn by `dialog::frame`
  (`imapbro-app/src/dialog.rs`): one of three widths, a header with the icon
  of the button that opens it, a body as tall as its content that scrolls
  once the window is too short, and a footer for the actions with the main
  one last. Forms inside are made of that module's pieces (`section`,
  `field`, `note`, `segmented`, `radio_card`, `group_row`, `helper`), and
  anything that cannot be undone asks through `dialog::confirm`, with
  `danger_button`. A new screen uses these and draws no frame of its own;
  controls in it are the default size, `small` only for helpers, never
  `xsmall`. A body's height is never a percentage: the card's own height
  follows the content, so the scrolled element is a flex item that shrinks.
  On a dark theme a card is a step lighter than the window
  (`dialog::surface`) and its lines lighter with it (`dialog::edge`): use
  those two inside a screen, not the theme's `background` and `border`.
- To the user the app archives mail; it does not "sync". The button is
  "Archive mail", the screen "Archiving mail", the log "Archiving log": a
  sync sounds like something that goes both ways, and this only ever reads
  the server. The code, the command line (`imapbro sync`) and this file
  keep the word sync for the same thing.
- The folder tree lists the folders the user has archived
  (`Listed::Archived`); a folder without a tick is not in it, even if mail
  was archived from it before. That mail is under the account, in "All
  messages", in a search, and on the restore screen, which lists every
  folder the archive holds mail of.
- The row with the search box and the main buttons has a tint of the
  accent behind it, to set it apart from the mail below.
- A sync the user starts shows the progress of each account as a screen:
  the folder it is on with how many of its new messages are fetched and how
  many messages the folder holds on the server, and for the account the
  messages gone through and the new ones. "Minimize" or the cross puts the
  screen away and the sync goes on, with mail read and searched meanwhile;
  the bar at the bottom of the window says how far it is and a click on it
  brings the screen back. A sync that starts by itself shows only that bar.
  When a sync has ended, the line that says how leads to the same screen.
- A sync can be paused, from the band or from its screen, and resumed
  (`pause_sync`, `resume_sync`). Pausing is stopping after the batch under
  way and remembering it: what was fetched is kept, resuming is a sync of
  the same accounts, which finds that mail there, and until then no sync
  starts by the clock. "Stop" ends the sync without that memory. A pause
  lasts while the window is open; it is not kept across a restart. An
  account that was under way when a sync was told to stop is never shown
  as done.
- While a job runs, that bar is a band in the theme's green with a spinner,
  so that work under way is not missed; for a sync a
  click on it brings the progress screen back. When nothing runs it is a
  quiet line with how the last job ended.
- The app keeps a log (`log.rs`): `logs/imapbro.log` beside the settings,
  with when it started and closed, how every job ended, every problem a
  job reported as the window showed it, and what a panic said, with a
  backtrace. After a panic the next start says so and where to read about
  it; "Error log" in the app's menu shows the file. No message, password or
  token is ever written there, and nothing sends it anywhere. A new job
  writes its end and its problems through `jobs::logged` or `log::problem`.
- The mailboxes of a mailcow server are added by its administrator with
  the key to the server's API (`core::mailcow`, the app's
  `mailcow_view.rs` behind "From a mailcow server…" in the menu of the
  arrow beside "Add account" on the accounts screen,
  `imapbro mailcow list|add|revoke`). The program lists the mailboxes, and
  for each one chosen makes an app password on the server: made up here,
  never shown, allowed IMAP and nothing else, named "ImapBro - <computer>".
  It logs in with it before anything is kept; then the password goes to
  the credential store and the mailbox is an ordinary account, and one
  that could not be logged in to has its app password taken off again.
  The API key is never kept: not in the settings, the store, the archive
  or a log; the command line takes it from `IMAPBRO_MAILCOW_KEY` or asks,
  never from an argument, and it goes only over https. Adding needs a key
  that may write; when the accounts are added the app offers, first, to
  make the key read-only (`--read-only-key`), never to delete it. A key
  finds itself among the server's keys by its value, cannot be made
  read-write again by itself, and the server's own service key is left
  alone; after the change the program makes sure a write is refused. In
  the app the screen keeps nothing until its last click: the chosen
  mailboxes are opened first (app password, login, list of folders; the
  server gives no list of folders otherwise), each then shows its folders
  ticked as a new account's are, the next step asks about the key, and
  only "Add the mailboxes" there makes the accounts, their folders and
  the stored passwords, and then changes the key. The key is left as it
  is if a mailbox could not be added, for trying again needs it. "Back"
  from the folders leads to the mailboxes again: one that stays ticked
  keeps its app password and its ticks, one unticked loses its app
  password, one newly ticked is opened. Closing
  the screen before the last click takes the app passwords
  off the server again. The command line leaves the folders undecided, as
  `account add` does. The archive remembers which mailcow server an
  account came from (`Event::AccountFromMailcow`, `Account::mailcow`);
  the accounts screen marks such an account with the server icon and
  names the server.
  does. mailcow answers a write with 200 whatever happened: the answer's
  `type` says. An app password taken away still logs in for some minutes.
  The mail is read at the server's own name, port 993
  (`mailcow::imap_of`); the command line can name another. Scenarios:
  `cases_mailcow.py` against `fakemailcow.py`, the API, and `fakeimap.py`
  with `passwords` set, which lets a mailbox in only with a password the
  API made. With the test hooks the API may be on this machine without
  https, and `IMAPBRO_TEST_MAILCOW_IMAP` says where its mail is.
- Microsoft 365 and Outlook.com take only Microsoft's own sign-in over
  IMAP, which is for a later version: an account on one of their servers
  (`oauth::is_microsoft`) is not tried; the form and `account add` say so.
- A button with words on it has an icon that says the same, and the same
  one for the same thing everywhere: a cross to cancel or close, a tick to
  confirm or save, an open folder to choose a place, a list to prepare a
  plan, a square to stop. The main action of a screen is filled with a
  quieter blue than the accent (`theme::BUTTON`); the accent stays for what
  is selected, linked and unread. Whatever deletes is red: the confirming
  button solid (`dialog::danger_button`), a button that leads to the
  question in red letters, the entry of a menu with a red icon.
- The restore screen lists the folders that hold mail
  (`folders::with_mail`); a folder that holds none stays as a level, with
  nothing to tick, while folders below it do.
- The head of the folder column has one button that opens every account's
  folders, or closes them all when all are open (`toggle_all_accounts`).
- Colours come from gpui-kit's theme; ours are one accent
  (`theme::ACCENT`, lighter on dark) and light or dark by the user's choice
  or the system's. Change the look only through `theme::set`: it reloads the
  theme and puts the accent back, which a bare `Theme::change` would lose.
  The dark look is a deep indigo, not black: `theme::night` gives every
  grey surface of the theme's dark colours one hue and lifts it, and the
  accent on it is a periwinkle.
  The other literal colours are the palette of
  `avatar.rs`, which marks a sender or an account with initials on a colour
  that is always the same for the same address. Nothing else is a literal
  colour.
- The message list has a section per month (`months`), so a row is known to
  the list by section and row and to everything else by its place in
  `Messages::rows`; `Messages::flat` and `path` go between the two. Several
  rows can be marked (`Messages::marked`); the list component itself only
  knows one selected row, which is the one whose message is shown.
- The app may be started twice on one archive, and the command line may
  run beside it: every window reads, one process writes at a time, and a
  job that finds the archive taken says so and changes nothing. A window
  looks every two seconds whether the database was changed by something
  else (`Archive::data_version`, `MainView::follow_the_archive`) and then
  shows it: folders and counts again, the list asked again with the
  selection kept on its messages (`Messages::reload`), the message being
  read left open unless it was deleted. A sync by the clock that finds the
  archive taken (`Archive::in_use`) says nothing and waits for its next
  turn.
- The app syncs by itself only while it is open (`MainView::sync_if_due`,
  per-archive `auto_sync_minutes` and `sync_on_start` in the settings), and
  never while a screen is open over the window. Syncing with the app closed
  is the command line's job (`imapbro sync` from a scheduled task).
- With "Minimize to the notification area" on (`Settings::minimize_to_tray`,
  off unless the user chose it) the app keeps an icon there (`tray.rs`) and
  a minimized window leaves the taskbar. The app goes on as behind any
  minimized window, a sync by the clock included. A click on the icon
  brings the window back; its menu does the same, starts a sync
  (`sync_from_the_tray`: the band only, no screen; with a job under way, a
  sync paused or a screen open the window comes up instead) and closes the
  app. Closing the window closes the app, as ever. The icon and its menu
  are the system's (the tray-icon crate) and are called in the middle of
  whatever the app is doing, so they only send an `Asked` down a channel
  and `tray_asked` acts on it. GPUI can neither hide a window nor take it
  off the taskbar; winsafe does, without `unsafe`, on the handle found
  among the thread's windows. The icon has no GUID: Windows ties one to the
  program's path, and a trial installation is at another. The menu is made
  again when the language changes.
- A second start of the app that asks for nothing on its command line, as
  the Start menu's does, opens no second window: it brings up the window of
  the app that runs, from the taskbar or the notification area, and ends
  (`instance.rs`). The app that runs listens on a port of this machine and
  writes the port and a token to `running.json` beside the settings; the
  one thing that can be asked there is the window. The first app stays the
  one that answers while it runs, and a note left by an app that was killed
  is answered by nobody, so the next start is the first again. The second
  start hands over before it touches the log or the temp files. A start
  that names an archive, or anything else, opens a window of its own, which
  is how the app is started twice on one archive.
- "Start with Windows" on the settings screen (`autostart.rs`) is a value
  under the user's own `Run` key in the registry, the program's path and
  `--background`; no administrator is needed. The registry alone says
  whether it is on, nothing in the settings: a value that is gone, or that
  names a program elsewhere, is off. Started with `--background` the app
  opens no window if it keeps the icon in the notification area
  (`WindowOptions::show` off; the first `activate_window` shows it where it
  was last), and its window as ever if it does not, or if the icon could
  not be made. A window never shown has no place to remember
  (`tray::never_shown`). Such a start while the app runs does nothing. The
  installer removes the value when the program is removed. A build with
  the test driver writes to the key `IMAPBRO_TEST_AUTOSTART` names
  instead, so that a scenario never makes the computer start a test build.
- The folder tree is a flat list drawn with indentation, not nested tree
  items: nested items fold when clicked, and a click on a folder must only
  select it. Order, hierarchy, roles and icons come from `folders.rs` and are
  shared with the restore screen.
- The app registers `assets::AllAssets`; the default `Assets` bundle has only
  about a hundred icons and anything else draws blank.
- Accounts are managed on the app's "Računi" screen (`account_view.rs`): the
  list of accounts, the folders of each with a tick for the archived ones,
  and adding an account. Adding has two steps, login and then the choice of
  folders (everything ticked but spam and deleted mail), and nothing is kept
  until both are done; then the password goes to the keyring and the account
  to the archive with every folder decided. `imapbro account add` leaves the
  folders undecided instead. A certificate that cannot be verified is never
  accepted silently: the form shows its fingerprint and the user chooses to
  pin it.
- "Pronađi poslužitelj" (`discover.rs`) runs only on the user's click and
  sends only the address's domain: to the domain's own autoconfig, to
  Mozilla's provider list, and as connection attempts to `imap.`/`mail.`.
  A domain whose mail somebody else keeps (Google Workspace, a hosting
  company) has none of those, so the domain's MX records are read too,
  from the computer's own DNS (hickory-resolver): the provider is looked
  up in Mozilla's list by the last levels of the server that receives the
  mail, and failing that, that server itself is tried at the IMAP ports.
  A provider found by the MX records is believed first: a web hosting
  company publishes settings naming itself for every domain it hosts,
  also for one whose mail is at Google. Then what the domain says of
  itself, then a server that merely answers.
- Every sync of an account ends with `Event::SyncFinished`, well or badly;
  the `sync_log` table, a line per sync, is the log the app shows
  (`log_view.rs`). It is a
  record for the user only: nothing reads it to decide anything.
- Moving an archive (`jobs::spawn_move_archive`) never works on the original:
  `Archive::copy_to` copies the packs and writes the database with `VACUUM
  INTO` under the writer's lock, the copy is opened, verified and compared,
  the window switches to it, and only then `Archive::remove_files` deletes
  the old directory. A failure at any point leaves the original as it was.
- The app opens the archive named on the command line, or else the one it had
  open last (`Settings::last_archive`). With no archive, or one that cannot
  be opened, the window shows `welcome.rs`, which creates an archive in a
  folder or opens the one in it; the "Archive" screen does the same for
  another archive while one is open. `Shell` is the window's root and holds
  either.
- Building a web view lets Windows deliver other events while it is being
  built, and gpui panics if one of them needs the app (a blinking cursor's
  timer is enough). So `MainView`, which builds one, is created at start-up
  or from a task of its own, never inside the handler of a click; see
  `Shell::ask`.
- Where folders are ticked (the accounts screen, the mailcow screen) the
  whole row of a folder is its tick and the row under the pointer stands
  out; the checkbox itself has no handler, or a click on it would count
  twice. The column of accounts scrolls. The bar of new folders in the
  window names six and leads to the accounts screen for the rest.
- An account's name, server and password are changed on the accounts screen
  (`Event::AccountChanged`); the user name is the mailbox and never changes.
  Nothing is saved until a login with the new settings has worked.
- Removing an account (`Event::AccountRemoved`) takes its folders, locations
  and logs, and the messages no other account has. Those are listed in
  `unreferenced_messages` for compaction to erase and, unlike deleted
  messages, are archived again if a sync meets them again.
- What the user sets about the app itself is on the settings screen
  (`settings_view.rs`), opened by the cog in the title bar: appearance,
  language, and syncing by the clock for the open archive. The "Archive"
  screen is about the archive only. The mark in the title bar is the app's
  own menu: the sync log, help, and "About". A control in the title bar must
  `occlude()`, or Windows takes its click for a drag of the window; a posted
  click from `drive.ps1` does not show that, an `rclick` does.
- Saved searches are the text of the search box, kept in the app's settings
  (`Settings::saved_searches`) and not in an archive: a query means the same
  in any archive, and the folder chosen in the tree is not part of it. The
  bookmark beside the search box saves, lists and removes them.
- The advanced search (`search_view.rs`) is a form over the query language,
  not a second way of searching: it writes the query text into the search
  box and is filled in from what the box holds. Its "to" date is the last
  day wanted; the query's `before:` is the day after.
- Dates are written and read through `when.rs`: the form (`DateStyle`) and
  the time zone the user chose on the settings screen, or the language's and
  the system's. Use `when::at`, `when::now` and `when::from_wall`, never
  `chrono::Local`, so that a chosen zone is honoured. The core reads a day in
  a query (`28.11.2026` or `2026-11-28`) as midnight UTC; the app moves it to
  the user's midnight (`when::day_from_utc`). The command line follows the
  same two choices: it reads them from the app's settings file
  (`imapbro-cli/src/prefs.rs`) and never writes that file. A
  date with slashes can be read two ways, so query text never carries one.
- Mail is also exported to an IMAP mailbox that is not an account of the
  archive (`restore::plan_export` / `execute_export`, job
  `spawn_export_mailbox`, form in `transfer_view/mailbox.rs`). It is restore
  without the archive's knowledge of the destination: what is there already
  is told by Message-ID alone, nothing is written to the archive, and the
  mailbox is never synced. Mail of several accounts goes below a folder per
  account; hand-picked messages go into one folder. A destination the user
  asks to keep is an `ExportProfile` in the app's settings, saved once a
  login has worked; its password is in the credential store under the same
  entry an account for that mailbox would use, so removing a profile leaves
  the password alone if the open archive has such an account. A profile
  also remembers when mail was last exported there and how it went, and the
  form starts from the profile used last. An export that is sending can be
  stopped; what was sent stays and the next plan finds it there.
- Authentication is `Password | OAuth2`. Passwords live in the OS keyring,
  never in the database or logs. `OAuth2` (`core::oauth`) is for Gmail and
  Google Workspace, which take no password over IMAP: the user signs in in
  the system browser, the browser comes back to a port on this machine with
  a code (`oauth::Flow`, with PKCE), and the code is exchanged for a refresh
  token, kept in the keyring under an entry of its own
  (`credentials::store_token`). Every connection makes a fresh access token
  from it and logs in with XOAUTH2 (`imap::Login::Token`); code that
  connects an account asks `oauth::login_for`, never the keyring directly.
  No server of ours takes part, and none may: that is what keeps the app
  out of Google's yearly security assessment. The command line adds such
  an account with `account add --google`: it prints the page's address,
  opens it, and waits.
- On the accounts screen a mailbox at Google (`oauth::Provider::for_host`)
  is signed in to on Google's page when the app has a registration; an app
  password stays a choice beside it, and the only way without one. The
  sign-in is the form's first step (`jobs::spawn_sign_in`): it opens the
  browser, can be cancelled while it waits, and offers the page's address
  for copying. As with a password, nothing is kept until the folders are
  chosen. An account added this way has no server fields to edit and a
  "Sign in again…" for when Google stops honouring the saved sign-in. A
  folder of flagged mail (Gmail's "Starred") starts unticked like spam and
  deleted mail: it is a second view of mail that is in other folders.
- The app's registration with Google (client id and "secret") is not in the
  repository. `oauth::Client::google` reads it from
  `IMAPBRO_GOOGLE_CLIENT_ID` / `IMAPBRO_GOOGLE_CLIENT_SECRET`, or from
  `google-oauth.json` beside the app's settings (the file Google's console
  offers for download works as it is). A build carries one built in only if
  `IMAPBRO_BUILD_GOOGLE_CLIENT_ID` / `IMAPBRO_BUILD_GOOGLE_CLIENT_SECRET`
  were set when it was compiled; the environment and the file come before
  it. Whether a release is built that way is the owner's decision, to be
  made before Google's verification.
- The page the browser shows when a sign-in comes back is the app's own
  (`brand::page`): its mark, a heading and a sentence in the user's
  language, with the browser's own light or dark colours. The core's pages
  (`oauth::Pages::default`) are plain English, for the command line.
- The command line asks for a password only at a terminal
  (`ask_password`). Run by a script or a scheduled task with no password in
  `IMAPBRO_PASSWORD` or the store, it says so and ends: the prompt reads
  the console whatever the input is, and would wait for ever.
- A local account (`AuthKind::Local`, `Archive::add_local_account`,
  `Account::is_local`) holds imported mail and has no server: host and user
  name are empty and nothing is in the keyring. It is an account like any
  other for browsing, search, export and removal. Sync passes it by, and it
  can be the source of a restore but never its destination
  (`restore::check_destination`). Code that reaches for an account's host,
  user name or password asks `is_local` first; in the app it has no sync
  button, no "Edit…", no folder ticks, and the restore screen does not list
  it under "To account".
- Mail files go in and out through `core::transfer`. Import reads a directory
  of `.eml` files (each sub-directory becomes a folder) or one mbox file, into
  a local account; its folders are archived and decided from the start.
  The local account is found by its name
  whatever the case of its letters, in the app and on the command line.
  Import is idempotent: a message its folder already has is skipped, and one
  the user deleted from the archive stays deleted. Export writes what the
  archive holds, mail since deleted on the server included: one `.eml` per
  message under `<account>/<folder>/`, or one mbox (mboxrd) per folder, and
  never overwrites a file. The bytes of an mbox are kept verbatim, line
  endings too, so what `export_mbox` wrote comes back with the same hashes;
  mbox carries no flags and no received date.
- The app's "Import / export" screen (`transfer_view.rs`, jobs
  `spawn_import` / `spawn_export`) is an overlay like the others. An import
  goes into the archive's local account, found by name without regard to case
  and made if there is none; the name of an account with a server is refused.
  An export covers everything, the account or folder selected in the folder
  column, or the messages marked in the list, whichever the user picks. The
  import takes the writer for as long as it runs; the export only reads.
- There is one edition, the same program for everybody: no license key,
  no activation, no limit on mailboxes and nothing that asks a server
  whether the program may run. That business users must buy a license is
  a term of the license text on the website, not something the program
  checks (the owner's decision of 4 Dec 2026; editions with a key were
  built and taken out again, commit `aa09f15` and its revert).

## Text and languages

- English is the app's language; Croatian (the user's own language) and
  German are translations. Every text a user can see is written in English inside
  `t!("…")` (`imapbro-app/src/i18n.rs`), with values passed by name:
  `t!("Copying: {copied} of {total}", copied = a, total = b)`. That English
  is also the key of the translation.
- Translations are `locales/<code>/*.json` (`hr`, `de`),
  `"English": "translation"`, built into the program. A test fails if a
  `t!` text lacks a translation in any language, if a translation is no
  longer used, or if two files of a language translate the same text
  differently. So a new text means a new line in every language in the
  same change. German addresses the user as "Sie".
- A new language is a variant of `i18n::Language` (its code, its own name,
  its files, how it writes dates) and a directory of the same six files;
  the settings screen lists the languages by their own names in a select,
  in the order of `Language::ALL`.
- No plural forms: word counts as "Messages: 5", not "5 messages", where a
  singular would read wrong.
- The language is `IMAPBRO_LANG`, else the settings (chosen on the settings
  screen), else the system's if it is one of ours, else English. Tests and
  `drive.ps1` runs are in English unless `IMAPBRO_LANG` says `hr` or `de`.
- Errors from the core (`error_chain`) are English and are passed into
  translated texts as values. Dates follow the language unless the user
  chose a form for them (`when.rs`). The date picker's calendar is the
  component's own and names months and days in English.

## Out of scope for v1

OAuth2 for Microsoft 365, SMTP journaling, PST, compliance features, archive
encryption (the pack format has a codec byte reserved for it), IMAP IDLE.

## Conventions

- Code, comments, commit messages and the app's source text in English; the
  user talks in Croatian.
- No `unsafe`. Message content is untrusted input.
- No `LICENSE` file until the licensing model is decided.
  `packaging/windows/license.txt` is a placeholder for the installer's
  licence page and grants nothing; the owner writes the real one.
- `packaging/notices/THIRD-PARTY-NOTICES.txt` lists the software of others
  that both programs are built from, with the licence texts; it will ship
  with the program. `python -I dev/notices.py write` generates it from
  Cargo.lock with cargo-about 0.9.3, and `check` says whether it still
  matches. The licences allowed are `accepted` in
  `packaging/notices/about.toml`: a dependency under any other stops the
  generator, and the owner decides about it. Regenerate after changing
  dependencies.
- The app's mark is the owner's design: the SVGs in
  `crates/imapbro-app/assets/icon/` (a detailed and a small drawing, each for
  light and dark). `brand::mark` draws them in the window; `imapbro.ico` is
  drawn from the same shapes by `dev/icon.py` and built into both programs
  by their `build.rs` (winresource), with the publisher's name. The help
  link is `brand::HELP_URL`.
- Releases are packaged and signed as the owner's other app is: Inno
  Setup, per user, and Azure Artifact Signing through signtool, run from the
  owner's machine and not from CI. Everything for it is here and nothing
  reaches into the other project. Do not build a release or sign anything
  unless asked; a trial (`-Test`) signs nothing. This repository is public:
  the Azure tenant and application ids, like the signing secret, stay out of
  it.

## Releases

```
pwsh -File dev\release\build-release.ps1 -Test    # a trial: unsigned, a test installation
pwsh -File dev\release\build-release.ps1          # a release, from a clean commit
pwsh -File dev\release\sign.ps1 -Files <file> [-VerifyOnly]
pwsh -File dev\release\set-signing-secret.ps1 [-Check | -SelfTest]
python dev/release/wizard.py                      # the installer's pictures again
```

- `build-release.ps1` checks first (version `X.Y.Z` from
  `[workspace.package]`, a clean commit, `dev/notices.py check`, a licence
  text that is no placeholder), builds both programs with the `dist`
  profile and `--remap-path-prefix`, proves with `exe_paths.py` that they
  carry no path and no user name of the machine, signs them, builds the
  installer (`packaging/windows/imapbro.iss`; ISCC signs the uninstaller
  and the installer through `sign.ps1`), checks every signature again and
  writes `SHA256SUMS.txt` and `build.txt` to `target\release-out\<version>`.
  Whatever fails leaves `DO-NOT-PUBLISH.txt` there. It uploads nothing.
- A trial goes to `target\release-out\test-<version>`, always with
  `DO-NOT-PUBLISH.txt`: built from the tree as it is, unsigned, installed
  under an AppId and a directory of its own (`/DTestInstall`) so that it
  never mixes with a real installation, and without the licence page while
  the licence is the placeholder.
- `sign.ps1` signs and then checks what it signed: `signtool verify /pa`,
  the publisher `Sve je dobro j.d.o.o.`, a timestamp. Which account,
  profile and app registration it uses is in
  `dev/release/signing.local.json`, not checked in, or in
  `IMAPBRO_SIGN_*` (`config.ps1` says which fields); the secret is in
  Credential Manager under the entry that file names, and goes only into
  the environment of the signtool process. The entry is the one the
  owner's other app uses: one app registration signs for the publisher.
- The tools are in `dev/release/tools`, not checked in: Inno Setup 7.1.1
  portable, the Artifact Signing client 1.0.151, and what each was fetched
  as. `README.md` there says where they came from and how they were
  verified. signtool is the Windows SDK's.
- The installer is per user (`%LOCALAPPDATA%\Programs\ImapBro`), installs
  `imapbro-app.exe`, `imapbro.exe`, `THIRD-PARTY-NOTICES.txt` and, once
  there is one, `LICENSE.txt`, and leaves settings and archives alone when
  it is removed. Its `AppId` never changes. English, Croatian and German by
  the language of Windows; `packaging/windows/README.md` is about the
  Croatian messages, a changed copy of Inno Setup's unofficial ones.
- The installer and the uninstaller are Inno Setup's code, so the notices
  name it: `packaging/notices/inno-setup-license.txt` must be the licence
  of the Inno Setup in the tools, or `dev/notices.py` stops.

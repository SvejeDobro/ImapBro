# ImapBro

ImapBro keeps a copy of your e-mail on your own computer. It downloads mail
from IMAP accounts into a local archive, lets you search and read it there,
and can put it back on a mail server when you need it: after a mailbox was
emptied by mistake, when moving to another provider, or simply to have your
mail somewhere that is yours.

It is a desktop app for Windows with a command-line tool beside it, written
in Rust.

## What it does

- **Archives IMAP accounts.** Several accounts in one archive; you choose
  which folders of each are archived. A sync fetches only what is new and
  never changes anything on the server.
- **Keeps what the server loses.** A message deleted on the server stays in
  the archive.
- **Search.** Full text with operators such as `from:`, `has:attachment` and
  `since:`, forgiving of accents.
- **Reads mail as it was sent.** HTML messages are shown the way their sender
  laid them out, without telling the sender you opened them: pictures from
  the internet load only when you ask.
- **Restore.** Puts archived mail back on a server, into the same or another
  account, without duplicating what is already there. You see the plan before
  anything is written.
- **Import and export.** Reads and writes `.eml` files and MBOX, so mail can
  come from and go to other programs.
- **Syncs by itself** while the app is open, as often as you like.
- **English and Croatian**, light and dark.

## How the archive is kept

An archive is one folder that you pick. Every message is stored as the exact
bytes the server sent, compressed, in append-only files; the database and the
search index beside them can be rebuilt from those files alone. Passwords are
kept in the operating system's credential store, never in the archive.

## Status

ImapBro is in development and has not been released. There is no installer
yet, and the licence has not been decided; until it is, no licence is granted.

## Building and running

You need a current Rust toolchain; on Windows also the MSVC build tools and
the Windows SDK.

```
cargo run --release -p imapbro-app
```

The first start asks where the archive should live. To open a particular
archive, give its folder: `cargo run --release -p imapbro-app -- D:\Mail`.

The command-line tool does the same work without a window:

```
cargo run --release -p imapbro-cli -- --help
```

```
imapbro init <archive>             create an archive
imapbro account add <archive> ...  add an IMAP account
imapbro sync <archive>             fetch new mail
imapbro search <archive> <query>   find messages
imapbro restore <archive> ...      put mail back on a server
imapbro import | export            read and write .eml and MBOX files
imapbro export-imap <archive> ...  send archived mail to any IMAP mailbox
imapbro verify <archive>           check every stored message
```

Tests: `cargo test --workspace`. The tests that talk to a mail server need
the test server from `dev/docker-compose.yml`.

## Help

<http://imapbro.com/help>

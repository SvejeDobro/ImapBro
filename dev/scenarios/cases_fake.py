"""Scenarios against the made-up server (fakeimap.py): what the program
does with a server that is like Gmail, or untidy, or outright difficult.
"""
from __future__ import annotations

from collections import Counter

import corpus
from cases import ONLY, scenario
from fakeimap import FakeServer
from kit import Archive, Context, HOST, mirror, sound

# Commands that read; a sync may send nothing else.
READING = {"CAPABILITY", "LOGIN", "LIST", "EXAMINE", "UID FETCH", "LOGOUT", "NOOP", "STATUS", "NAMESPACE", "ID",
           "ENABLE", "CLOSE", "UNSELECT"}


def fake(function):
    """A scenario that brings its own server and needs none from Docker;
    once is enough, whatever server the others run against."""
    ONLY[function.__name__] = ("dovecot",)
    return scenario(function)


def made_up(ctx: Context, *quirks: str, delimiter: str | None = "/") -> FakeServer:
    server = FakeServer(ctx.log, delimiter=delimiter, quirks=quirks)
    ctx.closing.append(server.close)
    return server


def account_on(ctx: Context, archive: Archive, server: FakeServer, user: str = "ana@example.com",
               name: str = "Ured") -> int:
    ran = archive.run("account", "add", archive.path, "--name", name, "--host", HOST, "--port", server.port,
                      "--username", user, "--unencrypted")
    ctx.credentials.add(f"{user}@{HOST}:{server.port}")
    account = int(ran.out.split("Added account ")[1].split(":")[0])
    archive.take_all(account)
    return account


def only_read(ctx: Context, server: FakeServer, what: str) -> None:
    names = {command.split(" ")[0] if not command.startswith("UID ") else " ".join(command.split(" ")[:2])
             for command in server.commands}
    ctx.check(names <= READING, f"{what} sends nothing that could change the mailbox", sorted(names - READING))
    ctx.check(not server.unknown, f"{what} sends nothing the server does not know", server.unknown[:5])


def filled(server: FakeServer, seed: int, count: int = 30, folders=("INBOX", "Sent")) -> list:
    mails = corpus.build(seed, count, ["plain", "rich", "emoji", "latin2_qp", "no_message_id", "empty_body"])
    flags = [(), ("\\Seen",), ("\\Seen", "\\Answered"), ("\\Flagged",), ("Oznaka", "\\Seen")]
    for number, mail in enumerate(mails):
        server.put(folders[number % len(folders)], mail.raw, flags[number % len(flags)])
    return mails


@fake
def fake_a_folder_of_twenty_thousand(ctx: Context):
    """What a sync holds in memory does not grow with the folder: the list
    of a large folder is read as it comes, not kept whole."""
    server = made_up(ctx)
    server.add("INBOX")
    count = 20000
    for number in range(count):
        server.put("INBOX", f"Message-ID: <{ctx.seed}.{number}@example.com>\r\nSubject: Poruka {number}\r\n"
                            f"\r\nTekst {number}.\r\n".encode(), ("\\Seen",) if number % 2 else ())
    small = made_up(ctx)
    small.add("INBOX")
    small.put("INBOX", b"Subject: Jedna\r\n\r\nSama.\r\n")

    archive = ctx.archive()
    account = account_on(ctx, archive, server)
    other = account_on(ctx, archive, small, user="iva@example.com", name="Mali")
    first = archive.run("sync", archive.path, "--account", account)
    ctx.equal(archive.last_run(account).get("fetched"), count, "every message is fetched")
    archive.run("sync", archive.path, "--account", other)
    base = archive.run("sync", archive.path, "--account", other).peak_mb
    again = archive.run("sync", archive.path, "--account", account)
    ctx.equal(archive.last_run(account).get("fetched"), 0, "a second sync fetches nothing")
    # Held whole, the list alone took seven kilobytes a message: 140 MB here.
    ctx.check(again.peak_mb < base + 20, "a sync of a large folder with nothing new holds little more than "
              "one of a folder with a single message", f"{again.peak_mb:.0f} MB against {base:.0f} MB")
    ctx.check(first.peak_mb < base + 20, "and so does the sync that fetches it all",
              f"{first.peak_mb:.0f} MB against {base:.0f} MB")
    sound(ctx, archive)


@fake
def fake_a_plain_server(ctx: Context):
    """The made-up server, behaving: the baseline for the others, and the
    proof that a sync only reads."""
    server = made_up(ctx)
    server.add("INBOX")
    server.add("Sent", "\\Sent")
    server.add("Trash", "\\Trash")
    filled(server, ctx.seed)
    archive = ctx.archive()
    account = account_on(ctx, archive, server)
    server.forget()
    archive.sync()
    only_read(ctx, server, "a sync")
    ctx.check(not server.sent("SELECT"), "a sync opens folders for reading only", server.sent("SELECT"))
    mirror(ctx, archive, account, server)
    archive.sync()
    ctx.equal(archive.last_run(account).get("fetched"), 0, "a second sync fetches nothing")
    bodies = [command for command in server.commands if "BODY" in command and "HEADER" not in command]
    ctx.check(all("PEEK" in command for command in bodies), "messages are fetched without marking them read",
              [command for command in bodies if "PEEK" not in command][:3])
    sound(ctx, archive)


@fake
def fake_untidy_answers(ctx: Context):
    """Every legal oddity of how a server may answer, one at a time and all
    together: the archive is the same."""
    oddities = ["noise", "uid_last", "split_fetch", "literal_names", "lowercase", "no_special_use", "slow",
                "wrong_size"]
    for quirks in [*[(quirk,) for quirk in oddities], tuple(oddities)]:
        label = "+".join(quirks) if len(quirks) == 1 else "all of them"
        server = made_up(ctx, *quirks)
        server.add("INBOX")
        server.add("Sent", "\\Sent")
        server.add("S razmakom i \"navodnicima\"")
        filled(server, ctx.seed, 20, ("INBOX", "Sent", "S razmakom i \"navodnicima\""))
        archive = ctx.archive("archive-" + label.replace("+", "-").replace(" ", "-"))
        ran = archive.run("account", "add", archive.path, "--name", "Ured", "--host", HOST, "--port", server.port,
                          "--username", "ana@example.com", "--unencrypted", ok=None)
        ctx.credentials.add(f"ana@example.com@{HOST}:{server.port}")
        if not ctx.check(ran.code == 0, f"{label}: the account can be added", ran.text[-300:]):
            continue
        archive.take_all(1)
        ran = archive.sync(ok=None)
        ctx.check(ran.code == 0, f"{label}: the sync ends well", ran.text[-400:])
        mirror(ctx, archive, 1, server, label)
        archive.sync(ok=None)
        ctx.equal(archive.last_run(1).get("fetched"), 0, f"{label}: a second sync fetches nothing")
        only_read(ctx, server, f"{label}: a sync")
        sound(ctx, archive, label)


@fake
def fake_gmail(ctx: Context):
    """Folders as Gmail has them: a parent that holds no mail, every message
    also in All Mail, starred ones in Starred as well."""
    server = made_up(ctx)
    server.add("INBOX")
    server.add("[Gmail]", "\\Noselect", "\\HasChildren")
    for name, role in [("All Mail", "\\All"), ("Sent Mail", "\\Sent"), ("Starred", "\\Flagged"),
                       ("Drafts", "\\Drafts"), ("Spam", "\\Junk"), ("Trash", "\\Trash"), ("Important", "\\Important")]:
        server.add(f"[Gmail]/{name}", role, "\\HasNoChildren")
    server.add("Posao")
    mails = corpus.build(ctx.seed, 30, ["plain", "rich", "emoji"])
    for number, mail in enumerate(mails):
        server.put("[Gmail]/All Mail", mail.raw, ("\\Seen",))
        server.put(["INBOX", "[Gmail]/Sent Mail", "Posao"][number % 3], mail.raw, ("\\Seen",))
        if number % 5 == 0:
            server.put("[Gmail]/Starred", mail.raw, ("\\Seen", "\\Flagged"))
    server.put("[Gmail]/Spam", corpus.simple(ctx.seed + 1, 1)[0].raw)

    archive = ctx.archive()
    account = account_on(ctx, archive, server, "netko@gmail.com", "Gmail")
    archive.sync()
    known = archive.locations(account)
    ctx.check("[Gmail]" not in known, "the parent that holds no mail is not a folder of the archive", sorted(known))
    mirror(ctx, archive, account, server)
    ctx.equal(len(archive.hashes()), 31, "a message that is in three folders is stored once")
    exported = archive.exported()
    ctx.equal(Counter(len(hashes) for hashes in exported.values()),
              Counter(len(messages) for messages in server.snapshot().values() if messages),
              "an export writes each folder's messages")

    # Into an empty mailbox of the same shape: every folder gets its own.
    other = made_up(ctx)
    for name, folder in server.folders_.items():
        other.add(name, *folder.attributes)
    target = account_on(ctx, archive, other, "drugi@gmail.com", "Drugi")
    archive.run("restore", archive.path, "--from", account, "--to", target)
    want = {name: Counter(seen.hash for seen in messages.values()) for name, messages in server.snapshot().items()}
    got = {name: Counter(seen.hash for seen in messages.values()) for name, messages in other.snapshot().items()}
    ctx.equal(got, want, "a restore fills every folder as it was, the shared messages in each")
    ran = archive.run("restore", archive.path, "--from", account, "--to", target)
    ctx.check("already in place" in ran.out, "a second restore has nothing to do", ran.out[-200:])


@fake
def fake_a_server_that_rewrites(ctx: Context):
    """A server that changes what it is given and does not say where it put
    it: a restore is still not repeated."""
    source = made_up(ctx)
    source.add("INBOX")
    source.add("Sent", "\\Sent")
    mails = filled(source, ctx.seed)
    archive = ctx.archive()
    account = account_on(ctx, archive, source)
    archive.sync()

    target_server = made_up(ctx, "rewrites", "no_uidplus")
    target_server.add("INBOX")
    target = account_on(ctx, archive, target_server, "novi@example.com", "Novi")
    archive.run("restore", archive.path, "--from", account, "--to", target)
    counts = {name: len(messages) for name, messages in target_server.snapshot().items()}
    ctx.equal(counts, {name: len(messages) for name, messages in source.snapshot().items()},
              "every message arrives, in a folder that was made for it where there was none")
    archive.run("restore", archive.path, "--from", account, "--to", target)
    again = {name: len(messages) for name, messages in target_server.snapshot().items()}
    without_id = sum(1 for mail in mails if mail.message_id is None)
    doubled = sum(again.values()) - sum(counts.values())
    ctx.check(doubled <= without_id, "a second restore sends nothing that has a Message-ID", f"{doubled} sent again")
    if doubled:
        ctx.known(False, "nor anything without a Message-ID, on a server that rewrites messages",
                  f"{doubled} of {without_id} sent again: they are neither where the log says nor the same bytes")
    # Once the destination is synced, the archive knows what is there.
    archive.take_all(target)
    archive.sync()
    archive.run("restore", archive.path, "--from", account, "--to", target)
    after = sum(len(messages) for messages in target_server.snapshot().values())
    ctx.check(after - sum(again.values()) <= without_id,
              "once the destination has been synced, still nothing with a Message-ID is sent again",
              f"{after - sum(again.values())} sent again")


@fake
def fake_flags_the_server_will_not_keep(ctx: Context):
    """A server without keywords still gets the mail, with the flags it has."""
    source = made_up(ctx)
    source.add("INBOX")
    filled(source, ctx.seed, 20, ("INBOX",))
    archive = ctx.archive()
    account = account_on(ctx, archive, source)
    archive.sync()
    strict = made_up(ctx, "no_keywords")
    strict.add("INBOX")
    target = account_on(ctx, archive, strict, "novi@example.com", "Novi")
    ran = archive.run("restore", archive.path, "--from", account, "--to", target, ok=None)
    ctx.check(ran.code == 0, "the restore ends well", ran.text[-300:])
    want = Counter((seen.hash, tuple(sorted(flag for flag in seen.flags if flag.startswith("\\"))))
                   for seen in source.snapshot()["INBOX"].values())
    got = Counter((seen.hash, tuple(sorted(seen.flags))) for seen in strict.snapshot()["INBOX"].values())
    ctx.equal(got, want, "every message is there with its system flags")


@fake
def fake_folders_that_cannot_be_used(ctx: Context):
    """A folder that may not be opened fails alone; a server that makes no
    folders says so and still takes what it has a folder for."""
    server = made_up(ctx)
    server.add("INBOX")
    server.add("Zajednicko", denied="You have no right to open this folder.")
    server.add("Sent", "\\Sent")
    filled(server, ctx.seed)
    archive = ctx.archive()
    account = account_on(ctx, archive, server)
    ran = archive.sync(ok=None)
    ctx.check(ran.code != 0, "the sync ends with a non-zero code", ran.code)
    ctx.check("You have no right to open this folder." in ran.text, "the server's own words are shown",
              ran.text[-400:])
    ctx.equal(archive.last_run(account).get("failed_folders"), 1, "one folder failed")
    mirror(ctx, archive, account, server, only={"INBOX", "Sent"})

    fixed = made_up(ctx, "no_create")
    fixed.add("INBOX")
    target = account_on(ctx, archive, fixed, "novi@example.com", "Novi")
    ran = archive.run("restore", archive.path, "--from", account, "--to", target, ok=None)
    ctx.check(ran.code != 0 and "folders cannot be made here" in ran.text,
              "a folder that cannot be made is said so, in the server's words", ran.text[-400:])
    ctx.equal(Counter(seen.hash for seen in fixed.snapshot()["INBOX"].values()),
              Counter(seen.hash for seen in server.snapshot()["INBOX"].values()),
              "the folder that was there got its mail")


@fake
def fake_mail_that_goes_while_it_is_fetched(ctx: Context):
    """Messages listed but gone by the time they are asked for are not an
    error and not in the archive."""
    server = made_up(ctx, "vanishing")
    server.add("INBOX")
    filled(server, ctx.seed, 30, ("INBOX",))
    archive = ctx.archive()
    account = account_on(ctx, archive, server)
    ran = archive.sync(ok=None)
    ctx.check(ran.code == 0, "the sync ends well", ran.text[-300:])
    held = {row["uid"] for row in archive.locations(account)["INBOX"]["rows"]}
    ctx.equal(held, {uid for uid in server.snapshot()["INBOX"] if uid % 3}, "what could be fetched is archived")
    server.quirks.discard("vanishing")
    archive.sync()
    mirror(ctx, archive, account, server, "once they can be fetched")
    sound(ctx, archive)


@fake
def fake_a_folder_renumbered_every_time(ctx: Context):
    """A server that gives a folder another UIDVALIDITY at every visit costs
    downloads, not mail and not disk."""
    server = made_up(ctx, "new_uidvalidity")
    server.add("INBOX")
    filled(server, ctx.seed, 20, ("INBOX",))
    archive = ctx.archive()
    account = account_on(ctx, archive, server)
    for visit in range(1, 4):
        ran = archive.sync(ok=None)
        ctx.check(ran.code == 0, f"sync {visit} ends well", ran.text[-300:])
        ctx.equal(len(archive.hashes()), len({seen.hash for seen in server.snapshot()["INBOX"].values()}),
                  f"sync {visit}: every message is stored, once")
        live = [row for row in archive.locations(account)["INBOX"]["rows"] if row["gone"] is None]
        ctx.equal(len(live), 20, f"sync {visit}: the folder has its twenty messages, once")
    sound(ctx, archive)


@fake
def fake_the_line_goes_dead(ctx: Context):
    """The connection dropped at each kind of command, in turn: the sync
    fails in words, the archive is sound, and the next sync finishes."""
    server = made_up(ctx)
    server.add("INBOX")
    server.add("Sent", "\\Sent")
    filled(server, ctx.seed, 40)
    for command, number in [("LOGIN", 1), ("LIST", 1), ("EXAMINE", 1), ("EXAMINE", 2), ("UID FETCH", 1),
                            ("UID FETCH", 2), ("UID FETCH", 3), ("LOGOUT", 1)]:
        label = f"{command} {number}"
        archive = ctx.archive("archive-" + label.replace(" ", "-").lower())
        server.drop_at = {}
        account = account_on(ctx, archive, server)
        server.forget()
        server.drop_at = {command: number}
        ran = archive.sync(ok=None, timeout=120)
        ctx.check("panicked" not in ran.err and ran.seconds < 60, f"dropped at {label}: the sync ends, and soon",
                  f"{ran.seconds:.0f} s")
        if command != "LOGOUT":
            ctx.check(ran.code != 0, f"dropped at {label}: the sync ends with a non-zero code", ran.text[-300:])
        sound(ctx, archive, f"dropped at {label}")
        server.drop_at = {}
        archive.sync()
        mirror(ctx, archive, account, server, f"after the drop at {label}")


@fake
def fake_a_server_without_login(ctx: Context):
    """A server that takes no password over this connection is refused in
    words, and nothing is added."""
    server = made_up(ctx, "login_disabled")
    server.add("INBOX")
    archive = ctx.archive()
    ran = archive.run("account", "add", archive.path, "--name", "x", "--host", HOST, "--port", server.port,
                      "--username", "ana@example.com", "--unencrypted", ok=None)
    ctx.credentials.add(f"ana@example.com@{HOST}:{server.port}")
    ctx.check(ran.code != 0 and "LOGIN is switched off here" in ran.text, "the refusal carries the server's words",
              ran.text[-300:])
    with archive.db() as db:
        ctx.equal(db.execute("SELECT COUNT(*) FROM accounts").fetchone()[0], 0, "no account is added")


@fake
def fake_dots_between_folders(ctx: Context):
    """Mail from a server with slashes goes to one with dots and everything
    below the Inbox, and comes back."""
    source = made_up(ctx)
    for name, role in [("INBOX", ()), ("Sent", ("\\Sent",)), ("Projekti", ()), ("Projekti/2026", ()),
                       ("Projekti/2026/Ponude", ())]:
        source.add(name, *role)
    filled(source, ctx.seed, 30, ("INBOX", "Sent", "Projekti", "Projekti/2026", "Projekti/2026/Ponude"))
    archive = ctx.archive()
    account = account_on(ctx, archive, source)
    archive.sync()

    dotted = made_up(ctx, delimiter=".")
    dotted.add("INBOX")
    dotted.add("INBOX.Sent", "\\Sent")
    target = account_on(ctx, archive, dotted, "novi@example.com", "Novi")
    archive.run("restore", archive.path, "--from", account, "--to", target)
    want = {name: Counter(seen.hash for seen in messages.values()) for name, messages in source.snapshot().items()}
    got = {name: Counter(seen.hash for seen in messages.values()) for name, messages in dotted.snapshot().items()}
    ctx.equal(got, {"INBOX": want["INBOX"], "INBOX.Sent": want["Sent"], "INBOX.Projekti": want["Projekti"],
                    "INBOX.Projekti.2026": want["Projekti/2026"],
                    "INBOX.Projekti.2026.Ponude": want["Projekti/2026/Ponude"]},
              "each folder arrives under the name the other server would give it")


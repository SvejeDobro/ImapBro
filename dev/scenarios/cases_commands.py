"""Scenarios of the command line itself: every command and option a person
may type, with what it prints. What the commands do to an archive and a
server is in cases.py; here it is that each of them is there, takes what
its help says, and says what is so.
"""
from __future__ import annotations

import hashlib
import re
import ssl
import subprocess
import time
from collections import Counter
from datetime import datetime, timezone
from email.message import EmailMessage
from email.utils import format_datetime

import corpus
import kit
from cases import fill, multiset, only_on, same_mail, scenario
from kit import HOOKED, HOST, Context, mirror, sha256, sound

STARTTLS_PORT = 31143
HIT = re.compile(r"^([0-9A-Fa-f]{12})  (.{16})  ([@ ]) (.{28})  (.*)$")


def letter(token: str, when: datetime, sender: str = "Marta Kovač <marta@example.com>", cc: str | None = None,
           attachment: str | None = None) -> corpus.Mail:
    """One message whose every part the scenario knows."""
    message = EmailMessage()
    message["From"] = sender
    message["To"] = "Primatelj Testni <primatelj@example.com>"
    if cc:
        message["Cc"] = cc
    message["Subject"] = f"Ponuda {token}"
    message["Date"] = format_datetime(when)
    message["Message-ID"] = f"<{token}@commands.example.com>"
    message.set_content(f"Dobar dan,\n\nu privitku je ponuda.\nOznaka: {token}\n")
    if attachment:
        message.add_attachment(b"%PDF-1.4 cjenik", maintype="application", subtype="pdf", filename=attachment)
    return corpus.Mail("letter", corpus.crlf(message.as_bytes()), token, message["Message-ID"], bool(attachment),
                       when.timestamp())


def hits(text: str) -> list[re.Match]:
    return [match for match in map(HIT.match, text.splitlines()) if match]


def total(text: str) -> int:
    found = re.search(r"^(\d+) messages match\.$", text, re.M)
    return int(found[1]) if found else -1


def packs(archive) -> dict[str, str]:
    return {path.name: sha256(path.read_bytes()) for path in sorted((archive.path / "packs").iterdir())}


def packs_size(archive) -> int:
    return sum(path.stat().st_size for path in (archive.path / "packs").iterdir())


# ---- reading ---------------------------------------------------------------

@scenario
def messages_are_listed_and_shown(ctx: Context):
    """`search` lists what matches, newest first and as many as asked for,
    within an account or a folder; `show` prints one message and `--eml`
    writes it out as it was received."""
    user, other = ctx.user("a"), ctx.user("b")
    box, second = ctx.mailbox(user), ctx.mailbox(other)
    box.create("Sent")
    plain = corpus.simple(ctx.seed, 14)
    fill(box, plain, ["INBOX", "Sent"], flags=("",))
    special = letter(f"zqshow{ctx.seed}", datetime(2026, 11, 20, 9, 15, tzinfo=timezone.utc),
                     cc="Ivo Kopija <ivo@example.com>", attachment="cjenik.pdf")
    fill(box, [special], flags=("",))
    fill(second, corpus.simple(ctx.seed + 50, 4), flags=("",))
    archive = ctx.archive()
    a, b = archive.add_account(user, "Prvi"), archive.add_account(other, "Drugi")
    archive.take_all(a)
    archive.take_all(b)
    archive.sync()
    state = (archive.hashes(), archive.locations(a), packs(archive))

    everything = archive.run("search", archive.path)
    listed = hits(everything.out)
    ctx.equal(total(everything.out), 19, "a search for nothing counts every message")
    ctx.equal(len(listed), 19, "and lists each of them on a line")
    ids = [match[1].lower() for match in listed]
    ctx.check(all(any(digest.lower().startswith(one) for digest in archive.hashes()) for one in ids),
              "each line begins with the message's id", ids[:3])
    # The corpus dates its mail one after another, the first the newest.
    order = [int(number) for number in re.findall(rf"zq{ctx.seed}x(\d+)k", everything.out)]
    ctx.equal(order, sorted(order), "the newest message comes first")
    ctx.check(len(order) == 14, "every message of the first mailbox is in the list", order)

    few = archive.run("search", archive.path, "--limit", 5)
    ctx.equal([match[1] for match in hits(few.out)], [match[1] for match in listed[:5]],
              "--limit shows that many, the newest ones")
    ctx.equal(total(few.out), 19, "and still says how many match")
    ctx.equal(total(archive.run("search", archive.path, "--account", b).out), 4, "--account narrows to one account")
    ctx.equal(total(archive.run("search", archive.path, "--account", a, "--folder", "Sent").out), 7,
              "--folder narrows to one folder of it")
    ran = archive.run("search", archive.path, "--account", a, "--folder", "Nema je", ok=False)
    ctx.check("no folder named" in ran.err, "a folder that is not there is said so", ran.text[-200:])
    ran = archive.run("search", archive.path, "--folder", "Sent", ok=False)
    ctx.check(ran.err.strip() and "panicked" not in ran.err, "--folder without --account is refused in words",
              ran.text[-200:])

    found = hits(archive.run("search", archive.path, special.token).out)
    ctx.equal(len(found), 1, "a message is found by the word only it has")
    if not found:
        return
    line = found[0]
    ctx.equal(line[3], "@", "a message with a file is marked so in the list")
    ctx.check(line[4].startswith("Marta Kova") and special.token in line[5],
              "the line says who sent it and its subject", line[0])
    ctx.equal(hits(everything.out)[ids.index(line[1].lower())][3], "@", "and so in the list of everything")
    ctx.check(all(match[3] == " " for match in listed if match[1] != line[1]),
              "a message without a file has no such mark")

    shown = archive.run("show", archive.path, line[1]).out
    for what, part in {"the sender": "From:    Marta Kovač <marta@example.com>",
                       "the receiver": "To:      Primatelj Testni <primatelj@example.com>",
                       "who else got it": "Cc:      Ivo Kopija <ivo@example.com>",
                       "the subject": f"Subject: Ponuda {special.token}",
                       "its file": "Attachment: cjenik.pdf",
                       "its text": f"Oznaka: {special.token}"}.items():
        ctx.check(part in shown, f"show prints {what}", shown[:600])
    ctx.check("Cc:" not in archive.run("show", archive.path, ids[ids.index(line[1].lower()) - 1]).out,
              "a message sent to nobody else has no Cc line")

    full = next(digest for digest in archive.hashes() if digest.lower().startswith(line[1].lower()))
    ctx.equal(archive.run("show", archive.path, full.lower()).out, shown, "the whole id shows the same message")
    out = ctx.dir / "ponuda.eml"
    ran = archive.run("show", archive.path, line[1], "--eml", out)
    ctx.check(out.is_file() and sha256(out.read_bytes()) == full.upper(),
              "--eml writes the message byte for byte as the server gave it", ran.text[-200:])
    ctx.check(special.token.encode() in out.read_bytes() and str(len(out.read_bytes())) in ran.out,
              "and says how much it wrote", ran.out)
    ran = archive.run("show", archive.path, line[1], "--eml", ctx.dir / "nema" / "mape" / "x.eml", ok=False)
    ctx.check("cannot write" in ran.err, "a file that cannot be written is said so", ran.text[-200:])

    first = Counter(digest[0] for digest in archive.hashes()).most_common(1)[0]
    ctx.check(first[1] > 1, "(two of nineteen ids begin alike)", first)
    ran = archive.run("show", archive.path, first[0].lower(), ok=False)
    ctx.check("several messages" in ran.err, "the beginning of several ids shows none and asks for more",
              ran.text[-200:])
    ran = archive.run("show", archive.path, "nije-id", ok=False)
    ctx.check("no message" in ran.err, "what is no id is refused in words", ran.text[-200:])
    ctx.equal((archive.hashes(), archive.locations(a), packs(archive)), state, "none of this changed the archive")


@scenario
def info_and_folders_say_what_is_there(ctx: Context):
    """`folders` lists what the server has with how much is in it and what
    was decided; `info` says what the archive holds."""
    user = ctx.user()
    box = ctx.mailbox(user)
    for name in ("Sent", "Posao", kit.mutf7("Računi")):
        box.create(name)
    fill(box, corpus.simple(ctx.seed, 9), ["INBOX", "Sent", "Posao"])
    fill(box, corpus.simple(ctx.seed + 1, 2), [kit.mutf7("Računi")])
    archive = ctx.archive()
    ran = archive.run("info", archive.path)
    ctx.check(ran.out.startswith("0 messages"), "an empty archive says it holds nothing", ran.out)
    account = archive.add_account(user, "Ured")

    def marks(text: str) -> dict[str, tuple[str, int]]:
        return {match[3].strip(): (match[1], int(match[2]))
                for match in re.finditer(r"^\[(.)\]\s+(\d+)  (.+?)(?:  \(.*\))?$", text, re.M)}

    listed = marks(archive.run("folders", archive.path, account).out)
    server = {name: len(messages) for name, messages in box.snapshot().items()}
    ctx.equal({name: count for name, (_, count) in listed.items() if name in ("INBOX", "Sent", "Posao", "Računi")},
              {"INBOX": server["INBOX"], "Sent": server["Sent"], "Posao": server["Posao"],
               "Računi": server[kit.mutf7("Računi")]},
              "folders lists each folder by its readable name with what the server holds in it")
    ctx.check(all(mark == "?" for mark, _ in listed.values()), "nothing is decided yet, and it says so", listed)
    ran = archive.run("sync", archive.path)
    ctx.check("no folders are selected" in ran.out and not archive.hashes(),
              "a sync before any folder is chosen archives nothing and says why", ran.text[-200:])

    archive.run("select", archive.path, account, "INBOX", "Računi")
    archive.run("select", archive.path, account, "Posao", "--remove")
    listed = marks(archive.run("folders", archive.path, account).out)
    ctx.equal({name: listed[name][0] for name in ("INBOX", "Računi", "Posao", "Sent")},
              {"INBOX": "x", "Računi": "x", "Posao": " ", "Sent": "?"},
              "folders marks what is archived, what is declined and what still waits")
    archive.sync()
    info = archive.run("info", archive.path).out
    held = server["INBOX"] + server[kit.mutf7("Računi")]
    ctx.check(info.startswith(f"{held} messages ("), "info counts the messages archived", info.splitlines()[0])
    ctx.check(f"{held} locations ({held} still on the server)" in info, "and where they are", info.splitlines()[0])
    ctx.check(f"account {account}: Ured ({user}@{HOST}:{kit.SERVER.port})" in info, "info names the account and its mailbox",
              info)
    ctx.equal({match[2]: match[1] for match in re.finditer(r"^  \[(.)\] (.+?)  \(folder \d+", info, re.M)
               if match[2] in ("INBOX", "Računi", "Posao", "Sent")},
              {"INBOX": "x", "Računi": "x", "Posao": " ", "Sent": "?"}, "and its folders with the same marks")
    box.expunge("INBOX", sorted(box.messages("INBOX"))[:2])
    archive.sync()
    info = archive.run("info", archive.path).out
    ctx.check(f"{held} locations ({held - 2} still on the server)" in info,
              "mail deleted on the server is counted as kept but no longer there", info.splitlines()[0])
    ran = archive.run("select", archive.path, account, ok=False)
    ctx.check("--all" in ran.err, "select without a folder says what it wants", ran.text[-200:])


@scenario
def dates_are_the_users(ctx: Context):
    """Dates are printed in the form and the time zone chosen in the app,
    a day in a query is a day on that clock, and the settings are only read."""
    user = ctx.user()
    box = ctx.mailbox(user)
    late = letter(f"zqlate{ctx.seed}", datetime(2026, 3, 10, 23, 30, tzinfo=timezone.utc))
    early = letter(f"zqearly{ctx.seed}", datetime(2026, 3, 10, 2, 0, tzinfo=timezone.utc))
    fill(box, [late, early], flags=("",))
    archive = ctx.archive()
    account = archive.add_account(user)
    archive.take_all(account)
    archive.sync()
    settings = ctx.dir / "settings.json"

    def printed(mail) -> tuple[str, str]:
        line = hits(archive.run("search", archive.path, mail.token).out)
        digest = line[0][1] if line else "0"
        shown = re.search(r"^Date:    (.*)$", archive.run("show", archive.path, digest, ok=None).out, re.M)
        return (line[0][2] if line else "", shown[1] if shown else "")

    def count(*query) -> int:
        out = archive.run("search", archive.path, "--count", *query).out.strip()
        return int(out) if out.isdigit() else -1

    def on(day: str, after: str) -> list[str]:
        return [mail.token[:6] for mail in (late, early) if count(mail.token, f"since:{day}", f"before:{after}") == 1]

    ctx.check(not settings.exists(), "(the app has written no settings yet)")
    local = [datetime.fromtimestamp(mail.when).strftime("%Y-%m-%d %H:%M") for mail in (late, early)]
    ctx.equal([printed(late), printed(early)], [(local[0], local[0]), (local[1], local[1])],
              "without settings a date is written as 2026-03-10 on this computer's clock")

    settings.write_bytes(b'{"language": "hr", "date_format": "dmy-dots", "time_zone": "Pacific/Auckland",\n "x": [1, 2]}')
    kept = settings.read_bytes()
    ctx.equal([printed(late), printed(early)],
              [("11.03.2026 12:30",) * 2, ("10.03.2026 15:00",) * 2],
              "dates follow the form and the zone chosen in the app, in the list and in a message")
    ctx.equal(on("11.3.2026", "12.3.2026"), ["zqlate"], "a day in a query is that day on the chosen clock")
    ctx.equal(on("2026-03-10", "2026-03-11"), ["zqearl"], "and so is the day before")

    settings.write_bytes(b'{"date_format": "mdy-slashes", "time_zone": "America/Los_Angeles"}')
    ctx.equal([printed(late), printed(early)],
              [("03/10/2026 16:30",) * 2, ("03/09/2026 19:00",) * 2],
              "another form and another zone: the same moments read otherwise")
    ctx.equal(on("2026-03-10", "2026-03-11"), ["zqlate"], "and the days of the query move with the clock")
    ctx.equal(on("2026-03-09", "2026-03-10"), ["zqearl"], "to the other side of the world")
    ctx.equal(settings.read_bytes(), b'{"date_format": "mdy-slashes", "time_zone": "America/Los_Angeles"}',
              "the command line never writes the app's settings")

    for what, content in {"that are not settings at all": b"not json {",
                          "that name a zone nobody knows": b'{"date_format": 7, "time_zone": "Mars/Olympus"}'}.items():
        settings.write_bytes(content)
        ctx.equal([printed(late), printed(early)], [(local[0], local[0]), (local[1], local[1])],
                  f"settings {what} mean the plain form and this computer's clock")
        ctx.equal(settings.read_bytes(), content, "and are left as they are")
    settings.write_bytes(kept)
    ran = archive.run("sync", archive.path)
    ctx.check(ran.code == 0 and settings.read_bytes() == kept, "a sync leaves the settings alone too")


@scenario
def the_search_index_is_built_again(ctx: Context):
    """`index --rebuild` throws the index away and makes it again from the
    messages; after `rebuild` the index comes back, and a search meanwhile
    says that it is not complete."""
    user = ctx.user()
    box = ctx.mailbox(user)
    mails = [mail for _, mail in fill(box, corpus.build(ctx.seed, 24, ["plain", "rich", "emoji", "latin2_qp"]))]
    archive = ctx.archive()
    account = archive.add_account(user)
    archive.take_all(account)
    ran = archive.sync()
    ctx.check(f"Indexed {len(mails)} messages" in ran.out, "a sync indexes what it fetched", ran.out[-200:])

    def counts() -> dict[str, int]:
        found = {}
        for query in ["", "has:attachment", "secer", *[mail.token for mail in mails]]:
            out = archive.run("search", archive.path, "--count", *([query] if query else [])).out.strip()
            found[query] = int(out) if out.isdigit() else -1
        return found

    before = counts()
    ctx.equal(before[""], len(mails), "every message is found")
    ctx.check(all(before[mail.token] == 1 for mail in mails), "each by its own word", before)
    state = (archive.hashes(), archive.locations(account), packs(archive))

    ran = archive.run("index", archive.path)
    ctx.check("up to date" in ran.out, "an index that is complete is said to be", ran.text[-200:])
    ran = archive.run("index", archive.path, "--rebuild")
    ctx.check(f"Indexed {len(mails)} messages" in ran.out, "--rebuild indexes every message again", ran.text[-200:])
    ctx.equal(counts(), before, "and every search answers as before")
    ctx.equal((archive.hashes(), archive.locations(account), packs(archive)), state,
              "the messages themselves are not touched")

    archive.run("rebuild", archive.path)
    ran = archive.run("search", archive.path, "--count", mails[0].token)
    unindexed = "not indexed yet" in ran.err
    ctx.check(unindexed or ran.out.strip() == "1",
              "after a rebuild a search either finds the message or says the index is not complete", ran.text[-200:])
    ran = archive.run("index", archive.path)
    ctx.check((f"Indexed {len(mails)} messages" in ran.out) == unindexed and (unindexed or "up to date" in ran.out),
              "index then indexes what was missing, and only if something was", ran.text[-200:])
    ctx.equal(counts(), before, "and every search answers as before the rebuild")
    ctx.check("not indexed" not in archive.run("search", archive.path, "--count").err,
              "with nothing more to say about the index")
    sound(ctx, archive)


# ---- the disk --------------------------------------------------------------

@scenario
def compact_finishes_what_was_cut_short(ctx: Context):
    """Mail that left the archive but not the disk, because the removal was
    cut short, is erased by `compact`, and nothing else is."""
    user, other = ctx.user("a"), ctx.user("b")
    box, second = ctx.mailbox(user), ctx.mailbox(other)
    shared = corpus.simple(ctx.seed, 6)
    fill(box, shared)
    fill(second, [*shared[:2], *corpus.build(ctx.seed + 1, 9, ["plain", "rich", "big"])])
    archive = ctx.archive()
    archive.program = HOOKED
    stays, goes = archive.add_account(user, "Ostaje"), archive.add_account(other, "Odlazi")
    archive.take_all(stays)
    archive.take_all(goes)
    archive.sync()
    everything = archive.hashes()
    ctx.equal(len(everything), 15, "both accounts are archived, the shared mail once")

    ran = archive.run("compact", archive.path)
    ctx.check("Erased 0 deleted messages, rewrote 0 pack files" in ran.out,
              "with nothing deleted, compact has nothing to do and says so", ran.out)
    whole, size = packs(archive), packs_size(archive)

    ctx.env["IMAPBRO_TEST_LEAVE_ON_DISK"] = "1"
    try:
        archive.run("account", "remove", archive.path, goes, "--yes")
    finally:
        del ctx.env["IMAPBRO_TEST_LEAVE_ON_DISK"]
    kept = archive.hashes()
    ctx.equal(len(kept), 6, "the account is gone from the archive with the mail only it had")
    ctx.check(packs_size(archive) >= size, "(the removal was cut short: that mail is still on the disk)")
    sound(ctx, archive, "with the mail still on the disk")
    ctx.equal(archive.run("search", archive.path, "--count").out.strip(), "6", "a search no longer finds that mail")

    ran = archive.run("compact", archive.path)
    erased = re.search(r"Erased (\d+) deleted messages, rewrote (\d+) pack files, freed (\d+) bytes", ran.out)
    ctx.check(erased is not None and int(erased[1]) == 9, "compact erases the nine messages nobody has any more",
              ran.out)
    freed = size - packs_size(archive)
    ctx.check(freed > 0 and erased is not None and abs(int(erased[3]) - freed) <= freed // 10 + 4096,
              "the pack files shrink by about what it says it freed", f"{freed} bytes smaller; {ran.out.strip()}")
    ctx.equal(archive.hashes(), kept, "what the other account has stays")
    sound(ctx, archive, "after compacting")
    mirror(ctx, archive, stays, box, "after compacting")
    exported = archive.exported()
    ctx.equal(Counter(digest for folder in exported.values() for digest in folder),
              Counter(seen.hash for seen in box.messages("INBOX").values()),
              "every message that stays still comes out whole")

    after = packs(archive)
    ran = archive.run("compact", archive.path)
    ctx.check("Erased 0 deleted messages" in ran.out and packs(archive) == after,
              "a second compact finds nothing and rewrites nothing", ran.out)
    archive.run("rebuild", archive.path)
    ctx.equal(archive.hashes(), kept, "a rebuild from the packs does not bring the erased mail back")
    mirror(ctx, archive, stays, box, "after the rebuild")

    again = archive.add_account(other, "Opet")
    archive.take_all(again)
    archive.sync()
    ctx.equal(archive.hashes(), everything, "mail that left with an account is archived again when the account returns")
    mirror(ctx, archive, again, second, "the account that came back")
    sound(ctx, archive, "at the end")
    ctx.check(whole != packs(archive), "(the packs were rewritten on the way)")


# ---- the connection --------------------------------------------------------

def certificate_of(port: int) -> str:
    """The SHA-256 of the certificate the test server shows."""
    context = ssl.create_default_context()
    context.check_hostname = False
    context.verify_mode = ssl.CERT_NONE
    import socket
    with socket.create_connection((HOST, port), timeout=10) as raw:
        with context.wrap_socket(raw) as secure:
            return hashlib.sha256(secure.getpeercert(binary_form=True)).hexdigest()


def fingerprint(text: str) -> str:
    found = re.search(r"SHA-256 ([0-9A-Fa-f:]+)", text)
    return re.sub(r"[^0-9a-f]", "", found[1].lower()) if found else ""


@scenario
@only_on("dovecot")  # the other test server has no certificate
def a_certificate_is_trusted_and_forgotten(ctx: Context):
    """A server whose certificate cannot be verified is used only while its
    certificate is the one remembered: `account trust` remembers it and says
    which, `--forget` stops trusting it, and then nothing connects."""
    user = ctx.user()
    box = ctx.mailbox(user)
    fill(box, corpus.simple(ctx.seed, 5))
    archive = ctx.archive()
    where = ("account", "add", archive.path, "--name", "Ured", "--host", HOST, "--port", kit.SERVER.port,
             "--username", user)
    real = certificate_of(kit.SERVER.port)

    ran = archive.run(*where, ok=False)
    ctx.check("certificate" in ran.err.lower() and "Added" not in ran.out,
              "a certificate that cannot be verified is not accepted unasked", ran.text[-300:])
    ran = archive.run(*where, "--accept-invalid-certs")
    ctx.credentials.add(f"{user}@{HOST}:{kit.SERVER.port}")
    account = int(re.search(r"Added account (\d+)", ran.out)[1])
    ctx.equal(fingerprint(ran.out), real, "when asked to accept it, it says which certificate it now trusts")
    archive.take_all(account)
    archive.sync()
    mirror(ctx, archive, account, box)
    held = archive.hashes()

    ran = archive.run("account", "trust", archive.path, account, "--forget")
    ctx.check("No certificate is trusted" in ran.out, "--forget says that the certificate is no longer trusted", ran.out)
    fill(box, corpus.simple(ctx.seed + 1, 3))
    for what, command in {"a sync": ("sync", archive.path),
                          "a listing of folders": ("folders", archive.path, account),
                          "a restore": ("restore", archive.path, "--from", account, "--dry-run")}.items():
        ran = archive.run(*command, ok=False, timeout=120)
        ctx.check("certificate" in ran.text.lower() and "panicked" not in ran.err,
                  f"{what} is then refused because of the certificate", ran.text[-300:])
    ctx.equal(archive.hashes(), held, "and nothing reaches the archive from a server that is not trusted")
    ctx.check("certificate" in str(archive.last_run(account).get("error")).lower(), "the sync log says why",
              archive.last_run(account))
    ran = archive.run("folders", archive.path, account, "--accept-invalid-certs")
    ctx.check("INBOX" in ran.out, "one command can still be told to accept it, for that once", ran.text[-200:])
    ctx.check(archive.run("sync", archive.path, ok=None).code != 0, "which does not make it trusted")

    ran = archive.run("account", "trust", archive.path, account)
    ctx.equal(fingerprint(ran.out), real, "trust remembers the certificate the server shows and says which")
    ctx.check(f"{HOST}:{kit.SERVER.port}" in ran.out, "and of which server", ran.out)
    time.sleep(1.1)
    archive.sync()
    mirror(ctx, archive, account, box, "once it is trusted again")
    ctx.equal(len(archive.hashes()), 8, "the mail that arrived meanwhile is archived")
    archive.run("account", "trust", archive.path, account, "--forget")
    archive.run("account", "trust", archive.path, account, "--forget")
    archive.run("account", "trust", archive.path, account)
    archive.sync()

    ran = archive.run("account", "trust", archive.path, 99, ok=False)
    ctx.check("no account 99" in ran.err, "an account that is not there is said so", ran.text[-200:])
    files = ctx.dir / "stara"
    archive.run("export", archive.path, files)
    archive.run("import", archive.path, next(path for path in files.iterdir() if path.is_dir()), "--account", "Stara")
    local = int(re.search(r"account (\d+): Stara", archive.run("info", archive.path).out)[1])
    ran = archive.run("account", "trust", archive.path, local, ok=False)
    ctx.check("no server" in ran.err, "an account of imported mail has no server to trust", ran.text[-200:])
    sound(ctx, archive)


@scenario
@only_on("dovecot")  # the other test server speaks without encryption only
def starttls(ctx: Context):
    """`--starttls` reaches a server that starts unencrypted and then turns
    encryption on, for an account and for an export to a mailbox; the wrong
    kind of connection for a port ends in words, not in waiting."""
    user, other = ctx.user("a"), ctx.user("b")
    box, target = ctx.mailbox(user), ctx.mailbox(other)
    box.create("Sent")
    fill(box, corpus.build(ctx.seed, 20, ["plain", "rich", "emoji"]), ["INBOX", "Sent"])
    archive = ctx.archive()
    where = ("--host", HOST, "--port", STARTTLS_PORT, "--username", user)
    ctx.env["IMAPBRO_SILENCE_SECONDS"] = "8"

    ran = archive.run("account", "add", archive.path, "--name", "Krivo", *where, "--accept-invalid-certs",
                      ok=False, timeout=120)
    ctx.check(ran.err.strip() and "Added" not in ran.out and "panicked" not in ran.err,
              "encryption from the first byte, on a port that starts without, is refused in words", ran.text[-300:])
    ran = archive.run("account", "add", archive.path, "--name", "Krivo", "--host", HOST, "--port", kit.SERVER.port,
                      "--username", user, "--starttls", "--accept-invalid-certs", ok=False, timeout=120)
    ctx.check(ran.err.strip() and "Added" not in ran.out and "panicked" not in ran.err,
              "and --starttls on a port that is encrypted from the first byte likewise", ran.text[-300:])
    ctx.check(ran.seconds < 60, "without waiting long for a server that will never answer", f"{ran.seconds:.0f} s")
    ran = archive.run("account", "add", archive.path, "--name", "Krivo", *where, "--starttls", ok=False)
    ctx.check("certificate" in ran.err.lower(), "the certificate is checked as strictly as on any connection",
              ran.text[-300:])
    ctx.check("account" not in archive.run("info", archive.path).out, "none of the three added an account")

    ran = archive.run("account", "add", archive.path, "--name", "Ured", *where, "--starttls", "--accept-invalid-certs")
    ctx.credentials.add(f"{user}@{HOST}:{STARTTLS_PORT}")
    account = int(re.search(r"Added account (\d+)", ran.out)[1])
    ctx.equal(fingerprint(ran.out), certificate_of(kit.SERVER.port), "it says which certificate it trusts from now on")
    archive.take_all(account)
    archive.sync()
    mirror(ctx, archive, account, box)
    ctx.check(f"{user}@{HOST}:{STARTTLS_PORT}" in archive.run("info", archive.path).out, "info shows the port it uses")
    fill(box, corpus.simple(ctx.seed + 3, 4))
    archive.sync()
    mirror(ctx, archive, account, box, "a later sync over the same kind of connection")

    before = box.snapshot()
    there = ("--host", HOST, "--port", STARTTLS_PORT, "--username", other, "--starttls", "--accept-invalid-certs")
    archive.run("export-imap", archive.path, *there, "--dry-run")
    ctx.equal(sum(len(messages) for messages in target.snapshot().values()), 0, "a dry run of an export sends nothing")
    archive.run("export-imap", archive.path, *there)
    same_mail(ctx, before, target.snapshot(), "an export over STARTTLS delivers the same mail")
    archive.run("export-imap", archive.path, *there)
    same_mail(ctx, before, target.snapshot(), "and a second one adds nothing")
    archive.run("restore", archive.path, "--from", account, "--into", "Vraćeno")
    ctx.equal(multiset(box.snapshot()).get(kit.mutf7("Vraćeno") + "/Sent"), multiset(before)["Sent"],
              "a restore goes over it too")
    sound(ctx, archive)


@scenario
def a_password_comes_from_the_store_or_not_at_all(ctx: Context):
    """With no password in the environment the one in the system's store is
    used, which is how a scheduled task runs; with none anywhere a command
    says so and ends, and never waits for somebody to type."""
    user, other = ctx.user("a"), ctx.user("b")
    box = ctx.mailbox(user)
    ctx.mailbox(other)
    fill(box, corpus.simple(ctx.seed, 6))
    archive = ctx.archive()
    account = archive.add_account(user)
    archive.take_all(account)
    entry = f"{user}@{HOST}:{kit.SERVER.port}"

    def unattended(*arguments) -> tuple[int, str, float]:
        """The program with nobody at the keyboard and no console to ask on."""
        began = time.monotonic()
        try:
            ran = subprocess.run([str(archive.program), *map(str, arguments)], env=ctx.env, capture_output=True,
                                 stdin=subprocess.DEVNULL, timeout=60, creationflags=subprocess.CREATE_NO_WINDOW)
            code, text = ran.returncode, (ran.stdout + ran.stderr).decode("utf-8", "replace")
        except subprocess.TimeoutExpired as waited:
            code, text = -999, ((waited.stdout or b"") + (waited.stderr or b"")).decode("utf-8", "replace")
        ctx.log(f"$ imapbro {' '.join(map(str, arguments))}   (unattended) -> {code}\n    " +
                text.strip().replace("\n", "\n    "))
        return code, text, time.monotonic() - began

    del ctx.env["IMAPBRO_PASSWORD"]
    try:
        code, text, _ = unattended("sync", archive.path)
        ctx.check(code == 0, "a sync takes the password from the system's store", text[-300:])
        mirror(ctx, archive, account, box, "with the stored password")
        fill(box, corpus.simple(ctx.seed + 1, 3))
        code, text, _ = unattended("restore", archive.path, "--from", account, "--dry-run")
        ctx.check(code == 0 and "Dry run" in text, "and so does a restore", text[-300:])

        subprocess.run(f'cmdkey /delete:"{entry}.{kit.SERVICE}"', capture_output=True)
        held = archive.hashes()
        for what, command in {"a sync": ("sync", archive.path),
                              "a listing of folders": ("folders", archive.path, account),
                              "a restore": ("restore", archive.path, "--from", account)}.items():
            code, text, seconds = unattended(*command)
            ctx.check(code not in (0, -999) and "no stored password" in text,
                      f"with no password anywhere, {what} says so and ends", f"{code} after {seconds:.0f} s: {text[-300:]}")
        ctx.equal(archive.hashes(), held, "and the archive is as it was")
        ctx.check("no stored password" in str(archive.last_run(account).get("error")), "the sync log says why",
                  archive.last_run(account))

        code, text, seconds = unattended("account", "add", archive.path, "--name", "Drugi", "--host", HOST, "--port",
                                         kit.SERVER.port, "--username", other, *kit.SERVER.options())
        ctx.check(code not in (0, -999) and "password" in text.lower() and "panicked" not in text,
                  "adding an account with nobody to ask for the password ends in words, not in waiting",
                  f"{code} after {seconds:.0f} s: {text[-300:]}")
        ctx.check(f"={other}@" not in subprocess.run("cmdkey /list", capture_output=True, text=True,
                                                      errors="replace").stdout and
                  "Drugi" not in archive.run("info", archive.path).out, "and adds nothing")
        if kit.SERVER.secure:
            code, text, seconds = unattended("export-imap", archive.path, "--host", HOST, "--port", kit.SERVER.port,
                                             "--username", other, "--accept-invalid-certs")
            ctx.check(code not in (0, -999) and "password" in text.lower() and "panicked" not in text,
                      "and so does an export to a mailbox whose password nobody gave",
                      f"{code} after {seconds:.0f} s: {text[-300:]}")
    finally:
        ctx.env["IMAPBRO_PASSWORD"] = kit.SERVER.password
    archive.sync()
    mirror(ctx, archive, account, box, "with the password in the environment again")
    ctx.equal(len(archive.hashes()), 9, "the mail that waited is archived")


# ---- files -----------------------------------------------------------------

@scenario
def an_import_goes_where_it_is_told(ctx: Context):
    """`import --account` and `--folder` name the local account and the
    folder; that account is passed by a sync, cannot be restored into, and
    its mail can be put on a server."""
    user, other = ctx.user("a"), ctx.user("b")
    box, target = ctx.mailbox(user), ctx.mailbox(other)
    box.create("Sent")
    fill(box, corpus.build(ctx.seed, 16, ["plain", "rich", "emoji", "latin2_qp"]), ["INBOX", "Sent"], flags=("",))
    source = ctx.archive("source")
    account = source.add_account(user, "Ured")
    source.take_all(account)
    source.sync()
    server = multiset(box.snapshot())

    files = ctx.dir / "mbox"
    ran = source.run("export", source.path, files, "--mbox", "--account", account, "--folder", "Sent")
    written = [path for path in files.rglob("*") if path.is_file()]
    ctx.equal(len(written), 1, "an export of one folder as mbox writes one file")
    eml = ctx.dir / "eml"
    source.run("export", source.path, eml, "--account", account, "--folder", "INBOX")
    ctx.equal(Counter(sha256(path.read_bytes()) for path in eml.rglob("*.eml")), server["INBOX"],
              "an export of one folder as .eml writes that folder's messages and no other")

    archive = ctx.archive()
    there = archive.add_account(other, "Novi")
    archive.take_all(there)
    ran = archive.run("import", archive.path, written[0], "--account", "Stara pošta", "--folder", "Poslano 2019")
    local = int(re.search(r"Added local account (\d+): Stara pošta", ran.out)[1])
    info = archive.run("info", archive.path).out
    ctx.check(f"account {local}: Stara pošta (imported mail, no server)" in info, "the mail is in the account named",
              info)
    ctx.equal({entry["path"]: Counter(row["hash"] for row in entry["rows"])
               for entry in archive.locations(local).values()}, {"Poslano 2019": server["Sent"]},
              "in the folder named, the same messages")
    ran = archive.run("import", archive.path, written[0], "--account", "stara POŠTA", "--folder", "Poslano 2019")
    ctx.equal(len(archive.hashes()), sum(server["Sent"].values()), "the same file again adds nothing")
    ctx.check("Added local account" not in ran.out, "and the account is found whatever the case of its name", ran.out)
    archive.run("import", archive.path, eml / "Ured" / "INBOX" if (eml / "Ured" / "INBOX").is_dir()
                else next(path for path in eml.rglob("*") if path.is_dir() and any(path.glob("*.eml"))),
                "--account", "Stara pošta")
    ctx.equal(Counter(digest for digest in archive.hashes()), Counter({h: 1 for h in [*server["Sent"], *server["INBOX"]]}),
              "a folder of .eml files joins it in the same account")
    ran = archive.run("import", archive.path, written[0], "--account", "Novi", ok=False)
    ctx.check(ran.err.strip() and "panicked" not in ran.err, "an account with a server takes no imported mail",
              ran.text[-200:])

    ran = archive.sync()
    ctx.check(ran.code == 0 and "Stara pošta" not in ran.out, "a sync passes the local account by", ran.text[-300:])
    ran = archive.run("sync", archive.path, "--account", local, ok=None)
    ctx.check("panicked" not in ran.err and "no server" in ran.text, "asked to sync it alone, it says it has no server",
              ran.text[-200:])
    ran = archive.run("folders", archive.path, local, ok=False)
    ctx.check("no server" in ran.err, "and so when asked for its folders on a server", ran.text[-200:])
    ran = archive.run("restore", archive.path, "--from", there, "--to", local, ok=False)
    ctx.check(ran.err.strip() and "panicked" not in ran.err, "nothing can be restored into it", ran.text[-200:])

    archive.run("restore", archive.path, "--from", local, "--to", there, "--folder", "Poslano 2019", "--dry-run")
    ctx.equal(sum(len(messages) for messages in target.snapshot().values()), 0, "a dry run of a restore sends nothing")
    archive.run("restore", archive.path, "--from", local, "--to", there, "--folder", "Poslano 2019")
    ctx.equal(multiset(target.snapshot()).get("Poslano 2019"), server["Sent"],
              "its mail is put on a server, into a folder of the same name")
    archive.run("restore", archive.path, "--from", local, "--to", there, "--folder", "Poslano 2019")
    ctx.equal(multiset(target.snapshot()).get("Poslano 2019"), server["Sent"], "and once only")
    sound(ctx, archive)

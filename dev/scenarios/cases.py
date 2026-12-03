"""The scenarios. Each takes a fresh `Context`, builds its own mailboxes and
archives, and says what it found through `ctx.check` / `ctx.equal`.

A scenario states what must hold, not what the program happens to do: a
failing check is either a bug in the program or a wrong expectation, and
which of the two is decided by a person, not by changing the check until
it passes.
"""
from __future__ import annotations

import random
import subprocess
import time
from collections import Counter

import corpus
import kit
from kit import HOOKED, Context, HOST, full_disk, mirror, mutf7, sha256, sound

SCENARIOS: list[tuple[str, bool, object]] = []


def scenario(function=None, *, slow: bool = False):
    def register(function):
        SCENARIOS.append((function.__name__, slow, function))
        return function
    return register(function) if function else register


def only_on(*servers: str):
    """Marks a scenario that needs something only these servers have."""
    def mark(function):
        ONLY[function.__name__] = servers
        return function
    return mark


ONLY: dict[str, tuple[str, ...]] = {}


def window_scenario(function):
    """A scenario that works the app's window; its name says so. The window
    is the same whatever the server, so these run against Dovecot."""
    WINDOW.add(function.__name__)
    ONLY[function.__name__] = ("dovecot",)
    return scenario(function)


WINDOW: set[str] = set()


def alone(function):
    """Marks a scenario that reads back at once what the program wrote to
    the system's credential store. With several programs writing there side
    by side, Windows was seen to hand one of them what the store held a
    moment before (a probe without this program shows the same), so these
    run after the others, one at a time."""
    ALONE.add(function.__name__)
    return function


ALONE: set[str] = set()


def fill(box, mails, folders=("INBOX",), flags=("", "\\Seen", "\\Seen \\Answered", "\\Flagged", "\\Draft")):
    """Appends the mails round the folders; returns those the server took."""
    taken = []
    for number, mail in enumerate(mails):
        folder = folders[number % len(folders)]
        if box.append(folder, mail.raw, flags[number % len(flags)], mail.when):
            taken.append((folder, mail))
    return taken


def multiset(snapshot) -> dict[str, Counter]:
    return {folder: Counter(seen.hash for seen in messages.values())
            for folder, messages in snapshot.items() if messages}


# ---- content ---------------------------------------------------------------

@scenario
def every_kind_of_mail(ctx: Context):
    """Awkward mail in awkwardly named folders is archived byte for byte,
    survives a rebuild, and comes out of an export as it went in."""
    user = ctx.user()
    box = ctx.mailbox(user)
    names = [mutf7(name) for name in corpus.FOLDERS]
    for name in names:
        box.create(name, must=False)
    names = [name for name in names if name in box.folders()]
    ctx.check(len(names) >= len(corpus.FOLDERS) - 3, "the server made the folders, but for the few names it will not have",
              sorted(set(mutf7(name) for name in corpus.FOLDERS) - set(names)))
    mails = corpus.build(ctx.seed, len(corpus.KINDS) * 2)
    taken = fill(box, mails, ["INBOX", *names])
    ctx.log(f"server took {len(taken)} of {len(mails)}; refused kinds: "
            f"{sorted({m.kind for m in mails} - {m.kind for _, m in taken})}")

    archive = ctx.archive()
    account = archive.add_account(user)
    archive.take_all(account)
    archive.sync()
    mirror(ctx, archive, account, box)
    sound(ctx, archive)
    ctx.equal(archive.last_run(account).get("failed_folders"), 0, "the sync log says no folder failed")

    time.sleep(1.1)  # the sync log has one line per second
    archive.sync()
    ctx.equal(archive.last_run(account).get("fetched"), 0, "a second sync fetches nothing")
    mirror(ctx, archive, account, box, "after the second sync")

    server = box.snapshot()
    everything = Counter(seen.hash for messages in server.values() for seen in messages.values())
    exported = archive.exported()
    ctx.equal(Counter(h for hashes in exported.values() for h in hashes), everything,
              "an .eml export holds every message, unchanged")

    before = archive.locations(account)
    hashes = archive.hashes()
    archive.run("rebuild", archive.path)
    ctx.equal(archive.hashes(), hashes, "a rebuild keeps every message")
    ctx.equal(archive.locations(account), before, "a rebuild keeps every folder and location")
    mirror(ctx, archive, account, box, "after the rebuild")
    archive.sync()
    ctx.equal(archive.last_run(account).get("fetched"), 0, "a sync after the rebuild fetches nothing")


@scenario
def search_finds_every_message(ctx: Context):
    """Every message is found by the word only it has, and filters count right."""
    user = ctx.user()
    box = ctx.mailbox(user)
    mails = corpus.build(ctx.seed, len(corpus.KINDS))
    taken = [mail for _, mail in fill(box, mails)]
    archive = ctx.archive()
    account = archive.add_account(user)
    archive.take_all(account)
    archive.sync()
    archive.run("index", archive.path)

    def count(*query) -> int:
        out = archive.run("search", archive.path, "--count", *query).out.strip().splitlines()
        return int(out[-1]) if out and out[-1].isdigit() else -1

    distinct = len({sha256(mail.raw) for mail in taken})
    ctx.equal(count(), distinct, "a search for nothing lists every message")
    # Kinds whose text cannot be read as text need not be found by it.
    unreadable = {"not_mail", "unknown_charset", "headers_only"}
    for mail in taken:
        found = count(mail.token)
        if mail.kind in unreadable:
            ctx.log(f"note: {mail.kind} found {found} time(s) by its word")
            continue
        ctx.check(found >= 1, f"{mail.kind}: found by its own word", f"{mail.token} matched {found}")
    ctx.equal(count("has:attachment"), sum(1 for mail in taken if mail.attachment),
              "has:attachment counts the messages with a file")
    ctx.check(count("secer") >= 1 and count("secer") == count("ŠEĆER"),
              "search ignores case and diacritics", f"{count('secer')} vs {count('ŠEĆER')}")
    ctx.equal(count("since:2020-01-01", "before:2020-01-02"), 0, "a day with no mail matches nothing")
    ctx.equal(count("ovoganemanigdje12345"), 0, "an unknown word matches nothing")
    for odd in ['"', '""', "a AND", "(", "*", "from:", "subject:\"", "NEAR(", "-", "a OR OR b", "\\", "%_"]:
        ran = archive.run("search", archive.path, "--count", odd, ok=None)
        ctx.check("panicked" not in ran.err and "SQL" not in ran.text and "fts5" not in ran.text.lower(),
                  f"the query {odd!r} is answered or refused in plain words", ran.text.strip()[-200:])


@scenario
def files_go_out_and_come_back(ctx: Context):
    """Export as .eml and as mbox, import both into new archives: same mail."""
    user = ctx.user()
    box = ctx.mailbox(user)
    box.create("Sent")
    mails = corpus.build(ctx.seed, len(corpus.KINDS))
    fill(box, mails, ["INBOX", "Sent"])
    archive = ctx.archive()
    account = archive.add_account(user)
    archive.take_all(account)
    archive.sync()
    original = archive.hashes()

    eml = ctx.dir / "out-eml"
    archive.run("export", archive.path, eml)
    second = ctx.archive("from-eml")
    second.run("import", second.path, next(p for p in eml.iterdir() if p.is_dir()))
    ctx.equal(second.hashes(), original, "what an .eml export wrote is imported as the same messages")
    second.run("import", second.path, next(p for p in eml.iterdir() if p.is_dir()))
    ctx.equal(second.hashes(), original, "importing the same files again adds nothing")
    sound(ctx, second, "after the import")
    written = {file: sha256(file.read_bytes()) for file in eml.rglob("*.eml")}
    for file in list(written)[:3]:
        file.write_bytes(b"changed by the user")
        written[file] = sha256(b"changed by the user")
    archive.run("export", archive.path, eml)
    ctx.check(all(sha256(file.read_bytes()) == digest for file, digest in written.items()),
              "a second export into the same directory overwrites nothing")

    mbox = ctx.dir / "out-mbox"
    archive.run("export", archive.path, mbox, "--mbox")
    third = ctx.archive("from-mbox")
    files = [p for p in mbox.rglob("*") if p.is_file()]
    for file in files:
        third.run("import", third.path, file)
    lost = original - third.hashes()
    extra = third.hashes() - original
    kinds = {sha256(mail.raw): mail.kind for mail in mails}
    ctx.check(not lost and not extra, "what an mbox export wrote is imported as the same messages",
              f"lost {[kinds.get(h, h[:8]) for h in lost]}, new {len(extra)}")


# ---- change on the server --------------------------------------------------

@scenario
def a_mailbox_that_keeps_changing(ctx: Context):
    """Rounds of random change on the server, a sync after each: the archive
    follows, and nothing it once archived is ever lost."""
    rng = random.Random(ctx.seed)
    user = ctx.user()
    box = ctx.mailbox(user)
    for name in ("Sent", "Posao", "Posao/2026"):
        box.create(name)
    mails = iter(corpus.build(ctx.seed, 400, ["plain", "rich", "latin2_qp", "no_message_id", "emoji"]))
    fill(box, [next(mails) for _ in range(40)], box.folders())
    archive = ctx.archive()
    account = archive.add_account(user)
    archive.take_all(account)
    archive.sync()
    ever = set(archive.hashes())
    made = 0

    for round_number in range(1, 13):
        ctx.log(f"--- round {round_number}")
        for _ in range(rng.randint(2, 6)):
            folders = box.folders()
            folder = rng.choice(folders)
            uids = sorted(box.messages(folder))
            action = rng.choice(["append", "append", "flag", "unflag", "delete", "move", "create", "rename",
                                 "drop", "recreate", "copy_within"])
            if action == "append":
                fill(box, [next(mails) for _ in range(rng.randint(1, 8))], [folder])
            elif action in ("flag", "unflag") and uids:
                box.set_flags(folder, rng.choice(uids), rng.choice(["\\Seen", "\\Flagged", "\\Answered", "Oznaka"]),
                              add=action == "flag")
            elif action == "delete" and uids:
                box.expunge(folder, rng.sample(uids, min(len(uids), rng.randint(1, 4))))
            elif action == "move" and uids and len(folders) > 1:
                box.move(folder, rng.sample(uids, min(len(uids), 3)), rng.choice([f for f in folders if f != folder]))
            elif action == "create":
                made += 1
                box.create(mutf7(f"Nova {made} š"))
            elif action == "rename" and folder != "INBOX":
                made += 1
                box.rename(folder, mutf7(f"Preimenovana {made}"))
            elif action == "drop" and folder != "INBOX" and len(folders) > 3:
                if not any(other.startswith(folder + "/") for other in folders):
                    box.delete_folder(folder)
            elif action == "recreate" and folder != "INBOX":
                if not any(other.startswith(folder + "/") for other in folders):
                    box.delete_folder(folder)
                    box.create(folder)
                    fill(box, [next(mails) for _ in range(2)], [folder])
            elif action == "copy_within" and uids:
                box.imap.select('"' + folder.replace('"', '\\"') + '"')
                box.imap.uid("COPY", str(rng.choice(uids)), '"' + folder.replace('"', '\\"') + '"')
                box.imap.unselect()
                ctx.log(f"server: copy within {folder}")
        archive.take_all(account)  # new folders are approved, as the user would
        archive.sync()
        mirror(ctx, archive, account, box, f"round {round_number}")
        now = archive.hashes()
        ctx.check(ever <= now, f"nothing archived earlier is lost (round {round_number})", f"{len(ever - now)} gone")
        ever |= now
        ctx.equal(archive.last_run(account).get("failed_folders"), 0,
                  f"no folder fails, whatever happened to it on the server (round {round_number})")
    sound(ctx, archive)
    archive.run("rebuild", archive.path)
    ctx.check(ever <= archive.hashes(), "a rebuild still has all of it")
    mirror(ctx, archive, account, box, "after the rebuild")


@scenario
def undecided_folders_are_left_alone(ctx: Context):
    """A folder that appears on the server is not archived until approved."""
    user = ctx.user()
    box = ctx.mailbox(user)
    fill(box, corpus.simple(ctx.seed, 5))
    archive = ctx.archive()
    account = archive.add_account(user)
    archive.take_all(account)
    archive.sync()
    box.create("Novo")
    fill(box, corpus.simple(ctx.seed + 1, 4), ["Novo"])
    archive.sync()
    entry = archive.locations(account).get("Novo")
    ctx.check(entry is None or (not entry["selected"] and not entry["rows"]),
              "mail of a folder nobody approved is not archived", entry)
    archive.run("folders", archive.path, account)
    archive.sync()
    entry = archive.locations(account).get("Novo")
    ctx.check(entry is not None and not entry["selected"] and not entry["rows"],
              "listing the folders does not approve the new one", entry)
    archive.run("select", archive.path, account, "Novo")
    archive.sync()
    mirror(ctx, archive, account, box, "after approving it")
    archive.run("select", archive.path, account, "Novo", "--remove")
    fill(box, corpus.simple(ctx.seed + 2, 3), ["Novo"])
    archive.sync()
    ctx.equal(len(archive.locations(account)["Novo"]["rows"]), 4,
              "a folder taken out of the archive keeps what it had and gets nothing new")


# ---- restore and export to a mailbox ---------------------------------------

def same_mail(ctx, source, destination, what, folders=None, flags=True):
    for folder, messages in sorted(source.items()):
        if folders is not None and folder not in folders:
            continue
        there = destination.get(folder, {})
        ctx.equal(Counter(s.hash for s in there.values()), Counter(s.hash for s in messages.values()),
                  f"{folder}: {what}")
        if flags:
            want = Counter((s.hash, tuple(sorted(s.flags - {"\\Deleted"})), s.internal_date) for s in messages.values())
            got = Counter((s.hash, tuple(sorted(s.flags)), s.internal_date) for s in there.values())
            ctx.check(want == got, f"{folder}: flags and received dates are kept",
                      f"{list((want - got).items())[:3]} / {list((got - want).items())[:3]}")


@scenario
def restore_into_an_empty_mailbox(ctx: Context):
    """A whole account goes into an empty mailbox as it was, once."""
    user, other = ctx.user("a"), ctx.user("b")
    box = ctx.mailbox(user)
    names = [mutf7(name) for name in corpus.FOLDERS[:8]]
    for name in names:
        box.create(name)
    fill(box, corpus.build(ctx.seed, len(corpus.KINDS) * 2), ["INBOX", *names])
    archive = ctx.archive()
    source = archive.add_account(user, "Izvor")
    archive.take_all(source)
    archive.sync()
    before = box.snapshot()

    target_box = ctx.mailbox(other)
    target = archive.add_account(other, "Odrediste")
    archive.run("restore", archive.path, "--from", source, "--to", target, "--dry-run")
    ctx.equal(sum(len(m) for m in target_box.snapshot().values()), 0, "a dry run sends nothing")
    archive.run("restore", archive.path, "--from", source, "--to", target)
    same_mail(ctx, before, target_box.snapshot(), "the restored folder holds the same mail")
    again = archive.run("restore", archive.path, "--from", source, "--to", target)
    ctx.check("already in place" in again.out, "a second restore finds everything in place", again.out[-200:])
    same_mail(ctx, before, target_box.snapshot(), "nothing is duplicated by a second restore", flags=False)
    ctx.equal(box.snapshot(), before, "the source mailbox is untouched")

    # Without the restore log: the archive is rebuilt, the destination is
    # then known only by what is in it.
    archive.take_all(target)
    archive.sync()
    archive.run("restore", archive.path, "--from", source, "--to", target)
    same_mail(ctx, before, target_box.snapshot(), "nothing is duplicated once the destination is synced", flags=False)


@scenario
def restore_what_was_lost(ctx: Context):
    """Mail deleted on the server comes back, and only that."""
    rng = random.Random(ctx.seed)
    user = ctx.user()
    box = ctx.mailbox(user)
    box.create("Sent")
    fill(box, corpus.build(ctx.seed, 60, ["plain", "rich", "no_message_id", "latin2_qp"]), ["INBOX", "Sent"])
    # Two copies of the same bytes in one folder are two messages.
    twin = corpus.simple(ctx.seed + 9, 1)[0]
    box.append("INBOX", twin.raw, "", twin.when)
    box.append("INBOX", twin.raw, "\\Seen", twin.when)
    archive = ctx.archive()
    account = archive.add_account(user)
    archive.take_all(account)
    archive.sync()
    before = box.snapshot()

    for folder in ("INBOX", "Sent"):
        uids = sorted(before[folder])
        box.expunge(folder, rng.sample(uids, len(uids) // 2))
    archive.run("restore", archive.path, "--from", account)
    same_mail(ctx, before, box.snapshot(), "after a loss nobody synced, a restore brings the folder back, "
              "a message it held twice twice")

    # The loss is synced first: the default restore is the state at the last
    # sync, so only --include-deleted brings the mail back.
    uids = sorted(box.messages("INBOX"))
    box.expunge("INBOX", uids[::3])
    after_loss = box.snapshot()
    archive.sync()
    archive.run("restore", archive.path, "--from", account)
    same_mail(ctx, after_loss, box.snapshot(), "a restore of the last synced state adds nothing", flags=False)
    archive.run("restore", archive.path, "--from", account, "--include-deleted")
    ctx.equal(set(multiset(box.snapshot())["INBOX"]), set(multiset(before)["INBOX"]),
              "--include-deleted brings back mail whose deletion was synced")
    once = multiset(box.snapshot())["INBOX"]
    ctx.check(all(once[h] <= multiset(before)["INBOX"][h] for h in once), "and none of it more often than it was",
              {h[:8]: n for h, n in once.items() if n > multiset(before)["INBOX"][h]})
    archive.run("restore", archive.path, "--from", account, "--include-deleted")
    ctx.equal(multiset(box.snapshot())["INBOX"], once, "repeating --include-deleted adds nothing")

    # A folder deleted whole.
    box.delete_folder("Sent")
    archive.run("restore", archive.path, "--from", account, "--folder", "Sent")
    same_mail(ctx, before, box.snapshot(), "a folder deleted on the server is made again and filled",
              folders={"Sent"})
    archive.sync()
    mirror(ctx, archive, account, box, "after the restores")
    sound(ctx, archive)


@scenario
def restore_elsewhere(ctx: Context):
    """--into, --map and --folder put mail where they say and nowhere else."""
    user, other = ctx.user("a"), ctx.user("b")
    box = ctx.mailbox(user)
    for name in ("Sent", mutf7("Računi"), mutf7("Računi/2026")):
        box.create(name)
    fill(box, corpus.simple(ctx.seed, 24), box.folders())
    archive = ctx.archive()
    source = archive.add_account(user, "Izvor")
    archive.take_all(source)
    archive.sync()
    before = box.snapshot()
    target_box = ctx.mailbox(other)
    target = archive.add_account(other, "Odrediste")

    archive.run("restore", archive.path, "--from", source, "--to", target, "--folder", "Sent",
                "--into", "Vraćeno")
    got = multiset(target_box.snapshot())
    ctx.equal(got, {mutf7("Vraćeno/Sent"): multiset(before)["Sent"]}, "--folder with --into fills one folder below it")
    archive.run("restore", archive.path, "--from", source, "--to", target, "--map", "INBOX=Stara/Pristigla",
                "--folder", "INBOX")
    ctx.equal(multiset(target_box.snapshot()).get("Stara/Pristigla"), multiset(before)["INBOX"],
              "--map sends a folder to the named one")
    ctx.equal(box.snapshot(), before, "the source mailbox is untouched")
    ran = archive.run("restore", archive.path, "--from", source, "--to", target, "--folder", "Nema je", ok=None)
    ctx.check(ran.code != 0 or "nothing" in ran.text.lower(), "a folder that does not exist is said so",
              ran.text[-200:])


@scenario
def restore_a_point_in_time(ctx: Context):
    """--at gives the folder as a sync saw it then."""
    user, other = ctx.user("a"), ctx.user("b")
    box = ctx.mailbox(user)
    fill(box, corpus.simple(ctx.seed, 10))
    archive = ctx.archive()
    source = archive.add_account(user, "Izvor")
    archive.take_all(source)
    archive.sync()
    first = box.snapshot()
    # --at takes minutes: wait for the next one to begin, so that the moment
    # is after the first sync and before the changes.
    wait = 61 - time.localtime().tm_sec
    ctx.log(f"waiting {wait} s for the next minute")
    time.sleep(wait)
    moment = time.strftime("%Y-%m-%d %H:%M")
    time.sleep(1)
    box.expunge("INBOX", sorted(first["INBOX"])[:5])
    fill(box, corpus.simple(ctx.seed + 1, 3))
    archive.sync()
    target_box = ctx.mailbox(other)
    target = archive.add_account(other, "Odrediste")
    archive.run("restore", archive.path, "--from", source, "--to", target, "--at", moment)
    same_mail(ctx, first, target_box.snapshot(), "the folder as it was at the earlier moment", flags=False)
    third = ctx.user("c")
    third_box = ctx.mailbox(third)
    latest = archive.add_account(third, "Sada")
    archive.run("restore", archive.path, "--from", source, "--to", latest)
    same_mail(ctx, box.snapshot(), third_box.snapshot(), "without --at, the folder as the last sync saw it")


@scenario
@only_on("dovecot")  # `export-imap` has no way to a server without encryption
def export_to_a_mailbox(ctx: Context):
    """Mail goes to a mailbox the archive does not know, and once."""
    user, other = ctx.user("a"), ctx.user("b")
    box = ctx.mailbox(user)
    box.create("Sent")
    mails = corpus.build(ctx.seed, 40, ["plain", "rich", "emoji", "latin2_qp", "no_message_id"])
    fill(box, mails, ["INBOX", "Sent"])
    archive = ctx.archive()
    account = archive.add_account(user)
    archive.take_all(account)
    archive.sync()
    before = box.snapshot()
    state = (archive.hashes(), archive.locations(account))
    target_box = ctx.mailbox(other)
    where = ("--host", HOST, "--port", kit.SERVER.port, "--username", other, *kit.SERVER.options())

    archive.run("export-imap", archive.path, *where, "--dry-run")
    ctx.equal(sum(len(m) for m in target_box.snapshot().values()), 0, "a dry run sends nothing")
    archive.run("export-imap", archive.path, *where)
    same_mail(ctx, before, target_box.snapshot(), "the mailbox got the same mail")
    archive.run("export-imap", archive.path, *where)
    got = multiset(target_box.snapshot())
    without_id = {sha256(mail.raw) for mail in mails if mail.message_id is None}
    doubled = {h for counts in got.values() for h, n in counts.items() if n > 1}
    ctx.check(not (doubled - without_id), "mail with a Message-ID is not sent twice", len(doubled - without_id))
    ctx.check(not (doubled & without_id), "mail without a Message-ID is not sent twice either",
              f"{len(doubled & without_id)} messages doubled")
    same_mail(ctx, before, got and target_box.snapshot(), "after a second export the mailbox holds the same mail")
    ctx.equal((archive.hashes(), archive.locations(account)), state, "the archive is as it was")
    archive.run("export-imap", archive.path, *where, "--into", "Kopija/2026", "--folder", "Sent", "--account", account)
    ctx.equal(multiset(target_box.snapshot()).get("Kopija/2026/Sent"), multiset(before)["Sent"],
              "--into with --folder fills one folder below it")


# ---- trouble ---------------------------------------------------------------

@scenario
def refusals_are_plain(ctx: Context):
    """Wrong input ends with a sentence and a non-zero code, never a panic."""
    user = ctx.user()
    box = ctx.mailbox(user)
    fill(box, corpus.simple(ctx.seed, 3))
    archive = ctx.archive()
    account = archive.add_account(user)
    archive.take_all(account)
    cases = {
        "an archive that is not there": ("info", ctx.dir / "nema"),
        "init over an archive": ("init", archive.path),
        "an unknown account": ("folders", archive.path, 99),
        "an unknown account to sync": ("sync", archive.path, "--account", 99),
        "an unknown folder to select": ("select", archive.path, account, "Nema je"),
        "a restore from an unknown account": ("restore", archive.path, "--from", 99),
        "a server that is not there": ("account", "add", archive.path, "--name", "x", "--host", HOST,
                                       "--port", 1, "--username", "x@example.com"),
        "a show of nothing": ("show", archive.path, "ffffffff"),
        "an import of nothing": ("import", archive.path, ctx.dir / "nema.mbox"),
        "a time that is not one": ("restore", archive.path, "--from", account, "--at", "jucer"),
    }
    if kit.SERVER.secure:
        cases["a certificate nobody trusts"] = ("account", "add", archive.path, "--name", "x", "--host", HOST,
                                                "--port", kit.SERVER.port, "--username", ctx.user("z"))
    for what, arguments in cases.items():
        ran = archive.run(*arguments, ok=None, timeout=120)
        ctx.check(ran.code != 0 and ran.err.strip() and "panicked" not in ran.err, f"{what} is refused in words",
                  f"code {ran.code}: {ran.text.strip()[-200:]}")
    if kit.SERVER.checks_password:
        ctx.env["IMAPBRO_PASSWORD"] = "kriva lozinka"
        ran = archive.sync(ok=None)
        ctx.check(ran.code != 0, "a sync with a wrong password ends with a non-zero code",
                  f"{ran.code} {ran.text[-200:]}")
        ctx.check(bool(archive.last_run(account).get("error")), "and the sync log says why", archive.last_run(account))
    ctx.env["IMAPBRO_PASSWORD"] = kit.SERVER.password
    archive.sync()
    mirror(ctx, archive, account, box)


@scenario
def the_connection_breaks(ctx: Context):
    """A sync cut at any point leaves a sound archive and the next finishes."""
    user = ctx.user()
    box = ctx.mailbox(user)
    box.create("Sent")
    fill(box, corpus.build(ctx.seed, 120, ["plain", "rich", "latin2_qp"]), ["INBOX", "Sent"])
    proxy = ctx.proxy()
    probe = ctx.archive("probe")
    account = probe.add_account(user, port=proxy.port)
    probe.take_all(account)
    proxy.set()
    probe.sync()
    total = max(proxy.down_bytes)
    ctx.log(f"a whole sync is {total} bytes from the server over {proxy.connections} connection(s)")

    rng = random.Random(ctx.seed)
    points = [300, 2500, 6000] + sorted(rng.randint(6000, total) for _ in range(7)) + [total - 40]
    for number, point in enumerate(points):
        archive = ctx.archive(f"cut-{number}")
        proxy.set()
        account = archive.add_account(user, port=proxy.port)
        archive.take_all(account)
        proxy.set(cut_down=point)
        ran = archive.sync(ok=None, timeout=180)
        ctx.check(ran.code != 0 or point >= total - 40, f"a sync cut after {point} bytes ends with a non-zero code",
                  f"code {ran.code}")
        ctx.check(ran.seconds < 90, f"and ends soon (cut after {point})", f"{ran.seconds:.0f} s")
        sound(ctx, archive, f"cut after {point}")
        run = archive.last_run(account)
        ctx.check(ran.code == 0 or bool(run.get("error")) or run.get("failed_folders", 0) > 0,
                  f"the sync log records the failure (cut after {point})", run)
        proxy.set()
        archive.sync()
        mirror(ctx, archive, account, box, f"after the sync that followed a cut at {point}")
        ctx.equal(len(archive.hashes()), len(probe.hashes()), f"no message is stored twice (cut after {point})")


@scenario
def the_server_goes_silent(ctx: Context):
    """A server that stops answering does not hold a sync for ever."""
    user = ctx.user()
    box = ctx.mailbox(user)
    fill(box, corpus.simple(ctx.seed, 60))
    proxy = ctx.proxy()
    archive = ctx.archive()
    account = archive.add_account(user, port=proxy.port)
    archive.take_all(account)
    proxy.set(stall_down=9000)
    ctx.env["IMAPBRO_SILENCE_SECONDS"] = "8"
    process = archive.start("sync", archive.path)
    limit = 60
    try:
        process.wait(limit)
        ctx.check(process.returncode != 0, "a sync against a silent server gives up with a non-zero code",
                  process.returncode)
    except Exception:
        process.kill()
        process.wait()
        ctx.check(False, f"a sync against a silent server gives up within {limit} s", "it was still waiting")
    ctx.check("silent" in (archive.last_run(account).get("error") or "") or archive.last_run(account).get("failed_folders"),
              "the sync log says the server went silent", archive.last_run(account))
    proxy.set()
    sound(ctx, archive)
    archive.sync()
    mirror(ctx, archive, account, box)

    # The same in the middle of a restore.
    other = ctx.user("b")
    target_box = ctx.mailbox(other)
    target = archive.add_account(other, "Odrediste", port=proxy.port)
    # Far enough to be logged in, not so far that the restore is over.
    proxy.set(stall_down=12000 if kit.SERVER.secure else 1500)
    ran = archive.run("restore", archive.path, "--from", account, "--to", target, ok=None, timeout=limit)
    ctx.check(ran.code != 0, "a restore to a silent server gives up with a non-zero code", ran.code)
    proxy.set()
    archive.run("restore", archive.path, "--from", account, "--to", target)
    ctx.equal(multiset(target_box.snapshot()), multiset(box.snapshot()), "and the next restore finishes it, once")


@scenario
def the_program_is_killed(ctx: Context):
    """Killing a sync, an import or a rebuild at any moment loses nothing."""
    rng = random.Random(ctx.seed)
    user = ctx.user()
    box = ctx.mailbox(user)
    fill(box, corpus.build(ctx.seed, 300, ["plain", "rich"]))
    archive = ctx.archive()
    account = archive.add_account(user)
    archive.take_all(account)
    began = time.monotonic()
    probe = ctx.archive("probe")
    probe_account = probe.add_account(user)
    probe.take_all(probe_account)
    whole = probe.sync().seconds
    for number in range(8):
        delay = rng.uniform(0.05, max(0.3, whole * 0.9))
        process = archive.start("sync", archive.path)
        time.sleep(delay)
        process.kill()
        process.wait()
        ctx.log(f"killed the sync after {delay:.2f} s")
        sound(ctx, archive, f"after kill {number + 1}")
    archive.sync()
    mirror(ctx, archive, account, box, "after eight kills")
    ctx.equal(archive.hashes(), probe.hashes(), "the same messages as an archive nobody disturbed")

    eml = ctx.dir / "eml"
    archive.run("export", archive.path, eml)
    source = next(p for p in eml.iterdir() if p.is_dir())
    second = ctx.archive("import")
    for number in range(5):
        process = second.start("import", second.path, source)
        time.sleep(rng.uniform(0.05, 0.6))
        process.kill()
        process.wait()
        sound(ctx, second, f"after import kill {number + 1}")
    second.run("import", second.path, source)
    ctx.equal(second.hashes(), archive.hashes(), "a killed import, run again, brings everything in")

    for number in range(5):
        process = archive.start("rebuild", archive.path)
        time.sleep(rng.uniform(0.02, 0.4))
        process.kill()
        process.wait()
        ran = archive.run("info", archive.path, ok=None)
        ctx.check(ran.code == 0, f"the archive opens after a killed rebuild ({number + 1})", ran.text[-200:])
    archive.run("rebuild", archive.path)
    ctx.equal(archive.hashes(), probe.hashes(), "after killed rebuilds every message is still there")
    archive.sync()
    mirror(ctx, archive, account, box, "after the rebuilds")


@scenario
def a_restore_is_interrupted(ctx: Context):
    """A restore cut or killed half way, then repeated, duplicates nothing."""
    rng = random.Random(ctx.seed)
    user, other = ctx.user("a"), ctx.user("b")
    box = ctx.mailbox(user)
    box.create("Sent")
    mails = corpus.build(ctx.seed, 150, ["plain", "rich", "no_message_id"])
    fill(box, mails, ["INBOX", "Sent"])
    archive = ctx.archive()
    source = archive.add_account(user, "Izvor")
    archive.take_all(source)
    archive.sync()
    before = box.snapshot()
    target_box = ctx.mailbox(other)
    proxy = ctx.proxy()
    target = archive.add_account(other, "Odrediste", port=proxy.port)

    without_id = {sha256(mail.raw) for mail in mails if mail.message_id is None}
    doubled: set[str] = set()
    for cut in sorted(rng.randint(3000, 30000) for _ in range(6)):
        proxy.set(cut_down=cut)
        ran = archive.run("restore", archive.path, "--from", source, "--to", target, ok=None, timeout=180)
        ctx.log(f"restore cut after {cut} bytes ended with {ran.code}")
        doubled |= {h for f, c in multiset(target_box.snapshot()).items() for h, n in c.items()
                    if n > multiset(before)[f][h]}
        ctx.check(not doubled, f"nothing is there twice after a restore cut at {cut}",
                  f"{len(doubled)}, of them without a Message-ID {len(doubled & without_id)}")
    proxy.set()
    for number in range(4):
        process = archive.start("restore", archive.path, "--from", source, "--to", target)
        time.sleep(rng.uniform(0.3, 1.5))
        process.kill()
        process.wait()
        sound(ctx, archive, f"after restore kill {number + 1}")
    archive.run("restore", archive.path, "--from", source, "--to", target)
    same_mail(ctx, before, target_box.snapshot(), "after the interruptions the mailbox holds the same mail, once")


@scenario
def a_damaged_archive(ctx: Context):
    """A pack cut short is recovered from; a pack changed inside is reported."""
    rng = random.Random(ctx.seed)
    user = ctx.user()
    box = ctx.mailbox(user)
    fill(box, corpus.build(ctx.seed, 80, ["plain", "rich"]))
    archive = ctx.archive()
    account = archive.add_account(user)
    archive.take_all(account)
    archive.sync()
    whole = archive.hashes()
    pack = max((archive.path / "packs").iterdir(), key=lambda p: p.stat().st_size)
    data = pack.read_bytes()

    for number in range(6):
        keep = rng.randint(len(data) // 10, len(data) - 1)
        pack.write_bytes(data[:keep])
        ctx.log(f"cut {pack.name} from {len(data)} to {keep} bytes")
        ran = archive.run("info", archive.path, ok=None)
        ctx.check(ran.code == 0 or "rebuild" in ran.err,
                  f"an archive whose pack ends early opens, or says to rebuild it (cut {number + 1})", ran.text[-300:])
        if ran.code != 0:
            archive.run("rebuild", archive.path)
        sound(ctx, archive, f"after cut {number + 1}")
        ctx.check(archive.hashes() <= whole, f"what is left is mail that was archived (cut {number + 1})")
        archive.sync()
        mirror(ctx, archive, account, box, f"after the sync that followed cut {number + 1}")
        ctx.equal(archive.hashes(), whole, f"the lost messages are fetched again (cut {number + 1})")
        data = pack.read_bytes() if pack.exists() else data
        pack = max((archive.path / "packs").iterdir(), key=lambda p: p.stat().st_size)
        data = pack.read_bytes()

    spot = rng.randint(len(data) // 4, len(data) * 3 // 4)
    damaged = bytearray(data)
    damaged[spot] ^= 0x5A
    pack.write_bytes(bytes(damaged))
    ctx.log(f"changed one byte of {pack.name} at {spot}")
    ran = archive.run("verify", archive.path, ok=None)
    ctx.check(ran.code != 0, "verify reports a byte changed inside a pack", f"code {ran.code}: {ran.text[-200:]}")
    ran = archive.run("export", archive.path, ctx.dir / "out", ok=None)
    files = list((ctx.dir / "out").rglob("*.eml"))
    bad = [f for f in files if sha256(f.read_bytes()) not in whole]
    ctx.check(not bad, "an export never writes a message that is not what was archived", len(bad))
    ctx.check(len(files) >= len(whole) - 2, "an export still writes the messages that are whole",
              f"{len(files)} of {len(whole)}; {ran.text[-200:]}")
    pack.write_bytes(data)
    sound(ctx, archive, "with the byte put back")

    (archive.path / "archive.db").unlink()
    for extra in ("archive.db-wal", "archive.db-shm"):
        (archive.path / extra).unlink(missing_ok=True)
    ran = archive.run("rebuild", archive.path, ok=None)
    ran = archive.run("info", archive.path, ok=None)
    ctx.check(ran.code == 0 and archive.hashes() == whole, "an archive without its database is rebuilt from the packs",
              ran.text[-200:])
    archive.sync()
    mirror(ctx, archive, account, box, "after losing the database")


@scenario
def two_programs_at_once(ctx: Context):
    """Two writers do not mix; reading goes on beside a writer."""
    user = ctx.user()
    box = ctx.mailbox(user)
    fill(box, corpus.build(ctx.seed, 250, ["plain", "rich"]))
    archive = ctx.archive()
    account = archive.add_account(user)
    archive.take_all(account)
    first = archive.start("sync", archive.path)
    time.sleep(0.4)
    reads = [archive.run(*command, ok=None) for command in (("info", archive.path), ("search", archive.path, "--count"),
                                                             ("verify", archive.path))]
    second = archive.run("sync", archive.path, ok=None)
    first.wait(300)
    ctx.check(first.poll() is not None and first.returncode == 0, "the first sync finishes", first.returncode)
    ctx.check(all("panicked" not in r.err for r in reads), "reading beside a sync does not crash")
    ctx.check(reads[0].code == 0, "info works beside a running sync", reads[0].text[-200:])
    ctx.check(second.code == 0 or "in use" in second.text or "lock" in second.text.lower()
              or "another" in second.text.lower(),
              "a second sync waits or is refused in words", second.text[-300:])
    archive.sync()
    mirror(ctx, archive, account, box)
    sound(ctx, archive)


@scenario
def two_accounts_share_mail(ctx: Context):
    """The same message in two accounts is stored once and restored to each."""
    one, two = ctx.user("a"), ctx.user("b")
    first, second = ctx.mailbox(one), ctx.mailbox(two)
    shared = corpus.build(ctx.seed, 30, ["plain", "rich"])
    fill(first, shared)
    fill(second, shared[:20])
    fill(second, corpus.simple(ctx.seed + 5, 10))
    archive = ctx.archive()
    a, b = archive.add_account(one, "Prvi"), archive.add_account(two, "Drugi")
    archive.take_all(a)
    archive.take_all(b)
    archive.sync()
    mirror(ctx, archive, a, first)
    mirror(ctx, archive, b, second)
    ctx.equal(len(archive.hashes()), 40, "a message two accounts have is stored once")
    archive.run("sync", archive.path, "--account", b)
    ctx.equal(archive.last_run(b).get("fetched"), 0, "a sync of one account alone fetches nothing new")
    exported = archive.exported()
    ctx.equal(sorted(len(v) for v in exported.values()), [30, 30], "an export writes it for each account")


@scenario(slow=True)
def a_large_mailbox(ctx: Context):
    """Twenty thousand messages: time and soundness."""
    user = ctx.user()
    box = ctx.mailbox(user)
    mails = corpus.simple(ctx.seed, 20000)
    fill(box, mails)
    archive = ctx.archive()
    account = archive.add_account(user)
    archive.take_all(account)
    ran = archive.sync(timeout=3600)
    ctx.log(f"first sync of 20000: {ran.seconds:.0f} s")
    ran = archive.sync(timeout=3600)
    ctx.check(ran.seconds < 60, "a sync with nothing new takes under a minute", f"{ran.seconds:.0f} s")
    ran = archive.run("search", archive.path, "--count", mails[777].token)
    ctx.check(ran.seconds < 5 and ran.out.strip().endswith("1"), "one message among 20000 is found quickly",
              f"{ran.seconds:.1f} s, {ran.out.strip()}")
    sound(ctx, archive)
    ctx.equal(len(archive.hashes()), 20000, "all of them are archived")


def packs_size(archive) -> int:
    return sum(path.stat().st_size for path in (archive.path / "packs").iterdir())


@scenario
def the_disk_fills_up(ctx: Context):
    """A disk that fills up in the middle of a sync, again and again and at
    different points: the sync says so and stops, the archive stays sound
    each time, and with room again the sync finishes as if nothing had
    happened, storing nothing twice."""
    user = ctx.user()
    box = ctx.mailbox(user)
    mails = corpus.build(ctx.seed, 60, ["plain", "rich", "emoji", "unicode_filename", "no_message_id"])
    box.create("Arhiva")
    fill(box, mails, folders=("INBOX", "INBOX", "Arhiva"))

    clean = ctx.archive("clean")
    account = clean.add_account(user)
    clean.take_all(account)
    clean.sync()
    whole = packs_size(clean)

    archive = ctx.archive()
    archive.program = HOOKED
    account = archive.add_account(user)
    archive.take_all(account)
    before = 0
    # Room for a message or two, then for a fifth of the mail at a time.
    for room in (2_000, whole // 5, whole // 5, whole // 5, whole // 8):
        with full_disk(ctx, packs=room):
            ran = archive.run("sync", archive.path, ok=False)
        ctx.check("The disk is full" in ran.text, f"with room for {room} bytes the sync says the disk is full",
                  ran.text.strip()[-300:])
        ctx.check("panicked" not in ran.text, "and does not fall over")
        sound(ctx, archive, f"after the disk filled up at {room} bytes")
        held = len(archive.hashes())
        ctx.check(before <= held <= 60, "what was archived before stays", f"{before} then {held}")
        before = held
        ran = archive.run("search", archive.path, "--count", ok=None)
        ctx.check(ran.code == 0, "and the archive can be read", ran.text.strip()[-200:])
    archive.sync()
    mirror(ctx, archive, account, box, "with room again")
    ctx.check(packs_size(archive) < whole * 1.15, "what the failed syncs left was not stored a second time",
              f"{packs_size(archive)} bytes against {whole}")
    archive.run("rebuild", archive.path)
    mirror(ctx, archive, account, box, "from the packs alone")
    sound(ctx, archive)


@scenario
def the_database_cannot_grow(ctx: Context):
    """The same for the database: when it has no room, the sync stops and
    says so, and what the packs already hold is not lost to the database."""
    user = ctx.user()
    box = ctx.mailbox(user)
    mails = corpus.build(ctx.seed, 60, ["plain", "rich", "emoji", "unicode_filename"])
    box.create("Arhiva")
    fill(box, mails, folders=("INBOX", "Arhiva"))
    archive = ctx.archive()
    archive.program = HOOKED
    account = archive.add_account(user)
    archive.take_all(account)
    for pages in (0, 1, 3):
        with full_disk(ctx, database=pages):
            ran = archive.run("sync", archive.path, ok=False)
        ctx.check("The disk is full" in ran.text, f"with {pages} more pages the sync says the disk is full",
                  ran.text.strip()[-300:])
        sound(ctx, archive, f"after the database filled up at {pages} pages")
    archive.sync()
    mirror(ctx, archive, account, box, "with room again")
    archive.run("rebuild", archive.path)
    mirror(ctx, archive, account, box, "from the packs alone")
    sound(ctx, archive)


@scenario
def an_account_is_removed(ctx: Context):
    """`account remove` takes an account and the mail only it has, asks
    first, and leaves the password alone if told to."""
    user, other = ctx.user("a"), ctx.user("b")
    box, second = ctx.mailbox(user), ctx.mailbox(other)
    shared = corpus.simple(ctx.seed, 6)
    fill(box, shared)
    fill(second, [*shared[:2], *corpus.simple(ctx.seed + 1, 5)])
    archive = ctx.archive()
    first = archive.add_account(user, "Ostaje")
    gone = archive.add_account(other, "Odlazi")
    archive.take_all(first)
    archive.take_all(gone)
    archive.sync()
    ctx.equal(len(archive.hashes()), 11, "both accounts are archived, the shared mail once")
    size = sum(path.stat().st_size for path in (archive.path / "packs").iterdir())

    def stored() -> str:
        return subprocess.run("cmdkey /list", capture_output=True, text=True, errors="replace").stdout

    ran = archive.run("account", "remove", archive.path, gone, ok=False)
    ctx.check("Nothing was changed" in ran.out, "without --yes it only says what it would do", ran.text[-200:])
    ctx.equal(len(archive.hashes()), 11, "and changes nothing")
    archive.run("account", "remove", archive.path, gone, "--yes", "--keep-password")
    ctx.equal(len(archive.hashes()), 6, "the mail only that account had is gone, the shared mail stays")
    ctx.check(sum(path.stat().st_size for path in (archive.path / "packs").iterdir()) < size,
              "and is off the disk")
    ctx.check(f"={other}@" in stored(), "its password stays in the store when asked to")
    mirror(ctx, archive, first, box, "the account that stays")
    ctx.equal(second.snapshot()["INBOX"].keys() and len(second.messages("INBOX")), 7, "the server is not touched")
    ran = archive.run("account", "remove", archive.path, gone, "--yes", ok=False)
    ctx.check("no account" in ran.text, "an account that is not there is said so", ran.text[-200:])
    archive.run("account", "remove", archive.path, first, "--yes")
    ctx.check(f"={user}@" not in stored(), "without the flag the password leaves the store with the account")
    ctx.equal(len(archive.hashes()), 0, "the archive is empty")
    sound(ctx, archive)


@scenario
def a_folder_leaves_the_server(ctx: Context):
    """A folder deleted or renamed on the server is no error; its mail stays
    and can be put back."""
    user = ctx.user()
    box = ctx.mailbox(user)
    for name in ("Projekt", "Stari naziv"):
        box.create(name)
    fill(box, corpus.simple(ctx.seed, 18), ["INBOX", "Projekt", "Stari naziv"])
    archive = ctx.archive()
    account = archive.add_account(user)
    archive.take_all(account)
    archive.sync()
    before = box.snapshot()
    stored = archive.hashes()

    box.delete_folder("Projekt")
    box.rename("Stari naziv", "Novi naziv")
    ran = archive.sync()
    ctx.check(ran.text.count("no longer on the server") == 2, "the sync says once which folders left", ran.text[-400:])
    ctx.equal(archive.hashes(), stored, "everything archived stays")
    mirror(ctx, archive, account, box, "after the folders left")
    ran = archive.sync()
    ctx.check("no longer on the server" not in ran.text and ran.code == 0, "the next sync has nothing to say about it",
              ran.text[-300:])
    info = archive.run("info", archive.path).out
    ctx.check(info.count("no longer on the server") == 2, "info marks the folders that left", info)

    # The renamed folder is a new one to decide about; approving it stores
    # nothing twice.
    entry = archive.locations(account).get("Novi naziv")
    ctx.check(entry is not None and not entry["selected"], "the new name waits for a decision", entry)
    archive.run("select", archive.path, account, "Novi naziv")
    archive.sync()
    ctx.equal(archive.hashes(), stored, "mail under the new name is the mail already stored")
    mirror(ctx, archive, account, box, "after approving the new name")

    # The default restore is the state at the last sync: the folder is gone.
    archive.run("restore", archive.path, "--from", account)
    ctx.check("Projekt" not in box.folders(), "a restore of the last synced state does not bring the folder back")
    archive.run("restore", archive.path, "--from", account, "--include-deleted", "--folder", "Projekt")
    same_mail(ctx, before, box.snapshot(), "--include-deleted puts the folder back with its mail", folders={"Projekt"})
    archive.sync()
    mirror(ctx, archive, account, box, "after the folder came back")
    ctx.equal(archive.hashes(), stored, "and nothing is stored twice")
    sound(ctx, archive)

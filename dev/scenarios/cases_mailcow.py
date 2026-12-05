"""Scenarios about the mailboxes of a mailcow server: the administrator's API
key lists them and gives the program a way in to each, an app password for
IMAP only, and from there on they are ordinary accounts.

The server is made up twice: fakemailcow.py is its API and fakeimap.py its
mail, which lets a mailbox in only with a password the API made. The
program speaks to an API on this machine only when it is built with its
test hooks, so these use that build.
"""
from __future__ import annotations

import getpass
import os

from cases import ONLY, WINDOW, scenario, window_scenario
from cases_fake import filled
from fakeimap import FakeServer
from fakemailcow import FakeMailcow
from cases_window import sync
from kit import HOOKED, HOST, Archive, Context, mirror, sound
from window import Window

OURS = "ImapBro - " + os.environ.get("COMPUTERNAME", "")


def mailcow_scenario(function):
    """A scenario for the command line built with its test hooks, which is
    built with the app's test driver and left out with it."""
    WINDOW.add(function.__name__)
    ONLY[function.__name__] = ("dovecot",)
    return scenario(function)


def server_of(ctx: Context, people: int = 3) -> tuple[FakeMailcow, FakeServer, Archive, list[str]]:
    """A mailcow server with `people` mailboxes at one domain and one more
    at another, its mail, and an archive on the hooked build."""
    imap = FakeServer(ctx.log)
    ctx.closing.append(imap.close)
    imap.passwords = {}
    imap.add("INBOX")
    imap.add("Sent", "\\Sent")
    imap.add("Junk", "\\Junk")
    filled(imap, ctx.seed, 24)
    cow = FakeMailcow(ctx, imap)
    users = [f"osoba{number}@ured.example" for number in range(people)] + ["info@drugi.example"]
    for number, user in enumerate(users):
        cow.mailbox(user, f"Osoba {number}", messages=100 + number, bytes_=(number + 1) * 2_500_000)
        ctx.credentials.add(f"{user}@{HOST}:{imap.port}")
    archive = Archive(ctx, ctx.dir / "archive")
    archive.program = HOOKED
    archive.init()
    # The accounts have passwords of their own in the store; the one every
    # other scenario hands the program would get in nowhere here.
    del ctx.env["IMAPBRO_PASSWORD"]
    ctx.env["IMAPBRO_MAILCOW_KEY"] = cow.key
    return cow, imap, archive, users


def add(archive: Archive, cow: FakeMailcow, imap: FakeServer, *words: str, ok: bool | None = True):
    return archive.run("mailcow", "add", archive.path, "--server", cow.url, "--imap-host", HOST,
                       "--imap-port", imap.port, "--unencrypted", *words, ok=ok)


def accounts(archive: Archive) -> dict[str, int]:
    with archive.db() as db:
        return {row[1]: row[0] for row in db.execute("SELECT id, username FROM accounts")}


def nowhere(ctx: Context, secret: str, what: str, *texts: str) -> None:
    """`secret` is in nothing the program printed and in no file it wrote."""
    ctx.check(all(secret not in text for text in texts), f"{what} is never printed")
    for file in ctx.dir.rglob("*"):
        # The web view's own files are the browser's, and some are locked
        # while it closes; the program writes nothing there.
        if not file.is_file() or file.name == "log.txt" or "settings.webview" in file.parts:
            continue
        if secret.encode() in file.read_bytes():
            ctx.check(False, f"{what} is in no file", file)


@mailcow_scenario
def mailcow_mailboxes_are_listed_and_added(ctx: Context):
    """The key lists the server's mailboxes; the chosen ones become accounts
    that log in with an app password made for them, good for IMAP only, and
    archive like any other. The key is not kept and is no longer needed."""
    cow, imap, archive, users = server_of(ctx)
    cow.boxes[users[2]].active = False

    ran = archive.run("mailcow", "list", "--server", cow.url)
    ctx.check("mailcow 2026-11b" in ran.out and "mailboxes: 4" in ran.out, "the list names the server and counts",
              ran.out)
    for number, user in enumerate(users):
        line = next((line for line in ran.out.splitlines() if user in line), "")
        ctx.check(f"Osoba {number}" in line and f"messages: {100 + number}" in line
                  and f"{(number + 1) * 2.5:.1f} MB" in line, f"{user} is listed with its name, messages and size", line)
    ctx.check("inactive" in next(line for line in ran.out.splitlines() if users[2] in line),
              "an inactive mailbox is marked")
    ctx.check(ran.out.index("drugi.example\n") < ran.out.index("ured.example\n"), "mailboxes are grouped by domain")
    ctx.equal(cow.writes(), [], "listing changes nothing on the server")
    printed = [ran.text]

    ran = add(archive, cow, imap, "--mailbox", users[0], "--mailbox", users[1].upper())
    printed.append(ran.text)
    ids = accounts(archive)
    ctx.equal(sorted(ids), sorted(users[:2]), "the two mailboxes asked for are accounts, and no other")
    ctx.check("Accounts added: 2" in ran.out, "the command says how many", ran.out)
    for user in users[:2]:
        made = cow.passwords(user)
        ctx.check(len(made) == 1 and made[0].name == OURS and made[0].protocols == ("imap_access",),
                  f"{user} has one app password, named after this computer, for IMAP only",
                  [(password.name, password.protocols) for password in made])
        ctx.check(len(made[0].password) == 40 and not made[0].password.isalnum(), "it is long and not plain letters")
        nowhere(ctx, made[0].password, "the app password", *printed)
    ctx.check(cow.passwords(users[0])[0].password != cow.passwords(users[1])[0].password,
              "each mailbox has a password of its own")
    ctx.equal([cow.passwords(user) for user in users[2:]], [[], []], "the other mailboxes got nothing")
    nowhere(ctx, cow.key, "the API key", *printed)
    with archive.db() as db:
        rows = db.execute("SELECT name, host, port, security FROM accounts ORDER BY id").fetchall()
    ctx.equal([row[0] for row in rows], ["Osoba 0", "Osoba 1"], "an account is named as the mailbox's owner is")

    # From here on without the key: the server's administrator may take it
    # away, and archiving goes on.
    del ctx.env["IMAPBRO_MAILCOW_KEY"]
    cow.keys.clear()
    asked = len(cow.asked)
    for user in users[:2]:
        archive.take_all(ids[user])
    archive.sync()
    for user in users[:2]:
        mirror(ctx, archive, ids[user], imap, user)
    sound(ctx, archive)
    ctx.equal(len(cow.asked), asked, "archiving asks the API nothing")
    ctx.check(set(imap.logins) == set(users[:2]), "only the two mailboxes were logged in to", sorted(set(imap.logins)))
    ctx.check("LOGIN …" in imap.commands and not any(cow.key in command for command in imap.commands),
              "the mail server sees a login and never the key")


@mailcow_scenario
def mailcow_what_cannot_be_added_is_said(ctx: Context):
    """A mailbox that is there already is passed by, one that is inactive or
    unknown is refused, and one whose new password does not get it in leaves
    nothing behind: no account, no stored password, no app password."""
    cow, imap, archive, users = server_of(ctx)
    add(archive, cow, imap, "--mailbox", users[0])
    first = cow.passwords(users[0])[0].password

    ran = add(archive, cow, imap, "--mailbox", users[0], "--mailbox", users[1])
    ctx.check(f"{users[0]}: already an account of this archive" in ran.out and "Accounts added: 1" in ran.out,
              "a mailbox the archive has is passed by, and said so", ran.out)
    ctx.equal([password.password for password in cow.passwords(users[0])], [first],
              "and its app password is left as it was")

    ran = add(archive, cow, imap, "--mailbox", "nitko@ured.example", ok=False)
    ctx.check(ran.code == 2 and "has no mailbox nitko@ured.example" in ran.err, "an unknown mailbox is refused",
              ran.err)

    cow.boxes[users[2]].active = False
    cow.boxes[users[3]].imap = False
    ran = add(archive, cow, imap, "--mailbox", users[2], "--mailbox", users[3], ok=False)
    ctx.check(ran.code == 1 and "inactive" in ran.err and "not allowed to be read over IMAP" in ran.err,
              "an inactive mailbox and one without IMAP are refused, each with its reason", ran.err)
    ctx.equal([cow.passwords(user) for user in users[2:]], [[], []], "and get no app password")
    cow.boxes[users[2]].active = True
    cow.boxes[users[3]].imap = True

    # The mail server never learns of the new password.
    cow.imap_ignores = True
    ran = add(archive, cow, imap, "--mailbox", users[2], ok=False)
    ctx.check(ran.code == 1 and "the login with the new app password failed" in ran.err,
              "a password that does not get in is said so", ran.err)
    ctx.equal(cow.passwords(users[2]), [], "the app password is taken off the server again")
    ctx.check(users[2] not in accounts(archive), "there is no account")
    cow.imap_ignores = False

    # A server that wants a sign in every password gets one.
    cow.picky = True
    ran = add(archive, cow, imap, "--all")
    ctx.check("Accounts added: 2" in ran.out, "--all adds every mailbox that is not there yet", ran.out)
    ctx.equal(sorted(accounts(archive)), sorted(users), "all four are accounts now")

    # Without the key in the environment and nobody at a terminal.
    del ctx.env["IMAPBRO_MAILCOW_KEY"]
    ran = archive.run("mailcow", "list", "--server", cow.url, ok=False)
    ctx.check(ran.code == 2 and "IMAPBRO_MAILCOW_KEY" in ran.err, "without a key the command says where to put one",
              ran.err)
    ctx.env["IMAPBRO_MAILCOW_KEY"] = "wrong-key"
    ran = archive.run("mailcow", "list", "--server", cow.url, ok=False)
    ctx.check(ran.code == 2 and "does not accept the API key" in ran.err, "a wrong key is said to be one", ran.err)
    ctx.env["IMAPBRO_MAILCOW_KEY"] = cow.key
    ran = archive.run("mailcow", "list", "--server", "http://example.com", ok=False)
    ctx.check(ran.code == 2 and "https://" in ran.err, "the key is not sent to a server without encryption", ran.err)
    cow.trouble = "nonsense"
    ran = archive.run("mailcow", "list", "--server", cow.url, ok=False)
    ctx.check(ran.code == 2 and "does not answer as a mailcow server does" in ran.err,
              "something that is not mailcow is said not to be", ran.err)
    cow.trouble = "down"
    ran = archive.run("mailcow", "list", "--server", cow.url, ok=False)
    ctx.check(ran.code == 2 and "could not be reached" in ran.err, "a server that is down is said to be", ran.err)


@mailcow_scenario
def mailcow_the_key_and_its_rights(ctx: Context):
    """A key that may only read lists and adds nothing. A key that may write
    can make itself read-only when the accounts are added, which it then
    is; the server's own service key cannot. An app password is taken off
    again with `mailcow revoke`, and that mailbox is then closed to us."""
    cow, imap, archive, users = server_of(ctx)

    cow.keys[cow.key].access = "ro"
    ran = archive.run("mailcow", "list", "--server", cow.url)
    ctx.check("mailboxes: 4" in ran.out, "a key that may only read lists the mailboxes", ran.out)
    ran = add(archive, cow, imap, "--all", ok=False)
    ctx.check(ran.code == 2 and "may only read" in ran.err, "and is refused for adding, with the reason", ran.err)
    ctx.equal((cow.writes(), accounts(archive)), ([], {}), "nothing was asked to change and nothing was added")
    cow.keys[cow.key].access = "rw"

    service = cow.another_key(service=True)
    ctx.env["IMAPBRO_MAILCOW_KEY"] = service
    ran = add(archive, cow, imap, "--mailbox", users[0], "--read-only-key", ok=False)
    ctx.check(ran.code == 2 and "service key" in ran.err and f"Added account 1: {users[0]}" in ran.out,
              "the server's service key cannot be made read-only; the account is added all the same", ran.text)
    ctx.equal(cow.keys[service].access, "rw", "and the key is as it was")

    ctx.env["IMAPBRO_MAILCOW_KEY"] = cow.key
    other = cow.another_key()
    ran = add(archive, cow, imap, "--mailbox", users[1], "--read-only-key")
    ctx.check("The API key is read-only now" in ran.out and "administrator" in ran.out,
              "asked to, the key makes itself read-only and says who can undo that", ran.out)
    ctx.equal((cow.keys[cow.key].access, cow.keys[other].access), ("ro", "rw"),
              "it is read-only on the server, and no other key was touched")
    edits = [body for path, body in cow.writes() if path == "edit/api-key"]
    ctx.equal(edits, [{"items": ["1"], "attr": {"access": "ro"}}], "exactly its own key was changed, once")
    ran = add(archive, cow, imap, "--mailbox", users[2], ok=False)
    ctx.check(ran.code == 2 and "may only read" in ran.err, "from then on it adds nothing", ran.err)

    ids = accounts(archive)
    for user in users[:2]:
        archive.take_all(ids[user])
    archive.sync()
    mirror(ctx, archive, ids[users[1]], imap, "after the key became read-only")

    # Taking the way in off again needs a key that may write.
    ran = archive.run("mailcow", "revoke", "--server", cow.url, users[0], ok=False)
    ctx.check(ran.code == 1 and "may only read" in ran.err, "a read-only key takes no password away", ran.err)
    ctx.env["IMAPBRO_MAILCOW_KEY"] = other
    ran = archive.run("mailcow", "revoke", "--server", cow.url, users[0], users[3])
    ctx.check(f'{users[0]}: the app password "{OURS}" was taken away' in ran.out
              and f"{users[3]}: has no app password" in ran.out, "revoke says what it took away and what was not there",
              ran.out)
    ctx.equal((cow.passwords(users[0]), len(cow.passwords(users[1]))), ([], 1),
              "that mailbox's app password is gone from the server, the other's is not")
    ran = archive.sync(ok=False)
    ctx.check(ran.code == 1 and "refused the login" in ran.text, "the account whose way in was taken away says so",
              ran.text[-400:])
    mirror(ctx, archive, ids[users[1]], imap, "the other account goes on")
    told = cow.told().lower()
    ctx.check(getpass.getuser().lower() not in told, "nothing the server was sent names the user of this computer")


def folders_of(archive: Archive, account: int) -> dict[str, tuple[int, int]]:
    """Each folder of an account with whether it is archived and decided."""
    with archive.db() as db:
        return {row[0]: (row[1], row[2]) for row in db.execute(
            "SELECT path, selected, decided FROM folders WHERE account_id = ?", (account,))}


def open_screen(app: Window) -> None:
    app.click("accounts")
    app.wait(lambda state: "accounts" in state.said("over"), "the accounts screen")
    app.choose("account-more", 1)
    app.wait(lambda state: "mailcow" in state.said("over") and state.one("mailcow-step") == "connect",
             "the mailcow screen")


def connect(app: Window, address: str, key: str) -> None:
    app.fill("field:Server address", address)
    app.fill("field:API key", key, secret=True)
    app.click("mailcow-connect")


def problem(app: Window, what: str) -> str:
    return app.wait(lambda state: state.said("mailcow-problem"), what, 30).one("mailcow-problem")


def stored(ctx: Context) -> list[str]:
    """The names of the passwords in the credential store."""
    import subprocess
    listed = subprocess.run(["cmdkey", "/list"], capture_output=True, text=True, errors="replace").stdout
    return [line.split("target=", 1)[1].strip() for line in listed.splitlines() if "target=" in line]


def folders_shown(state, address: str) -> dict[str, str]:
    """The folders the screen lists for a mailbox, each ticked or not."""
    return {row[1]: row[2] for row in state.rows("mailcow-folder") if row[0] == address}


def to_the_folders(app: Window, key_of: str, cow: FakeMailcow, *mailboxes: str):
    """Connects, ticks the mailboxes and goes on; returns the state the
    screen settles in, the folders or, with no mailbox open, the end."""
    connect(app, cow.url, key_of)
    app.wait(lambda state: state.one("mailcow-step") == "choose", "the mailboxes", 30)
    for mailbox in mailboxes:
        app.click(f"mailbox:{mailbox}")
    app.wait(lambda state: state.one("mailcow-ticked") == str(len(mailboxes)), "the ticks")
    app.click("mailcow-open")
    return app.wait(lambda state: state.one("mailcow-step") in ("folders", "done"), "the mailboxes to be opened", 60)


@window_scenario
def window_mailboxes_of_a_mailcow_server(ctx: Context):
    """The administrator adds mailboxes of a mailcow server in the window:
    the address and the key, the mailboxes to tick, the folders of each to
    tick, the accounts, and the key made read-only at the end. A key that
    may only read adds nothing, the server's service key is left alone, a
    mailbox that cannot be logged in to leaves nothing behind, and neither
    does one whose folders were shown and the screen then closed."""
    cow, imap, archive, users = server_of(ctx)
    ctx.env["IMAPBRO_TEST_MAILCOW_IMAP"] = f"{HOST}:{imap.port}"
    cow.boxes[users[2]].active = False
    add(archive, cow, imap, "--mailbox", users[0])
    del ctx.env["IMAPBRO_MAILCOW_KEY"]
    reader = cow.another_key("ro")
    service = cow.another_key(service=True)

    app = Window(ctx, archive.path)
    open_screen(app)
    app.click("mailcow-connect")
    ctx.check("address" in problem(app, "the address to be asked for"), "without an address the screen asks for one")
    connect(app, "http://example.com", cow.key)
    ctx.check("https://" in problem(app, "the refusal of plain http"), "the key is not sent without encryption")
    connect(app, cow.url, "not-the-key")
    ctx.check("does not accept" in problem(app, "the refusal of the key"), "a wrong key is said to be one")
    ctx.equal(cow.writes()[1:], [], "nothing was asked to change so far")

    # A key that may only read lists and adds nothing.
    connect(app, cow.url, reader)
    state = app.wait(lambda state: state.one("mailcow-step") == "choose", "the mailboxes", 30)
    ctx.check(any("may only read" in note for note in state.said("note")), "a read-only key is said to add nothing",
              state.said("note"))
    ctx.check(not state.has("mailcow-all"), "and there is nothing to choose with it")
    app.click(f"mailbox:{users[1]}")
    app.click("mailcow-open")
    state = app.state()
    ctx.equal((state.one("mailcow-step"), state.one("mailcow-ticked")), ("choose", "0"),
              "its ticks and its button do nothing")
    app.click("mailcow-back")
    app.wait(lambda state: state.one("mailcow-step") == "connect", "the first step again")

    connect(app, cow.url, cow.key)
    state = app.wait(lambda state: state.one("mailcow-step") == "choose", "the mailboxes", 30)
    ctx.check("mailcow 2026-11b" in state.one("mailcow-server") and "mailboxes: 4" in state.one("mailcow-server"),
              "the screen names the server and counts its mailboxes", state.one("mailcow-server"))
    ctx.equal(sorted(state.rows("mailbox")), sorted([
        [users[0], "Already an account", "-"], [users[1], "open", "-"],
        [users[2], "Inactive", "-"], [users[3], "open", "-"]]),
        "each mailbox is listed, with why it cannot be added if it cannot")
    ctx.check(not state.has(f"mailbox:{users[0]}") and not state.has(f"mailbox:{users[2]}"),
              "a mailbox that cannot be added has no tick")
    app.click("mailcow-all")
    app.wait(lambda state: state.one("mailcow-ticked") == "2", "all to be ticked")
    app.click("mailcow-none")
    app.wait(lambda state: state.one("mailcow-ticked") == "0", "none to be ticked")
    app.click(f"mailbox:{users[1]}")
    app.click(f"mailbox:{users[3]}")
    app.wait(lambda state: state.one("mailcow-ticked") == "2", "the two ticks")
    app.click("mailcow-open")
    state = app.wait(lambda state: state.one("mailcow-step") == "folders", "the folders of the mailboxes", 60)

    # The folders of each mailbox, ticked as a new account's are.
    usual = {"INBOX": "ticked", "Sent": "ticked", "Junk": "-"}
    ctx.equal((folders_shown(state, users[1]), folders_shown(state, users[3])), (usual, usual),
              "each mailbox shows its folders, all ticked but spam")
    ctx.equal(([len(cow.passwords(user)) for user in (users[1], users[3])], sorted(accounts(archive))),
              ([1, 1], [users[0]]), "the mailboxes have their app passwords and are not accounts yet")
    app.click(f"mailcow-folders-none:{users[1]}")
    state = app.wait(lambda state: set(folders_shown(state, users[1]).values()) == {"-"}, "none of its folders")
    ctx.equal(folders_shown(state, users[3]), usual, "the quick choice of one mailbox leaves the other alone")
    app.click(f"mailcow-folders-all:{users[1]}")
    app.wait(lambda state: set(folders_shown(state, users[1]).values()) == {"ticked"}, "all of its folders")
    app.click(f"mailcow-folder:{users[1]}:Junk")
    app.click(f"mailcow-folder:{users[3]}:Sent")
    state = app.wait(lambda state: folders_shown(state, users[3])["Sent"] == "-"
                     and folders_shown(state, users[1])["Junk"] == "-", "a click on a row to untick it")
    app.click(f"mailcow-folder:{users[3]}:Sent", at=(0.9, 0.5))
    app.wait(lambda state: folders_shown(state, users[3])["Sent"] == "ticked", "a click at the row's end to tick it")
    app.click(f"mailcow-folder:{users[3]}:Sent")
    app.wait(lambda state: folders_shown(state, users[3])["Sent"] == "-", "and one more to untick it")

    # Back to the mailboxes: one is taken out, and later put in again.
    first = cow.passwords(users[1])[0].password
    app.click("mailcow-to-mailboxes")
    state = app.wait(lambda state: state.one("mailcow-step") == "choose", "the mailboxes again")
    ctx.equal(state.one("mailcow-ticked"), "2", "the mailboxes are ticked as they were")
    app.click(f"mailbox:{users[3]}")
    app.wait(lambda state: state.one("mailcow-ticked") == "1", "one tick less")
    app.click("mailcow-open")
    state = app.wait(lambda state: state.one("mailcow-step") == "folders", "the folders again", 60)
    ctx.equal((folders_shown(state, users[1]), folders_shown(state, users[3])),
              ({"INBOX": "ticked", "Sent": "ticked", "Junk": "-"}, {}),
              "the mailbox that stayed keeps its ticks, the one taken out is not listed")
    ctx.equal(([password.password for password in cow.passwords(users[1])], cow.passwords(users[3])), ([first], []),
              "the one that stayed keeps its app password, the other's is taken off the server")
    app.click("mailcow-to-mailboxes")
    app.wait(lambda state: state.one("mailcow-step") == "choose", "the mailboxes again")
    app.click(f"mailbox:{users[3]}")
    app.wait(lambda state: state.one("mailcow-ticked") == "2", "the tick again")
    app.click("mailcow-open")
    state = app.wait(lambda state: state.one("mailcow-step") == "folders", "the folders again", 60)
    ctx.equal((folders_shown(state, users[1]), folders_shown(state, users[3])),
              ({"INBOX": "ticked", "Sent": "ticked", "Junk": "-"}, usual),
              "put in again, it is opened anew, beside the one that stayed")
    ctx.equal(([password.password for password in cow.passwords(users[1])], len(cow.passwords(users[3]))),
              ([first], 1), "and has an app password again")
    app.click(f"mailcow-folder:{users[3]}:Sent")
    app.wait(lambda state: folders_shown(state, users[3])["Sent"] == "-", "its folder unticked again")

    # The last question, about the key; until it is answered nothing is kept.
    app.click("mailcow-next")
    state = app.wait(lambda state: state.one("mailcow-step") == "key", "the question about the key")
    ctx.check("Mailboxes to add: 2" in state.one("mailcow-summary") and "folders to archive: 3"
              in state.one("mailcow-summary"), "the screen sums up what it is about to add", state.one("mailcow-summary"))
    ctx.equal(state.one("mailcow-key"), "read-only", "making the key read-only is the choice it starts with")
    app.click("mailcow-key-as-it-is")
    app.wait(lambda state: state.one("mailcow-key") == "as it is", "the other choice")
    app.click("mailcow-key-read-only")
    app.wait(lambda state: state.one("mailcow-key") == "read-only", "the first choice again")
    app.click("mailcow-to-folders")
    state = app.wait(lambda state: state.one("mailcow-step") == "folders", "the folders again")
    ctx.equal(folders_shown(state, users[3]), {"INBOX": "ticked", "Sent": "-", "Junk": "-"},
              "going back keeps the ticks")
    app.click("mailcow-next")
    app.wait(lambda state: state.one("mailcow-step") == "key", "the question about the key")
    ctx.equal((sorted(accounts(archive)), cow.keys[cow.key].access,
               [credential for credential in stored(ctx) if users[1] in credential or users[3] in credential]),
              ([users[0]], "rw", []),
              "up to the last click there is no account, no stored password, and the key is as it was")
    app.click("mailcow-add")
    state = app.wait(lambda state: state.one("mailcow-step") == "done", "the mailboxes to be added", 60)
    ctx.equal(sorted(row[:2] for row in state.rows("mailcow-outcome")),
              sorted([[users[1], "added"], [users[3], "added"]]), "both are said to be added")
    ctx.equal((state.one("mailcow-added"), state.one("mailcow-key-outcome")), ("2", "read-only"),
              "the screen counts them and says the key is read-only now")
    app.click("mailcow-finish")
    state = app.wait(lambda state: "mailcow" not in state.said("over"), "the screen to close", 30)
    ctx.check("Accounts added: 2" in state.one("status"), "the window says how many accounts were added",
              state.one("status"))
    ctx.equal((cow.keys[cow.key].access, cow.keys[reader].access, cow.keys[service].access), ("ro", "ro", "rw"),
              "the key is read-only on the server, and no other key was touched")
    ctx.equal([body for path, body in cow.writes() if path == "edit/api-key"],
              [{"items": ["1"], "attr": {"access": "ro"}}], "exactly its own key was changed, once")

    ids = accounts(archive)
    ctx.equal(sorted(ids), sorted([users[0], users[1], users[3]]), "the two are accounts beside the one that was")
    for user in (users[1], users[3]):
        made = cow.passwords(user)
        ctx.check(len(made) == 1 and made[0].name == OURS and made[0].protocols == ("imap_access",),
                  f"{user} has one app password, named after this computer, for IMAP only")
    ctx.equal((folders_of(archive, ids[users[1]]), folders_of(archive, ids[users[3]])),
              ({"INBOX": (1, 1), "Sent": (1, 1), "Junk": (0, 1)}, {"INBOX": (1, 1), "Sent": (0, 1), "Junk": (0, 1)}),
              "every folder is decided, as it was ticked on the screen")
    with archive.db() as db:
        marked = dict(db.execute("SELECT username, mailcow FROM accounts"))
    ctx.equal(marked, {user: HOST for user in ids}, "the archive remembers which server each account came from")
    sync(app, ctx, problems=True)
    for user in (users[1], users[3]):
        mirror(ctx, archive, ids[user], imap, user)
    sound(ctx, archive)

    # On the accounts screen an account from a mailcow server is marked, and
    # a click anywhere on a folder's row is its tick.
    app.click("accounts")
    state = app.wait(lambda state: "accounts" in state.said("over"), "the accounts screen")
    ctx.equal(sorted(state.said("account-from-mailcow")), sorted(ids), "the accounts from the server are marked")
    app.click("account:Osoba 3")
    state = app.wait(lambda state: {row[1]: row[2] for row in state.rows("account-folder")}
                     == {"INBOX": "ticked", "Sent": "", "Junk": ""}, "the folders of that account")
    row = next(row[0] for row in state.rows("account-folder") if row[1] == "Sent")
    app.click(f"tick:{row}")
    app.wait(lambda state: state.find("account-folder", 1, "Sent")[2] == "ticked", "a click on the box to tick")
    app.click(f"tick:{row}", at=(12.0, 0.5))
    app.wait(lambda state: state.find("account-folder", 1, "Sent")[2] == "", "a click beside it, on the row, to untick")
    app.click("dialog-close")
    app.wait(lambda state: "accounts" not in state.said("over"), "the accounts screen to close")

    # The server's own key: a mailbox whose password gets it in nowhere.
    cow.boxes[users[2]].active = True
    cow.imap_ignores = True
    open_screen(app)
    state = to_the_folders(app, service, cow, users[2])
    row = state.rows("mailcow-outcome")[0]
    ctx.check(state.one("mailcow-step") == "done" and row[:2] == [users[2], "failed"]
              and "login with it failed" in row[2], "a mailbox that cannot be logged in to is said so", row)
    ctx.equal(state.one("mailcow-added"), "0", "nothing was added")
    ctx.equal((cow.passwords(users[2]), users[2] in accounts(archive)), ([], False),
              "no app password stays on the server and there is no account")
    app.click("mailcow-finish")
    app.wait(lambda state: "mailcow" not in state.said("over"), "the screen to close", 30)
    ctx.equal(cow.keys[service].access, "rw", "the service key is as it was")

    # Its folders shown, and the screen closed: the app password goes again.
    cow.imap_ignores = False
    open_screen(app)
    state = to_the_folders(app, service, cow, users[2])
    ctx.equal((state.one("mailcow-step"), len(cow.passwords(users[2]))), ("folders", 1),
              "the mailbox is open, with its app password")
    app.click("dialog-close")
    app.wait(lambda state: "mailcow" not in state.said("over"), "the screen to close", 30)
    ctx.equal((cow.passwords(users[2]), users[2] in accounts(archive)), ([], False),
              "closing before the mailbox is added takes its app password away and adds nothing")

    open_screen(app)
    to_the_folders(app, service, cow, users[2])
    app.click("mailcow-next")
    state = app.wait(lambda state: state.one("mailcow-step") == "key", "the last step")
    ctx.check(state.one("mailcow-key") == "service" and not state.has("mailcow-key-read-only"),
              "the service key is said to be one, with no offer to change it")
    app.click("mailcow-add")
    state = app.wait(lambda state: state.one("mailcow-step") == "done" and state.one("mailcow-added") == "1",
                     "the mailbox to be added", 60)
    ctx.equal(state.one("mailcow-key-outcome"), "service", "and so is it at the end")
    app.click("mailcow-finish")
    app.wait(lambda state: "mailcow" not in state.said("over"), "the screen to close", 30)
    ctx.equal(folders_of(archive, accounts(archive)[users[2]]), {"INBOX": (1, 1), "Sent": (1, 1), "Junk": (0, 1)},
              "left as the screen ticked them, the folders are a new account's")
    app.close()
    texts = [file.read_text(encoding="utf-8", errors="replace") for file in ctx.dir.rglob("*.err.txt")]
    for secret, what in ((cow.key, "the API key"), (service, "the service key"),
                         (cow.passwords(users[1])[0].password, "an app password")):
        nowhere(ctx, secret, what, *texts)

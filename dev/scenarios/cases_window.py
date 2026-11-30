"""Scenarios that work the app's window, as a person would: by clicking what
it shows and typing into its fields, through the test driver (window.py).

What the window says is checked against the archive and the server, not
only against itself.
"""
from __future__ import annotations

import subprocess
import time

import corpus
from cases import fill, window_scenario
from kit import Context, HOST, PASSWORD, mirror, mutf7, sha256, sound
from window import State, Window


def open_tree(app: Window) -> State:
    """Opens every account in the folder column."""
    for _ in range(10):
        state = app.state()
        rows = state.rows("tree")
        closed = [row[0] for row in rows if state.has(f"tree-toggle:{row[0]}")
                  and not any(int(other[1]) > 0 and int(other[0]) == int(row[0]) + 1 for other in rows)]
        if not closed:
            return state
        app.click(f"tree-toggle:{closed[0]}")
        time.sleep(0.3)
    return app.state()


def tree_row(state: State, label: str) -> str:
    return "tree:" + state.find("tree", 2, label)[0]


def idle(app: Window, what: str = "the job to end", timeout: float = 120) -> State:
    time.sleep(0.3)
    return app.wait(lambda state: state.one("working") == "no", what, timeout)


def add_account(app: Window, ctx: Context, user: str, name: str, port: int = 31993,
                untick: tuple[str, ...] = ()) -> None:
    """Adds an account through the accounts screen's form."""
    app.click("accounts")
    state = app.wait(lambda state: "accounts" in state.said("over"), "the accounts screen")
    if not state.has("field:E-mail address"):
        app.click("account-new")
    app.fill("field:E-mail address", user)
    app.fill("field:Password", PASSWORD, secret=True)
    app.fill("field:IMAP server", HOST)
    app.fill("port", str(port))
    app.fill("field:Account name", name)
    ctx.credentials.add(f"{user}@{HOST}:{port}")
    app.click("account-check")
    # The test server's certificate is its own: the form says so and asks.
    app.wait(lambda state: any("fingerprint" in text for text in state.said("hint") + state.said("note")
                               + state.said("accounts-problem")) or state.has("account-add"),
             "the question about the certificate, or the folders", 30)
    if not app.state().has("account-add"):
        app.click("account-check")
    state = app.wait(lambda state: state.has("account-add") and state.said("account-folder"), "the folders to choose", 30)
    for row in state.rows("account-folder"):
        if row[1] in untick and row[2] == "ticked":
            app.click(f"tick:{row[0]}")
    app.click("account-add")
    # The screen closes by itself once the account is in the archive.
    app.wait(lambda state: "accounts" not in state.said("over") and "Account added" in state.one("status"),
             "the account to be added", 30)


@window_scenario
def window_first_run(ctx: Context):
    """From nothing: make an archive, add an account, sync, read a message."""
    user = ctx.user()
    box = ctx.mailbox(user)
    box.create("Sent")
    box.create(mutf7("Računi"))
    mails = corpus.build(ctx.seed, 24, ["plain", "rich", "emoji", "latin2_qp"])
    fill(box, mails, ["INBOX", "Sent", mutf7("Računi")])
    path = ctx.dir / "made by the window"

    app = Window(ctx)
    ctx.equal(app.state().one("screen"), "welcome", "with no archive the app asks for one")
    app.fill("welcome-path", str(path))
    app.click("welcome-open")
    app.wait(lambda state: state.said("welcome-problem"), "a word about there being no archive")
    ctx.check("no archive" in app.state().one("welcome-problem").lower(), "opening a folder without an archive says so",
              app.state().one("welcome-problem"))
    app.click("welcome-create")
    app.wait(lambda state: state.one("screen") == "archive", "the new archive")
    ctx.check((path / "archive.db").exists(), "the archive is made where the user said")
    archive = ctx.archive_at(path)

    add_account(app, ctx, user, "Ured", untick=("Junk",))

    app.click("sync")
    idle(app, "the sync to end")
    state = app.state()
    ctx.check(not state.said("problem"), "the sync reports no problem", state.said("problem"))
    if "sync" in state.said("over"):
        app.click("sync-hide")
    account = 1
    mirror(ctx, archive, account, box, "after a sync from the window")
    junk = archive.locations(account)["Junk"]
    ctx.check(not junk["selected"], "the folder unticked in the form is not archived", junk["selected"])
    ctx.equal(int(app.state().one("messages")), len(archive.hashes()), "the list counts what the archive holds")

    state = open_tree(app)
    inbox = state.find("tree", 2, "INBOX")
    ctx.equal(int(inbox[3]), len(box.messages("INBOX")), "the folder column counts the Inbox")
    app.click(tree_row(state, "Računi"))
    state = app.wait(lambda state: int(state.one("messages")) == len(box.messages(mutf7("Računi"))),
                     "the list to show the chosen folder")
    wanted = state.rows("row")[0]
    app.click(f"row:{wanted[0]}")
    state = app.wait(lambda state: state.said("open"), "the message to open")
    ctx.equal(state.one("open"), wanted[2], "the message that opens is the one clicked")

    token = mails[1].token
    app.fill("search", token)
    app.key("enter")
    state = app.wait(lambda state: state.one("search") == token and state.one("messages") in ("0", "1"),
                     "the search to answer")
    app.click(tree_row(open_tree(app), "All messages"))
    state = app.wait(lambda state: state.one("messages") == "1", "one message found by its word")
    ctx.check(token in state.rows("row")[0][2], "the message found is the one with the word", state.rows("row"))
    sound(ctx, archive)


def ready(ctx: Context, mails=None, folders=("INBOX", "Sent"), port: int = 31993, name: str = "Ured"):
    """A mailbox with mail, an archive that has synced it, and the window
    open on that archive. The account is added from the command line: these
    scenarios are about something other than the form."""
    user = ctx.user()
    box = ctx.mailbox(user)
    for folder in folders:
        if folder != "INBOX":
            box.create(folder)
    mails = mails if mails is not None else corpus.build(ctx.seed, 24, ["plain", "rich", "emoji"])
    fill(box, mails, list(folders))
    archive = ctx.archive()
    account = archive.add_account(user, name, port=port)
    archive.take_all(account)
    archive.sync()
    return user, box, archive, account, Window(ctx, archive.path)


def sync(app: Window, ctx: Context, what: str = "", problems: bool = False) -> State:
    app.click("sync")
    state = idle(app, "the sync to end")
    if not problems:
        ctx.check(not state.said("problem"), f"the sync reports no problem{' (' + what + ')' if what else ''}",
                  state.said("problem"))
    if "sync" in state.said("over"):
        app.click("sync-hide")
        state = app.wait(lambda state: "sync" not in state.said("over"), "the progress screen to go away")
    return state


def menu(app: Window, row: str, item: int) -> None:
    """Opens the menu of a row of the list and takes its `item`-th entry."""
    app.click(f"row:{row}", right=True)
    time.sleep(0.4)
    for _ in range(item):
        app.key("down")
    app.key("enter")


@window_scenario
def window_login_that_fails(ctx: Context):
    """A login that does not work adds nothing and says why; the form can
    then be corrected."""
    user = ctx.user()
    box = ctx.mailbox(user)
    fill(box, corpus.simple(ctx.seed, 5))
    archive = ctx.archive()
    app = Window(ctx, archive.path)
    app.click("accounts")
    app.wait(lambda state: state.has("field:E-mail address"), "the form")

    app.click("account-check")
    state = app.wait(lambda state: state.said("accounts-problem"), "a word about the empty form")
    ctx.check("address" in state.one("accounts-problem").lower(), "an empty form asks for the address",
              state.one("accounts-problem"))

    app.fill("field:E-mail address", user)
    app.fill("field:Password", "kriva-lozinka", secret=True)
    app.fill("field:IMAP server", HOST)
    app.fill("port", "1")
    app.click("account-check")
    state = app.wait(lambda state: state.said("accounts-problem") and not state.said("accounts-busy"),
                     "a word about the server that is not there", 90)
    ctx.check("127.0.0.1" in state.one("accounts-problem"), "a server that is not there is named",
              state.one("accounts-problem"))

    app.fill("port", "31993")
    app.click("account-check")
    app.wait(lambda state: any("fingerprint" in text for text in state.said("hint")), "the certificate question", 30)
    app.click("account-check")
    state = app.wait(lambda state: state.said("accounts-problem") and not state.said("accounts-busy"),
                     "a word about the refused login", 30)
    ctx.check("password" in state.one("accounts-problem").lower(), "a wrong password is said to be that",
              state.one("accounts-problem"))
    with archive.db() as db:
        ctx.equal(db.execute("SELECT COUNT(*) FROM accounts").fetchone()[0], 0, "nothing was added to the archive")

    app.fill("field:Password", PASSWORD, secret=True)
    ctx.credentials.add(f"{user}@{HOST}:31993")
    app.click("account-check")
    state = app.wait(lambda state: (state.has("account-add") or state.said("accounts-problem"))
                     and not state.said("accounts-busy"), "the folders", 30)
    if not state.has("account-add"):
        app.click("account-check")
        app.wait(lambda state: state.has("account-add"), "the folders", 30)
    app.click("account-add")
    app.wait(lambda state: "Account added" in state.one("status"), "the account to be added", 30)
    sync(app, ctx)
    mirror(ctx, archive, 1, box)


@window_scenario
def window_new_folders_wait_for_a_yes(ctx: Context):
    """A folder that appears on the server is asked about, not archived."""
    user, box, archive, account, app = ready(ctx)
    box.create("Novo")
    box.create("Drugo")
    fill(box, corpus.simple(ctx.seed + 1, 6), ["Novo", "Drugo"])
    sync(app, ctx)
    app.wait(lambda state: len(state.said("pending")) == 2, "the two new folders to be asked about")
    ctx.check(all(not archive.locations(account)[name]["rows"] for name in ("Novo", "Drugo")),
              "nothing of them is archived before the answer")
    app.click("approve-all")
    app.wait(lambda state: not state.said("pending"), "the question to go away")
    sync(app, ctx, "after the yes")
    mirror(ctx, archive, account, box, "after approving")
    ctx.equal(len(archive.locations(account)["Novo"]["rows"]), 3, "the approved folder is archived")

    box.create("Nikad")
    fill(box, corpus.simple(ctx.seed + 2, 2), ["Nikad"])
    sync(app, ctx)
    app.wait(lambda state: len(state.said("pending")) == 1, "the third folder to be asked about")
    app.click("decline-all")
    app.wait(lambda state: not state.said("pending"), "the question to go away")
    sync(app, ctx, "after the no")
    entry = archive.locations(account)["Nikad"]
    ctx.check(not entry["selected"] and not entry["rows"], "the declined folder is not archived", entry)
    ctx.check(not app.state().said("pending"), "and is not asked about again")


@window_scenario
def window_delete_a_message(ctx: Context):
    """A message deleted in the window leaves the archive for good."""
    user, box, archive, account, app = ready(ctx)
    before = archive.hashes()
    victim = app.state().rows("row")[2]
    menu(app, victim[0], 2)
    state = app.wait(lambda state: state.said("question"), "the question before deleting")
    ctx.equal(state.one("question-about"), victim[2], "the question names the message")
    app.click("question-no")
    app.wait(lambda state: not state.said("question"), "the question to go away")
    ctx.equal(archive.hashes(), before, "a no deletes nothing")

    menu(app, victim[0], 2)
    app.wait(lambda state: state.said("question"), "the question again")
    app.click("question-yes")
    state = app.wait(lambda state: int(state.one("messages")) == len(before) - 1 and state.one("working") == "no",
                     "the list without the message", 30)
    ctx.check(all(row[2] != victim[2] for row in state.rows("row")), "the message is no longer listed")
    after = archive.hashes()
    ctx.equal(len(after), len(before) - 1, "the archive has one message fewer")
    gone = (before - after).pop()
    exported = archive.exported()
    ctx.check(gone not in {h for hashes in exported.values() for h in hashes}, "an export does not write it")
    sync(app, ctx, "after deleting")
    ctx.equal(archive.hashes(), after, "a sync does not bring the deleted message back")
    ctx.equal(int(app.state().one("messages")), len(after), "the list still lacks it")
    sound(ctx, archive)


@window_scenario
def window_restore_what_was_lost(ctx: Context):
    """Mail deleted on the server is put back from the restore screen."""
    user, box, archive, account, app = ready(ctx)
    before = box.snapshot()
    box.expunge("INBOX", sorted(before["INBOX"])[::2])
    lost = len(before["INBOX"]) - len(box.messages("INBOX"))
    app.click("restore")
    app.wait(lambda state: "restore" in state.said("over"), "the restore screen")
    app.click("plan")
    app.wait(lambda state: state.said("restore-plan") and state.has("run"), "a plan to run", 60)
    app.click("run")
    time.sleep(0.5)
    state = app.wait(lambda state: state.one("restore-working") == "no", "the restore to end", 120)
    ctx.check(not state.said("restore-problem"), "the restore reports no problem", state.said("restore-problem"))
    ctx.check(str(lost) in state.one("restore-status"), "the screen says how many were restored",
              state.one("restore-status"))
    after = box.snapshot()
    for folder in before:
        ctx.equal(sorted(s.hash for s in after[folder].values()), sorted(s.hash for s in before[folder].values()),
                  f"{folder} is as it was before the loss")
    app.click("plan")
    time.sleep(0.5)
    state = app.wait(lambda state: state.one("restore-working") == "no" and state.said("restore-plan"), "a second plan",
                     60)
    ctx.check(not state.has("run"), "a second plan has nothing to restore", state.said("restore-plan"))
    app.click("close")
    sync(app, ctx)
    mirror(ctx, archive, account, box, "after the restore")


@window_scenario
def window_a_folder_leaves_the_server(ctx: Context):
    """A folder deleted on the server is no problem in the window; its mail
    stays to be read and the accounts screen says the folder is gone."""
    user, box, archive, account, app = ready(ctx, folders=("INBOX", "Sent", "Projekt"))
    kept = len(box.messages("Projekt"))
    box.delete_folder("Projekt")
    sync(app, ctx, "the folder has just left")
    sync(app, ctx, "the folder left a while ago")
    mirror(ctx, archive, account, box)
    state = open_tree(app)
    ctx.equal(int(state.find("tree", 2, "Projekt")[3]), kept, "the folder column still lists the folder and its mail")
    app.click(tree_row(state, "Projekt"))
    app.wait(lambda state: int(state.one("messages")) == kept, "the mail of the folder that left")
    app.click("accounts")
    app.wait(lambda state: "accounts" in state.said("over"), "the accounts screen")
    app.click("account:Ured")
    state = app.wait(lambda state: state.said("account-folder"), "the account's folders")
    row = state.find("account-folder", 1, "Projekt")
    ctx.equal(row[4], "gone", "the accounts screen says the folder is not on the server")
    ctx.check(not state.has(f"tick:{row[0]}"), "and offers no tick for it")


@window_scenario
def window_files_out_and_in(ctx: Context):
    """Export to files and import them into another archive, by the window."""
    user, box, archive, account, app = ready(ctx)
    out = ctx.dir / "izvoz iz prozora"
    app.click("transfer")
    app.wait(lambda state: "transfer" in state.said("over"), "the import and export screen")
    app.click("tab:Export mail")
    app.fill("field:Destination folder", str(out))
    app.click("export-go")
    time.sleep(0.4)
    state = app.wait(lambda state: state.one("transfer-busy") == "no" and state.said("exported"), "the export to end", 60)
    ctx.check(not state.said("transfer-problem"), "the export reports no problem", state.said("transfer-problem"))
    ctx.equal(sorted(sha256(file.read_bytes()) for file in out.rglob("*.eml")),
              sorted(seen.hash for messages in box.snapshot().values() for seen in messages.values()),
              "the files are the server's messages, byte for byte")
    app.close()

    second = ctx.archive("second")
    other = Window(ctx, second.path)
    other.click("transfer")
    other.wait(lambda state: state.has("field:Folder or file"), "the import form")
    other.fill("field:Folder or file", str(next(p for p in out.iterdir() if p.is_dir())))
    other.click("import-go")
    time.sleep(0.4)
    state = other.wait(lambda state: state.one("transfer-busy") == "no" and state.said("imported"), "the import to end",
                       60)
    ctx.check(not state.said("transfer-problem"), "the import reports no problem", state.said("transfer-problem"))
    ctx.equal(second.hashes(), archive.hashes(), "the second archive holds the same messages")
    if other.state().has("transfer-cancel"):
        other.click("transfer-cancel")
    other.wait(lambda state: int(state.one("messages")) == len(archive.hashes()), "the imported mail in the list")
    sound(ctx, second)


@window_scenario
def window_a_sync_that_fails(ctx: Context):
    """A sync whose connection breaks says so, leaves the window working,
    and the next one finishes."""
    proxy = ctx.proxy()
    user, box, archive, account, app = ready(ctx, port=proxy.port)
    fill(box, corpus.build(ctx.seed + 3, 60, ["plain", "rich"]))
    proxy.set(cut_down=9000)
    state = sync(app, ctx, problems=True)
    ctx.check(bool(state.said("problem")), "a sync that was cut says what went wrong", state.raw["said"])
    ctx.check(app.alive(), "the window is still there")
    sound(ctx, archive, "after the cut sync")
    proxy.set()
    sync(app, ctx, "after the connection came back")
    mirror(ctx, archive, account, box)
    ctx.equal(int(app.state().one("messages")), len(archive.hashes()), "the list has everything")


@window_scenario
def window_settings_are_kept(ctx: Context):
    """The language chosen on the settings screen is used and remembered."""
    user, box, archive, account, app = ready(ctx)
    app.click("settings")
    app.wait(lambda state: state.one("dialog") == "Settings", "the settings screen")
    app.click("language:Hrvatski")
    state = app.wait(lambda state: state.one("dialog") != "Settings", "the screen in the other language")
    ctx.equal(state.one("dialog"), "Postavke", "the screen is in Croatian at once")
    app.click("dialog-close")
    app.close()
    again = Window(ctx, archive.path, language="")
    again.click("settings")
    state = again.wait(lambda state: state.said("dialog"), "the settings screen")
    ctx.equal(state.one("dialog"), "Postavke", "the choice is remembered when the app starts again")


@window_scenario
def window_an_account_is_changed_and_removed(ctx: Context):
    """An account is renamed, then removed with its mail and its password."""
    user, box, archive, account, app = ready(ctx)
    app.click("accounts")
    app.wait(lambda state: "accounts" in state.said("over"), "the accounts screen")
    app.click("account:Ured")
    app.click("account-edit")
    app.wait(lambda state: state.has("field:Account name"), "the form")
    app.fill("field:Account name", "Prodaja")
    app.fill("field:Password", PASSWORD, secret=True)
    app.click("account-check")
    state = app.wait(lambda state: state.has("account:Prodaja") or state.said("accounts-problem"), "the new name", 30)
    ctx.check(state.has("account:Prodaja"), "the account has its new name", state.said("accounts-problem"))
    with archive.db() as db:
        ctx.equal(db.execute("SELECT name FROM accounts").fetchone()[0], "Prodaja", "and so in the archive")

    app.click("account:Prodaja")
    app.click("account-remove")
    app.wait(lambda state: state.said("question"), "the question before removing")
    app.click("question-yes")
    app.wait(lambda state: not state.has("account:Prodaja") and not state.said("accounts-busy")
             and not state.said("question"), "the account to go", 60)
    with archive.db() as db:
        ctx.equal(db.execute("SELECT COUNT(*) FROM accounts").fetchone()[0], 0, "the archive has no account")
    ctx.equal(len(archive.hashes()), 0, "its mail left the archive with it")
    listed = subprocess.run(["cmdkey", "/list"], capture_output=True, text=True, errors="replace").stdout
    ctx.check(user not in listed, "its password left the credential store")
    sound(ctx, archive)

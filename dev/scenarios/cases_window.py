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
    menu(app, victim[0], 3)
    state = app.wait(lambda state: state.said("question"), "the question before deleting")
    ctx.equal(state.one("question-about"), victim[2], "the question names the message")
    app.click("question-no")
    app.wait(lambda state: not state.said("question"), "the question to go away")
    ctx.equal(archive.hashes(), before, "a no deletes nothing")

    menu(app, victim[0], 3)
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
    # Deutsch, English, Hrvatski: one down from English.
    app.choose("setting:Language", 1)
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


def close_screen(app: Window) -> None:
    app.click("dialog-close")
    app.wait(lambda state: not state.said("dialog"), "the screen to close")


@window_scenario
def window_marked_messages(ctx: Context):
    """Several messages are marked with Ctrl and Shift, exported and deleted
    together."""
    user, box, archive, account, app = ready(ctx)
    before = archive.hashes()
    rows = app.state().rows("row")
    app.click("row:1")
    app.click("row:3", mods=("ctrl",))
    app.click("row:5", mods=("ctrl",))
    state = app.wait(lambda state: state.one("marked") == "3", "three marked messages")
    app.click("row:3", mods=("ctrl",))
    app.wait(lambda state: state.one("marked") == "2", "a second Ctrl-click to take the mark away")
    app.click("row:2")
    app.click("row:6", mods=("shift",))
    app.wait(lambda state: state.one("marked") == "5", "Shift to mark the rows between")
    subjects = [rows[index][2] for index in range(2, 7)]

    out = ctx.dir / "oznacene"
    menu(app, "4", 1)
    state = app.wait(lambda state: "transfer" in state.said("over"), "the export screen for the marked messages")
    ctx.check("5" in state.one("export-what"), "the export is of the marked messages", state.one("export-what"))
    app.fill("field:Destination folder", str(out))
    app.click("export-go")
    time.sleep(0.4)
    app.wait(lambda state: state.one("transfer-busy") == "no" and state.said("exported"), "the export to end", 60)
    ctx.equal(len(list(out.rglob("*.eml"))), 5, "five files are written")
    app.click("transfer-cancel")
    app.wait(lambda state: "transfer" not in state.said("over"), "the export screen to close")

    app.click("row:2")
    app.click("row:6", mods=("shift",))
    app.wait(lambda state: state.one("marked") == "5", "the five marked again")
    menu(app, "4", 2)
    state = app.wait(lambda state: state.said("question"), "the question before deleting")
    ctx.check("5" in state.one("question-about"), "the question says how many", state.one("question-about"))
    app.click("question-yes")
    state = app.wait(lambda state: int(state.one("messages")) == len(before) - 5 and state.one("working") == "no",
                     "the list without the five", 30)
    left = {row[2] for row in state.rows("row")}
    ctx.check(not left & set(subjects) or len(set(subjects)) < 5, "none of the five is listed", left & set(subjects))
    ctx.equal(len(archive.hashes()), len(before) - 5, "the archive has five fewer")
    ctx.equal(state.one("marked"), "0", "nothing stays marked")
    sync(app, ctx)
    ctx.equal(len(archive.hashes()), len(before) - 5, "a sync does not bring them back")
    sound(ctx, archive)


@window_scenario
def window_export_to_a_mailbox(ctx: Context):
    """Mail is sent to a mailbox that is not an account, once, and the
    destination can be remembered without its password leaving the store."""
    user, box, archive, account, app = ready(ctx, mails=corpus.build(ctx.seed, 24, ["plain", "rich", "no_message_id"]))
    other = ctx.user("b")
    target = ctx.mailbox(other)
    state_before = (archive.hashes(), archive.locations(account))
    app.click("transfer")
    app.click("tab:Export mail")
    app.click("export-format:IMAP mailbox")
    app.fill("field:E-mail address", other)
    app.fill("field:Password", PASSWORD, secret=True)
    app.fill("field:IMAP server", HOST)
    app.fill("mailbox-port", "31993")
    app.click("mailbox-remember")
    ctx.credentials.add(f"{other}@{HOST}:31993")
    app.click("mailbox-plan")
    state = app.wait(lambda state: (state.said("mailbox-plan") or state.said("mailbox-note")
                                    or any("fingerprint" in hint for hint in state.said("hint")))
                     and state.one("transfer-busy") == "no", "a plan, or the certificate question", 60)
    if not state.said("mailbox-plan"):
        app.click("mailbox-plan")
        state = app.wait(lambda state: state.said("mailbox-plan") and state.one("transfer-busy") == "no", "a plan", 60)
    ctx.equal(sum(len(m) for m in target.snapshot().values()), 0, "a plan sends nothing")
    app.click("mailbox-go")
    time.sleep(0.5)
    state = app.wait(lambda state: state.one("transfer-busy") == "no" and state.said("mailbox-outcome"),
                     "the export to end", 120)
    ctx.check(not state.said("transfer-problem"), "the export reports no problem", state.said("transfer-problem"))
    want, got = box.snapshot(), target.snapshot()
    for folder in ("INBOX", "Sent"):
        ctx.equal(sorted(s.hash for s in got.get(folder, {}).values()), sorted(s.hash for s in want[folder].values()),
                  f"{folder} of the mailbox holds the same mail")
    app.click("mailbox-plan")
    time.sleep(0.5)
    state = app.wait(lambda state: state.one("transfer-busy") == "no" and state.said("mailbox-plan"), "a second plan", 60)
    ctx.check(not state.has("mailbox-go"), "a second plan has nothing to send", state.said("mailbox-plan"))
    ctx.equal((archive.hashes(), archive.locations(account)), state_before, "the archive is as it was")
    settings = (ctx.dir / "settings.json").read_text(encoding="utf-8")
    ctx.check(other in settings, "the destination is remembered in the settings")
    ctx.check(PASSWORD not in settings, "and its password is not in them")


@window_scenario
def window_the_archive_moves(ctx: Context):
    """The archive is moved to another folder and the window goes with it."""
    user, box, archive, account, app = ready(ctx)
    held = archive.hashes()
    new = ctx.dir / "novo mjesto" / "arhiva"
    app.click("archive")
    app.wait(lambda state: state.one("dialog") == "Archive", "the archive screen")
    app.fill("move-to", str(new))
    app.click("move-ask")
    app.click("move-go")
    time.sleep(0.5)
    app.wait(lambda state: not state.said("archive-busy") and (new / "archive.db").exists()
             and not (archive.path / "archive.db").exists(), "the move to end", 120)
    state = app.state()
    ctx.check(not state.said("archive-problem"), "the move reports no problem", state.said("archive-problem"))
    moved = ctx.archive_at(new)
    ctx.equal(moved.hashes(), held, "the archive in the new place holds the same messages")
    ctx.check(not archive.path.exists() or not any(archive.path.iterdir()), "the old place is empty")
    if state.said("dialog"):
        close_screen(app)
    fill(box, corpus.simple(ctx.seed + 4, 3))
    sync(app, ctx, "after the move")
    mirror(ctx, moved, account, box, "in the new place")
    sound(ctx, moved)

    app.click("archive")
    app.fill("move-to", str(new))
    app.click("move-ask")
    state = app.wait(lambda state: state.said("archive-problem") or state.has("move-go"), "an answer about that place")
    ctx.check(bool(state.said("archive-problem")), "moving the archive onto itself is refused", state.raw["said"])


@window_scenario
def window_another_archive(ctx: Context):
    """The window makes a new archive elsewhere and comes back to the first."""
    user, box, archive, account, app = ready(ctx)
    count = len(archive.hashes())
    other = ctx.dir / "druga arhiva"
    app.click("archive")
    app.fill("other-path", str(other))
    app.click("other-create")
    state = app.wait(lambda state: state.one("messages") == "0" and state.said("archive-note"),
                     "the new, empty archive", 30)
    ctx.check(str(other) in state.one("archive-note"), "the screen says which archive is open now",
              state.one("archive-note"))
    ctx.check((other / "archive.db").exists(), "the new archive is made")
    app.fill("other-path", str(other))
    app.click("other-create")
    state = app.wait(lambda state: state.said("archive-problem"), "a word about the archive that is there")
    ctx.check(bool(state.one("archive-problem")), "an archive is not made over another")
    app.fill("other-path", str(archive.path))
    app.click("other-open")
    app.wait(lambda state: state.one("messages") == str(count), "the first archive again", 30)
    close_screen(app)
    app.close()
    again = Window(ctx)
    state = again.wait(lambda state: state.one("screen") == "archive", "the archive opened last")
    ctx.equal(state.one("messages"), str(count), "a new window opens the archive that was open last")


@window_scenario
def window_integrity_check(ctx: Context):
    """The check on the archive screen passes on a sound archive and fails
    on one whose pack was changed."""
    user, box, archive, account, app = ready(ctx)
    app.click("archive")
    app.click("archive-verify")
    state = app.wait(lambda state: state.said("archive-verified"), "the check to end", 60)
    ctx.check(state.one("archive-verified").startswith("good"), "a sound archive passes", state.one("archive-verified"))
    app.close()
    pack = max((archive.path / "packs").iterdir(), key=lambda p: p.stat().st_size)
    data = bytearray(pack.read_bytes())
    data[len(data) // 2] ^= 0x5A
    pack.write_bytes(bytes(data))
    again = Window(ctx, archive.path)
    again.click("archive")
    again.click("archive-verify")
    state = again.wait(lambda state: state.said("archive-verified"), "the check to end", 60)
    ctx.check(state.one("archive-verified").startswith("bad"), "a changed pack is reported",
              state.one("archive-verified"))


@window_scenario
def window_advanced_search(ctx: Context):
    """The search form writes the query, and the query finds what the
    command line finds."""
    mails = corpus.build(ctx.seed, len(corpus.KINDS))
    user, box, archive, account, app = ready(ctx, mails=mails, folders=("INBOX",))

    def count(*query: str) -> str:
        return archive.run("search", archive.path, "--count", *query).out.strip().splitlines()[-1]

    app.click("advanced-search")
    app.fill("field:From", "zeljka")
    app.click("search-has-attachment")
    app.click("search-go")
    state = app.wait(lambda state: "from:" in state.one("search") and not state.said("dialog"), "the query in the box")
    ctx.check("has:attachment" in state.one("search"), "the form writes both conditions", state.one("search"))
    ctx.equal(state.one("messages"), count(*state.one("search").split()), "the list has what the command line finds")

    # The form is filled in from what the box holds.
    app.click("advanced-search")
    app.wait(lambda state: state.one("dialog") == "Advanced search", "the form again")
    app.click("search-clear")
    state = app.wait(lambda state: state.one("search") == "" and not state.said("dialog"), "an empty search box")
    ctx.equal(state.one("messages"), str(len(archive.hashes())), "clearing the form lists everything")
    app.click("advanced-search")
    app.fill("field:Subject", "čestitka")
    app.click("search-go")
    state = app.wait(lambda state: "subject:" in state.one("search") and "from:" not in state.one("search"),
                     "the new query")
    ctx.equal(state.one("messages"), count(*state.one("search").split()), "a word with diacritics finds the same")
    ctx.check(int(state.one("messages")) >= 1, "and finds something", state.one("messages"))

    for odd in ['"', "from:", "a OR OR b", "("]:
        app.fill("search", odd)
        app.key("enter")
        time.sleep(0.4)
        state = app.state()
        ctx.check(app.alive() and (state.said("search-problem") or state.one("messages").isdigit()),
                  f"the query {odd!r} is answered or refused in words", state.raw["said"])
    app.fill("search", "")
    app.key("enter")
    app.wait(lambda state: state.one("messages") == str(len(archive.hashes())), "everything again")


@window_scenario
def window_saved_searches(ctx: Context):
    """A search is saved, used again and forgotten."""
    user, box, archive, account, app = ready(ctx)
    settings = ctx.dir / "settings.json"
    app.fill("search", "has:attachment")
    app.key("enter")
    found = app.wait(lambda state: state.one("search") == "has:attachment", "the search").one("messages")
    app.click("row:0")
    app.choose("saved-searches", 1)
    app.wait(lambda state: "has:attachment" in settings.read_text(encoding="utf-8"), "the search to be saved")
    app.fill("search", "")
    app.key("enter")
    app.wait(lambda state: state.one("messages") == str(len(archive.hashes())), "everything again")
    app.click("row:0")
    app.choose("saved-searches", 2)
    state = app.wait(lambda state: state.one("search") == "has:attachment", "the saved search in the box")
    ctx.equal(state.one("messages"), found, "the saved search finds the same")
    app.click("row:0")
    app.choose("saved-searches", 1)
    app.wait(lambda state: "has:attachment" not in settings.read_text(encoding="utf-8"), "the search to be forgotten")


@window_scenario
def window_sync_log(ctx: Context):
    """The log lists every sync, the failed ones as failed."""
    proxy = ctx.proxy()
    user, box, archive, account, app = ready(ctx, port=proxy.port)
    fill(box, corpus.simple(ctx.seed + 1, 40))
    proxy.set(cut_down=300)
    sync(app, ctx, problems=True)
    proxy.set()
    time.sleep(1.1)
    sync(app, ctx)
    app.choose("app-menu", 1)
    state = app.wait(lambda state: state.one("dialog") == "Archiving log", "the log")
    runs = state.rows("log-run")
    ctx.equal([run[2] for run in runs[:3]], ["good", "bad", "good"], "newest first: good, failed, the first one")
    ctx.equal(runs[0][1], "40", "the good one says how many it fetched")
    ctx.check("Failed" in runs[1][3], "the failed one says so", runs[1])


@window_scenario
def window_the_language_is_chosen_from_a_list(ctx: Context):
    """The language is one of a list on the settings screen: the one below
    English is taken, the window speaks it at once, and it is remembered."""
    user, box, archive, account, app = ready(ctx)
    settings = ctx.dir / "settings.json"
    app.click("settings")
    app.wait(lambda state: state.one("dialog") == "Settings", "the settings screen")
    # Deutsch, English, Hrvatski: one down from English.
    app.choose("setting:Language", 1)
    app.wait(lambda state: state.one("dialog") == "Postavke", "the screen in Croatian")
    ctx.check('"language": "hr"' in settings.read_text(encoding="utf-8"), "the choice is in the settings",
              settings.read_text(encoding="utf-8")[:300])
    # And two up from there is German.
    app.click("setting:Jezik")
    time.sleep(0.4)
    app.key("up")
    app.key("up")
    app.key("enter")
    app.wait(lambda state: state.one("dialog") == "Einstellungen", "the screen in German")
    ctx.check('"language": "de"' in settings.read_text(encoding="utf-8"), "and so is the next one")
    close_screen(app)
    ctx.check(app.state().has("sync"), "the window is still there to work with")


@window_scenario
def window_syncs_when_it_starts(ctx: Context):
    """With the switch on, the app syncs by itself when it opens."""
    user, box, archive, account, app = ready(ctx)
    app.click("settings")
    app.click("setting:Also archive mail when the app starts")
    app.wait(lambda state: '"sync_on_start": true' in (ctx.dir / "settings.json").read_text(encoding="utf-8"),
             "the switch to be remembered")
    close_screen(app)
    app.close()
    fill(box, corpus.simple(ctx.seed + 1, 7))
    again = Window(ctx, archive.path)
    again.wait(lambda state: int(state.one("messages")) == len(archive.hashes()) and state.one("working") == "no"
               and len(archive.hashes()) == sum(len(m) for m in box.snapshot().values()), "the new mail, by itself", 60)
    ctx.check("sync" not in again.state().said("over"), "a sync nobody asked for shows no screen")
    mirror(ctx, archive, account, box)


@window_scenario
def window_restore_another_way(ctx: Context):
    """Restore into another account, below a folder, with mail that was
    deleted on the server."""
    user, box, archive, account, app = ready(ctx)
    app.close()
    before = box.snapshot()
    box.expunge("INBOX", sorted(before["INBOX"])[:4])
    archive.sync()
    other = ctx.user("b")
    target = ctx.mailbox(other)
    archive.add_account(other, "Novi")
    app = Window(ctx, archive.path)
    app.click("restore")
    app.click("destination:Novi")
    app.click("card:Everything, including mail deleted on the server")
    app.fill("restore-into", "Vraćeno")
    state = app.state()
    sent = state.find("restore-folder", 1, "Sent")
    app.click(f"restore-tick:{sent[0]}")
    app.wait(lambda state: state.find("restore-folder", 1, "Sent")[2] == "", "the tick to go")
    app.click("plan")
    app.wait(lambda state: state.said("restore-plan") and state.has("run"), "a plan to run", 60)
    app.click("run")
    time.sleep(0.5)
    state = app.wait(lambda state: state.one("restore-working") == "no", "the restore to end", 120)
    ctx.check(not state.said("restore-problem"), "the restore reports no problem", state.said("restore-problem"))
    got = {folder: sorted(s.hash for s in messages.values()) for folder, messages in target.snapshot().items()
           if messages}
    ctx.equal(got, {mutf7("Vraćeno/INBOX"): sorted(s.hash for s in before["INBOX"].values())},
              "the other account has the Inbox below the folder, deleted mail included, and nothing else")
    ctx.equal(box.snapshot(), {**before, "INBOX": box.messages("INBOX")}, "the source mailbox is untouched")


@window_scenario
def window_folder_ticks(ctx: Context):
    """A folder unticked on the accounts screen is no longer downloaded."""
    user, box, archive, account, app = ready(ctx)
    had = len(archive.locations(account)["Sent"]["rows"])
    app.click("accounts")
    app.click("account:Ured")
    state = app.wait(lambda state: state.said("account-folder"), "the folders")
    app.click("tick:" + state.find("account-folder", 1, "Sent")[0])
    app.click("save-folders")
    app.wait(lambda state: not archive.locations(account)["Sent"]["selected"], "the choice to be saved")
    close_screen(app)
    fill(box, corpus.simple(ctx.seed + 1, 6), ["INBOX", "Sent"])
    sync(app, ctx)
    ctx.equal(len(archive.locations(account)["Sent"]["rows"]), had, "the unticked folder gets nothing new")
    mirror(ctx, archive, account, box, only={"INBOX"})
    ctx.equal(len(archive.locations(account)["INBOX"]["rows"]), len(box.messages("INBOX")), "the ticked one does")


@window_scenario
def window_import_an_mbox(ctx: Context):
    """An mbox file is imported into a local account, once."""
    user, box, archive, account, app = ready(ctx)
    app.close()
    out = ctx.dir / "mbox"
    archive.run("export", archive.path, out, "--mbox", "--folder", "INBOX", "--account", account)
    file = next(p for p in out.rglob("*") if p.is_file())
    second = ctx.archive("second")
    app = Window(ctx, second.path)
    for attempt in ("first", "second"):
        app.click("transfer")
        app.fill("field:Folder or file", str(file))
        app.fill("field:Into account", "Stara pošta")
        app.fill("field:Folder name", "Iz datoteke")
        app.click("import-go")
        time.sleep(0.4)
        state = app.wait(lambda state: state.one("transfer-busy") == "no" and state.said("imported"),
                         "the import to end", 60)
        ctx.check(not state.said("transfer-problem"), f"the {attempt} import reports no problem",
                  state.said("transfer-problem"))
        ctx.equal(len(second.hashes()), len(box.messages("INBOX")), f"after the {attempt} import: the Inbox's messages")
        if app.state().has("transfer-cancel"):
            app.click("transfer-cancel")
        app.wait(lambda state: "transfer" not in state.said("over"), "the screen to close")
    state = open_tree(app)
    ctx.check(any(row[2] == "Iz datoteke" for row in state.rows("tree")), "the folder is in the folder column",
              state.rows("tree"))
    sound(ctx, second)

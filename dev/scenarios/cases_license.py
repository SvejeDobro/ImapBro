"""Scenarios of the two editions: ImapBro Home, which archives four
mailboxes on a computer and asks nobody anything, and ImapBro Pro, a key
activated at the shop. The shop is fakedodo.py, on this machine; the
program goes there because it is built with its test hooks.

What must hold whatever the edition: mail that is archived can be read,
searched, exported and restored. Only adding a mailbox and archiving from
one ask about the edition.
"""
from __future__ import annotations

import getpass
import json
import shutil
import socket
import subprocess
import time
import uuid

import corpus
import kit
from cases import ONLY, WINDOW, alone, fill, scenario, window_scenario
from cases_window import add_account, sync
from fakedodo import OTHER_PRODUCT, FakeDodo
from kit import HOOKED, HOST, PASSWORD, Archive, Context, mirror, sound
from window import Window


def hooked_scenario(function):
    """A scenario for the command line built with its test hooks, which is
    built with the app's test driver and left out with it."""
    WINDOW.add(function.__name__)
    ONLY[function.__name__] = ("dovecot",)
    return scenario(alone(function))


def hooked(ctx: Context, label: str = "archive") -> Archive:
    archive = Archive(ctx, ctx.dir / label)
    archive.program = HOOKED
    return archive.init()


def refused(ctx: Context, archive: Archive, user: str):
    """`account add` for a mailbox there is no place for."""
    ran = archive.run("account", "add", archive.path, "--name", user.split("@")[0], "--host", HOST,
                      "--port", kit.SERVER.port, "--username", user, *kit.SERVER.options(), ok=False)
    # Had it been added after all, its password would be in the store.
    ctx.credentials.add(f"{user}@{HOST}:{kit.SERVER.port}")
    return ran


def stored() -> str:
    return subprocess.run(["cmdkey", "/list"], capture_output=True, text=True, errors="replace").stdout


def server_accounts(archive: Archive) -> list[str]:
    with archive.db() as db:
        return [row[0] for row in db.execute("SELECT username FROM accounts WHERE host != '' ORDER BY id")]


def people(ctx: Context, count: int, mails: int = 3):
    """Mailboxes with a little mail in each."""
    users, boxes = [], []
    for number in range(count):
        user = ctx.user(f"u{number}")
        box = ctx.mailbox(user)
        fill(box, corpus.build(ctx.seed * 100 + number, mails))
        users.append(user)
        boxes.append(box)
    return users, boxes


def live(archive: Archive, account: int) -> int:
    """How many messages the archive holds of an account that are still on
    its server, as far as the archive knows."""
    return sum(1 for entry in archive.locations(account).values() for row in entry["rows"] if row["gone"] is None)


@hooked_scenario
def license_home_has_four_mailboxes(ctx: Context):
    """Without a key the program is ImapBro Home: four mailboxes on the
    computer, counted once however many archives hold them, imported mail
    not counted, and a place free again when a mailbox leaves."""
    archive = hooked(ctx)
    ran = archive.run("license")
    ctx.check("ImapBro Home" in ran.out and "Mailboxes on this computer: 0 of 4" in ran.out,
              "a computer without a key is ImapBro Home with four places", ran.out)
    users = [ctx.user(f"u{number}") for number in range(6)]
    ids = [archive.add_account(user) for user in users[:4]]

    mail = ctx.dir / "mail"
    mail.mkdir()
    for number, one in enumerate(corpus.build(ctx.seed, 2, ["plain"])):
        (mail / f"{number}.eml").write_bytes(one.raw)
    archive.run("import", archive.path, mail)

    ran = refused(ctx, archive, users[4])
    ctx.check("ImapBro Home archives up to 4 mailboxes" in ran.err, "a fifth mailbox is refused, in plain words",
              ran.err)
    ctx.check(all(user in ran.err for user in users[:4]), "the refusal names the four that have the places", ran.err)
    ctx.check("imapbro license" in ran.err, "and says how to lift the limit", ran.err)
    ctx.equal(server_accounts(archive), users[:4], "the archive has the four and no fifth")
    ctx.check(users[4] not in stored(), "nothing of the refused mailbox was kept")

    second = hooked(ctx, "second")
    second.add_account(users[0])
    ctx.check(True, "a mailbox that has a place is added to a second archive")
    refused(ctx, second, users[4])
    ctx.equal(server_accounts(second), [users[0]], "a new mailbox is refused there too: the places are the computer's")
    ran = archive.run("license")
    ctx.check("Mailboxes on this computer: 4 of 4" in ran.out, "the computer has four mailboxes, not five", ran.out)
    line = next((line for line in ran.out.splitlines() if users[0] in line), "")
    ctx.check(str(archive.path) in line and str(second.path) in line, "a mailbox in two archives is listed with both",
              ran.out)

    archive.run("account", "remove", archive.path, ids[1], "--yes")
    second.add_account(users[4])
    ctx.check(True, "a removed mailbox leaves its place to another")
    refused(ctx, archive, users[5])

    # Out of the first archive but still in the second: its place is taken.
    archive.run("account", "remove", archive.path, ids[0], "--yes", "--keep-password")
    ran = refused(ctx, archive, users[5])
    ctx.check(users[0] in ran.err, "a mailbox another archive still holds keeps its place", ran.err)

    # The second archive is deleted from the disk: both its places are free.
    shutil.rmtree(second.path)
    archive.add_account(users[5])
    archive.add_account(users[1])
    refused(ctx, archive, users[4])
    ctx.equal(sorted(server_accounts(archive)), sorted([users[2], users[3], users[5], users[1]]),
              "an archive that is gone gave its places back, and four is again the most")
    places = json.loads((ctx.dir / "mailboxes.json").read_text(encoding="utf-8"))
    ctx.equal(len(places["mailboxes"]), 4, "the list beside the settings has the four")


@hooked_scenario
def license_a_key_lifts_the_limit(ctx: Context):
    """A key is activated, every mailbox is archived, the key is taken off
    again: what was archived of the fifth mailbox stays and comes out, and
    only archiving from it waits."""
    shop = FakeDodo(ctx)
    archive = hooked(ctx)
    users, boxes = people(ctx, 5)
    ids = [archive.add_account(user) for user in users[:4]]

    ran = archive.run("license", "activate", str(uuid.uuid4()), ok=False)
    ctx.check("not known" in ran.err, "a key the shop does not know is refused as such", ran.err)
    other = shop.sell(OTHER_PRODUCT)
    ran = archive.run("license", "activate", other, ok=False)
    ctx.check("another product" in ran.err, "a key for something else the shop sells is refused", ran.err)
    ctx.equal(shop.activations(other), 0, "and its activation is given back at once")
    refunded = shop.sell()
    shop.keys[refunded].disabled = True
    ran = archive.run("license", "activate", refunded, ok=False)
    ctx.check("no longer active" in ran.err, "a key that was disabled is refused as such", ran.err)
    ctx.check("ImapBro Home" in archive.run("license").out, "after three refusals this is still ImapBro Home")
    ctx.check(ctx.env["IMAPBRO_TEST_LICENSE"] not in stored(), "and nothing is in the credential store")

    key = shop.sell()
    ran = archive.run("license", "activate", f"  {key}\n")
    ctx.check("ImapBro Pro" in ran.out and f"ending in {key[-4:]}" in ran.out,
              "a good key makes this ImapBro Pro, and the key is named by its end", ran.out)
    ctx.check(key not in ran.text, "the whole key is never printed")
    ctx.equal(shop.requests("/licenses/activate")[-1], {"license_key": key, "name": "ImapBro"},
              "the shop is sent the key and a name that says nothing")
    told = json.dumps(shop.asked).lower()
    ctx.check(socket.gethostname().lower() not in told and getpass.getuser().lower() not in told,
              "nothing the shop was sent names this computer or its user")
    ctx.check(ctx.env["IMAPBRO_TEST_LICENSE"] in stored(), "the license is in the credential store")
    for file in ctx.dir.rglob("*"):
        if file.is_file() and file.name != "log.txt" and key.encode() in file.read_bytes():
            ctx.check(False, "the key is in no file", file)
    ran = archive.run("license", "activate", key, ok=False)
    ctx.check("already active" in ran.err, "a second activation here is refused", ran.err)
    ctx.equal(shop.activations(key), 1, "and takes no second place at the shop")

    ids.append(archive.add_account(users[4]))
    for account in ids:
        archive.take_all(account)
    ran = archive.sync()
    for account, box in zip(ids, boxes):
        mirror(ctx, archive, account, box, "with a key")
    ctx.equal(shop.requests("/licenses/validate"), [], "the shop is not asked at a sync so soon after")
    ran = archive.run("license")
    ctx.check("Mailboxes on this computer: 5" in ran.out and "of 4" not in ran.out, "five mailboxes, and no limit",
              ran.out)
    before = live(archive, ids[4])
    held = archive.exported("--account", ids[4])

    archive.run("license", "remove")
    ctx.equal(shop.activations(key), 0, "taking the license off gives the activation back")
    ctx.check(ctx.env["IMAPBRO_TEST_LICENSE"] not in stored(), "and takes it out of the credential store")
    ctx.check("no license key" in archive.run("license", "remove").out, "taking it off twice is no error")

    for number, box in enumerate(boxes):
        fill(box, corpus.build(ctx.seed * 100 + 50 + number, 2))
    time.sleep(1.1)
    ran = archive.sync(ok=False)
    ctx.equal(ran.code, 1, "a sync that passed a mailbox over does not end as a clean one")
    ctx.check("not archived: ImapBro Home archives up to 4 mailboxes" in ran.err,
              "the sync says which mailbox is not archived and why", ran.err)
    for account, box in zip(ids[:4], boxes):
        mirror(ctx, archive, account, box, "the four of Home")
    ctx.equal(live(archive, ids[4]), before, "nothing new is archived from the fifth")
    ctx.equal(archive.exported("--account", ids[4]), held, "what was archived of the fifth still comes out whole")
    ran = archive.run("search", archive.path, "--account", ids[4], "--count")
    ctx.equal(ran.out.strip(), str(before), "and is found by a search")
    ran = archive.run("sync", archive.path, "--account", ids[4], ok=False)
    ctx.check("is not archived" in ran.err, "asked to sync only the fifth, the program says why it does not", ran.err)
    ran = archive.run("license")
    ctx.check("Mailboxes on this computer: 4 of 4" in ran.out and "beyond the mailboxes of ImapBro Home" in ran.out,
              "the list marks the mailbox that waits", ran.out)
    sound(ctx, archive)

    # The plan of a restore of the fifth account is made as ever.
    ran = archive.run("restore", archive.path, "--from", ids[4], "--dry-run", ok=None)
    ctx.check(ran.code == 0, "a restore of the fifth mailbox is still planned", ran.text[-300:])

    archive.run("license", "activate", key)
    archive.sync()
    mirror(ctx, archive, ids[4], boxes[4], "with the key back")


@hooked_scenario
def license_only_a_plain_no_takes_pro_away(ctx: Context):
    """The shop is asked once a week. A shop that is down, busy or talking
    nonsense changes nothing; its plain "not valid" makes this ImapBro
    Home, and says so."""
    shop = FakeDodo(ctx)
    archive = hooked(ctx)
    key = shop.sell()
    archive.run("license", "activate", key)
    users, boxes = people(ctx, 5, 2)
    ids = [archive.add_account(user) for user in users]
    for account in ids:
        archive.take_all(account)

    def later(days: int) -> None:
        ctx.env["IMAPBRO_TEST_LICENSE_DAYS"] = str(days)

    later(6)
    archive.sync()
    ctx.equal(len(shop.requests("/licenses/validate")), 0, "six days on, the shop is not asked")
    later(8)
    archive.sync()
    asked = shop.requests("/licenses/validate")
    ctx.equal(len(asked), 1, "a week on, a sync asks the shop, once")
    ctx.check(asked and asked[0].get("license_key") == key and str(asked[0].get("license_key_instance_id")).startswith("lki_"),
              "it asks about this computer's activation of the key", asked)
    archive.sync()
    ctx.equal(len(shop.requests("/licenses/validate")), 1, "and the next sync does not ask again")

    for days, trouble in ((16, "down"), (17, "busy"), (18, "nonsense")):
        later(days)
        shop.trouble = trouble
        asked = len(shop.requests("/licenses/validate"))
        fill(boxes[4], corpus.build(ctx.seed * 100 + 70 + days, 1))
        time.sleep(1.1)
        archive.sync()
        mirror(ctx, archive, ids[4], boxes[4], f"the shop is {trouble}")
        ctx.check("ImapBro Pro" in archive.run("license").out, f"a shop that is {trouble} leaves this ImapBro Pro")
        archive.sync()
        ctx.equal(len(shop.requests("/licenses/validate")), asked + 1,
                  f"a shop that is {trouble} is asked once, and not again at the next sync")
    ran = archive.run("license", "check", ok=False)
    ctx.equal(ran.code, 2, "asked outright, the program says that it got no answer")
    ctx.check("ImapBro Pro" in archive.run("license").out, "and it is still ImapBro Pro")

    shop.trouble = None
    shop.keys[key].disabled = True
    later(19)
    before = live(archive, ids[4])
    fill(boxes[4], corpus.build(ctx.seed * 100 + 90, 1))
    time.sleep(1.1)
    ran = archive.sync(ok=False)
    ctx.check("not archived" in ran.err, "once the shop says the key is not valid, the fifth mailbox waits", ran.err)
    ctx.equal(live(archive, ids[4]), before, "nothing new is archived from it")
    for account, box in zip(ids[:4], boxes):
        mirror(ctx, archive, account, box, "the four of Home")
    ran = archive.run("license")
    ctx.check("ImapBro Home" in ran.out and "no longer valid" in ran.out and key[-4:] in ran.out,
              "the program says that the key is no longer valid", ran.out)
    asked = len(shop.asked)
    ran = archive.run("license", "check", ok=False)
    ctx.equal((ran.code, len(shop.asked)), (1, asked), "a check without a key that stands asks nobody and ends with 1")

    shop.keys[key].disabled = False
    archive.run("license", "activate", key)
    later(0)
    archive.sync()
    mirror(ctx, archive, ids[4], boxes[4], "the key activated again")
    sound(ctx, archive)


@hooked_scenario
def license_a_key_is_for_three_computers(ctx: Context):
    """A key is activated on three computers and refused on a fourth until
    one of them gives it back; it is given back only when the shop knows."""
    shop = FakeDodo(ctx)
    archive = hooked(ctx)
    key = shop.sell()

    def on(computer: str) -> None:
        entry = ctx.license_entry(f"-{computer}")
        ctx.credentials.add(entry)
        ctx.env["IMAPBRO_TEST_LICENSE"] = entry

    for computer in "abc":
        on(computer)
        archive.run("license", "activate", key)
    on("d")
    ran = archive.run("license", "activate", key, ok=False)
    ctx.check("as many computers as it allows" in ran.err and "imapbro license remove" in ran.err,
              "a fourth computer is refused and told what to do", ran.err)
    ctx.check("ImapBro Home" in archive.run("license").out, "and stays ImapBro Home")

    on("b")
    shop.trouble = "down"
    ran = archive.run("license", "remove", ok=False)
    ctx.check("was not removed" in ran.err, "with the shop out of reach the license is not taken off", ran.err)
    ctx.check("ImapBro Pro" in archive.run("license").out, "and the computer stays ImapBro Pro")
    shop.trouble = None
    archive.run("license", "remove")
    ctx.equal(shop.activations(key), 2, "taken off, it frees a place at the shop")
    on("d")
    archive.run("license", "activate", key)
    ctx.equal(shop.activations(key), 3, "which the fourth computer takes")

    # The seller takes every activation away, as the shop's own pages can.
    shop.keys[key].activations.clear()
    on("a")
    ran = archive.run("license", "check", ok=False)
    ctx.check(ran.code == 1 and "no longer valid" in ran.out, "an activation the shop no longer has is not valid",
              ran.text)
    shop.trouble = "down"
    archive.run("license", "remove")
    ctx.check("no license key" in archive.run("license", "remove").out,
              "a license that no longer stands is taken off without the shop")
    shop.trouble = None
    archive.run("license", "activate", key)
    ctx.check("ImapBro Pro" in archive.run("license").out, "and the key can be activated here again")


# ---- the window ------------------------------------------------------------

def license_screen(app: Window):
    app.choose("app-menu", 3)
    return app.wait(lambda state: state.one("dialog") == "License", "the license screen")


def close_screen(app: Window, name: str) -> None:
    app.click("dialog-close")
    app.wait(lambda state: name not in state.said("over"), f"the {name} screen to close")


@window_scenario
@alone
def window_license_screen(ctx: Context):
    """The same through the window: the places of ImapBro Home, a fifth
    mailbox refused, a key entered and taken off again, a mailbox that
    waits, and a key the shop no longer honours."""
    shop = FakeDodo(ctx)
    archive = hooked(ctx)
    users, boxes = people(ctx, 5)
    ids = [archive.add_account(user, f"Box {number}") for number, user in enumerate(users[:4], 1)]
    for account in ids:
        archive.take_all(account)
    archive.sync()
    app = Window(ctx, archive.path)

    state = license_screen(app)
    ctx.equal(state.one("edition"), "home", "without a key the screen says ImapBro Home")
    ctx.equal(state.one("places"), "Mailboxes on this computer: 4 of 4", "and counts the computer's mailboxes")
    ctx.equal([row[1] for row in state.rows("place")], ["archived"] * 4, "each of the four is archived")
    close_screen(app, "license")

    app.click("accounts")
    state = app.wait(lambda state: "accounts" in state.said("over"), "the accounts screen")
    ctx.equal(state.one("accounts-places"), "ImapBro Home · mailboxes: 4 of 4", "the accounts screen counts them too")
    app.click("account-new")
    app.fill("field:E-mail address", users[4])
    app.fill("field:Password", PASSWORD, secret=True)
    app.fill("field:IMAP server", HOST)
    app.fill("port", "31993")
    app.click("account-check")
    state = app.wait(lambda state: state.said("accounts-problem"), "a word about the places")
    ctx.check("ImapBro Home archives up to 4 mailboxes" in state.one("accounts-problem"),
              "a fifth mailbox is refused, with the reason", state.one("accounts-problem"))
    ctx.check(not state.has("account-add"), "and it never gets to the choice of folders")
    app.click("accounts-license")
    app.wait(lambda state: "license" in state.said("over") and "accounts" not in state.said("over"),
             "the license screen in place of the accounts")

    app.fill("field:License key", str(uuid.uuid4()))
    app.click("license-activate")
    state = app.wait(lambda state: state.said("license-problem"), "a word about the unknown key", 30)
    ctx.check("does not know this key" in state.one("license-problem"), "a key the shop does not know is refused",
              state.one("license-problem"))
    key = shop.sell()
    shop.trouble = "down"
    app.fill("field:License key", key)
    app.click("license-activate")
    state = app.wait(lambda state: "could not be reached" in state.one("license-problem"),
                     "a word about the shop that is out of reach", 60)
    ctx.equal(state.one("edition"), "home", "with the shop out of reach nothing changes")
    shop.trouble = None
    app.click("license-activate")
    state = app.wait(lambda state: state.one("edition") == "pro", "ImapBro Pro", 30)
    ctx.check("now runs ImapBro Pro" in state.one("license-note"), "a good key is activated, and the screen says so",
              state.one("license-note"))
    ctx.check(key not in str(state), "the key is nowhere on the screen once it is active")
    ctx.check(not state.has("field:License key") and state.has("license-remove"),
              "there is no field for another key, and a way to take this one off")
    ctx.equal(state.one("places"), "Mailboxes on this computer: 4", "the mailboxes are counted without a limit")
    ctx.equal(shop.requests("/licenses/activate")[-1], {"license_key": key, "name": "ImapBro"},
              "the shop is sent the key and a name that says nothing")
    close_screen(app, "license")

    app.choose("app-menu", 5)
    state = app.wait(lambda state: "about" in state.said("over"), "the About card")
    ctx.equal(state.one("about-edition"), "ImapBro Pro", "About names the edition")
    app.click("about-close")
    app.wait(lambda state: "about" not in state.said("over"), "the About card to close")

    add_account(app, ctx, users[4], "Peti")
    sync(app, ctx, "five mailboxes with a key")
    mirror(ctx, archive, 5, boxes[4], "the fifth, with a key")
    before = live(archive, 5)

    license_screen(app)
    app.click("license-remove")
    app.wait(lambda state: state.said("question"), "the question before the license is taken off")
    app.click("question-no")
    app.wait(lambda state: not state.said("question"), "the question to go away")
    ctx.equal(shop.activations(key), 1, "saying no takes nothing off")
    app.click("license-remove")
    app.wait(lambda state: state.said("question"), "the question again")
    app.click("question-yes")
    state = app.wait(lambda state: state.one("edition") == "home", "ImapBro Home again", 30)
    ctx.equal(shop.activations(key), 0, "taking the license off gives the activation back")
    ctx.equal(state.one("places"), "Mailboxes on this computer: 4 of 4", "four places again")
    ctx.equal([row[1] for row in state.rows("place")], ["archived"] * 4 + ["waits"], "and the fifth mailbox waits")
    close_screen(app, "license")

    fill(boxes[0], corpus.build(ctx.seed * 100 + 60, 2))
    fill(boxes[4], corpus.build(ctx.seed * 100 + 61, 2))
    time.sleep(1.1)
    state = sync(app, ctx, "four of five")
    ctx.check("not archived, beyond ImapBro Home: 1" in state.one("status"), "the sync says that one mailbox was passed over",
              state.one("status"))
    ctx.equal([row[1] for row in state.rows("sync-row")].count("PassedOver"), 1, "and its row says which")
    mirror(ctx, archive, ids[0], boxes[0], "one of the four")
    ctx.equal(live(archive, 5), before, "nothing new is archived from the fifth")

    app.click("accounts")
    app.wait(lambda state: "accounts" in state.said("over"), "the accounts screen")
    app.click("account:Peti")
    state = app.wait(lambda state: state.said("account-waits"), "a word about the mailbox that waits")
    ctx.equal(state.one("account-waits"), "Peti", "the accounts screen marks the mailbox that waits")
    app.click("account-license")
    app.wait(lambda state: "license" in state.said("over"), "the license screen from there")
    app.fill("field:License key", key)
    app.click("license-activate")
    app.wait(lambda state: state.one("edition") == "pro", "ImapBro Pro again", 30)
    app.close()

    # A week later the shop says the key is no longer good.
    shop.keys[key].disabled = True
    ctx.env["IMAPBRO_TEST_LICENSE_DAYS"] = "8"
    again = Window(ctx, archive.path)
    state = again.wait(lambda state: "no longer valid" in state.one("status"), "a word about the key", 40)
    state = license_screen(again)
    ctx.equal(state.one("edition"), "lapsed", "the license screen says that the key is no longer valid")
    ctx.check(state.has("field:License key"), "and takes another")
    close_screen(again, "license")
    again.choose("app-menu", 5)
    state = again.wait(lambda state: "about" in state.said("over"), "the About card")
    ctx.equal(state.one("about-edition"), "ImapBro Home", "About says ImapBro Home")
    sound(ctx, archive)

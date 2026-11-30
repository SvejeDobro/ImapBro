"""Signing in to a mailbox on Google's page, without Google: a made-up
sign-in (fakegoogle.py) and a made-up Gmail (fakeimap.py) on this machine,
which the program reaches only in its build with test hooks. The scenario
is the browser and the person in front of it.

Everything above the connection is as with Google: the account is on
imap.gmail.com, the sign-in is kept in the system's credential store, each
connection gets a fresh access token and logs in with XOAUTH2.
"""
from __future__ import annotations

import subprocess

from cases import ONLY, WINDOW, scenario, window_scenario
from cases_window import close_screen, sync
from cases_window_more import gmail
from fakegoogle import FakeGoogle
from kit import HOOKED, Archive, Context, mirror, sound
from window import Window


def hooked_scenario(function):
    """A scenario for the command line built with its test hooks, which is
    built with the app's test driver and left out with it."""
    WINDOW.add(function.__name__)
    ONLY[function.__name__] = ("dovecot",)
    return scenario(function)


def at_google(ctx: Context):
    """A Gmail with mail in it, the Google that signs people in to it, and
    an address there."""
    server, mails = gmail(ctx)
    google = FakeGoogle(ctx)
    server.tokens = google.access
    ctx.env.update(google.environment(server.port))
    address = f"sc-{ctx.name[-24:]}-{ctx._stamp}-{ctx.seed}@gmail.com".lower()
    ctx.credentials.add(f"{address}@imap.gmail.com:993")
    return server, google, address


def stored() -> str:
    return subprocess.run(["cmdkey", "/list"], capture_output=True, text=True, errors="replace").stdout


def nothing_leaked(ctx: Context, google: FakeGoogle, archive: Archive, said: str, what: str) -> None:
    """No token is in a file of the archive, in the settings, or in what the
    program printed."""
    tokens = [token.encode() for token in [*google.access, *google.refresh]]
    files = [path for path in [*archive.path.rglob("*"), ctx.dir / "settings.json"] if path.is_file()]
    found = [path.name for path in files if any(token in path.read_bytes() for token in tokens)]
    ctx.check(not found, f"{what}: no token is written to the archive or the settings", found)
    ctx.check(not any(token.decode() in said for token in tokens), f"{what}: no token is printed")
    for form in google.exchanges:
        for secret in filter(None, (form.get("code_verifier"), form.get("refresh_token"))):
            ctx.check(secret not in said, f"{what}: nothing the exchange holds is printed")


def add_from_the_command_line(ctx: Context, archive: Archive, google: FakeGoogle, address: str, answer,
                              name: str = "Gmail"):
    """Runs `account add --google` and plays the browser. Returns the exit
    code, what the program printed, and what the browser was shown."""
    process = archive.start("account", "add", archive.path, "--google", "--name", name, "--username", address)
    printed = []
    url = None
    for line in iter(process.stdout.readline, b""):
        printed.append(line.decode("utf-8", "replace"))
        if printed[-1].startswith("http"):
            url = printed[-1].strip()
        if "Waiting" in printed[-1]:
            break
    shown = None
    if ctx.check(url is not None and url.startswith(google.url),
                 "the program prints the sign-in page, at the made-up Google", "".join(printed)[-300:]):
        google.visit(url)
        shown = answer()
    else:
        process.kill()
    out, err = process.communicate(timeout=90)
    text = "".join(printed) + out.decode("utf-8", "replace") + err.decode("utf-8", "replace")
    for line in text.splitlines():
        ctx.log("    " + line.replace(url or "\0", "<the sign-in page>"))
    return process.returncode, text, shown


def accounts(archive: Archive) -> list[tuple]:
    with archive.db() as db:
        return db.execute("SELECT name, host, port, username, auth FROM accounts").fetchall()


@hooked_scenario
def google_sign_in_from_the_command_line(ctx: Context):
    """`account add --google`: the sign-in, the syncs after it, a token
    that is replaced, a sign-in that is refused, and one that is withdrawn."""
    server, google, address = at_google(ctx)
    archive = ctx.archive()
    archive.program = HOOKED

    def answer():
        status, _ = google.stray()
        ctx.equal(status, 400, "a page that does not know the sign-in's secret is turned away")
        return google.approve()

    code, text, shown = add_from_the_command_line(ctx, archive, google, address, answer)
    ctx.check(code == 0 and "Added account 1" in text, "the account is added", text[-300:])
    ctx.equal(shown[0] if shown else None, 200, "the browser is told it went well")
    ctx.equal(google.problems, [], "Google would have had nothing to object to")
    asked = google.asked[-1]
    ctx.equal((asked.get("login_hint"), asked.get("prompt")), (address, "consent"),
              "the page starts from the address and asks for a sign-in that lasts")
    ctx.equal([tuple(row) for row in accounts(archive)], [("Gmail", "imap.gmail.com", 993, address, "oauth2")],
              "the archive has an account at Google that signs in on its page")
    ctx.check(f"{address}@imap.gmail.com:993 (OAuth2)" in stored(), "the sign-in is in the system's store")
    nothing_leaked(ctx, google, archive, text, "after the sign-in")

    archive.take_all(1)
    ran = archive.sync()
    mirror(ctx, archive, 1, server)
    ctx.check(not server.sent("LOGIN"), "no password is ever tried", server.sent("LOGIN"))
    ctx.check(server.logins and set(server.logins) == {address}, "every connection logs in with a token, as the user",
              server.logins[:5])
    refreshes = [form for form in google.exchanges if form.get("grant_type") == "refresh_token"]
    ctx.check(len(refreshes) >= len(server.logins) - 1, "each connection after the first makes its own access token",
              f"{len(refreshes)} for {len(server.logins)} logins")
    nothing_leaked(ctx, google, archive, ran.text, "after a sync")

    # An hour later the access tokens are worth nothing; nobody notices.
    google.expire()
    archive.sync()
    ctx.equal(archive.last_run(1).get("fetched"), 0, "a sync after the tokens ran out is an ordinary sync")

    # Google may give a new refresh token with any answer; the old one dies.
    google.rotate = True
    archive.sync()
    ran = archive.sync(ok=None)
    ctx.check(ran.code == 0, "a refresh token that Google replaced is kept in place of the old", ran.text[-300:])
    google.rotate = False
    ctx.equal(google.problems, [], "and still nothing to object to")

    # The person signs in on the page as somebody else.
    other = ctx.archive("other")
    other.program = HOOKED
    code, text, _ = add_from_the_command_line(ctx, other, google, address,
                                              lambda: google.approve("netko-drugi@gmail.com"))
    ctx.check(code != 0 and "did not take the sign-in" in text, "a sign-in as somebody else is refused, in words",
              text[-300:])
    ctx.equal(accounts(other), [], "and no account is added")

    code, text, shown = add_from_the_command_line(ctx, other, google, address, google.deny)
    ctx.check(code != 0, "a no on Google's page is no account", text[-300:])
    ctx.equal(accounts(other), [], "nothing is added after a no")
    ctx.check("panicked" not in text, "and no panic")

    # The permission is withdrawn at Google.
    held = len(archive.hashes())
    google.revoke(address)
    ran = archive.sync(ok=None)
    ctx.check(ran.code != 0, "a sync with a withdrawn sign-in fails", ran.code)
    ctx.check("sign in again" in ran.text.lower() or "expired or revoked" in ran.text,
              "and says that the sign-in is no longer good", ran.text[-300:])
    ctx.equal(len(archive.hashes()), held, "the archive keeps what it has")
    ctx.check(not server.sent("LOGIN"), "still no password is tried", server.sent("LOGIN"))
    sound(ctx, archive)


@window_scenario
def window_google_sign_in(ctx: Context):
    """An account at Google is added in the window: the choice between the
    page and an app password, a sign-in given up, one refused, one that
    works, and signing in again when Google no longer takes the old one."""
    server, google, address = at_google(ctx)
    archive = ctx.archive()
    app = Window(ctx, archive.path)
    app.click("accounts")
    app.wait(lambda state: state.has("field:E-mail address"), "the form")
    app.fill("field:E-mail address", address)
    state = app.wait(lambda state: state.one("sign-in-method") == "On Google's page", "the way to sign in")
    ctx.check(not state.has("field:Password"), "a mailbox at Google is not asked for a password")
    app.click("sign-in-method:App password")
    app.wait(lambda state: state.has("field:Password"), "the password field of an app password")
    app.click("sign-in-method:On Google's page")
    app.wait(lambda state: not state.has("field:Password"), "the password field to go")
    app.fill("field:Account name", "Gmail")

    def page() -> str:
        app.click("account-check")
        state = app.wait(lambda state: state.said("sign-in-url"), "the sign-in page's address", 30)
        ctx.check(state.has("sign-in-cancel"), "while the browser has the user, the sign-in can be given up")
        url = state.one("sign-in-url")
        if not url.startswith(google.url):
            raise AssertionError("the app is not the build with test hooks")
        return url

    # Given up.
    first = page()
    app.click("sign-in-cancel")
    app.wait(lambda state: not state.said("sign-in-url") and state.has("account-check"), "the form again")
    google.visit(first)
    ctx.equal(google.approve()[0], 0, "a sign-in that was given up no longer listens")
    ctx.equal(accounts(archive), [], "and adds nothing")

    # Refused on the page.
    second = page()
    ctx.check(second != first, "every sign-in has its own page")
    google.visit(second)
    status, shown = google.deny()
    ctx.check("not completed" in shown, "the browser says the sign-in was not completed", shown[-200:])
    state = app.wait(lambda state: state.said("accounts-problem"), "a word about the refusal", 30)
    ctx.check("not allowed" in state.one("accounts-problem"), "the form says the sign-in was not allowed",
              state.one("accounts-problem"))

    # Signed in as somebody else.
    google.visit(page())
    google.approve("netko-drugi@gmail.com")
    state = app.wait(lambda state: state.said("accounts-problem") and not state.said("sign-in-url"),
                     "a word about the wrong mailbox", 30)
    ctx.check(address in state.one("accounts-problem"), "a sign-in as somebody else names the address to use",
              state.one("accounts-problem"))
    ctx.equal(accounts(archive), [], "still nothing is added")

    # And as it should be.
    google.visit(page())
    status, shown = google.approve()
    ctx.check("You are signed in" in shown, "the browser shows the app's own page", shown[-200:])
    state = app.wait(lambda state: state.has("account-add") and state.said("account-folder"),
                     "the folders to choose", 30)
    ticks = {row[1]: row[2] for row in state.rows("account-folder")}
    ctx.equal({name: ticks.get(name) for name in ["INBOX", "All Mail", "Sent Mail", "Starred", "Spam", "Trash"]},
              {"INBOX": "ticked", "All Mail": "ticked", "Sent Mail": "ticked", "Starred": "", "Spam": "",
               "Trash": ""},
              "everything is ticked but spam, deleted and starred mail")
    ctx.equal(accounts(archive), [], "nothing is kept before the folders are chosen")
    ctx.check(f"{address}@imap.gmail.com:993" not in stored(), "not in the system's store either")
    app.click("account-add")
    app.wait(lambda state: "accounts" not in state.said("over") and "Account added" in state.one("status"),
             "the account to be added", 30)
    ctx.equal([tuple(row) for row in accounts(archive)], [("Gmail", "imap.gmail.com", 993, address, "oauth2")],
              "the archive has the account")
    ctx.check(f"{address}@imap.gmail.com:993 (OAuth2)" in stored(), "and the system's store its sign-in")
    ctx.equal(google.problems, [], "Google would have had nothing to object to")

    sync(app, ctx)
    mirror(ctx, archive, 1, server)
    ctx.check(not archive.locations(1)["[Gmail]/Starred"]["selected"], "the starred mail is not archived twice")
    ctx.check(not server.sent("LOGIN") and set(server.logins) == {address},
              "the window logs in with tokens only, as the user", server.logins[:5])
    nothing_leaked(ctx, google, archive, app.stderr(), "in the window")

    # Google no longer takes the sign-in.
    google.revoke(address)
    state = sync(app, ctx, problems=True)
    said = " ".join(state.said("problem") + state.said("status"))
    ctx.check("sign in again" in said, "a sync says where to sign in again", said[-300:])
    app.click("accounts")
    app.click("account:Gmail")
    app.click("account-edit")
    state = app.wait(lambda state: state.has("sign-in-again"), "the form of the account")
    ctx.check(not state.has("field:IMAP server") and not state.has("field:Password"),
              "an account at Google has no server or password to edit")
    app.click("sign-in-again")
    state = app.wait(lambda state: state.said("sign-in-url"), "the sign-in page's address", 30)
    google.visit(state.one("sign-in-url"))
    google.approve()
    app.wait(lambda state: "Signed in again" in state.one("accounts-note"), "the word that it worked", 30)
    close_screen(app)
    sync(app, ctx, "after signing in again")
    mirror(ctx, archive, 1, server)
    ctx.equal(google.problems, [], "and nothing to object to, to the end")
    sound(ctx, archive)

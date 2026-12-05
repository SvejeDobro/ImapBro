"""More scenarios through the app's window: what a message shows and what
it must not do, dates, a sync by the clock, and servers that are made up.
"""
from __future__ import annotations

import json
import os
import re
import subprocess
import tempfile
import threading
import time
from collections import Counter
from datetime import date, datetime, timedelta
from email.message import EmailMessage
from email.utils import format_datetime
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

import corpus
from cases import ONLY, WINDOW, fill, same_mail, scenario, window_scenario
from cases_fake import account_on, filled, made_up
from cases_window import close_screen, idle, menu, open_tree, ready, sync, tree_row
from kit import HOOKED, PASSWORD, Context, Failed, full_disk, memory_of, mirror, sha256, sound
from window import PROGRAM as APP, Window


def slow_window_scenario(function):
    WINDOW.add(function.__name__)
    ONLY[function.__name__] = ("dovecot",)
    return scenario(slow=True)(function)


class Pictures:
    """A web server on this machine that hands out a picture for any
    address and writes down what it was asked for."""

    def __init__(self, ctx: Context):
        hits = self.hits = []
        picture = corpus.png(8, 8, (20, 120, 200))

        class Handler(BaseHTTPRequestHandler):
            def do_GET(self):
                hits.append(self.path)
                self.send_response(200)
                self.send_header("Content-Type", "image/png")
                self.send_header("Content-Length", str(len(picture)))
                self.end_headers()
                self.wfile.write(picture)

            do_POST = do_GET

            def log_message(self, *arguments):
                pass

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.port = self.server.server_address[1]
        self.base = f"http://127.0.0.1:{self.port}"
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        ctx.closing.append(self.server.shutdown)


PDF = b"%PDF-1.4 invented offer\n" + bytes(range(256)) * 20
PROGRAM = b"MZ\x90\x00 not a program, only named like one " * 50
TABLE = "stupac;iznos\nšećer;12,50\n".encode()


def hostile(token: str, base: str) -> corpus.Mail:
    """A message that tries everything a message can try on its reader."""
    message = EmailMessage()
    message["From"] = '"Željka Šimić" <zeljka@example.com>'
    message["To"] = "Primatelj Testni <primatelj@example.com>"
    message["Subject"] = f"Opasna poruka {token}"
    message["Date"] = format_datetime(datetime(2026, 10, 2, 9, 30).astimezone())
    message["Message-ID"] = f"<{token}@hostile.example.com>"
    message.set_content(f"Tekstualni dio {token}\n")
    message.add_alternative(f"""<html><head>
<style>body {{ background: url({base}/css.png); }} @import url("{base}/import.css");</style>
<link rel="stylesheet" href="{base}/style.css">
<meta http-equiv="refresh" content="0;url={base}/refresh">
<script src="{base}/script.js"></script><script>alert('{token}')</script>
</head><body onload="go()" background="{base}/background.png">
<h1>Naslov {token}</h1>
<p onclick="steal()" style="background-image:url('{base}/inline-style.png')">Tekst s <b>čćžšđ</b> i dalje.</p>
<img src="{base}/pixel.png?id={token}" width="1" height="1">
<img src="{base}/second.png">
<img src="cid:slika@example.com">
<iframe src="{base}/frame.html"></iframe>
<form action="{base}/form" method="post"><input name="a" value="b"><input type="submit"></form>
<a href="{base}/link">poveznica</a>
<object data="{base}/object"></object><embed src="{base}/embed">
<video src="{base}/video.mp4" poster="{base}/poster.png" autoplay></video>
<svg><image href="{base}/svg.png"/></svg>
</body></html>""", subtype="html")
    message.get_payload()[1].add_related(corpus.png(40, 20, (200, 30, 30)), maintype="image", subtype="png",
                                         cid="<slika@example.com>")
    message.add_attachment(PDF, maintype="application", subtype="pdf", filename=f"ponuda {token}.pdf")
    message.add_attachment(PROGRAM, maintype="application", subtype="octet-stream", filename="instalacija.exe")
    message.add_attachment(TABLE, maintype="text", subtype="csv", filename="Izvještaj – šećer i žito.csv")
    return corpus.Mail("hostile", corpus.crlf(message.as_bytes()), token, message["Message-ID"], True,
                       datetime(2026, 10, 2, 9, 30).astimezone().timestamp())


def open_by_subject(app: Window, word: str):
    state = app.wait(lambda state: any(word in row[2] for row in state.rows("row")), f"a row with {word!r}")
    row = next(row for row in state.rows("row") if word in row[2])
    app.click(f"row:{row[0]}")
    return app.wait(lambda state: word in state.one("open"), "the message to open")


@window_scenario
def window_a_message_is_read(ctx: Context):
    """A message that tries everything is shown without running anything
    and without a word to its sender; its pictures come only when asked
    for, and its files go out as they came in."""
    web = Pictures(ctx)
    token = f"zq{ctx.seed}hostile"
    saved = ctx.dir / "saved"
    saved.mkdir()
    ctx.env["IMAPBRO_SAVE_DIR"] = str(saved)
    mails = [*corpus.simple(ctx.seed, 4), hostile(token, web.base)]
    user, box, archive, account, app = ready(ctx, mails=mails, folders=("INBOX",))

    state = open_by_subject(app, token)
    if not ctx.check(bool(app.wait(lambda state: state.said("page"), "the web view to get the message", 30)),
                     "the message is shown by the web view"):
        return
    time.sleep(3)
    ctx.equal(web.hits, [], "opening a message asks the internet for nothing")
    state = app.state()
    page = state.one("page")
    lower = page.lower()
    for bad in ["<script", "onclick", "onload", "<iframe", "<form", "<input", "<object", "<embed", "<video",
                "http-equiv", "alert(", "@import", "<link"]:
        ctx.check(bad not in lower, f"the page handed to the web view has no {bad}",
                  lower[max(0, lower.find(bad) - 60):lower.find(bad) + 80])
    rest = page.replace(f'href="{web.base}/link"', "")
    ctx.check(web.base not in rest, "but for the link, the page names nothing on the internet",
              rest[max(0, rest.find(web.base) - 80):rest.find(web.base) + 80])
    ctx.check(f'href="{web.base}/link"' in page, "the link is still a link")
    ctx.check(f"Naslov {token}" in page and "čćžšđ" in page, "what the message says is there, letters and all")
    ctx.equal(state.one("page-pictures"), "1", "the picture the message carries goes with the page")
    ctx.check("cid:" not in page, "and the page asks the app for it, not anyone else")
    ctx.equal(state.one("open-remote-images"), "2", "the window counts the pictures it did not fetch")
    ctx.check("zeljka@example.com" in state.one("open-from"), "the sender is shown", state.one("open-from"))

    files = [row for row in state.rows("open-file")]
    ctx.equal([(row[0], row[1], row[2]) for row in files],
              [(f"ponuda {token}.pdf", str(len(PDF)), "open"), ("instalacija.exe", str(len(PROGRAM)), "save"),
               ("Izvještaj – šećer i žito.csv", str(len(TABLE)), "open")],
              "the files are listed with their sizes, the picture of the body is not one of them, and a "
              "program is only ever saved")

    # The pictures, once asked for.
    app.click("remote-images")
    state = app.wait(lambda state: "Images loaded" in state.one("status"), "the pictures", 30)
    ctx.check("2 of 2" in state.one("status"), "both pictures arrive", state.one("status"))
    time.sleep(2)
    ctx.equal(Counter(web.hits), Counter([f"/pixel.png?id={token}", "/second.png"]),
              "the app fetches the two pictures, each once, and the web view fetches nothing")
    state = app.state()
    page = state.one("page")
    ctx.equal(state.one("page-pictures"), "3", "the fetched pictures are handed over as bytes")
    ctx.check(web.base not in page.replace(f'href="{web.base}/link"', ""),
              "the page still names nothing on the internet")
    asked = len(web.hits)
    open_by_subject(app, corpus.simple(ctx.seed, 1)[0].token)
    open_by_subject(app, token)
    time.sleep(2)
    ctx.equal(len(web.hits), asked, "opening the message again does not fetch again: the yes was for that once")
    ctx.equal(app.state().one("open-remote-images"), "2", "and the pictures wait for a yes again")

    # The other ways to look at it.
    app.click("view:Text")
    state = app.wait(lambda state: state.one("open-view") == "Text", "the text")
    ctx.check(token in state.one("open-text") and "<" not in state.one("open-text"),
              "the text view is plain text", state.one("open-text")[:200])
    app.click("view:Headers")
    state = app.wait(lambda state: state.one("open-view") == "Headers", "the headers")
    ctx.check(f"<{token}@hostile.example.com>" in state.one("open-shown"), "the headers are shown as written",
              state.one("open-shown")[:300])
    app.click("view:Source")
    state = app.wait(lambda state: state.one("open-view") == "Source" and "<script" in state.one("open-shown"),
                     "the source")
    ctx.check(f"Message-ID: <{token}@hostile.example.com>" in state.one("open-shown")
              and "Content-Type: multipart/" in state.one("open-shown"),
              "the source is the message as it came, as text", state.one("open-shown")[:300])
    app.click("view:Original")
    app.wait(lambda state: state.one("open-view") == "Original" and state.said("page"), "the layout again")
    ctx.equal(len(web.hits), asked, "none of that asked the internet for anything")

    # The files.
    def new_file(known: set) -> Path:
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline:
            fresh = [path for path in saved.iterdir() if path not in known and path.stat().st_size]
            if fresh:
                return fresh[0]
            time.sleep(0.2)
        ctx.check(False, "a file is saved", [path.name for path in saved.iterdir()])
        return None

    for index, (name, data) in enumerate([("pdf", PDF), ("program", PROGRAM), ("table", TABLE)]):
        known = set(saved.iterdir())
        app.click(f"attachment-save:{index}")
        path = new_file(known)
        if path is None:
            continue
        ctx.check(path.read_bytes() == data, f"the {name} is saved byte for byte", path.name)
        try:
            mark = open(str(path) + ":Zone.Identifier", encoding="utf-8", errors="replace").read()
        except OSError as error:
            mark = str(error)
        ctx.check("ZoneId=3" in mark, f"the {name} is marked as come from the internet", mark)
    (saved / "instalacija.exe").unlink()
    known = set(saved.iterdir())
    app.click("attachment-open:1")
    path = new_file(known)
    ctx.check(path is not None and path.read_bytes() == PROGRAM,
              "a click on a program saves it and runs nothing")
    app.click("attachment-open:0")
    state = app.wait(lambda state: "Attachment opened" in state.one("status"), "the document to open")
    ctx.check(app.alive(), "the app is still there")

    # To the mail program, from the button and from the menu of its row.
    handed = Path(tempfile.gettempdir()) / "ImapBro" / "privici" / sha256(mails[-1].raw)[:12].lower()

    def handed_over(how: str) -> None:
        state = app.wait(lambda state: "Message opened" in state.one("status"), f"the message to be handed over, {how}")
        files = list(handed.iterdir()) if handed.is_dir() else []
        if not ctx.check(len(files) == 1 and files[0].suffix == ".eml",
                         f"{how}, the message is written as one mail file for the mail program",
                         [path.name for path in files]):
            return
        ctx.check(files[0].name in state.one("status"), f"{how}, the window says which file", state.one("status"))
        ctx.check(files[0].read_bytes() == mails[-1].raw, f"{how}, the file is the message byte for byte")
        try:
            mark = open(str(files[0]) + ":Zone.Identifier", encoding="utf-8", errors="replace").read()
        except OSError as error:
            mark = str(error)
        ctx.check("ZoneId=3" in mark, f"{how}, it is marked as come from the internet", mark)
        files[0].unlink()

    app.click("open-eml")
    handed_over("from the button")
    app.click("attachment-open:0")
    app.wait(lambda state: "Attachment opened" in state.one("status"), "another line of status")
    row = next(row for row in app.state().rows("row") if token in row[2])
    menu(app, row[0], 1)
    handed_over("from the menu")
    ctx.check(app.alive(), "the app is still there after both")
    state = app.state()

    ctx.check(any("INBOX" in place and "deleted" not in place for place in state.said("open-place")),
              "the message says which folder it is in", state.said("open-place"))
    uid = {seen.hash: uid for uid, seen in box.messages("INBOX").items()}[sha256(mails[-1].raw)]
    box.expunge("INBOX", [uid])
    sync(app, ctx)
    state = open_by_subject(app, token)
    state = app.wait(lambda state: state.said("open-place"), "the folders of the message")
    ctx.check(any("deleted on the server" in place for place in state.said("open-place")),
              "a message deleted on the server is still read, and says so", state.said("open-place"))
    mirror(ctx, archive, account, box)
    sound(ctx, archive)


def dated(token: str, when: datetime) -> corpus.Mail:
    message = EmailMessage()
    message["From"] = '"Ana Anić" <ana@example.com>'
    message["To"] = "Primatelj Testni <primatelj@example.com>"
    message["Subject"] = f"Datum {token} {when:%Y-%m-%d %H:%M}"
    message["Date"] = format_datetime(when)
    message["Message-ID"] = f"<{token}@dated.example.com>"
    message.set_content(f"Poruka {token}\n")
    return corpus.Mail("dated", corpus.crlf(message.as_bytes()), token, message["Message-ID"], False,
                       when.timestamp())


@window_scenario
def window_search_by_date(ctx: Context):
    """Dates in a search mean the user's days: typed, taken from the form's
    periods, and clicked in the calendar."""
    today = date.today()

    def local(day: date, hour: int, minute: int) -> datetime:
        return datetime(day.year, day.month, day.day, hour, minute).astimezone()

    moments = [
        local(date(2026, 9, 28), 23, 30),               # the evening before
        local(date(2026, 9, 29), 0, 20), local(date(2026, 9, 29), 12, 0), local(date(2026, 9, 29), 18, 0),
        local(date(2026, 9, 30), 9, 0), local(date(2026, 9, 30), 23, 40),
        local(date(2026, 10, 1), 0, 20),                # the night after
        local(today - timedelta(days=2), 12, 0),
        local(today - timedelta(days=10), 12, 0),
        local(date(today.year, 1, 2), 12, 0),
        local(date(today.year - 1, 12, 31), 23, 30),
    ]
    mails = [dated(f"zq{ctx.seed}d{number}", when) for number, when in enumerate(moments)]
    user, box, archive, account, app = ready(ctx, mails=mails, folders=("INBOX",))

    def between(first: date | None, last: date | None) -> str:
        """How many of the messages are of the days from `first` to `last`,
        both included, as the user's clock has them."""
        return str(sum(1 for when in moments
                       if (first is None or when >= local(first, 0, 0))
                       and (last is None or when < local(last + timedelta(days=1), 0, 0))))

    def count(query: str) -> str:
        return archive.run("search", archive.path, "--count", *query.split()).out.strip().splitlines()[-1]

    def form():
        app.click("advanced-search")
        return app.wait(lambda state: state.one("dialog") == "Advanced search", "the form")

    def go(what: str, first: date | None, last: date | None):
        app.click("search-go")
        state = app.wait(lambda state: not state.said("dialog") and state.one("working") == "no", "the search")
        time.sleep(0.4)
        state = app.state()
        ctx.equal(state.one("messages"), between(first, last), f"{what}: the list has the messages of those days")
        ctx.equal(count(state.one("search")), between(first, last),
                  f"{what}: and the command line finds as many for the same words")
        return state

    typed = "since:2026-09-29 before:2026-10-01"
    app.fill("search", typed)
    app.key("enter")
    state = app.wait(lambda state: state.one("search") == typed and state.one("messages") != str(len(moments)),
                     "the search to answer")
    ctx.equal(state.one("messages"), between(date(2026, 9, 29), date(2026, 9, 30)),
              "typed days are the user's days, midnight to midnight")
    state = form()
    ctx.equal((state.one("search-since"), state.one("search-until")), ("2026-09-29", "2026-09-30"),
              "the form shows the typed days, its last day the one before the query's `before`")
    go("the form as it was filled in", date(2026, 9, 29), date(2026, 9, 30))

    for name, first in [("period-week", today - timedelta(days=6)), ("period-month", today - timedelta(days=29)),
                        ("period-year", date(today.year, 1, 1))]:
        form()
        app.click(name)
        state = app.wait(lambda state: state.one("search-since") == first.isoformat(), f"the first day of {name}")
        ctx.equal(state.one("search-until"), "", f"{name} has no last day")
        go(name, first, None)

    # A day clicked in the calendar: the Wednesday of its third row.
    state = form()
    spot = state.spots["search-until"]
    app.click("search-until")
    time.sleep(0.6)
    x = spot[0] + 12 + 12 + 2 * 32 + 16
    y = spot[1] + spot[3] + 4 + 12 + 12 + 40 + 32 + 2 * 34 + 16
    ctx.log(f"window: click in the calendar at {x},{y}")
    app.call("mouse", op="click", x=x, y=y)
    state = app.wait(lambda state: state.one("search-until") != "", "a day to be chosen in the calendar")
    chosen = date.fromisoformat(state.one("search-until"))
    ctx.equal((chosen.weekday(), chosen.year, chosen.month), (2, today.year, today.month),
              f"the day clicked is a Wednesday of this month ({chosen})")
    state = go("a day from the calendar", date(today.year, 1, 1), chosen)
    state = form()
    ctx.equal((state.one("search-since"), state.one("search-until")),
              (date(today.year, 1, 1).isoformat(), chosen.isoformat()), "the form reads its own query back")


@window_scenario
def window_restore_a_point_in_time(ctx: Context):
    """The restore screen's date gives a mailbox as a sync saw it then."""
    user, box, archive, account, app = ready(ctx, mails=corpus.simple(ctx.seed, 10), folders=("INBOX",))
    app.close()
    first = box.snapshot()
    wait = 61 - time.localtime().tm_sec
    ctx.log(f"waiting {wait} s for the next minute")
    time.sleep(wait)
    moment = time.strftime("%Y-%m-%d %H:%M")
    time.sleep(1)
    box.expunge("INBOX", sorted(first["INBOX"])[:5])
    fill(box, corpus.simple(ctx.seed + 1, 3))
    archive.sync()
    other = ctx.user("b")
    target = ctx.mailbox(other)
    archive.add_account(other, "Novi")

    app = Window(ctx, archive.path)
    app.click("restore")
    app.click("destination:Novi")
    app.click("card:State on a date…")
    app.fill("restore-at", "kad god")
    app.click("plan")
    state = app.wait(lambda state: state.said("restore-problem"), "a word about the date")
    ctx.check("date" in " ".join(state.said("restore-problem")).lower(), "a date that is none is asked for again",
              state.said("restore-problem"))
    ctx.equal(target.snapshot().get("INBOX", {}), {}, "and nothing is sent")

    # A day alone is the end of that day: before there was an archive.
    app.fill("restore-at", (date.today() - timedelta(days=2)).isoformat())
    app.click("plan")
    time.sleep(0.5)
    state = app.wait(lambda state: state.one("restore-working") == "no", "a plan for the day before", 60)
    ctx.check(not state.has("run"), "a day before the first sync has nothing to restore", state.said("restore-plan"))

    app.fill("restore-at", moment)
    app.click("plan")
    app.wait(lambda state: state.said("restore-plan") and state.has("run"), "a plan to run", 60)
    app.click("run")
    time.sleep(0.5)
    state = app.wait(lambda state: state.one("restore-working") == "no", "the restore to end", 120)
    ctx.check(not state.said("restore-problem"), "the restore reports no problem", state.said("restore-problem"))
    same_mail(ctx, first, target.snapshot(), "the folder as it was at the earlier moment", flags=False)
    ctx.equal(Counter(s.hash for s in box.messages("INBOX").values()),
              Counter(s.hash for s in box.snapshot()["INBOX"].values()), "the source is left as it is")


@slow_window_scenario
def window_syncs_by_the_clock(ctx: Context):
    """With an interval chosen the app syncs by itself, quietly, and never
    while a screen is open over the window."""
    user, box, archive, account, app = ready(ctx, mails=corpus.simple(ctx.seed, 6), folders=("INBOX",))
    settings = ctx.dir / "settings.json"

    def held() -> bool:
        return len(archive.hashes()) == sum(len(messages) for messages in box.snapshot().values())

    app.click("settings")
    app.wait(lambda state: state.one("dialog") == "Settings", "the settings screen")
    app.choose("setting:How often", 1)
    app.wait(lambda state: '"auto_sync_minutes": 15' in settings.read_text(encoding="utf-8"),
             "the interval to be remembered")
    close_screen(app)
    fill(box, corpus.simple(ctx.seed + 1, 3))
    time.sleep(75)
    ctx.check(not held(), "a quarter of an hour is not over after a minute: no sync yet")

    # The shortest wait the clock knows is a minute; no person can choose
    # it, the settings file can.
    text = settings.read_text(encoding="utf-8")
    settings.write_text(text.replace('"auto_sync_minutes": 15', '"auto_sync_minutes": 1'), encoding="utf-8")
    app.wait(lambda state: held() and state.one("working") == "no", "a sync by the clock", 100)
    state = app.state()
    ctx.check("sync" not in state.said("over"), "a sync by the clock shows no screen")
    ctx.equal(int(state.one("messages")), len(archive.hashes()), "the list shows the new mail without a click")
    mirror(ctx, archive, account, box, "after a sync by the clock")

    app.click("settings")
    app.wait(lambda state: state.one("dialog") == "Settings", "the settings screen")
    fill(box, corpus.simple(ctx.seed + 2, 2))
    time.sleep(100)
    ctx.check(not held() and app.state().one("working") == "no", "no sync starts while a screen is open")
    close_screen(app)
    app.wait(lambda state: held() and state.one("working") == "no", "the sync that was waiting", 50)
    mirror(ctx, archive, account, box, "after the screen was closed")
    sound(ctx, archive)


def gmail(ctx: Context):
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
    return server, mails


@window_scenario
def window_gmail_folders(ctx: Context):
    """Gmail's folders in the window: the same message in three folders is
    one message, and says where it is."""
    server, mails = gmail(ctx)
    archive = ctx.archive()
    account = account_on(ctx, archive, server, "netko@gmail.com", "Gmail")
    app = Window(ctx, archive.path)
    sync(app, ctx)
    mirror(ctx, archive, account, server)
    ctx.equal(len(archive.hashes()), 30, "each message is stored once")
    state = app.wait(lambda state: state.one("messages") == "30", "the list")
    ctx.equal(state.one("messages"), "30", "and listed once, though it is in two or three folders")
    state = open_tree(app)
    labels = [row[2] for row in state.rows("tree")]
    ctx.check("[Gmail]" in labels, "the parent that holds no mail is a level of the tree", labels)
    counts = {row[2]: int(row[3]) for row in state.rows("tree")}
    ctx.equal({name: counts.get(name) for name in ["INBOX", "All Mail", "Sent Mail", "Starred", "Posao"]},
              {"INBOX": 10, "All Mail": 30, "Sent Mail": 10, "Starred": 6, "Posao": 10},
              "each folder counts its own")
    app.click(tree_row(state, "Starred"))
    state = app.wait(lambda state: state.one("messages") == "6", "the starred mail")
    app.click("row:0")
    state = app.wait(lambda state: len(state.said("open-place")) >= 3, "the message and its folders")
    places = " ".join(state.said("open-place"))
    ctx.check("All Mail" in places and "Starred" in places and len(state.said("open-place")) == 3,
              "a starred message names its three folders", state.said("open-place"))
    app.click(tree_row(state, "[Gmail]"))
    time.sleep(0.5)
    state = app.state()
    ctx.check(app.alive() and state.one("messages").isdigit(), "a click on the level that is no folder is harmless",
              state.one("messages"))
    sync(app, ctx, "a second time")
    ctx.equal(archive.last_run(account).get("fetched"), 0, "a second sync fetches nothing")


@window_scenario
def window_a_folder_that_may_not_be_opened(ctx: Context):
    """A folder the server will not open is named in the server's words;
    the rest is synced, and the folder too once the server lets it be."""
    words = "You have no right to open this folder."
    server = made_up(ctx)
    server.add("INBOX")
    server.add("Zajednicko", denied=words)
    server.add("Sent", "\\Sent")
    filled(server, ctx.seed)
    server.put("Zajednicko", corpus.simple(ctx.seed + 3, 1)[0].raw)
    archive = ctx.archive()
    account = account_on(ctx, archive, server)
    app = Window(ctx, archive.path)
    state = sync(app, ctx, problems=True)
    said = " ".join(state.said("problem") + state.said("status"))
    ctx.check(words in said, "the window shows the server's own words", said[-400:])
    ctx.check("Zajednicko" in said, "and names the folder", said[-400:])
    mirror(ctx, archive, account, server, only={"INBOX", "Sent"})
    state = app.wait(lambda state: state.one("messages").isdigit(), "the list")
    ctx.equal(int(state.one("messages")), len(archive.hashes()), "the mail of the other folders is there to read")
    server.folders_["Zajednicko"].denied = None
    state = sync(app, ctx, "once the folder may be opened")
    mirror(ctx, archive, account, server)
    sound(ctx, archive)


@window_scenario
def window_the_error_log(ctx: Context):
    """What goes wrong is written to the app's log, a crash too, and the
    next start says so; no password is ever in it."""
    proxy = ctx.proxy()
    user, box, archive, account, app = ready(ctx, port=proxy.port)
    log = ctx.dir / "logs" / "imapbro.log"

    def written() -> str:
        return log.read_text(encoding="utf-8") if log.exists() else ""

    ctx.check("started, version" in written(), "the log begins when the app starts", written()[-200:])
    app.choose("app-menu", 2)
    state = app.wait(lambda state: "error log" in state.one("status").lower(), "where the log is")
    ctx.check(str(log) in state.one("status"), "the menu says where the log is", state.one("status"))

    fill(box, corpus.simple(ctx.seed + 1, 40))
    proxy.set(cut_down=300)
    state = sync(app, ctx, problems=True)
    shown = state.said("problem")
    ctx.check(bool(shown), "the broken sync shows a problem")
    text = written()
    ctx.check("ERROR  sync:" in text and all(problem.splitlines()[0] in text for problem in shown),
              "every problem the window showed is in the log", text[-600:])
    proxy.set()
    sync(app, ctx)
    ctx.check(written().count("info   sync:") >= 2, "and how each sync ended", written()[-400:])

    app.may_panic = True
    try:
        app.call("panic")
    except Failed:
        pass
    try:
        app.process.wait(20)
    except Exception:
        ctx.check(False, "a panic ends the app")
    text = written()
    ctx.check("PANIC  app:" in text and "the test driver asked for a panic" in text,
              "what the panic said is in the log", text[-500:])
    ctx.check("driver.rs" in text, "with where it came from", text[-900:])
    ctx.check(PASSWORD not in text, "the password is nowhere in the log")
    sound(ctx, archive)

    again = Window(ctx, archive.path)
    state = again.wait(lambda state: "unexpectedly" in state.one("status"), "a word about the crash")
    ctx.check(any(str(log) in problem for problem in state.said("problem")), "and where to read about it",
              state.said("problem"))
    ctx.equal(int(state.one("messages")), len(archive.hashes()), "the archive is there as it was")
    again.close()
    third = Window(ctx, archive.path)
    time.sleep(1)
    ctx.check("unexpectedly" not in third.state().one("status"), "the crash is told of once")


@window_scenario
def window_all_accounts_at_once(ctx: Context):
    """One click shows the folders of every account, another puts them
    away, and the window remembers."""
    archive = ctx.archive()
    for label, name in [("a", "Ured"), ("b", "Kuća"), ("c", "Treći")]:
        user = ctx.user(label)
        box = ctx.mailbox(user)
        box.create("Sent")
        fill(box, corpus.simple(ctx.seed, 4), ["INBOX", "Sent"])
        archive.take_all(archive.add_account(user, name))
    archive.sync()
    app = Window(ctx, archive.path)

    def folders(state) -> int:
        return sum(1 for row in state.rows("tree") if row[2] in ("INBOX", "Sent"))

    state = app.wait(lambda state: state.said("tree-all"), "the folder column")
    if state.one("tree-all") == "open":
        app.click("tree-all")
    state = app.wait(lambda state: state.one("tree-all") == "closed" and folders(state) == 0, "every account closed")
    app.click("tree-all")
    state = app.wait(lambda state: state.one("tree-all") == "open", "every account open")
    ctx.equal(folders(state), 6, "one click shows the folders of all three accounts")
    app.click("tree-all")
    state = app.wait(lambda state: state.one("tree-all") == "closed", "every account closed again")
    ctx.equal(folders(state), 0, "another click puts them all away")

    # One opened by hand: not all are open, so the click opens the rest.
    toggle = next(name for name in state.spots if name.startswith("tree-toggle:"))
    app.click(toggle)
    state = app.wait(lambda state: folders(state) == 2, "one account open")
    ctx.equal(state.one("tree-all"), "closed", "with one account open the button still offers to open all")
    app.click("tree-all")
    state = app.wait(lambda state: folders(state) == 6, "all of them")
    app.click(tree_row(state, "Sent"))
    app.wait(lambda state: state.one("messages") == "2", "a folder still opens on a click")
    app.close()
    again = Window(ctx, archive.path)
    state = again.wait(lambda state: state.said("tree-all"), "the folder column")
    ctx.equal((state.one("tree-all"), folders(state)), ("open", 6), "what was open is open after a restart")


@slow_window_scenario
def window_a_long_day(ctx: Context):
    """The app used for a long time: messages opened by the hundred,
    searches, folders, screens, a sync every so often. What it holds in
    memory must settle, not climb with every message read."""
    cycles = int(os.environ.get("IMAPBRO_SOAK_CYCLES", "400"))
    mails = corpus.build(ctx.seed, 60, ["rich", "plain", "emoji", "unicode_filename", "html_only", "forwarded"])
    user, box, archive, account, app = ready(ctx, mails=mails)
    pid = app.process.pid
    series = []

    def measure(cycle: int) -> None:
        own, started = memory_of(pid)
        series.append((cycle, own, started))
        ctx.log(f"cycle {cycle}: the app {own:.0f} MB, its web view {started:.0f} MB")

    # Only the rows on the screen can be clicked: the list draws no others.
    rows = [row[0] for row in app.state().rows("row")][:8]
    for cycle in range(cycles):
        row = rows[cycle % len(rows)]
        app.click(f"row:{row}")
        app.wait(lambda state: state.said("open"), "a message to open")
        if cycle % 7 == 3:
            app.fill("search", mails[cycle % len(mails)].token)
            app.key("enter")
            app.wait(lambda state: state.one("messages") == "1", "a search")
            app.fill("search", "")
            app.key("enter")
            app.wait(lambda state: int(state.one("messages")) > 1, "the whole list again")
        if cycle % 11 == 5:
            app.click("settings")
            app.wait(lambda state: state.one("dialog") == "Settings", "the settings screen")
            close_screen(app)
        if cycle % 25 == 12:
            fill(box, corpus.simple(ctx.seed + 100 + cycle, 3))
            sync(app, ctx, f"cycle {cycle}")
        if cycle % 20 == 0:
            measure(cycle)
    measure(cycles)
    # The first quarter is warming up: caches fill, the web view settles.
    settled = [sample for sample in series if sample[0] >= cycles // 4]
    own = settled[-1][1] - settled[0][1]
    started = settled[-1][2] - settled[0][2]
    read = settled[-1][0] - settled[0][0]
    ctx.check(own < 10, f"over {read} messages read the app's own memory settles",
              f"{settled[0][1]:.0f} MB then {settled[-1][1]:.0f} MB")
    ctx.check(started < 30, "and so does its web view's", f"{settled[0][2]:.0f} MB then {settled[-1][2]:.0f} MB")
    mirror(ctx, archive, account, box)
    ctx.check("panicked" not in app.stderr(), "nothing fell over", app.stderr()[-300:])


@slow_window_scenario
def window_the_clock_waits_for_another_writer(ctx: Context):
    """A sync by the clock that finds the archive taken by another process
    says nothing and comes back later."""
    import msvcrt
    user, box, archive, account, app = ready(ctx, mails=corpus.simple(ctx.seed, 6), folders=("INBOX",))
    settings = ctx.dir / "settings.json"
    app.click("settings")
    app.wait(lambda state: state.one("dialog") == "Settings", "the settings screen")
    app.choose("setting:How often", 1)
    app.wait(lambda state: '"auto_sync_minutes": 15' in settings.read_text(encoding="utf-8"),
             "the interval to be remembered")
    close_screen(app)
    fill(box, corpus.simple(ctx.seed + 1, 3))
    before = app.state().one("status")
    # Another writer, as far as the lock can tell.
    with open(archive.path / "archive.lock", "r+b") as lock:
        msvcrt.locking(lock.fileno(), msvcrt.LK_NBLCK, 1)
        text = settings.read_text(encoding="utf-8")
        settings.write_text(text.replace('"auto_sync_minutes": 15', '"auto_sync_minutes": 1'), encoding="utf-8")
        deadline = time.monotonic() + 100
        while time.monotonic() < deadline:
            state = app.state()
            if state.one("status") != before or state.said("problem") or state.one("working") == "yes":
                break
            time.sleep(1)
        ctx.check(state.one("status") == before and not state.said("problem"),
                  "while another process writes, the clock's sync says nothing", state.one("status"))
        ctx.equal(len(archive.hashes()), 6, "and fetches nothing")
        lock.seek(0)
        msvcrt.locking(lock.fileno(), msvcrt.LK_UNLCK, 1)
    app.wait(lambda state: len(archive.hashes()) == 9 and state.one("working") == "no",
             "the sync once the archive is free", 100)
    mirror(ctx, archive, account, box)


@window_scenario
def window_two_windows_on_one_archive(ctx: Context):
    """The app started twice on one archive: both windows read, one writes
    at a time and the other says so, and what one changes the other shows
    without being asked."""
    user, box, archive, account, first = ready(ctx)
    second = Window(ctx, archive.path)
    count = len(archive.hashes())
    for app in (first, second):
        state = app.wait(lambda state: state.one("messages") == str(count), "the archive in both windows")
    reading = first.state().rows("row")[0]
    first.click(f"row:{reading[0]}")
    opened = first.wait(lambda state: state.said("open"), "a message open in the first window").one("open")

    # The second window deletes a message, which rewrites a pack file the
    # first has been reading from.
    victim = second.state().rows("row")[3]
    menu(second, victim[0], 3)
    second.wait(lambda state: state.said("question"), "the question before deleting")
    second.click("question-yes")
    second.wait(lambda state: state.one("messages") == str(count - 1) and state.one("working") == "no",
                "the list without the message", 30)
    ctx.check(not second.state().said("problem"), "deleting beside another window works",
              second.state().said("problem"))
    ctx.equal(len(archive.hashes()), count - 1, "the archive has one message fewer")
    state = first.wait(lambda state: state.one("messages") == str(count - 1),
                       "the first window to show that the message is gone", 20)
    ctx.check(all(row[2] != victim[2] for row in state.rows("row")), "the first window no longer lists it")
    ctx.equal(state.one("open") if state.said("open") else "", opened,
              "the message being read there stays open through the change")

    # The message the first window is reading is deleted in the second.
    row = next(row for row in second.state().rows("row") if row[2] == reading[2])
    menu(second, row[0], 3)
    second.wait(lambda state: state.said("question"), "the question before deleting")
    second.click("question-yes")
    second.wait(lambda state: state.one("messages") == str(count - 2) and state.one("working") == "no",
                "the list without that message", 30)
    state = first.wait(lambda state: state.one("messages") == str(count - 2) and not state.said("open"),
                       "the first window to put the deleted message away", 20)
    count -= 2
    first.click(f"row:{first.state().rows('row')[1][0]}")
    state = first.wait(lambda state: state.said("open"), "another message opened in the first window")
    ctx.check(not state.said("problem"), "and still reads mail after the pack was rewritten", state.said("problem"))

    # New mail: one window syncs, both show it.
    fill(box, corpus.simple(ctx.seed + 5, 6))
    sync(first, ctx, "from the first window")
    first.wait(lambda state: state.one("messages") == str(count + 6), "the new mail in the window that synced")
    second.wait(lambda state: state.one("messages") == str(count + 6), "the new mail in the other window", 20)

    # Both at once: whichever comes second is told, and nothing is harmed.
    fill(box, corpus.simple(ctx.seed + 6, 30))
    second.click("sync")
    first.click("sync")
    states = [idle(app, "both syncs to end", 120) for app in (first, second)]
    told = [state.one("status") for state in states if "in use" in state.one("status")]
    ctx.check(len(told) <= 1, "at most one of them found the archive in use", [s.one("status") for s in states])
    ctx.check(all(not state.said("problem") or "in use" in state.one("status") for state in states),
              "and neither reports anything else", [state.said("problem") for state in states])
    for app, state in zip((first, second), states):
        if "sync" in state.said("over"):
            app.click("sync-hide")
    sync(first, ctx, "after both")
    mirror(ctx, archive, account, box, "after two windows worked on it")
    second.wait(lambda state: state.one("messages") == str(count + 36), "all of it in the other window", 20)
    sound(ctx, archive)


@window_scenario
def window_without_a_web_view(ctx: Context):
    """A computer without WebView2: the app starts, messages are read in a
    simple form and the window says why, nothing is fetched from the
    internet, and everything else works."""
    pictures = Pictures(ctx)
    user = ctx.user()
    box = ctx.mailbox(user)
    token = f"zq{ctx.seed}hostile"
    mails = [hostile(token, pictures.base), *corpus.build(ctx.seed, 8, ["rich", "plain", "unicode_filename"])]
    fill(box, mails)
    archive = ctx.archive()
    account = archive.add_account(user, "Ured")
    archive.take_all(account)
    archive.sync()
    # Where Windows is told to look for the component, there is none.
    ctx.env["WEBVIEW2_BROWSER_EXECUTABLE_FOLDER"] = str(ctx.dir / "no-webview2-here")
    try:
        app = Window(ctx, archive.path)
    finally:
        del ctx.env["WEBVIEW2_BROWSER_EXECUTABLE_FOLDER"]
    state = app.wait(lambda state: state.one("messages") == str(len(mails)), "the archive in the window")
    rows = state.rows("row")
    told = 0
    for row in rows:
        app.click(f"row:{row[0]}")
        state = app.wait(lambda state: state.said("open") and state.one("open") == row[2], f"message {row[2]}")
        ctx.equal(state.one("message-view"), "simple", f"{row[2]!r} is drawn without the web view")
        ctx.check(not state.said("page"), "and no page is handed to a web view")
        told += state.has("simple-view")
    # The hostile message and the three "rich" ones have HTML; the rest is text.
    ctx.equal(told, 4, "every message with HTML says why it looks plainer, and no other")
    time.sleep(2)
    ctx.equal(pictures.hits, [], "reading every message asked the internet for nothing")
    state = open_by_subject(app, token)
    ctx.check(state.has("simple-view") and state.has("remote-images"),
              "the hostile message is read in the simple form, with its pictures on offer")
    app.click("remote-images")
    app.wait(lambda state: pictures.hits, "the pictures, fetched when asked for", 30)
    ctx.equal(app.state().one("message-view"), "simple", "and shown in the simple form too")
    log = (ctx.dir / "logs" / "imapbro.log").read_text(encoding="utf-8")
    ctx.check("ERROR  web view:" in log, "the log says that the web view could not be made", log[-300:])
    # The rest of the app does not care.
    app.fill("search", mails[1].token)
    app.key("enter")
    app.wait(lambda state: state.one("messages") == "1", "a search")
    app.fill("search", "")
    app.key("enter")
    fill(box, corpus.simple(ctx.seed + 3, 4))
    sync(app, ctx)
    mirror(ctx, archive, account, box)
    ctx.check("panicked" not in app.stderr(), "nothing fell over", app.stderr()[-300:])


@window_scenario
def window_the_disk_fills_up(ctx: Context):
    """The disk fills up while the app syncs: the window says so in plain
    words, goes on showing what it has, and nothing archived is harmed."""
    server = made_up(ctx)
    server.add("INBOX")
    for mail in corpus.simple(ctx.seed, 12):
        server.put("INBOX", mail.raw)
    archive = ctx.archive()
    account = account_on(ctx, archive, server)
    archive.sync()
    for mail in corpus.simple(ctx.seed + 1, 40):
        server.put("INBOX", mail.raw)
    with full_disk(ctx, packs=1500):
        app = Window(ctx, archive.path)
    state = sync(app, ctx)
    ctx.check("disk with the archive is full" in state.one("status"), "the window says that the disk is full",
              state.one("status"))
    ctx.equal(state.one("messages"), "12", "and goes on showing what was archived before")
    log = (ctx.dir / "logs" / "imapbro.log").read_text(encoding="utf-8")
    ctx.check("ERROR  sync:" in log and "000001.pack" in log, "what the system said is in the log", log[-400:])
    app.fill("search", "from:nitko")
    app.key("enter")
    app.wait(lambda state: state.one("messages") == "0", "a search after the failed sync")
    app.close()
    sound(ctx, archive, "after the disk filled up under the app")
    archive.sync()
    mirror(ctx, archive, account, server, "with room again")


def two_slow_mailboxes(ctx: Context, count: int):
    """A slow server with `count` messages and a second with a few, both
    accounts of one archive: a sync long enough to be paused in."""
    server = made_up(ctx, "slow")
    server.add("INBOX")
    for mail in corpus.simple(ctx.seed, count):
        server.put("INBOX", mail.raw)
    second = made_up(ctx)
    second.add("INBOX")
    for mail in corpus.simple(ctx.seed + 1, 4):
        second.put("INBOX", mail.raw)
    archive = ctx.archive()
    account = account_on(ctx, archive, server)
    other = account_on(ctx, archive, second, user="iva@example.com", name="Drugi")
    return server, second, archive, account, other


def paused_rows(state) -> list[str]:
    return [row for row in state.said("sync-row") if "|Paused|" in row]


@window_scenario
def window_a_sync_is_paused(ctx: Context):
    """A sync is paused from the band and resumed: what was fetched stays,
    nothing is fetched twice, and the rest arrives."""
    server, second, archive, account, other = two_slow_mailboxes(ctx, 150)
    app = Window(ctx, archive.path)
    app.click("sync")
    app.wait(lambda state: state.has("sync-minimize"), "the sync's screen")
    app.click("sync-minimize")
    app.wait(lambda state: state.has("job-pause") and " of 150" in state.one("status"), "the first folder under way",
             60)
    app.click("job-pause")
    state = idle(app, "the sync to pause", 60)
    ctx.check("paused" in state.one("status"), "the line says that the sync is paused", state.one("status"))
    ctx.check("sync" not in state.said("over"), "pausing opens no screen")
    ctx.check(len(paused_rows(state)) == 2, "the account it was on and the one still waiting are paused",
              state.said("sync-row"))
    held = len(archive.hashes())
    ctx.check(0 < held < 150, "it stopped part of the way, and what it fetched is kept", held)
    ctx.check(state.has("job-resume"), "the line offers to go on")
    sound(ctx, archive)

    # From the screen this time.
    app.click("job-line")
    state = app.wait(lambda state: "sync" in state.said("over"), "the screen of the paused sync")
    ctx.check(state.has("sync-resume") and not state.has("sync-pause"), "the screen offers to go on")
    server.forget()
    app.click("sync-resume")
    state = app.wait(lambda state: state.one("working") == "yes", "the sync going on")
    ctx.check("sync" in state.said("over"), "resumed from the screen, the screen stays")
    ctx.check(state.has("sync-pause"), "and a running sync can be paused there too")
    state = idle(app, "the sync to end", 120)
    ctx.check(not paused_rows(state), "nothing is paused any more", state.said("sync-row"))
    ctx.check(not state.has("job-resume") and not state.has("sync-resume"), "and nothing is left to resume")
    app.click("sync-hide")
    ctx.equal(archive.last_run(account).get("fetched"), 150 - held,
              "going on fetches only what was not fetched before")
    mirror(ctx, archive, account, server, "the paused account")
    mirror(ctx, archive, other, second, "the account that waited")

    # Paused from the screen; the sync button starts afresh and clears it.
    for mail in corpus.simple(ctx.seed + 2, 120):
        server.put("INBOX", mail.raw)
    app.click("sync")
    app.wait(lambda state: state.has("sync-pause") and " of 120" in state.one("status"), "a second sync under way",
             60)
    app.click("sync-pause")
    state = idle(app, "the sync to pause from the screen", 60)
    ctx.check(state.has("sync-resume") and paused_rows(state), "paused from the screen", state.said("sync-row"))
    app.click("sync-hide")
    app.click("sync")
    app.wait(lambda state: state.one("working") == "yes", "a sync started by hand")
    state = idle(app, "that sync to end", 120)
    counts = [count.split("|")[1] for count in state.said("sync-count")]
    ctx.equal(counts, ["270", "4"], "when it has ended each account says how many messages it went through")
    app.click("sync-hide")
    ctx.check(not state.has("job-resume") and not paused_rows(state), "a sync started by hand is the paused one "
              "going on: nothing stays paused", state.said("sync-row"))
    mirror(ctx, archive, account, server, "after all of it")
    sound(ctx, archive)


@slow_window_scenario
def window_a_paused_sync_waits(ctx: Context):
    """A paused sync is not started again by the clock."""
    server, second, archive, account, other = two_slow_mailboxes(ctx, 150)
    app = Window(ctx, archive.path)
    settings = ctx.dir / "settings.json"
    app.click("settings")
    app.wait(lambda state: state.one("dialog") == "Settings", "the settings screen")
    app.choose("setting:How often", 1)
    app.wait(lambda state: '"auto_sync_minutes": 15' in settings.read_text(encoding="utf-8"),
             "the interval to be remembered")
    close_screen(app)
    app.click("sync")
    app.wait(lambda state: state.has("sync-minimize"), "the sync's screen")
    app.click("sync-minimize")
    app.wait(lambda state: state.has("job-pause") and " of 150" in state.one("status"), "the first folder under way",
             60)
    app.click("job-pause")
    idle(app, "the sync to pause", 60)
    held = len(archive.hashes())
    text = settings.read_text(encoding="utf-8")
    settings.write_text(text.replace('"auto_sync_minutes": 15', '"auto_sync_minutes": 1'), encoding="utf-8")
    server.forget()
    time.sleep(100)
    state = app.state()
    ctx.check(state.one("working") == "no" and not server.commands, "the clock leaves a paused sync alone",
              server.commands[:3])
    ctx.equal(len(archive.hashes()), held, "nothing more was fetched")
    app.click("job-resume")
    app.wait(lambda state: state.one("working") == "yes", "the sync going on")
    idle(app, "the sync to end", 120)
    mirror(ctx, archive, account, server)


@window_scenario
def window_work_is_shown(ctx: Context):
    """While a sync runs the bar at the bottom says so and brings the
    progress back when clicked; afterwards it is gone."""
    server = made_up(ctx, "slow")
    server.add("INBOX")
    for mail in corpus.simple(ctx.seed, 60):
        server.put("INBOX", mail.raw)
    archive = ctx.archive()
    account = account_on(ctx, archive, server)
    app = Window(ctx, archive.path)
    ctx.check(not app.state().has("job-bar"), "nothing runs, no band")
    app.click("sync")
    state = app.wait(lambda state: state.one("working") == "yes" and state.has("sync-minimize"), "the sync's screen")
    ctx.check("sync" in state.said("over"), "a sync started by hand shows its progress")
    state = app.wait(lambda state: any(count.endswith("|60|60") for count in state.said("sync-count")),
                     "the numbers of the folder", 30)
    ctx.check(True, "the screen says how many messages the folder holds and how many of them are new",
              state.said("sync-count"))
    app.click("sync-minimize")
    state = app.wait(lambda state: "sync" not in state.said("over"), "the screen put away")
    ctx.check(state.one("working") == "yes" and state.has("job-bar"), "minimized, the sync goes on behind the band")
    # Mail is read while it runs.
    app.wait(lambda state: state.rows("tree"), "the folder column")
    app.fill("search", "from:nitko")
    app.key("enter")
    state = app.wait(lambda state: state.one("search") == "from:nitko", "a search during the sync")
    ctx.equal(state.one("working"), "yes", "a search is answered while the sync runs")
    app.fill("search", "")
    app.key("enter")
    app.click("job-bar")
    state = app.wait(lambda state: "sync" in state.said("over"), "the progress screen")
    ctx.equal(state.one("working"), "yes", "a click on the band shows the progress while the sync runs")
    app.click("dialog-close")
    app.wait(lambda state: "sync" not in state.said("over"), "the screen put away")
    state = idle(app, "the sync to end", 180)
    ctx.check(not state.has("job-bar"), "the band goes when the work is done")
    ctx.check("sync" not in state.said("over"), "and the end opens no screen either")
    app.click("job-line")
    state = app.wait(lambda state: "sync" in state.said("over"), "the results of the sync")
    ctx.check(any("Done" in row for row in state.said("sync-row")), "the line that says how it ended leads to "
              "each account's result", state.said("sync-row"))
    app.click("sync-hide")
    mirror(ctx, archive, account, server)


@window_scenario
def window_microsoft_is_for_later(ctx: Context):
    """A mailbox at Microsoft is not tried: the form says it is for a later
    version, and so does the command line."""
    archive = ctx.archive()
    app = Window(ctx, archive.path)
    app.click("accounts")
    app.wait(lambda state: state.has("field:E-mail address"), "the form")
    for address, host in [("netko@outlook.com", None), ("ana@tvrtka.example", "outlook.office365.com")]:
        app.fill("field:E-mail address", address)
        if host:
            app.fill("field:IMAP server", host)
        state = app.wait(lambda state: any("Microsoft 365" in hint for hint in state.said("hint")),
                         f"a word about Microsoft for {address}")
        app.fill("field:Password", "bilo-sto", secret=True)
        app.click("account-check")
        state = app.wait(lambda state: state.said("accounts-problem"), "the refusal")
        ctx.check("later version" in state.one("accounts-problem"), f"{address}: the form says it is for later",
                  state.one("accounts-problem"))
        ctx.check(not state.has("account-add"), f"{address}: and goes no further")
    with archive.db() as db:
        ctx.equal(db.execute("SELECT COUNT(*) FROM accounts").fetchone()[0], 0, "nothing is added")
    app.fill("field:E-mail address", "ana@tvrtka.example")
    app.fill("field:IMAP server", "mail.tvrtka.example")
    time.sleep(0.4)
    ctx.check(not any("Microsoft 365" in hint for hint in app.state().said("hint")),
              "another server is not taken for Microsoft's")
    ran = archive.run("account", "add", archive.path, "--name", "Posao", "--host", "outlook.office365.com",
                      "--username", "ana@tvrtka.example", ok=False)
    ctx.check("cannot be added yet" in ran.text, "the command line says the same", ran.text[-300:])


@window_scenario
def window_gmail_with_an_app_password(ctx: Context):
    """Without a registration with Google the form asks a Gmail mailbox for
    an app password, says how to get one, and the account works."""
    server, mails = gmail(ctx)
    ctx.env["IMAPBRO_TEST_GMAIL"] = f"127.0.0.1:{server.port}"
    address = f"sc-app-password-{ctx._stamp}-{ctx.seed}@gmail.com"
    ctx.credentials.add(f"{address}@imap.gmail.com:993")
    archive = ctx.archive()
    archive.program = HOOKED
    app = Window(ctx, archive.path)
    app.click("accounts")
    app.wait(lambda state: state.has("field:E-mail address"), "the form")
    app.fill("field:E-mail address", address)
    state = app.wait(lambda state: any("app password" in hint for hint in state.said("hint")),
                     "a word about app passwords")
    ctx.check(not state.said("sign-in-method") and state.has("field:Password"),
              "with no registration there is no sign-in on Google's page, only the password field")
    app.fill("field:Account name", "Gmail")
    app.fill("field:Password", "abcd efgh ijkl mnop", secret=True)
    app.click("account-check")
    state = app.wait(lambda state: (state.has("account-add") and state.said("account-folder"))
                     or state.said("accounts-problem"), "the folders to choose", 30)
    if not ctx.check(state.has("account-add"), "the login with an app password works", state.said("accounts-problem")):
        return
    ticks = {row[1]: row[2] for row in state.rows("account-folder")}
    ctx.equal((ticks.get("All Mail"), ticks.get("Starred"), ticks.get("Spam")), ("ticked", "", ""),
              "the folders are offered as for any Gmail account")
    app.click("account-add")
    app.wait(lambda state: "accounts" not in state.said("over") and "Account added" in state.one("status"),
             "the account to be added", 30)
    with archive.db() as db:
        ctx.equal([tuple(row) for row in db.execute("SELECT host, port, username, auth FROM accounts")],
                  [("imap.gmail.com", 993, address, "password")], "the account is Gmail's, with a password")
    sync(app, ctx)
    mirror(ctx, archive, 1, server)
    ctx.check(bool(server.sent("LOGIN")) and not server.logins, "it logs in with the password")


@window_scenario
def window_goes_to_the_notification_area(ctx: Context):
    """With the switch on the app keeps an icon in the notification area and
    a minimized window leaves the taskbar. The app goes on meanwhile: the
    icon's menu starts a sync, a click on the icon brings the window back,
    and the menu closes the app. Without the switch there is no icon and a
    minimized window is on the taskbar, as ever."""
    user, box, archive, account, app = ready(ctx, mails=corpus.simple(ctx.seed, 6), folders=("INBOX",))
    settings = ctx.dir / "settings.json"
    desktop = app.desktop()

    def held() -> bool:
        return len(archive.hashes()) == sum(len(messages) for messages in box.snapshot().values())

    def put_away(what: str) -> None:
        desktop.minimize()
        desktop.wait(lambda: desktop.minimized() and not desktop.shown(), what)

    ctx.check(not app.call("window")["tray"] and not desktop.icons(), "no icon unless it was asked for",
              desktop.icons())
    desktop.minimize()
    desktop.wait(desktop.minimized, "the window minimized")
    time.sleep(1.5)
    ctx.check(desktop.shown(), "without the switch a minimized window stays on the taskbar")
    desktop.restore()
    desktop.wait(lambda: not desktop.minimized(), "the window back from the taskbar")

    app.click("settings")
    app.wait(lambda state: state.one("dialog") == "Settings", "the settings screen")
    app.click("setting:Minimize to the notification area")
    app.wait(lambda state: '"minimize_to_tray": true' in settings.read_text(encoding="utf-8"),
             "the switch to be remembered")
    desktop.wait(lambda: len(desktop.icons()) == 1 and app.call("window")["tray"], "the icon")
    desktop.wait(lambda: desktop.icon_place() is not None, "the icon in the notification area itself")
    close_screen(app)

    # Away, and at work there: the menu's "Archive mail".
    put_away("the minimized window to leave the taskbar")
    fill(box, corpus.simple(ctx.seed + 1, 5))
    ctx.check(not held(), "there is new mail to fetch")
    app.call("tray", ask="archive")
    desktop.wait(held, "the mail the icon's menu asked for", 60)
    ctx.check(not desktop.shown() and app.alive(), "the window stays away while the app archives")

    # Back by a click on the icon, where and as it was.
    desktop.click_icon()
    desktop.wait(lambda: desktop.shown() and not desktop.minimized(), "the window back after a click on the icon")
    state = app.wait(lambda state: state.one("working") == "no" and int(state.one("messages")) == len(archive.hashes()),
                     "the list with the new mail", 30)
    ctx.check("sync" not in state.said("over"), "a sync from the icon shows no screen")
    ctx.check(not state.said("problem"), "and reports no problem", state.said("problem"))
    mirror(ctx, archive, account, box, "after a sync from the icon")

    # With a screen open no sync starts from the icon: the window comes up
    # instead, to show what is in the way.
    app.click("settings")
    app.wait(lambda state: state.one("dialog") == "Settings", "the settings screen")
    put_away("the window away with a screen open")
    fill(box, corpus.simple(ctx.seed + 2, 2))
    app.call("tray", ask="archive")
    desktop.wait(lambda: desktop.shown() and not desktop.minimized(), "the window, brought up by what is in the way")
    time.sleep(3)
    ctx.check(not held() and app.state().one("working") == "no", "no sync starts while a screen is open")
    ctx.check(app.state().one("dialog") == "Settings", "and the screen is as it was")

    # The switch off: the icon goes, and minimizing is what it was.
    app.click("setting:Minimize to the notification area")
    app.wait(lambda state: '"minimize_to_tray": false' in settings.read_text(encoding="utf-8"),
             "the switch off to be remembered")
    desktop.wait(lambda: not desktop.icons() and not app.call("window")["tray"], "the icon to go")
    desktop.minimize()
    desktop.wait(desktop.minimized, "the window minimized")
    time.sleep(1.5)
    ctx.check(desktop.shown(), "with the switch off again a minimized window stays on the taskbar")
    desktop.restore()
    desktop.wait(lambda: not desktop.minimized(), "the window back from the taskbar")

    # On again, away, and closed from the menu.
    app.click("setting:Minimize to the notification area")
    desktop.wait(lambda: len(desktop.icons()) == 1, "the icon again")
    close_screen(app)
    put_away("the window away for the last time")
    app.call("tray", ask="show")
    desktop.wait(lambda: desktop.shown() and not desktop.minimized(), "the window back from the menu")
    ctx.check(not desktop.maximized(), "the window fills no screen yet")
    desktop.maximize()
    desktop.wait(desktop.maximized, "the window filling the screen")
    put_away("the window away once more")
    app.call("tray", ask="quit")
    try:
        code = app.process.wait(15)
    except Exception:
        code = None
    ctx.equal(code, 0, "the menu closes the app")
    place = json.loads(settings.read_text(encoding="utf-8")).get("window") or {}
    ctx.check(place.get("width", 0) >= 600 and place.get("height", 0) >= 400
              and place.get("x", -32000) > -10000 and place.get("y", -32000) > -10000,
              "the window's place is remembered as it was on the screen, not as minimized", place)
    ctx.check(place.get("maximized"), "and that it filled the screen", place)
    archive.sync()
    mirror(ctx, archive, account, box, "after the app was closed from the icon")
    sound(ctx, archive)


@window_scenario
def window_a_second_start_brings_the_first_back(ctx: Context):
    """The app started again with nothing on its command line, as from the
    Start menu, opens no second window: the first comes up, from the taskbar
    or from the notification area, and the second start ends. A start that
    names an archive still gets a window of its own, and a start after the
    app was killed is the first again."""
    user, box, archive, account, app = ready(ctx, mails=corpus.simple(ctx.seed, 4), folders=("INBOX",))
    settings = ctx.dir / "settings.json"
    running = ctx.dir / "running.json"
    log = ctx.dir / "logs" / "imapbro.log"
    desktop = app.desktop()

    def answers() -> int:
        return json.loads(running.read_text(encoding="utf-8"))["pid"]

    def again(what: str) -> None:
        ctx.log(f"$ {APP}   (a second start)")
        second = subprocess.Popen([str(APP)], env=dict(ctx.env, IMAPBRO_LANG="en"),
                                  stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            code = second.wait(15)
        except subprocess.TimeoutExpired:
            second.kill()
            code = None
        ctx.equal(code, 0, f"the second start ends by itself ({what})")
        desktop.wait(lambda: desktop.shown() and not desktop.minimized(), f"the first window back ({what})")
        ctx.check(app.alive() and app.state().one("screen") == "archive", f"and it is the window it was ({what})")

    ctx.equal(answers(), app.process.pid, "the app says where it can be asked")
    desktop.minimize()
    desktop.wait(desktop.minimized, "the window minimized")
    again("from the taskbar")

    app.click("settings")
    app.click("setting:Minimize to the notification area")
    desktop.wait(lambda: len(desktop.icons()) == 1, "the icon")
    close_screen(app)
    desktop.minimize()
    desktop.wait(lambda: desktop.minimized() and not desktop.shown(), "the window away in the notification area")
    again("from the notification area")
    ctx.equal(len(desktop.icons()), 1, "there is still one icon")
    ctx.equal(log.read_text(encoding="utf-8").count("app: started"), 1,
              "the starts that only brought the window back are not in the log")

    # Naming an archive is asking for a window.
    other = Window(ctx, archive.path)
    other.wait(lambda state: state.one("screen") == "archive", "a window of its own for a start that names an archive")
    ctx.check(app.alive(), "beside the first")
    ctx.equal(answers(), app.process.pid, "and the first stays the one that answers")
    other.close()
    desktop.minimize()
    desktop.wait(lambda: desktop.minimized() and not desktop.shown(), "the first window away again")
    again("after another window came and went")

    # Killed, the app leaves its note behind; nobody answers there.
    app.close()
    ctx.check(running.exists(), "a killed app leaves its note")
    alone = Window(ctx)
    alone.wait(lambda state: state.one("screen") == "archive", "a start after the app was killed opens the archive")
    ctx.equal(answers(), alone.process.pid, "and is the one that answers now")
    ctx.check('"minimize_to_tray": true' in settings.read_text(encoding="utf-8"), "with the settings as they were")


@window_scenario
def window_starts_with_windows(ctx: Context):
    """A switch makes Windows start the app when the user signs in, by a
    value in the user's part of the registry. Started that way the app
    opens no window if it keeps an icon in the notification area: it is
    there, archives when asked, and a click on the icon shows the window
    where it was last. Without the icon it opens its window as ever."""
    import winreg

    # A key of the scenario's own, so that this computer never starts a
    # test build; the app writes there because it is told to.
    key = rf"Software\ImapBro-scenarios\{ctx.dir.name}"
    ctx.env["IMAPBRO_TEST_AUTOSTART"] = key

    def forget() -> None:
        # The scenario's key, and the one above it once it is empty.
        for name in (key, key.rsplit("\\", 1)[0]):
            try:
                winreg.DeleteKey(winreg.HKEY_CURRENT_USER, name)
            except OSError:
                pass

    ctx.closing.append(forget)

    def command() -> str | None:
        try:
            with winreg.OpenKey(winreg.HKEY_CURRENT_USER, key) as opened:
                return winreg.QueryValueEx(opened, "ImapBro")[0]
        except OSError:
            return None

    def wait_for(held, what: str) -> None:
        deadline = time.monotonic() + 10
        while not held():
            if time.monotonic() > deadline:
                raise Failed(f"the registry never said: {what}")
            time.sleep(0.1)

    def closed_from_the_icon(window: Window, what: str) -> None:
        window.call("tray", ask="quit")
        try:
            code = window.process.wait(15)
        except subprocess.TimeoutExpired:
            code = None
        ctx.equal(code, 0, f"the app closes from the icon's menu ({what})")

    def start_switch(window: Window) -> None:
        # The switch is the last thing on the screen, below its edge.
        window.wait(lambda state: state.one("dialog") == "Settings", "the settings screen")
        window.wheel("setting:Time zone", -40)
        time.sleep(0.3)
        window.click("setting:Start with Windows")

    user, box, archive, account, app = ready(ctx, mails=corpus.simple(ctx.seed, 4), folders=("INBOX",))
    settings = ctx.dir / "settings.json"
    wanted = f'"{APP}" --background'

    def held() -> bool:
        return len(archive.hashes()) == sum(len(messages) for messages in box.snapshot().values())

    ctx.check(command() is None, "nothing starts the app with Windows unless it was asked for", command())
    app.click("settings")
    start_switch(app)
    wait_for(lambda: command() is not None, "the app starts with Windows")
    ctx.equal(command().lower(), wanted.lower(), "Windows is to run this program, with the word that says who started it")
    start_switch(app)
    wait_for(lambda: command() is None, "the app no longer starts with Windows")
    start_switch(app)
    wait_for(lambda: command() is not None, "the app starts with Windows again")
    close_screen(app)
    app.close()

    # As Windows starts it, with no icon wanted: the window, as ever.
    plain = Window(ctx, None, "--background")
    desktop = plain.desktop()
    ctx.check(desktop.shown() and not desktop.minimized() and plain.state().one("screen") == "archive",
              "without the icon a start by Windows opens the window")
    plain.click("settings")
    plain.click("setting:Minimize to the notification area")
    desktop.wait(lambda: len(desktop.icons()) == 1, "the icon")
    close_screen(plain)
    desktop.minimize()
    desktop.wait(lambda: desktop.minimized() and not desktop.shown(), "the window away")
    # Started by Windows once more while it runs: nothing happens.
    second = subprocess.Popen([str(APP), "--background"], env=dict(ctx.env, IMAPBRO_LANG="en"),
                              stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        code = second.wait(15)
    except subprocess.TimeoutExpired:
        second.kill()
        code = None
    ctx.equal(code, 0, "a second start by Windows ends by itself")
    time.sleep(1)
    ctx.check(not desktop.shown() and len(desktop.icons()) == 1, "and brings no window up")
    closed_from_the_icon(plain, "put away")

    # Where the window was last; a start that shows no window must not
    # lose it.
    place = {"x": 120.0, "y": 90.0, "width": 900.0, "height": 640.0, "maximized": False}
    kept = json.loads(settings.read_text(encoding="utf-8"))
    kept["window"] = place
    settings.write_text(json.dumps(kept), encoding="utf-8")

    # As Windows starts it, with the icon: no window at all.
    unseen = Window(ctx, None, "--background", unseen=True)
    desktop = unseen.desktop()
    desktop.wait(lambda: len(desktop.icons()) == 1 and desktop.icon_place() is not None, "the icon of the unseen app")
    time.sleep(1.5)
    ctx.check(not desktop.shown() and not desktop.minimized(), "no window on the screen or on the taskbar")
    fill(box, corpus.simple(ctx.seed + 1, 3))
    unseen.call("tray", ask="archive")
    desktop.wait(held, "the mail the icon's menu asked for", 60)
    ctx.check(not desktop.shown(), "the app archives without ever showing its window")
    closed_from_the_icon(unseen, "never shown")
    ctx.equal(json.loads(settings.read_text(encoding="utf-8")).get("window"), place,
              "the place of the window is as it was")

    unseen = Window(ctx, None, "--background", unseen=True)
    desktop = unseen.desktop()
    desktop.wait(lambda: len(desktop.icons()) == 1 and desktop.icon_place() is not None, "the icon once more")
    desktop.click_icon()
    desktop.wait(lambda: desktop.shown() and not desktop.minimized(), "the window after a click on the icon")
    state = unseen.wait(lambda state: state.one("screen") == "archive"
                        and int(state.one("messages")) == len(archive.hashes()), "the archive in the window")
    width, height = state.raw["size"]
    ctx.check(abs(width - place["width"]) <= 24 and abs(height - place["height"]) <= 24,
              "the window is the size it was last", state.raw["size"])
    ctx.check(not desktop.maximized(), "and fills no screen")
    mirror(ctx, archive, account, box, "after the starts by Windows")
    unseen.click("settings")
    start_switch(unseen)
    wait_for(lambda: command() is None, "the switch off takes the value away")


@window_scenario
def window_a_restore_is_stopped(ctx: Context):
    """A restore under way shows how far it is and can be stopped: what was
    sent stays, nothing is sent after the stop, and a second restore brings
    the rest, each message once."""
    server = made_up(ctx, "slow")
    server.add("INBOX")
    for mail in corpus.simple(ctx.seed, 120):
        server.put("INBOX", mail.raw)
    archive = ctx.archive()
    account_on(ctx, archive, server)
    archive.sync()
    before = sorted(seen.hash for seen in server.snapshot()["INBOX"].values())
    for uid in list(server.snapshot()["INBOX"]):
        server.remove("INBOX", uid)

    def there() -> list[str]:
        return sorted(seen.hash for seen in server.snapshot()["INBOX"].values())

    app = Window(ctx, archive.path)
    app.click("restore")
    app.wait(lambda state: "restore" in state.said("over"), "the restore screen")
    app.click("plan")
    app.wait(lambda state: state.one("restore-working") == "no" and state.has("run"), "a plan to run", 60)
    app.click("run")

    def under_way(state) -> bool:
        said = state.said("restore-progress")
        return bool(said) and int(said[0].split("|")[0]) >= 5 and state.has("restore-stop")

    state = app.wait(under_way, "the restore under way, with its bar", 60)
    done, total = (int(part) for part in state.one("restore-progress").split("|"))
    ctx.equal(total, 120, "the bar counts towards every message of the plan")
    ctx.check(5 <= done < 120, "and says how many are there so far", done)
    ctx.check(not state.has("run") and not state.has("plan") and not state.has("close"),
              "while it runs the screen offers stopping and nothing else")
    app.click("restore-stop")
    state = app.wait(lambda state: state.one("restore-working") == "no", "the restore to stop", 60)
    stopped_at = there()
    ctx.check(0 < len(stopped_at) < 120, "the restore stopped part of the way", len(stopped_at))
    ctx.check("stopped" in state.one("restore-status") and f": {len(stopped_at)}." in state.one("restore-status"),
              "the screen says that it was stopped and how many messages are there", state.one("restore-status"))
    ctx.check(not state.said("restore-progress") and not state.has("restore-stop"), "the bar and the button are gone")
    time.sleep(1.5)
    ctx.equal(len(there()), len(stopped_at), "nothing is sent after the stop")

    app.click("plan")
    state = app.wait(lambda state: state.one("restore-working") == "no" and state.has("run"), "a second plan", 60)
    ctx.check(any(f"to_restore: {120 - len(stopped_at)}," in row and f"already_there: {len(stopped_at)} " in row
                  for row in state.said("restore-plan")),
              "the second plan finds what the first restore sent", state.said("restore-plan"))
    app.click("run")
    time.sleep(0.5)
    state = app.wait(lambda state: state.one("restore-working") == "no", "the rest to arrive", 120)
    ctx.check(not state.said("restore-problem"), "the restore reports no problem", state.said("restore-problem"))
    ctx.equal(there(), before, "every message is back, each once")
    app.close()
    sound(ctx, archive)

"""More scenarios through the app's window: what a message shows and what
it must not do, dates, a sync by the clock, and servers that are made up.
"""
from __future__ import annotations

import re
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
from cases_window import close_screen, idle, open_tree, ready, sync, tree_row
from kit import Context, mirror, sha256, sound
from window import Window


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

    # Where it is, and where it was.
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

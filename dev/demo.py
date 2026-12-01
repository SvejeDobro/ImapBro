"""Builds the demo archive: the mail of an invented design studio, in English,
for screenshots and for showing the app to someone.

    python -I -X utf8 dev/demo.py D:\\imapbro-demo            # mailboxes, archive, settings
    python -I -X utf8 dev/demo.py D:\\imapbro-demo --scale 0.3
    python -I -X utf8 dev/demo.py --forget                   # remove the demo passwords

Everything is made up: the studio, its people and clients, every address
(all under the reserved `.example` domain) and every message. The mailboxes
are on the Dovecot test container (`docker compose -f dev/docker-compose.yml
up -d`), the archive is made and synced by the `imapbro` command line, so it
is an archive like any other. The same seed gives the same mail.

What it leaves, on purpose, for a screenshot to show:
- three accounts with folders, three years of mail, attachments, HTML mail
  with pictures of its own and pictures on the internet;
- mail and a folder since deleted on the server, still in the archive;
- a new folder on the server waiting for the user's decision, and new mail
  that the next sync will fetch;
- an account of imported mail, with no server;
- a settings file with saved searches, so that the user's own settings are
  not touched: start the app with IMAPBRO_SETTINGS pointing at it.
"""
import argparse
import imaplib
import json
import os
import random
import shutil
import ssl
import struct
import subprocess
import sys
import zlib
from datetime import datetime, timedelta, timezone
from email.message import EmailMessage
from email.utils import format_datetime
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
HOST, PORT, PASSWORD = "127.0.0.1", 31993, "tajna123"
SERVICE = "ImapBro"
DOMAIN = "harborpine.example"

# ---- who is who ------------------------------------------------------------

EMMA = ("Emma Carter", f"emma.carter@{DOMAIN}")
DANIEL = ("Daniel Reyes", f"daniel.reyes@{DOMAIN}")
STUDIO = ("Harbor & Pine Studio", f"hello@{DOMAIN}")
PRIYA = ("Priya Nair", f"priya.nair@{DOMAIN}")
TOM = ("Tom Whitfield", f"tom.whitfield@{DOMAIN}")

CLIENTS = [
    # name, folder, contacts, projects
    ("Blue Heron Hotel", [("Marcus Lindqvist", "marcus@blueheronhotel.example"),
                          ("Ingrid Solberg", "ingrid.solberg@blueheronhotel.example")],
     ["Brand refresh", "Room directory booklet", "Spring campaign photos", "Website booking page"]),
    ("Marlow Bakery", [("Olivia Brandt", "olivia@marlowbakery.example")],
     ["Menu redesign", "Packaging for the winter range", "Shop window lettering"]),
    ("Juniper Books", [("Henry Okafor", "henry.okafor@juniperbooks.example"),
                       ("Mei Tanaka", "mei@juniperbooks.example")],
     ["Autumn catalogue", "Reading festival poster", "Loyalty card"]),
    ("Fernhill Dental", [("Dr. Laura Kim", "laura.kim@fernhilldental.example")],
     ["Waiting room signage", "Appointment reminder cards"]),
    ("Atlas Cycling", [("Sofia Marchetti", "sofia@atlascycling.example")],
     ["Team kit design", "Race day banners"]),
]

OPENERS = [
    "Thanks for sending this over so quickly.",
    "I went through everything with the team this morning.",
    "Just back from the meeting and wanted to write this down while it is fresh.",
    "Good news: the budget for this was approved yesterday.",
    "Sorry for the slow reply, it has been a busy week here.",
    "Following up on our call from Tuesday.",
    "We looked at the proofs over lunch and everyone had an opinion.",
]
MIDDLES = [
    "For {project}, the second option is the one we keep coming back to. The colours feel right and it works well at small sizes, which matters for us.",
    "Could you send {project} as a PDF as well? Our printer asks for one, and I would like to show it to the owners before Friday.",
    "The only thing I am not sure about is the typeface in the headings. It reads a little formal for us. Is there something warmer you would suggest?",
    "We would like to keep the timeline as agreed: first drafts next week, final files by the end of the month. Let me know if anything on our side is holding you up.",
    "I have attached the photos we talked about. They are straight from the camera, so please pick whichever work best for {project}.",
    "On pricing, the estimate is fine. Please send the invoice to accounts and copy me in, so I can make sure it is paid on time.",
    "A few small corrections: the opening hours changed in September, and the phone number on page two is the old one.",
    "Everyone here loved the direction. If we can make the logo a touch larger on the cover, I think we are done with {project}.",
    "Can we move Thursday's review to the afternoon? I have a delivery in the morning that I cannot miss.",
]
CLOSERS = [
    "Thanks again, and speak soon.",
    "Let me know what you think.",
    "Have a good weekend.",
    "Happy to jump on a call if that is easier.",
    "Many thanks for your patience with us.",
]
OWN_REPLIES = [
    "Thank you, that is very helpful. I will make those changes to {project} today and send a new version tomorrow morning.",
    "Understood. I have moved the review to Thursday afternoon and updated the invitation.",
    "Great to hear. I am attaching the revised files for {project}; the changes are marked on page one.",
    "Good question. I would suggest a rounder typeface for the headings and will send two examples so you can compare them side by side.",
    "Noted on the corrections, thank you for catching them. The print deadline is still comfortable.",
    "That works for us. I will send the invoice at the end of the month as usual.",
]
INTERNAL = [
    ("Studio lunch on Friday", "Booking a table for Friday at one. Reply by Wednesday if you are in, and tell me about any allergies."),
    ("Printer is fixed", "The technician replaced the drum this morning. Large format is working again; please run a test sheet before any client job."),
    ("Holiday calendar", "I have put next year's holidays into the shared calendar. Please add your own time off before the end of the month."),
    ("New fonts licensed", "We now have the full family licensed for desktop and web. The files are on the studio drive under Fonts / Licensed."),
    ("Timesheets", "A reminder that timesheets for last month are due on Monday. It takes five minutes and makes invoicing much easier."),
    ("Backup of the project drive", "The weekly backup finished without errors. Older projects from two years ago are now on the archive disk."),
    ("Office closed on Monday", "The building is doing electrical work on Monday, so we are all working from home. The phones are forwarded."),
]
NEWSLETTERS = [
    ("Design Dispatch", "news@designdispatch.example", "#1F6F5C",
     ["Five posters that changed how we see type", "Colour trends for the coming season",
      "A small studio's guide to pricing", "What makes a good wayfinding system",
      "Inside a letterpress workshop", "Ten free textures for your next project"]),
    ("Paper & Ink Weekly", "weekly@paperandink.example", "#8A3B2E",
     ["New uncoated stocks have arrived", "Foil, emboss and when to use neither",
      "The return of the risograph", "How to prepare files for print, without tears",
      "Samples of the month"]),
    ("The Small Business Letter", "letter@smallbusinessletter.example", "#2D4B8E",
     ["Getting invoices paid on time", "What to ask before signing a lease",
      "A plain guide to year-end accounts", "Hiring your first employee"]),
]
VENDORS = [
    ("Printworks Ltd", "accounts@printworks.example", "PW", ["Digital print, A3 posters", "Business cards, 500 pcs", "Booklets, saddle stitched", "Large format banner"]),
    ("Cloudledger", "billing@cloudledger.example", "CL", ["Accounting software, monthly plan"]),
    ("Northgate Office Supplies", "invoices@northgatesupplies.example", "NG", ["Paper and toner", "Desk lamp, two pieces", "Archive boxes"]),
    ("Fibreline Internet", "billing@fibreline.example", "FL", ["Business broadband, monthly"]),
]
CITIES = [("Lisbon", "LIS"), ("Copenhagen", "CPH"), ("Vienna", "VIE"), ("Dublin", "DUB"), ("Milan", "MXP")]
SHOP_ITEMS = [("City map print, A2", 38), ("Linen notebook", 14), ("Poster tube", 6),
              ("Letterpress card set", 22), ("Tote bag", 18), ("Enamel pin", 7)]
CUSTOMERS = [("Hannah Albright", "hannah.albright@mailbox.example"), ("Lucas Ferreira", "lucas.f@postfach.example"),
             ("Amara Singh", "amara.singh@mailbox.example"), ("Noah Petersen", "noah.petersen@inbox.example"),
             ("Chloe Dubois", "chloe.dubois@courrier.example"), ("Ethan Walsh", "ethan.walsh@inbox.example"),
             ("Zoe Nakamura", "zoe.n@mailbox.example"), ("Oscar Lindgren", "oscar.lindgren@postfach.example")]
SUPPORT = [
    ("Where is my order?", "I ordered a print two weeks ago and the tracking page has not changed since Monday. Could you check where it is?"),
    ("Do you ship to Norway?", "I would like to order two posters as a gift. Do you ship to Norway, and how long does it usually take?"),
    ("Wrong size delivered", "The notebook arrived today but it is the small one and I ordered the large. How do I exchange it?"),
    ("Question about custom prints", "Do you make custom maps? I am looking for a print of the town where we got married."),
    ("Invoice for my order", "Could you send me an invoice with our company details for the order I placed last week?"),
    ("Gift wrapping", "Is it possible to have the order gift wrapped and sent straight to my sister?"),
]

# ---- pieces of mail --------------------------------------------------------


def png(width, height, top, bottom, band=None):
    """A PNG that fades from one colour to another, with a band across it."""
    def chunk(kind, data):
        body = kind + data
        return struct.pack(">I", len(data)) + body + struct.pack(">I", zlib.crc32(body))
    rows = bytearray()
    for y in range(height):
        share = y / max(height - 1, 1)
        colour = bytes(round(a + (b - a) * share) for a, b in zip(top, bottom))
        if band and height * 0.42 <= y < height * 0.58:
            colour = bytes(band)
        rows += b"\x00" + colour * width
    return (b"\x89PNG\r\n\x1a\n"
            + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(bytes(rows), 9))
            + chunk(b"IEND", b""))


def pdf(title, lines):
    """A one-page PDF with a heading and lines of text, written by hand."""
    def escape(text):
        return text.replace("\\", "\\\\").replace("(", "\\(").replace(")", "\\)")
    stream = [f"BT /F1 20 Tf 60 770 Td ({escape(title)}) Tj ET"]
    for row, line in enumerate(lines):
        stream.append(f"BT /F1 11 Tf 60 {730 - row * 18} Td ({escape(line)}) Tj ET")
    content = "\n".join(stream).encode("latin-1", "replace")
    objects = [
        b"<< /Type /Catalog /Pages 2 0 R >>",
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Contents 4 0 R "
        b"/Resources << /Font << /F1 5 0 R >> >> >>",
        b"<< /Length " + str(len(content)).encode() + b" >>\nstream\n" + content + b"\nendstream",
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
    ]
    out = bytearray(b"%PDF-1.4\n")
    offsets = []
    for number, body in enumerate(objects, 1):
        offsets.append(len(out))
        out += f"{number} 0 obj\n".encode() + body + b"\nendobj\n"
    xref = len(out)
    out += f"xref\n0 {len(objects) + 1}\n0000000000 65535 f \n".encode()
    for offset in offsets:
        out += f"{offset:010d} 00000 n \n".encode()
    out += f"trailer\n<< /Size {len(objects) + 1} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n".encode()
    return bytes(out)


PICTURES = {}


def picture(name):
    """The few pictures the mail uses, each made once."""
    if name not in PICTURES:
        PICTURES[name] = {
            "banner-green": lambda: png(600, 140, (31, 111, 92), (18, 70, 58), (240, 200, 90)),
            "banner-red": lambda: png(600, 140, (138, 59, 46), (92, 36, 28), (245, 225, 200)),
            "banner-blue": lambda: png(600, 140, (45, 75, 142), (25, 45, 95), (230, 235, 245)),
            "moodboard": lambda: png(480, 320, (232, 214, 190), (120, 150, 160), (40, 70, 110)),
            "logo-draft": lambda: png(360, 240, (250, 250, 247), (225, 230, 235), (30, 60, 110)),
            "photo": lambda: png(520, 340, (120, 170, 210), (60, 90, 70), (245, 240, 220)),
            "mark": lambda: png(96, 96, (47, 95, 208), (30, 60, 140)),
        }[name]()
    return PICTURES[name]


def crlf(raw):
    return raw.replace(b"\r\n", b"\n").replace(b"\n", b"\r\n")


class Mail:
    """One message on its way to a folder."""

    def __init__(self, folder, when, raw, seen=True, flagged=False, answered=False):
        self.folder, self.when, self.raw = folder, when, raw
        self.flags = " ".join(flag for flag, on in (("\\Seen", seen), ("\\Flagged", flagged),
                                                    ("\\Answered", answered)) if on)


COUNTER = [0]


def message(sender, to, subject, when, text, html=None, attachments=(), related=(), reply_to=None, cc=None):
    COUNTER[0] += 1
    mail = EmailMessage()
    mail["From"] = f"{sender[0]} <{sender[1]}>"
    mail["To"] = f"{to[0]} <{to[1]}>"
    if cc:
        mail["Cc"] = ", ".join(f"{name} <{address}>" for name, address in cc)
    mail["Subject"] = subject
    mail["Date"] = format_datetime(when)
    identity = f"<demo.{COUNTER[0]}.{int(when.timestamp())}@{sender[1].split('@')[1]}>"
    mail["Message-ID"] = identity
    if reply_to:
        mail["In-Reply-To"] = reply_to
        mail["References"] = reply_to
    mail.set_content(text)
    if html:
        mail.add_alternative(html, subtype="html")
        for cid, data in related:
            mail.get_payload()[1].add_related(data, maintype="image", subtype="png", cid=f"<{cid}>")
    for name, kind, data in attachments:
        main, sub = kind.split("/")
        if main == "text":
            mail.add_attachment(data, subtype=sub, filename=name)
        else:
            mail.add_attachment(data, maintype=main, subtype=sub, filename=name)
    return identity, crlf(mail.as_bytes())


def letter(paragraphs, name, signature=None):
    """A message as a mail program writes one: text, and the same as HTML."""
    text = "\n\n".join(paragraphs) + f"\n\n{name}\n" + (signature or "")
    body = "".join(f"<p>{paragraph}</p>" for paragraph in paragraphs)
    sign = f'<p style="color:#555">{name}<br>{signature.replace(chr(10), "<br>")}</p>' if signature else f"<p>{name}</p>"
    html = ('<html><body style="font-family:Segoe UI,Arial,sans-serif;font-size:14px;color:#222;line-height:1.5">'
            f"{body}{sign}</body></html>")
    return text, html


def newsletter_html(title, colour, headline, items, banner):
    rows = "".join(
        f'<tr><td style="padding:14px 28px;border-bottom:1px solid #eee">'
        f'<div style="font-size:16px;font-weight:600;color:#222">{item}</div>'
        f'<div style="font-size:13px;color:#666;margin-top:4px">A short read for a quiet moment, with examples '
        f'from studios like yours.</div></td></tr>' for item in items)
    return f"""<html><body style="margin:0;background:#f3f1ec;font-family:Georgia,serif">
<table width="100%" cellpadding="0" cellspacing="0"><tr><td align="center" style="padding:24px 0">
<table width="600" cellpadding="0" cellspacing="0" style="background:#ffffff;border-radius:6px">
<tr><td style="background:{colour};color:#ffffff;padding:18px 28px;font-size:22px;letter-spacing:1px">{title}</td></tr>
<tr><td><img src="cid:{banner}" width="600" height="140" alt="" style="display:block"></td></tr>
<tr><td style="padding:24px 28px 8px;font-size:24px;color:#222">{headline}</td></tr>
<tr><td style="padding:0 28px 16px;font-family:Arial,sans-serif;font-size:14px;color:#444;line-height:1.6">
Hello Emma, here is what we have been reading, printing and arguing about this week.</td></tr>
{rows}
<tr><td align="center" style="padding:24px 28px">
<a href="https://{title.lower().replace(' ', '').replace('&', 'and')}.example/issue" style="background:{colour};color:#ffffff;
text-decoration:none;padding:12px 26px;border-radius:4px;font-family:Arial,sans-serif;font-size:14px">Read the full issue</a></td></tr>
<tr><td style="padding:0 28px 20px"><img src="https://images.{title.lower().replace(' ', '').replace('&', 'and')}.example/week.jpg"
width="544" alt="This week's picture" style="display:block;border-radius:4px"></td></tr>
<tr><td style="padding:16px 28px;font-family:Arial,sans-serif;font-size:11px;color:#999;border-top:1px solid #eee">
You receive this letter because you asked for it. Unsubscribe at any time.</td></tr>
</table></td></tr></table></body></html>"""


def table_html(heading, colour, intro, rows, total, footer):
    lines = "".join(
        f'<tr><td style="padding:10px 12px;border-bottom:1px solid #e6e6e6">{name}</td>'
        f'<td align="right" style="padding:10px 12px;border-bottom:1px solid #e6e6e6">{value}</td></tr>'
        for name, value in rows)
    return f"""<html><body style="margin:0;background:#f5f6f8;font-family:Segoe UI,Arial,sans-serif;color:#222">
<table width="100%" cellpadding="0" cellspacing="0"><tr><td align="center" style="padding:24px 0">
<table width="560" cellpadding="0" cellspacing="0" style="background:#ffffff;border:1px solid #e3e5e8;border-radius:6px">
<tr><td style="padding:22px 28px;border-bottom:3px solid {colour};font-size:20px;font-weight:600">{heading}</td></tr>
<tr><td style="padding:20px 28px 8px;font-size:14px;line-height:1.6">{intro}</td></tr>
<tr><td style="padding:8px 28px 4px"><table width="100%" cellpadding="0" cellspacing="0" style="font-size:14px">
{lines}
<tr><td style="padding:12px;font-weight:600">Total</td>
<td align="right" style="padding:12px;font-weight:600">{total}</td></tr></table></td></tr>
<tr><td style="padding:12px 28px 24px;font-size:12px;color:#777;line-height:1.6">{footer}</td></tr>
</table></td></tr></table></body></html>"""


def money(amount):
    return f"€{amount:,.2f}"


# ---- the mail of each mailbox ----------------------------------------------


class Maker:
    def __init__(self, seed, scale, now):
        self.random = random.Random(seed)
        self.scale = scale
        self.now = now

    def moment(self, oldest_days, newest_days=1):
        """A working moment between so many days ago; recent ones are likelier."""
        share = self.random.random() ** 1.6
        days = newest_days + (oldest_days - newest_days) * share
        when = self.now - timedelta(days=days)
        return when.replace(hour=self.random.randint(7, 18), minute=self.random.randint(0, 59),
                            second=self.random.randint(0, 59), microsecond=0)

    def count(self, number):
        return max(1, round(number * self.scale))

    def thread(self, owner, client, out, inbox_days=45):
        name, contacts, projects = client
        project = self.random.choice(projects)
        contact = self.random.choice(contacts)
        start = self.moment(1050, 2)
        subject = self.random.choice([f"{project}: first thoughts", f"{project} — feedback", f"{project}",
                                      f"Proofs for {project.lower()}", f"{project}: timeline and next steps",
                                      f"Question about {project.lower()}"])
        previous = None
        when = start
        for turn in range(self.random.randint(2, 7)):
            if when > self.now - timedelta(hours=2):
                break
            theirs = turn % 2 == 0
            if theirs:
                paragraphs = [f"Hi {owner[0].split()[0]},", self.random.choice(OPENERS),
                              self.random.choice(MIDDLES).format(project=project.lower())]
                if self.random.random() < 0.5:
                    paragraphs.append(self.random.choice(MIDDLES).format(project=project.lower()))
                paragraphs.append(self.random.choice(CLOSERS))
                text, html = letter(paragraphs, contact[0].replace("Dr. ", ""), f"{name}")
                attachments = []
                roll = self.random.random()
                if roll < 0.12:
                    attachments.append((f"{project} notes.pdf", "application/pdf",
                                        pdf(f"{project} — notes", [f"Prepared by {contact[0]} for Harbor & Pine Studio.",
                                                                    "1. Keep the current colours.", "2. Larger logo on the cover.",
                                                                    "3. Final files by the end of the month."])))
                elif roll < 0.2:
                    attachments.append((f"{name.split()[0].lower()}-photo-{self.random.randint(1, 40):02d}.png",
                                        "image/png", picture("photo")))
                identity, raw = message(contact, owner, ("Re: " if turn else "") + subject, when, text, html,
                                        attachments, reply_to=previous)
                recent = (self.now - when).days < inbox_days
                folder = "INBOX" if recent else f"Clients/{name}"
                out.append(Mail(folder, when, raw, seen=(self.now - when).days > 2 or self.random.random() < 0.5,
                                flagged=self.random.random() < 0.04, answered=self.random.random() < 0.6))
            else:
                paragraphs = [f"Hi {contact[0].replace('Dr. ', '').split()[0]},",
                              self.random.choice(OWN_REPLIES).format(project=project.lower()),
                              self.random.choice(CLOSERS)]
                text, html = letter(paragraphs, owner[0].split()[0],
                                    f"{owner[0]}\nHarbor & Pine Studio\n12 Quay Street")
                attachments = []
                if self.random.random() < 0.25:
                    attachments.append((f"{project.lower().replace(' ', '-')}-v{turn + 1}.pdf", "application/pdf",
                                        pdf(project, [f"Draft {turn + 1} for {name}.", "Harbor & Pine Studio"])))
                identity, raw = message(owner, contact, "Re: " + subject, when, text, html, attachments,
                                        reply_to=previous)
                out.append(Mail("Sent", when, raw))
            previous = identity
            when += timedelta(hours=self.random.randint(2, 70), minutes=self.random.randint(0, 59))
            if not 7 <= when.hour <= 18:
                # Nobody in this story writes at night.
                when = (when + timedelta(hours=10)).replace(hour=self.random.randint(8, 17))

    def invoice(self, owner, out):
        vendor, address, prefix, things = self.random.choice(VENDORS)
        when = self.moment(1050, 3)
        number = f"{prefix}-{when.year}-{self.random.randint(100, 9999):04d}"
        rows = [(self.random.choice(things), self.random.randint(18, 640)) for _ in range(self.random.randint(1, 3))]
        net = sum(value for _, value in rows)
        total = net * 1.2
        html = table_html(f"Invoice {number}", "#3B6EA8",
                          f"Dear customer,<br>thank you for your order. Invoice <b>{number}</b> is attached and "
                          f"is due within 14 days.",
                          [(name, money(value)) for name, value in rows] + [("VAT 20%", money(net * 0.2))],
                          money(total), f"{vendor} · Payment by bank transfer · Please quote the invoice number.")
        text = f"Invoice {number} from {vendor}\nTotal: {money(total)}\nDue within 14 days. The invoice is attached."
        lines = [f"{vendor}", f"Invoice {number}", f"Date: {when:%d %B %Y}", "Bill to: Harbor & Pine Studio, 12 Quay Street", ""]
        lines += [f"{name}    {money(value)}" for name, value in rows]
        lines += ["", f"VAT 20%    {money(net * 0.2)}", f"Total    {money(total)}"]
        _, raw = message((vendor, address), owner, f"Invoice {number} from {vendor}", when, text, html,
                         [(f"Invoice {number}.pdf", "application/pdf", pdf(f"Invoice {number}", lines))])
        recent = (self.now - when).days < 20
        out.append(Mail("INBOX" if recent else f"Invoices/{when.year}", when, raw,
                        seen=not recent or self.random.random() < 0.6))

    def newsletter(self, owner, out):
        title, address, colour, headlines = self.random.choice(NEWSLETTERS)
        when = self.moment(900, 1)
        headline = self.random.choice(headlines)
        banner = {"#1F6F5C": "banner-green", "#8A3B2E": "banner-red", "#2D4B8E": "banner-blue"}[colour]
        items = self.random.sample(headlines, k=min(3, len(headlines)))
        html = newsletter_html(title, colour, headline, items, "banner@letter.example")
        text = f"{title}\n\n{headline}\n\n" + "\n".join(f"- {item}" for item in items)
        _, raw = message((title, address), owner, f"{title}: {headline}", when, text, html,
                         related=[("banner@letter.example", picture(banner))])
        recent = (self.now - when).days < 6
        out.append(Mail("INBOX" if recent else "Newsletters", when, raw, seen=not recent))

    def travel(self, owner, out):
        city, code = self.random.choice(CITIES)
        when = self.moment(1000, 6)
        fly = when + timedelta(days=self.random.randint(9, 40))
        reference = "".join(self.random.choice("ABCDEFGHJKLMNPQRSTUVWXYZ23456789") for _ in range(6))
        price = self.random.randint(96, 420)
        html = table_html(f"Your trip to {city} is confirmed", "#D9822B",
                          f"Booking reference <b>{reference}</b>. Have this message with you at the airport.",
                          [("Passenger", owner[0]), ("Outbound", f"{fly:%a %d %b %Y}, 07:{self.random.randint(10, 55)}"),
                           ("Return", f"{fly + timedelta(days=3):%a %d %b %Y}, 19:{self.random.randint(10, 55)}"),
                           ("Route", f"HPS → {code}"), ("Cabin bag", "1 × 8 kg")],
                          money(price), "Alder Air · Check-in opens 24 hours before departure.")
        text = f"Your trip to {city} is confirmed. Booking reference {reference}. Total {money(price)}."
        ticket = pdf(f"E-ticket {reference}", [f"Passenger: {owner[0]}", f"Route: HPS - {code}", f"Date: {fly:%d %B %Y}",
                                                f"Total paid: {money(price)}"])
        _, raw = message(("Alder Air", "bookings@alderair.example"), owner, f"Booking confirmed: {city}, {fly:%d %B}",
                         when, text, html, [(f"E-ticket {reference}.pdf", "application/pdf", ticket)])
        out.append(Mail("Travel", when, raw, flagged=self.random.random() < 0.15))

    def internal(self, owner, out):
        sender = self.random.choice([person for person in (EMMA, DANIEL, PRIYA, TOM) if person != owner])
        subject, body = self.random.choice(INTERNAL)
        when = self.moment(1000, 1)
        text, html = letter([f"Hi all,", body, "Thanks!"], sender[0].split()[0])
        _, raw = message(sender, owner, subject, when, text, html, cc=[STUDIO])
        recent = (self.now - when).days < 30
        out.append(Mail("INBOX" if recent else "Archive", when, raw, seen=(self.now - when).days > 1))

    def order(self, out):
        customer = self.random.choice(CUSTOMERS)
        when = self.moment(1000, 1)
        number = 10000 + self.random.randint(1, 8999)
        items = self.random.sample(SHOP_ITEMS, k=self.random.randint(1, 3))
        total = sum(price for _, price in items) + 5
        html = table_html(f"New order #{number}", "#2E7D5B",
                          f"<b>{customer[0]}</b> ({customer[1]}) placed an order in the shop.",
                          [(name, money(price)) for name, price in items] + [("Shipping", money(5))],
                          money(total), "Harbor & Pine shop · Pack within two working days.")
        text = f"New order #{number} from {customer[0]}. Total {money(total)}."
        _, raw = message(("Harbor & Pine shop", f"shop@{DOMAIN}"), STUDIO, f"New order #{number} — {customer[0]}",
                         when, text, html)
        recent = (self.now - when).days < 10
        out.append(Mail("INBOX" if recent else "Orders", when, raw, seen=not recent or self.random.random() < 0.5))

    def support(self, out):
        customer = self.random.choice(CUSTOMERS)
        subject, body = self.random.choice(SUPPORT)
        when = self.moment(1000, 1)
        text, html = letter(["Hello,", body, "Thank you in advance."], customer[0])
        identity, raw = message(customer, STUDIO, subject, when, text, html)
        recent = (self.now - when).days < 14
        answered = not recent or self.random.random() < 0.6
        out.append(Mail("INBOX" if recent else "Support", when, raw, seen=answered, answered=answered))
        if answered:
            reply = when + timedelta(hours=self.random.randint(1, 20))
            if not 7 <= reply.hour <= 18:
                reply = (reply + timedelta(hours=10)).replace(hour=self.random.randint(8, 17))
            text, html = letter([f"Hello {customer[0].split()[0]},",
                                 "Thank you for writing to us. I have looked into it and everything is in order; "
                                 "you will hear from us again by tomorrow with the details.",
                                 "Kind regards,"], "Priya", "Harbor & Pine Studio")
            _, raw = message(STUDIO, customer, "Re: " + subject, reply, text, html, reply_to=identity)
            out.append(Mail("Sent", reply, raw))

    def receipt(self, owner, out):
        shop, address, thing = self.random.choice([
            ("Quay Street Coffee", "receipts@quaystreetcoffee.example", "Team coffee, monthly tab"),
            ("City Rail", "tickets@cityrail.example", "Return ticket"),
            ("Typecase Fonts", "orders@typecase.example", "Font licence, desktop"),
            ("Stockroom Photos", "billing@stockroom.example", "Image licence, standard"),
        ])
        when = self.moment(1000, 1)
        amount = self.random.randint(4, 180)
        html = table_html("Your receipt", "#6B5B95", f"Thank you for your purchase at {shop}.",
                          [(thing, money(amount))], money(amount), f"{shop} · Paid by card ending 4821.")
        _, raw = message((shop, address), owner, f"Your receipt from {shop}", when,
                         f"Receipt from {shop}: {thing}, {money(amount)}.", html)
        out.append(Mail("Receipts" if (self.now - when).days > 12 else "INBOX", when, raw))

    def project_note(self, owner, out):
        sender = self.random.choice([PRIYA, TOM, EMMA])
        name, _, projects = self.random.choice(CLIENTS)
        project = self.random.choice(projects)
        when = self.moment(1000, 1)
        text, html = letter([f"Hi {owner[0].split()[0]},",
                             f"The files for {name} ({project.lower()}) are on the studio drive. I exported print and "
                             f"screen versions; the print ones have bleed and crop marks.",
                             "Could you check the colours on the calibrated screen before they go out?"],
                            sender[0].split()[0])
        attachments = []
        if self.random.random() < 0.3:
            attachments.append((f"{project.lower().replace(' ', '-')}-preview.png", "image/png", picture("logo-draft")))
        _, raw = message(sender, owner, f"{name}: {project.lower()} files ready", when, text, html, attachments)
        out.append(Mail("Projects" if (self.now - when).days > 20 else "INBOX", when, raw,
                        seen=(self.now - when).days > 1))


def heroes(now):
    """The newest mail in Emma's inbox, written by hand: what a screenshot
    of the list shows first."""
    out = []

    # Working hours of the last three days, whenever the demo is built.
    times = {1.2: (1, 16, 42), 3.5: (1, 15, 10), 6: (1, 11, 26), 9: (1, 9, 14),
             26: (2, 17, 3), 30: (2, 14, 20), 49: (3, 10, 48), 52: (3, 9, 30)}

    def at(key):
        days, hour, minute = times[key]
        return (now - timedelta(days=days)).replace(hour=hour, minute=minute, second=0, microsecond=0)

    marcus = CLIENTS[0][1][0]
    olivia = CLIENTS[1][1][0]
    henry = CLIENTS[2][1][0]
    laura = CLIENTS[3][1][0]

    text, html = letter([
        "Hi Emma,",
        "The owners saw the final logo this morning and they are delighted. Thank you for your patience with all "
        "our rounds of changes; it was worth it.",
        "I have attached the signed approval and two photos of the lobby, so you can see where the sign will hang. "
        "Could you send the final files in the formats the sign maker listed? They need vector artwork and a "
        "version in a single colour.",
        "We would also like to talk about the room directory booklet next week. Does Wednesday at ten suit you?",
        "Best regards,"], "Marcus Lindqvist", "General Manager\nBlue Heron Hotel")
    _, raw = message(marcus, EMMA, "Brand refresh: final logo approved", at(1.2), text, html, [
        ("Approval - Blue Heron brand refresh.pdf", "application/pdf",
         pdf("Approval", ["Blue Heron Hotel approves the final logo, version 7.", "Signed: M. Lindqvist"])),
        ("lobby-01.png", "image/png", picture("photo")),
        ("lobby-02.png", "image/png", picture("moodboard"))])
    out.append(Mail("INBOX", at(1.2), raw, seen=False, flagged=True))

    html = newsletter_html("Design Dispatch", "#1F6F5C", "What makes a good wayfinding system",
                           ["Five posters that changed how we see type", "A small studio's guide to pricing",
                            "Inside a letterpress workshop"], "banner@letter.example")
    _, raw = message(("Design Dispatch", "news@designdispatch.example"), EMMA,
                     "Design Dispatch: What makes a good wayfinding system", at(3.5),
                     "Design Dispatch\n\nWhat makes a good wayfinding system", html,
                     related=[("banner@letter.example", picture("banner-green"))])
    out.append(Mail("INBOX", at(3.5), raw, seen=False))

    text, html = letter([
        "Hello Emma,",
        "The winter boxes arrived from the printer and they look wonderful. The gold foil came out exactly like "
        "your sample.",
        "One question: can the same design be adapted for the small box of six? The lid is square, so the "
        "pattern may need to be rearranged.",
        "Warm regards,"], "Olivia Brandt", "Marlow Bakery")
    _, raw = message(olivia, EMMA, "Packaging for the winter range — they arrived!", at(6), text, html,
                     [("winter-box.png", "image/png", picture("moodboard"))])
    out.append(Mail("INBOX", at(6), raw, seen=False))

    html = table_html("Invoice PW-2026-0412", "#3B6EA8",
                      "Dear customer,<br>thank you for your order. Invoice <b>PW-2026-0412</b> is attached and is "
                      "due within 14 days.",
                      [("Booklets, saddle stitched, 400 pcs", money(486)), ("Large format banner", money(132)),
                       ("Delivery", money(18)), ("VAT 20%", money(127.2))], money(763.2),
                      "Printworks Ltd · Payment by bank transfer · Please quote the invoice number.")
    _, raw = message(("Printworks Ltd", "accounts@printworks.example"), EMMA, "Invoice PW-2026-0412 from Printworks Ltd",
                     at(9), "Invoice PW-2026-0412 from Printworks Ltd. Total €763.20.", html,
                     [("Invoice PW-2026-0412.pdf", "application/pdf",
                       pdf("Invoice PW-2026-0412", ["Printworks Ltd", "Bill to: Harbor & Pine Studio", "",
                                                    "Booklets, saddle stitched, 400 pcs    €486.00",
                                                    "Large format banner    €132.00", "Delivery    €18.00",
                                                    "VAT 20%    €127.20", "Total    €763.20"]))])
    out.append(Mail("INBOX", at(9), raw, seen=False))

    text, html = letter([
        "Hi Emma,", "The festival poster is up all over town and people keep asking who made it. We printed "
        "another two hundred. Thank you!",
        "For the loyalty card, could we see a version with the darker green? Mei thinks it will photograph better.",
        "All the best,"], "Henry Okafor", "Juniper Books")
    _, raw = message(henry, EMMA, "Reading festival poster — a small thank you", at(26), text, html)
    out.append(Mail("INBOX", at(26), raw, answered=True))

    html = table_html("Your trip to Lisbon is confirmed", "#D9822B",
                      "Booking reference <b>K7QM4T</b>. Have this message with you at the airport.",
                      [("Passenger", "Emma Carter"), ("Outbound", "Thu 14 Jan, 07:25"), ("Return", "Sun 17 Jan, 19:40"),
                       ("Route", "HPS → LIS"), ("Cabin bag", "1 × 8 kg")], money(214),
                      "Alder Air · Check-in opens 24 hours before departure.")
    _, raw = message(("Alder Air", "bookings@alderair.example"), EMMA, "Booking confirmed: Lisbon, 14 January", at(30),
                     "Your trip to Lisbon is confirmed. Booking reference K7QM4T.", html,
                     [("E-ticket K7QM4T.pdf", "application/pdf",
                       pdf("E-ticket K7QM4T", ["Passenger: Emma Carter", "Route: HPS - LIS", "Total paid: €214.00"]))])
    out.append(Mail("INBOX", at(30), raw, flagged=True))

    text, html = letter(["Hi Emma,",
                         "The signs are up in the waiting room and patients have already commented on how calm it "
                         "feels. Could you send the invoice to the practice address?",
                         "Thank you,"], "Laura Kim", "Fernhill Dental")
    _, raw = message(laura, EMMA, "Waiting room signage is up", at(49), text, html,
                     [("waiting-room.png", "image/png", picture("photo"))])
    out.append(Mail("INBOX", at(49), raw, answered=True))

    text, html = letter(["Hi all,", "Booking a table for Friday at one, the usual place by the harbour. Reply by "
                         "Wednesday if you are in, and tell me about any allergies.", "Thanks!"], "Priya")
    _, raw = message(PRIYA, EMMA, "Studio lunch on Friday", at(52), text, html, cc=[STUDIO])
    out.append(Mail("INBOX", at(52), raw))
    return out


def emma(maker):
    out = heroes(maker.now)
    for _ in range(maker.count(330)):
        maker.thread(EMMA, maker.random.choice(CLIENTS[:4]), out)
    for _ in range(maker.count(300)):
        maker.invoice(EMMA, out)
    for _ in range(maker.count(420)):
        maker.newsletter(EMMA, out)
    for _ in range(maker.count(60)):
        maker.travel(EMMA, out)
    for _ in range(maker.count(260)):
        maker.internal(EMMA, out)
    for number in range(maker.count(40)):
        when = maker.moment(300, 1)
        _, raw = message(("Lucky Prize Centre", "winner@prize-centre.example"), EMMA,
                         "You have been selected", when, "Claim your prize today.")
        out.append(Mail("Junk", when, raw, seen=False))
    return out


def studio(maker):
    out = []
    for _ in range(maker.count(800)):
        maker.order(out)
    for _ in range(maker.count(330)):
        maker.support(out)
    for _ in range(maker.count(120)):
        maker.newsletter(STUDIO, out)
    return out


def daniel(maker):
    out = []
    for _ in range(maker.count(110)):
        maker.thread(DANIEL, maker.random.choice(CLIENTS[:4]), out)
    for _ in range(maker.count(300)):
        maker.project_note(DANIEL, out)
    for _ in range(maker.count(260)):
        maker.receipt(DANIEL, out)
    for _ in range(maker.count(90)):
        maker.internal(DANIEL, out)
    return out


def later(maker):
    """Mail that arrives after the archive was made: the next sync finds it."""
    out = []
    sofia = CLIENTS[4][1][0]
    for hours, subject, body in [
        (30, "Team kit design: brief", "We are a club of sixty riders and need a new kit for next season. I have attached last year's design so you can see what we would like to move away from."),
        (22, "Re: Team kit design: brief", "Thank you for the quick answer. Blue and white are fixed, they are the club colours, but everything else is open."),
        (5, "Race day banners", "Besides the kit we need four banners for the start line. Could you quote for those as well?"),
        (0.4, "Re: Team kit design: first sketches", "These are wonderful. The second sketch is the favourite here; the committee meets on Monday and I will come back with a decision."),
    ]:
        when = (maker.now - timedelta(hours=hours)).replace(microsecond=0)
        text, html = letter(["Hi Emma,", body, "Best,"], "Sofia Marchetti", "Atlas Cycling")
        _, raw = message(sofia, EMMA, subject, when, text, html,
                         [("kit-2025.png", "image/png", picture("logo-draft"))] if hours == 30 else [])
        out.append(Mail("Clients/Atlas Cycling", when, raw, seen=hours > 1))
    fresh = Maker(maker.random.random(), maker.scale, maker.now)
    recent = []
    for _ in range(12):
        fresh.newsletter(EMMA, recent)
        fresh.invoice(EMMA, recent)
        fresh.internal(EMMA, recent)
    for number, mail in enumerate(recent):
        mail.folder = "INBOX"
        out.append(mail)
    return out


# ---- the server and the program --------------------------------------------


def connect(user):
    context = ssl.create_default_context()
    context.check_hostname = False
    context.verify_mode = ssl.CERT_NONE
    imap = imaplib.IMAP4_SSL(HOST, PORT, ssl_context=context)
    imap.login(user, PASSWORD)
    return imap


def quoted(folder):
    return '"' + folder.replace("\\", "\\\\").replace('"', '\\"') + '"'


def folders_of(imap):
    names = []
    for line in imap.list()[1]:
        if line:
            names.append(line.decode().rsplit(' "/" ', 1)[1].strip('"'))
    return names


def empty(user):
    """Leaves the mailbox as new: this script may be run again."""
    imap = connect(user)
    for name in sorted(folders_of(imap), key=len, reverse=True):
        if name.upper() != "INBOX":
            imap.delete(quoted(name))
    if int(imap.select("INBOX")[1][0]):
        imap.store("1:*", "+FLAGS", "\\Deleted")
        imap.expunge()
    imap.logout()


def fill(user, mails, extra_folders=()):
    imap = connect(user)
    have = set(folders_of(imap))
    wanted = sorted({mail.folder for mail in mails} | set(extra_folders))
    for folder in wanted:
        parts = folder.split("/")
        for depth in range(1, len(parts) + 1):
            name = "/".join(parts[:depth])
            if name not in have and name.upper() != "INBOX":
                imap.create(quoted(name))
                have.add(name)
    for mail in sorted(mails, key=lambda mail: mail.when):
        answer = imap.append(quoted(mail.folder), f"({mail.flags})", imaplib.Time2Internaldate(mail.when.timestamp()),
                             mail.raw)
        assert answer[0] == "OK", answer
    imap.logout()
    print(f"  {user}: {len(mails)} messages in {len(wanted)} folders")


def program(*arguments, check=True):
    environment = dict(os.environ, IMAPBRO_PASSWORD=PASSWORD)
    ran = subprocess.run([str(ROOT / "target" / "debug" / "imapbro.exe"), *map(str, arguments)],
                         capture_output=True, text=True, encoding="utf-8", errors="replace", env=environment)
    if check and ran.returncode != 0:
        sys.exit(f"imapbro {' '.join(map(str, arguments))}\n{ran.stdout}\n{ran.stderr}")
    return ran.stdout


ACCOUNTS = [("Emma Carter", EMMA[1]), ("Studio", STUDIO[1]), ("Daniel Reyes", DANIEL[1])]


def forget():
    for _, user in ACCOUNTS:
        subprocess.run(f'cmdkey /delete:"{user}@{HOST}:{PORT}.{SERVICE}"', capture_output=True)
    print("The demo's passwords are out of the credential store.")


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("directory", nargs="?", type=Path)
    parser.add_argument("--scale", type=float, default=1.0, help="how much mail, as a share of the usual")
    parser.add_argument("--seed", type=int, default=7)
    parser.add_argument("--forget", action="store_true", help="remove the demo passwords from the credential store")
    arguments = parser.parse_args()
    if arguments.forget:
        return forget()
    if arguments.directory is None:
        parser.error("where should the demo go?")
    directory = arguments.directory.resolve()
    archive = directory / "archive"
    if archive.exists():
        if not (archive / "archive.db").exists():
            sys.exit(f"{archive} is there and is not an archive; not touching it.")
        shutil.rmtree(archive)
    directory.mkdir(parents=True, exist_ok=True)

    subprocess.run(["cargo", "build", "-q", "-p", "imapbro-cli"], cwd=ROOT, check=True)
    now = datetime.now(timezone.utc).astimezone()
    maker = Maker(arguments.seed, arguments.scale, now)

    print("Mailboxes:")
    boxes = {EMMA[1]: emma(maker), STUDIO[1]: studio(maker), DANIEL[1]: daniel(maker)}
    for user, mails in boxes.items():
        empty(user)
        fill(user, mails, extra_folders=["Drafts", "Trash"] if user == EMMA[1] else ["Trash"])

    print("Archive:")
    program("init", archive)
    ids = {}
    for name, user in ACCOUNTS:
        out = program("account", "add", archive, "--name", name, "--host", HOST, "--port", PORT,
                      "--username", user, "--accept-invalid-certs")
        ids[user] = int(out.split("Added account")[1].split()[0].strip(".:"))
        program("folders", archive, ids[user])
        program("select", archive, ids[user], "--all")
        junk = ["Junk", "Trash"]
        program("select", archive, ids[user], "--remove", *junk)
    program("sync", archive)

    # Life goes on at the server: the inbox is tidied, a client's folder is
    # deleted, new mail comes in. The archive keeps what the server lost.
    imap = connect(EMMA[1])
    imap.select("INBOX")
    old = imap.search(None, "BEFORE", (now - timedelta(days=14)).strftime("%d-%b-%Y"))[1][0].split()
    if old:
        imap.store(b",".join(old).decode(), "+FLAGS", "\\Deleted")
        imap.expunge()
    imap.close()
    imap.delete(quoted("Clients/Juniper Books"))
    imap.logout()
    program("sync", archive)

    # An account of imported mail, with no server.
    loose = directory / "old-laptop"
    shutil.rmtree(loose, ignore_errors=True)
    old_maker = Maker(arguments.seed + 1, 0.05, now - timedelta(days=1200))
    old_mail = []
    for _ in range(40):
        old_maker.thread(EMMA, old_maker.random.choice(CLIENTS[:3]), old_mail, inbox_days=100000)
    for number, mail in enumerate(old_mail):
        folder = loose / ("Sent" if mail.folder == "Sent" else "Inbox")
        folder.mkdir(parents=True, exist_ok=True)
        (folder / f"{number:04d}.eml").write_bytes(mail.raw)
    program("import", archive, loose, "--account", "Old laptop")
    shutil.rmtree(loose)

    # What the next sync will find: new mail, and a folder to decide about.
    fill(EMMA[1], later(maker))
    program("folders", archive, ids[EMMA[1]])
    program("index", archive)

    settings = directory / "settings.json"
    settings.write_text(json.dumps({
        "language": "en",
        "appearance": "light",
        "last_archive": str(archive),
        "window": {"x": 80, "y": 60, "width": 1440, "height": 900, "maximized": False},
        "saved_searches": ["has:attachment from:blueheronhotel", "subject:invoice since:2026-01-01",
                           "\"final files\"", "from:alderair"],
    }, indent=2), encoding="utf-8")

    print(program("info", archive))
    print(f"The archive is in {archive}")
    print("Start the app on it, with the demo's own settings and in English:")
    print(f'  $env:IMAPBRO_SETTINGS = "{settings}"; $env:IMAPBRO_LANG = "en"; cargo run -p imapbro-app -- "{archive}"')
    print("When the demo is no longer needed: python -I -X utf8 dev/demo.py --forget")


if __name__ == "__main__":
    main()

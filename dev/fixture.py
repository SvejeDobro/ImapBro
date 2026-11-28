"""Fills a mailbox on the Dovecot test container with invented mail.

    python dev/fixture.py USER [--messages N]

Everything is made up; use it to build scratch archives for trying the app.
The mailbox gets INBOX, Sent and two folders with Croatian names. The newest
message in INBOX is an HTML newsletter with an image of its own, an image on
the internet, a link, a table, a script and a PDF attachment.
"""
import argparse
import imaplib
import random
import ssl
import struct
import zlib
from datetime import datetime, timedelta, timezone
from email.message import EmailMessage
from email.utils import format_datetime, make_msgid

PEOPLE = [
    ("Ivan Horvat", "ivan.horvat@example.com"),
    ("Ana Kovačević", "ana@example.org"),
    ("Đuro Šimić", "djuro@example.net"),
    ("Željka Marić", "zeljka.maric@example.com"),
    ("Računovodstvo", "racuni@example.org"),
]
SUBJECTS = [
    "Ponuda za servis", "Račun za studeni", "Godišnji izvještaj", "Sastanak u četvrtak",
    "Narudžba br. {n}", "Podsjetnik: plaćanje", "Upit za suradnju", "Re: Ponuda za servis",
    "Dostava kasni", "Šifra kupca {n}",
]
BODIES = [
    "Poštovani,\n\nu privitku šaljem traženu ponudu. Molim potvrdu do petka.\n\nLijep pozdrav",
    "Dobar dan,\n\nračun je plaćen jučer. Hvala na suradnji.\n\nSrdačan pozdrav",
    "Bok,\n\nmožemo li pomaknuti sastanak na 14 sati? Javi što prije.\n\nPozdrav",
    "Poštovani,\n\nžao nam je zbog kašnjenja. Pošiljka stiže sljedeći tjedan.\n\nS poštovanjem",
]
HTML = """<html><head><style>p { color: #333; } .hidden { display: none; }</style>
<script>document.title = "ovo se ne smije izvršiti";</script></head>
<body>
<h2>Jesenska ponuda</h2>
<p>Poštovani, šaljemo <b>jesensku ponudu</b> za <i>servis i održavanje</i>.</p>
<p><img src="cid:logo@example.com" alt="logotip" width="120" height="40"></p>
<table border="1">
  <tr><th>Usluga</th><th>Cijena</th></tr>
  <tr><td>Mali servis</td><td>120,00 EUR</td></tr>
  <tr><td>Veliki servis</td><td>340,00 EUR</td></tr>
</table>
<ul><li>rok: 14 dana</li><li>plaćanje: virman</li></ul>
<p>Više na <a href="https://example.com/ponuda">našoj stranici</a>.</p>
<p><img src="https://example.com/pracenje.gif?id=123" alt="praćenje"></p>
</body></html>
"""


def png(width, height, colour):
    """A solid-colour PNG, built by hand so no image library is needed."""
    def chunk(kind, data):
        body = kind + data
        return struct.pack(">I", len(data)) + body + struct.pack(">I", zlib.crc32(body))
    row = b"\x00" + bytes(colour) * width
    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0))
        + chunk(b"IDAT", zlib.compress(row * height))
        + chunk(b"IEND", b"")
    )


def crlf(raw):
    return raw.replace(b"\r\n", b"\n").replace(b"\n", b"\r\n")


def build_html(user):
    message = EmailMessage()
    message["From"] = "Servis Horvat <ponude@example.com>"
    message["To"] = user
    message["Subject"] = "Jesenska ponuda s cjenikom"
    when = datetime(2026, 11, 2, 9, 30, tzinfo=timezone.utc)
    message["Date"] = format_datetime(when)
    message["Message-ID"] = make_msgid(domain="example.com")
    message.set_content("Jesenska ponuda: mali servis 120,00 EUR, veliki servis 340,00 EUR.")
    message.add_alternative(HTML, subtype="html")
    message.get_payload()[1].add_related(
        png(120, 40, (30, 110, 200)), maintype="image", subtype="png", cid="<logo@example.com>"
    )
    message.add_attachment(
        b"%PDF-1.4 invented price list", maintype="application", subtype="pdf",
        filename="Cjenik jesen 2026.pdf",
    )
    return when, crlf(message.as_bytes())


def build(number, user, random_source):
    name, address = random_source.choice(PEOPLE)
    message = EmailMessage()
    message["From"] = f"{name} <{address}>"
    message["To"] = user
    message["Subject"] = random_source.choice(SUBJECTS).format(n=number)
    when = datetime(2026, 11, 1, tzinfo=timezone.utc) - timedelta(hours=number * 7)
    message["Date"] = format_datetime(when)
    message["Message-ID"] = make_msgid(domain="example.com")
    message.set_content(random_source.choice(BODIES) + f"\n\n(poruka {number})\n" * 12)
    if number % 5 == 0:
        message.add_attachment(
            b"%PDF-1.4 invented", maintype="application", subtype="pdf",
            filename=f"ponuda {number}.pdf",
        )
    return when, crlf(message.as_bytes())


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("user")
    parser.add_argument("--messages", type=int, default=300)
    arguments = parser.parse_args()

    context = ssl.create_default_context()
    context.check_hostname = False
    context.verify_mode = ssl.CERT_NONE
    imap = imaplib.IMAP4_SSL("127.0.0.1", 31993, ssl_context=context)
    imap.login(arguments.user, "tajna123")
    folders = ["INBOX", "Sent", '"Ra&AQ0-uni"', '"Ra&AQ0-uni/2026"']
    for folder in folders[2:]:
        imap.create(folder)

    when, raw = build_html(arguments.user)
    imap.append("INBOX", "", imaplib.Time2Internaldate(when.timestamp()), raw)
    random_source = random.Random(17)
    for number in range(1, arguments.messages):
        when, raw = build(number, arguments.user, random_source)
        folder = "INBOX" if number % 3 else random_source.choice(folders[1:])
        flags = "" if number % 4 == 0 else "(\\Seen)"
        imap.append(folder, flags, imaplib.Time2Internaldate(when.timestamp()), raw)
    imap.logout()
    print(f"{arguments.messages} messages for {arguments.user}")


if __name__ == "__main__":
    main()

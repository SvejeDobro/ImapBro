"""Fills a mailbox on the Dovecot test container with invented mail.

    python dev/fixture.py USER [--messages N]

Everything is made up; use it to build scratch archives for trying the app.
The mailbox gets INBOX, Sent and two folders with Croatian names.
"""
import argparse
import imaplib
import random
import ssl
import time
from email.message import EmailMessage
from email.utils import format_datetime, make_msgid
from datetime import datetime, timedelta, timezone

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
    return when, message.as_bytes().replace(b"\n", b"\r\n").replace(b"\r\r\n", b"\r\n")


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

    random_source = random.Random(17)
    for number in range(1, arguments.messages + 1):
        when, raw = build(number, arguments.user, random_source)
        folder = "INBOX" if number % 3 else random_source.choice(folders[1:])
        flags = "" if number % 4 == 0 else "(\\Seen)"
        imap.append(folder, flags, imaplib.Time2Internaldate(when.timestamp()), raw)
    imap.logout()
    print(f"{arguments.messages} messages for {arguments.user}")


if __name__ == "__main__":
    main()

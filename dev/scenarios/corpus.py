"""Invented mail of every awkward kind, the same for the same seed.

`build(seed, count)` returns `Mail` items: the kinds below in turn, each
with a word of its own (`token`) in the subject and the body, so a search
can be checked against it. Nothing here is real mail.
"""
from __future__ import annotations

import base64
import quopri
import random
import struct
import zlib
from dataclasses import dataclass
from email.header import Header
from email.message import EmailMessage
from email.utils import format_datetime
from datetime import datetime, timedelta, timezone

PEOPLE = [
    ("Ivan Horvat", "ivan.horvat@example.com"),
    ("Ana Kovačević", "ana@example.org"),
    ("Đuro Šimić", "djuro@example.net"),
    ("Željka Marić", "zeljka.maric@example.com"),
    ("Müller, Jörg", "joerg@example.de"),
    ("山田太郎", "yamada@example.jp"),
]
WORDS = ("ponuda račun izvještaj sastanak narudžba plaćanje suradnja dostava šifra ugovor "
         "čekanje žurno đak ćevap servis jamstvo otprema skladište").split()


@dataclass
class Mail:
    kind: str
    raw: bytes
    token: str
    message_id: str | None
    attachment: bool = False
    when: float = 0.0


def crlf(raw: bytes) -> bytes:
    return raw.replace(b"\r\n", b"\n").replace(b"\n", b"\r\n")


def png(width: int, height: int, colour: tuple) -> bytes:
    def chunk(kind: bytes, data: bytes) -> bytes:
        body = kind + data
        return struct.pack(">I", len(data)) + body + struct.pack(">I", zlib.crc32(body))
    row = b"\x00" + bytes(colour) * width
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(row * height)) + chunk(b"IEND", b""))


class Maker:
    def __init__(self, seed: int):
        self.random = random.Random(seed)
        self.seed = seed
        self.number = 0

    def head(self, token: str, subject: str | None = None) -> tuple[EmailMessage, str, datetime]:
        name, address = self.random.choice(PEOPLE)
        message = EmailMessage()
        message["From"] = f'"{name}" <{address}>'
        message["To"] = "Primatelj Testni <primatelj@example.com>"
        message["Subject"] = subject if subject is not None else (
            f"{self.random.choice(WORDS).capitalize()} {self.random.choice(WORDS)} {token}")
        when = datetime(2026, 10, 1, tzinfo=timezone.utc) - timedelta(minutes=self.number * 173)
        message["Date"] = format_datetime(when)
        message_id = f"<{token}.{self.seed}@corpus.example.com>"
        message["Message-ID"] = message_id
        return message, message_id, when

    def text(self, token: str) -> str:
        words = " ".join(self.random.choice(WORDS) for _ in range(self.random.randint(8, 60)))
        return f"Poštovani,\n\n{words}.\nOznaka: {token}\n\nLijep pozdrav\n"

    # Each kind returns (raw bytes, message id or None, has an attachment).

    def plain(self, t):
        m, i, _ = self.head(t)
        m.set_content(self.text(t))
        return m.as_bytes(), i, False

    def latin2_qp(self, t):
        body = quopri.encodestring(self.text(t).encode("iso-8859-2"))
        subject = Header(f"Čćžšđ {t}", "iso-8859-2").encode()
        raw = (f"From: =?iso-8859-2?Q?=AEeljka_Mari=E6?= <zeljka@example.com>\nTo: a@example.com\n"
               f"Subject: {subject}\nDate: Thu, 1 Oct 2026 10:00:00 +0200\nMessage-ID: <{t}@l2.example.com>\n"
               "MIME-Version: 1.0\nContent-Type: text/plain; charset=iso-8859-2\n"
               "Content-Transfer-Encoding: quoted-printable\n\n").encode() + body
        return raw, f"<{t}@l2.example.com>", False

    def cp1250_base64(self, t):
        body = base64.encodebytes(self.text(t).encode("cp1250"))
        raw = (f"From: Ured <ured@example.com>\nTo: a@example.com\nSubject: =?windows-1250?B?"
               f"{base64.b64encode(('Šifra ' + t).encode('cp1250')).decode()}?=\n"
               f"Date: Thu, 1 Oct 2026 11:00:00 +0200\nMessage-ID: <{t}@cp.example.com>\n"
               "MIME-Version: 1.0\nContent-Type: text/plain; charset=windows-1250\n"
               "Content-Transfer-Encoding: base64\n\n").encode() + body
        return raw, f"<{t}@cp.example.com>", False

    def html_only(self, t):
        m, i, _ = self.head(t)
        m.set_content(f"<html><body><h1>Naslov</h1><p>Tekst <b>{t}</b> &amp; još.</p>"
                      "<script>alert(1)</script><img src='https://example.com/t.gif'></body></html>",
                      subtype="html")
        return m.as_bytes(), i, False

    def rich(self, t):
        m, i, _ = self.head(t)
        m.set_content(self.text(t))
        m.add_alternative(f"<html><body><p>{t}</p><img src='cid:slika@example.com'></body></html>", subtype="html")
        m.get_payload()[1].add_related(png(40, 20, (200, 30, 30)), maintype="image", subtype="png",
                                       cid="<slika@example.com>")
        m.add_attachment(b"%PDF-1.4 invented " + t.encode(), maintype="application", subtype="pdf",
                         filename=f"ponuda {t}.pdf")
        return m.as_bytes(), i, True

    def unicode_filename(self, t):
        m, i, _ = self.head(t)
        m.set_content(self.text(t))
        m.add_attachment(b"col1;col2\n1;2\n", maintype="text", subtype="csv",
                         filename=f"Izvještaj za đake – šećer i žito ({t}) " + "vrlo dugo ime " * 8 + ".csv")
        return m.as_bytes(), i, True

    def no_message_id(self, t):
        m, _, _ = self.head(t)
        del m["Message-ID"]
        m.set_content(self.text(t))
        return m.as_bytes(), None, False

    def no_date(self, t):
        m, i, _ = self.head(t)
        del m["Date"]
        m.set_content(self.text(t))
        return m.as_bytes(), i, False

    def bad_date(self, t):
        raw = (f"From: a@example.com\nTo: b@example.com\nSubject: Datum {t}\n"
               f"Date: jucer oko podneva\nMessage-ID: <{t}@bad.example.com>\n\n{self.text(t)}").encode()
        return raw, f"<{t}@bad.example.com>", False

    def far_dates(self, t):
        date = self.random.choice(["Thu, 1 Jan 1970 00:00:00 +0000", "Fri, 31 Dec 2038 23:59:59 +1400",
                                   "Mon, 1 Jan 0001 00:00:00 +0000", "Sat, 1 Jan 2101 00:00:00 -1200"])
        raw = (f"From: a@example.com\nTo: b@example.com\nSubject: Daleko {t}\n"
               f"Date: {date}\nMessage-ID: <{t}@far.example.com>\n\n{self.text(t)}").encode()
        return raw, f"<{t}@far.example.com>", False

    def empty_body(self, t):
        raw = (f"From: a@example.com\nTo: b@example.com\nSubject: Prazno {t}\n"
               f"Message-ID: <{t}@empty.example.com>\n\n").encode()
        return raw, f"<{t}@empty.example.com>", False

    def long_subject(self, t):
        m, i, _ = self.head(t, subject=f"{t} " + " ".join(self.random.choice(WORDS) for _ in range(400)))
        m.set_content(self.text(t))
        return m.as_bytes(), i, False

    def raw_8bit_headers(self, t):
        raw = (f"From: Željka Marić <z@example.com>\nTo: Đuro <d@example.com>\nSubject: Šećer {t}\n"
               f"Message-ID: <{t}@8bit.example.com>\n\n").encode("iso-8859-2") + self.text(t).encode("utf-8")
        return raw, f"<{t}@8bit.example.com>", False

    def mbox_traps(self, t):
        m, i, _ = self.head(t)
        m.set_content(f"From here on it gets odd {t}\n>From quoted\n>>From twice\n.\n..\n.leading dot\n"
                      "From \nlast line without anything after From\n", cte="8bit")
        return m.as_bytes(), i, False

    def long_line(self, t):
        raw = (f"From: a@example.com\nTo: b@example.com\nSubject: Duga linija {t}\n"
               f"Message-ID: <{t}@line.example.com>\n\n{t} " + "x" * 9000 + "\nkraj\n").encode()
        return raw, f"<{t}@line.example.com>", False

    def forwarded(self, t):
        inner, _, _ = self.head(t + "unutra")
        inner.set_content("Proslijeđena poruka.\n")
        m, i, _ = self.head(t)
        m.set_content(self.text(t))
        m.add_attachment(inner)
        return m.as_bytes(), i, True

    def broken_multipart(self, t):
        raw = (f"From: a@example.com\nTo: b@example.com\nSubject: Slomljeno {t}\n"
               f"Message-ID: <{t}@broken.example.com>\nMIME-Version: 1.0\n"
               "Content-Type: multipart/mixed; boundary=\"granica\"\n\n--granica\n"
               f"Content-Type: text/plain; charset=utf-8\n\nDio prvi {t}\n--granica\n"
               "Content-Type: application/octet-stream\nContent-Transfer-Encoding: base64\n"
               "Content-Disposition: attachment; filename=\"x.bin\"\n\n!!!nije base64!!!\n").encode()
        return raw, f"<{t}@broken.example.com>", True

    def unknown_charset(self, t):
        raw = (f"From: a@example.com\nTo: b@example.com\nSubject: =?x-nepoznat?Q?abc?= {t}\n"
               f"Message-ID: <{t}@charset.example.com>\nMIME-Version: 1.0\n"
               f"Content-Type: text/plain; charset=x-nepoznat-99\n\nTekst {t} \xff\xfe\n").encode("latin-1")
        return raw, f"<{t}@charset.example.com>", False

    def big(self, t):
        m, i, _ = self.head(t)
        m.set_content(self.text(t))
        m.add_attachment(self.random.randbytes(1_500_000), maintype="application", subtype="zip",
                         filename=f"arhiva-{t}.zip")
        return m.as_bytes(), i, True

    def many_recipients(self, t):
        m, i, _ = self.head(t)
        del m["To"]
        m["To"] = ", ".join(f"Osoba {n} <osoba{n}@example.com>" for n in range(250))
        m["Cc"] = "Grupa: prvi@example.com, drugi@example.com;, \"Zarez, Ime\" <zarez@example.com>"
        m.set_content(self.text(t))
        return m.as_bytes(), i, False

    def calendar(self, t):
        m, i, _ = self.head(t)
        m.set_content(self.text(t))
        m.add_alternative("BEGIN:VCALENDAR\nVERSION:2.0\nBEGIN:VEVENT\nSUMMARY:Sastanak\nEND:VEVENT\n"
                          "END:VCALENDAR\n", subtype="calendar")
        return m.as_bytes(), i, True  # an invitation counts as a file

    def signed(self, t):
        raw = (f"From: a@example.com\nTo: b@example.com\nSubject: Potpisano {t}\n"
               f"Message-ID: <{t}@sig.example.com>\nMIME-Version: 1.0\n"
               "Content-Type: multipart/signed; protocol=\"application/pkcs7-signature\"; "
               "micalg=sha-256; boundary=\"sig\"\n\n--sig\nContent-Type: text/plain; charset=utf-8\n\n"
               f"Potpisan tekst {t}\n--sig\nContent-Type: application/pkcs7-signature; name=\"smime.p7s\"\n"
               "Content-Transfer-Encoding: base64\nContent-Disposition: attachment; filename=\"smime.p7s\"\n\n"
               "MIIBAAAA\n--sig--\n").encode()
        return raw, f"<{t}@sig.example.com>", True

    def not_mail(self, t):
        return f"ovo uopce nije poruka {t}\nnema zaglavlja\n".encode(), None, False

    def headers_only(self, t):
        return (f"Subject: Samo zaglavlje {t}\nMessage-ID: <{t}@head.example.com>\n").encode(), \
            f"<{t}@head.example.com>", False

    def odd_headers(self, t):
        raw = (f"fROM: a@example.com\nTO: b@example.com\nsubject: prvi {t}\nSubject: drugi naslov\n"
               f"MESSAGE-id:   <{t}@odd.example.com>  \nX-Dugo: " + "a" * 3000 + f"\nReceived: by x\n"
               f"Received: by y\n\nTijelo {t}\n").encode()
        return raw, f"<{t}@odd.example.com>", False

    def emoji(self, t):
        m, i, _ = self.head(t, subject=f"🎉 Čestitka 👨‍👩‍👧 {t} ✅")
        m.set_content(f"Sretno! 🎂 {t} ناجح 成功\n")
        return m.as_bytes(), i, False

    def no_subject(self, t):
        raw = (f"From: a@example.com\nTo: b@example.com\nMessage-ID: <{t}@nosub.example.com>\n\n"
               f"Bez naslova {t}\n").encode()
        return raw, f"<{t}@nosub.example.com>", False

    def bare_cr(self, t):
        raw = (f"From: a@example.com\r\nTo: b@example.com\r\nSubject: CR {t}\r\n"
               f"Message-ID: <{t}@cr.example.com>\r\n\r\nred\rjos\r\nkraj {t}\r\n").encode()
        return raw, f"<{t}@cr.example.com>", False


KINDS = [name for name in vars(Maker) if not name.startswith("_") and name not in ("head", "text")]
# Kinds whose bytes are sent as they are, line ends and all.
VERBATIM = {"bare_cr"}


def build(seed: int, count: int, kinds: list[str] | None = None) -> list[Mail]:
    maker = Maker(seed)
    kinds = kinds or KINDS
    mails = []
    for number in range(count):
        kind = kinds[number % len(kinds)]
        if kind == "big" and number >= len(kinds):
            kind = "plain"
        maker.number = number
        token = f"zq{seed}x{number}k"
        raw, message_id, attachment = getattr(maker, kind)(token)
        when = 1_790_000_000 - number * 9000
        mails.append(Mail(kind, raw if kind in VERBATIM else crlf(raw), token, message_id, attachment, when))
    return mails


def simple(seed: int, count: int) -> list[Mail]:
    """Plain small messages, for scenarios about something other than content."""
    return build(seed, count, ["plain"])


FOLDERS = [
    "Sent", "Računi", "Računi/2026", "Računi/2026/Đurđevac – šećer", "Posao & obitelj", "S razmakom na kraju",
    "Navodnici 'jedan'", "[Gmail]slično", "duboko/a/b/c/d/e/f", "ČĆŽŠĐ čćžšđ", "日本語", "100% #1 (kopija)",
    "inbox-malo", "Tocka.u.imenu", "S \"dvostrukim\" navodnicima", "Kosa\\crta",
]

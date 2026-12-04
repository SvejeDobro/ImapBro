"""A made-up IMAP server for what no tidy server does: Gmail's folders, a
server that rewrites what it is given, answers in an odd but legal shape,
folders that may not be opened, a connection dropped at a chosen command.

    server = FakeServer(log)                    # listens on a port of this machine
    server.add("INBOX")                         # folders, with LIST attributes
    server.put("INBOX", raw, flags={"\\Seen"})  # messages
    server.quirks.add("no_uidplus")             # how it misbehaves; see QUIRKS

It speaks without encryption (`account add --unencrypted`), takes any user
and password, and keeps everything in memory. Every command it is sent is
kept in `commands`, so a scenario can also say what the program must never
send. `snapshot()` and `folders()` answer as `kit.Mailbox` does, so the
shared checks work on it.
"""
from __future__ import annotations

import base64
import re
import socket
import threading
import time
from dataclasses import dataclass, field

from kit import HOST, Seen, sha256

QUIRKS = {
    "no_uidplus": "APPEND is answered without the UID the message got",
    "no_special_use": "LIST names no roles",
    "wrong_size": "RFC822.SIZE is not the size of what BODY[] gives",
    "rewrites": "an appended message is stored with a header of the server's added",
    "new_uidvalidity": "every folder has another UIDVALIDITY each time it is opened",
    "noise": "untagged lines nobody asked for come between the answers",
    "uid_last": "FETCH answers give the UID last and the flags after the body",
    "split_fetch": "FETCH answers give a message in two untagged lines",
    "literal_names": "LIST gives folder names as literals",
    "lowercase": "answers are written in lower case",
    "vanishing": "every third message that is listed is gone when it is fetched",
    "no_keywords": "APPEND with a flag that is not a system flag is refused",
    "no_create": "CREATE is refused",
    "login_disabled": "LOGIN is refused; the server says LOGINDISABLED",
    "slow": "every answer takes a moment",
}


@dataclass
class Message:
    raw: bytes
    flags: set
    date: str = "17-Jul-2026 12:00:00 +0000"


@dataclass
class Folder:
    attributes: tuple = ()
    uidvalidity: int = 1000
    uidnext: int = 1
    messages: dict = field(default_factory=dict)
    # Opening it is refused with these words.
    denied: str | None = None

    @property
    def selectable(self) -> bool:
        return "\\Noselect" not in self.attributes


class FakeServer:
    def __init__(self, log, delimiter: str | None = "/", quirks: tuple[str, ...] = ()):
        unknown = set(quirks) - set(QUIRKS)
        assert not unknown, unknown
        self.log = log
        self.delimiter = delimiter
        self.quirks = set(quirks)
        self.folders_: dict[str, Folder] = {}
        self.commands: list[str] = []
        self.unknown: list[str] = []
        # Close the connection, without a word, when the n-th command of
        # this name arrives: {"UID FETCH": 3}.
        self.drop_at: dict[str, int] = {}
        # As Gmail: no password is taken, only one of these access tokens,
        # each for the address it names (fakegoogle.py hands them out).
        self.tokens: dict[str, str] | None = None
        # As a server that knows its users: only these passwords are taken,
        # each for the user it is listed under (fakemailcow.py hands them
        # out). None takes any user and password.
        self.passwords: dict[str, set[str]] | None = None
        # Who got in, in order.
        self.logins: list[str] = []
        self._seen: dict[str, int] = {}
        self._lock = threading.RLock()
        self._listener = socket.socket()
        self._listener.bind((HOST, 0))
        self._listener.listen(16)
        self.port = self._listener.getsockname()[1]
        self._closed = False
        threading.Thread(target=self._accept, daemon=True).start()

    # ---- what a scenario does to it ----------------------------------------

    def add(self, name: str, *attributes: str, denied: str | None = None) -> Folder:
        with self._lock:
            folder = self.folders_.setdefault(name, Folder())
            folder.attributes = attributes
            folder.denied = denied
            folder.uidvalidity = 1000 + len(self.folders_)
            return folder

    def put(self, folder: str, raw: bytes, flags=(), date: str | None = None) -> int:
        with self._lock:
            box = self.folders_[folder]
            uid = box.uidnext
            box.uidnext += 1
            box.messages[uid] = Message(raw, set(flags), date or "17-Jul-2026 12:00:00 +0000")
            return uid

    def remove(self, folder: str, uid: int) -> None:
        with self._lock:
            del self.folders_[folder].messages[uid]

    def drop_folder(self, name: str) -> None:
        with self._lock:
            del self.folders_[name]

    def folders(self) -> list[str]:
        with self._lock:
            return [name for name, folder in self.folders_.items() if folder.selectable]

    def snapshot(self) -> dict[str, dict[int, Seen]]:
        with self._lock:
            return {name: {uid: Seen(sha256(m.raw), frozenset(m.flags), m.date, len(m.raw))
                           for uid, m in folder.messages.items()}
                    for name, folder in self.folders_.items() if folder.selectable}

    def sent(self, *names: str) -> list[str]:
        """The commands received whose name is one of `names`."""
        return [command for command in self.commands if command.split(" ", 1)[0] in names
                or " ".join(command.split(" ", 2)[:2]) in names]

    def forget(self) -> None:
        self.commands.clear()
        self.unknown.clear()
        self._seen.clear()

    def close(self) -> None:
        self._closed = True
        try:
            self._listener.close()
        except OSError:
            pass

    # ---- the conversation --------------------------------------------------

    def _accept(self) -> None:
        while not self._closed:
            try:
                connection, _ = self._listener.accept()
            except OSError:
                return
            threading.Thread(target=self._serve, args=(connection,), daemon=True).start()

    def _serve(self, connection: socket.socket) -> None:
        reader = connection.makefile("rb")
        selected: list[str | None] = [None]

        def send(text: str | bytes) -> None:
            data = text.encode() if isinstance(text, str) else text
            if "lowercase" in self.quirks and isinstance(text, str) and not text.startswith("+"):
                # Only the words of the protocol; names and data stay.
                head, _, rest = text.partition(" ")
                word, _, tail = rest.partition(" ")
                data = f"{head} {word.lower()}{' ' if tail else ''}{tail}".encode()
            if "slow" in self.quirks:
                time.sleep(0.05)
            connection.sendall(data + b"\r\n")

        try:
            capabilities = "IMAP4rev1" + ("" if "no_uidplus" in self.quirks else " UIDPLUS") \
                + ("" if "no_special_use" in self.quirks else " SPECIAL-USE") \
                + (" LOGINDISABLED" if "login_disabled" in self.quirks else "") \
                + (" AUTH=XOAUTH2" if self.tokens is not None else "")
            known = self.tokens is None and self.passwords is None
            send(f"* OK [CAPABILITY {capabilities}] made-up server ready")
            while True:
                line = reader.readline()
                if not line:
                    return
                text, literals = line.rstrip(b"\r\n").decode("utf-8", "replace"), []
                while True:
                    waiting = re.search(r"\{(\d+)(\+?)\}$", text)
                    if not waiting:
                        break
                    if not waiting[2]:
                        send("+ go on")
                    literals.append(reader.read(int(waiting[1])))
                    text = text[: waiting.start()] + f"\x00{len(literals) - 1}\x00" \
                        + reader.readline().rstrip(b"\r\n").decode("utf-8", "replace")
                tag, _, rest = text.partition(" ")
                name, _, arguments = rest.partition(" ")
                name = name.upper()
                if name == "UID":
                    verb, _, arguments = arguments.partition(" ")
                    name = "UID " + verb.upper()
                shown = f"{name} {arguments}".strip()
                self.commands.append(re.sub(r'^(LOGIN|AUTHENTICATE \S+) .*', r"\1 …", shown))
                if name == "AUTHENTICATE":
                    # XOAUTH2: the user and the token in one line. A refusal
                    # is one more line, which says why, and then the "no".
                    send("+ ")
                    said = base64.b64decode(reader.readline().strip() or b"").decode("utf-8", "replace")
                    told = re.fullmatch(r"user=(.*)\x01auth=Bearer (.*)\x01\x01", said)
                    if self.tokens is not None and told and self.tokens.get(told[2]) == told[1]:
                        known = True
                        self.logins.append(told[1])
                        send(f"{tag} OK {told[1]} authenticated (Success)")
                    else:
                        send("+ " + base64.b64encode(b'{"status":"400","schemes":"Bearer",'
                                                     b'"scope":"https://mail.google.com/"}').decode())
                        reader.readline()
                        send(f"{tag} NO [AUTHENTICATIONFAILED] Invalid credentials (Failure)")
                    continue
                if name == "LOGIN" and self.tokens is not None:
                    send(f"{tag} NO [ALERT] Application-specific password required")
                    continue
                if name == "LOGIN" and self.passwords is not None:
                    said = self._words(arguments, literals)
                    known = len(said) >= 2 and self._text(said[1]) in self.passwords.get(self._text(said[0]), ())
                elif not known and name not in ("CAPABILITY", "NOOP", "LOGOUT"):
                    send(f"{tag} BAD not signed in")
                    continue
                self._seen[name] = self._seen.get(name, 0) + 1
                if self.drop_at.get(name) == self._seen[name]:
                    self.log(f"fake: dropping the connection at {name} number {self._seen[name]}")
                    return
                with self._lock:
                    done = self._answer(tag, name, arguments, literals, selected, send, capabilities)
                if done:
                    return
        except OSError:
            pass
        finally:
            try:
                connection.close()
            except OSError:
                pass

    def _answer(self, tag, name, arguments, literals, selected, send, capabilities) -> bool:
        words = self._words(arguments, literals)
        noise = "noise" in self.quirks

        if name == "CAPABILITY":
            send(f"* CAPABILITY {capabilities}")
            send(f"{tag} OK done")
        elif name == "NOOP":
            send(f"{tag} OK nothing")
        elif name == "LOGOUT":
            send("* BYE see you")
            send(f"{tag} OK bye")
            return True
        elif name == "LOGIN":
            if "login_disabled" in self.quirks:
                send(f"{tag} NO [PRIVACYREQUIRED] LOGIN is switched off here")
            elif self.passwords is not None and (
                    len(words) < 2 or self._text(words[1]) not in self.passwords.get(self._text(words[0]), ())):
                send(f"{tag} NO [AUTHENTICATIONFAILED] Authentication failed.")
            else:
                if self.passwords is not None:
                    self.logins.append(self._text(words[0]))
                if noise:
                    send("* OK [ALERT] The server will be down for maintenance tonight.")
                send(f"{tag} OK [CAPABILITY {capabilities}] logged in")
        elif name in ("LIST", "LSUB"):
            for folder_name, folder in self.folders_.items():
                attributes = [a for a in folder.attributes
                              if "no_special_use" not in self.quirks or a in ("\\Noselect", "\\HasChildren",
                                                                              "\\HasNoChildren", "\\Noinferiors")]
                delimiter = "NIL" if self.delimiter is None else f'"{self.delimiter}"'
                head = f"* {name} ({' '.join(attributes)}) {delimiter} "
                if "literal_names" in self.quirks:
                    send(head.encode() + b"{%d}\r\n" % len(folder_name.encode()) + folder_name.encode())
                else:
                    send(head + self._quote(folder_name))
            send(f"{tag} OK listed")
        elif name == "STATUS":
            folder = self.folders_.get(words[0])
            if folder is None or not folder.selectable:
                send(f"{tag} NO [NONEXISTENT] no such folder")
            else:
                send(f"* STATUS {self._quote(words[0])} (MESSAGES {len(folder.messages)} "
                     f"UIDNEXT {folder.uidnext} UIDVALIDITY {folder.uidvalidity})")
                send(f"{tag} OK status")
        elif name in ("EXAMINE", "SELECT"):
            folder = self.folders_.get(words[0])
            if folder is None or not folder.selectable:
                selected[0] = None
                send(f"{tag} NO [NONEXISTENT] no such folder")
            elif folder.denied:
                selected[0] = None
                send(f"{tag} NO [NOPERM] {folder.denied}")
            else:
                if "new_uidvalidity" in self.quirks:
                    folder.uidvalidity += 1
                selected[0] = words[0]
                send(f"* {len(folder.messages)} EXISTS")
                send("* 0 RECENT")
                send("* FLAGS (\\Answered \\Flagged \\Deleted \\Seen \\Draft)")
                send(f"* OK [UIDVALIDITY {folder.uidvalidity}] valid")
                send(f"* OK [UIDNEXT {folder.uidnext}] next")
                send(f"{tag} OK [{'READ-ONLY' if name == 'EXAMINE' else 'READ-WRITE'}] opened")
        elif name in ("CLOSE", "UNSELECT"):
            selected[0] = None
            send(f"{tag} OK closed")
        elif name == "CREATE":
            if "no_create" in self.quirks:
                send(f"{tag} NO [NOPERM] folders cannot be made here")
            elif words[0] in self.folders_:
                send(f"{tag} NO [ALREADYEXISTS] it is there")
            else:
                self.add(words[0])
                send(f"{tag} OK created")
        elif name == "APPEND":
            folder = self.folders_.get(words[0])
            raw = next((word for word in words if isinstance(word, bytes)), b"")
            flags = set(re.findall(r"[\\$\w-]+", next((w for w in words[1:] if isinstance(w, str)
                                                         and w.startswith("(")), "")))
            date = next((w for w in words[1:] if isinstance(w, str) and re.match(r"\d\d?-\w{3}-\d{4}", w)), None)
            if folder is None or not folder.selectable:
                send(f"{tag} NO [TRYCREATE] no such folder")
            elif "no_keywords" in self.quirks and any(not flag.startswith("\\") for flag in flags):
                send(f"{tag} NO keywords are not kept here")
            else:
                if "rewrites" in self.quirks:
                    raw = b"X-Made-Up-Server: rewritten\r\n" + raw
                uid = self.put(words[0], raw, flags, date)
                code = "" if "no_uidplus" in self.quirks else f"[APPENDUID {folder.uidvalidity} {uid}] "
                send(f"{tag} OK {code}appended")
        elif name == "UID FETCH":
            folder = self.folders_.get(selected[0] or "")
            if folder is None:
                send(f"{tag} BAD no folder is open")
                return False
            uids = sorted(folder.messages)
            wanted = self._uid_set(words[0], uids)
            items = arguments.partition(" ")[2]
            for number, uid in enumerate(uids, 1):
                if uid not in wanted:
                    continue
                message = folder.messages[uid]
                body = "BODY" in items or "RFC822 " in items + " " or items.strip("()").split() == ["RFC822"]
                if body and "HEADER.FIELDS" not in items and "vanishing" in self.quirks and uid % 3 == 0:
                    continue
                if noise and number % 4 == 0:
                    send(f"* {number + 100} EXISTS")
                    send("* OK [ALERT] Your mailbox is nearly full.")
                parts: list[bytes] = []
                if "FLAGS" in items:
                    parts.append(f"FLAGS ({' '.join(sorted(message.flags))})".encode())
                if "RFC822.SIZE" in items:
                    size = len(message.raw) - message.raw.count(b"\r\n") if "wrong_size" in self.quirks \
                        else len(message.raw)
                    parts.append(f"RFC822.SIZE {size}".encode())
                if "INTERNALDATE" in items:
                    parts.append(f'INTERNALDATE "{message.date}"'.encode())
                fields = re.search(r"BODY(?:\.PEEK)?\[HEADER\.FIELDS \(([^)]*)\)\]", items)
                if fields:
                    names = [field_name.lower() for field_name in fields[1].split()]
                    head = message.raw.split(b"\r\n\r\n", 1)[0]
                    kept = b"".join(line + b"\r\n" for line in re.split(rb"\r\n(?![ \t])", head)
                                    if line.split(b":", 1)[0].decode("latin-1").lower() in names) + b"\r\n"
                    parts.append(f"BODY[HEADER.FIELDS ({fields[1]})] ".encode() + b"{%d}\r\n" % len(kept) + kept)
                elif body:
                    parts.append(b"BODY[] {%d}\r\n" % len(message.raw) + message.raw)
                uid_part = f"UID {uid}".encode()
                if "split_fetch" in self.quirks and len(parts) > 1:
                    send(b"* %d FETCH (" % number + b" ".join([uid_part, *parts[:1]]) + b")")
                    send(b"* %d FETCH (" % number + b" ".join([uid_part, *parts[1:]]) + b")")
                    continue
                ordered = [*reversed(parts), uid_part] if "uid_last" in self.quirks else [uid_part, *parts]
                send(b"* %d FETCH (" % number + b" ".join(ordered) + b")")
            send(f"{tag} OK fetched")
        else:
            self.unknown.append(f"{name} {arguments}".strip())
            send(f"{tag} BAD the made-up server does not know {name}")
        return False

    @staticmethod
    def _quote(name: str) -> str:
        return '"' + name.replace("\\", "\\\\").replace('"', '\\"') + '"'

    @staticmethod
    def _uid_set(text: str, uids: list[int]) -> set[int]:
        top = max(uids, default=0)
        wanted: set[int] = set()
        for part in str(text).split(","):
            low, _, high = part.partition(":")
            first = top if low == "*" else int(low)
            last = first if not high else (top if high == "*" else int(high))
            first, last = min(first, last), max(first, last)
            wanted.update(uid for uid in uids if first <= uid <= last)
        return wanted

    @staticmethod
    def _text(word) -> str:
        return word.decode("utf-8", "replace") if isinstance(word, bytes) else str(word)

    @staticmethod
    def _words(arguments: str, literals: list[bytes]) -> list:
        """The arguments of a command: atoms, quoted strings, lists as they
        were written, and literals as bytes (or as text where they are
        names)."""
        words: list = []
        position = 0
        while position < len(arguments):
            character = arguments[position]
            if character == " ":
                position += 1
            elif character == '"':
                end, text = position + 1, []
                while arguments[end] != '"':
                    if arguments[end] == "\\":
                        end += 1
                    text.append(arguments[end])
                    end += 1
                words.append("".join(text))
                position = end + 1
            elif character == "(":
                depth, end = 0, position
                while True:
                    depth += {"(": 1, ")": -1}.get(arguments[end], 0)
                    end += 1
                    if depth == 0:
                        break
                words.append(arguments[position:end])
                position = end
            elif character == "\x00":
                end = arguments.index("\x00", position + 1)
                literal = literals[int(arguments[position + 1:end])]
                # The first argument is always a name.
                words.append(literal.decode("utf-8", "replace") if not words else literal)
                position = end + 1
            else:
                end = position
                while end < len(arguments) and arguments[end] not in ' "(\x00':
                    end += 1
                words.append(arguments[position:end])
                position = end
        return words

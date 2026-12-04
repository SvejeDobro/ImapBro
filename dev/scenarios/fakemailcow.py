"""A stand-in for the API of a mailcow server, on this machine, answering as
the owner's server (mailcow 2026-11b) was seen to answer in December 2026.

    GET  /api/v1/get/status/version           {"version": …}
    GET  /api/v1/get/mailbox/all              the mailboxes; {} if there are none
    GET  /api/v1/get/app-passwd/all/<mailbox> its app passwords; {} if none
    POST /api/v1/add/app-passwd               {username, app_name, app_passwd, app_passwd2, active, protocols}
    POST /api/v1/delete/app-passwd            [id, …]
    GET  /api/v1/get/api-key/all              the server's keys, with their values; {} to a read-only key
    POST /api/v1/edit/api-key                 {items: [id], attr: {access}}

The key travels in X-API-Key. A wrong key gets 401, a read-only key that
writes gets 403, and a write that is let through gets 200 whether it
worked or not: what happened is in the answer's "type". Numbers come as
numbers in some places and as text in others, as on the real server.

An app password that allows IMAP is told to the made-up IMAP server
(fakeimap.py) the scenario gives, which then lets that mailbox in with it
and with nothing else. Every request is kept, so a scenario can say what
the program sent and what it must never send.

    imap = FakeServer(ctx.log); imap.passwords = {}
    cow = FakeMailcow(ctx, imap)
    cow.mailbox("ana@example.com", "Ana Anić", messages=120, bytes_=5_000_000)
    cow.keys[cow.key].access = "ro"       # a key that may only read
    cow.trouble = "down"                  # or "nonsense"; None is well
    cow.picky = True                      # app passwords must hold a sign
    cow.imap_ignores = True               # the mail server never learns of a password
"""
from __future__ import annotations

import json
import secrets
import threading
from dataclasses import dataclass, field
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


@dataclass
class Key:
    id: int
    access: str = "rw"
    service: bool = False


@dataclass
class AppPassword:
    id: int
    name: str
    password: str
    protocols: tuple[str, ...]


@dataclass
class Box:
    name: str
    active: bool = True
    imap: bool = True
    messages: int = 0
    bytes_: int = 0
    passwords: list[AppPassword] = field(default_factory=list)


class FakeMailcow:
    def __init__(self, ctx, imap=None):
        self.log = ctx.log
        self.imap = imap
        self.boxes: dict[str, Box] = {}
        self.key = "-".join(secrets.token_hex(3).upper() for _ in range(5))
        self.keys: dict[str, Key] = {self.key: Key(1)}
        # Every request: (method, path, body).
        self.asked: list[tuple[str, str, object]] = []
        self.trouble: str | None = None
        self.picky = False
        self.imap_ignores = False
        self._next = 1
        self._lock = threading.RLock()
        cow = self

        class Handler(BaseHTTPRequestHandler):
            def do_GET(self):
                self._serve("GET", None)

            def do_POST(self):
                raw = self.rfile.read(int(self.headers.get("Content-Length") or 0))
                try:
                    body = json.loads(raw or b"null")
                except ValueError:
                    body = None
                self._serve("POST", body)

            def _serve(self, method: str, body):
                path = self.path.removeprefix("/api/v1/")
                with cow._lock:
                    cow.asked.append((method, path, body))
                    cow.log(f"mailcow <- {method} {path} {cow._safe(body)}")
                    if cow.trouble == "down":
                        self.close_connection = True
                        self.connection.close()
                        return
                    if cow.trouble == "nonsense":
                        return self._raw(200, "text/html", b"<html>nginx</html>")
                    key = cow.keys.get(self.headers.get("X-API-Key") or "")
                    if key is None:
                        status, answer = 401, {"type": "error", "msg": "authentication failed"}
                    elif method == "POST" and key.access != "rw":
                        status, answer = 403, {"type": "error", "msg": "API read/write access denied"}
                    else:
                        status, answer = 200, cow._answer(method, path, body, key)
                    cow.log(f"mailcow -> {status} {cow._safe(answer)}")
                self._raw(status, "application/json", json.dumps(answer).encode())

            def _raw(self, status: int, kind: str, body: bytes):
                self.send_response(status)
                self.send_header("Content-Type", kind)
                self.send_header("Content-Length", str(len(body)))
                self.send_header("Connection", "close")
                self.end_headers()
                self.wfile.write(body)

            def log_message(self, *_):
                pass

        self._server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self._server.server_address[1]}"
        threading.Thread(target=self._server.serve_forever, daemon=True).start()
        ctx.closing.append(self.close)

    def close(self) -> None:
        self._server.shutdown()
        self._server.server_close()

    # ---- what a scenario does to it ----------------------------------------

    def mailbox(self, address: str, name: str = "", **how) -> Box:
        with self._lock:
            self.boxes[address] = Box(name, **how)
            return self.boxes[address]

    def another_key(self, access: str = "rw", service: bool = False) -> str:
        with self._lock:
            key = "-".join(secrets.token_hex(3).upper() for _ in range(5))
            self.keys[key] = Key(len(self.keys) + 1, access, service)
            return key

    def passwords(self, address: str) -> list[AppPassword]:
        with self._lock:
            return list(self.boxes[address].passwords)

    def writes(self) -> list[tuple[str, object]]:
        """The requests that could change something."""
        with self._lock:
            return [(path, body) for method, path, body in self.asked if method == "POST"]

    def told(self) -> str:
        """Everything the server was sent, as one text."""
        with self._lock:
            return json.dumps(self.asked)

    # ---- the server ---------------------------------------------------------

    def _safe(self, value):
        """A request or an answer for the log: no key and no password is
        written out, even made-up ones."""
        text = json.dumps(value)
        for key in self.keys:
            text = text.replace(key, "<key>")
        for box in self.boxes.values():
            for password in box.passwords:
                text = text.replace(password.password, "<password>")
        if isinstance(value, dict) and "app_passwd" in value:
            text = text.replace(str(value["app_passwd"]), "<password>")
        return text[:300]

    def _sync_imap(self) -> None:
        if self.imap is None or self.imap.passwords is None or self.imap_ignores:
            return
        self.imap.passwords = {
            address: {password.password for password in box.passwords if "imap_access" in password.protocols}
            for address, box in self.boxes.items()
        }

    def _answer(self, method: str, path: str, body, key: Key):
        if method == "GET" and path == "get/status/version":
            return {"version": "2026-11b"}
        if method == "GET" and path.startswith("get/mailbox/all"):
            # Whatever domain is named, the real server lists them all.
            return [{
                "username": address, "active": int(box.active), "active_int": int(box.active),
                "domain": address.split("@")[1], "name": box.name, "local_part": address.split("@")[0],
                "quota": 5242880000, "messages": box.messages, "quota_used": str(box.bytes_),
                "attributes": {"imap_access": "1" if box.imap else "0", "smtp_access": "1", "pop3_access": "1"},
                "authsource": "mailcow",
            } for address, box in self.boxes.items()] or {}
        if method == "GET" and path.startswith("get/app-passwd/all/"):
            box = self.boxes.get(path.rsplit("/", 1)[1])
            return [{
                "id": password.id, "name": password.name, "mailbox": path.rsplit("/", 1)[1], "active": 1,
                "imap_access": int("imap_access" in password.protocols),
                "smtp_access": int("smtp_access" in password.protocols),
            } for password in (box.passwords if box else [])] or {}
        if method == "GET" and path == "get/api-key/all":
            if key.access != "rw":
                return {}
            return [{"id": str(known.id), "description": "a key", "access": known.access, "api_key": value,
                     "allow_from": [], "skip_ip_check": 1, "service": int(known.service), "active": 1}
                    for value, known in self.keys.items()]
        if method == "POST" and path == "add/app-passwd":
            box = self.boxes.get(body.get("username")) if isinstance(body, dict) else None
            if box is None:
                return [{"type": "danger", "log": ["app_passwd", "add"], "msg": "access_denied"}]
            password = body.get("app_passwd")
            if not isinstance(password, str) or password != body.get("app_passwd2"):
                return [{"type": "danger", "log": ["app_passwd", "add"], "msg": "password_mismatch"}]
            if self.picky and (password.isalnum() or len(password) < 12):
                return [{"type": "danger", "log": ["app_passwd", "add"], "msg": ["password_complexity"]}]
            box.passwords.append(AppPassword(self._next, str(body.get("app_name")), password,
                                             tuple(body.get("protocols") or ())))
            self._next += 1
            self._sync_imap()
            return [{"type": "success", "log": ["app_passwd", "add"], "msg": "app_passwd_added"}]
        if method == "POST" and path == "delete/app-passwd":
            said = []
            for wanted in body if isinstance(body, list) else []:
                found = False
                for box in self.boxes.values():
                    kept = [password for password in box.passwords if str(password.id) != str(wanted)]
                    found = found or len(kept) != len(box.passwords)
                    box.passwords = kept
                said.append({"type": "success", "msg": ["app_passwd_removed", str(wanted)]} if found
                            else {"type": "danger", "msg": "app_passwd_id_invalid"})
            self._sync_imap()
            return said
        if method == "POST" and path == "edit/api-key":
            items = body.get("items") if isinstance(body, dict) else None
            access = (body.get("attr") or {}).get("access") if isinstance(body, dict) else None
            changed = [known for known in self.keys.values() if str(known.id) in map(str, items or [])]
            if not changed or access not in ("ro", "rw") or any(known.service for known in changed):
                return [{"type": "danger", "msg": "access_denied"}]
            for known in changed:
                known.access = access
            return [{"type": "success", "msg": ["api_key_edited"]}]
        return {"type": "error", "msg": "route not found"}

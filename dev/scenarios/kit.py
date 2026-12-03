"""What a scenario works with: scratch mailboxes on the test Dovecot, scratch
archives driven through the `imapbro` program, a proxy that breaks
connections, and checks that are written to the scenario's log.

Nothing here touches real mail: every mailbox is an invented user of the
test container, every archive a new directory under target/scenarios.
"""
from __future__ import annotations

import base64
import contextlib
import ctypes
import hashlib
import imaplib
import json
import os
import re
import shutil
import socket
import sqlite3
import ssl
import subprocess
import threading
import time
import traceback
from dataclasses import dataclass, field
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
PROGRAM = ROOT / "target" / "debug" / "imapbro.exe"
# The same program built with its test hooks, beside the app with its driver.
HOOKED = ROOT / "target" / "driver" / "debug" / "imapbro.exe"
HOST = "127.0.0.1"
TLS_PORT = 31993
PASSWORD = "tajna123"
SERVICE = "ImapBro"


@dataclass
class Server:
    """One of the test servers of dev/docker-compose.yml."""
    name: str
    port: int
    password: str
    # TLS with the server's own certificate, or no encryption at all.
    secure: bool
    # What a user name ends with.
    domain: str
    # The port users are made through, for a server that wants them made.
    management: int | None = None
    # Whether a wrong password is refused; the Cyrus test server takes any.
    checks_password: bool = True
    made: set = field(default_factory=set)

    def options(self) -> list[str]:
        """What `account add` needs to reach it."""
        return ["--accept-invalid-certs"] if self.secure else ["--unencrypted"]

    def make(self, user: str) -> None:
        if self.management is None or user in self.made:
            return
        import urllib.request
        request = urllib.request.Request(
            f"http://{HOST}:{self.management}/api/{user}", method="PUT",
            data=b'{"mailboxes":[{"name":"INBOX","subscribed":true}]}',
            headers={"Content-Type": "application/json"})
        urllib.request.urlopen(request, timeout=60).close()
        self.made.add(user)

    def connect(self, port: int | None = None) -> imaplib.IMAP4:
        if not self.secure:
            return imaplib.IMAP4(HOST, port or self.port)
        context = ssl.create_default_context()
        context.check_hostname = False
        context.verify_mode = ssl.CERT_NONE
        return imaplib.IMAP4_SSL(HOST, port or self.port, ssl_context=context)


SERVERS = {
    "dovecot": Server("dovecot", TLS_PORT, PASSWORD, True, "@example.com"),
    "cyrus": Server("cyrus", 32143, "x", False, "", management=32001, checks_password=False),
}
# The server the scenarios run against; run.py sets it.
SERVER = SERVERS["dovecot"]

imaplib._MAXLINE = 50_000_000


class Failed(Exception):
    """A scenario cannot go on."""


def sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest().upper()


def mutf7(name: str) -> str:
    """A folder name as IMAP writes it (modified UTF-7)."""
    out, run = [], []

    def flush() -> None:
        if run:
            raw = "".join(run).encode("utf-16-be")
            out.append("&" + base64.b64encode(raw).decode().rstrip("=").replace("/", ",") + "-")
            run.clear()

    for char in name:
        if 0x20 <= ord(char) <= 0x7E:
            flush()
            out.append("&-" if char == "&" else char)
        else:
            run.append(char)
    flush()
    return "".join(out)


def quoted(folder: str) -> str:
    return '"' + folder.replace("\\", "\\\\").replace('"', '\\"') + '"'


@dataclass
class Seen:
    """One message as the server has it."""
    hash: str
    flags: frozenset
    internal_date: str
    size: int


class Mailbox:
    """A mailbox on the test server, spoken to directly, as the truth the
    archive is compared with."""

    def __init__(self, user: str, log, port: int | None = None):
        self.user = user
        self.log = log
        self.imap = SERVER.connect(port)
        self.imap.login(user, SERVER.password)

    def close(self) -> None:
        try:
            self.imap.logout()
        except Exception:
            pass

    def _ok(self, what: str, answer) -> list:
        status, data = answer
        if status != "OK":
            raise Failed(f"server refused {what}: {status} {data!r}")
        return data

    def folders(self) -> list[str]:
        """Names as the server sends them, without \\Noselect ones."""
        names = []
        for line in self._ok("LIST", self.imap.list('""', "*")):
            if line is None:
                continue
            if isinstance(line, tuple):  # a name sent as a literal
                flags, name = line[0].decode(), line[1].decode()
            else:
                text = line.decode()
                found = re.match(r'\((?P<flags>[^)]*)\) (?:"[^"]*"|NIL) (?P<name>.*)$', text)
                flags, name = found["flags"], found["name"]
                if name.startswith('"'):
                    name = name[1:-1].replace('\\"', '"').replace("\\\\", "\\")
            if "\\Noselect" not in flags:
                names.append(name)
        return names

    def create(self, folder: str, must: bool = True) -> None:
        """`must` is False for a name the server may refuse."""
        self.log(f"server: create {folder}")
        answer = self.imap.create(quoted(folder))
        if must:
            self._ok(f"CREATE {folder}", answer)
        elif answer[0] != "OK":
            self.log(f"server: would not create {folder}: {answer[1]!r}")

    def delete_folder(self, folder: str) -> None:
        self.log(f"server: delete folder {folder}")
        self.imap.unselect() if self.imap.state == "SELECTED" else None
        self._ok(f"DELETE {folder}", self.imap.delete(quoted(folder)))

    def rename(self, old: str, new: str) -> None:
        self.log(f"server: rename {old} -> {new}")
        self.imap.unselect() if self.imap.state == "SELECTED" else None
        self._ok("RENAME", self.imap.rename(quoted(old), quoted(new)))

    def append(self, folder: str, raw: bytes, flags: str = "", when: float | None = None) -> bool:
        """False if the server would not take the message."""
        date = imaplib.Time2Internaldate(when if when is not None else 1_793_000_000)
        try:
            status, data = self.imap.append(quoted(folder), f"({flags})" if flags else "", date, raw)
        except imaplib.IMAP4.error as error:
            self.log(f"server: append to {folder} refused: {error}")
            return False
        if status != "OK":
            self.log(f"server: append to {folder} refused: {data!r}")
        return status == "OK"

    def uidvalidity(self, folder: str) -> int:
        data = self._ok("STATUS", self.imap.status(quoted(folder), "(UIDVALIDITY)"))
        return int(re.search(rb"UIDVALIDITY (\d+)", data[-1] if isinstance(data[-1], bytes) else data[-1][0])[1])

    def messages(self, folder: str) -> dict[int, Seen]:
        self._ok(f"EXAMINE {folder}", self.imap.select(quoted(folder), readonly=True))
        bodies: dict[int, bytes] = {}
        for part in self._ok("FETCH", self.imap.uid("FETCH", "1:*", "(UID BODY.PEEK[])")):
            if isinstance(part, tuple):
                bodies[int(re.search(rb"UID (\d+)", part[0])[1])] = part[1]
        found: dict[int, Seen] = {}
        for part in self._ok("FETCH", self.imap.uid("FETCH", "1:*", "(UID FLAGS INTERNALDATE)")):
            if not isinstance(part, bytes):
                continue
            uid = re.search(rb"UID (\d+)", part)
            if not uid or int(uid[1]) not in bodies:
                continue
            flags = re.search(rb"FLAGS \(([^)]*)\)", part)[1].decode().split()
            date = re.search(rb'INTERNALDATE "([^"]*)"', part)[1].decode()
            raw = bodies[int(uid[1])]
            found[int(uid[1])] = Seen(sha256(raw), frozenset(f for f in flags if f != "\\Recent"), date, len(raw))
        self.imap.unselect()
        return found

    def snapshot(self) -> dict[str, dict[int, Seen]]:
        return {folder: self.messages(folder) for folder in self.folders()}

    def _select(self, folder: str) -> None:
        self._ok(f"SELECT {folder}", self.imap.select(quoted(folder)))

    def set_flags(self, folder: str, uid: int, flags: str, add: bool = True) -> None:
        self.log(f"server: {'+' if add else '-'}flags {flags} on {folder} uid {uid}")
        self._select(folder)
        self._ok("STORE", self.imap.uid("STORE", str(uid), "+FLAGS" if add else "-FLAGS", f"({flags})"))
        self.imap.unselect()

    def expunge(self, folder: str, uids: list[int]) -> None:
        if not uids:
            return
        self.log(f"server: delete from {folder} uids {uids}")
        self._select(folder)
        self._ok("STORE", self.imap.uid("STORE", ",".join(map(str, uids)), "+FLAGS", "(\\Deleted)"))
        self._ok("EXPUNGE", self.imap.expunge())
        self.imap.unselect()

    def move(self, folder: str, uids: list[int], to: str) -> None:
        if not uids:
            return
        self.log(f"server: move {folder} uids {uids} -> {to}")
        self._select(folder)
        self._ok("MOVE", self.imap.uid("MOVE", ",".join(map(str, uids)), quoted(to)))
        self.imap.unselect()


class Proxy:
    """Stands between the program and the server and can break a connection.

    `fault` is None (pass everything) or a dict: `cut_down`/`cut_up` close
    both sides after that many bytes from the server / to the server,
    `stall_down` stops passing server bytes after that many but keeps the
    connection open, `connection` limits the fault to the n-th connection
    made since the fault was set (1 is the first).
    """

    def __init__(self, target_port: int | None = None):
        self.target_port = target_port or SERVER.port
        self.fault: dict | None = None
        self.connections = 0
        self.down_bytes: list[int] = []
        self._listener = socket.socket()
        self._listener.bind((HOST, 0))
        self._listener.listen(32)
        self.port = self._listener.getsockname()[1]
        self._open: list[socket.socket] = []
        self._closed = False
        threading.Thread(target=self._accept, daemon=True).start()

    def set(self, **fault) -> None:
        self.fault = fault or None
        self.connections = 0
        self.down_bytes = []

    def close(self) -> None:
        self._closed = True
        for sock in [self._listener, *self._open]:
            try:
                sock.close()
            except OSError:
                pass

    def _accept(self) -> None:
        while not self._closed:
            try:
                client, _ = self._listener.accept()
            except OSError:
                return
            self.connections += 1
            number = self.connections
            self.down_bytes.append(0)
            fault = self.fault
            if fault and fault.get("connection", number) != number:
                fault = None
            try:
                server = socket.create_connection((HOST, self.target_port))
            except OSError:
                client.close()
                continue
            self._open += [client, server]
            stop = threading.Event()
            for source, sink, down in ((server, client, True), (client, server, False)):
                threading.Thread(target=self._pump, args=(source, sink, down, fault, number, stop),
                                 daemon=True).start()

    def _pump(self, source, sink, down, fault, number, stop) -> None:
        passed = 0
        limit = (fault or {}).get("cut_down" if down else "cut_up")
        stall = (fault or {}).get("stall_down") if down else None
        try:
            while not stop.is_set():
                data = source.recv(65536)
                if not data:
                    break
                if stall is not None and passed + len(data) > stall:
                    sink.sendall(data[: stall - passed])
                    stop.wait(600)
                    break
                if limit is not None and passed + len(data) > limit:
                    sink.sendall(data[: limit - passed])
                    break
                sink.sendall(data)
                passed += len(data)
                if down:
                    self.down_bytes[number - 1] = passed
        except OSError:
            pass
        stop.set()
        for sock in (source, sink):
            try:
                sock.close()
            except OSError:
                pass


class _Counters(ctypes.Structure):
    _fields_ = [("cb", ctypes.c_ulong), ("PageFaultCount", ctypes.c_ulong),
                *((name, ctypes.c_size_t) for name in (
                    "PeakWorkingSetSize", "WorkingSetSize", "QuotaPeakPagedPoolUsage", "QuotaPagedPoolUsage",
                    "QuotaPeakNonPagedPoolUsage", "QuotaNonPagedPoolUsage", "PagefileUsage",
                    "PeakPagefileUsage"))]


def peak_memory(process: subprocess.Popen) -> float:
    """The most memory a program that has ended held at once, in megabytes;
    asked of Windows while the handle of the process is still open."""
    psapi = ctypes.WinDLL("psapi")
    psapi.GetProcessMemoryInfo.argtypes = [ctypes.c_void_p, ctypes.POINTER(_Counters), ctypes.c_ulong]
    counters = _Counters()
    counters.cb = ctypes.sizeof(_Counters)
    if not psapi.GetProcessMemoryInfo(int(process._handle), ctypes.byref(counters), counters.cb):
        raise Failed("Windows would not say how much memory the program held")
    return counters.PeakWorkingSetSize / 2**20


@dataclass
class Ran:
    code: int
    out: str
    err: str
    seconds: float
    # The most memory the program held at once, in megabytes.
    peak_mb: float = 0.0

    @property
    def text(self) -> str:
        return self.out + self.err


class Archive:
    """A scratch archive, changed only through the program."""

    def __init__(self, ctx: "Context", path: Path):
        self.ctx = ctx
        self.path = path
        # The program that works on it; a scenario may name the build with
        # the test hooks (HOOKED) instead.
        self.program = PROGRAM

    def start(self, *arguments: str) -> subprocess.Popen:
        self.ctx.log("$ imapbro " + " ".join(map(str, arguments)) + "   (started)")
        return subprocess.Popen([str(self.program), *map(str, arguments)], env=self.ctx.env,
                                stdout=subprocess.PIPE, stderr=subprocess.PIPE)

    def run(self, *arguments: str, ok: bool | None = True, timeout: float = 600) -> Ran:
        """Runs the program. `ok` says what is expected: True for exit code
        0, False for any other, None for either."""
        began = time.monotonic()
        with subprocess.Popen([str(self.program), *map(str, arguments)], env=self.ctx.env,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE) as process:
            try:
                out, err = process.communicate(timeout=timeout)
                code = process.returncode
            except subprocess.TimeoutExpired:
                process.kill()
                out, err = process.communicate()
                code, err = -999, err + b"\n(killed: no end in sight)"
            peak = peak_memory(process)
        ran = Ran(code, out.decode("utf-8", "replace"), err.decode("utf-8", "replace"),
                  time.monotonic() - began, peak)
        self.ctx.log(f"$ imapbro {' '.join(map(str, arguments))}   -> {ran.code} in {ran.seconds:.1f} s, "
                     f"{ran.peak_mb:.0f} MB")
        for line in ran.text.splitlines()[:60]:
            self.ctx.log("    " + line)
        if "panicked" in ran.err:
            self.ctx.check(False, f"no panic in `{arguments[0]}`", ran.err.strip()[-300:])
        if code == -999:
            raise Failed(f"`imapbro {arguments[0]}` did not finish in {timeout} s")
        if ok is not None and (ran.code == 0) != ok:
            raise Failed(f"`imapbro {' '.join(map(str, arguments))}` ended with {ran.code}: "
                         f"{ran.text.strip()[-400:]}")
        return ran

    def init(self) -> "Archive":
        self.run("init", self.path)
        return self

    def add_account(self, user: str, name: str | None = None, port: int | None = None) -> int:
        port = port or SERVER.port
        ran = self.run("account", "add", self.path, "--name", name or user.split("@")[0],
                       "--host", HOST, "--port", port, "--username", user, *SERVER.options())
        self.ctx.credentials.add(f"{user}@{HOST}:{port}")
        return int(re.search(r"Added account (\d+)", ran.out)[1])

    def take_all(self, account: int) -> None:
        self.run("folders", self.path, account)
        self.run("select", self.path, account, "--all")

    def sync(self, **how) -> Ran:
        return self.run("sync", self.path, **how)

    def db(self):
        """The database, read only, and closed again: an open handle would
        keep the program from replacing the file."""
        return contextlib.closing(sqlite3.connect(f"file:{self.path.as_posix()}/archive.db?mode=ro", uri=True))

    def locations(self, account: int) -> dict[str, list[dict]]:
        """Per folder path, what the archive knows of it."""
        with self.db() as db:
            folders = {row[0]: {"path": row[1], "selected": row[2], "uidvalidity": row[3], "gone": row[4],
                                "rows": []}
                       for row in db.execute(
                           "SELECT id, path, selected, uidvalidity, gone_at FROM folders WHERE account_id = ?",
                           (account,))}
            for folder, validity, uid, digest, flags, date, gone in db.execute(
                    "SELECT folder_id, uidvalidity, uid, hex(message_hash), flags, internal_date, gone_at "
                    "FROM locations WHERE folder_id IN (SELECT id FROM folders WHERE account_id = ?)", (account,)):
                folders[folder]["rows"].append({"uidvalidity": validity, "uid": uid, "hash": digest,
                                                "flags": frozenset(flags.split()), "date": date, "gone": gone})
        return {entry["path"]: entry for entry in folders.values()}

    def hashes(self) -> set[str]:
        with self.db() as db:
            return {row[0] for row in db.execute("SELECT hex(hash) FROM messages")}

    def last_run(self, account: int) -> dict:
        with self.db() as db:
            db.row_factory = sqlite3.Row
            row = db.execute("SELECT * FROM sync_log WHERE account_id = ? ORDER BY id DESC",
                             (account,)).fetchone()
            return dict(row) if row else {}

    def exported(self, *arguments: str) -> dict[str, list[str]]:
        """Exports as .eml files and returns the hashes per directory."""
        self.ctx.counter += 1
        out = self.ctx.dir / f"export-{self.ctx.counter}"
        self.run("export", self.path, out, *arguments)
        found: dict[str, list[str]] = {}
        for file in out.rglob("*.eml"):
            found.setdefault(file.parent.relative_to(out).as_posix(), []).append(sha256(file.read_bytes()))
        return found


@dataclass
class Check:
    ok: bool
    what: str
    detail: str = ""
    known: bool = False


class Context:
    """One run of one scenario."""

    def __init__(self, name: str, seed: int, out: Path):
        self.name = name
        self.seed = seed
        self.dir = out
        if out.exists():
            shutil.rmtree(out)
        out.mkdir(parents=True)
        self._log = open(out / "log.txt", "w", encoding="utf-8")
        self._began = time.monotonic()
        self.checks: list[Check] = []
        self.credentials: set[str] = set()
        self.counter = 0
        self._mailboxes: list[Mailbox] = []
        self._proxies: list[Proxy] = []
        self.windows: list = []
        # Things to call when the scenario ends.
        self.closing: list = []
        self._stamp = f"{int(time.time()) % 100000:05d}{os.getpid() % 1000:03d}"
        self.env = dict(os.environ)
        for variable in list(self.env):
            if variable.startswith("IMAPBRO_"):
                del self.env[variable]
        self.env.update(IMAPBRO_PASSWORD=SERVER.password, IMAPBRO_NO_OPEN="1", IMAPBRO_LANG="en",
                        IMAPBRO_SETTINGS=str(out / "settings.json"), NO_COLOR="1",
                        # Never the registration with Google this machine may have.
                        IMAPBRO_GOOGLE_OAUTH=str(out / "no-registration.json"),
                        # A license of the scenario's own, for the builds
                        # with the test hooks: never one that is on this
                        # machine, and never another scenario's.
                        IMAPBRO_TEST_LICENSE=self.license_entry())
        self.credentials.add(self.env["IMAPBRO_TEST_LICENSE"])

    def license_entry(self, computer: str = "") -> str:
        """The name a license is kept under in the credential store; each
        `computer` has its own, as each real computer would."""
        return f"sc-license-{self.name}{computer}-{self._stamp}-{self.seed}"

    def log(self, line: str) -> None:
        self._log.write(f"{time.monotonic() - self._began:8.2f}  {line}\n")
        self._log.flush()

    def check(self, ok: bool, what: str, detail: str = "") -> bool:
        self.checks.append(Check(bool(ok), what, "" if ok else str(detail)))
        self.log(("ok    " if ok else "FAIL  ") + what + ("" if ok else f"\n          {detail}"))
        return bool(ok)

    def known(self, ok: bool, what: str, detail: str = "") -> bool:
        """A check of something the program is known not to do yet. It is
        reported, and does not fail the run; when it starts to hold, make it
        a `check`."""
        self.checks.append(Check(bool(ok), what, "" if ok else str(detail), known=True))
        self.log(("ok    (was a known gap) " if ok else "KNOWN ") + what + ("" if ok else f" -- {detail}"))
        return bool(ok)

    def equal(self, actual, expected, what: str) -> bool:
        return self.check(actual == expected, what, f"expected {expected!r}, got {actual!r}")

    def user(self, label: str = "a") -> str:
        user = f"sc-{self.name}-{label}-{self._stamp}-{self.seed}{SERVER.domain}".lower()
        SERVER.make(user)
        return user

    def mailbox(self, user: str) -> Mailbox:
        box = Mailbox(user, self.log)
        self._mailboxes.append(box)
        return box

    def archive(self, label: str = "archive") -> Archive:
        return Archive(self, self.dir / label).init()

    def archive_at(self, path: Path) -> Archive:
        """An archive something else made, to look into."""
        return Archive(self, path)

    def proxy(self) -> Proxy:
        proxy = Proxy()
        self._proxies.append(proxy)
        return proxy

    def finish(self) -> None:
        for window in self.windows:
            window.close()
        for box in self._mailboxes:
            box.close()
        for proxy in self._proxies:
            proxy.close()
        for close in self.closing:
            close()
        for entry in sorted(self.credentials):
            for target in (f"{entry}.{SERVICE}", f"{entry} (OAuth2).{SERVICE}"):
                # As one string: cmdkey wants the quotes round the name, not
                # round the whole argument, when the name has a space in it.
                subprocess.run(f'cmdkey /delete:"{target}"', capture_output=True)
        # With many scenarios ending at once the store now and then keeps
        # an entry it was asked to delete; ask again for what is still there.
        for _ in range(3):
            listed = subprocess.run("cmdkey /list", capture_output=True, text=True, errors="replace").stdout
            left = [entry for entry in self.credentials if f"={entry}" in listed]
            if not left:
                break
            time.sleep(0.5)
            for entry in left:
                for target in (f"{entry}.{SERVICE}", f"{entry} (OAuth2).{SERVICE}"):
                    subprocess.run(f'cmdkey /delete:"{target}"', capture_output=True)
        self._log.close()


# ---- checks shared by scenarios -------------------------------------------

def mirror(ctx: Context, archive: Archive, account: int, box: Mailbox, what: str = "",
           only: set[str] | None = None) -> None:
    """The archive's view of every archived folder that still exists is what
    the server has: the same UIDs, the same bytes, the same flags."""
    server = box.snapshot()
    known = archive.locations(account)
    label = f" ({what})" if what else ""
    for path, entry in sorted(known.items()):
        if only is not None and path not in only:
            continue
        ctx.equal(entry["gone"] is not None, path not in server,
                  f"{path}: the archive knows whether the server still has the folder{label}")
        if path not in server:
            live = [row["uid"] for row in entry["rows"] if row["gone"] is None]
            ctx.check(not live, f"{path}: mail of a folder that left the server is marked as gone from it{label}",
                      live[:10])
            continue
        if not entry["selected"]:
            continue
        live = {row["uid"]: row for row in entry["rows"]
                if row["gone"] is None and row["uidvalidity"] == entry["uidvalidity"]}
        there = server[path]
        ctx.equal(sorted(live), sorted(there), f"{path}: the archive has the server's UIDs{label}")
        wrong = [uid for uid in live.keys() & there.keys() if live[uid]["hash"] != there[uid].hash]
        ctx.check(not wrong, f"{path}: every message is byte for byte the server's{label}", f"uids {wrong[:10]}")
        flags = [(uid, sorted(live[uid]["flags"]), sorted(there[uid].flags))
                 for uid in live.keys() & there.keys() if live[uid]["flags"] != there[uid].flags]
        ctx.check(not flags, f"{path}: flags are the server's{label}", flags[:5])
    missing = sorted(path for path in server if path not in known)
    ctx.check(not missing or only is not None, f"every folder of the server is known{label}", missing)


def memory_of(pid: int) -> tuple[float, float]:
    """The memory that is a process's own and that of everything it
    started, in megabytes: the app, and the processes of its web view."""
    listed = subprocess.run(
        ["powershell", "-NoProfile", "-Command", "Get-CimInstance Win32_Process | Select-Object ProcessId,"
         "ParentProcessId,PrivatePageCount | ConvertTo-Json -Compress"], capture_output=True, text=True).stdout
    processes = json.loads(listed)
    own = next((p["PrivatePageCount"] for p in processes if p["ProcessId"] == pid), 0)
    family, started = {pid}, 0
    for _ in range(6):
        for process in processes:
            if process["ParentProcessId"] in family and process["ProcessId"] not in family:
                family.add(process["ProcessId"])
                started += process["PrivatePageCount"]
    return own / 2**20, started / 2**20


@contextlib.contextmanager
def full_disk(ctx: Context, packs: int | None = None, database: int | None = None):
    """While this holds, the program (built with its test hooks) runs as on
    a disk with room for `packs` more bytes of records, or a database that
    can grow by `database` pages."""
    if packs is not None:
        ctx.env["IMAPBRO_TEST_DISK_BYTES"] = str(packs)
    if database is not None:
        ctx.env["IMAPBRO_TEST_DB_PAGES"] = str(database)
    try:
        yield
    finally:
        ctx.env.pop("IMAPBRO_TEST_DISK_BYTES", None)
        ctx.env.pop("IMAPBRO_TEST_DB_PAGES", None)


def sound(ctx: Context, archive: Archive, what: str = "") -> None:
    """`verify` finds nothing wrong."""
    ran = archive.run("verify", archive.path, ok=None)
    ctx.check(ran.code == 0, f"verify passes{' (' + what + ')' if what else ''}", ran.text.strip()[-300:])


def run_scenario(name: str, function, seed: int, out: Path) -> tuple[Context, str | None]:
    ctx = Context(name, seed, out)
    error = None
    try:
        function(ctx)
    except Failed as failed:
        error = str(failed)
    except Exception:
        error = traceback.format_exc()
    if error:
        ctx.log("STOPPED: " + error)
    try:
        ctx.finish()
    except Exception:
        pass
    return ctx, error

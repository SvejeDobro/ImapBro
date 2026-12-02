"""The app's window, worked by name through its test driver
(crates/imapbro-app/src/driver.rs; build with `--features test-driver`).

    app = Window(ctx, archive_dir)      # starts the app
    app.click("accounts")               # a button, by the name the view gave it
    app.fill("field:Password", "…")     # click a field, select all, type
    app.wait(lambda s: "accounts" in s.said("over"), "the accounts screen")
    app.said("status")                  # what the window says under a key

Nothing here moves the real pointer or needs the window in front.
"""
from __future__ import annotations

import ctypes
import json
import socket
import subprocess
import time
from pathlib import Path

from kit import ROOT, Context, Failed

PROGRAM = ROOT / "target" / "driver" / "debug" / "imapbro-app.exe"


class State:
    def __init__(self, raw: dict):
        self.raw = raw
        self.spots: dict[str, list[float]] = raw["spots"]
        self.frame: int = raw["frame"]

    def said(self, key: str) -> list[str]:
        return self.raw["said"].get(key, [])

    def one(self, key: str) -> str:
        return (self.said(key) or [""])[0]

    def has(self, spot: str) -> bool:
        return spot in self.spots

    def rows(self, key: str) -> list[list[str]]:
        """What was said under `key`, each once and split at the bars. (A
        list draws its first row more than once, to measure it.)"""
        return [text.split("|") for text in dict.fromkeys(self.said(key))]

    def find(self, key: str, column: int, value: str) -> list[str]:
        """The row said under `key` whose `column` is `value`."""
        for row in self.rows(key):
            if len(row) > column and row[column] == value:
                return row
        raise KeyError(f"no {key} with {value!r}")

    def __str__(self) -> str:
        return json.dumps({"said": self.raw["said"], "spots": sorted(self.spots)}, ensure_ascii=False)


class Window:
    def __init__(self, ctx: Context, archive: Path | None = None, *arguments: str, language: str = "en",
                 unseen: bool = False):
        """`unseen`: the app is expected to open no window on the screen,
        so there is no first frame to wait for."""
        self.ctx = ctx
        ctx.counter += 1
        self.info = ctx.dir / f"driver-{ctx.counter}.json"
        self.errors = ctx.dir / f"app-{ctx.counter}.err.txt"
        env = dict(ctx.env, IMAPBRO_TEST_DRIVER=str(self.info), IMAPBRO_LANG=language)
        command = [str(PROGRAM), *([str(archive)] if archive else []), *arguments]
        ctx.log("$ " + " ".join(command) + "   (window)")
        self.process = subprocess.Popen(command, env=env, stdout=subprocess.DEVNULL,
                                        stderr=open(self.errors, "wb"))
        ctx.windows.append(self)
        # A scenario about a crash says so; anywhere else a panic fails it.
        self.may_panic = False
        deadline = time.monotonic() + 60
        while not self.info.exists() or not self.info.read_text().strip():
            if self.process.poll() is not None or time.monotonic() > deadline:
                raise Failed(f"the app did not start its driver: {self.stderr()[-400:]}")
            time.sleep(0.1)
        info = json.loads(self.info.read_text())
        self.token = info["token"]
        self.socket = socket.create_connection(("127.0.0.1", info["port"]), timeout=30)
        self.reader = self.socket.makefile("r", encoding="utf-8")
        if not unseen:
            self.wait(lambda state: state.said("screen"), "the first frame")

    def stderr(self) -> str:
        try:
            return self.errors.read_text(encoding="utf-8", errors="replace")
        except OSError:
            return ""

    def call(self, cmd: str, **arguments):
        # While the app builds a web view, the system lets other work in,
        # and the app cannot be asked anything; ask again a little later.
        for _ in range(100):
            if self.process.poll() is not None:
                raise Failed(f"the app is gone (exit code {self.process.returncode}): {self.stderr()[-600:]}")
            try:
                self.socket.sendall((json.dumps({"token": self.token, "cmd": cmd, **arguments}) + "\n").encode())
                line = self.reader.readline()
            except OSError as error:
                raise Failed(f"the app stopped answering ({error}): {self.stderr()[-600:]}")
            if not line:
                raise Failed(f"the app closed the connection: {self.stderr()[-600:]}")
            answer = json.loads(line)
            if answer["ok"]:
                return answer["result"]
            if "already borrowed" not in answer["error"]:
                break
            time.sleep(0.1)
        raise Failed(f"driver: {cmd} {arguments}: {answer['error']}")

    def state(self) -> State:
        return State(self.call("state"))

    def said(self, key: str) -> list[str]:
        return self.state().said(key)

    def wait(self, held, what: str, timeout: float = 20) -> State:
        """Looks at the window until `held(state)` is true."""
        deadline = time.monotonic() + timeout
        while True:
            state = self.state()
            try:
                if held(state):
                    return state
            except (KeyError, IndexError, ValueError):
                pass
            if time.monotonic() > deadline:
                self.ctx.log(f"window: gave up waiting for {what}; it shows {state}")
                raise Failed(f"the window never showed: {what}")
            time.sleep(0.1)

    def click(self, target: str, at: tuple[float, float] | None = None, right: bool = False,
              count: int = 1, timeout: float = 10, mods: tuple[str, ...] = ()) -> None:
        """Clicks what a view named `target`; `mods` are keys held meanwhile
        ("ctrl", "shift")."""
        self.wait(lambda state: state.has(target), f"something to click named {target!r}", timeout)
        self.ctx.log(f"window: {'+'.join([*mods, 'right click' if right else 'click'])} {target}")
        extra = {"at": list(at)} if at else {}
        self.call("mouse", op="click", target=target, button="right" if right else "left", count=count,
                  mods=list(mods), **extra)
        time.sleep(0.15)

    def choose(self, target: str, steps: int) -> None:
        """Opens the menu or the list that `target` drops down and takes
        the entry `steps` arrow keys down."""
        self.click(target)
        time.sleep(0.4)
        for _ in range(steps):
            self.key("down")
        self.key("enter")
        time.sleep(0.3)

    def wheel(self, target: str, lines: float) -> None:
        self.call("mouse", op="wheel", target=target, lines=lines)
        time.sleep(0.1)

    def key(self, keys: str) -> None:
        self.ctx.log(f"window: key {keys}")
        self.call("key", keys=keys)
        time.sleep(0.1)

    def type(self, text: str) -> None:
        self.call("type", text=text)
        time.sleep(0.1)

    def fill(self, target: str, text: str, secret: bool = False) -> None:
        """Puts `text` into the field in place of what it holds."""
        state = self.wait(lambda state: state.has(target), f"a field named {target!r}")
        height = state.spots[target][3]
        # The control is at the top of its field; a hint may hang below it.
        self.call("mouse", op="click", target=target, at=[0.3, min(0.5, 16 / max(height, 1))])
        time.sleep(0.15)
        self.call("key", keys="ctrl-a")
        self.call("key", keys="backspace")
        self.ctx.log(f"window: type into {target}: {'(secret)' if secret else text}")
        self.type(text)

    def alive(self) -> bool:
        return self.process.poll() is None

    def desktop(self) -> "Desktop":
        """The window as Windows sees it."""
        return Desktop(self)

    def close(self) -> None:
        try:
            self.socket.close()
        except OSError:
            pass
        if self.process.poll() is None:
            self.process.terminate()
            try:
                self.process.wait(10)
            except subprocess.TimeoutExpired:
                self.process.kill()
        errors = self.stderr()
        if "panicked" in errors and not self.may_panic:
            self.ctx.check(False, "the app does not panic", errors.strip()[-500:])


class Desktop:
    """The app's window as Windows itself sees it, asked from outside the
    app: whether it is on the screen and the taskbar, and the icon the app
    keeps in the notification area. Minimizing and the click on the icon
    are sent the way Windows sends the user's."""

    # What the library that keeps the icon calls its window, and the
    # message Windows sends it about the icon (tray-icon 0.27).
    ICON_CLASS = "tray_icon_app"
    ICON_MESSAGE = 6002
    WM_SYSCOMMAND, SC_MINIMIZE, SC_MAXIMIZE, SC_RESTORE = 0x0112, 0xF020, 0xF030, 0xF120
    WM_LBUTTONUP, WM_RBUTTONUP = 0x0202, 0x0205

    def __init__(self, app: Window):
        self.app = app
        self.user = ctypes.WinDLL("user32", use_last_error=True)
        self.user.FindWindowExW.restype = ctypes.c_void_p
        self.user.FindWindowExW.argtypes = [ctypes.c_void_p, ctypes.c_void_p, ctypes.c_wchar_p, ctypes.c_wchar_p]
        for function in (self.user.IsWindowVisible, self.user.IsIconic, self.user.IsZoomed):
            function.argtypes = [ctypes.c_void_p]
        self.user.PostMessageW.argtypes = [ctypes.c_void_p, ctypes.c_uint, ctypes.c_size_t, ctypes.c_ssize_t]
        self.user.GetWindowThreadProcessId.argtypes = [ctypes.c_void_p, ctypes.POINTER(ctypes.c_ulong)]
        self.hwnd = app.call("window")["hwnd"]

    def shown(self) -> bool:
        """On the screen or, minimized, on the taskbar."""
        return bool(self.user.IsWindowVisible(self.hwnd))

    def minimized(self) -> bool:
        return bool(self.user.IsIconic(self.hwnd))

    def maximized(self) -> bool:
        return bool(self.user.IsZoomed(self.hwnd))

    def minimize(self) -> None:
        self.app.ctx.log("desktop: minimize the window")
        self.user.PostMessageW(self.hwnd, self.WM_SYSCOMMAND, self.SC_MINIMIZE, 0)

    def maximize(self) -> None:
        self.app.ctx.log("desktop: maximize the window")
        self.user.PostMessageW(self.hwnd, self.WM_SYSCOMMAND, self.SC_MAXIMIZE, 0)

    def restore(self) -> None:
        self.app.ctx.log("desktop: restore the window")
        self.user.PostMessageW(self.hwnd, self.WM_SYSCOMMAND, self.SC_RESTORE, 0)

    def icons(self) -> list[int]:
        """The windows the app keeps an icon in the notification area with."""
        found, after = [], None
        while True:
            after = self.user.FindWindowExW(None, after, self.ICON_CLASS, None)
            if not after:
                return found
            owner = ctypes.c_ulong()
            self.user.GetWindowThreadProcessId(after, ctypes.byref(owner))
            if owner.value == self.app.process.pid:
                found.append(after)

    def icon_place(self) -> tuple[int, int, int, int] | None:
        """Where the notification area shows the app's icon, if it has it."""

        class Identifier(ctypes.Structure):
            _fields_ = [("size", ctypes.c_ulong), ("hwnd", ctypes.c_void_p), ("id", ctypes.c_uint),
                        ("guid", ctypes.c_byte * 16)]

        class Rect(ctypes.Structure):
            _fields_ = [("left", ctypes.c_long), ("top", ctypes.c_long), ("right", ctypes.c_long),
                        ("bottom", ctypes.c_long)]

        shell = ctypes.WinDLL("shell32")
        shell.Shell_NotifyIconGetRect.restype = ctypes.c_long
        for hwnd in self.icons():
            # The library numbers its icons from 1; each time the icon is
            # made again it gets the next number.
            for number in range(1, 40):
                identifier = Identifier(ctypes.sizeof(Identifier), hwnd, number)
                rect = Rect()
                if shell.Shell_NotifyIconGetRect(ctypes.byref(identifier), ctypes.byref(rect)) == 0:
                    return rect.left, rect.top, rect.right, rect.bottom
        return None

    def click_icon(self) -> None:
        """A left click on the icon, as Windows tells the app of one."""
        self.app.ctx.log("desktop: click the icon in the notification area")
        (icon,) = self.icons()
        self.user.PostMessageW(icon, self.ICON_MESSAGE, 0, self.WM_LBUTTONUP)

    def wait(self, held, what: str, timeout: float = 15) -> None:
        deadline = time.monotonic() + timeout
        while not held():
            if time.monotonic() > deadline:
                raise Failed(f"the desktop never showed: {what}")
            time.sleep(0.1)

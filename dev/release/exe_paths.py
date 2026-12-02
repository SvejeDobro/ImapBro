"""Keeps the paths of the machine a release is built on out of the programs.

    python -I dev/release/exe_paths.py flags
    python -I dev/release/exe_paths.py check <exe> [<exe> ...]

A Rust program carries the full paths of the source files it was built
from, the user's name among them, and prints them when it panics. A build
that is given to others is made with `--remap-path-prefix`, which writes
`/cargo`, `/rustup` and `/src` instead of the Cargo home, the Rustup home
and this repository. `flags` prints those options as the value of
`CARGO_ENCODED_RUSTFLAGS` (separated by 0x1F); they go into the environment
of the build's process only, never into a configuration file.

`check` proves it on the finished program. In its runs of readable
characters (ASCII and UTF-16LE, whatever the case of the letters) there
must be no `:\\Users\\`, no `/home/<name>/`, none of the three directories
and not the user's name as a word (names of four letters or more); and
there must be at least one `/cargo/registry/`, the proof that the options
took effect and that the right file is being looked at.

Exit code: 0 clean, 1 something found, 2 a wrong call.
"""

from __future__ import annotations

import getpass
import os
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent.parent
FLAGS_ENV = "CARGO_ENCODED_RUSTFLAGS"
SEPARATOR = "\x1f"
REMAP = (("cargo", "/cargo"), ("rustup", "/rustup"), ("root", "/src"))
MIN_RUN = 6
MIN_NAME = 4
SHOWN = 5
ASCII_RUN = re.compile(rb"[\x20-\x7e]{%d,}" % MIN_RUN)
WIDE_RUN = re.compile(rb"(?:[\x20-\x7e]\x00){%d,}" % MIN_RUN)
SLASHES = re.compile(r"[\\/]+")
USERS_DIR = re.compile(r"[a-z]:/users/[^/]")
HOME_DIR = re.compile(r"(?<![\w.-])/home/[^/\s]+/")
PROOF = "/cargo/registry/"


def tidy(path) -> str:
    return str(path).rstrip("\\/")


def build_paths() -> dict[str, str]:
    """The directories of this machine that must not stay in a program."""
    home = tidy(Path.home())
    return {
        "cargo": tidy(os.environ.get("CARGO_HOME") or Path(home) / ".cargo"),
        "rustup": tidy(os.environ.get("RUSTUP_HOME") or Path(home) / ".rustup"),
        "root": tidy(ROOT),
    }


def flags() -> str:
    paths = build_paths()
    found = [flag for flag in os.environ.get(FLAGS_ENV, "").split(SEPARATOR) if flag]
    if not found:
        found = os.environ.get("RUSTFLAGS", "").split()
    for key, target in REMAP:
        path = paths[key]
        # A prefix is compared as text: the drive letter in both cases.
        variants = [path[0].upper() + path[1:], path[0].lower() + path[1:]] if path[1:2] == ":" else [path]
        found.extend(f"--remap-path-prefix={variant}={target}" for variant in variants)
    return SEPARATOR.join(found)


def flat(text: str) -> str:
    """Lower case, and one `/` for any run of slashes."""
    return SLASHES.sub("/", text).lower()


def strings(data: bytes):
    for match in ASCII_RUN.finditer(data):
        yield match.group().decode("ascii")
    for match in WIDE_RUN.finditer(data):
        yield match.group().decode("utf-16-le")


def check(path: Path) -> bool:
    paths = {key: flat(value) for key, value in build_paths().items()}
    try:
        user = (os.environ.get("USERNAME") or getpass.getuser()).strip().lower()
    except (OSError, KeyError):
        user = ""
    name = re.compile(rf"(?<![a-z0-9]){re.escape(user)}(?![a-z0-9])") if len(user) >= MIN_NAME else None
    found: dict[str, list[str]] = {}
    proof = False
    for run in strings(path.read_bytes()):
        low = flat(run)
        proof = proof or PROOF in low
        kinds = []
        if USERS_DIR.search(low):
            kinds.append("a Users directory")
        if HOME_DIR.search(low):
            kinds.append("a /home directory")
        kinds.extend(label for key, label in (("cargo", "the Cargo home"), ("rustup", "the Rustup home"),
                                              ("root", "the repository")) if paths[key] in low)
        if name and name.search(low):
            kinds.append("the user's name")
        for kind in kinds:
            found.setdefault(kind, []).append(run)
    for kind, runs in found.items():
        print(f"{path.name}: {kind}: {len(runs)}")
        for run in runs[:SHOWN]:
            print(f"    {run[:160]}")
    if not proof:
        print(f"{path.name}: no {PROOF} path: not built with --remap-path-prefix, or not a program of ours")
    return not found and proof


def main(arguments: list[str]) -> int:
    if arguments == ["flags"]:
        sys.stdout.write(flags())
        return 0
    if len(arguments) >= 2 and arguments[0] == "check":
        files = [Path(argument) for argument in arguments[1:]]
        missing = [str(path) for path in files if not path.is_file()]
        if missing:
            print("No such file: " + ", ".join(missing), file=sys.stderr)
            return 2
        clean = [check(path) for path in files]
        return 0 if all(clean) else 1
    print(__doc__, file=sys.stderr)
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))

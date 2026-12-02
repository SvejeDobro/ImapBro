"""THIRD-PARTY-NOTICES.txt: the software of others that ImapBro is built from.

Lists every package that goes into imapbro-app.exe and imapbro.exe for
Windows, with its version and licence, says where the source of the MPL-2.0
ones is, names what is bundled that is not a Rust package (SQLite, the
WebView2 loader, the Lucide icons, the IBM Plex Sans font), and ends with the
full licence texts.

    python -I dev/notices.py write   # writes packaging/notices/THIRD-PARTY-NOTICES.txt
    python -I dev/notices.py check   # generates again and compares

The list comes from cargo-about (`cargo install --locked cargo-about@0.9.3
--features cli`), always `--frozen`: Cargo.lock, no network. The licences
allowed are `accepted` in packaging/notices/about.toml; a package under any
other stops the run, and the owner decides before a release.

Exit codes: 0 fine, 1 the file is not what the dependencies give, 2 a
licence is not accepted or a tool is missing.
"""
from __future__ import annotations

import json
import os
import re
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
NOTICES = ROOT / "packaging" / "notices"
OUT = NOTICES / "THIRD-PARTY-NOTICES.txt"
CONFIG = NOTICES / "about.toml"
WEBVIEW2_LICENSE = NOTICES / "webview2-license.txt"
FONT_LICENSE = ROOT / "crates" / "imapbro-app" / "assets" / "fonts" / "LICENSE-IBM-Plex.txt"
# The installer and the uninstaller are Inno Setup's code. The text here must
# be the one of the Inno Setup that builds them, where that is on the machine.
INNO_LICENSE = NOTICES / "inno-setup-license.txt"
INNO_LICENSE_TOOL = ROOT / "dev" / "release" / "tools" / "inno" / "license.txt"
INNO_VERSION = "7.1.1"
PROGRAMS = ["imapbro-app", "imapbro-cli"]
CARGO_ABOUT_VERSION = "0.9.3"
TARGET = "x86_64-pc-windows-msvc"
# What counts as a licence file of a package. cargo-about also reports source
# files that carry a licence in their header; those are not the package's
# licence text, and a package always has a real one beside them.
LICENSE_FILE = re.compile(r"^(licen[cs]e|copying|notice|unlicense|copyright|third-party)", re.I)
# Markup of SPDX templates in standard texts.
SPDX_VAR = re.compile(r'<<var;.*?original="([^"]*)".*?>>')
SPDX_MARK = re.compile(r"<<(?:beginOptional|endOptional)[^>]*>>\s*")


class Problem(Exception):
    """A licence is not accepted or a tool is missing (exit code 2)."""


def normalize(text: str) -> str:
    """LF, nothing at the ends of lines, no control characters but the tab."""
    text = text.replace("\r\n", "\n").replace("\r", "\n")
    text = "".join(c for c in text if c in "\n\t" or ord(c) >= 32)
    return "\n".join(line.rstrip() for line in text.split("\n")).strip("\n") + "\n"


def cargo_about(program: str) -> dict:
    try:
        version = subprocess.run(["cargo", "about", "--version"], cwd=ROOT, capture_output=True,
                                 text=True, encoding="utf-8", errors="replace")
    except FileNotFoundError as error:
        raise Problem("cargo is not available") from error
    if version.returncode != 0 or version.stdout.split()[-1:] != [CARGO_ABOUT_VERSION]:
        raise Problem(f"cargo-about {CARGO_ABOUT_VERSION} is needed: "
                      f"cargo install --locked cargo-about@{CARGO_ABOUT_VERSION} --features cli")
    with tempfile.TemporaryDirectory(prefix="imapbro-notices-") as scratch:
        out = Path(scratch) / "about.json"
        run = subprocess.run(
            ["cargo", "about", "generate", "--frozen", "--fail", "--format", "json",
             "-c", str(CONFIG), "-m", str(ROOT / "crates" / program / "Cargo.toml"),
             "--target", TARGET, "-o", str(out)],
            cwd=ROOT, capture_output=True, text=True, encoding="utf-8", errors="replace")
        if run.returncode != 0 or not out.exists():
            tail = re.sub(r"\x1b\[[0-9;]*m", "", run.stderr).strip().splitlines()[-8:]
            raise Problem(f"cargo about failed for {program}: " + " | ".join(tail))
        return json.loads(out.read_text(encoding="utf-8"))


def registry_dir(name: str, version: str) -> Path:
    source = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo")) / "registry" / "src"
    for index in sorted(source.iterdir()):
        found = index / f"{name}-{version}"
        if found.is_dir():
            return found
    raise Problem(f"the source of {name} {version} is not in the registry (cargo fetch)")


def lines_of(path: Path) -> list[str]:
    if not path.exists():
        raise Problem(f"{path} is missing")
    return normalize(path.read_text(encoding="utf-8-sig", errors="replace")).rstrip("\n").split("\n")


def render(reports: list[dict]) -> str:
    crates: dict[tuple[str, str], dict] = {}
    chosen: dict[tuple[str, str], set[str]] = {}
    texts: dict[str, dict[str, set[tuple[str, str]]]] = {}
    names: dict[str, str] = {}
    for data in reports:
        for crate in data["crates"]:
            package = crate["package"]
            key = (package["name"], package["version"])
            crates[key] = package
            chosen.setdefault(key, set())
        for licence in data["licenses"]:
            source = licence.get("source_path") or ""
            if source and not LICENSE_FILE.match(os.path.basename(source)):
                continue
            names[licence["id"]] = licence["name"]
            body = normalize(SPDX_MARK.sub("", SPDX_VAR.sub(r"\1", licence["text"])))
            for user in licence["used_by"]:
                key = (user["crate"]["name"], user["crate"]["version"])
                chosen[key].add(licence["id"])
                texts.setdefault(licence["id"], {}).setdefault(body, set()).add(key)
    missing = [f"{name} {version}" for (name, version), ids in sorted(chosen.items()) if not ids]
    if missing:
        raise Problem("packages without a licence text: " + ", ".join(missing))

    lines: list[str] = []
    w = lines.append

    def heading(text: str) -> None:
        w(text)
        w("-" * len(text))

    w("THIRD-PARTY NOTICES")
    w("===================")
    w("")
    w("ImapBro includes the third-party software listed below. Each component is")
    w("used under the licence shown; the full licence texts are at the end of this")
    w("file.")
    w("")
    w(f"Generated from Cargo.lock with cargo-about {CARGO_ABOUT_VERSION} for {TARGET}")
    w("(dev/notices.py), for the desktop program and the command-line program.")
    w("")
    heading(f"1. Rust components ({len(crates)})")
    for name, version in sorted(crates, key=lambda key: (key[0].lower(), key[1])):
        licence = " AND ".join(sorted(chosen[(name, version)]))
        w(f"{name} {version} -- {licence} -- https://crates.io/crates/{name}/{version}")
    w("")
    heading("2. Source code of MPL-2.0 components")
    w("These components are used unmodified. Their source code is available at:")
    mpl = sorted(key for key, ids in chosen.items() if "MPL-2.0" in ids)
    for name, version in mpl:
        repository = crates[(name, version)].get("repository") or "-"
        w(f"{name} {version}: https://crates.io/crates/{name}/{version} (repository: {repository})")
    if not mpl:
        w("(none)")
    w("")
    heading("3. Other bundled components")
    sqlite = next((key for key in crates if key[0] == "libsqlite3-sys"), None)
    if sqlite:
        header = (registry_dir(*sqlite) / "sqlite3" / "sqlite3.h").read_text(encoding="utf-8", errors="replace")
        found = re.search(r'#define SQLITE_VERSION\s+"([^"]+)"', header)
        if not found:
            raise Problem("sqlite3.h does not say its version")
        w(f"SQLite {found.group(1)} (compiled into ImapBro through libsqlite3-sys {sqlite[1]}) is in the")
        w("public domain. From the SQLite source:")
        w("")
        w("    The author disclaims copyright to this source code. In place of")
        w("    a legal notice, here is a blessing:")
        w("")
        w("       May you do good and not evil.")
        w("       May you find forgiveness for yourself and forgive others.")
        w("       May you share freely, never taking more than you give.")
        w("")
    webview = next((key for key in crates if key[0] == "webview2-com-sys"), None)
    if webview:
        w("Microsoft Edge WebView2 loader (part of the WebView2 SDK; linked into the")
        w(f"desktop program through webview2-com-sys {webview[1]}). The WebView2 Runtime itself")
        w("is a part of Windows and is not distributed with ImapBro. Licence:")
        w("")
        lines.extend(lines_of(WEBVIEW2_LICENSE))
        w("")
    assets = next((key for key in crates if key[0] == "gpui-kit-assets"), None)
    if assets:
        w(f"Lucide icons (https://lucide.dev): bundled through gpui-kit-assets {assets[1]}.")
        w("Licence (ISC; icons derived from Feather: MIT):")
        w("")
        lines.extend(lines_of(registry_dir(*assets) / "LICENSE-LUCIDE"))
        w("")
    w("IBM Plex Sans (https://github.com/IBM/plex): the font of the desktop program,")
    w("bundled unmodified. Licence (SIL Open Font License 1.1):")
    w("")
    lines.extend(lines_of(FONT_LICENSE))
    w("")
    inno = lines_of(INNO_LICENSE)
    if INNO_LICENSE_TOOL.exists() and lines_of(INNO_LICENSE_TOOL) != inno:
        raise Problem(f"{INNO_LICENSE.relative_to(ROOT)} is not the licence of the Inno Setup in "
                      f"{INNO_LICENSE_TOOL.parent.relative_to(ROOT)} (a new version of Inno Setup?)")
    w(f"Inno Setup {INNO_VERSION} (https://jrsoftware.org/): the ImapBro installer and the")
    w("uninstaller (unins000.exe) are built with Inno Setup. The Croatian messages of")
    w("the installer are a changed copy of the unofficial translation in the Inno Setup")
    w("repository. Inno Setup License:")
    w("")
    lines.extend(inno)
    w("")
    heading("4. Licence texts")
    for licence in sorted(texts):
        groups = texts[licence]
        used = sorted({key for keys in groups.values() for key in keys})
        w("")
        w("=" * 78)
        w(f"{names[licence]} ({licence}) -- {len(used)} component(s)")
        w("=" * 78)
        for body, keys in sorted(groups.items(), key=lambda item: sorted(item[1])):
            w("")
            w("Used by: " + ", ".join(f"{name} {version}" for name, version in sorted(keys)))
            w("")
            lines.extend(body.rstrip("\n").split("\n"))
    return normalize("\n".join(lines))


def generate() -> str:
    return render([cargo_about(program) for program in PROGRAMS])


def check() -> int:
    name = OUT.relative_to(ROOT).as_posix()
    if not OUT.exists():
        print(f"{name} is missing: python -I dev/notices.py write")
        return 1
    fresh = generate()
    current = normalize(OUT.read_text(encoding="utf-8"))
    if fresh == current:
        print(f"{name} is what the dependencies give.")
        return 0
    before, after = current.split("\n"), fresh.split("\n")
    print(f"{name} is NOT what the dependencies give (python -I dev/notices.py write, then commit).")
    for line in [line for line in before if line not in set(after)][:5]:
        print(f"  - {line[:120]}")
    for line in [line for line in after if line not in set(before)][:5]:
        print(f"  + {line[:120]}")
    return 1


def main(arguments: list[str]) -> int:
    sys.stdout.reconfigure(encoding="utf-8")
    try:
        if arguments == ["write"]:
            OUT.write_text(generate(), encoding="utf-8", newline="\n")
            print(f"Written: {OUT.relative_to(ROOT).as_posix()}")
            return 0
        if arguments == ["check"]:
            return check()
    except Problem as problem:
        print(f"ERROR: {problem}")
        return 2
    print(__doc__)
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))

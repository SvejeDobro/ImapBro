"""Runs the scenarios of dev/scenarios/cases.py against the test Dovecot.

    docker compose -f dev/docker-compose.yml up -d
    python -I dev/scenarios/run.py                    # every scenario but the slow ones
    python -I dev/scenarios/run.py restore kill       # those whose name has one of the words
    python -I dev/scenarios/run.py --list
    python -I dev/scenarios/run.py --seed 7 --repeat 5   # seeds 7..11
    python -I dev/scenarios/run.py --slow --jobs 1     # also those that take minutes

Each scenario gets mailboxes of invented users and archives of its own under
target/scenarios/<name>-<seed>/, with a log.txt of every command, what it
printed and every check. The passwords `account add` puts into the system
credential store for those users are removed when the scenario ends.

Exit codes: 0 every check held, 1 some did not, 2 the run could not start.
"""
from __future__ import annotations

import argparse
import itertools
import socket
import subprocess
import sys
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import kit  # noqa: E402
from cases import ALONE, ONLY, SCENARIOS, WINDOW  # noqa: E402
import cases_window  # noqa: E402,F401  (adds its scenarios to the list)
import cases_fake  # noqa: E402,F401
import cases_window_more  # noqa: E402,F401
import cases_google  # noqa: E402,F401
import cases_commands  # noqa: E402,F401
import cases_license  # noqa: E402,F401

OUT = kit.ROOT / "target" / "scenarios"


def main() -> int:
    sys.stdout.reconfigure(encoding="utf-8")
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("words", nargs="*", help="run only scenarios whose name has one of these")
    parser.add_argument("--list", action="store_true")
    parser.add_argument("--seed", type=int, default=1)
    parser.add_argument("--repeat", type=int, default=1, help="run with this many seeds in a row")
    parser.add_argument("--slow", action="store_true", help="also the slow scenarios")
    parser.add_argument("--no-window", action="store_true", help="leave out the scenarios that open the app")
    parser.add_argument("--server", choices=sorted(kit.SERVERS), default="dovecot",
                        help="the test server to run against")
    parser.add_argument("--jobs", type=int, default=4)
    parser.add_argument("--no-build", action="store_true")
    arguments = parser.parse_args()

    chosen = [(name, function) for name, slow, function in SCENARIOS
              if (any(word in name for word in arguments.words) if arguments.words else (arguments.slow or not slow))]
    kit.SERVER = kit.SERVERS[arguments.server]
    chosen = [(name, function) for name, function in chosen if arguments.server in ONLY.get(name, (arguments.server,))]
    if arguments.no_window:
        chosen = [(name, function) for name, function in chosen if name not in WINDOW]
    if arguments.list:
        for name, slow, function in SCENARIOS:
            print(f"{name}{'  (slow)' if slow else ''}\n    {' '.join(function.__doc__.split())}")
        return 0
    if not chosen:
        print("No scenario has that in its name.")
        return 2
    try:
        socket.create_connection((kit.HOST, kit.SERVER.port), timeout=3).close()
    except OSError:
        print("The test server is not running: docker compose -f dev/docker-compose.yml up -d")
        return 2
    if not arguments.no_build:
        builds = [["cargo", "build", "-q", "-p", "imapbro-cli"]]
        # The app with its test driver, apart from the ordinary build. The
        # command line beside it has the test hooks: a scenario can stand
        # in for Google with it, or fill the disk. Scenarios of either
        # kind are not all window scenarios, so it is always built.
        if True:
            builds.append(["cargo", "build", "-q", "-p", "imapbro-app", "-p", "imapbro-cli", "--features",
                           "imapbro-app/test-driver,imapbro-cli/test-hooks", "--target-dir", "target/driver"])
        for build in builds:
            if subprocess.run(build, cwd=kit.ROOT).returncode != 0:
                print("The program does not build.")
                return 2

    runs = [(name, function, seed) for seed in range(arguments.seed, arguments.seed + arguments.repeat)
            for name, function in chosen]

    def one(run):
        name, function, seed = run
        began = time.monotonic()
        where = f"{name}-{seed}" if arguments.server == "dovecot" else f"{name}-{seed}-{arguments.server}"
        ctx, error = kit.run_scenario(name, function, seed, OUT / where)
        return name, seed, ctx, error, time.monotonic() - began

    failed = 0
    began = time.monotonic()
    together = [run for run in runs if run[0] not in ALONE]
    apart = [run for run in runs if run[0] in ALONE]
    with ThreadPoolExecutor(max_workers=max(1, arguments.jobs)) as pool:
        # Those that must have the credential store to themselves come
        # after the others, one by one.
        for name, seed, ctx, error, seconds in itertools.chain(pool.map(one, together), map(one, apart)):
            bad = [check for check in ctx.checks if not check.ok and not check.known]
            gaps = [check for check in ctx.checks if not check.ok and check.known]
            closed = [check for check in ctx.checks if check.ok and check.known]
            good = not bad and not error
            failed += 0 if good else 1
            print(f"{'ok  ' if good else 'FAIL'} {name} (seed {seed}): {len(ctx.checks) - len(bad) - len(gaps)}/"
                  f"{len(ctx.checks)} checks, {seconds:.0f} s")
            for check in gaps:
                print(f"       known gap: {check.what}")
                print(f"           {check.detail[:200]}")
            for check in closed:
                print(f"       a known gap now holds: {check.what}")
            for check in bad[:12]:
                print(f"       - {check.what}\n           {check.detail[:300]}")
            if len(bad) > 12:
                print(f"       ... and {len(bad) - 12} more")
            if error:
                print("       stopped: " + error.strip().replace("\n", "\n         ")[-900:])
            if not good:
                print(f"       log: {(ctx.dir / 'log.txt').relative_to(kit.ROOT).as_posix()}")
            sys.stdout.flush()
    left = subprocess.run(["cmdkey", "/list"], capture_output=True, text=True, errors="replace").stdout
    stray = [line.strip() for line in left.splitlines() if "sc-" in line and "ImapBro" in line]
    if stray:
        print(f"Credentials of scratch users were left behind: {len(stray)}")
    print(f"\n{len(runs) - failed} of {len(runs)} scenarios passed in {time.monotonic() - began:.0f} s.")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())

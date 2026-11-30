"""A stand-in for Google's sign-in, on this machine: the page a browser is
sent to and the place codes and refresh tokens are exchanged, as OAuth 2.0
for a desktop program has them (a redirect to 127.0.0.1, PKCE).

The program reaches it only when it is built with its test hooks and
IMAPBRO_TEST_GOOGLE names it. The scenario plays the browser and the person
in front of it: `visit` opens the page the program printed, `approve` or
`deny` send the browser back to the program.

    google = FakeGoogle(ctx)
    server.tokens = google.access        # the made-up IMAP server takes these
    google.visit(url); google.approve()

What a real Google would refuse is written to `problems`, so that a scenario
can say there were none.
"""
from __future__ import annotations

import base64
import hashlib
import json
import secrets
import threading
import urllib.error
import urllib.parse
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

CLIENT_ID = "1234-test.apps.googleusercontent.example"
CLIENT_SECRET = "test-secret-not-a-secret"
SCOPE = "https://mail.google.com/"

# No proxy of the machine's has a say in a call to this machine.
BROWSER = urllib.request.build_opener(urllib.request.ProxyHandler({}))


class FakeGoogle:
    def __init__(self, ctx):
        self.log = ctx.log
        # Sign-in pages asked for, as their query.
        self.asked: list[dict[str, str]] = []
        # Forms posted to the token endpoint.
        self.exchanges: list[dict[str, str]] = []
        self.problems: list[str] = []
        # Tokens that are good now, each with the address it is for.
        self.access: dict[str, str] = {}
        self.refresh: dict[str, str] = {}
        self._codes: dict[str, dict[str, str]] = {}
        # Hand out a new refresh token, and forget the old, at every use.
        self.rotate = False
        self._lock = threading.RLock()
        google = self

        class Handler(BaseHTTPRequestHandler):
            def do_GET(self):
                path, _, query = self.path.partition("?")
                if path != "/auth":
                    return self._answer(404, "text/plain", "nothing here")
                google._asked(dict(urllib.parse.parse_qsl(query)))
                self._answer(200, "text/html", "<h1>Sign in - made-up accounts</h1>")

            def do_POST(self):
                body = self.rfile.read(int(self.headers.get("Content-Length", 0))).decode()
                if self.path != "/token":
                    return self._answer(404, "text/plain", "nothing here")
                status, answer = google._exchange(dict(urllib.parse.parse_qsl(body)))
                self._answer(status, "application/json", json.dumps(answer))

            def _answer(self, status: int, kind: str, text: str):
                data = text.encode()
                self.send_response(status)
                self.send_header("Content-Type", kind)
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)

            def log_message(self, *arguments):
                pass

        self._server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self._server.server_address[1]}"
        threading.Thread(target=self._server.serve_forever, daemon=True).start()
        ctx.closing.append(self._server.shutdown)

    def environment(self, imap_port: int) -> dict[str, str]:
        """What sends the program here and to the made-up Gmail."""
        return {"IMAPBRO_TEST_GOOGLE": self.url, "IMAPBRO_TEST_GMAIL": f"127.0.0.1:{imap_port}",
                "IMAPBRO_GOOGLE_CLIENT_ID": CLIENT_ID, "IMAPBRO_GOOGLE_CLIENT_SECRET": CLIENT_SECRET}

    # ---- the browser and the person ---------------------------------------

    def visit(self, url: str) -> dict[str, str]:
        """Opens the sign-in page the program asked for."""
        self.log(f"google: the browser opens {url.split('?')[0]}")
        BROWSER.open(url, timeout=10).read()
        return self.asked[-1]

    def _back(self, query: dict[str, str]) -> tuple[int, str]:
        redirect = self.asked[-1].get("redirect_uri", "")
        try:
            with BROWSER.open(f"{redirect}/?{urllib.parse.urlencode(query)}", timeout=15) as answer:
                return answer.status, answer.read().decode("utf-8", "replace")
        except urllib.error.HTTPError as error:
            return error.code, error.read().decode("utf-8", "replace")
        except OSError as error:
            # Nobody is listening there (any more).
            return 0, str(error)

    def approve(self, address: str | None = None) -> tuple[int, str]:
        """The person signs in (as `address`, or as the page suggested) and
        says yes; the browser goes back to the program."""
        asked = self.asked[-1]
        code = "4/" + secrets.token_urlsafe(24)
        with self._lock:
            self._codes[code] = {"address": address or asked.get("login_hint", ""),
                                 "challenge": asked.get("code_challenge", ""),
                                 "redirect": asked.get("redirect_uri", "")}
        self.log("google: the person says yes")
        return self._back({"code": code, "state": asked.get("state", ""), "scope": SCOPE})

    def deny(self) -> tuple[int, str]:
        self.log("google: the person says no")
        return self._back({"error": "access_denied", "state": self.asked[-1].get("state", "")})

    def stray(self) -> tuple[int, str]:
        """Somebody else's page comes to the program's door."""
        return self._back({"code": "4/stolen", "state": "not-the-state"})

    # ---- what happens at Google --------------------------------------------

    def revoke(self, address: str) -> None:
        """The person withdraws the permission, or changes the password."""
        with self._lock:
            for token in [token for token, owner in self.refresh.items() if owner == address]:
                del self.refresh[token]
            self.expire(address)

    def expire(self, address: str | None = None) -> None:
        """Access tokens stop being good, as they do after an hour."""
        with self._lock:
            for token in [token for token, owner in self.access.items() if address in (None, owner)]:
                del self.access[token]

    # ---- the two endpoints ------------------------------------------------------

    def _asked(self, query: dict[str, str]) -> None:
        with self._lock:
            self.asked.append(query)
            want = {"client_id": CLIENT_ID, "response_type": "code", "scope": SCOPE, "access_type": "offline",
                    "code_challenge_method": "S256"}
            for name, value in want.items():
                if query.get(name) != value:
                    self.problems.append(f"sign-in page: {name} is {query.get(name)!r}, not {value!r}")
            if not query.get("redirect_uri", "").startswith("http://127.0.0.1:"):
                self.problems.append(f"sign-in page: redirect_uri is {query.get('redirect_uri')!r}")
            for name in ("state", "code_challenge"):
                if len(query.get(name, "")) < 32:
                    self.problems.append(f"sign-in page: {name} is too short to be a secret")
            if "client_secret" in query:
                self.problems.append("sign-in page: the client secret was put into the browser's address")

    def _new_access(self, address: str) -> str:
        token = "ya29." + secrets.token_urlsafe(40)
        self.access[token] = address
        return token

    def _exchange(self, form: dict[str, str]) -> tuple[int, dict]:
        with self._lock:
            self.exchanges.append(form)
            if form.get("client_id") != CLIENT_ID or form.get("client_secret") != CLIENT_SECRET:
                self.problems.append("token: the program did not say who it is")
                return 401, {"error": "invalid_client"}
            if form.get("grant_type") == "authorization_code":
                code = self._codes.pop(form.get("code", ""), None)
                if code is None:
                    return 400, {"error": "invalid_grant", "error_description": "Bad Request"}
                made = base64.urlsafe_b64encode(hashlib.sha256(form.get("code_verifier", "").encode()).digest())
                if made.rstrip(b"=").decode() != code["challenge"] or form.get("redirect_uri") != code["redirect"]:
                    self.problems.append("token: the verifier or the redirect is not the sign-in page's")
                    return 400, {"error": "invalid_grant", "error_description": "Bad Request"}
                refresh = "1//" + secrets.token_urlsafe(40)
                self.refresh[refresh] = code["address"]
                return 200, {"access_token": self._new_access(code["address"]), "expires_in": 3599,
                             "refresh_token": refresh, "scope": SCOPE, "token_type": "Bearer"}
            if form.get("grant_type") == "refresh_token":
                address = self.refresh.get(form.get("refresh_token", ""))
                if address is None:
                    return 400, {"error": "invalid_grant",
                                 "error_description": "Token has been expired or revoked."}
                answer = {"access_token": self._new_access(address), "expires_in": 3599, "scope": SCOPE,
                          "token_type": "Bearer"}
                if self.rotate:
                    del self.refresh[form["refresh_token"]]
                    answer["refresh_token"] = "1//" + secrets.token_urlsafe(40)
                    self.refresh[answer["refresh_token"]] = address
                return 200, answer
            return 400, {"error": "unsupported_grant_type"}

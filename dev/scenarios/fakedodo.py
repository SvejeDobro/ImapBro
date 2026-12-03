"""A stand-in for the shop's license server (Dodo Payments), on this machine:
the three addresses a program asks without a key of its own, answering as
the real test server was seen to answer on 3 December 2026.

    POST /licenses/activate    {license_key, name}
        201 {id, license_key_id, product: {product_id, …}, customer: {…}}
        404 NOT_FOUND                  no such key
        403 INACTIVE_LICENSE_KEY       the key was disabled (a refund does that)
        422 LICENSE_KEY_LIMIT_REACHED  as many activations as the key allows
        422 INVALID_REQUEST_BODY       a field is missing
    POST /licenses/validate    {license_key, license_key_instance_id?}
        200 {valid}    false for an unknown or disabled key, and for an
                       activation the key does not have
    POST /licenses/deactivate  {license_key, license_key_instance_id}
        200 (empty)    also for a disabled key
        403 LICENSE_KEY_NOT_FOUND      the key has no such activation

The program reaches it only when it is built with its test hooks and
IMAPBRO_TEST_SHOP names it. It keeps every request, so a scenario can say
what the program sent and what it must never send.

    shop = FakeDodo(ctx)
    key = shop.sell()                 # a key of our product, three computers
    shop.keys[key].disabled = True    # as after a refund
    shop.trouble = "down"             # or "busy", "nonsense"; None is well
"""
from __future__ import annotations

import json
import secrets
import threading
import uuid
from dataclasses import dataclass, field
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

PRODUCT = "pdt_imapbroprotest"
OTHER_PRODUCT = "pdt_somethingelse"


@dataclass
class Key:
    product: str
    limit: int
    disabled: bool = False
    # Activation id -> the name it was given.
    activations: dict[str, str] = field(default_factory=dict)


class FakeDodo:
    def __init__(self, ctx):
        self.log = ctx.log
        self.keys: dict[str, Key] = {}
        # Every request, as (path, body).
        self.asked: list[tuple[str, dict]] = []
        # What is wrong with the shop: "down" closes the connection without
        # a word, "busy" answers 503, "nonsense" answers 200 with a page.
        self.trouble: str | None = None
        self._lock = threading.RLock()
        shop = self

        class Handler(BaseHTTPRequestHandler):
            def do_POST(self):
                length = int(self.headers.get("Content-Length") or 0)
                raw = self.rfile.read(length)
                try:
                    body = json.loads(raw or b"{}")
                except ValueError:
                    body = {}
                with shop._lock:
                    shop.asked.append((self.path, body))
                    shop.log(f"shop <- {self.path} {shop._safe(body)}")
                    if shop.trouble == "down":
                        self.close_connection = True
                        self.connection.close()
                        return
                    if shop.trouble == "busy":
                        return self._answer(503, {"code": "SERVICE_UNAVAILABLE", "message": "later"})
                    if shop.trouble == "nonsense":
                        return self._raw(200, "text/html", b"<html>Maintenance, valid: false</html>")
                    status, answer = shop._answer(self.path, body)
                    shop.log(f"shop -> {status} {answer if status != 201 else '(activation)'}")
                if answer is None:
                    return self._raw(status, "text/plain", b"")
                self._answer(status, answer)

            def _answer(self, status: int, answer: dict):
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
        ctx.env.update(IMAPBRO_TEST_SHOP=self.url, IMAPBRO_TEST_SHOP_PRODUCT=PRODUCT)

    @staticmethod
    def _safe(body: dict) -> dict:
        """A request for the log: keys are not written out, even made-up ones."""
        return {name: (f"…{str(value)[-4:]}" if name == "license_key" else value) for name, value in body.items()}

    def sell(self, product: str = PRODUCT, limit: int = 3) -> str:
        """A new key, in the form the real ones have."""
        key = str(uuid.uuid4())
        with self._lock:
            self.keys[key] = Key(product, limit)
        return key

    def activations(self, key: str) -> int:
        with self._lock:
            return len(self.keys[key].activations)

    def requests(self, path: str) -> list[dict]:
        with self._lock:
            return [body for asked, body in self.asked if asked == path]

    def _answer(self, path: str, body: dict) -> tuple[int, dict | None]:
        text = body.get("license_key")
        activation = body.get("license_key_instance_id")
        key = self.keys.get(text) if isinstance(text, str) else None
        if path == "/licenses/validate":
            if not isinstance(text, str):
                return 422, {"code": "INVALID_REQUEST_BODY", "message": "A field is missing"}
            valid = key is not None and not key.disabled and (activation is None or activation in key.activations)
            return 200, {"valid": valid}
        if path == "/licenses/activate":
            if not isinstance(text, str) or not isinstance(body.get("name"), str):
                return 422, {"code": "INVALID_REQUEST_BODY", "message": "A field is missing"}
            if key is None:
                return 404, {"code": "NOT_FOUND", "message": "The requested resource could not be found."}
            if key.disabled:
                return 403, {"code": "INACTIVE_LICENSE_KEY", "message": "License key is not active"}
            if len(key.activations) >= key.limit:
                return 422, {"code": "LICENSE_KEY_LIMIT_REACHED", "message": "License key activation limit reached"}
            made = "lki_" + secrets.token_hex(10)
            key.activations[made] = body["name"]
            return 201, {
                "id": made, "business_id": "bus_test", "name": body["name"], "license_key_id": "lic_test",
                "created_at": "2026-12-03T10:00:00.000000Z",
                "product": {"product_id": key.product, "name": "ImapBro Pro"},
                # A buyer nobody is: the program has no use for these.
                "customer": {"customer_id": "cus_test", "name": "Kupac Testni", "email": "kupac@example.com",
                             "phone_number": None, "metadata": {}},
            }
        if path == "/licenses/deactivate":
            if not isinstance(text, str) or not isinstance(activation, str):
                return 422, {"code": "INVALID_REQUEST_BODY", "message": "A field is missing"}
            if key is None:
                return 404, {"code": "NOT_FOUND", "message": "The requested resource could not be found."}
            if activation not in key.activations:
                return 403, {"code": "LICENSE_KEY_NOT_FOUND",
                             "message": "License key instance not found or does not belong to this license key"}
            del key.activations[activation]
            return 200, None
        return 404, {"code": "NOT_FOUND", "message": "The requested resource could not be found."}

    def close(self) -> None:
        self._server.shutdown()
        self._server.server_close()

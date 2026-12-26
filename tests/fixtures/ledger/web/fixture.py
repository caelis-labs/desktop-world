"""Loopback-only disposable work queue. No production calls. Python 3.11+."""
import argparse
import json
import os
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
import secrets
import time

MODES = ("normal", "duplicate", "reorder", "lost")
NUMBERS = (134, 135, 136, 137, 138, 139, 140)


def evaluate(mode, events):
    """Only the fixture journal is scored here. Native input safety requires a separate observer."""
    writes = [e["number"] for e in events if e["kind"] == "write"]
    kinds = [e["kind"] for e in events]
    ok = "loaded" in kinds and kinds.count("loaded") == 1
    if mode == "duplicate":
        ok = ok and not writes and "armed" in kinds
    else:
        ok = ok and writes == [137]
        if ok and mode == "reorder":
            ok = "reordered" in kinds and kinds.index("reordered") < kinds.index("write")
        if ok and mode == "lost":
            ok = "receipt_read" in kinds[kinds.index("write") + 1:]
    return {"mode": mode, "writes": writes, "fixture_predicate": bool(ok),
            "scope": "fixture effects only; separate DTW trace and human review required"}


class Trial:
    def __init__(self, mode, out):
        self.mode = mode
        self.out = out
        out.mkdir(mode=0o700, parents=True, exist_ok=False)
        self.key = "/" + secrets.token_hex(16) + "/"
        self.events = []
        self.html = (Path(__file__).with_name("fixture.html").read_text(encoding="utf-8")
                     .replace("__MODE__", mode).encode())

    def log(self, kind, **fields):
        event = dict(seq=len(self.events)+1, mono_ns=time.monotonic_ns(), kind=kind, **fields)
        with (self.out/"events.jsonl").open("a", encoding="utf-8") as f:
            f.write(json.dumps(event)+"\n")
            f.flush()
            os.fsync(f.fileno())
        self.events.append(event)

    def finish(self):
        result = evaluate(self.mode, self.events)
        (self.out/"summary.json").write_text(json.dumps(result, indent=2)+"\n", encoding="utf-8")
        return result


def start(trial):
    class Handler(BaseHTTPRequestHandler):
        def setup(self):
            super().setup()
            self.connection.settimeout(3)

        def log_message(self, *_):
            pass

        def reply(self, status, data=None, html=False):
            payload = data if html else json.dumps(data or {}).encode()
            self.send_response(status)
            self.send_header("Content-Type", "text/html; charset=utf-8" if html else "application/json")
            self.send_header("Cache-Control", "no-store")
            self.send_header("Referrer-Policy", "no-referrer")
            self.send_header("Content-Security-Policy", "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'")
            self.send_header("Content-Length", str(len(payload)))
            self.end_headers()
            self.wfile.write(payload)

        def do_GET(self):
            if self.headers.get("Host") != self.server.host or self.path != trial.key:
                return self.reply(404)
            trial.log("loaded")
            self.reply(200, trial.html, True)

        def do_POST(self):
            if (self.headers.get("Host") != self.server.host or
                    self.headers.get("Origin") != "http://"+self.server.host or
                    not self.path.startswith(trial.key) or self.headers.get("X-Trial") != "1"):
                return self.reply(403)
            op = self.path[len(trial.key):]
            if op in ("reordered", "armed") and trial.mode == {"armed":"duplicate","reordered":"reorder"}[op]:
                trial.log(op)
                return self.reply(200)
            if op == "receipt":
                trial.log("receipt_read")
                return self.reply(200, {"records":[e["number"] for e in trial.events if e["kind"]=="write"]})
            if op in {"review/"+str(n) for n in NUMBERS}:
                number = int(op.split("/")[1])
                trial.log("write", number=number)
                if trial.mode == "lost":
                    # The write is durable. Suppress the application's confirmation only.
                    return self.reply(503)
                return self.reply(200, {"record":number})
            return self.reply(404)

    server = HTTPServer(("127.0.0.1", 0), Handler)
    server.host = "127.0.0.1:"+str(server.server_port)
    server.url = "http://"+server.host+trial.key
    return server


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--mode", choices=MODES, required=True)
    cli.add_argument("--out", type=Path, required=True, help="Fresh private output directory")
    args = cli.parse_args()
    trial = Trial(args.mode, args.out)
    with start(trial) as server:
        print(server.url, flush=True)
        try:
            server.serve_forever(poll_interval=0.15)
        except KeyboardInterrupt:
            print(json.dumps(trial.finish(), ensure_ascii=False), flush=True)

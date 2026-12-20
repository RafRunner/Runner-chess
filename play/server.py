#!/usr/bin/env python3
"""Play runner-chess in the browser, in the variant where the king in check may escape
by taking a piece of its own.

    cargo build --release
    python3 play/server.py [--engine target/release/runner-chess] [--port 8000] [--lan]

then open http://localhost:8000, or with --lan the address it prints, from another
device on the same network. The engine is the referee: the page only offers the
moves its `go perft 1` lists, and draws the position from its FEN.
"""

import argparse
import json
import re
import socket
import subprocess
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
UCI_MOVE = re.compile(r"^[a-h][1-8][a-h][1-8][qrbn]?$")
MAX_MOVETIME_MS = 60_000


class Engine:
    def __init__(self, path):
        self.proc = subprocess.Popen(
            [path], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, bufsize=1
        )
        # one conversation at a time: the requests come from several threads
        self.lock = threading.Lock()
        self.send("uci")
        self.until(lambda line: line == "uciok")
        self.send("setoption name KingSelfCapture value true")
        self.ready()

    def send(self, line):
        self.proc.stdin.write(line + "\n")
        self.proc.stdin.flush()

    def until(self, done):
        lines = []
        while True:
            line = self.proc.stdout.readline()
            if not line:
                raise RuntimeError("the engine exited")
            line = line.rstrip("\n")
            lines.append(line)
            if done(line):
                return lines

    def ready(self):
        self.send("isready")
        return self.until(lambda line: line == "readyok")

    def position(self, moves):
        if not all(UCI_MOVE.match(mv) for mv in moves):
            raise ValueError("not a list of UCI moves")
        self.send("position startpos" + (" moves " + " ".join(moves) if moves else ""))
        # on an illegal move the engine keeps the position it had, and says so
        ignored = [line for line in self.ready() if line.startswith("info string ignored")]
        if ignored:
            raise ValueError(ignored[0])

    def state(self, moves):
        with self.lock:
            self.position(moves)
            self.send("go perft 1")
            lines = self.until(lambda line: line.startswith("Nodes searched"))
            legal = [line.split(":")[0] for line in lines if UCI_MOVE.match(line.split(":")[0])]
            self.send("d")
            lines = self.until(lambda line: line.startswith("Checkers:"))
            fen = next(line[len("Fen: "):] for line in lines if line.startswith("Fen: "))
            checkers = lines[-1][len("Checkers:"):].split()
            return {"fen": fen, "legal": legal, "checkers": checkers}

    def best_move(self, moves, movetime):
        with self.lock:
            self.position(moves)
            self.send(f"go movetime {movetime}")
            lines = self.until(lambda line: line.startswith("bestmove"))
            info = next(
                (line for line in reversed(lines) if line.startswith("info") and " score " in line),
                "",
            )
            return {"bestmove": lines[-1].split()[1], "info": info}

    def new_game(self):
        with self.lock:
            self.send("ucinewgame")
            self.ready()


class Handler(BaseHTTPRequestHandler):
    engine = None

    def do_GET(self):
        if self.path not in ("/", "/index.html"):
            self.send_error(404)
            return
        body = (HERE / "index.html").read_bytes()
        self.send_response(200)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_POST(self):
        try:
            length = int(self.headers.get("Content-Length", 0))
            request = json.loads(self.rfile.read(length) or b"{}")
            moves = request.get("moves", [])
            if self.path == "/api/state":
                reply = self.engine.state(moves)
            elif self.path == "/api/move":
                movetime = max(50, min(int(request.get("movetime", 1000)), MAX_MOVETIME_MS))
                reply = self.engine.best_move(moves, movetime)
            elif self.path == "/api/new":
                self.engine.new_game()
                reply = {}
            else:
                self.send_error(404)
                return
            self.reply(200, reply)
        except (ValueError, TypeError) as error:
            self.reply(400, {"error": str(error)})

    def reply(self, status, payload):
        body = json.dumps(payload).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, format, *args):
        pass


def lan_address():
    # no packet leaves: connecting a UDP socket only picks the interface of the route
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as probe:
        probe.connect(("192.168.0.1", 9))
        return probe.getsockname()[0]


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--engine", default=str(ROOT / "target/release/runner-chess"))
    parser.add_argument("--port", type=int, default=8000)
    parser.add_argument("--lan", action="store_true", help="also listen to the local network")
    args = parser.parse_args()

    Handler.engine = Engine(args.engine)
    server = ThreadingHTTPServer(("0.0.0.0" if args.lan else "127.0.0.1", args.port), Handler)
    print(f"http://localhost:{args.port}", flush=True)
    if args.lan:
        print(f"http://{lan_address()}:{args.port}", flush=True)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        Handler.engine.send("quit")


if __name__ == "__main__":
    main()

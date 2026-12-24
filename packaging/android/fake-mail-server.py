#!/usr/bin/env python3
"""Local loopback-only fake IMAP4rev1 + SMTP server for Android emulator testing.

Never connects to the internet or real mailboxes. Serves synthetic `example.org` mail on
127.0.0.1:1143 (IMAP) and 127.0.0.1:1025 (SMTP). Forward into an Android emulator with:
    adb reverse tcp:1143 tcp:1143
    adb reverse tcp:1025 tcp:1025
"""

import argparse
import base64
import json
import socket
import threading
from dataclasses import dataclass, field


@dataclass
class FakeMsg:
    uid: int
    flags: str
    internal_date: str
    body: bytes


@dataclass
class FakeFolder:
    raw: str
    flags: str
    uid_validity: int
    messages: list[FakeMsg] = field(default_factory=list)
    next_uid: int = 1

    def take_uid(self) -> int:
        highest = max((m.uid for m in self.messages), default=0) + 1
        self.next_uid = max(self.next_uid, highest)
        uid = self.next_uid
        self.next_uid += 1
        return uid


class World:
    def __init__(self, user: str, password: str, log_path: str | None) -> None:
        self.lock = threading.Lock()
        self.user = user
        self.password = password
        self.log_path = log_path
        self.delivered: list[dict] = []
        self.folders: list[FakeFolder] = [
            FakeFolder(
                raw="INBOX",
                flags="\\HasNoChildren",
                uid_validity=101,
                messages=[
                    FakeMsg(
                        uid=1,
                        flags="",
                        internal_date="23-Dec-2026 09:30:00 +0000",
                        body=(
                            b"From: Ada Lovelace <ada@example.org>\r\n"
                            b"To: Alice Example <alice@example.org>\r\n"
                            b"Subject: Welcome to MailCraft on Android\r\n"
                            b"Date: Wed, 23 Dec 2026 09:30:00 +0000\r\n"
                            b"Message-ID: <welcome-1@example.org>\r\n"
                            b"MIME-Version: 1.0\r\n"
                            b"Content-Type: text/plain; charset=utf-8\r\n\r\n"
                            b"Hello Alice,\r\n\r\n"
                            b"This synthetic test message confirms IMAP sync and single-pane reading work on Android.\r\n\r\n"
                            b"-- Ada\r\n"
                        ),
                    ),
                    FakeMsg(
                        uid=2,
                        flags="\\Seen",
                        internal_date="23-Dec-2026 08:15:00 +0000",
                        body=(
                            b"From: Grace Hopper <grace@example.org>\r\n"
                            b"To: Alice Example <alice@example.org>\r\n"
                            b"Subject: Build notes for arm64 and x86_64\r\n"
                            b"Date: Wed, 23 Dec 2026 08:15:00 +0000\r\n"
                            b"Message-ID: <notes-2@example.org>\r\n"
                            b"MIME-Version: 1.0\r\n"
                            b"Content-Type: text/plain; charset=utf-8\r\n\r\n"
                            b"Both arm64-v8a and x86_64 libraries compiled cleanly with Rust and cargo-ndk.\r\n"
                        ),
                    ),
                ],
                next_uid=3,
            ),
            FakeFolder(raw="Sent", flags="\\Sent \\HasNoChildren", uid_validity=102, next_uid=1),
            FakeFolder(raw="Drafts", flags="\\Drafts \\HasNoChildren", uid_validity=103, next_uid=1),
            FakeFolder(raw="Trash", flags="\\Trash \\HasNoChildren", uid_validity=104, next_uid=1),
            FakeFolder(raw="Archive", flags="\\Archive \\HasNoChildren", uid_validity=105, next_uid=1),
        ]

    def folder(self, name: str) -> FakeFolder | None:
        for f in self.folders:
            if f.raw.lower() == name.lower():
                return f
        return None

    def record_smtp(self, mail_from: str, rcpts: list[str], data: str) -> None:
        entry = {"from": mail_from, "recipients": rcpts, "data": data}
        self.delivered.append(entry)
        if self.log_path:
            with open(self.log_path, "a", encoding="utf-8") as fh:
                fh.write(json.dumps(entry) + "\n")


def parse_words(args: str) -> list[str]:
    out: list[str] = []
    i = 0
    n = len(args)
    while i < n:
        while i < n and args[i] == " ":
            i += 1
        if i >= n:
            break
        if args[i] == '"':
            i += 1
            buf = []
            while i < n and args[i] != '"':
                if args[i] == "\\" and i + 1 < n:
                    i += 1
                buf.append(args[i])
                i += 1
            i += 1
            out.append("".join(buf))
        else:
            start = i
            while i < n and args[i] != " ":
                i += 1
            out.append(args[start:i])
    return out


def in_uid_set(spec: str, uid: int) -> bool:
    for part in spec.split(","):
        if ":" in part:
            a_s, b_s = part.split(":", 1)
            a = 2**31 if a_s == "*" else int(a_s or 0)
            b = 2**31 if b_s == "*" else int(b_s or 0)
            if min(a, b) <= uid <= max(a, b):
                return True
        else:
            v = 2**31 if part == "*" else int(part or 0)
            if uid == v:
                return True
    return False


def serve_imap_client(conn: socket.socket, world: World) -> None:
    caps = "IMAP4rev1 SPECIAL-USE MOVE UIDPLUS"
    signed_in = False
    current_folder: FakeFolder | None = None
    read_only = True
    try:
        rfile = conn.makefile("rb")
        conn.sendall(f"* OK [CAPABILITY {caps}] fake ready\r\n".encode())
        while True:
            raw_line = rfile.readline()
            if not raw_line:
                return
            line = raw_line.decode("utf-8", errors="replace").rstrip("\r\n")
            if " " not in line:
                continue
            tag, rest = line.split(" ", 1)
            verb, args = (rest.split(" ", 1) + [""])[:2]
            v = verb.upper()
            if v == "CAPABILITY":
                conn.sendall(f"* CAPABILITY {caps}\r\n{tag} OK done\r\n".encode())
            elif v == "LOGIN":
                w = parse_words(args)
                if len(w) >= 2 and w[0] == world.user and w[1] == world.password:
                    signed_in = True
                    conn.sendall(f"{tag} OK welcome\r\n".encode())
                else:
                    conn.sendall(f"{tag} NO [AUTHENTICATIONFAILED] bad credentials\r\n".encode())
            elif v == "LOGOUT":
                conn.sendall(f"* BYE see you\r\n{tag} OK done\r\n".encode())
                return
            elif not signed_in:
                conn.sendall(f"{tag} BAD sign in first\r\n".encode())
            elif v == "LIST":
                with world.lock:
                    resp = "".join(f'* LIST ({f.flags}) "/" "{f.raw}"\r\n' for f in world.folders)
                conn.sendall(f"{resp}{tag} OK done\r\n".encode())
            elif v in ("SELECT", "EXAMINE"):
                name = (parse_words(args) or [""])[0]
                read_only = v == "EXAMINE"
                with world.lock:
                    f = world.folder(name)
                    if f is None:
                        conn.sendall(f"{tag} NO [NONEXISTENT] no such mailbox\r\n".encode())
                        continue
                    current_folder = f
                    nxt = max(f.next_uid, max((m.uid for m in f.messages), default=0) + 1)
                    resp = (
                        f"* {len(f.messages)} EXISTS\r\n"
                        f"* 0 RECENT\r\n"
                        f"* FLAGS (\\Answered \\Flagged \\Deleted \\Seen \\Draft)\r\n"
                        f"* OK [UIDVALIDITY {f.uid_validity}] UIDs valid\r\n"
                        f"* OK [UIDNEXT {nxt}] next\r\n"
                        f"{tag} OK [{'READ-ONLY' if read_only else 'READ-WRITE'}] done\r\n"
                    )
                conn.sendall(resp.encode())
            elif v == "APPEND":
                name = (parse_words(args) or [""])[0]
                flags = ""
                if "(" in args and ")" in args:
                    flags = args.split("(", 1)[1].split(")", 1)[0]
                size = 0
                if "{" in args and "}" in args:
                    size = int(args.rsplit("{", 1)[1].split("}", 1)[0])
                conn.sendall(b"+ go ahead\r\n")
                body = rfile.read(size)
                rfile.readline()
                with world.lock:
                    f = world.folder(name)
                    if f is None:
                        conn.sendall(f"{tag} NO [TRYCREATE] no such mailbox\r\n".encode())
                        continue
                    uid = f.take_uid()
                    f.messages.append(FakeMsg(uid=uid, flags=flags, internal_date="23-Dec-2026 10:00:00 +0000", body=body))
                    code = f"[APPENDUID {f.uid_validity} {uid}] "
                conn.sendall(f"{tag} OK {code}kept\r\n".encode())
            elif v == "UID":
                parts = args.split(" ", 2)
                sub = parts[0].upper() if parts else ""
                uid_set = parts[1] if len(parts) > 1 else ""
                items = parts[2] if len(parts) > 2 else ""
                if current_folder is None:
                    conn.sendall(f"{tag} NO nothing open\r\n".encode())
                    continue
                if sub == "FETCH":
                    whole = "BODY.PEEK[]" in items.upper()
                    header = "BODY.PEEK[HEADER]" in items.upper()
                    size_only = "RFC822.SIZE" in items.upper()
                    chunks: list[bytes] = []
                    with world.lock:
                        for idx, m in enumerate(current_folder.messages, start=1):
                            if not in_uid_set(uid_set, m.uid):
                                continue
                            if whole:
                                chunks.append(
                                    f'* {idx} FETCH (UID {m.uid} FLAGS ({m.flags}) INTERNALDATE "{m.internal_date}" BODY[] {{{len(m.body)}}}\r\n'.encode()
                                    + m.body
                                    + b")\r\n"
                                )
                            elif header:
                                end = m.body.find(b"\r\n\r\n")
                                hdr = m.body[: end + 4] if end != -1 else m.body
                                chunks.append(
                                    f'* {idx} FETCH (UID {m.uid} FLAGS ({m.flags}) INTERNALDATE "{m.internal_date}" BODY[HEADER] {{{len(hdr)}}}\r\n'.encode()
                                    + hdr
                                    + b")\r\n"
                                )
                            elif size_only:
                                chunks.append(f"* {idx} FETCH (UID {m.uid} RFC822.SIZE {len(m.body)})\r\n".encode())
                            else:
                                chunks.append(f"* {idx} FETCH (FLAGS ({m.flags}) UID {m.uid})\r\n".encode())
                    chunks.append(f"{tag} OK done\r\n".encode())
                    conn.sendall(b"".join(chunks))
                elif sub == "STORE":
                    on = items.startswith("+")
                    fl = items.split("(", 1)[1].split(")", 1)[0].split() if "(" in items and ")" in items else []
                    with world.lock:
                        for m in current_folder.messages:
                            if in_uid_set(uid_set, m.uid):
                                cur = [x for x in m.flags.split() if x]
                                for fflag in fl:
                                    cur = [x for x in cur if x.lower() != fflag.lower()]
                                    if on:
                                        cur.append(fflag)
                                m.flags = " ".join(cur)
                    conn.sendall(f"{tag} OK stored\r\n".encode())
                else:
                    conn.sendall(f"{tag} OK done\r\n".encode())
            else:
                conn.sendall(f"{tag} OK done\r\n".encode())
    finally:
        conn.close()


def serve_smtp_client(conn: socket.socket, world: World) -> None:
    signed_in = False
    mail_from = ""
    rcpts: list[str] = []
    try:
        rfile = conn.makefile("rb")
        conn.sendall(b"220 fake.example.org ESMTP\r\n")
        while True:
            raw_line = rfile.readline()
            if not raw_line:
                return
            line = raw_line.decode("utf-8", errors="replace").rstrip("\r\n")
            upper = line.upper()
            if upper.startswith("EHLO") or upper.startswith("HELO"):
                conn.sendall(b"250-fake.example.org\r\n250-8BITMIME\r\n250-SIZE 10485760\r\n250-AUTH PLAIN LOGIN\r\n250 HELP\r\n")
            elif line.startswith("AUTH PLAIN "):
                payload = line[len("AUTH PLAIN ") :].strip()
                parts = base64.b64decode(payload).decode("utf-8", errors="replace").split("\x00")
                if len(parts) == 3 and parts[1] == world.user and parts[2] == world.password:
                    signed_in = True
                    conn.sendall(b"235 2.7.0 welcome\r\n")
                else:
                    conn.sendall(b"535 5.7.8 bad credentials\r\n")
            elif upper.startswith("MAIL FROM:"):
                if not signed_in:
                    conn.sendall(b"530 5.7.0 sign in first\r\n")
                else:
                    mail_from = line.split("<", 1)[1].split(">", 1)[0] if "<" in line and ">" in line else ""
                    rcpts = []
                    conn.sendall(b"250 ok\r\n")
            elif upper.startswith("RCPT TO:"):
                addr = line.split("<", 1)[1].split(">", 1)[0] if "<" in line and ">" in line else ""
                rcpts.append(addr)
                conn.sendall(b"250 ok\r\n")
            elif upper == "DATA":
                conn.sendall(b"354 go ahead\r\n")
                lines: list[str] = []
                while True:
                    dl = rfile.readline()
                    if not dl:
                        return
                    s = dl.decode("utf-8", errors="replace").rstrip("\r\n")
                    if s == ".":
                        break
                    lines.append(s[1:] if s.startswith(".") else s)
                data = "\r\n".join(lines) + "\r\n"
                with world.lock:
                    world.record_smtp(mail_from, list(rcpts), data)
                conn.sendall(b"250 2.0.0 queued\r\n")
            elif upper == "RSET":
                mail_from = ""
                rcpts = []
                conn.sendall(b"250 ok\r\n")
            elif upper == "QUIT":
                conn.sendall(b"221 bye\r\n")
                return
            else:
                conn.sendall(b"500 what\r\n")
    finally:
        conn.close()


def listen_loop(port: int, handler, world: World) -> None:
    srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv.bind(("127.0.0.1", port))
    srv.listen(16)
    print(f"Listening on 127.0.0.1:{port}", flush=True)
    while True:
        conn, _ = srv.accept()
        threading.Thread(target=handler, args=(conn, world), daemon=True).start()


def main() -> None:
    ap = argparse.ArgumentParser(description="Local loopback fake IMAP/SMTP test server for MailCraft Android")
    ap.add_argument("--imap-port", type=int, default=1143)
    ap.add_argument("--smtp-port", type=int, default=1025)
    ap.add_argument("--user", default="alice@example.org")
    ap.add_argument("--password", default="test-pass-example")
    ap.add_argument("--smtp-log", default="/tmp/fake-smtp-delivered.jsonl")
    args = ap.parse_args()

    world = World(args.user, args.password, args.smtp_log)
    t1 = threading.Thread(target=listen_loop, args=(args.imap_port, serve_imap_client, world), daemon=True)
    t2 = threading.Thread(target=listen_loop, args=(args.smtp_port, serve_smtp_client, world), daemon=True)
    t1.start()
    t2.start()
    print(f"Fake mail server ready: user={args.user} imap=127.0.0.1:{args.imap_port} smtp=127.0.0.1:{args.smtp_port}", flush=True)
    t1.join()
    t2.join()


if __name__ == "__main__":
    main()

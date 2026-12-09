#!/usr/bin/env python3
"""An iSCSI fault proxy for the bench. It forwards LISTEN to UPSTREAM; when a file named for an action
appears in CONTROL, it does that to every live connection at the next PDU boundary from the target:

  logout   Async Message event 1: the target asks the initiator to log out
  drop     Async Message event 2: the target will drop the connection
  event0   Async Message event 0 carrying sense 6/2A/09 (capacity data has changed)
  close    closes the connection, as a target that went away
  stall    stops forwarding either way, as a target that stopped answering
  corrupt  flips a byte in the next Data-In's data and keeps its digest
  refuse   closes each new connection at once, until 'accept'

Usage: faultproxy.py LISTEN_HOST:PORT UPSTREAM_HOST:PORT CONTROL_DIR"""
import os
import select
import socket
import struct
import sys
import threading
import time

TABLE = []
for i in range(256):
    c = i
    for _ in range(8):
        c = (c >> 1) ^ 0x82F63B78 if c & 1 else c >> 1
    TABLE.append(c)


def crc32c(data):
    c = 0xFFFFFFFF
    for b in data:
        c = TABLE[(c ^ b) & 0xFF] ^ (c >> 8)
    return c ^ 0xFFFFFFFF


SAY = threading.Lock()


def say(*a):
    with SAY:
        print("proxy:", *a, flush=True)


def recv_exact(sock, n):
    out = b""
    while len(out) < n:
        got = sock.recv(n - len(out))
        if not got:
            raise EOFError
        out += got
    return out


class Conn:
    live = []
    lock = threading.Lock()

    def __init__(self, client, upstream, number):
        self.c, self.t, self.n = client, upstream, number
        self.actions = []
        self.header_digest = self.data_digest = self.full_feature = False
        self.stat_sn = self.exp_cmd_sn = self.max_cmd_sn = 0
        self.stalled = self.closed = False

    def close(self):
        self.closed = True
        for s in (self.c, self.t):
            try:
                s.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass
            s.close()
        with Conn.lock:
            if self in Conn.live:
                Conn.live.remove(self)

    def async_message(self, event, data=b"", time2wait=2, time2retain=20):
        bhs = bytearray(48)
        bhs[0], bhs[1] = 0x32, 0x80
        bhs[5:8] = len(data).to_bytes(3, "big")
        bhs[16:20] = b"\xff" * 4
        bhs[24:28] = ((self.stat_sn + 1) & 0xFFFFFFFF).to_bytes(4, "big")
        bhs[28:32] = self.exp_cmd_sn.to_bytes(4, "big")
        bhs[32:36] = self.max_cmd_sn.to_bytes(4, "big")
        bhs[36] = event
        bhs[40:42] = time2wait.to_bytes(2, "big")
        bhs[42:44] = time2retain.to_bytes(2, "big")
        out = bytes(bhs)
        if self.header_digest:
            out += struct.pack("<I", crc32c(bhs))
        if data:
            padded = data + b"\0" * (-len(data) % 4)
            out += padded
            if self.data_digest:
                out += struct.pack("<I", crc32c(padded))
        return out

    def act(self, action):
        """Does one action at a PDU boundary from the target; False ends the connection's forwarding."""
        if action == "logout":
            self.c.sendall(self.async_message(1))
            say(f"connection {self.n}: sent Async Message event 1 (log out)")
        elif action == "drop":
            self.c.sendall(self.async_message(2))
            say(f"connection {self.n}: sent Async Message event 2 (dropping the connection)")
        elif action == "event0":
            sense = bytes([0x70, 0, 6, 0, 0, 0, 0, 10, 0, 0, 0, 0, 0x2A, 0x09, 0, 0, 0, 0])
            self.c.sendall(self.async_message(0, len(sense).to_bytes(2, "big") + sense))
            say(f"connection {self.n}: sent Async Message event 0 (capacity data has changed)")
        elif action == "close":
            say(f"connection {self.n}: closed")
            self.close()
            return False
        elif action == "stall":
            self.stalled = True
            say(f"connection {self.n}: stalled")
        return True

    def target_to_initiator(self):
        corrupt = False
        try:
            while not self.closed:
                with Conn.lock:
                    actions, self.actions = self.actions, []
                for a in actions:
                    if a == "corrupt":
                        corrupt = True
                    elif not self.act(a):
                        return
                if self.stalled:
                    time.sleep(0.1)
                    continue
                ready, _, _ = select.select([self.t], [], [], 0.1)
                if not ready:
                    continue
                bhs = bytearray(recv_exact(self.t, 48))
                rest = recv_exact(self.t, bhs[4] * 4)
                if self.full_feature and self.header_digest:
                    rest += recv_exact(self.t, 4)
                length = int.from_bytes(bhs[5:8], "big")
                data = bytearray(recv_exact(self.t, length + (-length % 4))) if length else bytearray()
                digest = recv_exact(self.t, 4) if self.full_feature and self.data_digest and length else b""
                op = bhs[0] & 0x3F
                entering = False
                if op == 0x23:
                    for kv in bytes(data[:length]).split(b"\0"):
                        if kv == b"HeaderDigest=CRC32C":
                            self.header_digest = True
                        if kv == b"DataDigest=CRC32C":
                            self.data_digest = True
                    entering = bhs[1] & 0x80 and bhs[1] & 0x03 == 3 and bhs[36] == 0
                if op != 0x25 or bhs[1] & 0x01:
                    self.stat_sn = int.from_bytes(bhs[24:28], "big")
                self.exp_cmd_sn = int.from_bytes(bhs[28:32], "big")
                self.max_cmd_sn = int.from_bytes(bhs[32:36], "big")
                if corrupt and op == 0x25 and length:
                    data[length // 2] ^= 0xFF
                    corrupt = False
                    say(f"connection {self.n}: flipped a byte of Data-In (digest kept)")
                self.c.sendall(bytes(bhs) + rest + bytes(data) + digest)
                if entering:
                    self.full_feature = True
        except (EOFError, OSError):
            pass
        if not self.stalled:
            self.close()

    def initiator_to_target(self):
        try:
            while not self.closed:
                if self.stalled:
                    time.sleep(0.1)
                    continue
                ready, _, _ = select.select([self.c], [], [], 0.1)
                if not ready:
                    continue
                got = self.c.recv(65536)
                if not got:
                    break
                self.t.sendall(got)
        except OSError:
            pass
        if not self.stalled:
            self.close()


def watch(control, state):
    while True:
        for name in sorted(os.listdir(control)):
            os.remove(os.path.join(control, name))
            if name == "refuse":
                state["refuse"] = True
                say("refusing new connections")
            elif name == "accept":
                state["refuse"] = False
                say("accepting new connections")
            else:
                with Conn.lock:
                    for c in Conn.live:
                        c.actions.append(name)
                    n = len(Conn.live)
                say(f"{name}: {n} connection(s)")
        time.sleep(0.1)


def main():
    listen, upstream, control = sys.argv[1:4]
    host, port = listen.rsplit(":", 1)
    up_host, up_port = upstream.rsplit(":", 1)
    os.makedirs(control, exist_ok=True)
    state = {"refuse": False}
    threading.Thread(target=watch, args=(control, state), daemon=True).start()
    server = socket.socket()
    server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    server.bind((host, int(port)))
    server.listen(16)
    say(f"{listen} -> {upstream}, actions in {control}")
    number = 0
    while True:
        client, _ = server.accept()
        if state["refuse"]:
            client.close()
            say("refused a connection")
            continue
        number += 1
        t = socket.create_connection((up_host, int(up_port)))
        for s in (client, t):
            s.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        conn = Conn(client, t, number)
        with Conn.lock:
            Conn.live.append(conn)
        threading.Thread(target=conn.target_to_initiator, daemon=True).start()
        threading.Thread(target=conn.initiator_to_target, daemon=True).start()


main()

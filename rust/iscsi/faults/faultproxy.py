#!/usr/bin/env python3
"""An iSCSI fault proxy for the bench. It forwards LISTEN to UPSTREAM; when a file named for an action
appears in CONTROL, it does that to every live connection at the next PDU boundary from the target:

  logout   Async Message event 1: the target asks the initiator to log out
  drop     Async Message event 2: the target will drop the connection
  event0   Async Message event 0 carrying sense 6/2A/09 (capacity data has changed)
  close    closes the connection, as a target that went away
  stall    stops forwarding either way, as a target that stopped answering
  corrupt  flips a byte in the next Data-In's data and keeps its digest
  transition  for 4 s, answers every command CHECK CONDITION 04/0A (ALUA transitioning), in descriptor
           format: read data is dropped and its status replaced; writes run and their status is replaced
  window   for 6 s, holds MaxCmdSN where it is, so the command window closes and stays closed
  reject   sends a Reject PDU with no data (no refused header in it)
  nopin    sends an unasked NOP-In that asks for an answer; no NOP-Out back within 5 s closes the connection,
           as a target does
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
# The target transfer tag of the proxy's own NOP-In, which no target uses.
NOP_TTT = 0x5150FFFE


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
        self.transition_until = self.window_until = 0
        self.frozen_max = 0
        self.nop_sent = None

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

    def frame(self, bhs, data=b""):
        """A PDU from the target, with its digests as negotiated."""
        bhs = bytearray(bhs)
        bhs[5:8] = len(data).to_bytes(3, "big")
        out = bytes(bhs)
        if self.header_digest:
            out += struct.pack("<I", crc32c(bhs))
        if data:
            padded = bytes(data) + b"\0" * (-len(data) % 4)
            out += padded
            if self.data_digest:
                out += struct.pack("<I", crc32c(padded))
        return out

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
        elif action == "transition":
            self.transition_until = time.time() + 4
            say(f"connection {self.n}: every command answers 04/0A (transitioning) for 4 s")
        elif action == "window":
            self.window_until = time.time() + 6
            self.frozen_max = self.max_cmd_sn
            say(f"connection {self.n}: MaxCmdSN held at {self.frozen_max} for 6 s")
        elif action == "reject":
            bhs = bytearray(48)
            bhs[0], bhs[1], bhs[2] = 0x3F, 0x80, 0x09
            bhs[16:20] = b"\xff" * 4
            bhs[24:28] = ((self.stat_sn + 1) & 0xFFFFFFFF).to_bytes(4, "big")
            bhs[28:32] = self.exp_cmd_sn.to_bytes(4, "big")
            bhs[32:36] = self.max_cmd_sn.to_bytes(4, "big")
            self.c.sendall(self.frame(bhs))
            say(f"connection {self.n}: sent a Reject with no data")
        elif action == "nopin":
            bhs = bytearray(48)
            bhs[0], bhs[1] = 0x20, 0x80
            bhs[16:20] = b"\xff" * 4
            bhs[20:24] = NOP_TTT.to_bytes(4, "big")
            bhs[24:28] = ((self.stat_sn + 1) & 0xFFFFFFFF).to_bytes(4, "big")
            bhs[28:32] = self.exp_cmd_sn.to_bytes(4, "big")
            bhs[32:36] = self.max_cmd_sn.to_bytes(4, "big")
            self.nop_sent = time.time()
            self.c.sendall(self.frame(bhs))
            say(f"connection {self.n}: sent an unasked NOP-In that asks for an answer")
        return True

    def transitioning(self, bhs, data):
        """The PDU to send in place of a command's answer while the port is 'transitioning': None drops it."""
        op = bhs[0] & 0x3F
        if op == 0x25 and not bhs[1] & 0x01:
            return None
        if op not in (0x21, 0x25):
            return self.frame(bhs, data)
        response = bytearray(48)
        response[0], response[1], response[3] = 0x21, 0x80, 0x02
        response[16:20] = bhs[16:20]
        response[24:36] = bhs[24:36]
        sense = bytes([0x72, 0x02, 0x04, 0x0A, 0, 0, 0, 0])
        return self.frame(response, len(sense).to_bytes(2, "big") + sense)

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
                # Full feature phase before the answer goes: the initiator's next PDU may carry digests.
                if entering:
                    self.full_feature = True
                now = time.time()
                if self.full_feature and now < self.window_until:
                    bhs[32:36] = self.frozen_max.to_bytes(4, "big")
                    self.c.sendall(self.frame(bhs, bytes(data[:length])))
                elif self.full_feature and now < self.transition_until:
                    out = self.transitioning(bhs, bytes(data[:length]))
                    if out is not None:
                        self.c.sendall(out)
                else:
                    self.c.sendall(bytes(bhs) + rest + bytes(data) + digest)
        except (EOFError, OSError):
            pass
        if not self.stalled:
            self.close()

    def initiator_to_target(self):
        """Forwards the initiator's PDUs whole; the answer to the proxy's own NOP-In stops here."""
        try:
            while not self.closed:
                if self.nop_sent and time.time() - self.nop_sent > 5:
                    say(f"connection {self.n}: no answer to the NOP-In in 5 s: closed, as a target does")
                    self.nop_sent = None
                    self.close()
                    return
                if self.stalled:
                    time.sleep(0.1)
                    continue
                ready, _, _ = select.select([self.c], [], [], 0.1)
                if not ready:
                    continue
                bhs = recv_exact(self.c, 48)
                digests = self.full_feature
                rest = recv_exact(self.c, bhs[4] * 4 + (4 if digests and self.header_digest else 0))
                length = int.from_bytes(bhs[5:8], "big")
                data = recv_exact(self.c, length + (-length % 4)) if length else b""
                if length and digests and self.data_digest:
                    data += recv_exact(self.c, 4)
                if bhs[0] & 0x3F == 0x00 and int.from_bytes(bhs[20:24], "big") == NOP_TTT:
                    if self.nop_sent:
                        say(f"connection {self.n}: the NOP-In was answered in {time.time() - self.nop_sent:.2f} s")
                    self.nop_sent = None
                    continue
                self.t.sendall(bhs + rest + data)
        except (EOFError, OSError):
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

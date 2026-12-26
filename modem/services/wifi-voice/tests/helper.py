#!/usr/bin/env python3
"""Stands in for the helper of a headset, with its words and its socket.

The last byte of the address says what goes wrong: 01 never connects, 02 has
no sound, 03 cannot move ours, 04 dies after a second, others work. It hears
nothing but silence and says how many octets have come when it ends.
"""
import os
import socket
import sys
import threading
import time

fault = os.environ["A22X_HEADSET"][-2:]
fd, rate = os.environ["A22X_HFP_SOUND"].split(":")
sound = socket.socket(fileno=int(fd))
assert sound.type == socket.SOCK_STREAM and rate == "16000"
heard = 0


def listen():
    global heard
    try:
        while data := sound.recv(4096):
            heard += len(data)
    except OSError:
        pass


def speak():
    frame = b"".join(n.to_bytes(2, "little") for n in range(320))
    due = time.monotonic()
    try:
        while True:
            sound.sendall(frame)
            due += 0.02
            time.sleep(max(0, due - time.monotonic()))
    except OSError:
        pass


def tell(word):
    sys.stdout.write(word)
    sys.stdout.flush()


def word():
    got = sys.stdin.read(1)
    if got in ("", "q"):
        with open(os.environ.get("A22X_TEST_HEARD", "/dev/null"), "a") as f:
            f.write(f"{heard}\n")
        os._exit(0)
    return got


sys.stdin = open(0, buffering=1, newline="")
if fault == "01":
    tell("F")
    sys.exit(1)
tell("L")
assert word() == "w"
if fault == "02":
    word()
tell("B")
assert word() == "o"
if fault == "03":
    tell("F")
    sys.exit(1)
for run in (listen, speak):
    threading.Thread(target=run, daemon=True).start()
tell("P")
assert word() == "u"
tell("U")
if fault == "04":
    time.sleep(1)
    os._exit(1)
word()

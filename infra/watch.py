"""Runs in a machine and writes down what a program sees of itself while it is forked.

It looks every 2 ms, and writes a line when its name or address changes or when time jumps.
"""

import fcntl
import socket
import struct
import time


def address(card=b"eth0"):
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as it:
        try:
            got = fcntl.ioctl(it, 0x8915, struct.pack("256s", card))  # SIOCGIFADDR
        except OSError as error:
            return f"none ({error.strerror})"
    return socket.inet_ntoa(got[20:24])


with open("/watched", "w", buffering=1) as out:
    last, seen, woke, looks = time.monotonic(), None, time.monotonic(), 0
    while True:
        now = time.monotonic()
        if now - last > 0.03:
            woke = now
            print(f"-- {1000 * (now - last):.0f} ms went by without a look, after {looks} looks", file=out)
        is_now = socket.gethostname(), address()
        if is_now != seen:
            print(f"+{1000 * (now - woke):.1f} ms: I am {is_now[0]} at {is_now[1]}", file=out)
            seen = is_now
        last, looks = now, looks + 1
        time.sleep(0.002)

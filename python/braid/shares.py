"""Hands out the numbers of a loop to the copies as they ask, so that a quick one does more.

The program keeps the count. It serves the others from a thread of its own, for as long as the fork
lasts, and takes its own part from the same count. The pieces get smaller towards the end: the first
are large, so that few questions are asked, and the last are single numbers, so that all are done at
about the same time.
"""

import selectors
import socket
import struct
import threading
import time

from .errors import Error

_ASK = struct.Struct("!16sIQQ")  # the fork's token, which loop, how many numbers, the smallest piece
_GET = struct.Struct("!QQ")  # from here to there
_NO = 2**64 - 1


class Shares:
    def __init__(self, listen, token, copies):
        self._token, self._copies = token, copies
        self._next, self._lock = {}, threading.Lock()
        self._listener = socket.create_server((listen, 0), backlog=copies)
        self.port = self._listener.getsockname()[1]
        self._stop, self._stopped = socket.socketpair()
        self._thread = None

    def take(self, loop, n, least):
        """The next piece of this loop. It is empty once all is handed out."""
        with self._lock:
            start, whole = self._next.get(loop, (0, n))
            if whole != n:
                raise Error(f"the copies don't agree on a loop: it has {whole} numbers in one and {n} in another")
            stop = min(n, start + max(least, (n - start) // (2 * self._copies)))
            self._next[loop] = stop, n
        return start, stop

    def serve(self):
        """From now on the copies can ask. For the program only."""
        self._thread = threading.Thread(target=self._serve, name="braid-shares", daemon=True)
        self._thread.start()

    def _serve(self):
        with selectors.DefaultSelector() as ready:
            ready.register(self._listener, selectors.EVENT_READ)
            ready.register(self._stopped, selectors.EVENT_READ)
            try:
                while True:
                    for key, _ in ready.select():
                        it = key.fileobj
                        if it is self._stopped:
                            return
                        if it is self._listener:
                            asks, _ = it.accept()
                            asks.settimeout(2)
                            asks.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
                            ready.register(asks, selectors.EVENT_READ)
                        elif not self._answer(it):
                            ready.unregister(it)
                            it.close()
            finally:
                for key in list(ready.get_map().values()):
                    key.fileobj.close()

    def _answer(self, asks):
        try:
            asked = _read(asks, _ASK.size)
            token, loop, n, least = _ASK.unpack(asked)
            if token != self._token:
                return False
            try:
                piece = self.take(loop, n, least)
            except Error:
                piece = _NO, _NO
            asks.sendall(_GET.pack(*piece))
            return True
        except OSError:
            return False

    def close(self):
        """Nothing of this is left afterwards, also not in a copy, which has it all from the program."""
        self._stop.close()
        if self._thread is None:
            self._listener.close()
            self._stopped.close()
        else:
            self._thread.join()
            self._thread = None


class Asks:
    """The same for a copy: it asks the program."""

    def __init__(self, host, port, token, patience):
        self._to, self._token, self._patience, self._link = (host, port), token, patience, None

    def take(self, loop, n, least):
        if self._link is None:
            until = time.monotonic() + self._patience
            while self._link is None:
                try:
                    self._link = socket.create_connection(self._to, timeout=5)
                except OSError as error:
                    if time.monotonic() > until:
                        raise Error(f"this copy can't reach the program for its work: {error}") from None
                    time.sleep(0.05)
            self._link.settimeout(self._patience)
            self._link.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        try:
            self._link.sendall(_ASK.pack(self._token, loop, n, least))
            start, stop = _GET.unpack(_read(self._link, _GET.size))
        except OSError as error:
            raise Error(f"this copy lost the program while it asked for work: {error}") from None
        if start == _NO:
            raise Error("the copies don't agree on a loop: they give it different numbers of turns")
        return start, stop

    def close(self):
        if self._link is not None:
            self._link.close()


def _read(link, size):
    got = b""
    while len(got) < size:
        more = link.recv(size - len(got))
        if not more:
            raise OSError("the other side is gone")
        got += more
    return got

"""Keeps a link to every copy, and hands out the numbers of a loop as they ask, so that a quick one does more.

The program keeps the count. It serves the others from a thread of its own, for as long as the fork
lasts, and takes its own part from the same count. The pieces get smaller towards the end: the first
are large, so that few questions are asked, and the last are single numbers, so that all are done at
about the same time.

A copy says who it is as soon as it runs, and keeps the link for as long as it does. When the link
ends, so has the copy: its system closes it, however the copy ended. When a whole server is gone,
nobody does, and this side finds out by asking for a sign of life.

What a lost copy was given is handed out once more: to the copy that is made in its place, and to any other that
asks. The program itself gets none of it, as that may be what the copy was lost by.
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
_HELLO = 2**32 - 1  # in place of a loop: this is copy number so-and-so in its life so-and-so. It gets no answer
#: A copy whose system is silent for this long is gone, in seconds: when it is asked first, how often after
#: that, and how many times.
_SILENT = 5, 3, 5
#: A program that has not listened for this long is gone, though its machine is there.
_CLOSED = 2
#: How often the program says that it is still there, in seconds.
_WORD = 60
#: A copy that has not said who it is after this long never will.
_LATE = 120
#: For how long a copy tries to say it.
_FIRST = 30


class Alone(Error):
    """A copy has lost the program. That is not a failure of what it does, so another one can do it."""


class _Replaced(Error):
    """A copy asks that was given up as lost."""


class Shares:
    def __init__(self, listen, token, copies, here=lambda: None):
        self._token, self._copies, self._here = token, copies, here
        self._links, self._gone = {}, frozenset()
        self._next, self._lock = {}, threading.Lock()
        self._lives, self._took, self._back = {}, {}, {}
        #: Since when a copy is waited for that has not said who it is.
        self._since = {}
        self._listener = socket.create_server((listen, 0), backlog=copies)
        self.port = self._listener.getsockname()[1]
        self._stop, self._stopped = socket.socketpair()
        self._thread = None

    def take(self, loop, n, least, number=0, life=0):
        """The next piece of this loop for that copy. It is empty once all is handed out."""
        with self._lock:
            if life != self._lives.get(number, 0):
                raise _Replaced("another copy has this one's work")
            start, whole = self._next.get(loop, (0, n))
            if whole != n:
                raise Error(f"the copies don't agree on a loop: it has {whole} numbers in one and {n} in another")
            if number and self._back.get(loop):
                start, end = self._back[loop].pop()
                # Others may help with the rest.
                stop = min(end, start + max(least, (end - start) // 2))
                if stop < end:
                    self._back[loop].append((stop, end))
            else:
                stop = min(n, start + max(least, (n - start) // (2 * self._copies)))
                self._next[loop] = stop, n
            if start < stop:
                self._took.setdefault(number, []).append((loop, start, stop))
        return start, stop

    def again(self, number, life):
        """From now on this copy is the one in that life. What it had before is handed out once more."""
        with self._lock:
            self._lives[number] = life
            self._since[number] = time.monotonic()
            for loop, start, stop in self._took.pop(number, []):
                self._back.setdefault(loop, []).append((start, stop))

    def serve(self):
        """From now on the copies can ask, and `here` is called now and then. For the program only."""
        self._since = dict.fromkeys(range(1, self._copies), time.monotonic())
        self._thread = threading.Thread(target=self._serve, name="braid-shares", daemon=True)
        self._thread.start()

    def gone(self):
        """The copies whose links have ended: the number of each, and which of its lives it was."""
        return self._gone

    def _serve(self):
        word = time.monotonic() + _WORD
        with selectors.DefaultSelector() as ready:
            ready.register(self._listener, selectors.EVENT_READ)
            ready.register(self._stopped, selectors.EVENT_READ)
            try:
                while True:
                    if time.monotonic() >= word:
                        self._here()
                        self._look_for_late_ones()
                        word = time.monotonic() + _WORD
                    for key, _ in ready.select(max(0, word - time.monotonic())):
                        it = key.fileobj
                        if it is self._stopped:
                            return
                        if it is self._listener:
                            asks, _ = it.accept()
                            asks.settimeout(2)
                            asks.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
                            _ask_for_life(asks)
                            ready.register(asks, selectors.EVENT_READ)
                        elif not self._answer(it):
                            ready.unregister(it)
                            if it in self._links:
                                self._gone |= {self._links.pop(it)}
                            it.close()
            finally:
                for key in list(ready.get_map().values()):
                    key.fileobj.close()

    def _look_for_late_ones(self):
        with self._lock:
            late = {number for number, since in self._since.items() if time.monotonic() - since > _LATE}
            self._gone |= {(number, self._lives.get(number, 0)) for number in late}

    def _answer(self, asks):
        try:
            asked = _read(asks, _ASK.size)
            token, loop, n, least = _ASK.unpack(asked)
            if token != self._token:
                return False
            if loop == _HELLO:
                self._links[asks] = n, least
                with self._lock:
                    if least == self._lives.get(n, 0):
                        self._since.pop(n, None)
                return True
            if asks not in self._links:
                return False
            try:
                piece = self.take(loop, n, least, *self._links[asks])
            except _Replaced:
                return False
            except Error:
                piece = _NO, _NO
            asks.sendall(_GET.pack(*piece))
            return True
        except OSError:
            return False

    def close(self):
        """Nothing of this is left afterwards, also not in a copy, which has it all from the program."""
        if self._thread is None:
            self._stop.close()
            self._listener.close()
            self._stopped.close()
        else:
            # Said, as a copy may have this end too, and then closing it here ends nothing.
            self._stop.send(b"x")
            self._thread.join()
            self._stop.close()
            self._thread = None


class Asks:
    """The same for a copy: it asks the program."""

    def __init__(self, host, port, token, patience, number, life=0):
        self._to, self._token, self._patience, self._link = (host, port), token, patience, None
        self._number, self._life = number, life
        until = time.monotonic() + _FIRST
        while self._link is None and time.monotonic() < until:
            try:
                self._reach()
            except ConnectionRefusedError:
                break  # It is tried again when there is something to ask.
            except OSError:
                time.sleep(0.05)

    def _reach(self):
        link = socket.create_connection(self._to, timeout=5)
        try:
            link.settimeout(self._patience)
            link.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
            link.sendall(_ASK.pack(self._token, _HELLO, self._number, self._life))
        except BaseException:
            link.close()
            raise
        self._link = link

    def take(self, loop, n, least):
        until, refused = time.monotonic() + self._patience, None
        while self._link is None:
            try:
                self._reach()
            except OSError as error:
                now = time.monotonic()
                refused = (refused or now) if isinstance(error, ConnectionRefusedError) else None
                if now > until or (refused and now - refused > _CLOSED):
                    raise Alone(f"it can't ask for work: {error}") from None
                time.sleep(0.05)
        try:
            self._link.sendall(_ASK.pack(self._token, loop, n, least))
            start, stop = _GET.unpack(_read(self._link, _GET.size))
        except OSError as error:
            raise Alone(f"the link ended while it asked for work: {error}") from None
        if start == _NO:
            raise Error("the copies don't agree on a loop: they give it different numbers of turns")
        return start, stop

    def close(self):
        if self._link is not None:
            self._link.close()


def _ask_for_life(link):
    link.setsockopt(socket.SOL_SOCKET, socket.SO_KEEPALIVE, 1)
    # The first has another name on a Mac.
    first = getattr(socket, "TCP_KEEPIDLE", None) or socket.TCP_KEEPALIVE
    for what, value in zip((first, socket.TCP_KEEPINTVL, socket.TCP_KEEPCNT), _SILENT):
        link.setsockopt(socket.IPPROTO_TCP, what, value)
    # While something sent is on its way the system does not ask, but goes on sending it for a quarter of an hour.
    if hasattr(socket, "TCP_USER_TIMEOUT"):
        when, every, times = _SILENT
        link.setsockopt(socket.IPPROTO_TCP, socket.TCP_USER_TIMEOUT, 1000 * (when + every * times))


def _read(link, size):
    got = b""
    while len(got) < size:
        more = link.recv(size - len(got))
        if not more:
            raise OSError("the other side is gone")
        got += more
    return got

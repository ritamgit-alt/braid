"""Copies that are virtax machines, forked from the one this program runs in.

`braidd` does it: a virtax host service, which every machine reaches at one address. Its source says
what can be asked of it.

The machine is frozen at some moment after the program asked, and the copies go on from that moment.
Whatever the program had heard by then, they have heard too. So nothing it hears before the freeze
may tell it which one it is. It asks "who am I?" over and over, each time on a new connection, and
`braidd` only says once the freeze is over. A copy that wakes in the middle of a question gets no
answer, because its address is a new one. It gives up soon, and asks again.
"""

import os
import socket
import time

from .errors import Error

SERVICE = os.environ.get("BRAID_SERVICE", "169.254.70.77")
PORT = 7077
#: How long the machine and its copies may take to go on, in seconds.
PATIENCE = 60


class NoAnswer(Error):
    """Braid's service is not there, or this machine can't reach it."""

    def __init__(self, why):
        super().__init__(f"Braid's service at {SERVICE} does not answer: {why}")


def _address():
    """This machine's address, as the service sees it. Nothing is sent."""
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as it:
        it.connect((SERVICE, PORT))
        return it.getsockname()[0]


class Machines:
    """The copies of one fork."""

    listen = "0.0.0.0"

    def __init__(self):
        self._id = os.urandom(16).hex()
        self._ended, self._looked = frozenset(), 0.0
        self.host = "127.0.0.1"
        self._forked = False

    def _talk(self, line, seconds):
        with socket.create_connection((SERVICE, PORT), timeout=seconds) as it:
            it.sendall(line.encode())
            with it.makefile() as answers:
                return answers.readline()

    def _ask(self, what, more="", seconds=0.1):
        answer = self._talk(f"{what} {self._id} {more}".strip() + "\n", seconds)
        if not answer.endswith("\n"):
            raise OSError("the answer was cut short")
        word, _, rest = answer.strip().partition(" ")
        if word == "no":
            raise Error(f"Braid's service says: {rest}")
        return word, rest

    def _insist(self, what, more="", tries=8):
        seconds = 0.1
        for turn in range(tries):
            try:
                return self._ask(what, more, seconds)
            except OSError as error:
                last, seconds = error, min(2 * seconds, 2)
                time.sleep(0.01)
        raise NoAnswer(last)

    def fork(self, copies):
        """Returns 0 in the program itself, and in each copy its number, from 1."""
        if copies == 1:
            return 0
        self._forked = True
        before = _address()
        try:
            return self._fork(copies)
        except BaseException:
            # A copy that can't find out which one it is may not go on as if it were the program.
            if _address() != before:
                os._exit(1)
            raise

    def _fork(self, copies):
        # From here on the machine can be frozen. In a copy this may be the second time it is said,
        # which is fine: a fork is asked for once, however often it is said.
        try:
            self._insist("fork", copies)
        except NoAnswer:
            raise
        except Error as error:
            # A copy that wakes in the middle of this is told that copies can't fork. It is one.
            said = error
        else:
            said = None
        until = time.monotonic() + PATIENCE
        seconds = 0.1
        while True:
            try:
                word, rest = self._ask("who", seconds=seconds)
            except Error as error:
                raise said or error from None
            except OSError as error:
                word, seconds = "", min(1.5 * seconds, 2)
                if time.monotonic() > until:
                    raise NoAnswer(error) from None
            if word == "you":
                number, self.host = rest.split(" ")
                return int(number)
            if time.monotonic() > until:
                raise Error(f"the machine was not forked within {PATIENCE} seconds")
            time.sleep(0.005)

    def ended(self):
        """The copies that are no more."""
        if self._forked and time.monotonic() - self._looked > 0.25:
            self._ended = frozenset(map(int, self._insist("ended")[1].split()))
            self._looked = time.monotonic()
        return self._ended.__contains__

    def leave(self, well):
        """The last thing a copy does. `well` is whether the program has what it did."""
        self._insist("done" if well else "lost")

    def stop(self, well, patience=0.0):
        """Ends the copies, which are all done if it went `well`. The service sees to it."""
        if self._forked:
            self._insist("end", "well" if well else "")
            self._forked = False

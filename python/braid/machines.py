"""Copies that are virtax machines, forked from the one this program runs in.

`braidd` does it: a virtax host service, which every machine reaches at one address. Its source says
what can be asked of it.

The machine is frozen at some moment after the program asked, and the copies go on from that moment.
Whatever the program had heard by then, they have heard too. So nothing it hears before the freeze
may tell it which one it is. It asks "who am I?" over and over, each time on a new connection, and
`braidd` only says once the freeze is over. A copy that wakes in the middle of a question gets no
answer, because its address is a new one. It gives up soon, and asks again.

If the server that the program runs on is lost, `braidd` on another one starts the program again from that same
moment. It then hears that it is number 0, in a machine with another address, and goes on as the program.

`braidd` can end at any time. virtax starts it again after some seconds, and it goes on with the forks
there are. So nothing here takes one missing answer for the end.
"""

import os
import socket
import sys
import time
import warnings

from .errors import Error

SERVICE = os.environ.get("BRAID_SERVICE", "169.254.70.77")
PORT = 7077
#: How long the machine and its copies may take to go on, in seconds.
PATIENCE = 60
#: How long the service may be away when a fork is asked for. Later it is missed for PATIENCE seconds.
AT_FIRST = 10
#: In a copy's machine: what the copy prints. It is there for as long as the machine is.
PRINTED = "/tmp/braid-copy.log"


class NoAnswer(Error):
    """Braid's service is not there, or this machine can't reach it."""

    def __init__(self, why):
        super().__init__(f"Braid's service at {SERVICE} does not answer: {why}")


def _address():
    """This machine's address, as the service sees it. Nothing is sent."""
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as it:
        it.connect((SERVICE, PORT))
        return it.getsockname()[0]


def _on_its_own():
    """Takes a copy, or the program in another machine, out of the group of processes that it was started in.

    Who started the program with `vx machine exec` is connected to the first machine only. In a copy virtax's init
    finds nobody at the other end, and ends that group: at the first thing it prints, and since 0.1.26 also without
    that, within 20 seconds.
    """
    # Python warns of threads that a child does not have. Here nothing waits for them.
    warnings.simplefilter("ignore", DeprecationWarning)
    try:
        os.setsid()
    except PermissionError:
        # It leads the group and can't leave it. Its child can, and has all that it has.
        child = os.fork()
        if child:
            # What stays open here would seem to be in use: the program's name in this machine, and its ports.
            os.closerange(3, os.sysconf("SC_OPEN_MAX"))
            os._exit(os.waitstatus_to_exitcode(os.waitpid(child, 0)[1]) & 255)
        os.setsid()
    # Nobody reads what it prints either, and then it can't be written.
    try:
        file = os.open(PRINTED, os.O_WRONLY | os.O_CREAT | os.O_APPEND | os.O_NOFOLLOW, 0o600)
    except OSError:
        file = os.open(os.devnull, os.O_WRONLY)
    os.dup2(file, 1)
    os.dup2(file, 2)
    os.close(file)


class Machines:
    """The copies of one fork."""

    listen = "0.0.0.0"

    def __init__(self):
        self._id = os.urandom(16).hex()
        self._ended, self._looked, self._away = frozenset(), 0.0, None
        self.host = "127.0.0.1"
        self._forked, self._patience, self._only = False, PATIENCE, None
        #: How often this copy was lost before.
        self.life = 0
        self._wanted = {}
        #: The program's address, until this is known to be a copy and on its own.
        self._before = None
        #: Whether this is the program, started again in another machine, as its own server was lost.
        self.moved = False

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

    def _insist(self, what, more="", patience=PATIENCE):
        seconds, pause = 0.1, 0.01
        until = time.monotonic() + patience
        while True:
            try:
                return self._ask(what, more, seconds)
            except OSError as error:
                if time.monotonic() > until:
                    raise NoAnswer(error) from None
            self._leave_if_a_copy()
            time.sleep(pause)
            seconds, pause = min(2 * seconds, 2), min(2 * pause, 0.2)

    def fork(self, copies, again=0):
        """Returns 0 in the program itself, and in each copy its number, from 1.

        The service can make each copy `again`, however often, for as long as the fork is not over. If this
        machine's server is lost, it starts the program itself again, up to `again` times.
        """
        if copies == 1:
            return 0
        self._be_the_only_one()
        self._forked = True
        before = self._before = _address()
        try:
            number = self._fork(copies, again)
            self.moved = number == 0 and _address() != before
            if number or self.moved:
                self._leave_the_group()
            return number
        except BaseException as error:
            # A copy that can't find out which one it is may not go on as if it were the program.
            if _address() != before:
                self._give_up(error)
            raise
        finally:
            self._before = None

    def _leave_the_group(self):
        if self._before is not None:
            self._before = None
            _on_its_own()

    def _leave_if_a_copy(self):
        """While the service is away a copy can't learn its number, but its address shows that it is one.

        It may not wait for the number: by the time the service is back, virtax's init would have ended it.
        """
        try:
            if self._before is not None and _address() != self._before:
                self._leave_the_group()
        except OSError:
            pass  # It has no address just now.

    def _give_up(self, error):
        """Ends a copy that is of no use. It says so, as its machine would go on, and nobody would know."""
        try:
            self._leave_the_group()
            print(f"a copy can't find out which one it is, and ends: {error}", file=sys.stderr, flush=True)
            self.leave(False)
        except (Error, OSError):
            pass  # The program finds out by itself, but only after a while.
        finally:
            os._exit(1)

    def _be_the_only_one(self):
        """Takes a name that one program in this machine can have, and that is free again however it ends.

        So when a program asks for a fork, the service knows that an earlier one of this machine is over, also if
        the program that asked for it was killed and could not say so.
        """
        if sys.platform != "linux":
            return
        self._only = socket.socket(socket.AF_UNIX)
        try:
            self._only.bind("\0braid-fork")
        except OSError:
            self._only.close()
            why = "another program in this machine is forked just now, and a machine has one fork at a time"
            raise Error(why) from None

    def _fork(self, copies, again=0):
        # From here on the machine can be frozen. In a copy this may be the second time it is said,
        # which is fine: a fork is asked for once, however often it is said.
        try:
            self._insist("fork", f"{copies} {again}", AT_FIRST)
        except NoAnswer:
            # Maybe there is no such service at all. Then it is not waited for again, to end the fork.
            self._patience = 1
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
                self._leave_if_a_copy()
                if time.monotonic() > until:
                    raise NoAnswer(error) from None
            if word == "you":
                number, self.host, life = rest.split(" ")
                self.life = int(life)
                return int(number)
            if time.monotonic() > until:
                raise Error(f"the machine was not forked within {PATIENCE} seconds")
            time.sleep(0.005)

    def ended(self):
        """The copies that are no more."""
        if self._forked and time.monotonic() - self._looked > 0.25:
            try:
                # Said each time, as a service that crashed and is back may have forgotten.
                for number, life in self._wanted.items():
                    self._ask("again", f"{number} {life}", seconds=0.5)
                self._ended = frozenset(map(int, self._ask("ended", seconds=0.5)[1].split()))
                self._away = None
            except OSError as error:
                # The copies work on without the service, and send what they did to this program.
                self._away = self._away or time.monotonic()
                if time.monotonic() - self._away > PATIENCE:
                    raise NoAnswer(error) from None
            self._looked = time.monotonic()
        return self._ended.__contains__

    def again(self, number, life):
        """Makes this copy once more from where all of them began. It is asked for with the next `ended`."""
        self._wanted[number] = life
        self._ended -= {number}
        self._looked = 0.0

    def here(self):
        """Says that this program still wants the fork. Without a word for long the service ends it."""
        try:
            if self._forked:
                self._ask("ended", seconds=0.5)
        except (Error, OSError):
            pass  # What is wrong is said to who can do something about it: `ended`.

    def leave(self, well):
        """The last thing a copy does. `well` is whether the program has what it did."""
        self._insist("done" if well else "lost")

    def stop(self, well, patience=0.0):
        """Ends the copies, which are all done if it went `well`. The service sees to it."""
        if self._forked:
            self._forked = False
            try:
                self._insist("end", "well" if well else "", self._patience)
            except NoAnswer as error:
                # The program has what it wanted, or another error to tell of.
                warnings.warn(f"{error}. Until it is back, what is left of a fork stays", RuntimeWarning, stacklevel=3)
        if self._only is not None:
            self._only.close()

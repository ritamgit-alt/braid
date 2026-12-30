"""Fork a running program into many copies, and merge what they wrote back into it.

    import braid

    a = braid.zeros((1000, 1000))
    with braid.fork(16) as me:
        for row in me.each(1000):
            a[row] = work(row)
    # The copies are gone, and `a` has everyone's rows.

The program itself is copy 0 and works too. Only Braid's own arrays are merged. Everything else a
copy does to its memory ends with it.
"""

import ctypes
import os
import sys
import time
import traceback

import numpy

from . import _native
from .errors import Conflict, CopyFailed, CopyLost, Error
from .machines import NoAnswer
from .shares import Alone, Asks, Shares

__all__ = ["Conflict", "CopyFailed", "CopyLost", "Error", "array", "fork", "memory", "zeros"]

MOST_COPIES = 64
#: How long a copy tries to reach the program it came from.
_REACH = 60
#: How often the program asks what its copies are while it works, in seconds. A link that ends it sees at once.
_LOOK = 1

_ELEMENTS = (1, 2, 4, 8, 16)
_ONE, _SUM_WHOLE, _SUM_FLOAT = range(3)


class _Memory:
    def __init__(self, size):
        self.arena = _native.arena(size)
        self.start = _native.memory(self.arena)
        self.arrays = []

    def element(self, at):
        for start, name, dtype, shape in reversed(self.arrays):
            if start <= at:
                index = numpy.unravel_index((at - start) // dtype.itemsize, shape)
                return name, tuple(int(i) for i in index)
        raise AssertionError("a conflict outside every array")


_memory = None
_forked = False


def _home():
    """What the copies are. BRAID_COPIES says: `machines` forked by virtax, or `processes` here."""
    kind = os.environ.get("BRAID_COPIES", "processes")
    if kind == "machines":
        from .machines import Machines

        return Machines()
    if kind == "processes":
        from .processes import Processes

        return Processes()
    raise Error(f"BRAID_COPIES is {kind}, and can be machines or processes")


def memory(size):
    """Sets how many bytes all of Braid's arrays can have together, before the first is made.

    Without this it is 4 GiB. Only what is written takes memory.
    """
    global _memory
    if _memory is not None:
        raise Error("Braid's memory is in use already, so set its size before the first array")
    _memory = _Memory(size)


def zeros(shape, dtype=float, *, sum=False, name=None):
    """An array of zeros whose changes come back from the copies.

    Two copies may not change the same element, unless `sum` is set. Then what each copy added to
    an element is added up. `name` is what a conflict calls the array.
    """
    if _forked:
        raise Error("make Braid's arrays before the fork, so that every copy has them")
    if _memory is None:
        memory(4 << 30)
    dtype = numpy.dtype(dtype)
    shape = tuple(int(n) for n in (shape if hasattr(shape, "__iter__") else (shape,)))
    if dtype.kind not in "biufcmM" or dtype.itemsize not in _ELEMENTS or not dtype.isnative:
        raise TypeError(f"Braid can't merge elements of type {dtype}")
    rule = _ONE
    if sum:
        rule = {"i": _SUM_WHOLE, "u": _SUM_WHOLE, "f": _SUM_FLOAT}.get(dtype.kind)
        if rule is None or dtype == numpy.float16:
            raise TypeError(f"Braid can't add up elements of type {dtype}")
    count = 1
    for n in shape:
        count *= n
    if count <= 0:
        raise ValueError(f"Braid can't make an array of shape {shape}")
    size = count * dtype.itemsize
    at = _native.allocate(_memory.arena, size, dtype.itemsize, rule)
    _memory.arrays.append((at, name or f"array {len(_memory.arrays)}", dtype, shape))
    memory_of_it = (ctypes.c_uint8 * size).from_address(_memory.start + at)
    return numpy.frombuffer(memory_of_it, dtype).reshape(shape)


def array(values, dtype=None, *, sum=False, name=None):
    """Like `zeros`, with these values in it."""
    values = numpy.asarray(values, dtype)
    made = zeros(values.shape, values.dtype, sum=sum, name=name)
    made[...] = values
    return made


class Me:
    """Which copy this is."""

    def __init__(self, number, copies, shares=None, look=lambda: None):
        self.number, self.copies = number, copies
        self._shares, self._look, self._loops = shares, look, 0

    def each(self, of, *, least=1):
        """The numbers of `range(of)`, or the items of a list, each in one copy only.

        A copy gets more whenever it is done with what it has, so quick ones do more, and the program
        begins before the others are there. All copies have to run the same loops in the same order.
        Who gets what is different each time: what is done for a number may depend only on the number.
        `least` is how many at least are handed out at once, for loops with very short turns.

        In the program this raises what is wrong when a copy fails or is lost, instead of the next number:
        nothing will be merged then, so the rest of the work would be in vain.
        """
        items = range(of) if hasattr(of, "__index__") else of
        if least < 1:
            raise ValueError("at least 1 number has to be handed out at once")
        loop, self._loops = self._loops, self._loops + 1

        def turns():
            while True:
                start, stop = self._shares.take(loop, len(items), least)
                if start == stop:
                    return
                for at in range(start, stop):
                    self._look()
                    yield items[at]

        return turns()

    def share(self, n):
        """This copy's part of `range(n)`, in one piece."""
        return slice(n * self.number // self.copies, n * (self.number + 1) // self.copies)

    def stride(self, n):
        """This copy's part of `range(n)`, spread out. Use it when some parts are more work."""
        return slice(self.number, n, self.copies)

    def rng(self, seed):
        """Random numbers of this copy's own. Other generators go on alike in every copy."""
        return numpy.random.default_rng([seed, self.number])


class fork:
    """Goes on in `copies` copies of the program, this one among them, until the block ends.

    After its own part the program waits for the others, at most `timeout` seconds if that is set.

    A copy that is lost, say with its server, is made once more from where the block began, up to `again` times.
    It does its part from the start, and nothing the lost one did counts, so the result is the same. But what a
    copy does outside of its memory, like sending a mail, can then happen twice. With `again=0` a lost copy ends
    the fork.

    If the server of the program itself is lost, the program is started again on another one, from where the block
    began, also up to `again` times. Then `moved` is true. What it prints from there on is in the new machine, in
    /tmp/braid-copy.log, as nobody is connected to that.

    When a copy fails or is lost for good the program stops waiting, or stops already in the middle of its part if
    that is a loop over `each`.
    """

    def __init__(self, copies, *, timeout=None, again=2):
        if not 1 <= copies <= MOST_COPIES:
            raise ValueError(f"a fork can have 1 to {MOST_COPIES} copies, not {copies}")
        if again < 0:
            raise ValueError("a lost copy can be made again 0 times or more often")
        self._copies, self._timeout, self._again = copies, timeout, again
        self.changed = None
        #: The numbers of the copies that were lost and made again, in that order.
        self.made_again = []
        #: Whether the program goes on in another machine than it asked for the fork in, as its server was lost.
        self.moved = False
        self._waiting = self._wrong = None
        self._seen, self._looked = frozenset(), 0.0

    def __enter__(self):
        global _forked
        if _forked:
            raise Error("a copy can't fork again yet")
        if _memory is None:
            memory(4 << 30)
        _native.settle(_memory.arena)
        self._home = _home()
        gate = _native.gate(self._home.listen.encode())
        token = (ctypes.c_uint8 * 16)()
        port = _native.gate_port(gate, token)
        shares = Shares(self._home.listen, bytes(token), self._copies, self._home.here)
        # What is still to be written would be written by every copy.
        sys.stdout.flush()
        sys.stderr.flush()
        try:
            number = self._home.fork(self._copies, self._again)
        except BaseException:
            _native.gate_close(gate)
            shares.close()
            self._home.stop(False)
            raise
        self._number, self.moved = number, self._home.moved
        self._to = (self._home.host.encode(), port, token, number, self._home.life)
        if number:
            _native.gate_close(gate)
            shares.close()
            shares = Asks(self._home.host, shares.port, bytes(token), _REACH, number, self._home.life)
        else:
            try:
                self._waiting = _native.receive(gate, _memory.arena, self._copies)
            except BaseException:
                shares.close()
                self._home.stop(False)
                raise
            shares.serve()
        self._shares = shares
        _forked = True
        return Me(number, self._copies, shares) if number else Me(0, self._copies, shares, self._look)

    def __exit__(self, kind, value, trace):
        global _forked
        if self._number:
            self._report(kind, value, trace)
        _forked = False
        try:
            if kind is None:
                self._join()
        except BaseException:
            kind = Error
            raise
        finally:
            if self._waiting is not None:
                _native.give_up(self._waiting)
            self._shares.close()
            self._home.stop(kind is None, patience=5.0 if kind is None else 0.0)
            if kind is not None:
                _native.undo(_memory.arena)

    def _report(self, kind, value, trace):
        """The end of a copy. Nothing after the block runs in it, whatever happens."""
        code = 1
        try:
            if kind is None:
                try:
                    _native.send(_memory.arena, *self._to, _REACH)
                    code = 0
                except OSError as error:
                    value = Alone(error)
            if isinstance(value, Alone):
                # Nobody is told. The program sees that this copy is gone, and may have it made again.
                print(f"copy {self._number} has lost the program it came from: {value}", file=sys.stderr)
            elif kind is not None:
                message = "".join(traceback.format_exception(kind, value, trace)).encode()
                _native.send_failure(*self._to, message, len(message), _REACH)
        except OSError as error:
            print(f"copy {self._number} failed, and can't tell the program it came from: {error}", file=sys.stderr)
        except BaseException:
            traceback.print_exc()
        finally:
            try:
                sys.stdout.flush()
                sys.stderr.flush()
                self._home.leave(code == 0)
            finally:
                os._exit(code)

    def _left(self, milliseconds):
        """Waits, and returns the copies that have not reported. Those are none once a copy failed."""
        missing, nobody = (ctypes.c_uint32 * self._copies)(), None
        # In this order: a copy that has ended and is missing after that will never report.
        try:
            ended = self._home.ended()
        except NoAnswer as error:
            nobody = error
        gone = self._shares.gone()
        left = missing[: _native.wait(self._waiting, milliseconds, missing, self._copies)]
        for number in left:
            if (number, self.made_again.count(number)) in gone or (nobody is None and ended(number)):
                self._make_again(number)
        return left, nobody

    def _make_again(self, number):
        lost = self.made_again.count(number)
        if lost >= self._again:
            times = f", {lost + 1} times in a row" if lost else ""
            raise CopyLost(number, f"ended before its work was done{times}")
        # In this order. The lost one may still be alive somewhere, and must not count from here on.
        life = _native.again(self._waiting, number)
        if life:
            self.made_again.append(number)
            self._shares.again(number, life)
            self._home.again(number, life)

    def _look(self):
        """What the program does between two pieces of its work: it raises what is wrong with a copy."""
        gone, now = self._shares.gone(), time.monotonic()
        if gone is self._seen and now - self._looked < _LOOK:
            return
        self._seen, self._looked = gone, now
        try:
            self._left(0)
            if _native.failed(self._waiting):
                self._take_in()
        except Error as error:
            # The block may catch this, but it can't end well any more.
            self._wrong = error
            raise

    def _join(self):
        if self._wrong is not None:
            raise self._wrong
        start = time.monotonic()
        while True:
            left, nobody = self._left(50)
            if not left:
                return self._take_in()
            if nobody is not None:
                raise nobody
            if self._timeout is not None and time.monotonic() - start >= self._timeout:
                raise CopyLost(left[0], f"was not done {self._timeout} seconds after this program")

    def _take_in(self):
        """Merges what the copies reported, or raises why that can't be."""
        waiting, self._waiting = self._waiting, None
        joined, which = _native.Joined(), (ctypes.c_uint32 * self._copies)()
        found = _native.join(_memory.arena, waiting, joined, which)
        who = which[: joined.copies]
        if found == 1:
            raise Conflict(*_memory.element(joined.at), who)
        if found == 2:
            raise CopyFailed(who[0], _native.error().decode())
        if found == 3:
            raise CopyLost(who[0], "is missing")
        self.changed = joined.changed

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
from .shares import Asks, Shares

__all__ = ["Conflict", "CopyFailed", "CopyLost", "Error", "array", "fork", "memory", "zeros"]

MOST_COPIES = 64
#: How long a copy tries to reach the program it came from.
_REACH = 60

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

    def __init__(self, number, copies, shares=None):
        self.number, self.copies = number, copies
        self._shares, self._loops = shares, 0

    def each(self, of, *, least=1):
        """The numbers of `range(of)`, or the items of a list, each in one copy only.

        A copy gets more whenever it is done with what it has, so quick ones do more, and the program
        begins before the others are there. All copies have to run the same loops in the same order.
        Who gets what is different each time: what is done for a number may depend only on the number.
        `least` is how many at least are handed out at once, for loops with very short turns.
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
    """

    def __init__(self, copies, *, timeout=None):
        if not 1 <= copies <= MOST_COPIES:
            raise ValueError(f"a fork can have 1 to {MOST_COPIES} copies, not {copies}")
        self._copies, self._timeout = copies, timeout
        self.changed = None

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
            number = self._home.fork(self._copies)
        except BaseException:
            _native.gate_close(gate)
            shares.close()
            self._home.stop(False)
            raise
        self._number = number
        self._to = (self._home.host.encode(), port, token)
        if number:
            _native.gate_close(gate)
            shares.close()
            shares = Asks(self._home.host, shares.port, bytes(token), _REACH, number)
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
        return Me(number, self._copies, shares)

    def __exit__(self, kind, value, trace):
        global _forked
        if self._number:
            self._report(kind, value, trace)
        _forked = False
        try:
            if kind is None:
                self._join()
            else:
                _native.give_up(self._waiting)
        except BaseException:
            kind = Error
            raise
        finally:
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
                    _native.send(_memory.arena, *self._to, self._number, _REACH)
                    code = 0
                except OSError as error:
                    kind, value, trace = type(error), error, error.__traceback__
            if kind is not None:
                message = "".join(traceback.format_exception(kind, value, trace)).encode()
                _native.send_failure(*self._to, self._number, message, len(message), _REACH)
        except BaseException:
            traceback.print_exc()
        finally:
            try:
                sys.stdout.flush()
                sys.stderr.flush()
                self._home.leave(code == 0)
            finally:
                os._exit(code)

    def _join(self):
        waiting, missing = self._waiting, (ctypes.c_uint32 * self._copies)()
        start = time.monotonic()
        try:
            while True:
                # In this order: a copy that has ended and is missing after that will never report.
                ended, gone = self._home.ended(), self._shares.gone()
                left = _native.wait(waiting, 50, missing, self._copies)
                if not left:
                    break
                for number in missing[:left]:
                    if ended(number) or number in gone:
                        raise CopyLost(number, "ended before its work was done")
                if self._timeout is not None and time.monotonic() - start >= self._timeout:
                    raise CopyLost(missing[0], f"was not done {self._timeout} seconds after this program")
        except BaseException:
            _native.give_up(waiting)
            raise
        joined = _native.Joined()
        found = _native.join(_memory.arena, waiting, joined, missing)
        who = missing[: joined.copies]
        if found == 1:
            raise Conflict(*_memory.element(joined.at), who)
        if found == 2:
            raise CopyFailed(who[0], _native.error().decode())
        if found == 3:
            raise CopyLost(who[0], "is missing")
        self.changed = joined.changed

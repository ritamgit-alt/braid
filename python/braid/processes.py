"""Copies that are processes on this computer, to develop and test without virtax.

A process forks the way a machine does: it goes on from the same line with the same memory. What
this can't show is what only machines have: other servers, other addresses, and the time it takes.
"""

import os
import signal
import socket
import struct
import time

_ASK = struct.Struct("=II")  # which copy, and in which life it is to be made, or 0 to ask if it still runs


class Processes:
    """The copies of one fork."""

    #: Where the copies reach the program they came from, and where it listens for them.
    host = listen = "127.0.0.1"

    def __init__(self):
        self._running = {}
        self._point = self._keeper = None
        #: How often this copy was lost before.
        self.life = 0
        #: A program with processes as copies has no other machine to go on in.
        self.moved = False

    def fork(self, copies, again=0):
        """Returns 0 in the program itself, and in each copy its number, from 1.

        If a copy may have to be made `again`, one more process keeps the program's memory as it is now.
        """
        if copies > 1 and again:
            number = self._keep()
            if number:
                return number
        for number in range(1, copies):
            process = os.fork()
            if process == 0:
                self._become_a_copy(self._point)
                return number
            self._running[number] = process
        return 0

    def _become_a_copy(self, link):
        self._running, self._point, self._keeper = {}, None, None
        if link is not None:
            link.close()

    def _keep(self):
        """Starts the process that stays as it is. Copies that are made of it return from here too."""
        self._point, link = socket.socketpair()
        self._keeper = os.fork()
        if self._keeper:
            link.close()
            return 0
        self._point.close()
        # An interrupt from the keyboard is for the program, whose end is this one's too.
        before = signal.signal(signal.SIGINT, signal.SIG_IGN)
        made = {}
        while True:
            asked = link.recv(_ASK.size)
            if not asked:
                for process in made.values():
                    os.kill(process, signal.SIGKILL)
                    os.waitpid(process, 0)
                os._exit(0)
            number, life = _ASK.unpack(asked)
            if life:
                if number in made:
                    _end(made.pop(number))
                process = os.fork()
                if process == 0:
                    signal.signal(signal.SIGINT, before)
                    self._become_a_copy(link)
                    self.life = life
                    return number
                made[number] = process
            elif number in made and os.waitpid(made[number], os.WNOHANG)[0]:
                del made[number]
            link.sendall(_ASK.pack(number, number in made))

    def _ask(self, number, life):
        self._point.sendall(_ASK.pack(number, life))
        return _ASK.unpack(self._point.recv(_ASK.size))[1]

    def ended(self):
        """The copies that are no more."""
        for number, process in list(self._running.items()):
            if not (self._ask(number, 0) if process is None else os.waitpid(process, os.WNOHANG)[0] == 0):
                del self._running[number]
        return lambda number: number not in self._running

    def again(self, number, life):
        """Makes this copy once more from where all of them began."""
        process = self._running.pop(number, None)
        if process is not None:
            _end(process)
        self._ask(number, life)
        # It is a child of the process that keeps the memory.
        self._running[number] = None

    def here(self):
        """Says that this program still wants the fork."""

    def leave(self, well):
        """The last thing a copy does."""

    def stop(self, well, patience=0.0):
        """Ends the copies. They have `patience` seconds to end by themselves."""
        until = time.monotonic() + patience
        while self._running and time.monotonic() < until:
            self.ended()
            time.sleep(0.001)
        for process in self._running.values():
            if process is not None:
                _end(process)
        self._running = {}
        if self._keeper is not None:
            self._point.close()
            os.waitpid(self._keeper, 0)
            self._point = self._keeper = None


def _end(process):
    os.kill(process, signal.SIGKILL)
    os.waitpid(process, 0)

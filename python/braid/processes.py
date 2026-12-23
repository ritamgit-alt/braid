"""Copies that are processes on this computer, to develop and test without virtax.

A process forks the way a machine does: it goes on from the same line with the same memory. What
this can't show is what only machines have: other servers, other addresses, and the time it takes.
"""

import os
import signal
import time


class Processes:
    """The copies of one fork."""

    #: Where the copies reach the program they came from, and where it listens for them.
    host = listen = "127.0.0.1"

    def __init__(self):
        self._running = {}

    def fork(self, copies):
        """Returns 0 in the program itself, and in each copy its number, from 1."""
        for number in range(1, copies):
            process = os.fork()
            if process == 0:
                self._running = {}
                return number
            self._running[number] = process
        return 0

    def ended(self):
        """The copies that are no more."""
        for number, process in list(self._running.items()):
            if os.waitpid(process, os.WNOHANG)[0]:
                del self._running[number]
        return lambda number: number not in self._running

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
            os.kill(process, signal.SIGKILL)
        for process in self._running.values():
            os.waitpid(process, 0)
        self._running = {}

"""Copies that are lost and made again. The result has to be what it is when none is lost."""

import os
import random
import signal
import threading
import time
import unittest
from unittest import mock

import numpy as np
from common import Case

import braid
from braid import shares
from braid.processes import Processes

rows = braid.zeros((400, 50), "i8", name="rows")
count = braid.zeros(400, "i4", sum=True, name="count")
parts = braid.zeros(1000, "i8", name="parts")
total = braid.zeros(1, "i8", sum=True, name="total")


def dies(within):
    """This copy is killed after a while, wherever it is by then. Each does so at another moment."""

    def kill(after=random.Random(os.urandom(8)).uniform(0, within)):
        time.sleep(after)
        os.kill(os.getpid(), signal.SIGKILL)

    threading.Thread(target=kill, daemon=True).start()


class LivesOn(Processes):
    """A copy that is given up as lost is still alive here, as on a server that is only out of reach."""

    def __init__(self):
        super().__init__()
        self.given_up = []

    def again(self, number, life):
        # It may have ended by itself already.
        self.given_up += filter(None, [self._running.pop(number, None)])
        super().again(number, life)

    def stop(self, well, patience=0.0):
        # They get the time to do whatever harm they can.
        until = time.monotonic() + 5
        while any(os.waitpid(it, os.WNOHANG)[0] == 0 for it in self.given_up[-1:]) and time.monotonic() < until:
            time.sleep(0.01)
        self.given_up = self.given_up[:-1]
        super().stop(well, patience)


class Again(Case):
    def setUp(self):
        for it in (rows, count, parts, total):
            it[...] = 0

    def right(self):
        self.assertTrue((rows == np.arange(400)[:, None] + 1).all())
        self.assertEqual(count.tolist(), [1] * 400, "work was lost, or counts twice")
        self.assertEqual(parts.tolist(), list(range(1000)))
        self.assertEqual(total[0], 4950)

    def work(self, me, pause=0.0):
        """Every way to share out work, one after the other."""
        for row in me.each(400):
            time.sleep(pause)
            rows[row] = row + 1
            count[row] += 1
        parts[me.share(1000)] = np.arange(1000)[me.share(1000)]
        for number in me.each(100, least=3):
            total[0] += number

    def test_whatever_copies_die_the_result_is_right(self):
        lost = 0
        for turn in range(40):
            self.setUp()
            fork = braid.fork(2 + turn % 5, again=5)
            with fork as me:
                if me.number and me._shares._life < 5:
                    dies(within=0.06)
                self.work(me, 0.0002)
            self.right()
            lost += len(fork.made_again)
        self.assertGreater(lost, 30)

    def test_a_copy_that_was_given_up_too_early_can_do_no_harm(self):
        with mock.patch.object(braid, "_home", LivesOn):
            for turn in range(20):
                self.setUp()
                fork = braid.fork(3)
                with fork as me:
                    if me.number == 2 and me._shares._life == 0:
                        # The program loses sight of it somewhere in its work, and it does not know.
                        def cut(link=me._shares._link):
                            time.sleep(0.003 * turn)
                            link.shutdown(2)

                        threading.Thread(target=cut, daemon=True).start()
                    self.work(me, 0.0002)
                self.right()
                self.assertIn(fork.made_again, ([2], []))
            self.setUp()

    def test_one_that_was_given_up_and_is_done_first_is_not_taken(self):
        with mock.patch.object(braid, "_home", LivesOn):
            fork = braid.fork(2)
            with fork as me:
                if me.number:
                    first = me._shares._life == 0
                    if first:
                        me._shares._link.close()
                        me._shares._link = None
                    # The first is done much earlier than the one in its place, and tries to say so.
                    time.sleep(0.3 if first else 0.8)
                    parts[0] = 1 if first else 2
                    total[0] += 1
            self.assertEqual((fork.made_again, parts[0], total[0]), ([1], 2, 1))

    def test_a_copy_that_is_lost_each_time_ends_the_fork(self):
        for again, times in ((0, ""), (1, ", 2 times in a row"), (3, ", 4 times in a row")):
            self.setUp()
            fork = braid.fork(3, again=again)
            with self.assertRaisesRegex(braid.CopyLost, f"^copy 1 ended before its work was done{times}$"):
                with fork as me:
                    parts[me.number] = 7
                    if me.number == 1:
                        os._exit(3)
            self.assertEqual(fork.made_again, [1] * again)
            self.assertFalse(parts.any())

    def test_the_program_is_not_given_what_a_copy_was_lost_by(self):
        fork = braid.fork(3, again=2)
        with self.assertRaises(braid.CopyLost):
            with fork as me:
                for row in me.each(400):
                    # The program could do all of it alone, if it were given what the copies had.
                    time.sleep(0.002)
                    if me.number:
                        os.kill(os.getpid(), signal.SIGKILL)
                    rows[row] = 1
        self.assertFalse(rows.any())

    def test_a_copy_that_fails_is_not_made_again(self):
        fork = braid.fork(3)
        with self.assertRaises(braid.CopyFailed):
            with fork as me:
                if me.number:
                    raise RuntimeError("it would only fail again")
        self.assertEqual(fork.made_again, [])

    def test_shares_of_a_lost_copy_go_to_any_copy_but_not_to_the_program(self):
        it = shares.Shares("127.0.0.1", b"t" * 16, 3)
        self.addCleanup(it.close)
        first = it.take(0, 100, 1, 1)
        second = it.take(0, 100, 1, 2)
        it.again(1, 1)
        with self.assertRaises(braid.Error):
            it.take(0, 100, 1, 1)
        mine = [it.take(0, 100, 1) for _ in range(40)]
        self.assertEqual(mine[-1], (100, 100))
        theirs = []
        for who in [(1, 1), (2, 0)] * 20:
            start, stop = it.take(0, 100, 1, *who)
            theirs += range(start, stop)
        self.assertEqual(sorted(theirs), list(range(*first)))
        ours = [*range(*second)] + [n for piece in mine for n in range(*piece)]
        self.assertEqual(sorted(theirs + ours), [*range(100)])

    def test_a_copy_that_never_comes_is_lost(self):
        with mock.patch.multiple(shares, _WORD=0.05, _LATE=0.4):
            it = shares.Shares("127.0.0.1", b"t" * 16, 3)
            self.addCleanup(it.close)
            it.serve()
            here = shares.Asks("127.0.0.1", it.port, b"t" * 16, 5, 1)
            self.addCleanup(here.close)
            self.assertEqual(it.gone(), frozenset())
            time.sleep(0.6)
            self.assertEqual(it.gone(), {(2, 0)})
            it.again(2, 1)
            time.sleep(0.2)
            self.assertEqual(it.gone(), {(2, 0)}, "the next one has as much time as the first")
            time.sleep(0.4)
            self.assertEqual(it.gone(), {(2, 0), (2, 1)})


if __name__ == "__main__":
    unittest.main()

"""Copies that end in every bad way. The arrays are merged whole, or are as they were at the fork."""

import contextlib
import os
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

big = braid.zeros((1024, 1024), "i8", name="big")
small = braid.array([1, 2, 3, 4], "i4", name="small")


class Ends(Case):
    def setUp(self):
        small[:] = [1, 2, 3, 4]
        big[:] = 0

    def kept(self):
        self.assertEqual(small.tolist(), [1, 2, 3, 4])
        self.assertFalse(big.any())

    def test_a_copy_killed_at_any_moment_gives_all_or_nothing(self):
        whole = lost = 0
        for turn in range(80):
            big[:] = 0
            try:
                with braid.fork(3, again=0) as me:
                    big[me.share(1024)] = me.number + 1
                    if me.number == 2:
                        # From before it sends until after it is done.
                        def kill(after=turn * 0.00025):
                            time.sleep(after)
                            os.kill(os.getpid(), signal.SIGKILL)

                        threading.Thread(target=kill, daemon=True).start()
                whole += 1
                for copy in range(3):
                    rows = braid.Me(copy, 3).share(1024)
                    self.assertTrue((big[rows] == copy + 1).all())
            except braid.CopyLost as error:
                lost += 1
                self.assertEqual(error.copy, 2)
                self.kept()
        self.assertGreater(whole, 5)
        self.assertGreater(lost, 5)

    def test_a_copys_exception_comes_home_with_its_traceback(self):
        def deep():
            raise ValueError("row 7 is bad")

        with self.assertRaises(braid.CopyFailed) as caught:
            with braid.fork(4) as me:
                small[me.number] = 9
                if me.number == 3:
                    deep()
        self.assertEqual(caught.exception.copy, 3)
        self.assertIn("in deep", str(caught.exception))
        self.assertIn("row 7 is bad", str(caught.exception))
        self.kept()

    def test_exit_in_a_copy_does_not_pass_for_success(self):
        with self.assertRaises(braid.CopyFailed):
            with braid.fork(2) as me:
                if me.number:
                    raise SystemExit(0)
        with self.assertRaises(braid.CopyLost):
            with braid.fork(2) as me:
                small[me.number] = 9
                if me.number:
                    os._exit(0)
        self.kept()

    def test_the_programs_own_exception_goes_on_and_the_copies_end(self):
        start = time.monotonic()
        with self.assertRaises(KeyError):
            with braid.fork(4) as me:
                small[me.number] = 9
                if me.number:
                    time.sleep(60)
                raise KeyError("mine")
        self.assertLess(time.monotonic() - start, 5)
        self.kept()

    def test_a_copy_that_takes_too_long_is_given_up(self):
        start = time.monotonic()
        with self.assertRaises(braid.CopyLost) as caught:
            with braid.fork(3, timeout=0.3) as me:
                small[me.number] = 9
                if me.number == 1:
                    time.sleep(60)
        self.assertEqual(caught.exception.copy, 1)
        self.assertLess(time.monotonic() - start, 5)
        self.kept()

    def test_a_copy_is_missed_at_once_also_when_its_machine_lives_on(self):
        class Lives(Processes):
            def ended(self):
                super().ended()
                return lambda number: False

        with mock.patch.object(braid, "_home", Lives):
            for how in (signal.SIGKILL, signal.SIGTERM):
                start = time.monotonic()
                with self.assertRaises(braid.CopyLost) as caught:
                    with braid.fork(4, again=0) as me:
                        small[me.number] = 9
                        if me.number == 2:
                            os.kill(os.getpid(), how)
                        if me.number:
                            time.sleep(60)
                self.assertEqual(caught.exception.copy, 2)
                self.assertLess(time.monotonic() - start, 3)
                self.kept()
            # And one that is done is not missed, however late the program looks.
            for turn in range(30):
                with braid.fork(4) as me:
                    small[me.number] = turn
                    if me.number == 0:
                        time.sleep(0.002 * turn)
                self.assertEqual(small.tolist(), [turn] * 4)

    def test_a_program_that_works_stops_when_a_copy_is_gone_or_fails(self):
        class Lives(Processes):
            def ended(self):
                super().ended()
                return lambda number: False

        def work(what):
            start = time.monotonic()
            with braid.fork(3, again=0) as me:
                for row in me.each(1000):
                    time.sleep(0.01)
                    big[row] = 9
                    if me.number == 1 and time.monotonic() - start > 0.3:
                        what()

        def fail():
            raise RuntimeError("it was a Tuesday")

        def die():
            os.kill(os.getpid(), signal.SIGKILL)

        no_links = mock.patch.object(shares.Shares, "gone", lambda self: frozenset())
        no_word = mock.patch.object(braid, "_home", Lives)
        for what, why, without in (
            (die, braid.CopyLost, no_word),
            (die, braid.CopyLost, no_links),
            (fail, braid.CopyFailed, contextlib.nullcontext()),
        ):
            with self.subTest(why=why), without:
                start = time.monotonic()
                with self.assertRaises(why) as caught:
                    work(what)
                self.assertEqual(caught.exception.copy, 1)
                self.assertLess(time.monotonic() - start, 3)
                self.kept()

    def test_a_block_can_not_hide_that_a_copy_was_lost(self):
        with self.assertRaises(braid.CopyFailed):
            with braid.fork(2) as me:
                small[me.number] = 9
                try:
                    for _ in me.each(500):
                        if me.number:
                            raise RuntimeError
                        time.sleep(0.01)
                except braid.Error:
                    pass
        self.kept()

    def test_the_program_gives_a_sign_of_life_while_it_works(self):
        class Counts(Processes):
            heard = 0

            def here(self):
                Counts.heard += 1

        with mock.patch.object(braid, "_home", Counts), mock.patch.object(shares, "_WORD", 0.05):
            with braid.fork(2) as me:
                small[me.number] = 9
                time.sleep(0.5)
        self.assertIn(Counts.heard, range(5, 12))

    def test_a_failure_is_not_waited_out(self):
        start = time.monotonic()
        with self.assertRaises(braid.CopyFailed):
            with braid.fork(3) as me:
                if me.number == 1:
                    time.sleep(60)
                if me.number == 2:
                    raise RuntimeError
        self.assertLess(time.monotonic() - start, 5)

    def test_a_conflict_names_the_element_and_every_copy(self):
        with self.assertRaises(braid.Conflict) as caught:
            with braid.fork(5) as me:
                big[me.number, 0] = 1
                if me.number in (1, 2, 4):
                    big[700, 12] = me.number
        self.assertEqual(str(caught.exception), "copies 1, 2 and 4 all changed big[700, 12]")
        self.kept()

    def test_it_works_again_after_all_of_that(self):
        for wrong in range(3):
            with self.assertRaises(braid.Error):
                with braid.fork(3) as me:
                    small[0] = me.number + 5
            with braid.fork(3) as me:
                small[me.number] = 10 * wrong + me.number
            self.assertEqual(small.tolist(), [10 * wrong, 10 * wrong + 1, 10 * wrong + 2, 4])


if __name__ == "__main__":
    unittest.main()

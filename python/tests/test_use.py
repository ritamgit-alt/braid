"""What a program may count on, and what it is told when it asks for something Braid can't do."""

import os
import subprocess
import sys
import textwrap
import time
import unittest

import numpy as np
from common import Case

import braid


def run(program):
    where = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..")
    done = subprocess.run(
        [sys.executable, "-c", textwrap.dedent(program)],
        env={**os.environ, "PYTHONPATH": where}, capture_output=True, text=True, timeout=60,
    )
    return done.returncode, done.stdout, done.stderr


class Use(Case):
    def test_only_braids_arrays_come_back(self):
        a, mine, seen = braid.zeros(4, name="kept"), np.zeros(4), []
        view = a.reshape(2, 2)[1]
        with braid.fork(4) as me:
            a[me.number] = mine[me.number] = me.number + 1
            seen.append(me.number)
        self.assertEqual(a.tolist(), [1, 2, 3, 4])
        self.assertEqual(mine.tolist(), [1, 0, 0, 0])
        self.assertEqual(seen, [0])
        self.assertEqual(view.tolist(), [3, 4], "a view from before the fork sees what came back")

    def test_shares_cover_everything_once(self):
        for copies in (1, 2, 3, 7, 64):
            for n in (0, 1, 5, 64, 1000):
                everyone = [braid.Me(number, copies) for number in range(copies)]
                for part in (braid.Me.share, braid.Me.stride):
                    got = [i for me in everyone for i in range(n)[part(me, n)]]
                    self.assertEqual(sorted(got), list(range(n)))

    def test_each_turn_of_a_loop_is_done_once_and_quick_copies_do_more(self):
        turns, who = braid.zeros(200, "i8", sum=True), braid.zeros(200, "i8")
        names, seen = [f"item {n}" for n in range(7)], braid.zeros(7, "i8", sum=True)
        for _ in range(3):
            turns[:] = seen[:] = who[:] = 0
            with braid.fork(4) as me:
                for n in me.each(200):
                    turns[n] += 1
                    who[n] = me.number
                    time.sleep(0.01 if me.number == 2 else 0.001)
                for name in me.each(names, least=3):
                    seen[names.index(name)] += 1
            self.assertEqual(turns.tolist(), [1] * 200)
            self.assertEqual(seen.tolist(), [1] * 7)
            did = np.bincount(who, minlength=4)
            self.assertLess(did[2], min(did[0], did[1], did[3]), did)

    def test_a_loop_may_be_empty_or_left_early(self):
        left, done = braid.zeros(100, "i8", sum=True), braid.zeros(50, "i8", sum=True)
        with braid.fork(3) as me:
            for _ in me.each(0):
                done[:] += 1
            for n in me.each(range(100)):
                left[n] += 1
                break
            for n in me.each(50):
                done[n] += 1
        self.assertEqual((left.sum(), left.max()), (3, 1))
        self.assertEqual(done.tolist(), [1] * 50)

    def test_copies_that_loop_differently_are_told(self):
        done = braid.zeros(4)
        with self.assertRaisesRegex(braid.Error, "don't agree on a loop"):
            with braid.fork(2) as me:
                for n in me.each(3 + me.number):
                    done[n] = 1
                    time.sleep(0.3)
        self.assertEqual(done.tolist(), [0] * 4)
        with self.assertRaises(ValueError), braid.fork(2) as me:
            me.each(3, least=0)

    def test_nobody_is_given_work_without_the_forks_token(self):
        import socket

        from braid.shares import Asks, Shares

        shares = Shares("127.0.0.1", b"t" * 16, 2)
        shares.serve()
        try:
            for token, gets in ((b"x" * 16, None), (b"t" * 16, (0, 2))):
                asks = Asks("127.0.0.1", shares.port, token, 5, 1)
                self.addCleanup(asks.close)
                if gets:
                    self.assertEqual(asks.take(0, 9, 1), gets)
                else:
                    with self.assertRaisesRegex(braid.Error, "lost the program"):
                        asks.take(0, 9, 1)
            with socket.create_connection(("127.0.0.1", shares.port)) as rude:
                rude.sendall(b"hello")
            self.assertEqual(asks.take(0, 9, 1), (2, 3))
        finally:
            shares.close()

    def test_each_copy_has_random_numbers_of_its_own(self):
        a = braid.zeros((4, 3))
        for _ in range(2):
            with braid.fork(4) as me:
                a[me.number] = me.rng(1).random(3)
            self.assertEqual(len(set(a.ravel().tolist())), 12)
            first = a.copy() if _ == 0 else first
        self.assertTrue((a == first).all(), "the same seed gives the same numbers")

    def test_sums_of_the_same_forks_are_the_same_to_the_last_bit(self):
        a = braid.zeros(1000, sum=True)
        results = set()
        for _ in range(10):
            a[:] = 0.1
            with braid.fork(5) as me:
                a += me.rng(4).random(1000)
            results.add(a.tobytes())
        self.assertEqual(len(results), 1)

    def test_what_was_printed_is_printed_once(self):
        code, out, err = run("""
            import braid
            print("before")
            with braid.fork(4) as me:
                print("copy", me.number)
            print("after")
            """)
        self.assertEqual((code, err), (0, ""))
        lines = out.splitlines()
        self.assertEqual(lines[0], "before")
        self.assertEqual(lines[-1], "after")
        self.assertEqual(sorted(lines[1:-1]), [f"copy {n}" for n in range(4)])

    def test_nothing_after_the_block_runs_in_a_copy(self):
        code, out, _ = run("""
            import atexit, braid
            atexit.register(print, "exit")
            try:
                with braid.fork(3) as me:
                    if me.number: raise ValueError
            except ValueError:
                print("a copy got out")
            except braid.CopyFailed:
                print("failed")
            """)
        self.assertEqual((code, out), (0, "failed\nexit\n"))

    def test_what_it_cannot_do_it_refuses(self):
        for kind in ("O", "S3", "V8", "U1", ">i4", "f2"):
            with self.assertRaises(TypeError, msg=kind):
                braid.zeros(3, kind, sum=kind == "f2")
        for kind in ("?", "c16", "M8[s]"):
            with self.assertRaises(TypeError, msg=kind):
                braid.zeros(3, kind, sum=True)
        for shape in (0, (3, 0), -1):
            with self.assertRaises(ValueError):
                braid.zeros(shape)
        for copies in (0, -1, 65):
            with self.assertRaises(ValueError):
                braid.fork(copies)
        with self.assertRaisesRegex(braid.Error, "before the first"):
            braid.zeros(1)
            braid.memory(1)
        with self.assertRaisesRegex(OSError, "no room"):
            braid.zeros(1 << 40)

    def test_what_a_copy_cannot_do_it_refuses(self):
        for body in (lambda: braid.zeros(3), lambda: braid.fork(2).__enter__()):
            with self.assertRaises(braid.CopyFailed):
                with braid.fork(2) as me:
                    if me.number:
                        body()
            with self.assertRaises(braid.Error):
                with braid.fork(2) as me:
                    if not me.number:
                        body()

    def test_one_copy_and_no_arrays_are_fine(self):
        code, out, err = run("""
            import braid
            with braid.fork(1) as me: print(me.copies)
            with braid.fork(3) as me: pass
            a = braid.array([[1.5, 2.5]])
            with braid.fork(1) as me: a += 1
            print(a.tolist())
            """)
        self.assertEqual((code, out, err), (0, "1\n[[2.5, 3.5]]\n", ""))


if __name__ == "__main__":
    unittest.main()

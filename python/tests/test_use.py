"""What a program may count on, and what it is told when it asks for something Braid can't do."""

import os
import subprocess
import sys
import textwrap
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

"""Random whole programs, each run forked and held against the same program in plain numpy."""

import os
import random
import unittest

import numpy as np
from common import Case

import braid

ROUNDS = 400
TYPES = ["?", "i1", "u1", "i2", "u2", "f2", "i4", "u4", "f4", "i8", "u8", "f8", "c8", "c16", "M8[s]", "m8[ns]"]


def value(rng, dtype):
    # Small whole numbers, so that sums are exact and wrap around where they should.
    n = rng.choice([0, 1, 2, 3, 100, 255])
    return np.array(n).astype("i8" if dtype.kind in "mM" else dtype).astype(dtype)


class Programs(Case):
    def test_random_programs_do_what_they_do_in_one_piece(self):
        rng = random.Random(int(os.environ.get("SEED", 20261222)))
        arrays, plain, sums = [], [], []
        for number, kind in enumerate(TYPES + ["i1", "u2", "i4", "u8", "f4", "f8"]):
            total = number >= len(TYPES)
            shape = tuple(rng.randint(1, 30) for _ in range(rng.randint(1, 3)))
            arrays.append(braid.zeros(shape, kind, sum=total, name=f"a{number}"))
            plain.append(np.zeros(shape, kind))
            sums.append(total)
        merged = conflicts = 0
        for round in range(ROUNDS):
            copies, clash = rng.randint(1, 6), rng.random() < 0.3
            # Between forks the program goes on by itself.
            for a, p in zip(arrays, plain):
                if rng.random() < 0.3:
                    i = rng.randrange(a.size)
                    a.flat[i] = p.flat[i] = value(rng, a.dtype)
            # What each copy will do, known to all before the fork.
            steps = [[] for _ in range(copies)]
            for _ in range(rng.randint(0, 60)):
                which = rng.randrange(len(arrays))
                # Where copies may clash, they crowd at the front.
                i = rng.randrange(min(arrays[which].size, 12) if clash else arrays[which].size)
                copy = rng.randrange(copies) if clash or sums[which] else i % copies
                steps[copy].append((which, i, value(rng, arrays[which].dtype)))

            def work(on, copy):
                for which, i, what in steps[copy]:
                    if sums[which]:
                        with np.errstate(over="ignore"):
                            on[which].flat[i] += what
                    else:
                        on[which].flat[i] = what

            # The plain run: each copy on its own arrays, then put together by hand.
            ends = []
            for copy in range(copies):
                own = [p.copy() for p in plain]
                work(own, copy)
                ends.append(own)
            wanted, conflict = [p.copy() for p in plain], None
            for which, p in enumerate(plain):
                changed = np.array([e[which].reshape(-1).view(f"V{p.itemsize}") != p.reshape(-1).view(f"V{p.itemsize}") for e in ends])
                for i in np.flatnonzero(changed.any(0)):
                    who = [int(c) for c in np.flatnonzero(changed[:, i])]
                    if len(who) == 1:
                        wanted[which].flat[i] = ends[who[0]][which].flat[i]
                    elif sums[which]:
                        with np.errstate(over="ignore"):
                            for c in who:
                                wanted[which].flat[i] += ends[c][which].flat[i] - p.flat[i]
                    elif conflict is None:
                        conflict = (f"a{which}", tuple(int(n) for n in np.unravel_index(i, p.shape)), who)

            try:
                with braid.fork(copies) as me:
                    work(arrays, me.number)
                found = None
                merged += 1
            except braid.Conflict as error:
                found = (error.array, error.index, error.copies)
                conflicts += 1
            self.assertEqual(found, conflict, f"round {round}")
            if conflict is None:
                plain = wanted
            for a, p in zip(arrays, plain):
                self.assertEqual(a.tobytes(), p.tobytes(), f"round {round}, {a.dtype}")
        # Both have to turn up often, or this shows nothing.
        self.assertGreater(merged, ROUNDS // 2)
        self.assertGreater(conflicts, ROUNDS // 20)


if __name__ == "__main__":
    unittest.main()

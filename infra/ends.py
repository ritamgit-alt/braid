"""Runs in a machine: forks it and works for a while, and says what came of it.

    BRAID_COPIES=machines python3 ends.py COPIES SECONDS

Meanwhile infra/test-ends breaks something. The last line is `right` or `error`, and the seconds since the
program asked for the fork. After an error Braid's array has to be as it was.
"""

import os
import sys
import time

import braid

copies, seconds = int(sys.argv[1]), float(sys.argv[2])
rows = 40 * copies
made = braid.zeros(rows, "i8", name="made")
made[:] = -1
# It is the same number in every copy.
with open("/tmp/pid", "w") as file:
    file.write(str(os.getpid()))
start = time.monotonic()
print("asks", flush=True)
try:
    with braid.fork(copies) as me:
        if me.number == 0:
            print("works", flush=True)
        for row in me.each(rows):
            time.sleep(seconds * copies / rows)
            made[row] = row * row
except braid.Error as error:
    took = time.monotonic() - start
    assert made.tolist() == [-1] * rows, "a fork that failed left something in the array"
    print(f"error after {took:.1f} s: {type(error).__name__}: {str(error).splitlines()[0]}")
else:
    took = time.monotonic() - start
    assert made.tolist() == [row * row for row in range(rows)], made
    print(f"right after {took:.1f} s")

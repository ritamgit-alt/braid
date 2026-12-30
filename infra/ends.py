"""Runs in a machine: forks it and works for a while, and says what came of it.

    BRAID_COPIES=machines python3 ends.py COPIES SECONDS [AGAIN]

Meanwhile infra/test-ends breaks something. A lost copy is made again up to AGAIN times, or as often as Braid does
by itself. The last line is `right` or `error`, the seconds since the program asked for the fork, and which copies
were made again. After an error Braid's array has to be as it was. A program that was started again in another machine
says so, and forks once more, as programs do.
"""

import os
import sys
import time

import braid

copies, seconds = int(sys.argv[1]), float(sys.argv[2])
fork = braid.fork(copies, again=int(sys.argv[3])) if len(sys.argv) > 3 else braid.fork(copies)
rows = 40 * copies
made = braid.zeros(rows, "i8", name="made")
made[:] = -1
# How often each row was done. Work that counts twice would show here.
done = braid.zeros(rows, "i4", sum=True, name="done")


def says_its_number():
    with open("/tmp/pid", "w") as file:
        file.write(str(os.getpid()))


says_its_number()
start = time.monotonic()
print("asks", flush=True)
try:
    with fork as me:
        # A copy can have another number than the program.
        says_its_number()
        if me.number == 0:
            print("works", flush=True)
        for row in me.each(rows):
            time.sleep(seconds * copies / rows)
            made[row] = row * row
            done[row] += 1
except braid.Error as error:
    what = f"error after {time.monotonic() - start:.1f} s: {type(error).__name__}: {str(error).splitlines()[0]}"
    assert made.tolist() == [-1] * rows and not done.any(), "a fork that failed left something in the arrays"
else:
    what = f"right after {time.monotonic() - start:.1f} s"
    assert made.tolist() == [row * row for row in range(rows)], made
    assert done.tolist() == [1] * rows, done
if fork.moved:
    made[:] = -1
    with braid.fork(copies) as me:
        for row in me.each(rows):
            made[row] = row
    assert made.tolist() == list(range(rows)), made
    what += ", in another machine, and so was the next fork"
print(what + "".join(f", {number} made again" for number in fork.made_again))

"""Runs in a machine: forks it again and again, and checks that every copy knew which one it was.

    BRAID_COPIES=machines python3 many-forks.py FORKS COPIES
"""

import socket
import statistics
import sys
import time

import braid

forks, copies = int(sys.argv[1]), int(sys.argv[2])
numbers = braid.zeros(copies, "i8", name="numbers")
came = braid.zeros(copies, "i8", sum=True, name="came")
names = braid.zeros((copies, 64), "u1", name="names")
awake = braid.zeros(copies, name="awake")
all_names, times = set(), []
for turn in range(forks):
    names[:] = 0
    start = time.monotonic()
    with braid.fork(copies, timeout=60) as me:
        awake[me.number] = time.monotonic() - start
        numbers[me.number] = 1000 * turn + me.number
        came[me.number] += 1
        name = socket.gethostname().encode()
        names[me.number, : len(name)] = list(name)
    times.append([*sorted(awake.tolist()), time.monotonic() - start])
    assert numbers.tolist() == [1000 * turn + number for number in range(copies)], numbers
    assert came.tolist() == [turn + 1] * copies, f"fork {turn}: {came} copies came"
    here = {bytes(name).rstrip(b"\0") for name in names}
    assert len(here) == copies, f"fork {turn}: {here} are not {copies} machines"
    all_names |= here
    if turn % 10 == 9:
        print(f"{turn + 1} forks, the last in {1000 * times[-1][-1]:.0f} ms", flush=True)
assert len(all_names) == forks * (copies - 1) + 1, "a copy came twice"
print(f"{forks} forks of {copies}: every number once each time, in {len(all_names)} machines")
for what, of in (("the program went on after", 0), ("the last copy went on after", -2), ("all was merged after", -1)):
    got = sorted(1000 * time[of] for time in times)
    print(f"{what} {statistics.median(got):.0f} ms (median; {got[0]:.0f} to {got[-1]:.0f})")

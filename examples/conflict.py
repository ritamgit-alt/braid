"""Two copies change the same number, which is a mistake that Braid finds.

    python3 examples/conflict.py
"""

import os
import sys

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "python"))
import braid

seats = braid.zeros(300, "i8", name="seats")
try:
    with braid.fork(6) as me:
        seats[me.number] = 1  # Everyone takes another seat,
        if me.number in (2, 4):
            seats[217] = me.number  # and two of them take this one as well.
except braid.Conflict as conflict:
    print(f"Conflict: {conflict}")
print(f"seats taken: {seats.astype(bool).sum()}")

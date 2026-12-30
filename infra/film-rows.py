"""Runs examples/render.py as it is, and also writes down which machine drew each row, and when.

    python3 film-rows.py ROWS PICTURE [what render.py takes...]

ROWS gets a line for each row: its number, the name of the machine, and the time of day in seconds. The last line is
when the program was done. PICTURE is the picture as a PNG file. Each machine also adds its rows to /tmp/live at once,
as a server that is lost takes along what was not merged yet.
"""

import os
import socket
import sys
import time

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "examples"))
import braid
import render

MOST = 4096
when = braid.zeros(MOST, name="when")
who = braid.zeros((MOST, 64), "u1", name="who")
draw = render.draw


def drawn(row, *more):
    made = draw(row, *more)
    # Without virtax the copies are processes of one computer.
    name = socket.gethostname() if os.environ.get("BRAID_COPIES") == "machines" else f"process-{os.getpid()}"
    when[row] = time.time()
    with open("/tmp/live", "a") as live:
        print(row, name, f"{when[row]:.3f}", file=live)
    who[row, : len(name)] = list(name.encode())
    return made


render.draw = drawn
rows, picture, *sys.argv[1:] = sys.argv[1:]
sys.argv += ["--out", picture]
open("/tmp/live", "w").close()
render.main()
with open(rows, "w") as file:
    for row in when.nonzero()[0]:
        print(row, bytes(who[row]).rstrip(b"\0").decode(), f"{when[row]:.3f}", file=file)
    print("done", socket.gethostname(), f"{time.time():.3f}", file=file)

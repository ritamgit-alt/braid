"""Runs what the video shows, and writes down everything that happens and when.

    python3 film.py TO MACHINE     in the virtax machine MACHINE, from the control server
    python3 film.py TO here        with processes as copies on this computer, to try it

For each shot TO/SHOT.jsonl gets a line for each thing that happened: the seconds since the shot began, what kind of
thing, and what. `types` is a command, `says` a piece of its output, `machines` all machines with their servers and
what they do, `stops` the machine that is stopped, and `ends` the command's exit code.
"""

import base64
import json
import os
import re
import signal
import subprocess
import sys
import threading
import time
from pathlib import Path

to, machine = Path(sys.argv[1]), sys.argv[2]
here = machine == "here"
braid = Path(__file__).resolve().parent.parent if here else Path("/braid")
COPIES = 6
SECONDS = float(os.environ.get("SECONDS", "60"))
SIZE = "--width 960 --height 540"
to.mkdir(parents=True, exist_ok=True)


def command(line, folder=braid):
    """The command that runs a line of shell in the program's machine."""
    line = f"cd {folder} && {line}"
    if here:
        return ["env", "BRAID_COPIES=processes", "PYTHONPATH=python", "sh", "-c", line]
    more = ["--env", "BRAID_COPIES=machines", "--env", f"PYTHONPATH={braid}/python"]
    return ["vx", "machine", "exec", "--no-terminal", machine, *more, "--", "sh", "-c", line]


def ask(line, folder=braid):
    return subprocess.run(command(line, folder), check=True, capture_output=True).stdout


def machines():
    if here:
        return []
    done = subprocess.run(["vx", "machine", "list", "--json"], capture_output=True)
    if done.returncode:
        return None
    all = json.loads(done.stdout)["machines"]
    return sorted([it["name"], it.get("on") or "", it.get("phase") or "", it["id"]] for it in all)


class Shot:
    def __init__(self, name):
        self.file, self.start, self.lock = open(to / f"{name}.jsonl", "w"), time.monotonic(), threading.Lock()
        self.seen, self.over = None, False
        self.looks = threading.Thread(target=self.look)
        self.looks.start()

    def note(self, kind, what):
        with self.lock:
            print(json.dumps([round(time.monotonic() - self.start, 3), kind, what]), file=self.file, flush=True)

    def look(self):
        while not self.over:
            now = machines()
            if now is not None and now != self.seen:
                self.seen = now
                self.note("machines", now)
            time.sleep(0.1)

    def run(self, shown, line=None, folder=braid):
        """Runs a line. The video shows `shown`, which does the same without writing anything down."""
        self.note("types", shown)
        program = subprocess.Popen(command(line or shown, folder), stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        self.program = program
        while piece := os.read(program.stdout.fileno(), 1 << 16):
            self.note("says", piece.decode(errors="replace"))
        self.note("ends", program.wait())
        return program.returncode

    def close(self, after=0):
        """Goes on looking at the machines for so many seconds."""
        time.sleep(after)
        self.over = True
        self.looks.join()
        self.file.close()


def stop_copy(shot, after):
    """Stops the machine of copy 2 so many seconds after it is there."""
    until = time.monotonic() + 60
    while time.monotonic() < until:
        if here:
            found = subprocess.run(["pgrep", "-f", "film-rows.py"], capture_output=True, text=True).stdout.split()
            found = [("process", int(it)) for it in found[-1:]] if len(found) >= COPIES else []
        else:
            found = [(it[0], it[3]) for it in shot.seen or [] if it[0].startswith("braid-2-") and it[2] == "running"]
        if found:
            time.sleep(after)
            name, number = found[0]
            shot.note("stops", name)
            if here:
                os.kill(number, signal.SIGKILL)
            else:
                subprocess.run(["vx", "machine", "stop", number, "--force", "--wait"], capture_output=True)
            shot.note("stopped", name)
            return
        time.sleep(0.05)
    shot.note("stopped", None)


def picture(name, copies, samples, stop=None):
    shot = Shot(name)
    shown = f"python3 examples/render.py {SIZE} --samples {samples} --copies {copies}"
    line = shown.replace("examples/render.py", "infra/film-rows.py /tmp/rows /tmp/picture.png")
    stops = threading.Thread(target=stop_copy, args=(shot, stop)) if stop else None
    if stops:
        stops.start()
    code = shot.run(shown, line)
    if stops:
        stops.join()
    shot.close(3)
    (to / f"{name}.rows").write_bytes(ask("cat /tmp/rows"))
    (to / f"{name}.png").write_bytes(base64.b64decode(ask("base64 < /tmp/picture.png")))
    return code


def take_pictures():
    first = ask(f"python3 examples/render.py {SIZE} --samples 4 --copies 1").decode()
    samples = max(4, round(4 * SECONDS / float(first.split()[2])))
    # The first fork takes longer, as the other servers know nothing of the machine's disk and memory yet.
    shot = Shot("conflict")
    codes = [shot.run("python3 examples/conflict.py")]
    shot.close()
    codes.append(picture("alone", 1, samples))
    codes.append(picture("six", COPIES, samples))
    codes.append(picture("lost", COPIES, samples, stop=max(1, SECONDS / 12)))
    hashes = {re.search(r"picture (\w+)", (to / f"{it}.jsonl").read_text())[1] for it in ("alone", "six", "lost")}
    print(f"exit codes {codes}, pictures {hashes}", flush=True)
    return not any(codes) and len(hashes) == 1


def take_threads():
    folder = os.environ.get("PROGRAMS", f"{braid}/built/programs")
    start = time.monotonic()
    ask("./smallpt 40 2> /dev/null", folder)
    samples = max(40, 40 * round(SECONDS * 2 / 3 / (time.monotonic() - start)))
    codes, sums = [], set()
    split = f"BRAID_LOG=1 {braid}/omp/braid {COPIES} "
    for name, before in (("threads", ""), ("braid", split)):
        shot, line = Shot(name), f"{before}./smallpt {samples}"
        codes.append(shot.run(line.replace(f"{braid}/", ""), line, folder))
        codes.append(shot.run("sha256sum image.ppm", folder=folder))
        shot.close(3)
        sums.add(ask("sha256sum image.ppm", folder).split()[0].decode()[:16])
        (to / f"{name}.ppm.gz").write_bytes(base64.b64decode(ask("gzip -c image.ppm | base64", folder)))
    print(f"exit codes {codes}, pictures {sums}", flush=True)
    return not any(codes) and len(sums) == 1


good = take_pictures()
if not here:
    good = take_threads() and good
sys.exit(not good)

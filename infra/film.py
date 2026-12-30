"""Runs what the video shows, and writes down everything that happens and when.

    python3 film.py TO MACHINE     in the virtax machine MACHINE, from the control server
    python3 film.py TO here        with processes as copies on this computer, to try it
    python3 film.py TO MACHINE gone    only the shot in which the server of MACHINE is lost, the first of WORKERS

For each shot TO/SHOT.jsonl gets a line for each thing that happened: the seconds since the shot began, what kind of
thing, and what. `types` is a command, `says` a piece of its output, `machines` all machines with their servers and
what they do, `stops` the machine or the server that is stopped, `nodes` what virtax thinks of the servers, `wakes` the
machine in which the program was started again, and `ends` the command's exit code.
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


def nodes():
    said = subprocess.run(["vx", "node", "list"], capture_output=True, text=True).stdout
    return re.findall(r"^(worker-\d+) .* (\w+) +[0-9a-f]{16}\b", said, re.M)


class Shot:
    def __init__(self, name, servers=False):
        self.servers, self.known = servers, None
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
            if self.servers and (known := nodes()) and known != self.known:
                self.known = known
                self.note("nodes", known)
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


def lose(server):
    """Takes a server away, as infra/test-gone does and says."""
    subprocess.run(["ssh", "-n", "-o", "BatchMode=yes", server, """sudo nohup sh -c '
        iptables -I INPUT -p udp --dport 51820 -j DROP; iptables -I OUTPUT -p udp --sport 51820 -j DROP
        systemctl kill -s KILL virtax-worker virtax-storage; pkill -9 virtax-vmm; systemctl stop virtax-worker virtax-storage
    ' > /dev/null 2>&1 &"""], check=True)


def read(number, path, limit=5):
    """A file of a machine, or None if it can't be read just now."""
    try:
        done = subprocess.run(["vx", "machine", "exec", "--no-terminal", number, "--", "cat", path], capture_output=True, timeout=limit)
    except subprocess.TimeoutExpired:
        return None
    return None if done.returncode else done.stdout


def woken():
    done = subprocess.run(["vx", "machine", "list", "--json"], capture_output=True)
    all = json.loads(done.stdout)["machines"] if not done.returncode else []
    return next((it["id"] for it in all if "braid-woke-in" in (it.get("labels") or {}) and it.get("phase") == "running"), None)


def take_gone():
    """The program's own server is lost while the picture is drawn, and the program goes on in another machine."""
    samples = int(os.environ.get("SAMPLES", "51"))
    ask("python3 examples/conflict.py > /dev/null 2>&1 || true")
    good = picture("before", COPIES, samples) == 0
    shot, live, lost = Shot("gone", servers=True), {}, threading.Event()

    def gather():
        """What each machine has drawn up to now."""
        def one(number):
            if rows := read(number, "/tmp/live"):
                live[number] = rows
        # Nothing answers any more on the server that is lost.
        some = [threading.Thread(target=one, args=(it[3],)) for it in shot.seen or []
                if it[2] == "running" and not (lost.is_set() and it[1] == "worker-0")]
        for it in some:
            it.start()
        for it in some:
            it.join()

    shown = f"python3 examples/render.py {SIZE} --samples {samples} --copies {COPIES}"
    shot.note("types", shown)
    line = shown.replace("examples/render.py", "infra/film-rows.py /tmp/rows /tmp/picture.png")
    program = subprocess.Popen(command(line), stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    until = time.monotonic() + 60
    while time.monotonic() < until and sum(it[0].startswith("braid-") and it[2] == "running" for it in shot.seen or []) < COPIES - 1:
        time.sleep(0.05)
    time.sleep(float(os.environ.get("AFTER", "7")))
    gather()
    shot.note("stops", "worker-0")
    lost.set()
    lose(os.environ["WORKERS"].split()[0])
    number, said, until = None, b"", time.monotonic() + 240
    while time.monotonic() < until and b"picture" not in said:
        gather()
        if number is None and (number := woken()):
            shot.note("wakes", number)
        now = number and read(number, "/tmp/braid-copy.log")
        if now and len(now) > len(said):
            shot.note("says", now[len(said):].decode(errors="replace"))
            said = now
        time.sleep(0.3)
    shot.note("ends", 0 if b"picture" in said else 1)
    shot.close(3)
    program.kill()
    with open(to / "gone.live", "wb") as file:
        for it, rows in live.items():
            file.writelines(it.encode() + b" " + row + b"\n" for row in rows.splitlines())
    if b"picture" not in said:
        return False
    # The program says it before it writes the files.
    until = time.monotonic() + 20
    while time.monotonic() < until and b"done" not in (rows := read(number, "/tmp/rows") or b""):
        time.sleep(0.3)
    (to / "gone.rows").write_bytes(rows)
    (to / "gone.png").write_bytes(read(number, "/tmp/picture.png", 20))
    hashes = {re.search(r"picture (\w+)", (to / f"{it}.jsonl").read_text())[1] for it in ("before", "gone")}
    print(f"pictures {hashes}", flush=True)
    return good and len(hashes) == 1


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


if sys.argv[3:] == ["gone"]:
    sys.exit(not take_gone())
good = take_pictures()
if not here:
    good = take_threads() and good
sys.exit(not good)

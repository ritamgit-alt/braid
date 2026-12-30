# Braid

**Fork a running program into virtax machines on several servers, and merge their memory back into it.**

![One program forks into six machines on three servers. Each draws rows of one picture, shown in its colour. Then their memory is merged, and one program is left.](docs/fork.gif)

*A recorded run, shown 3 times as fast as it was. Each colour is one machine.*

**[Watch the film](https://youtu.be/VxwzOWMZ_QA)** (2:48, with sound). At [1:28](https://youtu.be/VxwzOWMZ_QA?t=88) the program's own server is lost, and the program goes on.

virtax can fork a running machine. Braid brings the copies back together, in two ways:

**In Python, a fork is one line.** Every copy already has all of the program's memory, because it is the program. There
is no job to define, nothing to pickle and no data to send out.

```python
import braid

a = braid.zeros((1000, 1000))
with braid.fork(6) as me:
    for row in me.each(1000):
        a[row] = work(row)
# The copies are gone, and `a` has everyone's rows.
```

**A program that has never heard of Braid needs no line at all.** `omp/` takes an OpenMP program as GCC compiled it, in
C, C++ or Fortran, and splits its long loops over several servers. Nothing is changed or compiled again.

```bash
omp/braid 6 ./program
```

**With five minutes to spare,** read these in this order:

| Look at | To see |
|---|---|
| [omp/src/threads.rs](omp/src/threads.rs) | How a thread is stopped on one server and goes on from the same instruction on another |
| [omp/src/region.rs](omp/src/region.rs) | How a loop is split, and undone if it can't be split and stay right |
| [braidd/src/main.rs](braidd/src/main.rs) | How virtax's points, labels and host services make, move and replace the copies |
| [When things break](docs/details.md#when-things-break) | What was killed on purpose, and the seconds it cost |
| [try](.github/workflows/try.yml) | All of it on a real virtax cluster, in about 8 minutes |

## A thread that stops in one machine and goes on in another

Most parallel loops don't only fill in their own rows. Their threads add up a sum, take a lock, or wait for each other,
and a copy on another server would do that with old memory. Braid stops such a thread right there. A thread that is
stopped is nothing but memory, so its stack and registers go home like everything else, and it goes on from that
instruction, in another machine than the one it stopped in.

![A thread runs in a copy on server 2. In front of an atomic instruction it is stopped. Its stack and its registers go home to server 1, where it goes on with that very instruction.](docs/thread.svg)

If something can't be split and stay right, all of the region is undone, and it runs with ordinary threads.
[omp/README.md](omp/README.md) says how, and what it can't do.

## Results

Three workers of 2 processors each against one of them, so 3 times as fast would be perfect. The results had the same
bytes, or passed the program's own check, every time. The long picture ran once and the short one twice; the others are
medians of three to six runs, but RSBench and smallpt ran once on one worker.

| Program | One worker | Three workers | Times as fast |
|---|---|---|---|
| A picture in Python, long | 160.9 s | 59.2 s | **2.72** |
| A picture in Python, short | 55.3 s | 21.6 s | **2.56** |
| RSBench, unchanged | 41.5 s | 16.5 s | **2.51** |
| smallpt, unchanged | 40.5 s | 19.0 s | **2.14** |
| NASA's EP, unchanged | 54.5 s | 26.9 s | **2.02** |
| XSBench, unchanged | 53.8 s | 33.8 s | **1.59** |

Six workers of 4 processors each, up to 63 ms apart, against one of them. Here 6 times as fast would be perfect:

| Program | One worker | Six workers | Times as fast |
|---|---|---|---|
| RSBench, unchanged | 76.6 s | 19.6 s | **3.92** |
| smallpt, unchanged | 73.8 s | 22.6 s | **3.26** |
| XSBench, unchanged | 90.5 s | 46.3 s | **1.95** |

**A program's first fork is slower,** as all of its memory has to travel: smallpt was only 1.7 and 1.4 times as fast in
two recorded first runs. Work of a few seconds gains nothing. How it was measured, and the runs that looked worse:
[Python](docs/details.md#speed), [OpenMP](omp/README.md#speed).

## Try it

**On virtax**, with one command. It makes a cluster of the server it runs on, or takes the one it made before. Then it
draws a picture in one machine and in four, lets two copies change the same number, and splits smallpt.

```bash
infra/try
```

It needs a server that is thrown away afterwards: x86-64 with `/dev/kvm`, Linux 6.17 or later, docker, Rust, jq and sudo.
Without one, fork this repository and start [**try**](.github/workflows/try.yml) under Actions: GitHub's servers will do.

**On any computer**, with processes in place of machines. It needs Rust 1.71 or later, Python 3 and numpy.

```bash
./build
```
```bash
python3 examples/render.py --copies 8 --out examples/render.png
```
```bash
python3 examples/conflict.py
```

**On a cluster of yours**, `braidd` is a host service: [infra/up-braid](infra/up-braid) shows its image and the lines for
`cluster.toml`. Machines need nothing but this folder.

## How it works

1. **The program asks to be forked.** `braidd` runs on every worker as a virtax host service. It asks virtax which machine is
   calling, takes a point of it with its memory, and starts the copies from that point, on all workers.
2. **Every copy wakes inside the same call** and asks who it is. So no machine holds a key, and none can fork another.
3. **The kernel keeps track of what is written.** Braid's arrays live in a memory file that the program sees through a private
   mapping. The first write to a page gives a copy a page of its own, and the file keeps what was there at the fork.
4. **Only what changed goes home.** Each copy asks the kernel which pages became its own, compares only those with the
   file, and sends the elements that differ.
5. **All or nothing.** The program checks everyone's changes against each other. Then it merges all of them, or none.

### What each part of virtax does here

| virtax has | Without it |
|---|---|
| Points with memory | Every input, stack and register would have to be sent to each copy |
| Points in the shared pool | No copy on another worker, and no second try when one is lost |
| Host services that know who calls | Each machine would need a key to fork itself |
| Labels on machines and points | A service that crashed could not take up its forks again |
| Pausing a machine | Each fork would fetch the program's memory anew. One finished copy stays on every other worker for 30 s, so only what changed since has to travel: about 4 MiB in place of 363 |
| A network of the machines' own | Copies could not send their changes straight to the program |

## What you can count on

- **Two copies that change the same element are a conflict**, and the error names it:
  `copies 1, 2 and 4 all changed big[700, 12]`. Nothing is merged, and Braid's arrays are as they
  were at the fork.
- **The same goes when a copy fails, or takes longer than you allow.** A copy's exception arrives with its
  traceback.
- **A copy that dies is made again**, and the result is the same. See [When things break](docs/details.md#when-things-break).
- **A Python program survives the loss of its own server during a fork.** It goes on in another machine, from where the
  fork began. With 40 s of work and its server gone after 8 s, the right answer was there after 72 to 85 s, and
  30 s of those virtax takes to call a server dead.
- **A number is never put together from two copies' bytes.** Changes are compared by whole elements.
- **With `sum=True`, what each copy added is added up**, always in the order of the copies' numbers.
  The result does not depend on which copy was done first.
- What was printed before the fork is printed once, and nothing after the block runs in a copy.

## How hard it was tested

- **12,000 merges** in Rust and 400 whole programs in Python, made by chance, against a plain model that shares no code with Braid.
- **A copy killed at 80 different moments**, from before it sends until after: all or nothing each time.
- **Things broken on purpose on real servers:** copies, machines and the service killed, two at once, and a worker cut off from
  all others for 150 s. Lost copies were made again, and the answer was right. [The table](docs/details.md#when-things-break) has the
  seconds it cost.
- **On virtax 0.1.27**, of 30 December: 100 forks in a row, a pool that is full, everything broken on purpose on one server, the
  29 programs below, the loss of the program's own server, and the speeds on six workers. The speeds on three workers and the
  other tests on several servers are from 0.1.18.
- **29 OpenMP programs** written to break it, and nine of NASA's benchmarks, which check their own results.
- **One hang in 180 short runs** of a NASA program, found on 25 December: memory was copied while threads were still on
  their way to where they wait. After the fix it was 0 in 241.

```bash
cargo test
```
```bash
cd python/tests && python3 -m unittest
```

On Linux, `tests/arena.rs` also demands that the kernel names exactly the pages that were written. Elsewhere Braid compares
every page, so there that part is not tested. [omp/README.md](omp/README.md#tests) has the tests for OpenMP.

## Limits

- In Python only arrays made with `braid.zeros` and `braid.array` come back, and they are made before the fork.
- What a copy does outside of memory, like sending a mail, can happen twice if that copy is lost and made again.
- An OpenMP program is lost with its own server, and so is a Python program that is not in a fork just then.
- A copy can't fork again. At most 64 copies, or as many as whoever runs the cluster allows.
- The workers need processors with the same features.

[All of them, with the figures](docs/details.md#limits).

## What is new, and what is not

- **SnowFlock** (2009) forked machines from inside a program. Its join ends the copies without their memory.
- **Determinator** (2010) merged what copies wrote and caught their conflicts, in a research kernel.
- **CAPE** (from 2011) runs OpenMP programs on clusters by fork and merge, but translates their source.
- **[Tributary](https://github.com/fexx301/tributary)**, another entry to this hackathon, was made in the same days and also joins the first two for
  OpenMP. It takes what Clang compiled, and does things that Braid can't: its OpenMP programs go on when their own server dies,
  and it merges files. By its README of 30 December, loops whose threads wait for each other, and loops with atomics, stay on one server.
  On six servers of Google's it has 4.9 times for RSBench and 4.1 for XSBench, which is more than Braid has on GitHub's.
- **New in Braid:** threads that stop in one machine and go on in another, for unchanged programs from GCC. And a fork for Python whose
  conflicts are named by element: `copies 2 and 4 both changed seats[217]`.

All of this was made during the hackathon, from 22 December 2026 on.

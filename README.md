# Braid

Fork a running program into many copies, and merge what they wrote back into it.

```python
import braid

a = braid.zeros((1000, 1000))
with braid.fork(8) as me:
    for row in me.each(1000):
        a[row] = work(row)
# The copies are gone, and `a` has everyone's rows.
```

There is no job to define, nothing to pickle and no data to send out: every copy already has all of
the program's memory, because it is the program.

**Where this stands (25 December 2026): each copy can be a virtax machine of its own**, forked from the
one the program runs in, on the same server or on another one of the cluster. The tests do it on a
cluster of one server and on one of three workers.
Without virtax the copies are processes on one computer, and the rest works the same.

## Run it

It needs Rust 1.71 or later, Python 3 and numpy.

```bash
./build
```
```bash
python3 examples/render.py --copies 8 --out examples/render.png
```

The picture has the same bytes for any number of copies. The last word of the output is its hash.
`python3 examples/conflict.py` shows what happens when two copies change the same number.

## Programs that don't know of Braid

```bash
omp/braid 6 ./program
```

`omp/` does the same for programs that were never written for it. It takes an OpenMP program as GCC compiled it, in C,
C++ or Fortran, and splits its long parallel regions over virtax machines. Nothing is changed or compiled again.

The threads of a region become stacks in memory that can stop in one machine and go on in another. If something can't
be split and stay right, the region is undone and runs with ordinary threads, and Braid says why.

On three workers with 2 processors each, four known programs were 1.6 to 2.5 times as fast as with threads on one of
them, with the same results. [omp/README.md](omp/README.md) has the figures, how it works, what it can't do, and what
others did before.

## How it works

1. Braid's arrays live in a memory file that the program sees through a private mapping. The first
   write to a page gives the program a page of its own. The file keeps what was there at the fork.
2. At the end of the block, each copy asks the kernel which pages became its own, compares only those
   with the file, and sends the elements that differ.
3. The program checks everyone's changes against each other. Then it merges all of them, or none.

## What you can count on

- **Two copies that change the same element are a conflict**, and the error names it:
  `copies 1, 2 and 4 all changed big[700, 12]`. Nothing is merged, and Braid's arrays are as they
  were at the fork.
- **The same goes when a copy fails, or takes longer than you allow.** A copy's exception arrives with its
  traceback.
- **A copy that dies is made again**, and the result is the same. See [When things break](#when-things-break).
- **A number is never put together from two copies' bytes.** Changes are compared by whole elements.
- **With `sum=True`, what each copy added is added up**, always in the order of the copies' numbers.
  The result does not depend on which copy was done first.
- What was printed before the fork is printed once, and nothing after the block runs in a copy.

## What is new, and what is not

Forking a machine from inside a program is from SnowFlock (2009), whose join ends the copies without
their memory. Merging what copies wrote and catching their conflicts is from Determinator (2010), a
research kernel. Braid's aim is both together, for ordinary Linux programs on real machines.

All of this was made during the hackathon.

## Limits

- Only arrays made with `braid.zeros` and `braid.array` come back, and they are made before the fork.
- An element that was written but has its old value again does not count as changed. Two copies that
  write the same new value are still a conflict.
- A sum of floating-point numbers can round differently than in one piece, or with another number of
  copies.
- A copy can't fork again. At most 64 copies, or fewer: whoever runs the cluster sets how many machines a program
  may add, by the label `braid-most` on its machine or by `BRAID_MOST` for all the others.
- Arrays are not freed before the program ends. A page that was written takes its memory twice.
- **On virtax, every fork leaves about 64 MiB in the pool until the program's own disk is removed.** A
  fork freezes a layer of that disk. virtax keeps the layer, doesn't merge it with others, and hands
  out room in pieces of that size. After 100 forks there were 100 layers more, whether the program had
  written to its disk or not. Braid refuses a fork that the pool may have no room for, and says so.
- **A program that forks without a break waits longer now and then.** Each fork also freezes the
  program's memory, and virtax can merge those layers only while no copy uses them. At 64 layers it has
  to. On the small test servers the 64th fork took 4 to 5 seconds, and most took about 1.
- **With several workers, one finished copy stays on each of the others for up to 30 seconds**, paused. A
  worker drops the memory of a machine that is gone and would fetch all of it again for the next fork.
  This way only what the program wrote since has to travel. Each such copy takes its share of the worker's
  memory in virtax's count, as any machine does.
- **The workers need processors with the same features.** A copy goes on in the middle of a program that
  knows which instructions its processor has, and virtax starts it only where they all are. The same name
  is not enough: a cloud can hide features on one server and show them on the next. Copies that a worker refuses
  go to another one, and the program's next forks leave that worker out. With two AMD workers and an Intel one,
  1 to 4 copies were refused in a program's first fork, and none in the three after it.
- **What a copy does outside of Braid's arrays can happen twice**, like sending a mail, if that copy is lost and
  made again. With `again=0` it can't.
- **A program learns that a copy is lost between two turns of `me.each`, or else once its own part is done.**
  A program that shares out its work with `me.share` or `me.stride` works to the end of its part first.

## When things break

**A copy that is lost is made again**, from the same frozen moment as the first time, if possible on another
server. The program gives it the rows the lost one had, and the result is the same as if nothing had happened.
Braid does this up to twice in a row for each copy, or as often as `braid.fork(8, again=5)` says. After that the
fork ends with `CopyLost`, and Braid's arrays are as they were before it.

The lost copy may still be alive, on a server that is only out of reach. So every report says which life of its
copy it comes from, and only the latest one counts. A copy that raises an exception is not made again: it would
only raise it once more.

`infra/test-ends` breaks things on purpose on a real virtax server, while a program is forked into 4 copies. After
every case nothing may be left of the fork, and the next one has to work. This is the run of 23 December 2026. The
work alone takes 6 s where no other time is given:

| What breaks | What comes of it |
|---|---|
| Braid's service crashes while the copies work, which takes 5 s | right after 8.2 s: the service goes on with the fork when it is back |
| A copy's program is killed | right after 7.6 s |
| A copy's machine is stopped | right after 10.6 s |
| Two copies are killed at once | right after 8.1 s |
| A copy is killed, and then the one in its place, with 8 s of work | right after 10.1 s |
| The service crashes, and a copy is killed before it is back | right after 9.5 s |
| A copy is killed, with `again=0` | `CopyLost` 1.0 s later |
| The service crashes 50 to 650 ms after the program asked for a fork, with 1 s of work | right after 11 to 34 s |
| The program is killed, and started again at once | its old copies go, and the new fork works |
| The program's machine is stopped | its copies go too |

`infra/test-mixed` cuts one of three workers off from all others for 150 s, while two of the 4 copies work there.
The work alone takes 40 s, and the right answer was there after 52 s, long before the worker was back. The next
fork left that worker out and took 2.9 s.

virtax starts a service again that crashed, and waits longer each time it crashes soon after. A program that
needs the service just then waits with it. At the fifth crash within about a minute that was 31 s.

## Tests

```bash
cargo test
```
```bash
cd python/tests && python3 -m unittest
```

- Random copies on random arrays, against a plain model that shares no code with Braid: 12,000 merges
  in Rust and 400 whole programs in Python.
- A copy killed at 80 different moments, from before it sends until after: all or nothing each time.
- Copies killed at random moments and made again, also several times: every row is done, and counts once.
- Copies that were given up but live on, and report before the ones in their place: they never count.
- Strangers, wrong tokens, cut and damaged reports, and a copy that hangs.

On Linux, `tests/arena.rs` also demands that the kernel names exactly the pages that were written.
Elsewhere Braid compares every page, so there that part is not tested.

## Speed

One picture from `examples/render.py`, drawn in one machine, in copies on the same worker, and in copies on
three workers. Measured on 22 December 2026 with `infra/test-speed`, on servers of GitHub's with 2 processors
each. Two of the workers were next to the storage, and the third was 46 ms away.

| Workers | Copies | Short job | Long job |
|---|---|---|---|
| 1 | 1 | 71.8 s | 211.5 s |
| 1 | 2 | 55.3 s | 160.9 s |
| 3 | 3 | 30.2 s | 81.1 s |
| 3 | 6 | 21.6 s | 59.2 s |

- **The best of three workers was 2.56 times as fast as the best of one, and 2.72 times with the long job.**
  With one copy on each worker it was 2.38 and 2.61 times.
- The short job ran twice, and these are the medians. The two runs were at most 3.3 % apart. The long job
  ran once. All pictures of one job had the same bytes.
- An earlier run on other servers, with one worker 65 ms away, gave 2.44 times for the short job.
- A fork of 4 copies on three workers, from asking until everything was merged, took 1.3 s (median of 30; 1.1
  to 4.6). On one server it took 0.7 to 1.3 s (medians of 100, on three different servers).

Don't measure this on a Mac: there a forked process runs the example about 30 % faster than the same program
unforked, also without Braid.

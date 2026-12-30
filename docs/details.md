# Braid in detail

What it can't do, what happens when things break, and how the speed was measured. The [front page](../README.md) has the short version.

## Limits

- Only arrays made with `braid.zeros` and `braid.array` come back, and they are made before the fork.
- An element that was written but has its old value again does not count as changed. Two copies that
  write the same new value are still a conflict.
- A sum of floating-point numbers can round differently than in one piece, or with another number of
  copies.
- A copy can't fork again. At most 64 copies, or fewer: whoever runs the cluster sets how many machines a program
  may add, by the label `braid-most` on its machine or by `BRAID_MOST` for all the others.
- Arrays are not freed before the program ends. A page that was written takes its memory twice.
- **A fork needs room in virtax's pool,** up to 128 MiB for each machine while it lasts. Braid refuses a fork that
  the pool may have no room for, and says so. Before virtax 0.1.21 every fork also left 64 MiB there until the
  program's own disk was removed. With 0.1.26 that is gone: 100 forks in a row never filled a pool of 10 GiB.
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
- **On Amazon's virtual servers with Intel processors machines stop by themselves,** some within seconds. It is so
  with QEMU and Firecracker too, and [virtax's issue 3000](https://github.com/boxd-sh/virtax/issues/3000) has the
  details. GitHub has such servers among others. `infra/up` knows them, and keeps each processor of a machine on one
  of the server's, which that report found to help.
- **What a copy prints is not shown.** In Python it goes to `/tmp/braid-copy.log` in the copy's machine, and is there
  for as long as the machine is. What an OpenMP program prints in a copy comes home with the rest.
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

**A Python program goes on when its own server is lost during a fork.** The point that its copies were made from
is in the shared pool. Once virtax calls the worker dead, after 30 seconds, Braid's service on another worker makes
a machine from that point. The program wakes in it at the start of the fork, hears that it is still the program, and
gets new copies. The first machine is told to stop, so it does not start again when its server is back.

- It may happen as often as `again` says, and not at all with `again=0`.
- The program has another address then, and `fork.moved` is true. What it prints from there on is in
  `/tmp/braid-copy.log` in its new machine, which has the name and the labels of the first.
- What it did since the fork began is done again. If its server was only out of reach, both go on for a while. So
  what it does outside of its memory can happen twice.
- OpenMP programs are not started again, and neither is a program that is not in a fork.

`infra/test-gone` takes the program's server away 8 s after it began 40 s of work in 6 copies on three workers. It ran
four times on 30 December 2026, on virtax 0.1.27:

| | First run | Second run | Third run | Fourth run |
|---|---|---|---|---|
| The program runs in another machine | after 32.6 s | after 32.2 s | after 41.7 s | after 29.6 s |
| All is done, with the right result | after 78.8 s | after 77.1 s | after 84.9 s | after 72.2 s |
| The next fork, from the new machine | right | right | right | right |
| Nothing else is left on the other servers | **no** | 30.3 s later | 30.1 s later | 30.1 s later |

In the first run two paused copies of an earlier fork stayed, which only the lost server's service knew of. Now the
service that starts the program again removes them. A lost server's disks can be removed only once it is back, and Braid
goes on trying for an hour. The tests in `braidd/src/lost.rs` have more cases, with a cluster in memory: a second
server lost, a server that is back at once or too late, and a service that crashes meanwhile.

`infra/test-ends` breaks things on purpose on a real virtax server, while a program is forked into 4 copies. After
every case nothing may be left of the fork, and the next one has to work. This is the
run of 30 December 2026, on virtax 0.1.26. The work alone takes 6 s where no other time is given:

| What breaks | What comes of it |
|---|---|
| Nothing, with 25 s of work | right after 26.1 s |
| Braid's service crashes while the copies work, which takes 5 s | right after 7.4 s: the service goes on with the fork when it is back |
| A copy's program is killed | right after 7.6 s |
| A copy's machine is stopped | right after 7.8 s |
| Two copies are killed at once | right after 8.4 s |
| A copy is killed, and then the one in its place, with 8 s of work | right after 10.3 s |
| The service crashes, and a copy is killed before it is back | right after 8.3 s |
| A copy is killed, with `again=0` | `CopyLost` 1.2 s later |
| The service crashes 50 to 650 ms after the program asked for a fork, with 1 s of work | right after 7 to 32 s |
| The program is killed, and started again at once | its old copies go, and the new fork works |
| The program's machine is stopped | its copies go too |

`infra/test-mixed` cuts one of three workers off from all others for 150 s, while two of the 4 copies work there.
The work alone takes 40 s, and the right answer was there after 52 s, long before the worker was back. The next
fork left that worker out and took 2.9 s.

virtax starts a service again that crashed, and waits longer each time it crashes soon after. A program that
needs the service just then waits with it. At the fifth crash within about a minute that was 31 s.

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

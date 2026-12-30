# Braid for programs that don't know of it

```bash
BRAID_LOG=1 omp/braid 6 ./program
```

This runs an OpenMP program, as GCC compiled it, and splits its long parallel regions over 6 virtax machines. The
program is not changed, not compiled again, and needs no source. C, C++ and Fortran work, as GCC uses one OpenMP
library for all three.

OpenMP is how most scientific programs use many processors: `#pragma omp parallel for` in front of a loop. It ends
at the edge of one computer, because all threads share its memory.

## How it works

The program calls GCC's OpenMP library, libgomp. Braid is loaded in front of it (`LD_PRELOAD`) and answers instead.

1. **All threads of a region run on the program's main thread, one at a time.** Each has a stack of its own, and
   variables of its own if the program has such. A thread that is stopped is nothing but memory.
2. **Most regions are over at once, and go to libgomp from then on.** If the first thread takes long, it is stopped in
   the middle of what it does. The program's memory becomes the base, as in Braid's Python part: private views of a
   memory file, so the kernel knows which pages are written.
3. **The machine forks.** Every copy has all threads and all memory, at the same addresses. Copies ask for threads, or
   for turns of a dynamic loop, until none are left.
4. **A thread stops where it needs the others**: at a barrier, a critical section, a lock, a file, or the end of a
   loop. Then its stack and what the copy wrote go home over the network, and it goes on there.
5. **Everything is merged byte by byte**, and the program goes on until the next part that takes long.

### Sums, which no library sees

For `reduction(+ : sum)` GCC puts one atomic instruction into the program, like `lock cmpxchg`. Nothing is called. But
a copy that adds its part to its own memory adds it to an old number.

So copies may not write to the program's global variables and its stack. When one does, the kernel sends a signal, and
Braid reads the instruction. If it is not atomic, that page is opened. If it is, the thread is stopped right in front
of it, inside of the signal's handler. Its stack goes home, with all registers that the kernel put there. At home the
handler returns, and the thread goes on with that very instruction, in another machine than the one it stopped in.

### When something can't be split

**The result is the same as without Braid, or Braid has a bug.** Until a region is over, all of it can be undone:
memory, output, the place in each file. If something can't be right, the region is undone, and libgomp runs it with
real threads. Braid says why, and doesn't try that region again:

| What it finds | How |
|---|---|
| Two copies changed the same byte | The merge refuses it, as in Python |
| Two copies changed different bytes of one number | The program's code is read for its largest atomic instruction |
| A critical section, lock or file in every turn of a dynamic loop | Seen in the first 0.3 s, before anything is split |
| Threads that wait for each other in loops of their own | All registers stay the same for 2 s |
| Tasks, ordered loops, GPU code | libgomp's functions for them are called |
| Threads that don't sleep between regions (`OMP_WAIT_POLICY=active`) | The kernel says so. They could change memory while it is copied |
| A copy is lost | It is made again, twice at most |
| Braid's service doesn't answer | Nothing is split for ten times as long as it waited, and then it asks again |

## Limits

- **A region has to take long.** Less than 3 s of work for one processor is never split (`BRAID_LEAST`), as a fork takes
  0.1 to 7 s, depending on how much memory has to travel. Programs with thousands of short regions gain nothing.
- **A program's first fork is the slowest.** In two recordings of smallpt on 30 December 2026 (`infra/film`), all six
  copies worked only 13 and 21 s after the start. So it was 1.7 and 1.4 times as fast on three workers, not 2.14.
- Copies have one processor's worth of work each. Ask for as many as the cluster has processors.
- The program sees 4 threads for each copy (`BRAID_THREADS`), so that uneven work spreads better.
- **A program whose threads have variables of their own** (`threadprivate`, `thread_local`) keeps the number of threads
  that it has without Braid. All of them have to be there in every region, also in those that aren't split, and too
  many are very slow if they wait for each other. If it could use more copies, Braid says so once, and
  `BRAID_THREADS` sets the number.
- Memory that is written takes up to three times its size while a region is split.
- Programs with threads besides OpenMP's are left alone.
- Atomic instructions on memory from `malloc` are only allowed if copies touch different numbers. Otherwise the
  region is undone.
- Two threads that read what the other one writes, without telling OpenMP, are a mistake in the program. With threads
  it may work by luck. Here each would see the old value.
- Only x86-64, and only what GCC compiled. Clang and Intel's compiler call another library.

## Speed

Programs as their authors wrote them, on servers of GitHub's with 2 processors each: with 2 threads on one worker, which
is all that OpenMP can do, and in 6 copies on three workers. More than 3 times as fast is not possible. Measured on
25 December 2026 with `infra/test-omp-speed`; the results were the same each time.

| Program | 2 threads | 6 copies | Times as fast | What comes home |
|---|---|---|---|---|
| RSBench | 41.5 s | 16.5 s | **2.51** | a sum |
| smallpt | 40.5 s | 19.0 s | **2.14** | a picture, 17 MB |
| NASA's EP, class C | 54.5 s | 26.9 s | **2.02** | sums |
| XSBench | 53.8 s | 33.8 s | **1.59** | a sum |

- RSBench and smallpt are medians of 6 runs in copies, and ran once with threads. One of the three workers was 54 ms
  away from the others. The first run in copies was the slowest: 18.3 and 23.6 s.
- EP and XSBench are medians of 3 runs, on other servers that were 6 to 34 ms apart. There RSBench had 2.23 and smallpt
  1.78. So the distance and the servers matter as much as the program.
- **Where the rest goes:** the copies of smallpt all ended within 0.7 s after the first run. But they began 1.3 to 3.6 s
  after the fork was asked for, the ones on one worker always last. XSBench's fork took 8.8 s.

**On six workers with 4 processors each,** with 4 threads on one worker and in 24 copies on all. More than 6 times as
fast is not possible. Measured on 30 December 2026 on virtax 0.1.27, medians of 3 runs, all in one go:

| Program | 4 threads | 24 copies | Times as fast | Copies on other workers began after |
|---|---|---|---|---|
| RSBench | 76.6 s | 19.6 s | **3.92** | 4.2 to 6.5 s |
| smallpt | 73.8 s | 22.6 s | **3.26** | 4.0 to 5.8 s |
| XSBench | 90.5 s | 46.3 s | **1.95** | 13.0 to 16.9 s |

- Three of the workers were 1 ms away from the storage that all share, one 16 ms and two 63 ms.
- **The start costs the most.** Every other worker gets the program's memory from that one storage server, all at the
  same time. The nearest began after 4 s, too.
- **XSBench got slower from round to round,** also with threads alone: 78.1, 90.5 and 107.5 s, and in copies 32.8, 46.3
  and 56.9 s. All ran in one machine that was forked again and again. Why is not known yet.
- An earlier run, on workers 0.5 to 42 ms away, had 3.90 for RSBench and 3.56 for smallpt. One before that had 3.56 and
  2.94, on workers up to 60 ms away and with Linux's usual limits for a connection. `infra/join` raises them since.
- `BRAID_LOG=1` says for each region how long the fork took, and when each copy worked and on how many pieces.

## What is new, and what is not

- **CAPE** (Renault, Ha and others, from 2011) also runs OpenMP programs on clusters by fork and merge: it sends
  checkpoints to other nodes and puts together what changed. It is the closest relative. It translates the program's
  source, and starts from processes that wait on every node.
- **Cluster OpenMP** (Intel, 2006) and **Popcorn Linux** (Virginia Tech) share memory between nodes page by page while
  the threads run. Intel's needed marks in the source, and Popcorn needs its own compiler or kernel.
- Braid takes the binary as it is, needs nothing on the other servers but virtax, lets threads that wait go on in
  another machine, and undoes a region that it can't do right.

## Tests

`omp/test` runs every program in `tests/` with threads and split, and compares what they print. The first line of each
says what has to happen: `split`, or the reason why not. `omp/test-programs` does it with known programs from their
authors, and `omp/test-nas` with NASA's benchmarks. `omp/test-lost` kills a copy in the middle, and `omp/test-away`
has no service to ask. On one computer the copies are processes. `infra/test-omp` does most of it in real virtax
machines.

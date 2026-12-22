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

**Where this stands (22 December 2026): each copy can be a virtax machine of its own**, forked from the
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
- **The same goes when a copy fails, dies or takes too long.** A copy's exception arrives with its
  traceback.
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
- A copy can't fork again. At most 64 copies.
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
  is not enough: a cloud can hide features on one server and show them on the next. For now Braid takes a
  minute to notice a copy that can't start.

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
- Strangers, wrong tokens, cut and damaged reports, and a copy that hangs.

On Linux, `tests/arena.rs` also demands that the kernel names exactly the pages that were written.
Elsewhere Braid compares every page, so there that part is not tested.

There are no speed-up figures here on purpose. On the Mac this was written on, a forked process runs
the example about 30 % faster than the same program unforked, without Braid. Figures from there would
flatter it.

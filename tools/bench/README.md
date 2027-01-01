# Benchmark

Compares any number of scout programs: Qt, Rune before a change, Rune after it. `bench.py` measures and writes raw data,
one line of JSON per result, without summing anything up. `report.py` reads it and does the sums. Results hold for the
desktop they were taken on (sietch). Performance on a laptop is unmeasured.

Everything runs in the private headless sway of `../harness`, with its own home, config, state, session bus and test files
under `--dir`.

```sh
nix develop -c tools/bench/bench.py --dir ~/.cache/scout-bench \
    qt=/path/to/qt/bin/scout before=/path/to/old/bin/scout \
    after-cpu=/path/to/new/bin/scout@cpu after-gpu=/path/to/new/bin/scout@gpu > /tmp/bench.log 2>&1; echo "exit=$?"
nix develop -c tools/bench/report.py ~/.cache/scout-bench/raw/RUN
nix develop -c tools/bench/test_bench.py    # the sums against values worked out by hand
```

One program can take part more than once. `@cpu` lets Rune draw with the processor only (`RUNE_CPU_FIRST=only`). `@gpu` leaves
it its own switch to the graphics card, waits until the window draws with it, and calls a result invalid that didn't. Without
either, Rune switches or not, and every result has to match what it did in the warm-up. Sway draws the same way for all of them.

`--parts idle,latency` runs some parts, `--repeats` sets how often (7), and `--size 2560x1440` the output. `--alone PROGRAM` (or
`SCOUT_BENCH_ALONE`) starts each part through a program that waits until the machine is free. A long part is split, so that no
hold lasts much over 8 minutes (`--hold-seconds`). `--help` lists the rest. The report compares with the labels `qt` and `before`;
`--reference` and `--before` name others. It takes several raw folders at once, counts their repeats as separate ones, and keeps
output sizes apart.

On a machine with an NVIDIA card every program gets `VK_DRIVER_FILES` with that driver alone (`--vk-driver`), which each result
records.

Exit 0 means that every part ran to its end. Results can still be invalid: read the last section of the report.

## Parts

Times are for one program and one repeat. Each hold first starts every program once, unmeasured, for up to 15 seconds.

| Part | Seconds | What |
| --- | --- | --- |
| `validate` | 22 | shows that the clock sees delays of 5, 10 and 25 ms |
| `latency` | 18 | one key until its row is on screen, 45 times at uneven intervals |
| `held` | 13 | the same for each of 80 keys at 30 a second, up and down 20 rows |
| `hold` | 76 | `j` and `k` really held down for 2.5 s over text, small PNGs, and PNGs and JPEGs of 6 megapixels; and without previews |
| `idle` | 12 | 5 s without input: processor time, context switches of every thread, PSS, RSS, USS. The warm-up has figures of its own |
| `nav-small`, `nav-medium`, `nav-large` | 21 | `j` and `k` through 200, 5,000 or 100,000 files, never at an edge, at 30 and 120 keys a second, with and without the preview |
| `browse` | 13 | folders, `G`, `gg`, a search and tabs |
| `edges` | 22 | `k` on the first row and `j` on the last |
| `startup` | 8 | a new process until its listing is drawn, and until a key works, 3 times |
| `previews` | 16 | a key until the preview is finished: PNG, JPEG, WebP, PDF, C++, archive |
| `images` | 15 | `j` through a folder of pictures, one by one and at 30 keys a second |
| `gif` | 15 | 5 s while a GIF of 20 pictures a second plays |
| `memory` | 48 | PSS after each of 20 rounds of folders, previews, tabs and prompts |
| `chooser` | 8 | the portal call until a key works in the dialog, with the service running and started on demand |

## What the figures mean

**Visible** is the time from handing a key press to the compositor until a picture with the cursor on its new row can be read back.
Reading waits for the graphics card, so work that a program left to it counts. Only a strip 4 pixels wide is read, where a row
has neither name nor size, and only when the compositor says that something changed. `committed` in the raw data is the moment
before that, when the compositor put the picture out. It makes one every 2 ms at most in the parts that time them
(`--timing-refresh 500`).

**The floor** is what measuring costs. A tiny program (`harness-input --control`) does nothing but mark the next row the moment a
key comes, and takes its turns among the others. The report shows it as a row of its own and never takes it off anything. The
**stated error** of one reading is half the range that 95% of the floor's readings are in. Added delays have to come out within
it. The reference program waits by itself, and scout is stopped with SIGSTOP. Each part is judged by the floor of its own turns: if
its 95th percentile is over 4 ms, the latency goals of that part stay unknown. Another job on the graphics card does that, since
reading back waits for it. `gpu_busy_before` in the raw data says how busy the card was.

**With a held key**, a key counts as visible with the first picture that has the cursor on its row or beyond, since several keys may
share one. The report says how many did. The keys are sent one by one: a program that repeats a held key by itself leaves no
trace of when it did.

**Finished** is the first picture from which on an area differs from its last look by no more than 40 pixels. A listing at
startup may differ by 1,200, since Rune draws its first pictures on the CPU, whose letters are shaded differently.

**Processor time** is the process's own clock, in nanoseconds, with every thread that ever ran. Helper programs come on top in
steps of 10 ms. **Instructions** are
those in user mode, helper programs included, from `perf stat`. Load moves them far less than time. Without `perf` they are
left out. Context switches are known for live threads only. A sampler looks at them 10 times a second, and
`cpu_unseen_ns` says how much processor time belongs to threads it missed.

**An interval** is a bootstrap over whole repeats, drawn in pairs, since both programs of a repeat had the same machine.
A goal passes or fails only if all of its interval is on one side and there are 5 repeats. Otherwise it is unknown.

**A key held down** (`hold`) is one press and one release. The program repeats the key itself, at the rate that the compositor
names (`--repeat-rate`, `--repeat-delay`), as with a real keyboard. Every repeat moves the cursor, far from both ends. Programs
don't go equally far in the same time, so figures are per row, and the report shows the distances. Processor time and
instructions come in two halves: until the release, and from there until the program rests. Work that was only put off is in
the second.

**The final preview** counts from the release. Every file's preview carries a barcode with the number of its row, in text as in
pictures, and only that of the row under the cursor counts, from when it came to stay. A hold after which another file's preview
stays, or none, or that never settles, is a failure: the report lists it, fails the goal, and counts it as "never" in the median.
The reference program draws a barcode as soon as the key goes up, which gives this clock its own floor, error and delay check.

The hold is up to one repeat longer by chance, alike for all programs of a repeat, so that no program is always let go at a
moment that suits it. The goal compares in ms, since a preview that was there before the release has 0. It allows 17 ms more
than the reference, one picture of a 60 Hz display.

**Previews on the way** are those of other files that came by while the key was down. The barcode names each, and the raw data has
them with their times (`came`). The report sets processor time beside them: in all, per row, and per preview shown. A program
that shows under 80% of the reference's previews is marked, and can't pass the CPU goal with that: it did less and wasn't
faster. Over small PNGs at least 5 have to come by, for the user to skim them, or the hold is a failure. What moving the cursor
costs alone is in the holds without previews (`plain`).

**CPU goals** are judged on processor time. The row of instructions below each passes and fails nothing. It says whether the
instructions are on the same side of the limit, and the report lists where they aren't.

## Validity

- Every result shows that its keys arrived. Scout copies the path under its cursor (`yp`), and that has to be the one that the
  keys lead to. The walks go down more often than up, and the edges start three rows away. Dialogs have to answer with the
  file. Pictures and the PDF carry a colored bar that has to show.
- Every program gets the same config, text and hash of which are in each result. The theme is checked on screen, by its
  background and its cursor row.
- A result that missed its state is written with `"valid": false` and the reason, and the report lists it. A picture of it lies
  next to the raw data.
- Each result says what drew the window: open graphics devices, loaded libraries, and what Rune logs. A program that changes
  its renderer during a measurement makes it invalid. Startup and dialogs are over before Rune changes.
- The order of programs is shuffled anew in each repeat, from `--seed`.
- When the disk has more to write than it can take, every program on the machine stops, for up to 12 seconds here, and so does
  whatever measures them. Each turn first waits for a calm disk. A result during which the disk still held everything up for more
  than half a second, or a twentieth of its time, is invalid.

## When a result stands out

Each measured window says what the threads did, how long they waited for a processor (`waiting_ns`), what the main thread was
seen at, and how much the whole machine waited for memory, disks and processors (`machine`). A main thread in state `D` with
much `direct_reclaim_pages` waits in the kernel or the graphics driver because other programs want memory. That is the machine
and not scout. `below dump process -b TIME -e TIME` shows who else was busy, where `below` runs.

## Limits

- PSS shares out libraries among all processes that have them open, so other running scouts lower it. USS doesn't have that.
  Neither counts memory of the graphics card.
- A held key is measured without scrolling, and with small text previews.
- `RUNE_GPU_LOG=1` is set for every program. It prints a few lines at the start.
- On a 60 Hz display a picture waits up to 17 ms longer than here.
- Files are cached, and compiled shaders too. The first start after a boot or a driver update is slower.
- The files of the large folder are hard links to 400 small ones.
- Startup begins before `fork` in the benchmark, and so includes the shell wrapper of the package.

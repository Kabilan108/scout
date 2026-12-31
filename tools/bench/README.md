# Benchmark

Compares any number of scout programs: Qt, Rune before a change, Rune after it. `bench.py` measures and writes raw data,
one line of JSON per result, without summing anything up. `report.py` reads it and does the sums. Results hold for the
desktop they were taken on (sietch). Performance on a laptop is unmeasured.

Everything runs in the private headless sway of `../harness`, with its own home, config, state, session bus and test files
under `--dir`.

```sh
nix develop -c tools/bench/bench.py --dir ~/.cache/scout-bench \
    qt=/path/to/qt/bin/scout before=/path/to/old/bin/scout after=/path/to/new/bin/scout > /tmp/bench.log 2>&1; echo "exit=$?"
nix develop -c tools/bench/report.py ~/.cache/scout-bench/raw/RUN
nix develop -c tools/bench/test_bench.py    # the sums against values worked out by hand
```

`--parts idle,latency` runs some parts, `--repeats` sets how often (7), `--alone PROGRAM` (or `SCOUT_BENCH_ALONE`) starts each
part through a program that waits until the machine is free. `--help` lists the rest. The report compares with the labels `qt`
and `before`; `--reference` and `--before` name others. It takes several raw folders at once, and then counts their repeats
as separate ones.

Exit 0 means that every part ran to its end. Results can still be invalid: read the last section of the report.

## Parts

Times are for one program and one repeat. Each part first starts every program once, unmeasured, for about 15 seconds.

| Part | Seconds | What |
| --- | --- | --- |
| `validate` | 15 | shows that the clock sees a delay of known length |
| `idle` | 11 | 5 s without input: processor time, context switches of every thread, PSS, RSS, USS. The warm-up has figures of its own |
| `nav-small`, `nav-medium`, `nav-large` | 17 | `j` and `k` through 200, 5,000 or 100,000 files, never at an edge, at 30 and 120 keys a second, with and without the preview |
| `browse` | 11 | folders, `G`, `gg`, a search and tabs |
| `edges` | 20 | `k` on the first row and `j` on the last |
| `latency` | 15 | one key until its row is on screen, 45 times |
| `startup` | 5 | a new process until its listing is drawn, and until a key works, 3 times |
| `previews` | 14 | a key until the preview is finished: PNG, JPEG, WebP, PDF, C++, archive |
| `memory` | 45 | PSS after each of 20 rounds of folders, previews, tabs and prompts |
| `chooser` | 5 | the portal call until a key works in the dialog, with the service running and started on demand |

## What the figures mean

**Visible** is the time from handing a key press to the compositor until a picture that has the finished row can be read back.
Reading waits for the graphics card, so work that a program left to it counts. It adds the same copy of 1280x800 pixels to
every program. `committed` in the raw data is the moment before that, when the compositor put the picture out. Sway makes
pictures every 2 ms in the parts that time them (`--timing-refresh 500`), so that is the resolution. `control-0` is a program
that does nothing but fill a rectangle: its figure is what the measurement itself costs.

**Finished** is the first picture from which on an area differs from its last look by no more than 40 pixels. A listing at
startup may differ by 1,200, since Rune draws its first pictures on the CPU, whose letters are shaded differently.

**Processor time** is the process's own clock, in nanoseconds, with every thread that ever ran. Helper programs come on top in
steps of 10 ms. Context switches are known for live threads only. A sampler looks at them 10 times a second, and
`cpu_unseen_ns` says how much processor time belongs to threads it missed.

**An interval** is a bootstrap over whole repeats, drawn in pairs, since both programs of a repeat had the same machine.
A goal passes or fails only if all of its interval is on one side and there are 5 repeats. Otherwise it is unknown.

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

## Limits

- PSS shares out libraries among all processes that have them open, so other running scouts lower it. USS doesn't have that.
  Neither counts memory of the graphics card.
- `RUNE_GPU_LOG=1` is set for every program. It prints a few lines at the start.
- At 60 Hz, or on a busy machine, latency is longer than measured here. Keys are one at a time: latency while a key is held
  is not measured.
- Files are cached, and compiled shaders too. The first start after a boot or a driver update is slower.
- The files of the large folder are hard links to 400 small ones.
- Startup begins before `fork` in the benchmark, and so includes the shell wrapper of the package.

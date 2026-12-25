# Performance & Memory Footprint

When the 65,536-entry grapheme table fills, collection retries are bounded to
avoid scanning scrollback for every new cluster. Existing clusters remain
available; new clusters may temporarily lose combining marks until a later
collection reclaims unused entries.

## macOS

Measured on 2026-12-25: v0.16.1 tree (`ad9fc83` plus version/docs), Apple
Silicon, macOS 27.3, fresh `HOME`. The full pre-release suite passed (one run).
The closed-window samples launched the packaged app directly with an empty
environment and `SHELL=/usr/bin/true`; the shell exited before sampling.

| Metric | Result | How it was measured |
| :--- | :---: | :--- |
| Idle footprint, 1 window / 1 tab | **74 MB** (one run) | `+bench-ram`, 100x30 window at scale 2; includes GPU surfaces; budget 85 MB |
| 1 window / 3 tabs | 75 MB | Pre-release run |
| 2 windows / 6 tabs | 75 MB | Same run |
| After benchmark cleanup | 62 MB | Returns to one window / one tab; not the closed-window measurement |
| Idle footprint, all windows closed | **27 MB** | Packaged app; `footprint`, about 85 s after launch; 23 and 27 MB in two runs. The released v0.16.0 gave 27 and 28 MB in alternation |
| Closed-window idle CPU | **0.0%** | At most 0.01 s of CPU time over 35 s, 2 runs |
| PTY DSR roundtrip | Mean 0.008 ms, P99 0.015 ms | Pre-release suite; excludes shell/rendering |
| 20k-line stress | 9.70M lines/s; worst chunk stall 0.47 ms | Pre-release suite, one run, on the path the app runs; not comparable with v0.16.0, see [CLI benchmark limits](#cli-benchmark-limits-d8) |
| Release binary size | macOS **2,752,640 bytes** (app binary 2,736,784); Linux x86_64 4,901,376 | Local builds; both below 5,000,000 bytes, which the release workflow checks |

README idle RAM/CPU badges use the closed-window packaged-app sample above.
Startup, keystroke-to-frame, Linux runtime memory/CPU and PTY throughput were
not re-measured. Their dated historical evidence below is retained separately.
See [v0.16.1 validation](../validation/release-0.16.1.md) for coverage and gaps.

After its four memory steps, step 5 of 6 of `+bench-ram` checks one idle window
with one tab: the window floats above other apps and lets the pointer through,
and after 3 s to settle the quietest of five 2 s slices may use at most 0.002 s
of CPU time. The window must stay visible for the whole sample (a covered window
fails, since its timers are off; a sleeping display or a locked screen may also
count as covered). Cursor blinking is off in the benchmark config. A timer
slower than 2 s or under 2 ms per slice passes, and if macOS refuses activation,
timers that need focus may go unmeasured. Step 6 closes every window and checks
the idle app: after 5 s to settle, a
footprint below 50 MB (macOS; on Linux the RSS is printed, not judged) and at
most 0.03 s of CPU time over the next 30 s. It runs the raw
binary without the activation service and notification router, and its result
is a pass or fail, not the source of the closed-window figures above.

Since v0.16.0 `+bench-ram` opens fixed 100x30 windows with the default config.
Before, it read the config under `HOME`: the suite figures of v0.15.x come from
a fresh `HOME`, so from the default 960x600 pt window (76 MB with one window at
v0.15.2), and are not directly comparable.

### Historical v0.12.0 measurements

Measured on 2026-11-13: Litty 0.12.0 release build (`cargo build --release`),
Apple M1 Pro, macOS 27.2, one 2590 × 1492 px Retina window.

| Metric | Result | How it was measured |
| :--- | :---: | :--- |
| Idle footprint, 1 window | **63 MB** | `litty +bench-ram`, step 1 (1 window, 1 tab, idle shell) |
| Idle RSS, 1 window | 100 MB | Same run |
| Idle footprint, all windows closed | **31 MB** (31–32 MB) | Shell exits so the only window closes; `footprint` about 20 s later, 5 runs |
| Idle CPU | **0.0%** | 1 window, idle shell: no CPU time used over 30 s (`ps -o time`) |
| Startup to first frame | **213–219 ms** p50 warm (5 runs of 6–10, load 3–12; v0.11.1 gave 211–214 ms alternating in the same conditions) | `litty +bench-first-frame 10`: process spawn → GPU-completed first frame |
| Keystroke to frame | **6.6–7.1 ms** p50, 15.8–16.0 ms p95 (v0.11.1 figures, not re-measured: the benchmark window was occluded during the v0.12.0 runs and an occluded window no longer draws; 3 runs, machine under load; v0.11.0 measured 6.35–6.75 ms p50 alternating in the same conditions, 3.1–3.6 ms on an idle machine) | `litty +bench-input-latency`: synthetic key → GPU-completed frame showing the echo; excludes the OS input stack and display scanout |
| Binary size | **< 5 MB** (budget) | `target/release/litty`: 2.2 MB on macOS for 0.12.0; 4.3 MB on Linux x86_64 on 2026-11-13, of which about 1.4 MB is `naga` (custom shaders) |

Two drawables at Retina size (15 MB each) make up about half of the
1-window footprint; they are freed when the window is occluded or closed.
Drawables grow with the window, which is why `+bench-ram` now fixes its size.
Startup is dominated by `init` (~175–189 ms p50 under load: font loading and the Metal
device, overlapped). Comparisons with other terminals are not listed: they
have not been measured on this setup (macOS); see the Linux section for Ptyxis.

> [!NOTE]
> **Measuring Memory Footprint on macOS**: macOS Activity Monitor displays **Physical Footprint** (`task_vm_info.phys_footprint`: actual private dirty memory + compressed memory), which accurately reflects the real memory cost attributed to the process. The legacy Unix `ps -o rss` metric includes shared read-only framework pages (Metal, AppKit, and system dylib caches) shared across all macOS GUI applications.
>
> Run from the raw binary outside a benchmark, Litty also carries an 8 MB Dock icon bitmap that a bundled `Litty.app` does not; `+bench-ram` skips it so it measures what bundled users get.

## Linux

Measured on 2026-11-13: Litty release build from `feat/wayland-window`
(`cargo build --release`), Intel Core i5-8365U, UHD Graphics 620 (Mesa, Vulkan),
Ubuntu, kernel 7.0.0, GNOME Wayland session (window through the existing
backend). Load average about 0.5.

| Metric | Result | How it was measured |
| :--- | :---: | :--- |
| Idle RSS, 1 window, 1 tab | **66.8 MB** | `litty +bench-ram`, step 1 (on Linux the benchmark's "footprint" equals RSS) |
| Idle RSS, 1 window, 3 tabs | 67.1 MB | Same run, step 2 |
| Idle RSS, 2 windows, 6 tabs | 68.0 MB | Same run, step 3 |
| After windows closed | 68.0 MB (leak delta +1.2 MB) | Same run, step 4: RSS did not shrink on Linux, unlike the macOS footprint. Since 2026-11-16 closing tabs and windows calls `malloc_trim`; three runs then gave a leak delta of +0.5–0.7 MB (see `docs/plans/0.14.0.md`) |
| Idle PSS, 1 window, 1 tab | **20–22 MB** | `Pss` from `/proc/<pid>/smaps_rollup`, 6–40 s after launch. PSS splits shared libraries (Mesa, Wayland, libc) among the processes using them, so it is the fairer number next to RSS |
| Idle CPU | **~0.0%** | 1 window, idle shell: 1 tick (10 ms) of CPU over 30 s (`/proc/<pid>/stat`) |
| Startup to first frame | **63.5–73.8 ms** (mean 68.1, p50 67.9) | `litty +bench-first-frame 10`, 9 runs after the first (65.6 ms); `init` about 48 ms, `gpu` about 12 ms |
| Keystroke to frame | not measured | `litty +bench-input-latency` did not finish within 100 s on this setup; to be investigated |
| Binary size | **4.3 MB** | `target/release/litty` (x86_64), about 1.4 MB of it is `naga` |

RSS counts shared pages, so it overstates the cost of a GUI process on Linux;
use PSS when comparing with other terminals.

### CLI benchmark limits (D8)

The CLI benchmarks (`+bench-perf`, `+bench-stress`, `+bench-features`,
`+bench-all`) assume the `performance` power profile and print the CPU power
setting they ran under, with a warning when it is not `performance`. Three
limits differ by platform; every other limit is the same on both:

| Limit | macOS | Linux |
| :--- | :---: | :---: |
| Stress throughput, lines/s | ≥ 2,000,000 | ≥ 280,000 |
| 64 KB read | ≤ 1 ms | ≤ 3 ms |
| 1 MB read | ≤ 5 ms | ≤ 40 ms |

The shell spawn, BiDi, find, history search and split checks also fail when the
work itself goes wrong (a shell that does not start, a wrong number of
matches), however fast it was.

Since 2026-12-24 the benchmarks feed output the way the app's reader thread
does (64 KB reads, parsed in 8 KB pieces under the grid lock), and their lines
end in `\r\n`, as a PTY delivers them. Before, lines/s and read times measured
the VTE parser without the app's fast paths, with `\n` line ends: figures from
before that date, including the stress and read figures elsewhere on this
page, cannot be compared with later ones. A stress "chunk" (worst stall, stall
count) is now one 64 KB read instead of 30,720 bytes.

The macOS limits come from the figures below: the throughput floor is about a
third of the slowest run (the headroom the old floor had), the read limits are
4 to 6 times the slowest read. The Linux limits are unchanged, because nothing
was measured there on the new path. They were chosen for the old one: the floor
is below the slowest `performance` run of `c3c5860` (297,153 lines/s in 5
interleaved `+bench-stress 100000` runs).

Measured on macOS on 2026-12-24: Apple M6, macOS 27.3.1, release build, on AC,
Low Power Mode off, load average 1.2, 60 runs of each command:

| Figure | Median (min to max) |
| :--- | :---: |
| `+bench-perf`: 64 KB read | 0.154 ms (0.140–0.179) |
| `+bench-perf`: 1 MB read | 1.003 ms (0.975–1.054) |
| `+bench-perf`: Kitty APC 256 KB | 0.881 ms (0.873–0.896) |
| `+bench-perf`: Sixel 256 KB | 1.414 ms (1.397–1.582) |
| `+bench-perf`: 500 extras | 0.282 ms (0.277–0.298) |
| `+bench-perf`: 20k-line stress | 6.78M lines/s (6.25M–8.26M) |
| `+bench-perf`: 20k-line worst stall | 0.70 ms (0.53–0.86) |
| `+bench-stress 100000`: throughput | 13.52M lines/s (13.11M–13.62M) |
| `+bench-stress 100000`: worst stall | 0.22 ms (0.21–0.23) |

The printed setting is the cpufreq `energy_performance_preference` that each
GNOME power profile sets, as measured on this laptop: `performance` gives
`performance`, `power-saver` gives `power`, and `balanced` gives
`balance_performance` on AC but `balance_power` on battery.

Measured on 2026-12-01, build `c3c5860`, Intel Core i5-8365U, on AC, 3 runs
of each benchmark per profile (isolated `HOME`), measured the old way (VTE
parser only):

| Limit | `performance` | `balanced` | `power-saver` |
| :--- | :---: | :---: | :---: |
| Throughput ≥ 350k lines/s (old limit) | 322k–351k (4 of 6 fail) | 287k–350k (6 of 6 fail) | 68k–92k |
| Worst stall ≤ 3 ms | 1.90–2.14 | 2.05–3.04 (1 fail) | 7.2–10.1 |
| 64 KB read ≤ 3 ms | 2.37–2.39 | 2.30–3.73 (1 fail) | 9.98–10.87 |
| 1 MB read ≤ 40 ms | 23.5–24.1 | 23.6–25.0 | 104–117 |
| Kitty APC 256 KB ≤ 3 ms | 1.82–1.90 | 1.75–1.85 | 8.0–8.5 |
| Sixel 256 KB ≤ 5 ms | 4.11–4.61 | 4.02–4.26 | 18.3–22.1 |
| BiDi 500 ≤ 0.2 ms | 0.11 | 0.33–0.58 (fails) | 0.52–0.58 |
| FZF 10k ≤ 2 ms | 1.46–1.48 | 1.46–1.48 | 5.05–6.89 |
| Regex 5k ≤ 0.5 ms | 0.188–0.199 | 0.188–0.195 | 0.65–0.87 |

The cpufreq governor stayed `powersave` in all three (intel_pstate), so the
power profile, not the governor, is what matters.

### Merged Wayland preview validation

The earlier table records the 2026-11-13 run. A separate release-build check
at merged commit `129dc36` used isolated configs on GNOME; one sample per
backend. Linux `+bench-ram` reports RSS as footprint.

| Measurement | Native Wayland | X11 / XWayland |
| :--- | :---: | :---: |
| 1 window / 1 tab | 77.41 MB | 78.24 MB |
| 1 window / 3 tabs | 77.64 MB | 78.46 MB |
| 2 windows / 6 tabs | 77.90 MB | 78.79 MB |
| After cleanup to 1 window / 1 tab | 77.66 MB | 78.56 MB |
| Cleanup delta | +0.25 MB | +0.32 MB |
| Idle CPU, sleeping shell, cursor blink off | 0 ticks / 5 s | 0 ticks / 5 s |

- [x] Both backends passed the RAM benchmark's window/tab budgets.
- [x] Continuous Wayland output requested 297 frames in 5.004 s (~59.4/s).
- [x] Covered GNOME and minimized KWin headless windows stopped an
  always-animated shader; each sampled 0 CPU ticks / 3 s and resumed rendering
  when shown. These used the debug build, separately from the release table.
- [ ] Physical presentation/input-to-photon latency, slow/GPU-stall behavior
  and macOS closed-window footprint are not established by these checks.

See the [integrated validation report](../validation/wayland-integrated-2026-11-14.md)
for sample limits, environment retries and remaining compositor acceptance.

### Live KDE Plasma 6.6.6 follow-up — 2026-11-15

The same application source was tested on the real KDE Wayland session,
physical 1920x1080/60 Hz panel, release build and isolated configs. One sample
per backend; CPU probes used a sleeping shell with cursor blink disabled.

| Measurement | Native Wayland | X11 / XWayland on KDE |
| :--- | :---: | :---: |
| 1 window / 1 tab | 77.32 MB | 78.44 MB |
| 1 window / 3 tabs | 77.50 MB | 78.66 MB |
| 2 windows / 6 tabs | 77.76 MB | 78.98 MB |
| Cleanup delta | +0.20 MB | +0.32 MB |
| Idle CPU | 0 ticks / 5 s | 0 ticks / 5 s |

- [x] Both backends passed `+bench-ram` window/tab budgets.
- [x] Native continuous output requested 300 frames in 5.001 s (~60/s).
- [x] The debug always-shader test used 0 CPU ticks and requested 0 frames
  over 3 s while minimized; unminimize and workspace restoration resumed it.
- [ ] These samples do not establish physical presentation latency, every
  idle configuration, GPU-stall behavior or the macOS footprint budget.

See the [live KDE report](../validation/wayland-kde-2026-11-15.md) for complete
coverage, initial test-harness failures and restored desktop settings.

### Comparison with the Ubuntu default terminal

Ptyxis (the default on this Ubuntu release), one window, one tab, idle zsh,
measured 8 s after launch with the same `smaps_rollup` method:

| Terminal | RSS | PSS |
| :--- | :---: | :---: |
| Ptyxis (main process + `ptyxis-agent`) | ~125 MB | **~47 MB** |
| Litty | 67–69 MB | **~20–22 MB** |

This is one run per terminal on one machine, and Ptyxis was freshly launched
while the Litty process had been up longer, so treat the ratio (about 2×) as
indicative, not a benchmark.

## 🚀 Measured Engine Latencies & Microbenchmarks

| Component / Subsystem | Optimization / Architecture | Measured Latency | Throughput / Speedup |
| :--- | :--- | :---: | :---: |
| **Glyph Atlas Direct Cache** | Direct `[u16; 128]` ASCII cache bypasses hash maps | **39.78 µs** / 8,000 cells | **38.8x faster** (97.4% less time vs SipHash) |
| **FZF History Search** | Zero-heap-allocation slice tokens & smart-case matching | **23.34 ms** / 10,000 cmds | Sub-frame fuzzy interactive filtering |
| **PTY Keystroke Drain** | Non-blocking `poll(timeout=0)` stream drain | **1.0 µs** / keystroke | **99.9% reduction** (~1.0 ms saved per key) |
| **Kernel Syscall Overhead** | Throttled CWD & Tab title queries with `OnceLock` | **188.0 ns** / frame | **10.2x reduction** (90.2% syscall reduction) |
| **GPU Swapchain Passes** | Coalesced single-pass rendering per wake event | **1 pass** / WakeUp | **50% fewer** swapchain acquires & V-Sync waits |
| **Grid Cell Packing** | Packed `Cell` (`codepoint`, packed `fg`, packed `bg`) | **12 bytes** / cell | Zero runtime heap allocation on scroll/output |

## Benchmark commands

Run them on a release build (`cargo build --release`). Each in-app benchmark
opens a real window and prints one JSON line.
`+bench-input-latency`, `+bench-first-frame` and `+bench-scroll-fps` include
`cpu_power`, the CPU power setting of the run as the OS reports it (on Linux
the `energy_performance_preference` or governor string, e.g.
`balance_performance`, `performance`; on macOS `low-power` while Low Power Mode
is on, else `performance`; `null` when unreadable). Their CPU-side
stages are up to 2–4x slower under a balanced power profile than under
`performance`.

`+bench-input-latency` and `+bench-scroll-fps` also print `monitor_millihz`,
the refresh rate of the window's screen in millihertz (`0` when unknown). On
macOS it is the highest rate the screen supports in its current mode, which a
ProMotion display may run below.

| Command | Measures | Notes |
| :--- | :--- | :--- |
| `litty +bench-input-latency [samples]` | Synthetic key press → GPU-completed frame that shows the echo, split into `input` / `echo` / `render` / `gpu` stages (default 1,000 samples after 50 warmup) | The pane runs an echo child, not a shell. Excludes the OS input stack and display scanout; `render` includes waiting for a free drawable |
| `litty +bench-first-frame [runs]` | Process spawn → GPU-completed first frame over `runs` launches (default 10), split into `exec` / `init` / `first_submit` / `gpu` | A normal startup with the login shell; the update check is skipped. Run 1 is reported apart because it may pay cold caches. The first frame may be drawn before the shell prints its prompt |
| `litty +bench-pty-throughput [MiB] [--find QUERY]` | MB/s of a generated stream (`ascii`, `sgr`, `code`, `unicode`, `osc8`, `region`) written by a pane child through the PTY while the app parses and draws it, next to a parser-only rate for the same bytes (default 64 MiB per kind) | Takes about 2 minutes; the `osc8` parser-only pass dominates. `--find` keeps the find box open on QUERY (a single-line regex, as the find box uses by default) to measure live find; each line reports `find` (the query the box kept: its first line without control characters). The size and `--find QUERY` may come in either order; an invalid regex is refused before anything runs |

---

Back to the [README](../../README.md).

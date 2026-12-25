# v0.16.1 Release Validation

Status: in preparation (2026-12-25).
Source: `ad9fc83` plus v0.16.1 version metadata and documentation only.

## Verification

macOS arm64 (Apple Silicon, macOS 27.3), 2026-12-25, on the v0.16.1 tree
(uncommitted version bump on `ad9fc83`, except the suite).

| Command | Result |
| --- | --- |
| `cargo check` | PASS |
| `cargo check --target x86_64-unknown-linux-gnu --all-targets` (rustup toolchain 1.100.1) | PASS |
| `cargo clippy --all-targets -- -D warnings` | PASS, zero warnings |
| `cargo test` outside the sandbox | PASS: 1631 unit + 1 + 41, 24 ignored |
| `git diff --check` | PASS |
| `scripts/pre-release-check.sh` (fresh `HOME`) | PASS, exit 0; the report records commit `6d6ef69`, the branch of #332, whose tree is that of `bc799ff` |

The suite ran before #333, which changes only the optimisation level of
`naga`. macOS release builds do not contain that crate.

### Pre-release suite figures (fresh `HOME`)

One run. The throughput and read figures come from the path the app runs since
#246, so they are not comparable with v0.16.0.

| Check | Result |
| --- | --- |
| RAM, 1 window / 1 tab | 74 MB footprint (budget 85 MB) |
| RAM, 1 window / 3 tabs | 75 MB (budget 95 MB) |
| RAM, 2 windows / 6 tabs | 75 MB (budget 145 MB) |
| RAM, after benchmark cleanup | 62 MB; retained delta -12 MB (budget 10 MB) |
| One idle window, CPU time | 0.000 s in the quietest 2 s slice (budget 0.002 s) |
| All windows closed, raw binary | 29 MB; 0.001 s of CPU time over 30 s (budgets 50 MB, 0.03 s) |
| PTY DSR roundtrip | Mean 0.008 ms, P99 0.015 ms |
| PTY shell spawn | 1.34 ms avg |
| 64 KB / 1 MB read | 0.18 ms / 1.12 ms |
| Kitty APC / Sixel 256 KB | 0.93 ms / 1.61 ms |
| 500 BiDi cluster rows | 0.04 ms (budget 0.2 ms) |
| 20k-line stress | 9,703,829 lines/s; worst chunk stall 0.47 ms; 0 stalls > 16 ms |
| FZF 10k search / regex 5k scan | 0.719 ms / 0.069 ms |
| Split stress, bracketed paste sanitization | PASS |

### Closed-window idle sample

Packaged app from `bundle_macos.sh --no-install` (no signing key used; the
local checksum file was left unsigned), launched directly with an empty
environment, a fresh `HOME` and `SHELL=/usr/bin/true`; the shell exited and
the window closed.

| Metric | Result |
| --- | --- |
| Idle RAM, all windows closed | `footprint` 27 and 23 MB about 85 s after launch, one app at a time; 21 MB in each of four apps run at once |
| Idle CPU | At most 0.01 s of CPU time over 35 s in both runs, one app at a time (`ps -o time` every 5 s from 50 s to 85 s) |

The released v0.16.0, run in alternation, gave 27 and 28 MB and no CPU time.

An earlier sample ran four apps at once and called `footprint` twice between
its two CPU readings. It showed 0.08 to 0.21 s of CPU time over 30 s. The runs
above, one app at a time and with `footprint` last, did not show it. Which of
the two caused it was not looked into, and v0.16.0 was not measured that way.

| Binary size | Bytes (budget 5,000,000) |
| --- | --- |
| macOS `litty-macos-aarch64` | 2,752,640; app binary 2,736,784 |
| Linux x86_64 | 4,901,376 with #333, 5,028,832 without it; built locally with the pinned zig 0.17.1 and cargo-zigbuild 0.24.1 but rustc 1.100.1 instead of 1.99.1 |

### Failures found and fixed on the way

- [CI run 51713399416](https://github.com/Matrix-I/litty-terminal/actions/runs/51713399416)
  on `main` at `352ee1a`: `vi_insert_mode_bash` failed on the macOS runner. The
  test's prompt held the machine's name, and a long one wraps the typed line.
  A test fault, fixed in #332, whose CI passed on macOS and Linux.
- The Linux binary was over its size budget, which the release workflow would
  have refused; fixed in #333.

### Independent review

No separate review of the release range; the
[backlog](../plans/2026-12-22-project-review-backlog.md) says which changes
were reviewed, most were not. #332 and #333 were not reviewed.

## Known limitations

- Linux: only CI ran it. Wayland, a real GPU, fractional scales and a custom
  shader with the smaller `naga` were not checked.
- fish and nushell are not installed on the machine of these runs, so their
  tests were skipped here.
- No manual macOS acceptance of this range: a real input method, key presses
  on foreign layouts and `yo` with a real provider were not checked on screen.
- Ignored tests were not enabled, except in CI on Linux.
- Startup and keystroke-to-frame times were not re-measured.

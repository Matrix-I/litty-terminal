# v0.15.2 Release Validation

Status: prepared 2026-12-19; not yet published.
Source: `8215a73` plus v0.15.2 version metadata and documentation only.
Release commit: `chore(release): prepare v0.15.2`.

## Verification

macOS arm64 (Apple Silicon, macOS 27.3), 2026-12-19, on the v0.15.2 tree
(uncommitted version bump on `8215a73`).

| Command | Result |
| --- | --- |
| `cargo check` | PASS |
| `cargo check --target x86_64-unknown-linux-gnu` (rustup toolchain 1.100.1) | PASS. The Homebrew `cargo` first on `PATH` has no Linux target and failed with "can't find crate for `std`"; not a code failure |
| `cargo clippy --all-targets -- -D warnings` | PASS, zero warnings |
| `cargo test` outside the sandbox | PASS: 1033 unit + 1 + 17, 17 ignored |
| `git diff --check` | PASS |
| `scripts/pre-release-check.sh` (fresh `HOME`) | PASS, exit 0; the report records commit `8215a73` |

### Pre-release suite figures (fresh `HOME`)

| Check | Result |
| --- | --- |
| RAM, 1 window / 1 tab | 76 MB footprint (budget 85 MB) |
| RAM, 1 window / 3 tabs | 83 MB (budget 95 MB) |
| RAM, 2 windows / 6 tabs | 108 MB (budget 145 MB) |
| RAM, after benchmark cleanup | 72 MB; retained delta -4 MB (budget 10 MB) |
| PTY DSR roundtrip | Mean 0.008 ms, P99 0.016 ms |
| PTY shell spawn | 2.35 ms avg |
| 1 MB read / Kitty APC / Sixel 256 KB | 5.9 ms / 0.60 ms / 1.31 ms |
| 20k-line stress | 666,413 lines/s; worst chunk stall 1.78 ms; 0 stalls > 16 ms |
| FZF 10k search / regex 5k scan | 0.718 ms / 0.062 ms |
| Split stress, bracketed paste sanitization | PASS |

Two later `--perf` reruns on the same tree: 531,151 and 578,764 lines/s. The
first rerun failed one budget, 500 BiDi cluster rows at 0.29 ms (budget
0.2 ms; 0.124 ms in the full run); the second passed at 0.10 ms. No BiDi code
changed since v0.15.1, so this is treated as machine noise. The 20k-line
throughput is about half of the v0.15.1 figure (1,305,114 lines/s, measured
that morning); v0.15.1 throughput was not re-measured on the machine today, so
the drop is not attributed to a change.

### Closed-window idle sample

Packaged app from `bundle_macos.sh --no-install` (no signing key used; the
local checksum file was left unsigned), launched directly with an empty
environment, a fresh `HOME` and `SHELL=/usr/bin/true`; the shell exited and
the window closed. Six runs.

| Metric | Result |
| --- | --- |
| Idle RAM, all windows closed | `footprint` 30, 21, 30 MB, then 30, 30, 30 MB, about 55 s after launch (peak 66 MB) |
| Idle CPU | No CPU time used over 30 s in any run (`ps -o time` unchanged between 55 s and 85 s) |
| Binary size | `litty-macos-aarch64` 2,454,576 bytes; app binary 2,440,448 bytes (< 5,000,000) |

The installed v0.15.1 app, sampled the same way on the same machine right
after, gave 21, 30, 30 MB. The rise from the 18 MB recorded for v0.15.1 is
therefore not caused by this release; the cause was not investigated. Both
stay under the 50 MB idle budget.

### Independent review

No separate review of the release range. Each `src` change was reviewed as a
whole branch before merge (see [the release record](../plans/0.15.2.md)). Gate
for this PATCH: only Critical findings block; none is open.

## Known limitations

- No Linux binary was built locally (`zig` and `cargo-zigbuild` are not
  installed), so its size is checked on the CI build. At v0.15.1 it was
  4,986,744 bytes, 13,256 bytes below the 5,000,000-byte budget; this release
  adds Linux code (split resize overlay), and the release workflow does not
  check the size.
- Linux: `shader.spv` was not regenerated for the full-width tab slots, so
  Linux tab pills are drawn one or two columns off (`ROADMAP.md`).
- Linux was not run manually; `scripts/linux/test.sh` was not run; Linux-only
  tests ran only in CI.
- No manual macOS acceptance was run for this release: the "Last login" line,
  `~/.hushlogin`, the size overlay and the tab/divider alignment were not
  checked on screen by the release run (their branches recorded their own QA).
- Ignored tests were not enabled.

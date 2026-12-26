# v0.16.2 Release Validation

Status: in preparation, not tagged.
Source: `5dd47f2` plus v0.16.2 version metadata, documentation and the binary
size budget of the release workflow.

## Verification

macOS arm64 (Apple Silicon, macOS 27.3), 2026-12-26.

| Command | Result |
| --- | --- |
| `scripts/pre-release-check.sh` (fresh `HOME`) | PASS, exit 0; `cargo test --release`: 1815 unit + 1 + 88, 26 ignored |
| `cargo clippy --all-targets -- -D warnings`, on the last commit of #355 | clean |
| `cargo check --target x86_64-unknown-linux-gnu` | clean |
| CI of #355 on Ubuntu and macOS | PASS |

### Pre-release suite figures (fresh `HOME`)

The last of three runs. The first passed too, but its log was lost. The second
failed three latency budgets by a small margin (1 MB read 5.21 ms of 5 ms, Kitty
image 3.01 ms of 3 ms, shell start 6.11 ms of 6 ms) while the machine played a
video and scanned its disk; right after it, ten runs each of v0.16.1 and v0.16.2
in alternation all passed, with the figures below.

| Check | Result |
| --- | --- |
| RAM, 1 window / 1 tab | 78 MB footprint (budget 85 MB) |
| RAM, 1 window / 3 tabs | 79 MB (budget 95 MB) |
| RAM, 2 windows / 6 tabs | 99 MB (budget 145 MB) |
| RAM, after benchmark cleanup | 62 MB; retained delta -16 MB (budget 10 MB) |
| One idle window, CPU time | 0.000 s in the quietest 2 s slice (budget 0.002 s) |
| All windows closed, raw binary | 35 MB; 0.001 s of CPU time over 30 s (budgets 50 MB, 0.03 s) |
| Split stress, bracketed paste sanitization | PASS |

### Speed against v0.16.1

Medians of ten runs each of the published v0.16.1 binary and this build, in
alternation.

| Check | v0.16.1 | v0.16.2 |
| --- | --- | --- |
| 20k-line stress | 6.29M lines/s | 6.56M lines/s |
| PTY DSR roundtrip, mean | 0.009 ms | 0.009 ms |
| 64 KB / 1 MB read | 0.163 ms / 1.05 ms | 0.161 ms / 1.05 ms |
| Kitty APC / Sixel 256 KB | 0.94 ms / 1.65 ms | 0.99 ms / 1.71 ms |
| Shell start | 1.61 ms | 1.59 ms |
| 500 BiDi cluster rows | 0.055 ms | 0.056 ms |

Images are read about 0.05 ms slower. The cause was not looked into; both stay
under a half of their budgets.

### Closed-window idle sample

Packaged app from `bundle_macos.sh --no-install` (no signing key used), launched
directly with an empty environment, a fresh `HOME` and `SHELL=/usr/bin/true`;
the shell exited and the window closed. Two runs, one app at a time.

| Metric | Result |
| --- | --- |
| Idle RAM, all windows closed | `footprint` 21 MB in both runs, 85 s after launch |
| Idle CPU | No CPU time over 35 s in both runs (`ps -o time` at 50 s and 85 s) |

macOS binary of this build: 2,901,872 bytes (budget 10,000,000).

## Known limitations

- The manual checks listed in the
  [fix plan](../plans/2026-12-25-v0.16.2-fixes.md#manual-checks-before-the-release-macos)
  are the maintainer's and were not done when this was written.
- No request went to a real AI provider.
- Linux: type check, and tests in CI; no window was opened on a Linux desktop.

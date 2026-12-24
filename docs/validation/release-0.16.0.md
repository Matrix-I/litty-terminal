# v0.16.0 Release Validation

Status: published as [v0.16.0](https://github.com/Matrix-I/litty-terminal/releases/tag/v0.16.0)
on 2026-12-24 (01:00:49 UTC).
Source: `e4382bc` plus v0.16.0 version metadata and documentation only.
Release commit: `617280d` (`chore(release): prepare v0.16.0`), pushed to `main`.

## Verification

macOS arm64 (Apple Silicon, macOS 27.3), 2026-12-23, on the v0.16.0 tree
(uncommitted version bump on `e4382bc`).

| Command | Result |
| --- | --- |
| `cargo check` | PASS |
| `cargo check --target x86_64-unknown-linux-gnu --all-targets` (rustup toolchain 1.100.1) | PASS |
| `cargo clippy --all-targets -- -D warnings` | PASS, zero warnings |
| `cargo test` outside the sandbox | PASS: 1276 unit + 1 + 17, 22 ignored |
| `git diff --check` | PASS |
| `scripts/pre-release-check.sh` (fresh `HOME`) | PASS, exit 0; the report records commit `e4382bc` |

### Pre-release suite figures (fresh `HOME`)

The RAM figures come from the fixed 100x30 window (1716 x 1036 px, scale 2)
that `+bench-ram` uses since #237, so they are not directly comparable with
earlier releases.

| Check | Result |
| --- | --- |
| RAM, 1 window / 1 tab | 78 MB footprint (budget 85 MB) |
| RAM, 1 window / 3 tabs | 79 MB (budget 95 MB) |
| RAM, 2 windows / 6 tabs | 98 MB (budget 145 MB) |
| RAM, after benchmark cleanup | 75 MB; retained delta -3 MB (budget 10 MB) |
| PTY DSR roundtrip | Mean 0.009 ms, P99 0.014 ms |
| PTY shell spawn | 1.52 ms avg |
| 1 MB read / Kitty APC / Sixel 256 KB | 6.0 ms / 0.59 ms / 1.33 ms |
| 500 BiDi cluster rows | 0.06 ms (budget 0.2 ms) |
| 20k-line stress | 991,762 lines/s; worst chunk stall 1.09 ms; 0 stalls > 16 ms |
| FZF 10k search / regex 5k scan | 0.722 ms / 0.063 ms |
| Split stress, bracketed paste sanitization | PASS |

Before #237 the suite failed its RAM budgets when run under a `HOME` whose
config sets a large window (95 / 96 MB), and once its BiDi budget (0.25 ms).
v0.15.2, built with the same toolchain and run in alternation, gave the same
RAM spread, so neither was a regression.

### Closed-window idle sample

Packaged app from `bundle_macos.sh --no-install` (no signing key used; the
local checksum file was left unsigned), launched directly with an empty
environment, a fresh `HOME` and `SHELL=/usr/bin/true`; the shell exited and
the window closed.

| Metric | Result |
| --- | --- |
| Idle RAM, all windows closed | `footprint` 30, 30, 30, 30 MB about 55 s after launch (peak 66 MB) |
| Idle CPU | At most 0.01 s of CPU time over 30 s in each of the four runs (`ps -o time` between 55 s and 85 s) |
| Binary size, macOS | `litty-macos-aarch64` 2,520,880 bytes; app binary 2,506,368 bytes (< 5,000,000) |
| Binary size, Linux x86_64 | 4,748,072 bytes (< 5,000,000), built locally with the pinned zig 0.17.1 and cargo-zigbuild 0.24.1 but rustc 1.100.1 instead of 1.99.1 |

In three more alternating runs, sampled 50 s after launch, the installed
v0.15.2 gave 30, 30, 30 MB and this build 30, 30, 21 MB. Both stay under the
50 MB idle budget.

### Linux tab strip after the shader rebuild

Debug build of this tree in an aarch64 container: X11 under Xvfb with openbox
and lavapipe, measured on screenshots (cells 8 px wide), 2026-12-24.

| Scene | Result |
| --- | --- |
| Two tabs and a 50/50 vertical split, 80 and 101 columns | PASS: each pill covers its slot and holds its title; the tab boundary is within 1 px of the divider |
| Ten tabs at 80 columns | PASS: every pill is under its own title, none blank |

### Independent review

No separate review of the release range. Most `src` changes were reviewed
before or after their merge (see [the release record](../plans/0.16.0.md) and
the [backlog](../plans/2026-12-22-project-review-backlog.md)). #234 was
reviewed on 2026-12-23, after its merge: no release blocker. The size budget
(#236), the benchmark window (#237) and links across rows (#238) had no
independent review; the maintainer tried a build of #238.

## Known limitations

- Linux: apart from the tab strip above, only CI ran it. Wayland, a real GPU
  and fractional scales were not checked.
- No manual macOS acceptance beyond #238: a real input method at the cursor
  (#203), the look of a custom shader in a window (#233), real key presses on
  foreign layouts (#200) and `toggle_fullscreen` (#211) were not checked on
  screen.
- Ignored tests were not enabled, except in CI on Linux.
- Startup and keystroke-to-frame times were not re-measured.

## Final CI and published-release verification

[CI run 51389556399](https://github.com/Matrix-I/litty-terminal/actions/runs/51389556399)
on `main` at `617280d`: Ubuntu passed. The macOS job was cancelled after 15
minutes because no hosted runner took it, so the tag was pushed without a
macOS result from this run (agreed with the maintainer beforehand).

[Release workflow 51393045599](https://github.com/Matrix-I/litty-terminal/actions/runs/51393045599)
completed at tag `v0.16.0` on its ninth attempt: version check, macOS aarch64
(1276 + 1 + 17 tests passed on the runner), Linux x86_64, Debian and Fedora
packages, signing and draft creation. The earlier attempts failed on the
download of zig from `ziglang.org`, which was very slow, and four of them also
for want of a macOS runner; no test or build step failed.

Checked on macOS arm64 after downloading every asset of the draft:

- All eight assets present; all six SHA-256 hashes verify; the manifest has
  exactly one `# litty-release: v0.16.0` marker.
- The minisign signature verifies against `resources/minisign.pub`.
- The macOS and Linux binaries contain version 0.16.0 and the pinned public
  key; the app ZIP's `CFBundleShortVersionString` is 0.16.0; the downloaded
  `litty-macos-aarch64` prints `litty 0.16.0`.
- CI binaries: macOS 2,504,368 bytes; Linux x86_64 4,750,224 bytes, 249,776
  below the 5,000,000-byte budget. The newest glibc symbol the Linux binary
  names is 2.34.

After publication: the draft's generated notes were replaced with the prepared
release notes; the release is the repository's latest, not a prerelease; and
`+check-update` from installed v0.15.2 offers v0.16.0.

Not checked: `litty +update` from v0.15.2, and installing the `.dmg`, `.deb`
or `.rpm` from the release.

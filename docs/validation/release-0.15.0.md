# v0.15.0 Release Validation

Status: published as [v0.15.0](https://github.com/Matrix-I/litty-terminal/releases/tag/v0.15.0)
on 2026-12-13 (02:40:10 UTC).
Source: `42eff43` plus v0.15.0 version metadata and documentation only.
Release commit: `7b50c0c` (`chore(release): prepare v0.15.0 (#161)`).

## Verification

macOS arm64 (Apple Silicon, macOS 27.2.1), 2026-12-13, on the v0.15.0 tree.

| Command | Result |
| --- | --- |
| `cargo clippy --all-targets -- -D warnings` | PASS |
| `cargo test` outside the sandbox | PASS: 942 unit + 1 + 17, 16 ignored |
| `git diff --check` | PASS |
| `scripts/pre-release-check.sh` (fresh `HOME`) | PASS, exit 0 |
| `cargo check --target x86_64-unknown-linux-gnu` | NOT RUN locally (target not installed); CI on `main` at `42eff43` passed ([run 49005407756](https://github.com/Matrix-I/litty-terminal/actions/runs/49005407756)) |

### Pre-release suite figures (fresh `HOME`)

| Check | Result |
| --- | --- |
| RAM, 1 window / 1 tab | 85 MB footprint (budget 85 MB) |
| RAM, 1 window / 3 tabs | 85 MB (budget 95 MB) |
| RAM, 2 windows / 6 tabs | 110 MB (budget 145 MB) |
| RAM, after benchmark cleanup | 80 MB; no retained growth |
| PTY DSR roundtrip | Mean 0.010 ms, P99 0.016 ms |
| PTY shell spawn | 1.82 ms avg |
| 1 MB read / Kitty APC / Sixel 256 KB | 5.7 ms / 0.57 ms / 1.37 ms |
| 20k-line stress | 1,128,207 lines/s; worst chunk stall 0.99 ms |
| FZF 10k search / regex 5k scan | 0.67 ms / 0.061 ms |
| Split stress, bracketed paste sanitization | PASS |

### RAM budget margin

The 1 window / 1 tab figure varies between about 76 and 87 MB from run to run
against a budget of 85 MB. Five alternating `+bench-ram` runs with a fresh
`HOME` on 2026-12-13, in MB (1w/1t, 1w/3t, 2w/6t, after cleanup):

| Run | v0.15.0 (bundled) | v0.14.1 (installed) |
| --- | --- | --- |
| 1 | 87, 87, 117, 88 | 78, 87, 117, 88 |
| 2 | 77, 87, 117, 87 | 86, 87, 117, 87 |
| 3 | 77, 87, 117, 87 | 77, 87, 117, 89 |
| 4 | 78, 79, 54, 60 (outlier, cause unknown) | 85, 86, 110, 83 |
| 5 | 76, 86, 111, 83 | 76, 86, 111, 83 |

Both versions exceed the 1w/1t budget in some runs, so this is not treated as a
regression; a suite pass on this figure is not guaranteed on a rerun.

Under the maintainer's own `HOME` the suite failed its RAM budgets at
`42eff43` (92 / 107 / 154 MB). Three alternating runs there gave 92 / 107 / 156
MB for that build and 90 / 104 / 150 MB for installed v0.14.1. The cause has
not been isolated.

### Closed-window idle sample

Packaged app from `bundle_macos.sh --no-install`, empty environment with a
fresh `HOME` and `SHELL=/usr/bin/true`; the shell exited and the window closed.
Three runs.

| Metric | Result |
| --- | --- |
| Idle RAM, all windows closed | `footprint` 19, 18, 18 MB, about 55 s after launch |
| Idle CPU | No CPU time used over 30 s in any run (`ps -o time`) |
| Binary size | `litty-macos-aarch64` 2,421,408 bytes; app binary 2,407,472 bytes (< 5,000,000) |

### Manual acceptance

Run by the maintainer on macOS at `21d818d`: opening and closing three windows
and quitting, `Cmd+V` into the find and history bars, history bar arrow chords,
modified F1/F2/F4 and `Cmd++`, `paste-confirm` with both values, find on a large
scrollback, and typing in one split while another floods output.

The config-sized window bug found there (100x30 opened with 105 columns, also
present in v0.14.1) was fixed in #160 and verified before merge.

## Known limitations

- Linux was not run manually; `scripts/linux/test.sh` was not run. No Linux
  binary was built locally, so its size is checked on the CI build.
- On macOS, idle CPU of a focused window, the bash 3.2 title on screen, the
  `-e` exit status on app quit and a move to a display with another scale were
  not checked. `Cmd+T` / `Cmd+N` were not checked against the #160 fix by real
  keystrokes.
- On macOS an exiting `-e` program leaves the app running with no window.
- Ignored tests were not enabled.
- The older-build update flow (`+check-update` / `+update` from v0.14.1) was not
  exercised.

## Final CI and published-release verification

[Release workflow 49056540921](https://github.com/Matrix-I/litty-terminal/actions/runs/49056540921)
completed successfully at tag `v0.15.0`: version check, macOS aarch64, Linux
x86_64, Debian and Fedora packages, signing (`minisign -V` passed) and draft
creation. CI on `main` at the same commit passed before the tag was pushed.

Checked on macOS arm64 after downloading every asset of the draft:

- All eight assets present; all six SHA-256 hashes verify; the manifest has
  exactly one `# litty-release: v0.15.0` marker.
- The macOS and Linux binaries contain version 0.15.0 and the pinned public
  key; the app ZIP's `CFBundleShortVersionString` is 0.15.0.
- CI binaries: macOS 2,421,376 bytes; Linux x86_64 4,946,056 bytes (54 KB below
  the 5,000,000-byte budget).

After publication: the release is the repository's latest, the downloaded
`litty-macos-aarch64` matches the manifest and prints `litty 0.15.0`, and
`+check-update` from installed v0.14.1 offers v0.15.0.

Not checked: the minisign signature locally (`minisign` not installed; CI
verified it), `litty +update` from v0.14.1, and installing the `.dmg`, `.deb`
or `.rpm` from the release.

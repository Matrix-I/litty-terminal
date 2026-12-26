# v0.17.0 Release Validation

Status: released, tagged `v0.17.0` at `2ef8a24`.
Source: `b95e954` plus v0.17.0 version metadata and documentation.

## Verification

macOS arm64 (Apple Silicon, macOS 27.3), 2026-12-26.

| Command | Result |
| --- | --- |
| `scripts/pre-release-check.sh` (fresh `HOME`, first run) | PASS, exit 0; `cargo test --release`: 1927 unit + 1 + 5 + 91, 28 ignored |
| `cargo test --release --test shader_translator -- --include-ignored` | PASS, 6 of 6; one opens the app and loads a shader |
| `cargo clippy --all-targets -- -D warnings` | clean |
| `cargo check --all-targets --target x86_64-unknown-linux-gnu` | clean |
| CI on `main` at `b95e954`, Ubuntu and macOS | PASS |
| `scripts/linux/test.sh` (Podman, Debian 13, arm64) | two tests fail in this container (root, no UTF-8 locale); no regression, see below |

The checks ran on `0e8bd9b`. The release commit differs from it only in this
report, the performance document and the README badges.

### Pre-release suite figures (fresh `HOME`)

| Check | Result |
| --- | --- |
| RAM, 1 window / 1 tab | 75 MB footprint (budget 85 MB) |
| RAM, 1 window / 3 tabs | 76 MB (budget 95 MB) |
| RAM, 2 windows / 6 tabs | 90 MB (budget 145 MB) |
| RAM, after benchmark cleanup | 67 MB; retained delta -8 MB (budget 10 MB) |
| One idle window, CPU time | 0.000 s in the quietest 2 s slice (budget 0.002 s) |
| All windows closed, raw binary | 27 MB; 0.001 s of CPU time over 30 s (budgets 50 MB, 0.03 s) |
| Split stress, bracketed paste sanitization | PASS |

### Linux container

`scripts/linux/test.sh` stopped at
`the_history_gets_what_was_entered_in_real_shells`: 2076 passed, 1 failed. The
container sets no `LANG`, and there Bash 5.2 leads Litty to leave a long line, in
which the cursor was moved, out of the list of entered commands. The line runs, and
nothing wrong is listed. The test fails 5 of 5 times without `LANG` and passes 5 of 5
with `LANG=C.UTF-8`, in v0.16.2 and v0.17.0 alike, so it is not a regression.

The steps after it were run by hand in the same container: the X11 smoke test and
both Wayland smoke tests pass, and so does the `xdg-open` one.

Of the other test targets one test fails there:
`a_widget_that_shortens_the_entered_prompt_is_marked_zsh` looks for the prompt `%`,
and zsh shows `#` to root, as which the container runs. As an ordinary user in the
same container all 91 tests of that target pass, three times of three. CI does not
run as root and passes both tests.

### Speed against v0.16.2

Medians of the published v0.16.2 binary and this build, in alternation: 60 runs
each for the first row, ten each for the others.

| Check | v0.16.2 | v0.17.0 |
| --- | --- | --- |
| 20k-line stress | 6.49M lines/s | 6.47M lines/s |
| PTY DSR roundtrip, mean | 0.008 ms | 0.008 ms |
| 64 KB / 1 MB read | 0.167 ms / 1.09 ms | 0.168 ms / 1.07 ms |
| Kitty APC / Sixel 256 KB | 1.00 ms / 1.77 ms | 1.00 ms / 1.72 ms |
| Shell start | 1.69 ms | 1.66 ms |
| 500 BiDi cluster rows | 0.056 ms | 0.055 ms |

No difference beyond the spread of the runs.

### Closed-window idle sample

Packaged app from `bundle_macos.sh --no-install` (no signing key used), launched
directly with an empty environment, a fresh `HOME` and `SHELL=/usr/bin/true`;
the shell exited and the window closed. Two runs, one app at a time.

| Metric | Result |
| --- | --- |
| Idle RAM, all windows closed | `footprint` 23 MB and 24 MB, 85 s after launch (v0.16.2: 21 MB; the cause was not looked into) |
| Idle CPU | No CPU time over 35 s in both runs (`ps -o time` at 50 s and 85 s) |

macOS binary of this build: 3,684,368 bytes (budget 10,000,000). It was 2,901,872
in v0.16.2; the shader translator `naga` is now part of the macOS build too.

## Known limitations

- The manual checks listed in the
  [v0.16.2 fix plan](../plans/2026-12-25-v0.16.2-fixes.md#manual-checks-before-the-release-macos)
  are the maintainer's and were not done when this was written. The same goes for a
  delete key held in the history popup and the shader errors in a real window.
- No request went to a real AI provider.
- Linux: windows were opened only in the container, with software rendering, not on a
  desktop.
- History deletions were tried against real zsh 5.9 and Bash 3.2, not against fish,
  Bash 4 or 5, or a network file system.
- Open Minor findings: [release record](../plans/0.17.0.md#open-after-review).

## Final CI and published-release verification

[CI run 51965330236](https://github.com/Matrix-I/litty-terminal/actions/runs/51965330236)
on `main` at `2ef8a24`: Ubuntu and macOS passed.

[Release workflow 51965946181](https://github.com/Matrix-I/litty-terminal/actions/runs/51965946181)
completed at tag `v0.17.0`: version check, macOS aarch64 (1927 + 1 + 5 + 91 tests
passed on the runner, 28 ignored), Linux x86_64, Debian and Fedora packages, signing
and draft creation.

Checked on macOS arm64 after downloading every asset of the draft:

- All eight assets present; all six SHA-256 hashes verify; the manifest has
  exactly one `# litty-release: v0.17.0` marker.
- The minisign signature verifies against `resources/minisign.pub`.
- The macOS and Linux binaries contain version 0.17.0 and the pinned public
  key; the app ZIP's `CFBundleShortVersionString` is 0.17.0, its signature is
  valid, and its executable has the build UUID of `litty-macos-aarch64`, which
  prints `litty 0.17.0`. The disk image's checksum is valid.
- CI binaries: macOS 3,651,312 bytes; Linux x86_64 5,265,168 bytes (budget
  10,000,000).

After publication: the draft's generated notes had been replaced with the
written release notes; the release is the repository's latest, not a
prerelease; the manifest, its signature and the app ZIP were downloaded again
and verify.

Not checked: the update check and `litty +update` from an older installed
version, and installing the `.dmg`, `.deb` or `.rpm` from the release.

# v0.15.1 Release Validation

Status: published as [v0.15.1](https://github.com/Matrix-I/litty-terminal/releases/tag/v0.15.1)
on 2026-12-19 (02:28:07 UTC).
Source: `938b8ad` plus v0.15.1 version metadata and documentation only
(`938b8ad` adds a plan document to `3f3de98`; the two have the same `src`).
Release commit: `a96a816` (`chore(release): prepare v0.15.1`), pushed to `main`.

## Verification

macOS arm64 (Apple Silicon, macOS 27.3), 2026-12-19, on the v0.15.1 tree
(uncommitted version bump on `938b8ad`).

| Command | Result |
| --- | --- |
| `cargo check` | PASS |
| `cargo check --target x86_64-unknown-linux-gnu` (toolchain 1.100.1) | PASS |
| `cargo clippy --all-targets -- -D warnings` | PASS, zero warnings |
| `cargo test` outside the sandbox | PASS: 995 unit + 1 + 17, 16 ignored |
| `git diff --check` | PASS |
| `scripts/pre-release-check.sh` (fresh `HOME`) | PASS, exit 0; the report records commit `938b8ad` |

### Pre-release suite figures (fresh `HOME`)

| Check | Result |
| --- | --- |
| RAM, 1 window / 1 tab | 75 MB footprint (budget 85 MB) |
| RAM, 1 window / 3 tabs | 85 MB (budget 95 MB) |
| RAM, 2 windows / 6 tabs | 110 MB (budget 145 MB) |
| RAM, after benchmark cleanup | 82 MB; retained delta +7 MB (budget 10 MB) |
| PTY DSR roundtrip | Mean 0.009 ms, P99 0.017 ms |
| PTY shell spawn | 1.43 ms avg |
| 1 MB read / Kitty APC / Sixel 256 KB | 5.8 ms / 0.57 ms / 1.40 ms |
| 20k-line stress | 1,305,114 lines/s; worst chunk stall 0.62 ms; 0 stalls > 16 ms |
| FZF 10k search / regex 5k scan | 0.661 ms / 0.060 ms |
| Split stress, bracketed paste sanitization | PASS |

One suite run. The 1 window / 1 tab figure varied between about 76 and 87 MB
across runs at v0.15.0 (see [release-0.15.0](./release-0.15.0.md)), so a pass
on this figure is not guaranteed on a rerun.

### Closed-window idle sample

Packaged app from `bundle_macos.sh --no-install` (no signing key used; the
local checksum file was left unsigned), launched directly with an empty
environment, a fresh `HOME` and `SHELL=/usr/bin/true`; the shell exited and
the window closed. Three runs.

| Metric | Result |
| --- | --- |
| Idle RAM, all windows closed | `footprint` 18, 18, 18 MB, about 55 s after launch (peak 50 MB) |
| Idle CPU | No CPU time used over 30 s in any run (`ps -o time`: 0:00.12, 0:00.10, 0:00.08, each unchanged) |
| Binary size | `litty-macos-aarch64` 2,437,904 bytes; app binary 2,423,872 bytes (< 5,000,000) |

### Independent review

The fixes were reviewed on 2026-12-19 as `8f1c4b9..938b8ad` by seven
independent reviewers (general reviews of the render, terminal, app/macOS and
Linux slices; security lenses on terminal and app/macOS; a concurrency lens on
render). No Critical finding. One Important finding stays open, Linux only:
the regression test of the given-up Vulkan frame never runs in CI. The open
items are listed in [the release record](../plans/0.15.1.md).

## Known limitations

- No Linux binary was built locally (`zig` and `cargo-zigbuild` are not
  installed), so its size is checked on the CI build. At v0.15.0 it was
  4,946,056 bytes, 54 KB below the 5,000,000-byte budget; the release workflow
  does not check the size.
- Linux was not run manually; `scripts/linux/test.sh` was not run; Linux-only
  tests ran only in CI.
- No manual macOS acceptance was run for this release: the Dock bounce,
  title-bar zoom and header double-click on a Litty window and on a system
  dialog, the paste confirmation dialog, and the one-frame blank emoji were
  not checked on screen.
- The closed-window idle sample never shows fallback fonts, so it does not
  measure the fallback-font cache kept after the last window closes.
- Ignored tests were not enabled.
- `litty +update` from v0.15.0 was not run; only `+check-update` was (below).

## Final CI and published-release verification

[CI run 50430723341](https://github.com/Matrix-I/litty-terminal/actions/runs/50430723341)
on `main` at `a96a816` passed (macOS and Ubuntu) before the tag was pushed.
[Release workflow 50431080521](https://github.com/Matrix-I/litty-terminal/actions/runs/50431080521)
completed successfully at tag `v0.15.1`: version check, macOS aarch64, Linux
x86_64, Debian and Fedora packages, signing and draft creation.

Checked on macOS arm64 after downloading every asset of the draft:

- All eight assets present; all six SHA-256 hashes verify; the manifest has
  exactly one `# litty-release: v0.15.1` marker.
- The minisign signature verifies against `resources/minisign.pub`.
- The macOS and Linux binaries contain version 0.15.1 and the pinned public
  key; the app ZIP's `CFBundleShortVersionString` is 0.15.1; the downloaded
  `litty-macos-aarch64` prints `litty 0.15.1`.
- CI binaries: macOS 2,421,408 bytes; Linux x86_64 4,986,744 bytes, 13,256
  bytes below the 5,000,000-byte budget (54 KB at v0.15.0).

After publication: the draft's generated notes were replaced with the prepared
release notes; the release is the repository's latest, not a prerelease; and
`+check-update` from installed v0.15.0 offers v0.15.1.

Not checked: `litty +update` from v0.15.0, and installing the `.dmg`, `.deb`
or `.rpm` from the release.

# Auto-Update & CLI Commands

Litty includes a built-in, zero-dependency self-updater that checks for releases on GitHub, validates SHA-256 checksums from `SHA256SUMS.txt`, and updates `Litty.app` (with ad-hoc codesigning) or standalone binaries.

- **macOS Menu Bar**: Choose **Litty ▸ Check for Updates…** to check and install updates interactively with native Cocoa alerts.
- **CLI Commands**:
  - `litty +check-update` (or `--check-update`): Check if a new version is available without installing.
  - `litty +update` (or `--update`): Download and install the newest release directly in your terminal (use `--force` to reinstall current version).
  - `litty --version` (or `-V`, `+version`): Print the version and exit.
  - `litty --help` (or `-h`, `+help`): Print the list of commands and exit.
  - `litty +list-themes` (or `--list-themes`): Print the names of the bundled themes, one per line.
  - `litty +bench-*` (or `--bench-*`): Developer benchmarks (see [Benchmarks](#benchmarks)).
  - `litty -e PROGRAM [ARGS...]`: Open a window whose first pane runs PROGRAM instead of your shell (see [Run a program](#run-a-program--e)).
  - Any other argument is an error: Litty prints `litty: unknown option '<arg>'` and exits with status 2 instead of opening a window.
- **Install folder must be writable**: if Litty's install folder is not writable by you (for example a `.deb` / `.rpm` install in `/usr/bin`), `litty +update` refuses before downloading (a system package install under `/usr` is pointed to its package manager; other folders are told to update manually), and `auto-update = download` only notifies. A binary under `/usr` outside `/usr/local` is refused the same way even when the folder is writable (for example `sudo litty +update`), so the updater never overwrites a file the package manager owns.
- **Homebrew, Nix and MacPorts installs update through their own tool**: a Litty inside a `Cellar` or `Caskroom` folder, `/nix/store` or (on macOS) `/opt/local` or `/Applications/MacPorts`, or started through a link into one (such as Homebrew's `bin/litty`), is refused even when the folder is writable, with the command to use instead. This is decided by path only: a Homebrew cask moves the app to `/Applications`, where Litty cannot tell and updates itself.
- **Update dialog**: when this copy cannot update itself (any case above, or a dev build), the **Update Available** dialog says why and offers only **View Release** and **Cancel**. `litty +check-update` and the `auto-update = check` notification then say how to update it instead.
- **Progress window**: while Litty checks for or installs an update from the app, a small window says so (on Linux through `zenity`; without it, a desktop notification). Closing it does not stop the update. While an install runs, **Check for Updates…** only says that one is in progress.
- **Background checks** (at most once a day, at startup): `auto-update = check` notifies when a release is out; `auto-update = download` also downloads and verifies it, and the next **Check for Updates…** / `litty +update` installs that copy without downloading again. A finished or failed install removes the download. Nothing is installed without asking.
- **Channels**: `stable` follows the latest release; `tip` also considers prereleases and picks the highest version (`-rc.1` < `-rc.2` < the release). The app and `litty +check-update` / `litty +update` follow the same `auto-update-channel`.
- **Architecture-safe**: the updater picks the asset for this machine's CPU (`litty-macos-<arch>`, `Litty-macos-<arch>.zip`, `litty-linux-<arch>`, with `<arch>` = `aarch64` or `x86_64`; the unsuffixed names of older releases count as arm64 on macOS and x86_64 on Linux) and refuses a binary whose Mach-O / ELF header is built for another CPU.
- **Version-bound signatures**: the signed `SHA256SUMS.txt` must contain exactly one `# litty-release: <tag>` line matching the requested GitHub tag, including prerelease suffixes. Older manifests without this marker are rejected; use a manual install for those releases.
- **Atomic macOS app updates**: the updater extracts and signs a complete bundle in a private directory beside the installed app, then swaps both directories atomically. Staging, signing or swap failures leave the installed bundle intact. A filesystem without atomic swap support returns an error. If Litty quits during an update, the next update removes the private directory (`.litty-update-<pid>-<n>`) it left.
- Only one update runs at a time (a lock in `~/.cache/litty/updates`, shared with `litty +update`), and every network request has connect and transfer timeouts.

## GitHub token (optional)

The update client reads `GITHUB_TOKEN`, or `GH_TOKEN` if `GITHUB_TOKEN` is unset. If the chosen variable is empty, no token is sent (an empty `GITHUB_TOKEN` does not fall through to `GH_TOKEN`; a `GITHUB_TOKEN` that is not valid UTF-8 counts as unset, so `GH_TOKEN` is used). A token is sent as an authorization header on GitHub API release requests, so they are not limited to the anonymous rate limit.

The token is optional. If the API request fails for any reason, with or without a token (for example a 403 rate limit), the updater falls back to the web redirect, which only knows the latest stable release. On the `tip` channel (`auto-update-channel = tip`), a rate-limited updater without a token may therefore miss prereleases.

## Shell

New panes run `$SHELL` when it is an absolute path to an executable file. If
it is set but unusable, Litty falls back to your login shell from the passwd
database, then `/bin/bash` (`/bin/zsh` on macOS), then `/bin/sh`, and prints
one warning (`litty: SHELL=<value> cannot be executed; starting <shell>`) on
stderr. Account-lock shells (`nologin`, `false`) are never started, whether
`$SHELL` or passwd names them; a locked `$SHELL` is reported as
`litty: SHELL=<value> locks the account; starting <shell>`. Control
characters in the value are escaped in either warning. A `$SHELL` that
passes the executable check but still fails to start (for example a
script without a `#!` line) is reported the same way, with the reason,
and the next shell is started. The fallback shell also gets the
corrected `SHELL` value (except a shell started through `login` on macOS, see below). An unset or empty
`$SHELL` uses `/bin/bash` (`/bin/zsh` on macOS) without a warning; if that is
missing too, your login shell from the passwd database, then `/bin/sh`.
History search and the `yo` assistant follow the shell that was started, not
the unusable `$SHELL`.

On macOS, a new pane starts a shell binary built for this Mac through `login(1)`
(`/usr/bin/login -flp`), as Terminal.app and Ghostty do, so it prints
`Last login: …` and appears in `who` / `last`. Create `~/.hushlogin` to
hide the line. `login` sets `HOME`, `SHELL`, `USER` and `LOGNAME` from the
passwd database, so such a shell sees your passwd `SHELL`, and the short
`bash -c` that starts it reads `$BASH_ENV` if you export one. A shell
script set as `$SHELL`, and programs run with `litty -e`, start directly.
A shell binary without a slice for this Mac's CPU, or on a volume mounted
`noexec`, also starts directly, so the usual fallback still applies.

## Run a program (`-e`)

`litty -e PROGRAM [ARGS...]` opens a window whose first pane runs PROGRAM
with ARGS instead of your shell. Desktop launchers use it to open terminal
apps (`Terminal=true` entries). Everything after `-e` is passed to PROGRAM as
it is, without a shell: write `litty -e sh -c 'make; read'` for pipes,
variables or several commands. A bare PROGRAM name is looked up in `PATH`; a
name with a `/` is relative to the directory Litty was started in, where the
program also runs. It gets no shell integration.

When PROGRAM exits, its pane closes; once the window has no panes left it
closes, and when it was the last window Litty exits (on macOS too, where an
app started without `-e` stays in the Dock). New tabs and splits start your
shell. Closing the pane while the program runs asks first, as for a running
program in a shell (`confirm-close-surface`).

Litty exits with the status of the `-e` program, like a shell's `$?`: its
exit code, or 128 plus the signal number when a signal killed it. It exits
with 0 only when you ended the program yourself (closed its pane or window,
or quit Litty first). A program that lets go of the terminal (redirects or
closes every descriptor on it) but keeps running is killed after a 2 s
grace, and Litty exits with 137. With other windows open, the recorded
status is used when Litty finally quits. Arguments and the launch directory
may be any bytes, not only valid UTF-8.

If PROGRAM cannot be found or is not executable, Litty prints
`litty: cannot run '<PROGRAM>': not found, or not an executable file` and
exits with status 127 without opening a window. If the directory Litty was
started in no longer exists, Litty prints
`litty: cannot run '<PROGRAM>': the launch directory is gone: <error>` and
exits with status 1 without opening a window, rather than running PROGRAM
somewhere else. An executable file without a `#!` line is run through
`/bin/sh`, as `execvp` does in other terminals; a file for another
architecture is also handed to `/bin/sh`, which then fails inside the pane.
A file that cannot run at all (for example, a `#!` line naming a missing
interpreter) makes Litty print `litty: cannot run the -e program: <error>`
and exit with status 126. `-e` with nothing after it exits with status 2.
`-e` is only recognised as the first argument and always starts a new
process (`+reuse` does not take it).

## Benchmarks

These are for development; run them on a release build. See
[benchmark commands](../development/performance.md#benchmark-commands).

| Command | What it runs |
| :--- | :--- |
| `+bench-ram` | Idle memory with windows and tabs, and idle CPU time with one window and with none; ends with every window closed |
| `+bench-all` | The latency, render and feature benchmarks, then `+bench-ram` |
| `+bench-perf` | The latency, render and feature benchmarks |
| `+bench-stress [LINES]` | Render stress benchmark |
| `+bench-features` | Critical features benchmark |
| `+bench-dsr [N]` | Device status report round trips |
| `+bench-input-latency [N]` | Keystroke to GPU-completed frame |
| `+bench-first-frame [N]` | Launch to first GPU-completed frame |
| `+bench-pty-throughput [MIB] [--find QUERY]` | Bytes per second through PTY, parser and drawing |
| `+bench-scroll-fps` | Scrolling frame rate in a window |

## Reuse an existing process

Run `litty +reuse` (or `litty --reuse`) to open a new window in the most
recently started eligible Litty process, with the shell in your current working
directory. With no eligible instance, Litty starts a new process at that
directory. An ordinary `litty` launch remains independent; benchmarks and
update/theme utility commands do not join the reuse service.

If a request is rejected or its acknowledgement times out, the command exits
with an error. It does not automatically open another window, because the
original request may already have succeeded. Window activation follows the
desktop's focus policy. On Linux the registry lives in
`$XDG_RUNTIME_DIR/litty-a1` (or `/tmp/litty-a1-<uid>` without a runtime
directory), and on Wayland the command passes its launcher's activation token
to the running process so the compositor can focus the new window. Existing
processes must be running a build that supports reuse.

Notification clicks route to their originating process, not the newest one
selected by `+reuse`; see [desktop notifications](notifications.md).

---

Back to the [README](../../README.md).

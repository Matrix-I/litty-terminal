# Installation

## macOS (Pre-built DMG / App, Apple Silicon only)

The download is built for Macs with Apple Silicon and does not run on Intel
Macs. **Apple menu ▸ About This Mac** shows the chip.

1. Download **`Litty.dmg`** from the [Latest Release](https://github.com/Matrix-I/litty-terminal/releases/latest).
2. Open `Litty.dmg` and drag `Litty.app` into your `/Applications` folder.
3. **macOS Gatekeeper Notice**: Because Litty is not yet notarized with an Apple Developer Certificate, macOS will mark downloaded apps with a quarantine attribute. Run the following command in Terminal to allow it to open:

```bash
xattr -dr com.apple.quarantine /Applications/Litty.app
```

Now you can launch Litty from Spotlight, Launchpad, or the Applications folder!

## Debian / Ubuntu (.deb, amd64)

Download **`litty_<version>_amd64.deb`** from the [latest release](https://github.com/Matrix-I/litty-terminal/releases/latest), then install it from the download directory by its file name, for example:

```bash
sudo apt install ./litty_0.14.1_amd64.deb
```

Use the exact name: a wildcard such as `./litty_*_amd64.deb` also matches older downloads in the same directory.

Open your applications menu and search for **Litty Terminal**. The package installs
`/usr/bin/litty`, the launcher, and the Litty icon. You can pin it to your dock or
taskbar using your desktop's favorites/pin option. Requires x86_64, glibc 2.34+
(Debian 12 or newer), and a working Vulkan driver. APT also installs the
recommended `zenity`, which shows Litty's confirmation dialogs (multi-line
paste, closing a running program). Without it, a multi-line paste is cancelled and closing a running program goes ahead without asking; Litty says why once for each. `paste-confirm = false` pastes without asking; `confirm-close-surface = false` closes without asking.

If you previously created `~/.local/share/applications/litty.desktop` manually,
remove that old shortcut so it does not override the packaged launcher. A previous
`/usr/local/bin/litty` may also take precedence when running `litty` from a shell;
the packaged menu launcher always uses `/usr/bin/litty`.

Install future `.deb` updates with `sudo apt install ./<new-package>.deb`.
The built-in updater cannot replace the root-owned binary as an ordinary user;
do not run Litty as root to update. Uninstall with `sudo apt remove litty`.

## Fedora (.rpm, x86_64)

Download **`litty-<version>-1.x86_64.rpm`** from the [latest release](https://github.com/Matrix-I/litty-terminal/releases/latest), then install it from the download directory by its file name, for example:

```bash
sudo dnf install ./litty-0.14.1-1.x86_64.rpm
```

Use the exact name: a wildcard such as `./litty-*.x86_64.rpm` also matches older downloads in the same directory.

Open the applications menu and search for **Litty Terminal**. The RPM includes
`/usr/bin/litty`, the same launcher and icon as the Debian package, and requires
a working Vulkan driver and glibc 2.34+. DNF also installs the recommended
`zenity` for the confirmation dialogs. Use DNF to install future RPM updates;
the built-in updater cannot replace the root-owned executable as an ordinary
user. Uninstall with `sudo dnf remove litty`.

If you previously created `~/.local/share/applications/litty.desktop`, remove
that manual shortcut so it does not override the packaged launcher. A previous
`/usr/local/bin/litty` may take precedence in a shell; the packaged menu entry
explicitly launches `/usr/bin/litty`.

The RPM itself is not RPM-signed. Verify the download with the release's
`SHA256SUMS.txt` and its Minisign signature. Other RPM distributions are not
validated by the Fedora installation check.

## Other Linux distributions (Pre-built Binary)

1. Download **`litty-linux-x86_64`** from the [Latest Release](https://github.com/Matrix-I/litty-terminal/releases/latest).
2. Make it executable and place it in your `$PATH`:

```bash
chmod +x litty-linux-x86_64
sudo mv litty-linux-x86_64 /usr/local/bin/litty
```

3. Install `zenity` (for example `sudo apt install zenity` or
   `sudo dnf install zenity`). Litty shows its confirmation dialogs with it;
   without it, a multi-line paste into a program that does not use bracketed
   paste is cancelled (with a one-time notice; set `paste-confirm = false` to paste without asking), and closing a running program goes ahead without asking (with a one-time notice; set `confirm-close-surface = false` to close without asking).

---

Back to the [README](../../README.md).

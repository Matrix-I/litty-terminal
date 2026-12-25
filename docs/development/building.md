# Building & Packaging

## Prerequisites

- [Rust & Cargo](https://rustup.rs/) (edition 2021, Rust 1.80+)
- **macOS:** Xcode Command Line Tools (`xcode-select --install`)
- **Linux:** Vulkan drivers, `libxkbcommon`, `fontconfig`
- **Linux, at runtime:** `zenity` for confirmation dialogs (multi-line paste,
  closing a running program) and the update progress window. Without it a
  multi-line paste into a program without bracketed paste is dropped. The
  `.deb` and `.rpm` packages recommend it.

## Build from Source

```bash
# Clone the repository
git clone https://github.com/Matrix-I/litty-terminal.git
cd litty-terminal

# Run tests (a shell test skips a shell that is not installed; CI makes that a
# failure with LITTY_REQUIRE_SHELLS="zsh bash fish nu")
cargo test

# Build optimized release binary
cargo build --release
```

## Which Profile to Use

| Profile | Command | Use it for |
|---|---|---|
| `dev` | `cargo build` | The edit, build and test loop. |
| `fast-release` | `cargo build --profile fast-release` | Local performance and RAM checks: thin LTO builds in about half the time of `release`. |
| `release` | `cargo build --release` | Shipping, and the `README` badge numbers. |

Do not take badge numbers from `fast-release`: binary size and RAM can differ
from `release`. Measured build times are in the
[compile-time baseline](../plans/compile-time-optimization.md#1-baseline-2026-11-07).

## Fast Inner-Loop Builds & Compile-Time Optimization

To accelerate iterative builds and debug cycles:

### 1. Fast Linker (`mold`)
On Linux, enable the multi-threaded `mold` linker for instant incremental links:
```bash
# Install clang and mold
sudo apt-get install -y clang mold   # Debian / Ubuntu
sudo dnf install -y clang mold       # Fedora

# Enable config template
cp .cargo/config.toml.example .cargo/config.toml
```

### 2. Compilation Caching (`sccache`)
To share build artifacts across git branch switches and clean builds:
```bash
# Install sccache
cargo install sccache

# Enable rustc wrapper
export RUSTC_WRAPPER=sccache
```

### 3. Profiling Compile Times (`cargo build --timings`)
To inspect pipeline bottlenecks and crate compilation graphs, use a scratch
target directory: a clean build is then timed without `cargo clean`, and the
working `target/` keeps its cache.

```bash
scratch=$(mktemp -d)
CARGO_TARGET_DIR="$scratch" cargo build --timings
# Report: $scratch/cargo-timings/cargo-timing.html
# Afterwards: rm -rf "$scratch"
```

In the report, read the unit table for the slowest crates and build scripts,
and the graph for stretches where only one unit is compiling.

## macOS Application Bundle & DMG

Run the automated bundling script:

```bash
./bundle_macos.sh
```

This will:
1. Build Litty with aggressive LTO and size stripping.
2. Generate `Litty.app` signed with ad-hoc certificates.
3. Install `Litty.app` to `/Users/Shared/Litty.app`.
4. Create an installable drag-and-drop disk image: `dist/Litty.dmg`.
5. Bake the release public key (`resources/minisign.pub`, or
   `LITTY_MINISIGN_PUBKEY` if set) into the binary so it can self-update.
6. Write `dist/SHA256SUMS.txt` for the macOS assets and, when `minisign` and
   a secret key (`~/.minisign/minisign.key`, or `MINISIGN_SECRET_KEY`) are
   available, sign it as `dist/SHA256SUMS.txt.minisig`.

## Linux Bundle (.deb / .rpm)

On Linux x86_64, build and package in one step:

```bash
./bundle_linux.sh
```

This will:
1. Build Litty with `cargo build --release`, baking in the release public key
   (`resources/minisign.pub`, or `LITTY_MINISIGN_PUBKEY` if set).
2. Copy the binary to `dist/litty-linux-x86_64`.
3. Create `dist/litty_<version>_amd64.deb` when `dpkg-deb` is installed and
   `dist/litty-<version>-1.x86_64.rpm` when `rpmbuild` is installed (a missing
   tool skips that package with a warning).

The binary links against the build machine's glibc, so these packages suit that
machine and newer distributions; do not share them with older ones, since
their declared `glibc >= 2.34` dependency does not reflect it. If `rpmbuild`
fails (on Debian-family hosts its build-dependency check usually does), the
`.rpm` is skipped with a warning and the `.deb` is kept. Release packages are built with the glibc 2.34
baseline instead, as described in the [release process](release.md).
`bash scripts/linux/test-bundle-linux.sh` checks the script with a stub `cargo`.

## Linux Debian Package

On Debian, package an existing Linux x86_64 release executable (requires
`dpkg-deb` from `dpkg`; tests also use `binutils` and `desktop-file-utils`):

```bash
bash scripts/linux/package-deb.sh dist/v0.14.1/litty-linux-x86_64 0.14.1 dist/v0.14.1
bash scripts/linux/test-package-deb.sh dist/v0.14.1/litty-linux-x86_64
```

The resulting `litty_0.14.1_amd64.deb` includes `/usr/bin/litty`, a desktop launcher,
and the existing Litty icon. The executable is copied unchanged; build it with
the release key and glibc 2.34 baseline as described in the [release process](release.md).

## Linux RPM Package

On Fedora, install the packaging tools and wrap the existing x86_64 release
executable without recompiling it:

```bash
sudo dnf install rpm-build binutils cpio desktop-file-utils
bash scripts/linux/package-rpm.sh dist/v0.14.1/litty-linux-x86_64 0.14.1 dist/v0.14.1
bash scripts/linux/test-package-rpm.sh dist/v0.14.1/litty-linux-x86_64
```

The output is `litty-0.14.1-1.x86_64.rpm`. The spec preserves executable bytes,
keeps automatic ELF dependency detection, and declares libraries loaded at runtime.
It installs the shared Linux desktop entry and icon without custom scriptlets.

---

Back to the [README](../../README.md).

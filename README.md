# Rens

Rens is a native Kubernetes desktop app written in Rust. Browse cluster resources,
edit manifests, stream logs, open terminals and manage Helm releases.

## Downloads

Download a package and `SHA256SUMS` from [GitHub Releases](https://github.com/rvvg/rens/releases).

| Platform | Package | Getting started |
| --- | --- | --- |
| macOS on Apple Silicon | DMG | Open the image and drag Rens to Applications. The app has an ad hoc signature and no Apple notarization. |
| Windows x64 | ZIP | Extract the archive and run `rens.exe`. The executable is unsigned. Install `kubectl` and `helm` separately and add them to `PATH`. |
| Linux x64 | tar.gz | Extract the archive and run `./rens` from its directory. The build targets Ubuntu 24.04 with Wayland or X11. |

For a Linux desktop launcher, run these commands from the extracted directory
with `~/.local/bin` on your `PATH`. Wayland uses the launcher to find the icon.

```sh
install -Dm755 rens ~/.local/bin/rens
install -Dm644 rens.png ~/.local/share/icons/hicolor/1024x1024/apps/rens.png
install -Dm644 rens.desktop ~/.local/share/applications/rens.desktop
```

## Run and test

Use a Rust toolchain that supports the 2024 edition. From the workspace root,
run `cargo run --locked -p rens` to launch the app.

The workspace provides three Cargo aliases for development. They all enable
the same driver feature so Cargo can reuse the build.

```sh
cargo b --locked
cargo t --locked
cargo lint --locked
```

Every push to `main`, pull request and release tag runs
`cargo test --workspace --locked --profile ci` on macOS, Windows and Linux.
The GPUI test renders the main window with a temporary profile, clicks the
toolbar buttons and checks navigation between the catalog and preferences.
It uses a headless window and does not check the GPU or native window manager.

The default test run skips live cluster tests. The kind tests expect the
`kind-rens-test` context in `~/.cache/rens-test/kubeconfig`. The tests in
[`changes.rs`](crates/core/tests/changes.rs) modify that cluster.

## Package for macOS

Run [`scripts/bundle.sh`](scripts/bundle.sh) to build `target/Rens.app` and
`target/Rens.dmg`. The script signs the app locally by default. Set `SIGN`
to a Developer ID Application identity for distribution.

## Release builds

The [release workflow](.github/workflows/release.yml) builds all three packages.
Run it manually on a branch to test packaging without publishing. To publish,
set the workspace version in `Cargo.toml`, update `Cargo.lock`, and push a
matching tag such as `v0.1.2`. You can also create the tag with a release on the GitHub
website, after the version change is on `main`. After all tests and builds succeed, GitHub
Actions adds the three packages and their SHA-256 checksums to the release.

## Settings

Local terminals use the shell selected in Preferences. With that field empty,
Rens uses `$SHELL` on macOS and Linux. If the executable is missing, Rens
checks the account's login shell and falls back to `/bin/sh`. Windows uses
`COMSPEC`. No particular Unix shell needs to be installed beyond the system shell.

On macOS, Rens stores settings in
`~/Library/Application Support/Rens/state.json`. To reuse an existing profile,
set `RENS_STATE` to the full path of its `state.json` before launching Rens.
Rens reads and writes that file in place. It looks for the `themes` and
`kubeconfigs` directories alongside it.

## Documentation

- [Feature parity with Freelens](docs/parity.md)
- [Performance measurements](docs/benchmark.md)
- [Third-party assets and licenses](NOTICE)

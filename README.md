# Rens

Rens is a native Kubernetes desktop app written in Rust. Browse cluster resources,
edit manifests, stream logs, open terminals and manage Helm releases.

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

The default test run skips live cluster tests. The kind tests expect the
`kind-rens-test` context in `~/.cache/rens-test/kubeconfig`. The tests in
[`changes.rs`](crates/core/tests/changes.rs) modify that cluster.

## Package for macOS

Run [`scripts/bundle.sh`](scripts/bundle.sh) to build `target/Rens.app` and
`target/Rens.dmg`. The script signs the app locally by default. Set `SIGN`
to a Developer ID Application identity for distribution.

## Settings

On macOS, Rens stores settings in
`~/Library/Application Support/Rens/state.json`. To reuse an existing profile,
set `RENS_STATE` to the full path of its `state.json` before launching Rens.
Rens reads and writes that file in place. It looks for the `themes` and
`kubeconfigs` directories alongside it.

## Documentation

- [Feature parity with Freelens](docs/parity.md)
- [Performance measurements](docs/benchmark.md)
- [Third-party assets and licenses](NOTICE)

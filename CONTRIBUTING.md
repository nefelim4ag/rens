# Contributing

Rens uses Gitflow. `main` holds released code and `develop` holds the next release.
Both branches accept changes only through a pull request with passing tests on macOS,
Windows and Linux. Merge with a merge commit.

| Branch | Starts from | Merges into |
| --- | --- | --- |
| `feature/<name>` | `develop` | `develop` |
| `release/<version>` | `develop` | `main`, then `main` into `develop` |
| `hotfix/<version>` | `main` | `main`, then `main` into `develop` |

## Feature

```sh
git switch develop && git pull
git switch -c feature/<name>
# commit the change
git push -u origin HEAD
gh pr create --base develop --fill
```

## Access to the cluster

- Read the cluster only through the [`kube`](https://kube.rs) library: lists, details, events,
  logs, metrics and permissions. A user without `kubectl` must see everything.
- Use `kubectl` only for `apply`, `attach`, `create`, `debug`, `drain`, `exec` and `port-forward`.
  The list is `VERBS` in `crates/core/src/cli.rs`. Debug builds and tests stop on any other command.
- Other changes also go through `kube`, for example a save in the editor, a deletion or a scale.
  A deletion names the `uid` of the object, and a save in the editor names its version.
  So Rens does not delete or overwrite the work of somebody else.

## Release or hotfix

1. Create the branch. For a hotfix, start from `main` and name it `hotfix/0.2.1`.

   ```sh
   git switch develop && git pull
   git switch -c release/0.2.0
   ```

2. Set the workspace version in `Cargo.toml` to the version in the branch name.
   Run `cargo check` to update `Cargo.lock`. Commit both files.
3. Open a pull request to `main`. Its checks also build the three packages.

   ```sh
   git push -u origin HEAD
   gh pr create --base main --fill
   ```

4. Merge the pull request. Then push the tag from `main`.

   ```sh
   git switch main && git pull
   git tag -a v0.2.0 -m "Rens 0.2.0"
   git push origin v0.2.0
   ```

   GitHub Actions tests the tag, builds the packages and publishes the release with
   SHA-256 checksums. If you create the release on the GitHub website instead, select
   `main` as the target. The default target is `develop`, and the workflow rejects it.

5. Bring the release back into `develop`.

   ```sh
   gh pr create --base develop --head main --title "Merge 0.2.0 into develop" --body ""
   ```

   If this pull request has conflicts, create a branch from `develop`, merge `main` into
   it, and open the pull request from that branch.

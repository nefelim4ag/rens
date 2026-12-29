# Contributing

Rens uses Gitflow. `main` holds released code and `develop` holds the next release.
Both branches accept changes only through a pull request with passing tests on macOS,
Windows and Linux. Merge with a merge commit.

| Branch | Starts from | Merges into |
| --- | --- | --- |
| `feature/<name>` | `develop` | `develop` |
| `release/<version>` | `develop`, without commits of its own | `main` |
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

## Release

The release branch has no commits of its own. `main` then gets no change that `develop` does
not have, so nothing goes back into `develop`.

1. Set the new workspace version in `Cargo.toml` in the last feature branch of the release.
   Run `cargo check` to update `Cargo.lock`. Commit both files and merge the branch into `develop`.
2. Wait until the checks of `develop` pass. Then make the release branch from it and open a pull
   request to `main`. Its checks also build the three packages.

   ```sh
   git switch develop && git pull
   git push origin develop:refs/heads/release/0.2.0
   gh pr create --base main --head release/0.2.0 --title "Release 0.2.0" --body "<what changed>"
   ```

   If the release needs a fix, merge the fix into `develop` and push `develop` to the release branch again.

3. Merge the pull request. Then push the tag from `main`. The second text of the tag becomes the
   release notes. Write one line for each change that a user can see, and say what is different now.
   Do not list commits, merges or internal work.

   ```sh
   git switch main && git pull
   git tag -a v0.2.0 -m "Rens 0.2.0" -m "- A long annotation takes one line. A click opens it.
   - The list of pods says why a pod has a warning."
   git push origin v0.2.0
   ```

   GitHub Actions tests the tag, builds the packages and publishes the release with
   SHA-256 checksums. If you create the release on the GitHub website instead, select
   `main` as the target. The default target is `develop`, and the workflow rejects it.

## Hotfix

1. Create the branch from `main`, for example `hotfix/0.2.1`. Commit the fix and the new version.
2. Open a pull request to `main`, merge it and push the tag, as for a release.
3. Bring the hotfix into `develop`.

   ```sh
   gh pr create --base develop --head main --title "Merge 0.2.1 into develop" --body ""
   ```

   If this pull request has conflicts, create a branch from `develop`, merge `main` into
   it, and open the pull request from that branch.

## macOS signature

All releases have the signature of one self-signed certificate, `assets/app/signing.crt`.
With the same signature, macOS sees a new version as the same app. Apple does not notarize Rens.

- The secrets `MACOS_CERTIFICATE` and `MACOS_CERTIFICATE_PASSWORD` hold the key. A release
  without them fails. Other builds then get an ad hoc signature.
- GitHub does not show the secrets again, so the owner must keep a copy of the key.
- A new key makes the next version a new app for macOS. Replace `assets/app/signing.crt` and
  the secrets, and put the new SHA-1 in `scripts/install-macos.sh`.

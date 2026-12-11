# Contribution Guide

[GitPR]: https://github.com/susam/gitpr
[Issues]: https://github.com/calimero-network/core/issues
[README]: README.md
[STANDARDS]: CODING_STANDARDS.md

Thank you for dedicating your time to contribute to our project.

This guide outlines the contribution workflow to make the process smooth and
effective for everyone.

Start by reading the [README][] to understand the project better.

## Project Status

This project is actively being developed.

You can check out the open [Issues][], monitor the development progress, and
contribute.

## Getting Started

There are several ways you can contribute:

- Solve open [Issues][]
- Report bugs or suggest features
- Enhance the documentation

Contributions are managed via Issues and Pull Requests (PRs). Here are some
general guidelines:

- Read our [coding standards][STANDARDS] to ensure compatibility with the rest
  of our codebase!

- Before creating a new Issue or PR, search for [existing ones][Issues].

- Contributions should focus on either functionality or style in the PR, not
  both.

- If you encounter an error, provide context. Explain what you are trying to do
  and how to reproduce the error.

- Follow the repository’s formatting guidelines.

- Update the [README][] file if your changes affect it.

The shared release version of the public crates is `version` under
`[workspace.metadata.workspaces]` in the root `Cargo.toml`.

## Cutting a release

[RELEASING.md](RELEASING.md) has the whole flow, what a release publishes,
and the rules for titles and breaking changes shared by every repository.

A release PR is titled `chore(release): cut X.Y.Z`, for the release `Cargo.toml`
carries; merging it to master publishes the next candidate,
`X.Y.Z-rc.N`, numbered by `release.yml` from the highest tag, with notes generated
from the titles of the pull requests merged since the last one (`release.yml`: the
tag, the binaries, the image).
It also keeps the [upgrade path](docs/src/content/docs/contribute/testing.mdx#upgrade-path)
pointed at the latest published release:

- **The pin.** `.github/upgrade-from` names the release every PR is rolled
  forward from. Once a cut's GitHub assets are published (`merod`,
  `meroctl` tarballs, `SHA256SUMS`, `kv-store-test-fixture.mpk`), `release.yml`
  opens `chore(release): upgrade path from X`, which sets the pin to its tag and
  lists it in compat.yaml's `upgrade_from`; merge it before the next release PR,
  so cutting X+1 is tested from X ([RELEASING.md, "The upgrade path pin"](RELEASING.md#the-upgrade-path-pin)).
  The `Upgrade path` job warns while a newer version is tagged.
- **Hard cutovers.** A change the upgrade path cannot pass without wiping
  clusters is a breaking PR (`!` in its title, so the release notes list it as
  one) whose body says so ("no interop with earlier nodes ...; existing clusters
  are recreated"), and
  mdma's `release_compat` CUTOVERS gets the release. Its PR set the pin to
  `hard-cutover: ...`; once the cut that carries it is published, its upgrade
  path pull request sets the pin back to a version.
- **Flag days.** A cut the release before cannot roll onto (a hard cutover since
  it, or `upgrade_from` not listing it) fails `Release cut compatibility` until
  its body says `Flag day accepted: <why>` and `Data: none carried` or
  `Data: <the migration>` ([RELEASING.md, "Cutting a flag day"](RELEASING.md#cutting-a-flag-day)).

## Git hooks

The repository ships a pre-commit hook that runs `cargo fmt --check` whenever a
commit touches Rust files, mirroring the formatting gate in CI. It installs
itself automatically — the `calimero-git-hooks` build script wires it up during
any `cargo build` or `cargo test`, so a normal first build is all it takes. No
`npm`/`pnpm`/husky is required, and it works from linked git worktrees too (the
installer asks git where hooks belong, which for a worktree is the shared
`.git/hooks` directory).

The hook scripts live in [`.githooks/`](.githooks/); edit them there and re-run
`cargo test` to reinstall. To run the formatter manually:

```bash
cargo fmt
```

> **Migrating from the old husky setup:** earlier checkouts pointed git at the
> hooks via `core.hooksPath=.husky`. If `git config --get core.hooksPath` still
> prints `.husky`, clear it once so the auto-installed hook is used:
>
> ```bash
> git config --unset core.hooksPath
> ```

## Issues

Use [Issues][] to report problems, request features, or discuss changes before
creating a PR.

### Solving an Issue

Browse [existing issues][Issues] to find one that interests you.

## Contribution Guidelines for Working on Issues

If someone is already working on an issue, they will either be officially
assigned to it or have left a comment indicating they are working on it. If you
would like to work on an issue, please follow these steps:

1. **Comment on the Issue**: Leave a comment on the issue expressing your
   intention to work on it. For example, "I would like to work on this issue."

2. **Wait for Confirmation**: A project maintainer will confirm your assignment
   by officially assigning the issue to you or by acknowledging your comment.

3. **Start Working**: Once you have received confirmation, you can start working
   on the issue.

4. **Open a Pull Request**: When your work is ready, open a pull request (PR)
   with your solution. Make sure to mention in the PR that you are working on
   the issue by referencing the issue number in the PR description (e.g., "This
   PR addresses issue #123").

By following this process, we can avoid duplication of efforts and ensure clear
communication among all contributors.

## Creating a New Issue

If no related issue exists, you can create a new one.

Here are some tips:

- Provide detailed context to make it clear for others.
- Include steps to reproduce the issue or the rationale for a new feature.
- Attach screenshots, videos, etc., if applicable.

## Pull Requests

### Pull Request Workflow

We use the ["fork-and-pull"][GitPR] Git workflow:

1. Fork the repository.

2. Clone the project.

3. Create a new branch with a descriptive name.

4. Commit your changes to this new branch.

5. Push your changes to your fork.

6. Create a pull request from your fork to our repository. Use the `master`
   branch as the base branch.

7. Tag a maintainer to review your PR.

8. Make sure your PR follows our PR template (has to consist of a `Description`,
   `Test plan` and `Documentation update` sections)

### Commit Message Style

Commit subjects and PR titles follow Conventional Commits; see
[Commits][STANDARDS-COMMITS] in the coding standards.

[STANDARDS-COMMITS]: CODING_STANDARDS.md#commits

### Tips for a Quality Pull Request

- Title your PR to clearly describe the work done.

- Structure your description based on our PR template

- Link to the related issue, if applicable.

- Write a concise commit message summarizing the work.

### After Submitting Your PR

- We might ask questions, request more details, or ask for changes before
  merging your PR. This ensures clarity and smooth interaction.

- As you update your PR, resolve each conversation.

- A test that fails on your PR but has nothing to do with it is flaky: open an
  issue for it that day, with the run's link, rather than re-running until it
  passes. It is fixed or marked `#[ignore]` with the issue's URL within 48 hours
  ([A flaky test](docs/src/content/docs/contribute/testing.mdx#in-ci)).

- Once approved, we will "squash-and-merge" to keep the commit history clean.

Thank you for your contributions!

# Contributing to brutor-mcp-app-map

Thank you for helping. To report a vulnerability, do not open an issue: follow
[SECURITY.md](SECURITY.md). Taking part means following the
[Code of Conduct](CODE_OF_CONDUCT.md), the same as Brutor Agent Control's.

## Before you start

For a bug, open an issue with the steps to reproduce it. For a feature, open an issue first
and describe the problem, so that we can agree on the approach before you write code. Keep a
pull request to one change.

## Sign your commits (DCO)

Every commit must be signed off under the Developer Certificate of Origin
(<https://developercertificate.org/>). The sign-off says that you wrote the change or have
the right to submit it under the project's licence. Add it with `-s`:

```bash
git commit -s -m "Describe the change"
```

This adds a line `Signed-off-by: Your Name <your address>` to the commit message. Use your
real name. The sign-off must name the commit's author: the same name and the same address as
the commit's author line (`git config user.name` and `user.email` when you commit). A pull
request with a commit that has no such sign-off fails the DCO check and cannot be merged.
To sign off commits you have already made: `git rebase --signoff main`, then push with
`--force-with-lease`. There is no separate contributor licence agreement.

Your contribution is licensed under the Apache License, Version 2.0, like the rest of the
repository (see [`LICENSE`](LICENSE)). Every new source file starts with the two header lines
that the other files of the same language carry:

```
Copyright 2026 Brutor AI Ltd.
SPDX-License-Identifier: Apache-2.0
```

## Rules for every change

1. **A defect gets a failing test first.** Write the test that shows the bug, see it fail,
   then fix it.
2. **Never weaken a gate to get a green build.** Do not delete or loosen a test, an
   assertion, a lint or a dependency rule, and do not skip hooks with `--no-verify`.
3. **No default credentials.** Never write a real password, key or token into code, tests or
   documentation.
4. **No references to records the reader cannot open.** Write the rule or the reason out
   where it applies; CI scans for citations of internal documents.
5. **Dependencies are reviewed.** For a new or upgraded dependency, say why it is needed and
   what licence it is under. `deny.toml` is the allowed list; lock files are committed and
   builds use them. Regenerate `THIRD_PARTY_LICENSES` with `scripts/third-party-licenses.sh`.
6. **Report evidence.** In the pull request say what you ran and what it showed.

## Gates

CI runs these on every pull request; run them before you open one:

```bash
(cd ui && npm ci && npm run test:run && npm run build)   # the server embeds the bundle
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --all-targets
cargo deny --locked check
scripts/third-party-licenses.sh --check   # cargo-about 0.9.3; after the UI build
```

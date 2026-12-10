# Contributing to FileHub

Thanks for taking the time to contribute.

## Before you start

- Open an issue for a non-trivial feature or behavior change so the design can be discussed first.
- Do not report security vulnerabilities in a public issue. Use [private vulnerability reporting](https://github.com/Llesue/filehub/security/advisories/new) instead.
- The stack is fixed: Rust 2024 + axum + rusqlite on the backend, Svelte 5 + Vite on the frontend, delivered as a single static binary. Do not introduce a new framework or a runtime dependency without prior agreement.
- Keep changes focused. One pull request should do one logical thing and should usually stay under 400 lines.

## Workflow

1. Fork the repository and create a branch from the latest `main`.
2. Make the change and add or update tests.
3. Run `make check` and the relevant tests locally.
4. Sign off every commit:

   ```text
   git commit -s -m "feat(scope): ..."
   ```

5. Open a pull request against `main` and complete the PR checklist.

Use English Conventional Commit titles (`feat(fs): ...`, `fix(auth): ...`, `docs: ...`, and so on). The PR title becomes the squash commit message.

GitHub web-interface commits are automatically signed off by GitHub when the repository's compulsory sign-off policy is enabled. Commits made with git must use `git commit -s`.

## Review and merge

- `main` is protected: changes go through a pull request, required CI checks must pass, and a maintainer must approve.
- Security-sensitive areas include `pathresolver`, `auth`, `authz`, `cmdrunner`, uploads, ZIP handling, and federation. Changes there need a focused review and tests for the relevant attack cases.
- Pull requests are squash-merged and the branch is deleted afterwards.
- Merging into `main` is not a release. Releases are tagged by maintainers after acceptance testing.

## Security

- Never include real paths, credentials, tokens, cookies, or user data in commits, logs, screenshots, or issues.
- Report vulnerabilities privately as described in [SECURITY.md](../SECURITY.md).

## License

FileHub is MIT licensed. By submitting a pull request with a DCO `Signed-off-by` line, you certify that you have the right to submit the contribution under the project license.

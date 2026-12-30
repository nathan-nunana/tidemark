# Contributing

Read the [design doc](docs/design.md) before starting on anything larger than a bug fix, and open an issue first so the scope can be agreed.

## Before you open a pull request

Run `just check`. It runs what CI runs:

- Rust: `cargo fmt`, `cargo clippy` with pedantic lints and warnings as errors, `cargo test` and `cargo deny check`
- Web: Prettier, ESLint with `typescript-eslint` strict type-checked rules, `tsc`, Vitest and a production build

## Conventions

- Commits follow [Conventional Commits](https://www.conventionalcommits.org/): `feat(server): accept alert webhooks`. Keep one logical change per commit, with its tests.
- Keep each change to the smallest one that solves the task. Don't add a crate, trait or option until code needs it.
- Every new dependency needs a reason in the pull request description.
- Tidemark must never read Kubernetes Secret values or store credentials. Changes that touch ingestion or redaction need a test showing that sensitive values stay out of storage.
- In the UI, red and amber always come with words such as "Unreachable", so color is never the only signal.

## Adding a collector

Collectors turn one source's changes into `tidemark_core::ChangeEvent`. Set `actor` to `unknown` when the source can't say who made the change. Never guess.

# Tidemark

The design doc in `docs/design.md` defines scope. Read the relevant section before changing behaviour, and update it in the same change when behaviour moves away from it.

- Run `just check` before calling work done. It must pass with zero warnings.
- Make the smallest change that solves the task. Don't add crates, traits, config options or endpoints until code uses them.
- Never read Kubernetes Secret values, and never store tokens or credentials. Collectors redact before anything reaches storage. The one exception is the opt-in Helm collector, which decodes only Helm release Secrets in chosen namespaces and sends values only as the paths that changed.
- No write access to watched systems. Tidemark only reads.
- Actor is `unknown` when a source can't say who made a change. Never guess.
- UI: the palette follows Grafana's, which teams already know. Grafana's orange is the only accent. Green marks healthy things, and red and yellow mark failing and affected things; these status colours always come with words. Never copy Grafana's logo, name or gradient.
- Commits use Conventional Commits with a scope: `core`, `server`, `web`, `docs`, `ci`.

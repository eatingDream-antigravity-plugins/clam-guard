# AGENTS.md

Guidance for AI coding agents working in `mac-clamshell-mcp` (runtime rules: [skills/mac-clamshell/SKILL.md](skills/mac-clamshell/SKILL.md), plugin notice rule: [plugin/rules/AGENTS.md](plugin/rules/AGENTS.md), humans: [README.md](README.md)).

## Build, Test & Security Gates (run before every PR)

```sh
(cd panel && npm ci --ignore-scripts) && npm --prefix panel run typecheck && npm --prefix panel run build && npm --prefix panel test
cargo fmt --check && cargo clippy --locked --all-targets -- -D warnings && cargo test --locked
./scripts/check_sanitized.sh
```

Release build (macOS, remap local paths):

```sh
RUSTFLAGS="--remap-path-prefix=$HOME=/build --remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo --remap-path-prefix=$PWD=/src" cargo build --release --locked
```

## Invariants

- Keep `plugin/rules/AGENTS.md` plain markdown `<= 24,000 B`, `skills/mac-clamshell/SKILL.md` as the single canonical skill source, and lifecycle hooks silent (`{}`) under `profile=normal`.
- Never light the built-in display while the lid is closed when updating brightness; preserve external monitors when docked.
- Never commit personal paths, tokens, or emails (`./scripts/check_sanitized.sh` must exit 0).

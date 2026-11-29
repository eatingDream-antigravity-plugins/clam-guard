# AGENTS.md

Guidance for AI coding agents working in `mac-clamshell-mcp`. For runtime throttling and tool usage rules, see [skills/mac-clamshell/SKILL.md](skills/mac-clamshell/SKILL.md) (and [plugin/rules/AGENTS.md](plugin/rules/AGENTS.md) for the minimal Antigravity plugin notice rule, `<= 24,000 B`). Humans: see [README.md](README.md).

## Architecture

- `src/platform/` — macOS IOKit/CoreDisplay/DisplayServices FFI (`macos.rs`, `display_ffi.rs`), lid/power/thermal probing, brightness & screen-lock primitives.
- `src/policy.rs` — Pure profile decision matrix (`normal`, `utility`, `eco`, `strict`) and concurrency cap calculation.
- `src/runner.rs` — `mac-clamshell-mcp run` process wrapper (`taskpolicy`, `nice`, standard job-limit env vars).
- `src/guard.rs` & `src/launchagent.rs` — Closed-lid display guard (sleeps display on lid close when undocked, preserves external monitors when docked, restores brightness on open) and optional 24/7 LaunchAgent management.
- `src/mcp/` — MCP stdio JSON-RPC server (`server.rs`), telemetry (`telemetry.rs`), 4 public tools + 2 App-only controls.
- `src/hook.rs` — Silent (`{}`) fail-open Antigravity lifecycle hooks emitting `[mac-clamshell]` notices only when throttled.
- `panel/` — Dark-first SEP-1865 panel (`pack.ts` -> `panel/dist/panel.html`, within `10 MiB` SEP-1865 limit).
- `skills/mac-clamshell/SKILL.md` — Single-source portable Agent Skill (copied into plugin bundles by `scripts/install-plugin.sh` and `.github/workflows/release.yml`).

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

- Keep `plugin/rules/AGENTS.md` plain markdown `<= 24,000 B` (official rule file limit) and hooks silent (`{}`) under `profile=normal`.
- Keep `skills/mac-clamshell/SKILL.md` as the single canonical skill source.
- Never light the built-in display while the lid is closed when updating brightness; never commit personal paths, tokens, or emails (`./scripts/check_sanitized.sh` must exit 0).

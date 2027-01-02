# AGENTS.md

## Local CI Checks

Run these commands from the repository root to mirror `.github/workflows/ci.yml`:

### 1. Version & Package Check

```bash
node scripts/sync-version.js --check
```

### 2. JavaScript Dependencies, Rust Tests, Native Addon, TypeScript & CLI Smoke Tests

```bash
pnpm install --frozen-lockfile
cargo test --locked
pnpm run build:native:debug
pnpm run build && pnpm run typecheck
pnpm run test:ts
node scripts/dpdm.js --version && node scripts/dpdm.js --no-tree --no-warning example/index.js
npm pack --dry-run
```

### 3. macOS Cross-Compilation Check (`aarch64-apple-darwin`)

Verifies `cfg(target_os = "macos")` code paths on Linux or other hosts without requiring a macOS SDK or linker (`CC_aarch64_apple_darwin=clang` is needed on Linux so the `psm` build script can assemble Apple `arm64` assembly):

```bash
rustup target add aarch64-apple-darwin
CC_aarch64_apple_darwin=clang cargo check --locked --target aarch64-apple-darwin --bins --tests
CC_aarch64_apple_darwin=clang cargo check --locked --target aarch64-apple-darwin --lib --features napi
```

## CI Workflow Notes

- `.github/workflows/ci.yml` runs on pushes to `master`/`main` and pull requests:
  - `check-versions` (`ubuntu-latest`)
  - `test` (`ubuntu-latest`, `windows-latest`)
  - `macos-check` (`ubuntu-latest`, cross-checking `aarch64-apple-darwin`)
- `.github/workflows/macos-ci.yml` runs the full native `macos-latest` suite daily on a schedule and via `workflow_dispatch`, decoupled from PR merge checks.
- Keep all GitHub Actions pinned to full 40-character commit SHAs and preserve read-only `permissions: contents: read` on CI workflows.

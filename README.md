<h1 align="center">
    dpdm-fast
    <br/>
    <img src="https://img.shields.io/npm/v/dpdm-fast" alt="version">
    <img src="https://img.shields.io/npm/dm/dpdm-fast" alt="downloads">
    <img src="https://img.shields.io/github/stars/GrinZero/dpdm-fast" alt="stars">
    <img src="https://img.shields.io/github/license/GrinZero/dpdm-fast" alt="license">
</h1>

<p align="center">A robust static dependency analyzer for your <code>JavaScript</code> and <code>TypeScript</code> projects with <code>Rust</code> !</p>

<p align="center">
    <a href="#highlights">Highlights</a>
    <span>&nbsp;|&nbsp;</span>
    <a href="#install">Install</a>
    <span>&nbsp;|&nbsp;</span>
    <a href="#usage-in-command-line">Usage</a>
    <span>&nbsp;|&nbsp;</span>
    <a href="#options">Options</a>
    <span>&nbsp;|&nbsp;</span>
    <a href="#usage-as-a-package">API</a>
</p>

## Highlights

`dpdm-fast` is a high-performance static dependency analyzer built with **Rust** and **SWC**, delivering 10x+ faster analysis as a compatible **superset of `dpdm` v5.0+**.

- Supports `CommonJS` and `ESM` (including `.ts`, `.tsx`, `.mts`, `.cts`, `.mjs`, `.cjs`, `.js`, `.jsx`, and `.json` by default).
- Full `JavaScript` and `TypeScript` support:
  - Supports TypeScript [path mapping](https://www.typescriptlang.org/docs/handbook/module-resolution.html#path-mapping), `extends`, package-local `tsconfig.json`, and TypeScript project references (`references`).
  - Supports NodeNext ESM extension resolution (e.g. `./b.js` → `./b.ts`, `./b.mjs` → `./b.mts`, `./b.cjs` → `./b.cts`).
  - Supports ignoring TypeScript type-only dependencies (`-T` / `--transform`) while preserving side-effect imports.
  - Supports symbol-level dependency analysis (`-S` / `--symbol`, `dpdm-fast` extension).
- Supports `dpdm.config.ts` and JavaScript/JSON config files (`--config` / `defineConfig`).
- Supports inline `// @dpdm-ignore` comments (opt-in via `--enable-comments` / `enableComments: true`, disabled by default to match `dpdm` v5.0), `--skip-imports`, `--ignore-miss-warning`, `--ignore-skip-warning`, `--cwd`, and `--group-by-package`.
- Fast: powered by `Rust`, a zero-copy SIMD JS/TS/TSX scanner, directory-cached module resolution, and a lock-free upstream-aligned progress spinner (enabled automatically in interactive TTYs outside CI; pass `--no-progress` to disable).
- Stable output: deterministic dependency analysis for TypeScript and JavaScript projects.

### Cycle Detection Parity & Determinism

`dpdm-fast` implements the same single-visit DFS back-edge algorithm as upstream `dpdm`'s `parseCircular`:

- **Exact `parseCircular(tree)` parity**: Given an identical ordered `DependencyTree`, `dpdm-fast` reports the exact same cycles, count, rotation, and order as upstream `dpdm`.
- **Entry-rooted traversal**: CLI and `parseDependencyTree` runs root traversal at the resolved `entries` (in argument order, with glob matches sorted lexicographically) followed by deterministic source-order DFS discovery, matching upstream `dpdm` on single-entry and explicit-entry graphs.
- **Deterministic counts for CI**: Because single-visit DFS back-edge counts inside a multi-cycle SCC depend on node visit order (and upstream `dpdm` populates multi-file glob trees via concurrent `Promise.all` + `glob` order, which can vary across `dpdm` versions and runs), raw cycle counts on multi-file globs with overlapping cycles are not a cross-tool invariant. `dpdm-fast` guarantees identical local edges, strongly connected components (SCCs), cycle presence (`--exit-code circular:N`), and 100% deterministic cycle counts/lists across repeated runs, platforms, and filesystems.

## Install

`dpdm-fast` ships **zero runtime npm dependencies**, **zero `postinstall` scripts**, and per-platform native `optionalDependencies` (`dpdm-fast-<os>-<arch>`), so your package manager downloads **only** the single prebuilt binary for your machine (~1.2 MB compressed).

1. **Zero-install / one-off run**

   ```bash
   npx dpdm-fast ./src/index.ts
   # or pnpm / bun
   pnpm dlx dpdm-fast ./src/index.ts
   bunx dpdm-fast ./src/index.ts
   ```

2. **As a project devDependency (CLI + Native N-API)**

   ```bash
   npm i -D dpdm-fast
   # or pnpm / yarn / bun
   pnpm add -D dpdm-fast
   yarn add -D dpdm-fast
   bun add -d dpdm-fast
   ```

3. **Standalone binary (no Node.js required, ~950 KB `.tar.xz`)**

   - **macOS & Linux** (verifies SHA256 automatically):
     ```sh
     curl -fsSL https://raw.githubusercontent.com/GrinZero/dpdm-fast/master/scripts/install.sh | sh
     ```
   - **Windows (PowerShell)**:
     ```powershell
     irm https://raw.githubusercontent.com/GrinZero/dpdm-fast/master/scripts/install.ps1 | iex
     ```
   - **Cargo (`cargo-binstall`)**:
     ```bash
     cargo binstall dpdm
     ```
   - **GitHub Releases**: Prebuilt `.tar.xz` / `.zip` archives, `SHA256SUMS.txt`, SLSA Build Provenance attestations, and a Homebrew formula (`dpdm-fast.rb`) are attached to every [GitHub Release](https://github.com/GrinZero/dpdm-fast/releases).

## Usage in command line

The CLI also accepts dpdm-style explicit boolean values and comma-separated
brace globs, for example:

```sh
dpdm 'src/**/*.{ts,tsx}' --warning false --tree false --exit-code circular:1 -T true
```

1. Simple usage

   ```bash
   dpdm ./src/index.ts
   ```

2. Print circular dependencies only

   ```bash
   dpdm --no-warning --no-tree ./src/index.ts
   ```

3. Exit with a non-zero code if a circular dependency is found.

   ```bash
   dpdm --exit-code circular:1 ./src/index.ts
   ```

4. Ignore type dependencies for TypeScript modules

   ```bash
   dpdm -T ./src/index.ts
   ```

5. Symbol-level dependency analysis (`dpdm-fast` extension)

   ```bash
   dpdm -S -o output.json ./src/index.ts
   ```

6. Find unused files by `index.js` in `src` directory:

   ```bash
   dpdm --no-tree --no-warning --no-circular --detect-unused-files-from 'src/**/*.*' 'index.js'
   ```

7. Skip dynamic imports:

   ```bash
   # The value circular will only ignore the dynamic imports
   # when parse circular references.
   # You can set it as tree to ignore the dynamic imports
   # when parse source files.
   dpdm --skip-dynamic-imports circular index.js
   ```

8. Ignore specified imports when finding circular dependencies:

   ```bash
   dpdm ./src/index.js --skip-imports 'src/a.js:.*' --skip-imports 'src/c.js:src/d.js'
   ```

9. Analyze files from another working directory:

   ```bash
   dpdm --cwd ../other-project ./src/index.ts
   ```

10. Show dependencies and circular dependencies grouped by package:

    ```bash
    dpdm --group-by-package './packages/*/src/index.ts'
    ```

11. Use a config file:

    ```typescript
    // dpdm.config.ts
    import { defineConfig } from 'dpdm-fast';

    export default defineConfig({
      files: ['./src/index.ts'],
      exitCode: 'circular:1',
      transform: true,
      symbol: false,
      warning: false,
    });
    ```

    ```bash
    dpdm
    ```

    `dpdm` searches for `dpdm.config.ts`, `dpdm.config.mts`,
    `dpdm.config.cts`, `dpdm.config.mjs`, `dpdm.config.cjs`,
    `dpdm.config.js`, or `dpdm.config.json` in the working directory. CLI
    options override config file values.

12. Ignore imports from source comments (disabled by default; enable with `--enable-comments` or `enableComments: true`):

    ```typescript
    // @dpdm-ignore
    import './intentional-cycle';
    ```

    ```bash
    dpdm --enable-comments ./src/index.ts
    ```

    The `@dpdm-ignore` comment can be placed before an `import`, `export`,
    `require()`, or dynamic `import()` dependency. Pass `--no-enable-comments`
    or `--enable-comments false` to override a config file setting.

13. Ignore selected warnings:

    ```bash
    dpdm ./src/index.ts --ignore-miss-warning '^vscode$' --ignore-skip-warning '^node_modules/'
    ```

### Options

```bash
$ dpdm --help

Analyze the files' dependencies.

Usage: dpdm [OPTIONS] [FILES]...

Arguments:
  [FILES]...  The file paths or globs

Options:
      --config <CONFIG>
          The config file path, default searches dpdm.config.* in cwd
      --context <CONTEXT>
          The context directory to shorten path, default is cwd
      --cwd <CWD>
          The working directory used to match files and resolve relative paths, default is current directory
  -e, --extensions <EXTENSIONS>
          Comma separated extensions to resolve [aliases: ext]
      --js <JS>
          Comma separated extensions indicate the file is js like
      --include <INCLUDE>
          Included filenames regexp in string, default includes all files
      --exclude <EXCLUDE>
          Excluded filenames regexp in string, set as empty string to include all files
  -o, --output <OUTPUT>
          Output json to file
      --tree
          Print tree to stdout
      --no-tree
          Do not print tree to stdout
      --circular
          Print circular to stdout
      --no-circular
          Do not print circular to stdout
      --warning
          Print warning to stdout
      --no-warning
          Do not print warning to stdout
  -S, --symbol
          Enable symbol-level dependency analysis (dpdm-fast extension)
      --no-symbol
          Disable symbol-level dependency analysis
      --tsconfig <TSCONFIG>
          The tsconfig path, which is used for resolve path alias
  -T, --transform
          Transform typescript modules to javascript before analyze
      --no-transform
          Do not transform TypeScript before analysis
      --exit-code <EXIT_CODE>
          Exit with specified code (CASE:CODE, e.g. circular:1)
      --progress
          Show progress bar (default: enabled in interactive TTY outside CI)
      --no-progress
          Do not show progress bar
      --detect-unused-files-from <DETECT_UNUSED_FILES_FROM>
          This file is a glob, used for finding unused files
  -d, --skip-dynamic-imports <SKIP_DYNAMIC_IMPORTS>
          Skip parse import(...) statement (`tree` or `circular`) [possible values: tree, circular]
      --skip-imports <SKIP_IMPORTS>
          Skip import edges from circular checks. Values are regexp ISSUER:DEPENDENCY pairs
      --ignore-miss-warning <IGNORE_MISS_WARNING>
          Ignore miss warnings whose import request matches any specified regexp
      --ignore-skip-warning <IGNORE_SKIP_WARNING>
          Ignore skip warnings whose skipped file matches any specified regexp
      --group-by-package
          Print dependencies and circulars grouped by nearest package.json
      --no-group-by-package
          Do not group dependencies and circulars by nearest package.json
      --enable-comments
          Honor `@dpdm-ignore` comments to ignore dependencies
      --no-enable-comments
          Do not honor `@dpdm-ignore` comments
  -h, --help
          Print help
  -V, --version
          Print version
```

### Example output

![Screenshot](https://raw.githubusercontent.com/GrinZero/dpdm-fast/master/assets/screenshot.png)

## Usage as a package

The programmatic JS/TS API is powered directly by the **Rust** engine via native `napi-rs` bindings (`dpdm.node`) with zero runtime npm dependencies and full multi-threaded analysis support.

```typescript jsx
import {
  defineConfig,
  parseDependencyTree,
  parseCircular,
  prettyCircular,
} from 'dpdm-fast';

parseDependencyTree('./index', {/* options, see below */}).then((tree) => {
  const circulars = parseCircular(tree);
  console.log(prettyCircular(circulars));
});
```

### API Reference

1. `parseDependencyTree(entries, option)`: parse dependencies for glob entries

   ```typescript jsx
   export declare function parseDependencyTree(
     entries: string | string[],
     options: Partial<ParseOptions>,
   ): Promise<DependencyTree>;

   export interface ParseOptions {
     cwd: string;
     context: string;
     extensions: string[];
     js: string[];
     include: RegExp;
     exclude: RegExp;
     tsconfig: string | undefined;
     onProgress: (event: 'start' | 'end', target: string) => void;
     transform: boolean;
     skipDynamicImports: boolean;
     enableComments: boolean;
   }

   export declare function defineConfig(config: Config): Config;

   export interface Config {
     files?: string | string[];
     cwd?: string;
     context?: string;
     extensions?: string | string[];
     js?: string | string[];
     include?: string | RegExp;
     exclude?: string | RegExp;
     output?: string;
     tree?: boolean;
     circular?: boolean;
     warning?: boolean;
     tsconfig?: string;
     transform?: boolean;
     symbol?: boolean;
     exitCode?: string;
     progress?: boolean;
     detectUnusedFilesFrom?: string;
     skipDynamicImports?: 'tree' | 'circular';
     enableComments?: boolean;
     skipImports?: string | string[];
     groupByPackage?: boolean;
     ignoreMissWarning?: string | string[];
     ignoreSkipWarning?: string | string[];
   }

   export enum DependencyKind {
     CommonJS = 'CommonJS', // require
     StaticImport = 'StaticImport', // import ... from "foo"
     DynamicImport = 'DynamicImport', // import("foo")
     StaticExport = 'StaticExport', // export ... from "foo"
   }

   export interface Dependency {
     issuer: string;
     request: string;
     kind: DependencyKind;
     id: string | null; // the shortened, resolved filename, if cannot resolve, it will be null
   }

   // the parse tree result, key is file id, value is its dependencies
   // if file is ignored, it will be null
   export type DependencyTree = Record<
     string,
     ReadonlyArray<Dependency> | null
   >;
   ```

2. `groupDependencyTreeByPackage(tree, context)`: group dependencies by nearest `package.json`

   ```typescript jsx
   export declare function groupDependencyTreeByPackage(
     tree: DependencyTree,
     context: string,
   ): DependencyTree;
   ```

3. `parseCircular(tree, skipDynamicImports, skipImports)`: parse circulars in dependency tree

   ```typescript jsx
   export declare function parseCircular(
     tree: DependencyTree,
     skipDynamicImports?: boolean,
     skipImports?: readonly (readonly [string, string])[],
   ): string[][];
   ```

## TODOs

- [ ] Supports HTML and HTML like modules
- [ ] Supports CSS and CSS like modules
- [ ] Prints interactive SVG

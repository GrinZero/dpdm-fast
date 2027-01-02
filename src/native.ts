import fs from 'fs';
import { createRequire } from 'module';
import os from 'os';
import path from 'path';
import { fileURLToPath } from 'url';
import type { Config, DependencyTree } from './types';

export interface NativeParseOptions {
  cwd?: string;
  context?: string;
  extensions?: string[];
  js?: string[];
  include?: string;
  exclude?: string;
  tsconfig?: string;
  transform?: boolean;
  symbol?: boolean;
  skipDynamicImports?: boolean;
  enableComments?: boolean;
}

export interface NativeNormalizedOptions {
  cwd: string;
  context: string;
  extensions: string[];
  js: string[];
  include: string;
  exclude: string;
  tsconfig?: string | null;
  transform: boolean;
  skipDynamicImports: boolean;
  enableComments: boolean;
}

export interface NativeCachedResolverInstance {
  resolve(context: string, request: string, extensions: string[]): string | null;
}

export interface NativeBinding {
  parseDependencyTree(
    entries: string[],
    options?: NativeParseOptions,
    onProgress?: (event: 'start' | 'end', target: string) => void,
  ): Promise<DependencyTree>;
  normalizeOptions(options?: NativeParseOptions): NativeNormalizedOptions;
  globFiles(pattern: string, cwd: string): string[];
  appendSuffix(request: string, extensions: string[]): string | null;
  simpleResolver(
    context: string,
    request: string,
    extensions: string[],
  ): string | null;
  NativeCachedResolver: new () => NativeCachedResolverInstance;
  shortenTree(context: string, tree: DependencyTree): DependencyTree;
  getPackageName(context: string, id: string): string | null;
  groupDependencyTreeByPackage(
    tree: DependencyTree,
    context: string,
  ): DependencyTree;
  groupEntriesByPackage(entries: string[], context: string): string[];
  uniqueCirculars(circulars: string[][]): string[][];
  groupCircularsByPackage(circulars: string[][], context: string): string[][];
  parseCircular(
    tree: DependencyTree,
    skipDynamicImports?: boolean,
    skipImports?: string[][],
  ): string[][];
  parseDependents(tree: DependencyTree): Record<string, string[]>;
  parseWarnings(
    tree: DependencyTree,
    dependents?: Record<string, string[]>,
    ignoreMissPatterns?: string[],
    ignoreSkipPatterns?: string[],
  ): string[];
  prettyTree(tree: DependencyTree, entries: string[], prefix?: string): string;
  prettyCircular(circulars: string[][], prefix?: string): string;
  prettyWarning(warnings: string[], prefix?: string): string;
  findConfigFile(cwd: string): string | null;
  loadConfig(cwd: string, configPath?: string): Config;
  runCli(args: string[]): number;
}

interface PlatformCandidate {
  pkg: string;
  triple: string;
}

function getCurrentDir(): string {
  if (typeof __dirname === 'string') {
    return __dirname;
  }
  const stack = new Error().stack || '';
  const match = stack.match(/file:\/\/[^\s)]+/);
  if (match) {
    const cleanUrl = match[0].replace(/:\d+:\d+$/, '');
    return path.dirname(fileURLToPath(cleanUrl));
  }
  return process.cwd();
}

function isMusl(): boolean {
  if (process.platform !== 'linux') {
    return false;
  }
  try {
    const report = (
      process as unknown as {
        report?: {
          getReport?: () => { header?: { glibcVersionRuntime?: string } };
        };
      }
    ).report?.getReport?.();
    if (report?.header) {
      return !report.header.glibcVersionRuntime;
    }
  } catch {
    // Fall through to filesystem check.
  }
  try {
    if (fs.existsSync('/etc/alpine-release')) {
      return true;
    }
    return fs.readFileSync('/usr/bin/ldd', 'utf8').includes('musl');
  } catch {
    return false;
  }
}

function getPlatformCandidates(): PlatformCandidate[] {
  const platform = os.platform();
  const arch = os.arch();
  const key = `${platform}-${arch}`;

  switch (key) {
    case 'darwin-arm64':
      return [{ pkg: 'dpdm-fast-darwin-arm64', triple: 'aarch64-apple-darwin' }];
    case 'darwin-x64':
      return [{ pkg: 'dpdm-fast-darwin-x64', triple: 'x86_64-apple-darwin' }];
    case 'linux-x64':
      return isMusl()
        ? [
            { pkg: 'dpdm-fast-linux-x64-musl', triple: 'x86_64-unknown-linux-musl' },
            { pkg: 'dpdm-fast-linux-x64-gnu', triple: 'x86_64-unknown-linux-gnu' },
          ]
        : [
            { pkg: 'dpdm-fast-linux-x64-gnu', triple: 'x86_64-unknown-linux-gnu' },
            { pkg: 'dpdm-fast-linux-x64-musl', triple: 'x86_64-unknown-linux-musl' },
          ];
    case 'linux-arm64':
      return isMusl()
        ? [
            { pkg: 'dpdm-fast-linux-arm64-musl', triple: 'aarch64-unknown-linux-musl' },
            { pkg: 'dpdm-fast-linux-arm64-gnu', triple: 'aarch64-unknown-linux-gnu' },
          ]
        : [
            { pkg: 'dpdm-fast-linux-arm64-gnu', triple: 'aarch64-unknown-linux-gnu' },
            { pkg: 'dpdm-fast-linux-arm64-musl', triple: 'aarch64-unknown-linux-musl' },
          ];
    case 'win32-x64':
      return [
        { pkg: '@sourcebug/dpdm-fast-win32-x64-msvc', triple: 'x86_64-pc-windows-msvc' },
        { pkg: '@sourcebug/dpdm-fast-win32-x64-msvc', triple: 'x86_64-pc-windows-gnu' },
      ];
    case 'win32-arm64':
      return [
        { pkg: '@sourcebug/dpdm-fast-win32-arm64-msvc', triple: 'aarch64-pc-windows-msvc' },
      ];
    default:
      return [{ pkg: `dpdm-fast-${key}`, triple: key }];
  }
}

let cachedBinding: NativeBinding | undefined;

export function getNativeBinding(): NativeBinding {
  if (cachedBinding) {
    return cachedBinding;
  }

  const currentDir = getCurrentDir();
  const packageRoot = path.resolve(currentDir, '..');
  const localRequire = createRequire(path.join(packageRoot, 'package.json'));

  const envPath = process.env.DPDM_NATIVE_PATH;
  if (envPath && fs.existsSync(envPath)) {
    cachedBinding = localRequire(path.resolve(envPath)) as NativeBinding;
    return cachedBinding;
  }

  const platformCandidates = getPlatformCandidates();
  const triedPackages = new Set<string>();
  const loadErrors: string[] = [];

  for (const { pkg } of platformCandidates) {
    if (triedPackages.has(pkg)) continue;
    triedPackages.add(pkg);
    try {
      cachedBinding = localRequire(`${pkg}/dpdm.node`) as NativeBinding;
      return cachedBinding;
    } catch (err) {
      const code = (err as NodeJS.ErrnoException)?.code;
      if (code !== 'MODULE_NOT_FOUND') {
        loadErrors.push(`${pkg}: ${(err as Error).message}`);
      }
    }
  }

  const localCandidates: string[] = [];
  for (const { triple } of platformCandidates) {
    localCandidates.push(path.join(packageRoot, 'native', triple, 'dpdm.node'));
    localCandidates.push(
      path.join(packageRoot, 'target', triple, 'release', 'dpdm.node'),
    );
  }
  localCandidates.push(path.join(packageRoot, 'native', 'dpdm.node'));

  for (const candidate of localCandidates) {
    if (fs.existsSync(candidate)) {
      cachedBinding = localRequire(candidate) as NativeBinding;
      return cachedBinding;
    }
  }

  const primaryPkg = platformCandidates[0]?.pkg || `dpdm-fast-${os.platform()}-${os.arch()}`;
  const errorDetail =
    loadErrors.length > 0 ? `\nLoad errors:\n  - ${loadErrors.join('\n  - ')}` : '';
  throw new Error(
    `Failed to load native dpdm addon for ${os.platform()}-${os.arch()}.\n` +
      `Expected optional dependency "${primaryPkg}" to be installed.\n` +
      `If you installed with "--no-optional" or on a different OS/CPU, reinstall without "--no-optional" ` +
      `or install "${primaryPkg}" explicitly.${errorDetail}\n` +
      `For local development, run "pnpm run build:native".`,
  );
}

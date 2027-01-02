/*!
 * Copyright 2019 acrazing <joking.young@gmail.com>. All rights reserved.
 * @since 2019-07-17 18:45:32
 */

import { getNativeBinding, NativeParseOptions } from './native';
import type { DependencyTree, ParseOptions, WarningOptions } from './types';

export type SkippedImport = readonly [string, string];

export type Resolver = (
  context: string,
  request: string,
  extensions: string[],
) => Promise<string | null>;

export const defaultOptions: ParseOptions = {
  cwd: process.cwd(),
  context: process.cwd(),
  extensions: [
    '',
    '.ts',
    '.tsx',
    '.mts',
    '.cts',
    '.mjs',
    '.cjs',
    '.js',
    '.jsx',
    '.json',
  ],
  js: ['.ts', '.tsx', '.mts', '.cts', '.mjs', '.cjs', '.js', '.jsx'],
  include: /.*/,
  exclude: /node_modules/,
  tsconfig: undefined,
  transform: false,
  skipDynamicImports: false,
  enableComments: false,
  onProgress: () => undefined,
};

export const defaultWarningOptions: WarningOptions = {
  ignoreMissWarnings: [],
  ignoreSkipWarnings: [],
};

export function normalizeOptions(
  options: Partial<ParseOptions> = {},
): ParseOptions {
  const nativeOpts: NativeParseOptions = {};
  if (options.cwd !== undefined) {
    nativeOpts.cwd = options.cwd;
  }
  if (options.context !== undefined) {
    nativeOpts.context = options.context;
  }
  if (options.extensions !== undefined) {
    nativeOpts.extensions = options.extensions;
  }
  if (options.js !== undefined) {
    nativeOpts.js = options.js;
  }
  if (options.include !== undefined) {
    nativeOpts.include = options.include.source;
  }
  if (options.exclude !== undefined) {
    nativeOpts.exclude = options.exclude.source;
  }
  if (options.tsconfig !== undefined) {
    nativeOpts.tsconfig = options.tsconfig;
  }
  if (options.transform !== undefined) {
    nativeOpts.transform = options.transform;
  }
  if (options.skipDynamicImports !== undefined) {
    nativeOpts.skipDynamicImports = options.skipDynamicImports;
  }
  if (options.enableComments !== undefined) {
    nativeOpts.enableComments = options.enableComments;
  }

  const normalized = getNativeBinding().normalizeOptions(nativeOpts);
  return {
    cwd: normalized.cwd,
    context: normalized.context,
    extensions: normalized.extensions,
    js: normalized.js,
    include: options.include ?? new RegExp(normalized.include),
    exclude: options.exclude ?? new RegExp(normalized.exclude),
    tsconfig: normalized.tsconfig ?? undefined,
    transform: normalized.transform,
    skipDynamicImports: normalized.skipDynamicImports,
    enableComments: normalized.enableComments,
    onProgress: options.onProgress ?? defaultOptions.onProgress,
  };
}

export async function globFiles(
  pattern: string,
  cwd: string,
): Promise<string[]> {
  return getNativeBinding().globFiles(pattern, cwd);
}

export async function appendSuffix(
  request: string,
  extensions: string[],
): Promise<string | null> {
  return getNativeBinding().appendSuffix(request, extensions);
}

export function createCachedSimpleResolver(): Resolver {
  const { NativeCachedResolver } = getNativeBinding();
  const resolver = new NativeCachedResolver();
  return async (context: string, request: string, extensions: string[]) => {
    return resolver.resolve(context, request, extensions);
  };
}

export const simpleResolver: Resolver = async (
  context: string,
  request: string,
  extensions: string[],
) => {
  return getNativeBinding().simpleResolver(context, request, extensions);
};

export function shortenTree(
  context: string,
  tree: DependencyTree,
): DependencyTree {
  return getNativeBinding().shortenTree(context, tree);
}

export function getPackageName(context: string, id: string): string | null {
  return getNativeBinding().getPackageName(context, id);
}

export function groupDependencyTreeByPackage(
  tree: DependencyTree,
  context: string,
): DependencyTree {
  return getNativeBinding().groupDependencyTreeByPackage(tree, context);
}

export function groupEntriesByPackage(
  entries: string[],
  context: string,
): string[] {
  return getNativeBinding().groupEntriesByPackage(entries, context);
}

export function uniqueCirculars(circulars: string[][]): string[][] {
  return getNativeBinding().uniqueCirculars(circulars);
}

export function groupCircularsByPackage(
  circulars: string[][],
  context: string,
): string[][] {
  return getNativeBinding().groupCircularsByPackage(circulars, context);
}

export function parseCircular(
  tree: DependencyTree,
  skipDynamicImports = false,
  skipImports: readonly SkippedImport[] = [],
): string[][] {
  return getNativeBinding().parseCircular(
    tree,
    skipDynamicImports,
    skipImports.map(([issuer, dep]) => [issuer, dep]),
  );
}

export function parseDependents(
  tree: DependencyTree,
): Record<string, string[]> {
  return getNativeBinding().parseDependents(tree);
}

export function parseWarnings(
  tree: DependencyTree,
  dependents?: Record<string, string[]>,
  options: Partial<WarningOptions> = {},
): string[] {
  const fullOptions = { ...defaultWarningOptions, ...options };
  return getNativeBinding().parseWarnings(
    tree,
    dependents,
    fullOptions.ignoreMissWarnings.map((re) => re.source),
    fullOptions.ignoreSkipWarnings.map((re) => re.source),
  );
}

export function prettyTree(
  tree: DependencyTree,
  entries: string[],
  prefix = '  ',
): string {
  return getNativeBinding().prettyTree(tree, entries, prefix);
}

export function prettyCircular(circulars: string[][], prefix = '  '): string {
  return getNativeBinding().prettyCircular(circulars, prefix);
}

export function prettyWarning(warnings: string[], prefix = '  '): string {
  return getNativeBinding().prettyWarning(warnings, prefix);
}

export function isEmpty(v: unknown): boolean {
  if (v == null) {
    return true;
  }
  for (const k in v as Record<string, unknown>) {
    if (Object.prototype.hasOwnProperty.call(v, k)) {
      return false;
    }
  }
  return true;
}

/*!
 * Copyright 2019 acrazing <joking.young@gmail.com>. All rights reserved.
 * @since 2019-07-17 18:45:32
 */

import { getNativeBinding, NativeParseOptions } from './native';
import type { DependencyTree, ParseOptions } from './types';

function toNativeParseOptions(
  options: Partial<ParseOptions>,
): NativeParseOptions {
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
  return nativeOpts;
}

/**
 * Parse dependency tree for the given entry file paths or globs using the Rust engine.
 *
 * @param entries - the entry glob list
 * @param options - parse options
 */
export async function parseDependencyTree(
  entries: string[] | string,
  options: Partial<ParseOptions> = {},
): Promise<DependencyTree> {
  const entryList = Array.isArray(entries) ? entries : [entries];
  const native = getNativeBinding();
  return native.parseDependencyTree(
    entryList,
    toNativeParseOptions(options),
    options.onProgress,
  );
}

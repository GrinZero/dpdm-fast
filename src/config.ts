/*!
 * Copyright 2019 acrazing <joking.young@gmail.com>. All rights reserved.
 * @since 2026-07-28 23:00:00
 */

import { getNativeBinding } from './native';
import type { Config } from './types';

export function defineConfig(config: Config): Config {
  return config;
}

export function findConfigFile(cwd: string): string | undefined {
  return getNativeBinding().findConfigFile(cwd) ?? undefined;
}

export async function loadConfig(
  cwd: string,
  configPath?: string,
): Promise<Config> {
  return getNativeBinding().loadConfig(cwd, configPath);
}

/*!
 * Copyright 2019 acrazing <joking.young@gmail.com>. All rights reserved.
 * @since 2026-07-28 23:00:00
 */

import fs from 'fs';
import os from 'os';
import path from 'path';
import { defineConfig, findConfigFile, loadConfig } from '../src/index';

describe('config', () => {
  const fixture = path.join(__dirname, '../fixtures/config');

  it('should return config untouched from defineConfig', () => {
    const cfg = { files: ['src/index.ts'], transform: true, circular: true };
    expect(defineConfig(cfg)).toBe(cfg);
  });

  it('should find and load TypeScript config files', async () => {
    expect(findConfigFile(fixture)).toBe(path.join(fixture, 'dpdm.config.ts'));
    await expect(loadConfig(fixture)).resolves.toEqual({
      files: ['src/index.ts'],
      tree: false,
      circular: true,
      warning: false,
      ignoreMissWarning: ['^vscode$'],
    });
  });

  it('should return empty object when no config file exists', async () => {
    const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'dpdm-cfg-empty-'));
    try {
      expect(findConfigFile(tmpDir)).toBeUndefined();
      await expect(loadConfig(tmpDir)).resolves.toEqual({});
    } finally {
      fs.rmSync(tmpDir, { recursive: true, force: true });
    }
  });

  it('should load explicit JSON and JS config files', async () => {
    const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'dpdm-cfg-explicit-'));
    try {
      const jsonPath = path.join(tmpDir, 'custom.json');
      fs.writeFileSync(
        jsonPath,
        JSON.stringify({
          files: ['a.ts'],
          transform: true,
          warning: false,
        }),
      );
      await expect(loadConfig(tmpDir, 'custom.json')).resolves.toEqual({
        files: ['a.ts'],
        transform: true,
        warning: false,
      });

      const mjsPath = path.join(tmpDir, 'dpdm.config.mjs');
      fs.writeFileSync(
        mjsPath,
        `export default { files: ['b.ts'], circular: false, symbol: true };\n`,
      );
      expect(findConfigFile(tmpDir)).toBe(mjsPath);
      await expect(loadConfig(tmpDir)).resolves.toEqual({
        files: ['b.ts'],
        circular: false,
        symbol: true,
      });

      const badJsonPath = path.join(tmpDir, 'bad.json');
      fs.writeFileSync(badJsonPath, JSON.stringify(['not-an-object']));
      await expect(loadConfig(tmpDir, 'bad.json')).rejects.toThrow(
        /should export an object/,
      );
    } finally {
      fs.rmSync(tmpDir, { recursive: true, force: true });
    }
  });
});

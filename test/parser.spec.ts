/*!
 * Copyright 2019 acrazing <joking.young@gmail.com>. All rights reserved.
 * @since 2026-05-09 14:35:00
 */

import fs from 'fs';
import os from 'os';
import path from 'path';
import {
  DependencyKind,
  groupCircularsByPackage,
  groupDependencyTreeByPackage,
  groupEntriesByPackage,
  parseCircular,
  parseDependencyTree,
} from '../src/index';

describe('parser', () => {
  const fixture = path.join(__dirname, '../fixtures/parser/monorepo');
  const transformFixture = path.join(__dirname, '../fixtures/transform');
  const symbolFixture = path.join(__dirname, '../fixtures/symbol');

  it('should parse relative entries from a custom cwd', async () => {
    const tree = await parseDependencyTree('packages/shared/src/index.ts', {
      cwd: fixture,
    });

    expect(tree).toEqual({
      'packages/shared/src/index.ts': [
        {
          issuer: 'packages/shared/src/index.ts',
          request: './dep',
          kind: DependencyKind.StaticExport,
          id: 'packages/shared/src/dep.ts',
        },
      ],
      'packages/shared/src/dep.ts': [],
    });
  });

  it('should parse entries with Windows path separators', async () => {
    const tree = await parseDependencyTree('packages\\shared\\src\\index.ts', {
      cwd: fixture,
    });

    expect(tree).toEqual({
      'packages/shared/src/index.ts': [
        {
          issuer: 'packages/shared/src/index.ts',
          request: './dep',
          kind: DependencyKind.StaticExport,
          id: 'packages/shared/src/dep.ts',
        },
      ],
      'packages/shared/src/dep.ts': [],
    });
  });

  it('should parse an absolute entry file path', async () => {
    const tree = await parseDependencyTree(
      path.join(fixture, 'packages/shared/src/index.ts'),
      {
        context: fixture,
      },
    );

    expect(tree).toEqual({
      'packages/shared/src/index.ts': [
        {
          issuer: 'packages/shared/src/index.ts',
          request: './dep',
          kind: DependencyKind.StaticExport,
          id: 'packages/shared/src/dep.ts',
        },
      ],
      'packages/shared/src/dep.ts': [],
    });
  });

  it('should resolve aliases from an absolute tsconfig path', async () => {
    const tree = await parseDependencyTree(
      path.join(fixture, 'packages/alias-user/src/index.ts'),
      {
        context: fixture,
        tsconfig: path.join(fixture, 'tsconfig.json'),
      },
    );

    expect(tree['packages/alias-user/src/index.ts']).toEqual([
      {
        issuer: 'packages/alias-user/src/index.ts',
        request: '~/dep',
        kind: DependencyKind.StaticImport,
        id: 'packages/shared/src/dep.ts',
      },
    ]);
  });

  it('should ignore imports preceded by @dpdm-ignore comments only when enableComments is true', async () => {
    const entries = [
      'packages/comment-ignore/src/index.ts',
      'packages/comment-ignore/src/cycle-b.ts',
    ];

    // Disabled by default (upstream dpdm v5.0 parity)
    const defaultTree = await parseDependencyTree(entries, {
      cwd: fixture,
    });
    expect(
      defaultTree['packages/comment-ignore/src/index.ts']?.length,
    ).toBeGreaterThan(0);
    expect(parseCircular(defaultTree)).toEqual([
      [
        'packages/comment-ignore/src/index.ts',
        'packages/comment-ignore/src/cycle-b.ts',
      ],
    ]);

    const tree = await parseDependencyTree(entries, {
      cwd: fixture,
      enableComments: true,
    });

    expect(tree['packages/comment-ignore/src/index.ts']).toEqual([]);
    expect(tree['packages/comment-ignore/src/cycle-b.ts']).toEqual([
      {
        issuer: 'packages/comment-ignore/src/cycle-b.ts',
        request: './index',
        kind: DependencyKind.StaticImport,
        id: 'packages/comment-ignore/src/index.ts',
      },
    ]);
    expect(tree['packages/shared/src/dep.ts']).toBeUndefined();
    expect(tree['packages/ui/src/index.ts']).toBeUndefined();
    expect(parseCircular(tree)).toEqual([]);

    expect(
      await parseDependencyTree(entries, {
        cwd: fixture,
        transform: true,
        enableComments: true,
      }),
    ).toEqual(tree);
  });

  it('should resolve and parse .mts, .cts, and .cjs modules by default', async () => {
    const tmpDir = fs.realpathSync.native(
      fs.mkdtempSync(path.join(os.tmpdir(), 'dpdm-dual-ext-')),
    );
    try {
      fs.writeFileSync(
        path.join(tmpDir, 'entry.mts'),
        "import './helper';\nimport './cjs_mod';\nexport const fromMts = 1;\n",
      );
      fs.writeFileSync(
        path.join(tmpDir, 'helper.cts'),
        "import './cjs_mod';\nexport const fromCts = 2;\n",
      );
      fs.writeFileSync(
        path.join(tmpDir, 'cjs_mod.cjs'),
        "const entry = require('./entry');\nmodule.exports = { entry };\n",
      );

      const tree = await parseDependencyTree('entry.mts', { cwd: tmpDir });
      expect(tree['entry.mts']?.map((d) => d.id)).toEqual([
        'helper.cts',
        'cjs_mod.cjs',
      ]);
      expect(tree['helper.cts']?.map((d) => d.id)).toEqual(['cjs_mod.cjs']);
      expect(tree['cjs_mod.cjs']?.map((d) => d.id)).toEqual(['entry.mts']);
      expect(parseCircular(tree).length).toBeGreaterThan(0);
    } finally {
      fs.rmSync(tmpDir, { recursive: true, force: true });
    }
  });

  it('should resolve dependencies from the nearest package tsconfig', async () => {
    const source = path.join(fixture, 'packages/ref-cycle/src');
    const tree = await parseDependencyTree('index.ts', {
      cwd: source,
    });

    expect(tree).toEqual({
      'index.ts': [
        {
          issuer: 'index.ts',
          request: '#ref-cycle/a.js',
          kind: DependencyKind.StaticExport,
          id: 'a.ts',
        },
      ],
      'a.ts': [
        {
          issuer: 'a.ts',
          request: './b.js',
          kind: DependencyKind.StaticImport,
          id: 'b.ts',
        },
      ],
      'b.ts': [
        {
          issuer: 'b.ts',
          request: './a.js',
          kind: DependencyKind.StaticImport,
          id: 'a.ts',
        },
      ],
    });
    expect(parseCircular(tree)).toEqual([['a.ts', 'b.ts']]);
  });

  it('should resolve dependencies from referenced tsconfig projects', async () => {
    const packages = path.join(fixture, 'packages');
    const tree = await parseDependencyTree('ref-cycle/src/index.ts', {
      cwd: packages,
      tsconfig: 'tsconfig.json',
    });

    expect(groupCircularsByPackage(parseCircular(tree), packages)).toEqual([
      ['@repo/ref-cycle'],
    ]);
  });

  it('should group dependencies and circulars by package', async () => {
    const tree = await parseDependencyTree(
      ['packages/app/src/index.ts', 'packages/ui/src/index.ts'],
      { cwd: fixture },
    );
    const packageTree = groupDependencyTreeByPackage(tree, fixture);

    expect(
      groupEntriesByPackage(
        [
          'packages/app/src/index.ts',
          'packages/ui/src/index.ts',
          'packages/app/src/local.ts',
        ],
        fixture,
      ),
    ).toEqual(['@repo/app', '@repo/ui']);
    expect(packageTree).toEqual({
      '@repo/app': [
        {
          issuer: '@repo/app',
          request: '../../shared/src',
          kind: DependencyKind.StaticImport,
          id: '@repo/shared',
        },
        {
          issuer: '@repo/app',
          request: '../../ui/src',
          kind: DependencyKind.StaticImport,
          id: '@repo/ui',
        },
      ],
      '@repo/ui': [
        {
          issuer: '@repo/ui',
          request: '../../shared/src',
          kind: DependencyKind.StaticImport,
          id: '@repo/shared',
        },
      ],
      '@repo/shared': [],
    });
    expect(parseCircular(packageTree)).toEqual([]);
  });

  it('should detect package-level circular dependencies', async () => {
    const tree = await parseDependencyTree(
      ['packages/cycle-a/src/index.ts', 'packages/cycle-b/src/index.ts'],
      {
        cwd: fixture,
      },
    );
    const packageTree = groupDependencyTreeByPackage(tree, fixture);

    const circulars = parseCircular(packageTree);
    expect(circulars).toHaveLength(1);
    expect(circulars[0].sort()).toEqual(['@repo/cycle-a', '@repo/cycle-b']);
  });

  it('should strip type-only imports when transform is enabled while keeping runtime and side-effect imports', async () => {
    const withoutTransform = await parseDependencyTree('index.ts', {
      cwd: transformFixture,
      transform: false,
    });
    expect(withoutTransform['index.ts']?.map((d) => d.request)).toEqual([
      './side-effect',
      './types',
      './mixed',
      './type-only-usage',
    ]);

    const withTransform = await parseDependencyTree('index.ts', {
      cwd: transformFixture,
      transform: true,
    });
    expect(withTransform['index.ts']?.map((d) => d.request)).toEqual([
      './side-effect',
      './mixed',
    ]);
    expect(withTransform['types.ts']).toBeUndefined();
    expect(withTransform['type-only-usage.ts']).toBeUndefined();
  });

  it('should skip dynamic imports in tree when skipDynamicImports is enabled', async () => {
    const fullTree = await parseDependencyTree('index.ts', {
      cwd: symbolFixture,
      skipDynamicImports: false,
    });
    expect(
      fullTree['index.ts']?.some(
        (d) => d.kind === DependencyKind.DynamicImport,
      ),
    ).toBe(true);
    expect(fullTree['lazy.ts']).toBeDefined();

    const skippedTree = await parseDependencyTree('index.ts', {
      cwd: symbolFixture,
      skipDynamicImports: true,
    });
    expect(
      skippedTree['index.ts']?.some(
        (d) => d.kind === DependencyKind.DynamicImport,
      ),
    ).toBe(false);
    expect(skippedTree['lazy.ts']).toBeUndefined();
  });

  it('should respect include, exclude, and js options', async () => {
    const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'dpdm-api-opts-'));
    try {
      fs.writeFileSync(
        path.join(tmpDir, 'index.ts'),
        `import './kept';\nimport './ignored';\nimport data from './data.json';\nexport { data };\n`,
      );
      fs.writeFileSync(path.join(tmpDir, 'kept.ts'), `export const a = 1;\n`);
      fs.writeFileSync(
        path.join(tmpDir, 'ignored.ts'),
        `import './kept';\nexport const b = 2;\n`,
      );
      fs.writeFileSync(path.join(tmpDir, 'data.json'), `{"ok": true}\n`);

      const tree = await parseDependencyTree('index.ts', {
        cwd: tmpDir,
        exclude: /ignored\.ts$/,
      });

      expect(tree['ignored.ts']).toBeNull();
      expect(tree['data.json']).toEqual([]);
      expect(tree['kept.ts']).toEqual([]);
      expect(tree['index.ts']?.map((d) => d.id)).toEqual([
        'kept.ts',
        'ignored.ts',
        'data.json',
      ]);
    } finally {
      fs.rmSync(tmpDir, { recursive: true, force: true });
    }
  });

  it('should invoke onProgress start and end callbacks for parsed files', async () => {
    const events: Array<{ event: 'start' | 'end'; target: string }> = [];
    const tree = await parseDependencyTree('packages/shared/src/index.ts', {
      cwd: fixture,
      onProgress(event, target) {
        events.push({ event, target });
      },
    });

    expect(Object.keys(tree).sort()).toEqual([
      'packages/shared/src/dep.ts',
      'packages/shared/src/index.ts',
    ]);
    const starts = events
      .filter((e) => e.event === 'start')
      .map((e) => e.target);
    const ends = events.filter((e) => e.event === 'end').map((e) => e.target);
    expect(starts).toHaveLength(2);
    expect(ends).toHaveLength(2);
    expect(starts.sort()).toEqual(ends.sort());
    expect(
      starts.every((t) => t.endsWith('index.ts') || t.endsWith('dep.ts')),
    ).toBe(true);
  });

  it('should expand glob patterns in entries', async () => {
    const tree = await parseDependencyTree('packages/cycle-*/src/index.ts', {
      cwd: fixture,
    });

    expect(tree['packages/cycle-a/src/index.ts']).toBeDefined();
    expect(tree['packages/cycle-b/src/index.ts']).toBeDefined();
  });

  it('should reject when specified tsconfig does not exist', async () => {
    await expect(
      parseDependencyTree('packages/shared/src/index.ts', {
        cwd: fixture,
        tsconfig: 'non-existent-tsconfig.json',
      }),
    ).rejects.toThrow(/not a file/);
  });

  it('should keep runtime imports in class extends factory arguments under transform while stripping type-only heritage refs', async () => {
    const tmpDir = fs.mkdtempSync(
      path.join(os.tmpdir(), 'dpdm-class-heritage-'),
    );
    try {
      fs.writeFileSync(
        path.join(tmpDir, 'a.ts'),
        [
          "import { make } from './factory';",
          "import { Value } from './b';",
          "import { TypeArg } from './type-arg';",
          "import { Iface } from './iface';",
          'export class Result extends make<TypeArg>()({ cause: Value }) implements Iface {}',
          '',
        ].join('\n'),
      );
      fs.writeFileSync(
        path.join(tmpDir, 'b.ts'),
        "import './a';\nexport class Value {}\n",
      );
      fs.writeFileSync(
        path.join(tmpDir, 'factory.ts'),
        'export const make = <T>() => (_: object) => class {};\n',
      );
      fs.writeFileSync(
        path.join(tmpDir, 'type-arg.ts'),
        'export type TypeArg = string;\n',
      );
      fs.writeFileSync(
        path.join(tmpDir, 'iface.ts'),
        'export interface Iface {}\n',
      );

      const tree = await parseDependencyTree(['a.ts', 'b.ts'], {
        cwd: tmpDir,
        transform: true,
      });

      expect(tree['a.ts']?.map((d) => d.id)).toEqual(['factory.ts', 'b.ts']);
      expect(tree['type-arg.ts']).toBeUndefined();
      expect(tree['iface.ts']).toBeUndefined();
      expect(parseCircular(tree)).toEqual([['a.ts', 'b.ts']]);
    } finally {
      fs.rmSync(tmpDir, { recursive: true, force: true });
    }
  });

  it('should expand inherited tsconfig ${configDir} paths against the leaf config and detect cycles', async () => {
    const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'dpdm-configdir-'));
    try {
      fs.mkdirSync(path.join(tmpDir, 'base', 'src'), { recursive: true });
      fs.mkdirSync(path.join(tmpDir, 'app', 'src'), { recursive: true });
      fs.writeFileSync(
        path.join(tmpDir, 'base', 'base.json'),
        JSON.stringify({
          compilerOptions: {
            paths: { '@local/*': ['${configDir}/src/*'] },
          },
        }),
      );
      fs.writeFileSync(
        path.join(tmpDir, 'app', 'tsconfig.json'),
        JSON.stringify({
          extends: '../base/base.json',
          include: ['src/**/*.ts'],
        }),
      );
      fs.writeFileSync(
        path.join(tmpDir, 'app', 'src', 'a.ts'),
        "import { b } from '@local/b';\nexport const a = b;\n",
      );
      fs.writeFileSync(
        path.join(tmpDir, 'app', 'src', 'b.ts'),
        "import './a';\nexport const b = 1;\n",
      );
      fs.writeFileSync(
        path.join(tmpDir, 'base', 'src', 'b.ts'),
        "export const b = 'wrong root';\n",
      );

      const tree = await parseDependencyTree('app/src/a.ts', {
        cwd: tmpDir,
        tsconfig: 'app/tsconfig.json',
      });

      expect(tree['app/src/a.ts']?.map((d) => d.id)).toEqual(['app/src/b.ts']);
      expect(tree['base/src/b.ts']).toBeUndefined();
      expect(parseCircular(tree)).toEqual([['app/src/a.ts', 'app/src/b.ts']]);
    } finally {
      fs.rmSync(tmpDir, { recursive: true, force: true });
    }
  });

  it('should isolate rootDirs by referenced project ownership when sharing a source root and match project TypeScript version for types@ exports', async () => {
    const tmpDir = fs.mkdtempSync(
      path.join(os.tmpdir(), 'dpdm-rootdirs-types-ver-'),
    );
    try {
      // 1. Shared `src` rootDirs distinguished by `include`
      fs.mkdirSync(path.join(tmpDir, 'src/app'), { recursive: true });
      fs.mkdirSync(path.join(tmpDir, 'src/tests'), { recursive: true });
      fs.mkdirSync(path.join(tmpDir, 'gen-app/app'), { recursive: true });
      fs.mkdirSync(path.join(tmpDir, 'gen-test/tests'), { recursive: true });
      fs.mkdirSync(path.join(tmpDir, 'node_modules/cfg'), { recursive: true });
      fs.mkdirSync(path.join(tmpDir, 'node_modules/typescript'), {
        recursive: true,
      });

      fs.writeFileSync(
        path.join(tmpDir, 'node_modules/typescript/package.json'),
        JSON.stringify({ name: 'typescript', version: '5.9.3' }),
      );
      fs.writeFileSync(
        path.join(tmpDir, 'node_modules/cfg/package.json'),
        JSON.stringify({
          name: 'cfg',
          exports: {
            '.': {
              'types@>=5.9.2': './modern.json',
              default: './legacy.json',
            },
          },
        }),
      );
      fs.writeFileSync(
        path.join(tmpDir, 'node_modules/cfg/modern.json'),
        JSON.stringify({
          compilerOptions: {
            paths: { '@modern/*': ['${configDir}/src/app/*'] },
          },
        }),
      );
      fs.writeFileSync(
        path.join(tmpDir, 'node_modules/cfg/legacy.json'),
        JSON.stringify({}),
      );
      fs.writeFileSync(
        path.join(tmpDir, 'tsconfig.json'),
        JSON.stringify({
          files: [],
          references: [
            { path: './tsconfig.app.json' },
            { path: './tsconfig.test.json' },
          ],
        }),
      );
      fs.writeFileSync(
        path.join(tmpDir, 'tsconfig.app.json'),
        JSON.stringify({
          extends: 'cfg',
          include: ['src/app'],
          compilerOptions: { rootDirs: ['src', 'gen-app'] },
        }),
      );
      fs.writeFileSync(
        path.join(tmpDir, 'tsconfig.test.json'),
        JSON.stringify({
          include: ['src/tests'],
          compilerOptions: { rootDirs: ['src', 'gen-test'] },
        }),
      );
      fs.writeFileSync(
        path.join(tmpDir, 'src/app/a.ts'),
        "import { f } from './fixture';\nimport { h } from '@modern/helper';\nexport const a = [f, h];\n",
      );
      fs.writeFileSync(
        path.join(tmpDir, 'src/app/helper.ts'),
        'export const h = 1;\n',
      );
      fs.writeFileSync(
        path.join(tmpDir, 'gen-app/app/fixture.ts'),
        "export const f = 'app';\n",
      );
      fs.writeFileSync(
        path.join(tmpDir, 'src/tests/a.ts'),
        "import { f } from './fixture';\nexport const t = f;\n",
      );
      fs.writeFileSync(
        path.join(tmpDir, 'gen-test/tests/fixture.ts'),
        "import './a';\nexport const f = 'test';\n",
      );

      const tree = await parseDependencyTree(
        ['src/app/a.ts', 'src/tests/a.ts'],
        {
          cwd: tmpDir,
          tsconfig: 'tsconfig.json',
        },
      );

      expect(tree['src/app/a.ts']?.map((d) => d.id)).toEqual([
        'gen-app/app/fixture.ts',
        'src/app/helper.ts',
      ]);
      expect(tree['src/tests/a.ts']?.map((d) => d.id)).toEqual([
        'gen-test/tests/fixture.ts',
      ]);
      expect(parseCircular(tree)).toEqual([
        ['src/tests/a.ts', 'gen-test/tests/fixture.ts'],
      ]);
    } finally {
      fs.rmSync(tmpDir, { recursive: true, force: true });
    }
  });

  it('should not treat typeof import() type queries as runtime dynamic imports with or without transform', async () => {
    const tmpDir = fs.mkdtempSync(
      path.join(os.tmpdir(), 'dpdm-typeof-import-'),
    );
    try {
      // 1. Type-query only (issue #31 repro)
      fs.writeFileSync(
        path.join(tmpDir, 'handler.ts'),
        "export interface Options { store?: typeof import('./store').store }\nexport const key = 1;\n",
      );
      fs.writeFileSync(
        path.join(tmpDir, 'store.ts'),
        "import { key } from './handler';\nexport const store = { key };\n",
      );

      for (const transform of [false, true]) {
        const tree = await parseDependencyTree('store.ts', {
          cwd: tmpDir,
          transform,
        });
        expect(tree['handler.ts']).toEqual([]);
        expect(parseCircular(tree)).toEqual([]);
      }

      // 2. Expression-level dynamic import + type query in the same file
      fs.writeFileSync(
        path.join(tmpDir, 'mixed.ts'),
        [
          "export interface Options { store?: typeof import('./store').store }",
          'export const key = 1;',
          "export const loadRuntime = () => import('./runtime');",
          '',
        ].join('\n'),
      );
      fs.writeFileSync(
        path.join(tmpDir, 'runtime.ts'),
        "import { key } from './mixed';\nexport const runtime = { key };\n",
      );
      fs.writeFileSync(
        path.join(tmpDir, 'store-mixed.ts'),
        "import { key } from './mixed';\nexport const store = { key };\n",
      );

      for (const transform of [false, true]) {
        const tree = await parseDependencyTree('store-mixed.ts', {
          cwd: tmpDir,
          transform,
        });
        expect(tree['mixed.ts']).toEqual([
          {
            issuer: 'mixed.ts',
            request: './runtime',
            kind: DependencyKind.DynamicImport,
            id: 'runtime.ts',
          },
        ]);
        expect(parseCircular(tree)).toEqual([['mixed.ts', 'runtime.ts']]);
        expect(parseCircular(tree, true)).toEqual([]);
      }

      // 3. @dpdm-ignore before exported dynamic import (SWC fallback path)
      fs.writeFileSync(
        path.join(tmpDir, 'ignored-main.ts'),
        [
          'export const key = 1;',
          '// @dpdm-ignore',
          "export const load = import('./ignored-feature');",
          '',
        ].join('\n'),
      );
      fs.writeFileSync(
        path.join(tmpDir, 'ignored-feature.ts'),
        "import { key } from './ignored-main';\nexport const feature = { key };\n",
      );

      for (const transform of [false, true]) {
        const tree = await parseDependencyTree(
          ['ignored-main.ts', 'ignored-feature.ts'],
          { cwd: tmpDir, transform, enableComments: true },
        );
        expect(tree['ignored-main.ts']).toEqual([]);
        expect(parseCircular(tree)).toEqual([]);

        const defaultTree = await parseDependencyTree(
          ['ignored-main.ts', 'ignored-feature.ts'],
          { cwd: tmpDir, transform },
        );
        expect(defaultTree['ignored-main.ts']).toHaveLength(1);
        expect(parseCircular(defaultTree)).toEqual([
          ['ignored-main.ts', 'ignored-feature.ts'],
        ]);
      }
    } finally {
      fs.rmSync(tmpDir, { recursive: true, force: true });
    }
  });

  it('should root tree key order at entries for overlapping cycles and stay deterministic on globs', async () => {
    const overlappingFixture = path.join(
      __dirname,
      '../fixtures/overlapping-cycles',
    );

    const treeB = await parseDependencyTree('b.ts', {
      cwd: overlappingFixture,
    });
    expect(Object.keys(treeB)).toEqual(['b.ts', 'c.ts', 'a.ts']);
    expect(parseCircular(treeB)).toEqual([
      ['b.ts', 'c.ts', 'a.ts'],
      ['c.ts', 'a.ts'],
      ['b.ts', 'c.ts'],
    ]);

    const treeA = await parseDependencyTree('a.ts', {
      cwd: overlappingFixture,
    });
    expect(Object.keys(treeA)).toEqual(['a.ts', 'b.ts', 'c.ts']);
    expect(parseCircular(treeA)).toEqual([
      ['a.ts', 'b.ts', 'c.ts'],
      ['b.ts', 'c.ts'],
    ]);

    const treeC = await parseDependencyTree('c.ts', {
      cwd: overlappingFixture,
    });
    expect(Object.keys(treeC)).toEqual(['c.ts', 'a.ts', 'b.ts']);
    expect(parseCircular(treeC)).toEqual([
      ['c.ts', 'a.ts', 'b.ts'],
      ['c.ts', 'a.ts'],
    ]);

    // Multi-file glob is deterministic across repeated runs
    for (let i = 0; i < 5; i++) {
      const globTree = await parseDependencyTree('*.ts', {
        cwd: overlappingFixture,
      });
      expect(Object.keys(globTree)).toEqual(['a.ts', 'b.ts', 'c.ts']);
      expect(parseCircular(globTree)).toEqual([
        ['a.ts', 'b.ts', 'c.ts'],
        ['b.ts', 'c.ts'],
      ]);
    }
  });

  it('should reject parseDependencyTree on malformed explicit tsconfig and succeed on malformed auto-discovered tsconfig', async () => {
    const tmpDir = fs.mkdtempSync(
      path.join(os.tmpdir(), 'dpdm-tsconfig-errors-'),
    );
    try {
      fs.writeFileSync(
        path.join(tmpDir, 'index.ts'),
        "import './dep';\n",
      );
      fs.writeFileSync(
        path.join(tmpDir, 'dep.ts'),
        'export const dep = 1;\n',
      );
      fs.writeFileSync(
        path.join(tmpDir, 'tsconfig.json'),
        '{\n  "compilerOptions": {\n    "paths": { broken }\n  }\n}\n',
      );

      // Explicit malformed tsconfig rejects Promise with path & line/column details
      await expect(
        parseDependencyTree('index.ts', {
          cwd: tmpDir,
          tsconfig: 'tsconfig.json',
        }),
      ).rejects.toThrow(/tsconfig\.json.*line 3/i);

      // Explicit directory tsconfig rejects Promise
      fs.mkdirSync(path.join(tmpDir, 'subdir'));
      await expect(
        parseDependencyTree('index.ts', {
          cwd: tmpDir,
          tsconfig: 'subdir',
        }),
      ).rejects.toThrow(/not a file/i);

      // Auto-discovered malformed tsconfig does not reject
      const tree = await parseDependencyTree('index.ts', {
        cwd: tmpDir,
      });
      expect(tree['index.ts']).toEqual([
        {
          issuer: 'index.ts',
          request: './dep',
          kind: DependencyKind.StaticImport,
          id: 'dep.ts',
        },
      ]);
    } finally {
      fs.rmSync(tmpDir, { recursive: true, force: true });
    }
  });
});

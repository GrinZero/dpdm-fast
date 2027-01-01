/*!
 * Copyright 2019 acrazing <joking.young@gmail.com>. All rights reserved.
 * @since 2019-07-17 18:45:47
 */

import fs from 'fs';
import os from 'os';
import path from 'path';
import {
  appendSuffix,
  createCachedSimpleResolver,
  Dependency,
  DependencyKind,
  DependencyTree,
  getPackageName,
  globFiles,
  groupCircularsByPackage,
  groupDependencyTreeByPackage,
  groupEntriesByPackage,
  isEmpty,
  normalizeOptions,
  parseCircular,
  parseDependents,
  parseWarnings,
  prettyCircular,
  prettyTree,
  prettyWarning,
  shortenTree,
  simpleResolver,
  uniqueCirculars,
} from '../src/index';

function stripAnsi(input: string): string {
  return input.replace(/\x1b\[[0-9;]*m/g, '');
}

describe('util', () => {
  it('should resolve correctly', async () => {
    const tmpDir = fs.realpathSync.native(
      fs.mkdtempSync(path.join(os.tmpdir(), 'dpdm-ut-resolver-')),
    );
    try {
      const srcDir = path.join(tmpDir, 'src');
      fs.mkdirSync(path.join(srcDir, 'bin'), { recursive: true });
      fs.writeFileSync(path.join(srcDir, 'bin/dpdm.ts'), '');
      fs.writeFileSync(path.join(srcDir, 'index.ts'), '');

      const parentDir = path.join(tmpDir, 'node_modules/dpdm-ut-parent');
      fs.mkdirSync(parentDir, { recursive: true });
      fs.writeFileSync(
        path.join(parentDir, 'package.json'),
        JSON.stringify({
          name: 'dpdm-ut-parent',
          version: '1.0.0',
          main: 'index.js',
          dependencies: {
            'dpdm-ut-deep': '^1.0.0',
          },
        }),
      );
      fs.writeFileSync(path.join(parentDir, 'index.js'), '');

      const nestedDeepDir = path.join(parentDir, 'node_modules/dpdm-ut-deep');
      fs.mkdirSync(nestedDeepDir, { recursive: true });
      fs.writeFileSync(
        path.join(nestedDeepDir, 'package.json'),
        JSON.stringify({
          name: 'dpdm-ut-deep',
          version: '1.0.0',
          main: 'index.js',
        }),
      );
      fs.writeFileSync(path.join(nestedDeepDir, 'index.js'), '');

      const topDeepDir = path.join(tmpDir, 'node_modules/dpdm-ut-deep');
      fs.mkdirSync(topDeepDir, { recursive: true });
      fs.writeFileSync(
        path.join(topDeepDir, 'package.json'),
        JSON.stringify({
          name: 'dpdm-ut-deep',
          version: '2.0.0',
          main: 'index.js',
        }),
      );
      fs.writeFileSync(path.join(topDeepDir, 'index.js'), '');

      const ext = ['', '.js', '.jsx', '.ts', '.tsx', '.json'];
      const local = await simpleResolver(srcDir, './bin/dpdm', ext);
      const index = await simpleResolver(srcDir, '.', ext);
      const pkg = await simpleResolver(srcDir, 'dpdm-ut-parent', ext);
      const deepPkg = await simpleResolver(
        path.dirname(pkg!),
        'dpdm-ut-deep',
        ext,
      );
      const notFound = await simpleResolver(srcDir, './utils.tsx', ext);

      expect([local, index, pkg, deepPkg, notFound]).toEqual([
        path.join(srcDir, 'bin/dpdm.ts'),
        path.join(srcDir, 'index.ts'),
        path.join(parentDir, 'index.js'),
        path.join(nestedDeepDir, 'index.js'),
        null,
      ]);

      const cached = createCachedSimpleResolver();
      expect(await cached(srcDir, './bin/dpdm', ext)).toBe(
        path.join(srcDir, 'bin/dpdm.ts'),
      );
      expect(await cached(srcDir, 'fs', ext)).toBe('fs');
      expect(await cached(srcDir, 'dpdm-ut-parent', ext)).toBe(
        path.join(parentDir, 'index.js'),
      );
      expect(await cached(srcDir, './missing', ext)).toBeNull();
    } finally {
      fs.rmSync(tmpDir, { recursive: true, force: true });
    }
  });

  it('should append suffix for files and directories', async () => {
    const extFixture = path.join(__dirname, '../fixtures/extensions');
    const exts = ['', '.ts', '.mjs', '.js', '.json'];

    expect(await appendSuffix(path.join(extFixture, 'js-file'), exts)).toBe(
      path.join(extFixture, 'js-file.js'),
    );
    expect(await appendSuffix(path.join(extFixture, 'module'), exts)).toBe(
      path.join(extFixture, 'module.mjs'),
    );
    expect(
      await appendSuffix(path.join(extFixture, 'does-not-exist'), exts),
    ).toBeNull();

    const pkgFixture = path.join(__dirname, '../fixtures/package-json/module');
    expect(await appendSuffix(pkgFixture, exts)).toBe(
      path.join(pkgFixture, 'index.mjs'),
    );
  });

  it('should glob files from cwd', async () => {
    const monorepo = path.join(__dirname, '../fixtures/parser/monorepo');
    const matched = await globFiles('packages/cycle-*/src/index.ts', monorepo);
    expect(matched.sort()).toEqual([
      'packages/cycle-a/src/index.ts',
      'packages/cycle-b/src/index.ts',
    ]);

    const winMatched = await globFiles(
      'packages\\shared\\src\\index.ts',
      monorepo,
    );
    expect(winMatched).toEqual(['packages/shared/src/index.ts']);
  });

  it('should normalize parse options', () => {
    const monorepo = path.join(__dirname, '../fixtures/parser/monorepo');
    const defaults = normalizeOptions({ cwd: monorepo });
    expect(defaults.extensions).toEqual([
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
    ]);
    expect(defaults.js).toEqual([
      '.ts',
      '.tsx',
      '.mts',
      '.cts',
      '.mjs',
      '.cjs',
      '.js',
      '.jsx',
    ]);
    expect(defaults.enableComments).toBe(false);

    const normalized = normalizeOptions({
      cwd: monorepo,
      extensions: ['.ts', '.js'],
      enableComments: true,
    });
    expect(normalized.cwd).toBe(monorepo);
    expect(normalized.context).toBe(monorepo);
    expect(normalized.extensions).toEqual(['', '.ts', '.js']);
    expect(normalized.enableComments).toBe(true);
    expect(normalized.tsconfig).toBe(path.join(monorepo, 'tsconfig.json'));

    expect(() =>
      normalizeOptions({
        cwd: monorepo,
        tsconfig: 'missing.json',
      }),
    ).toThrow(/not a file/);
  });

  it('should shorten dependency tree paths relative to context', () => {
    const context = '/workspace/app';
    const tree: DependencyTree = {
      '/workspace/app/src/a.ts': [
        {
          issuer: '/workspace/app/src/a.ts',
          request: './b',
          kind: DependencyKind.StaticImport,
          id: '/workspace/app/src/b.ts',
        },
        {
          issuer: '/workspace/app/src/a.ts',
          request: 'missing',
          kind: DependencyKind.StaticImport,
          id: null,
        },
      ],
      '/workspace/app/src/b.ts': null,
    };

    expect(shortenTree(context, tree)).toEqual({
      'src/a.ts': [
        {
          issuer: 'src/a.ts',
          request: './b',
          kind: DependencyKind.StaticImport,
          id: 'src/b.ts',
        },
        {
          issuer: 'src/a.ts',
          request: 'missing',
          kind: DependencyKind.StaticImport,
          id: null,
        },
      ],
      'src/b.ts': null,
    });
  });

  it('should resolve package names and deduplicate circulars', () => {
    const monorepo = path.join(__dirname, '../fixtures/parser/monorepo');
    expect(getPackageName(monorepo, 'packages/app/src/index.ts')).toBe(
      '@repo/app',
    );
    expect(getPackageName(monorepo, 'fs')).toBe('fs');

    expect(
      uniqueCirculars([
        ['a', 'b', 'c'],
        ['b', 'c', 'a'],
        ['c', 'a', 'b'],
        ['x', 'y'],
      ]),
    ).toEqual([
      ['a', 'b', 'c'],
      ['x', 'y'],
    ]);

    expect(
      groupCircularsByPackage(
        [
          ['packages/cycle-a/src/index.ts', 'packages/cycle-b/src/index.ts'],
          ['packages/cycle-b/src/index.ts', 'packages/cycle-a/src/index.ts'],
        ],
        monorepo,
      ),
    ).toEqual([['@repo/cycle-a', '@repo/cycle-b']]);

    // Wrap-around duplicate package when file cycle starts mid-package (a2 -> b -> a1)
    expect(
      groupCircularsByPackage(
        [
          [
            'packages/cycle-a/src/other.ts',
            'packages/cycle-b/src/index.ts',
            'packages/cycle-a/src/index.ts',
          ],
          ['packages/cycle-a/src/index.ts', 'packages/cycle-a/src/other.ts'],
        ],
        monorepo,
      ),
    ).toEqual([['@repo/cycle-a', '@repo/cycle-b'], ['@repo/cycle-a']]);

    expect(
      groupEntriesByPackage(
        ['packages/app/src/index.ts', 'packages/app/src/other.ts'],
        monorepo,
      ),
    ).toEqual(['@repo/app']);

    const tree: DependencyTree = {
      'packages/app/src/index.ts': [
        {
          issuer: 'packages/app/src/index.ts',
          request: '../../shared/src',
          kind: DependencyKind.StaticImport,
          id: 'packages/shared/src/index.ts',
        },
      ],
      'packages/shared/src/index.ts': [],
    };
    expect(groupDependencyTreeByPackage(tree, monorepo)).toEqual({
      '@repo/app': [
        {
          issuer: '@repo/app',
          request: '../../shared/src',
          kind: DependencyKind.StaticImport,
          id: '@repo/shared',
        },
      ],
      '@repo/shared': [],
    });
  });

  describe('When parsing circular', () => {
    function dependencyFactory(
      id: string,
      issuer: string = '',
      kind = DependencyKind.StaticImport,
    ): Dependency {
      return {
        issuer,
        request: '',
        kind,
        id,
      };
    }

    describe('When tree is empty', () => {
      const tree = {};
      it('Should return empty array', () => {
        const actual = parseCircular(tree);
        expect(actual.length).toBe(0);
      });
    });

    describe('When tree has just a root with no dependencies', () => {
      const tree = { a: [] };
      it('Should return empty array', () => {
        const actual = parseCircular(tree);
        expect(actual.length).toBe(0);
      });
    });

    describe('When tree has 2 nodes, no cycle', () => {
      const tree = { a: [dependencyFactory('b')], b: [] };
      it('Should return empty array', () => {
        const actual = parseCircular(tree);
        expect(actual.length).toBe(0);
      });
    });

    describe('When tree has 2 nodes, with cycle', () => {
      const id1 = 'a';
      const id2 = 'b';
      const tree = {
        [id1]: [dependencyFactory(id2)],
        [id2]: [dependencyFactory(id1)],
      };

      let actual: Array<string[]>;
      beforeAll(() => {
        actual = parseCircular(tree);
      });

      it('Should return non-empty array', () => {
        expect(actual.length).toBeGreaterThan(0);
      });

      it('Should count only one cycle', () => {
        expect(actual.length).toBe(1);
      });

      it('Should include the ids involved in the cycle', () => {
        expect(actual[0]).toMatchObject([id1, id2]);
      });
    });

    describe('When tree has a deep cycle', () => {
      const ids = ['a', 'b', 'c'];
      const tree = {
        [ids[0]]: [dependencyFactory(ids[1])],
        [ids[1]]: [dependencyFactory(ids[2])],
        [ids[2]]: [dependencyFactory(ids[0])],
      };

      let actual: Array<string[]>;
      beforeAll(() => {
        actual = parseCircular(tree);
      });

      it('Should return non-empty array', () => {
        expect(actual.length).toBeGreaterThan(0);
      });

      it('Should count only one cycle', () => {
        expect(actual.length).toBe(1);
      });

      it('Should include the ids involved in the cycle', () => {
        expect(actual[0]).toMatchObject(ids);
      });
    });

    describe('When tree has 2 cycles with no intersection', () => {
      const tree = {
        left1: [dependencyFactory('left2')],
        left2: [dependencyFactory('left1')],
        right1: [dependencyFactory('right2')],
        right2: [dependencyFactory('right1')],
      };

      let actual: Array<string[]>;
      beforeAll(() => {
        actual = parseCircular(tree);
      });

      it('Should return non-empty array', () => {
        expect(actual.length).toBeGreaterThan(0);
      });

      it('Should count two cycles', () => {
        expect(actual.length).toBe(2);
      });

      it('Should include the ids involved in the cycle', () => {
        expect(actual[0]).toMatchObject(['left1', 'left2']);
        expect(actual[1]).toMatchObject(['right1', 'right2']);
      });
    });

    describe('When tree has 2 cycles from common node', () => {
      const tree = {
        start: [dependencyFactory('left'), dependencyFactory('right')],
        left: [dependencyFactory('start')],
        right: [dependencyFactory('start')],
      };

      let actual: Array<string[]>;
      beforeAll(() => {
        actual = parseCircular(tree);
      });

      it('Should return non-empty array', () => {
        expect(actual.length).toBeGreaterThan(0);
      });

      it('Should count two cycles', () => {
        expect(actual.length).toBe(2);
      });

      it('Should include the ids involved in the cycle', () => {
        expect(actual[0]).toMatchObject(['start', 'left']);
        expect(actual[1]).toMatchObject(['start', 'right']);
      });
    });

    describe('When tree has 2 cycles with multi-node intersection', () => {
      const tree = {
        start: [dependencyFactory('mid')],
        mid: [dependencyFactory('left'), dependencyFactory('right')],
        left: [dependencyFactory('start')],
        right: [dependencyFactory('start')],
      };

      let actual: Array<string[]>;
      beforeAll(() => {
        actual = parseCircular(tree);
      });

      it('Should return non-empty array', () => {
        expect(actual.length).toBeGreaterThan(0);
      });

      it('Should count two cycles', () => {
        expect(actual.length).toBe(2);
      });

      it('Should include the ids involved in the cycle', () => {
        expect(actual[0]).toMatchObject(['start', 'mid', 'left']);
        expect(actual[1]).toMatchObject(['start', 'mid', 'right']);
      });
    });

    describe('When tree has overlapping cycles in the same SCC', () => {
      it('Should match upstream parseCircular traversal order for identical ordered trees', () => {
        const depsA = [
          dependencyFactory('b', 'a'),
          dependencyFactory('c', 'a'),
        ];
        const depsB = [dependencyFactory('c', 'b')];
        const depsC = [
          dependencyFactory('a', 'c'),
          dependencyFactory('b', 'c'),
        ];

        expect(parseCircular({ a: depsA, b: depsB, c: depsC })).toEqual([
          ['a', 'b', 'c'],
          ['b', 'c'],
        ]);
        expect(parseCircular({ b: depsB, c: depsC, a: depsA })).toEqual([
          ['b', 'c', 'a'],
          ['c', 'a'],
          ['b', 'c'],
        ]);
        expect(parseCircular({ c: depsC, a: depsA, b: depsB })).toEqual([
          ['c', 'a', 'b'],
          ['c', 'a'],
        ]);
      });
    });

    describe('When dynamic imports should be skipped', () => {
      it('Should ignore dynamic import edges when skipDynamicImports is true', () => {
        const tree = {
          a: [dependencyFactory('b', 'a', DependencyKind.StaticImport)],
          b: [dependencyFactory('a', 'b', DependencyKind.DynamicImport)],
        };
        expect(parseCircular(tree, false)).toEqual([['a', 'b']]);
        expect(parseCircular(tree, true)).toEqual([]);
      });
    });

    describe('When skip imports are specified', () => {
      it('Should not skip imports when the skip list is empty', () => {
        const tree = {
          a: [dependencyFactory('b', 'a')],
          b: [dependencyFactory('a', 'b')],
        };

        expect(parseCircular(tree, false, [])).toEqual([['a', 'b']]);
      });

      it('Should ignore a matching import edge when parsing circulars', () => {
        const tree = {
          a: [dependencyFactory('b', 'a')],
          b: [dependencyFactory('a', 'b')],
        };

        expect(parseCircular(tree, false, [['b', 'a']])).toEqual([]);
      });

      it('Should only ignore the specified import edge', () => {
        const tree = {
          start: [
            dependencyFactory('left', 'start'),
            dependencyFactory('right', 'start'),
          ],
          left: [dependencyFactory('start', 'left')],
          right: [dependencyFactory('start', 'right')],
        };

        const actual = parseCircular(tree, false, [['left', 'start']]);
        expect(actual).toHaveLength(1);
        expect(actual[0]).toMatchObject(['start', 'right']);
      });

      it('Should support regexp patterns for skipped imports', () => {
        const tree = {
          'src/a.js': [
            dependencyFactory('src/b.js', 'src/a.js'),
            dependencyFactory('src/c.js', 'src/a.js'),
          ],
          'src/b.js': [dependencyFactory('src/a.js', 'src/b.js')],
          'src/c.js': [dependencyFactory('src/a.js', 'src/c.js')],
        };

        expect(parseCircular(tree, false, [['src/a.js', '.*']])).toEqual([]);
      });

      it('Should not match skipped imports by prefix', () => {
        const tree = {
          a: [dependencyFactory('bc', 'a')],
          bc: [dependencyFactory('a', 'bc')],
        };

        expect(parseCircular(tree, false, [['a', 'b']])).toEqual([['a', 'bc']]);
      });
    });
  });

  describe('When parsing dependents and warnings', () => {
    it('Should parse sorted reverse dependents', () => {
      const tree: DependencyTree = {
        'src/c.ts': [
          {
            issuer: 'src/c.ts',
            request: './shared',
            kind: DependencyKind.StaticImport,
            id: 'src/shared.ts',
          },
        ],
        'src/a.ts': [
          {
            issuer: 'src/a.ts',
            request: './shared',
            kind: DependencyKind.StaticImport,
            id: 'src/shared.ts',
          },
        ],
        'src/b.ts': [
          {
            issuer: 'src/b.ts',
            request: './shared',
            kind: DependencyKind.StaticImport,
            id: 'src/shared.ts',
          },
        ],
        'src/shared.ts': null,
      };

      const dependents = parseDependents(tree);
      expect(dependents).toEqual({
        'src/shared.ts': ['src/a.ts', 'src/b.ts', 'src/c.ts'],
      });

      expect(parseWarnings(tree, dependents)).toEqual([
        'skip "src/shared.ts", issuers: "src/a.ts", "src/b.ts" (1 more...)',
      ]);
    });

    it('Should report node builtin warnings', () => {
      const tree: DependencyTree = {
        'src/index.ts': [
          {
            issuer: 'src/index.ts',
            request: 'fs',
            kind: DependencyKind.StaticImport,
            id: 'fs',
          },
        ],
        fs: [],
      };

      expect(parseWarnings(tree)).toEqual(['node "fs"']);
    });

    it('Should ignore miss warnings matching import request patterns', () => {
      const tree = {
        'src/index.ts': [
          {
            issuer: 'src/index.ts',
            request: 'vscode',
            kind: DependencyKind.StaticImport,
            id: null,
          },
          {
            issuer: 'src/index.ts',
            request: 'missing-runtime',
            kind: DependencyKind.StaticImport,
            id: null,
          },
        ],
      };

      expect(
        parseWarnings(tree, undefined, {
          ignoreMissWarnings: [/^vscode$/],
        }),
      ).toEqual(['miss "missing-runtime" in "src/index.ts"']);
    });

    it('Should ignore skip warnings matching skipped file patterns', () => {
      const tree = {
        'src/index.ts': [
          {
            issuer: 'src/index.ts',
            request: 'pkg',
            kind: DependencyKind.StaticImport,
            id: 'node_modules/pkg/index.js',
          },
          {
            issuer: 'src/index.ts',
            request: './ignored',
            kind: DependencyKind.StaticImport,
            id: 'src/ignored.ts',
          },
        ],
        'node_modules/pkg/index.js': null,
        'src/ignored.ts': null,
      };

      expect(
        parseWarnings(tree, undefined, {
          ignoreSkipWarnings: [/^node_modules\//],
        }),
      ).toEqual(['skip "src/ignored.ts", issuers: "src/index.ts"']);
    });
  });

  describe('Pretty formatters and helpers', () => {
    it('Should format dependency tree, circulars, and warnings', () => {
      const tree: DependencyTree = {
        'a.ts': [
          {
            issuer: 'a.ts',
            request: './b',
            kind: DependencyKind.StaticImport,
            id: 'b.ts',
          },
          {
            issuer: 'a.ts',
            request: 'fs',
            kind: DependencyKind.StaticImport,
            id: 'fs',
          },
        ],
        'b.ts': [
          {
            issuer: 'b.ts',
            request: './c',
            kind: DependencyKind.StaticImport,
            id: 'c.ts',
          },
        ],
        'c.ts': [
          {
            issuer: 'c.ts',
            request: './b',
            kind: DependencyKind.StaticImport,
            id: 'b.ts',
          },
        ],
        fs: [],
      };

      const treeText = stripAnsi(prettyTree(tree, ['a.ts']));
      expect(treeText.split('\n')).toEqual([
        '  - 0) a.ts',
        '      - 1) b.ts',
        '      ·   - 2) c.ts',
        '      ·       - 1) b.ts',
        '      - 3) fs',
      ]);

      expect(stripAnsi(prettyCircular([['a.ts', 'b.ts']]))).toBe(
        '  1) a.ts -> b.ts',
      );
      expect(
        stripAnsi(prettyWarning(['miss "x" in "a.ts"', 'node "fs"'])),
      ).toBe('  1) miss "x" in "a.ts"\n  2) node "fs"');
    });

    it('Should check emptiness accurately', () => {
      expect(isEmpty(null)).toBe(true);
      expect(isEmpty(undefined)).toBe(true);
      expect(isEmpty({})).toBe(true);
      expect(isEmpty([])).toBe(true);
      expect(isEmpty({ a: 1 })).toBe(false);
      expect(isEmpty([1])).toBe(false);
    });
  });
});

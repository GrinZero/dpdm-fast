#!/usr/bin/env node
'use strict';

const fs = require('fs');
const path = require('path');
const { PLATFORMS } = require('./platforms');

const repoRoot = path.resolve(__dirname, '..');
const args = process.argv.slice(2);

let artifactsDir = path.join(repoRoot, 'native');
let outDir = path.join(repoRoot, 'npm');
let strict = false;
let injectOptionalDeps = false;

for (let i = 0; i < args.length; i++) {
  if (args[i] === '--artifacts-dir' && args[i + 1]) {
    artifactsDir = path.resolve(repoRoot, args[++i]);
  } else if (args[i] === '--out-dir' && args[i + 1]) {
    outDir = path.resolve(repoRoot, args[++i]);
  } else if (args[i] === '--strict') {
    strict = true;
  } else if (args[i] === '--inject-optional-deps') {
    injectOptionalDeps = true;
  }
}

const rootPkg = JSON.parse(
  fs.readFileSync(path.join(repoRoot, 'package.json'), 'utf8'),
);
const licensePath = path.join(repoRoot, 'LICENSE');
const hasLicense = fs.existsSync(licensePath);

let stagedCount = 0;

for (const target of PLATFORMS) {
  const candidates = [
    path.join(artifactsDir, target.triple, 'dpdm.node'),
    path.join(artifactsDir, target.pkg, 'dpdm.node'),
    path.join(artifactsDir, `dpdm-${target.triple}.node`),
  ];
  const addonSrc = candidates.find((p) => fs.existsSync(p));

  if (!addonSrc) {
    if (strict) {
      console.error(
        `Missing native addon for ${target.pkg} (${target.triple}). Searched:\n` +
          candidates.map((c) => `  - ${c}`).join('\n'),
      );
      process.exit(1);
    }
    continue;
  }

  const pkgDir = path.join(outDir, target.pkg);
  fs.rmSync(pkgDir, { recursive: true, force: true });
  fs.mkdirSync(pkgDir, { recursive: true });

  const destAddon = path.join(pkgDir, 'dpdm.node');
  fs.copyFileSync(addonSrc, destAddon);
  if (hasLicense) {
    fs.copyFileSync(licensePath, path.join(pkgDir, 'LICENSE'));
  }

  const manifest = {
    name: target.pkg,
    version: rootPkg.version,
    description: `Prebuilt native binary for ${rootPkg.name} (${target.triple}).`,
    os: target.os,
    cpu: target.cpu,
    ...(target.libc ? { libc: target.libc } : {}),
    main: 'dpdm.node',
    files: ['dpdm.node'],
    preferUnplugged: true,
    engines: rootPkg.engines || { node: '>=18' },
    license: rootPkg.license,
    author: rootPkg.author,
    repository: rootPkg.repository,
    bugs: rootPkg.bugs,
    homepage: rootPkg.homepage,
    publishConfig: rootPkg.publishConfig,
  };

  fs.writeFileSync(
    path.join(pkgDir, 'package.json'),
    JSON.stringify(manifest, null, 2) + '\n',
  );
  fs.writeFileSync(
    path.join(pkgDir, 'README.md'),
    `# ${target.pkg}\n\nPrebuilt native N-API binary (\`${target.triple}\`) for [\`${rootPkg.name}\`](https://www.npmjs.com/package/${rootPkg.name}).\n`,
  );

  const sizeMB = (fs.statSync(destAddon).size / (1024 * 1024)).toFixed(2);
  console.log(`Staged ${target.pkg}@${rootPkg.version} (${sizeMB} MB)`);
  stagedCount++;
}

if (stagedCount === 0) {
  console.error(
    `No platform native addons found under ${artifactsDir}. Run "pnpm run build:native" first.`,
  );
  process.exit(1);
}

console.log(`Staged ${stagedCount} platform package(s) into ${path.relative(repoRoot, outDir)}/`);

if (injectOptionalDeps) {
  const pkgPath = path.join(repoRoot, 'package.json');
  const nextPkg = JSON.parse(fs.readFileSync(pkgPath, 'utf8'));
  nextPkg.optionalDependencies = Object.fromEntries(
    PLATFORMS.map((p) => [p.pkg, nextPkg.version]),
  );
  fs.writeFileSync(pkgPath, JSON.stringify(nextPkg, null, 2) + '\n');
  console.log(
    `Injected ${PLATFORMS.length} optionalDependencies into package.json for v${nextPkg.version}`,
  );
}

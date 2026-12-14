#!/usr/bin/env node
'use strict';

/**
 * One-time bootstrap helper for npm OIDC Trusted Publishing.
 *
 * npm requires a package to exist on npmjs.com before you can configure a
 * Trusted Publisher on its settings page. Run this once (after `npm login`):
 *
 *   node scripts/bootstrap-oidc-packages.js            # dry-run (checks existence)
 *   node scripts/bootstrap-oidc-packages.js --publish  # publishes 0.0.0-bootstrap.0 stubs for missing platform packages
 */

const { spawnSync } = require('child_process');
const fs = require('fs');
const os = require('os');
const path = require('path');
const { ALL_PLATFORMS } = require('./platforms');

const repoRoot = path.resolve(__dirname, '..');
const rootPkg = JSON.parse(
  fs.readFileSync(path.join(repoRoot, 'package.json'), 'utf8'),
);
const doPublish = process.argv.includes('--publish');
const bootstrapVersion = '0.0.0-bootstrap.0';

function existsOnNpm(pkgName) {
  const res = spawnSync('npm', ['view', pkgName, 'version'], {
    stdio: 'ignore',
  });
  return res.status === 0;
}

if (doPublish) {
  const whoami = spawnSync('npm', ['whoami'], { encoding: 'utf8' });
  if (whoami.status !== 0) {
    console.error('You are not logged into npm. Run `npm login` first.');
    process.exit(1);
  }
  console.log(`Logged in to npm as: ${whoami.stdout.trim()}`);
}

const tmpBase = fs.mkdtempSync(path.join(os.tmpdir(), 'dpdm-oidc-bootstrap-'));

try {
  for (const target of ALL_PLATFORMS) {
    if (existsOnNpm(target.pkg)) {
      console.log(`[exists]  ${target.pkg}`);
      continue;
    }

    if (!doPublish) {
      console.log(`[missing] ${target.pkg} (pass --publish to create placeholder)`);
      continue;
    }

    const dir = path.join(tmpBase, target.pkg);
    fs.mkdirSync(dir, { recursive: true });
    const manifest = {
      name: target.pkg,
      version: bootstrapVersion,
      description: `Prebuilt native binary for ${rootPkg.name} (${target.triple}).`,
      os: target.os,
      cpu: target.cpu,
      ...(target.libc ? { libc: target.libc } : {}),
      license: rootPkg.license,
      repository: rootPkg.repository,
      publishConfig: rootPkg.publishConfig,
    };
    fs.writeFileSync(
      path.join(dir, 'package.json'),
      JSON.stringify(manifest, null, 2) + '\n',
    );
    fs.writeFileSync(
      path.join(dir, 'README.md'),
      `# ${target.pkg}\n\nBootstrap placeholder for npm OIDC Trusted Publishing.\n`,
    );

    console.log(`[publish] ${target.pkg}@${bootstrapVersion} (--tag bootstrap)...`);
    const pub = spawnSync(
      'npm',
      ['publish', '--access', 'public', '--tag', 'bootstrap'],
      { cwd: dir, stdio: 'inherit' },
    );
    if (pub.status !== 0) {
      console.error(`Failed to publish bootstrap stub for ${target.pkg}`);
      process.exit(pub.status || 1);
    }
  }
} finally {
  fs.rmSync(tmpBase, { recursive: true, force: true });
}

console.log('\nConfigure GitHub Actions Trusted Publisher on each package:');
console.log('  Organization / User : GrinZero');
console.log('  Repository          : dpdm-fast');
console.log('  Workflow filename   : release.yml');
console.log('  Environment         : (leave empty)\n');

for (const name of [rootPkg.name, ...ALL_PLATFORMS.map((p) => p.pkg)]) {
  console.log(`  https://www.npmjs.com/package/${name}/access`);
}

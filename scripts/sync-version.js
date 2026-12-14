#!/usr/bin/env node
'use strict';

const fs = require('fs');
const path = require('path');
const { PLATFORMS } = require('./platforms');

const repoRoot = path.resolve(__dirname, '..');
const pkgJsonPath = path.join(repoRoot, 'package.json');
const cargoTomlPath = path.join(repoRoot, 'Cargo.toml');

const arg = process.argv[2];

function readCargoVersion(content) {
  const m = content.match(/^\[package\][\s\S]*?^version\s*=\s*"([^"]+)"/m);
  return m ? m[1] : null;
}

if (arg === '--check') {
  const pkg = JSON.parse(fs.readFileSync(pkgJsonPath, 'utf8'));
  const cargo = fs.readFileSync(cargoTomlPath, 'utf8');
  const cargoVer = readCargoVersion(cargo);
  const errors = [];

  if (cargoVer !== pkg.version) {
    errors.push(`Cargo.toml version (${cargoVer}) !== package.json version (${pkg.version})`);
  }

  const optDeps = pkg.optionalDependencies || {};
  for (const p of PLATFORMS) {
    if (optDeps[p.pkg] !== pkg.version) {
      errors.push(
        `optionalDependencies["${p.pkg}"] (${optDeps[p.pkg]}) !== package.json version (${pkg.version})`,
      );
    }
  }

  if (errors.length > 0) {
    console.error('Version mismatch detected:\n' + errors.map((e) => `  - ${e}`).join('\n'));
    process.exit(1);
  }
  console.log(`All manifests synchronized at v${pkg.version}`);
  process.exit(0);
}

if (!arg) {
  console.error('Usage: node scripts/sync-version.js <version | --check>');
  process.exit(1);
}

const nextVersion = arg.replace(/^v/, '');
if (!/^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?$/.test(nextVersion)) {
  console.error(`Invalid semver version: ${arg}`);
  process.exit(1);
}

const pkg = JSON.parse(fs.readFileSync(pkgJsonPath, 'utf8'));
pkg.version = nextVersion;
pkg.optionalDependencies = Object.fromEntries(
  PLATFORMS.map((p) => [p.pkg, nextVersion]),
);
fs.writeFileSync(pkgJsonPath, JSON.stringify(pkg, null, 2) + '\n');

const cargo = fs.readFileSync(cargoTomlPath, 'utf8');
const updatedCargo = cargo.replace(
  /(^\[package\][\s\S]*?^version\s*=\s*")([^"]+)(")/m,
  `$1${nextVersion}$3`,
);
fs.writeFileSync(cargoTomlPath, updatedCargo);

console.log(`Synchronized package.json, optionalDependencies, and Cargo.toml to ${nextVersion}`);

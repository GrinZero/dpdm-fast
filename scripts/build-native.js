#!/usr/bin/env node
'use strict';

const { spawnSync } = require('child_process');
const fs = require('fs');
const os = require('os');
const path = require('path');

const repoRoot = path.resolve(__dirname, '..');
const args = process.argv.slice(2);

let target = null;
let release = true;
let useCross = false;
let outPath = null;

for (let i = 0; i < args.length; i++) {
  const arg = args[i];
  if (arg === '--debug') {
    release = false;
  } else if (arg === '--release') {
    release = true;
  } else if (arg === '--cross') {
    useCross = true;
  } else if (arg === '--target' && args[i + 1]) {
    target = args[++i];
  } else if (arg === '--out' && args[i + 1]) {
    outPath = args[++i];
  }
}

const platformArchToTriple = {
  'darwin-arm64': 'aarch64-apple-darwin',
  'darwin-x64': 'x86_64-apple-darwin',
  'linux-arm64': 'aarch64-unknown-linux-gnu',
  'linux-x64': 'x86_64-unknown-linux-gnu',
  'win32-x64': 'x86_64-pc-windows-msvc',
  'win32-arm64': 'aarch64-pc-windows-msvc',
};

const hostKey = `${os.platform()}-${os.arch()}`;
const resolvedTriple = target || platformArchToTriple[hostKey] || hostKey;

const cargoCmd = useCross ? 'cross' : 'cargo';
const cargoArgs = [
  'build',
  '--lib',
  '--features',
  'napi',
  '--message-format=json-render-diagnostics',
];

if (release) {
  cargoArgs.push('--release');
}
if (target) {
  cargoArgs.push('--target', target);
}

const env = { ...process.env };
// Linux musl cdylib addons must link dynamically against musl libc (standard napi-rs requirement).
if (resolvedTriple.includes('linux-musl')) {
  const existing = env.RUSTFLAGS ? `${env.RUSTFLAGS} ` : '';
  if (!existing.includes('crt-static')) {
    env.RUSTFLAGS = `${existing}-C target-feature=-crt-static`.trim();
  }
}

const res = spawnSync(cargoCmd, cargoArgs, {
  cwd: repoRoot,
  env,
  encoding: 'utf8',
  stdio: ['inherit', 'pipe', 'inherit'],
});

if (res.status !== 0) {
  process.exit(res.status || 1);
}

let cdylibPath = null;
for (const line of res.stdout.split('\n')) {
  if (!line.trim()) continue;
  try {
    const msg = JSON.parse(line);
    if (
      msg.reason === 'compiler-artifact' &&
      msg.target &&
      Array.isArray(msg.target.crate_types) &&
      msg.target.crate_types.includes('cdylib') &&
      Array.isArray(msg.filenames)
    ) {
      cdylibPath = msg.filenames.find(
        (f) => f.endsWith('.dylib') || f.endsWith('.so') || f.endsWith('.dll'),
      );
    }
  } catch {
    // Ignore non-json lines.
  }
}

if (!cdylibPath || !fs.existsSync(cdylibPath)) {
  console.error('Failed to locate compiled cdylib artifact from cargo output.');
  process.exit(1);
}

const destFile = outPath
  ? path.resolve(repoRoot, outPath)
  : path.join(repoRoot, 'native', resolvedTriple, 'dpdm.node');
fs.mkdirSync(path.dirname(destFile), { recursive: true });
fs.copyFileSync(cdylibPath, destFile);

// Ensure local symbols are stripped on macOS/Linux even when rust-objcopy is unavailable.
if (release) {
  if (process.platform === 'darwin' && resolvedTriple.includes('apple-darwin')) {
    spawnSync('strip', ['-x', destFile], { stdio: 'ignore' });
  } else if (
    process.platform === 'linux' &&
    resolvedTriple.includes('unknown-linux') &&
    resolvedTriple.startsWith(os.arch() === 'arm64' ? 'aarch64' : 'x86_64')
  ) {
    spawnSync('strip', ['--strip-unneeded', destFile], { stdio: 'ignore' });
  }
}

const sizeMB = (fs.statSync(destFile).size / (1024 * 1024)).toFixed(2);
console.log(
  `Built native addon: ${path.relative(repoRoot, destFile)} (${sizeMB} MB)`,
);

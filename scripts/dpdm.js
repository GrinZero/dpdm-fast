#!/usr/bin/env node
'use strict';

const fs = require('fs');
const os = require('os');
const path = require('path');
const { spawnSync } = require('child_process');

const packageRoot = path.resolve(__dirname, '..');
const args = process.argv.slice(2);

function runExternalBinary(binFile) {
  try {
    if (process.platform !== 'win32') {
      fs.chmodSync(binFile, 0o755);
    }
  } catch {
    // Ignore read-only filesystem errors.
  }

  const res = spawnSync(binFile, args, { stdio: 'inherit' });
  if (res.error) {
    console.error(`Failed to execute ${binFile}: ${res.error.message}`);
    process.exit(1);
  }
  if (res.signal) {
    process.kill(process.pid, res.signal);
  }
  process.exit(res.status ?? 1);
}

// 1. Explicit standalone binary override.
if (process.env.DPDM_BINARY_PATH) {
  runExternalBinary(path.resolve(process.env.DPDM_BINARY_PATH));
}

// 2. Fast path: execute CLI in-process via the single platform N-API addon (zero fork/exec overhead).
function tryRunViaNativeAddon() {
  const libNativePath = path.join(packageRoot, 'lib', 'native.js');
  if (fs.existsSync(libNativePath)) {
    try {
      const { getNativeBinding } = require(libNativePath);
      const native = getNativeBinding();
      if (native && typeof native.runCli === 'function') {
        const exitCode = native.runCli(['dpdm', ...args]);
        process.exit(exitCode);
      }
    } catch (err) {
      // Only fall through to local Rust binary fallback if the addon wasn't built yet.
      if (!fs.existsSync(path.join(packageRoot, 'Cargo.toml'))) {
        console.error(err instanceof Error ? err.message : String(err));
        process.exit(1);
      }
    }
  }
}

tryRunViaNativeAddon();

// 3. Local dev fallback: spawn cargo-built standalone binary if present.
const key = `${os.platform()}-${os.arch()}`;
const tripleCandidates = {
  'darwin-arm64': ['aarch64-apple-darwin'],
  'darwin-x64': ['x86_64-apple-darwin'],
  'linux-arm64': ['aarch64-unknown-linux-gnu', 'aarch64-unknown-linux-musl'],
  'linux-x64': ['x86_64-unknown-linux-gnu', 'x86_64-unknown-linux-musl'],
  'win32-x64': ['x86_64-pc-windows-msvc', 'x86_64-pc-windows-gnu'],
  'win32-arm64': ['aarch64-pc-windows-msvc'],
}[key] || [key];

const binName = process.platform === 'win32' ? 'dpdm.exe' : 'dpdm';
const localBinCandidates = [
  ...tripleCandidates.map((t) =>
    path.join(packageRoot, 'target', t, 'release', binName),
  ),
  path.join(packageRoot, 'target', 'release', binName),
];

for (const candidate of localBinCandidates) {
  if (fs.existsSync(candidate)) {
    runExternalBinary(candidate);
  }
}

console.error(
  `Failed to locate native dpdm runtime for ${key}.\n` +
    `Run "pnpm run build:native && pnpm run build" for local development, ` +
    `or reinstall "dpdm-fast" with optional dependencies enabled.`,
);
process.exit(1);

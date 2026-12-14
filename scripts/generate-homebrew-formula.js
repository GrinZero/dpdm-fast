#!/usr/bin/env node
'use strict';

const fs = require('fs');
const path = require('path');

const args = process.argv.slice(2);
let version = null;
let checksumsPath = null;
let outPath = null;

for (let i = 0; i < args.length; i++) {
  if (args[i] === '--version' && args[i + 1]) version = args[++i].replace(/^v/, '');
  else if (args[i] === '--checksums' && args[i + 1]) checksumsPath = args[++i];
  else if (args[i] === '--out' && args[i + 1]) outPath = args[++i];
}

if (!version || !checksumsPath || !outPath) {
  console.error(
    'Usage: node scripts/generate-homebrew-formula.js --version <ver> --checksums <SHA256SUMS.txt> --out <dpdm-fast.rb>',
  );
  process.exit(1);
}

const sums = {};
for (const line of fs.readFileSync(checksumsPath, 'utf8').split(/\r?\n/)) {
  const m = line.trim().match(/^([0-9a-fA-F]{64})\s+\*?(.+)$/);
  if (m) {
    sums[m[2]] = m[1].toLowerCase();
  }
}

const repo = 'https://github.com/GrinZero/dpdm-fast';
const base = `${repo}/releases/download/v${version}`;

function sha(file) {
  return sums[file] || 'MISSING_SHA256';
}

const formula = `class DpdmFast < Formula
  desc "High-performance static dependency analyzer for JavaScript and TypeScript written in Rust"
  homepage "${repo}"
  version "${version}"
  license "MIT"

  on_macos do
    if Hardware::CPU.arm?
      url "${base}/dpdm-aarch64-apple-darwin.tar.xz"
      sha256 "${sha('dpdm-aarch64-apple-darwin.tar.xz')}"
    else
      url "${base}/dpdm-x86_64-apple-darwin.tar.xz"
      sha256 "${sha('dpdm-x86_64-apple-darwin.tar.xz')}"
    end
  end

  on_linux do
    if Hardware::CPU.arm?
      url "${base}/dpdm-aarch64-unknown-linux-gnu.tar.xz"
      sha256 "${sha('dpdm-aarch64-unknown-linux-gnu.tar.xz')}"
    else
      url "${base}/dpdm-x86_64-unknown-linux-gnu.tar.xz"
      sha256 "${sha('dpdm-x86_64-unknown-linux-gnu.tar.xz')}"
    end
  end

  def install
    bin.install "dpdm"
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/dpdm --version")
  end
end
`;

fs.mkdirSync(path.dirname(path.resolve(outPath)), { recursive: true });
fs.writeFileSync(outPath, formula);
console.log(`Generated Homebrew formula: ${outPath}`);

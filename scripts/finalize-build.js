#!/usr/bin/env node
'use strict';

const fs = require('fs');
const path = require('path');

const repoRoot = path.resolve(__dirname, '..');
const libDir = path.join(repoRoot, 'lib');
const cjsDir = path.join(repoRoot, 'cjs');

function rewriteEsmDir(dir) {
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      rewriteEsmDir(full);
    } else if (entry.name.endsWith('.js')) {
      const mjsPath = full.replace(/\.js$/, '.mjs');
      let code = fs.readFileSync(full, 'utf8');
      code = code.replace(
        /((?:from|import)\s+['"])(\.\.?\/[^'"]+?)(['"])/g,
        (match, pre, spec, post) => {
          if (/\.(?:m?js|cjs|json|node)$/.test(spec)) {
            return match;
          }
          return `${pre}${spec}.mjs${post}`;
        },
      );
      fs.writeFileSync(mjsPath, code, 'utf8');
      fs.unlinkSync(full);
    } else if (entry.name.endsWith('.js.map')) {
      fs.unlinkSync(full);
    }
  }
}

function mergeCjsDir(srcDir, destDir) {
  if (!fs.existsSync(srcDir)) return;
  fs.mkdirSync(destDir, { recursive: true });
  for (const entry of fs.readdirSync(srcDir, { withFileTypes: true })) {
    const srcPath = path.join(srcDir, entry.name);
    const destPath = path.join(destDir, entry.name);
    if (entry.isDirectory()) {
      mergeCjsDir(srcPath, destPath);
    } else if (entry.name.endsWith('.js')) {
      fs.renameSync(srcPath, destPath);
    }
  }
}

rewriteEsmDir(libDir);
mergeCjsDir(cjsDir, libDir);
fs.rmSync(cjsDir, { recursive: true, force: true });

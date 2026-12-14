'use strict';

/**
 * Single source of truth for all prebuilt distribution targets.
 * Set `npm: false` for targets that only publish standalone GitHub Release archives for now.
 */
const ALL_PLATFORMS = [
  {
    pkg: 'dpdm-fast-darwin-arm64',
    triple: 'aarch64-apple-darwin',
    os: ['darwin'],
    cpu: ['arm64'],
    binExt: '',
    archiveExt: 'tar.xz',
    npm: true,
  },
  {
    pkg: 'dpdm-fast-darwin-x64',
    triple: 'x86_64-apple-darwin',
    os: ['darwin'],
    cpu: ['x64'],
    binExt: '',
    archiveExt: 'tar.xz',
    npm: true,
  },
  {
    pkg: 'dpdm-fast-linux-x64-gnu',
    triple: 'x86_64-unknown-linux-gnu',
    os: ['linux'],
    cpu: ['x64'],
    libc: ['glibc'],
    binExt: '',
    archiveExt: 'tar.xz',
    npm: true,
  },
  {
    pkg: 'dpdm-fast-linux-x64-musl',
    triple: 'x86_64-unknown-linux-musl',
    os: ['linux'],
    cpu: ['x64'],
    libc: ['musl'],
    binExt: '',
    archiveExt: 'tar.xz',
    npm: true,
  },
  {
    pkg: 'dpdm-fast-linux-arm64-gnu',
    triple: 'aarch64-unknown-linux-gnu',
    os: ['linux'],
    cpu: ['arm64'],
    libc: ['glibc'],
    binExt: '',
    archiveExt: 'tar.xz',
    npm: true,
  },
  {
    pkg: 'dpdm-fast-linux-arm64-musl',
    triple: 'aarch64-unknown-linux-musl',
    os: ['linux'],
    cpu: ['arm64'],
    libc: ['musl'],
    binExt: '',
    archiveExt: 'tar.xz',
    npm: true,
  },
  {
    pkg: '@sourcebug/dpdm-fast-win32-x64-msvc',
    triple: 'x86_64-pc-windows-msvc',
    os: ['win32'],
    cpu: ['x64'],
    binExt: '.exe',
    archiveExt: 'zip',
    npm: true,
  },
  {
    pkg: '@sourcebug/dpdm-fast-win32-arm64-msvc',
    triple: 'aarch64-pc-windows-msvc',
    os: ['win32'],
    cpu: ['arm64'],
    binExt: '.exe',
    archiveExt: 'zip',
    npm: true,
  },
];

const PLATFORMS = ALL_PLATFORMS.filter((p) => p.npm);

module.exports = { PLATFORMS, ALL_PLATFORMS };

use dashmap::DashMap;
use rustc_hash::{FxBuildHasher, FxHashMap};
use serde::Deserialize;
use serde_json::Value;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    File,
    Dir,
    Symlink,
    Other,
}

#[derive(Debug, Clone)]
pub struct PkgJsonInfo {
    pub name: Option<String>,
    pub module: Option<String>,
    pub main: Option<String>,
}

#[derive(Deserialize)]
struct RawPkgJson {
    name: Option<Value>,
    module: Option<Value>,
    main: Option<Value>,
}

pub struct DirEntries {
    pub entries: FxHashMap<OsString, EntryKind>,
    canonical: OnceLock<Option<PathBuf>>,
    canonical_str: OnceLock<Option<String>>,
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    lower_entries: OnceLock<FxHashMap<String, (OsString, EntryKind)>>,
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    has_uppercase: bool,
}

impl DirEntries {
    fn read_from_disk(dir: &Path) -> Option<Self> {
        let rd = fs::read_dir(dir).ok()?;
        let mut entries: FxHashMap<OsString, EntryKind> =
            FxHashMap::with_capacity_and_hasher(32, Default::default());
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        let mut has_uppercase = false;

        for entry_res in rd {
            let Ok(entry) = entry_res else {
                continue;
            };
            let name = entry.file_name();
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            if !has_uppercase {
                if let Some(s) = name.to_str() {
                    if s.bytes().any(|b| b.is_ascii_uppercase()) {
                        has_uppercase = true;
                    }
                }
            }
            let kind = match entry.file_type() {
                Ok(ft) => {
                    if ft.is_symlink() {
                        EntryKind::Symlink
                    } else if ft.is_file() {
                        EntryKind::File
                    } else if ft.is_dir() {
                        EntryKind::Dir
                    } else {
                        EntryKind::Other
                    }
                }
                Err(_) => EntryKind::Other,
            };
            entries.insert(name, kind);
        }

        Some(Self {
            entries,
            canonical: OnceLock::new(),
            canonical_str: OnceLock::new(),
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            lower_entries: OnceLock::new(),
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            has_uppercase,
        })
    }

    #[inline]
    pub fn canonical_dir(&self, raw_dir: &Path) -> Option<&Path> {
        self.canonical
            .get_or_init(|| crate::utils::path::canonicalize_clean(raw_dir).ok())
            .as_deref()
    }

    #[inline]
    pub fn canonical_dir_str(&self, raw_dir: &Path) -> Option<&str> {
        self.canonical_str
            .get_or_init(|| {
                let p = self.canonical_dir(raw_dir).unwrap_or(raw_dir);
                Some(p.to_string_lossy().into_owned())
            })
            .as_deref()
    }

    #[inline]
    pub fn lookup(&self, name: &OsStr) -> Option<(&OsStr, EntryKind)> {
        if let Some((k, &v)) = self.entries.get_key_value(name) {
            return Some((k.as_os_str(), v));
        }

        #[cfg(any(target_os = "macos", target_os = "windows"))]
        {
            if let Some(s) = name.to_str() {
                if self.has_uppercase || s.bytes().any(|b| b.is_ascii_uppercase()) {
                    let map = self.lower_entries.get_or_init(|| {
                        let mut m = FxHashMap::with_capacity_and_hasher(
                            self.entries.len(),
                            Default::default(),
                        );
                        for (k, &v) in &self.entries {
                            if let Some(ks) = k.to_str() {
                                m.insert(ks.to_ascii_lowercase(), (k.clone(), v));
                            }
                        }
                        m
                    });
                    let lower = s.to_ascii_lowercase();
                    if let Some((orig, kind)) = map.get(&lower) {
                        return Some((orig.as_os_str(), *kind));
                    }
                }
            }
        }

        None
    }
}

/// Thread-safe directory-level filesystem, canonicalization, and package.json cache.
pub struct FsCache {
    dirs: DashMap<PathBuf, Option<Arc<DirEntries>>, FxBuildHasher>,
    symlink_meta: DashMap<PathBuf, Option<(bool, bool)>, FxBuildHasher>,
    symlink_canon: DashMap<PathBuf, Option<PathBuf>, FxBuildHasher>,
    pkg_json: DashMap<PathBuf, Option<Arc<PkgJsonInfo>>, FxBuildHasher>,
}

impl Default for FsCache {
    fn default() -> Self {
        Self::new()
    }
}

impl FsCache {
    pub fn new() -> Self {
        Self {
            dirs: DashMap::with_capacity_and_hasher(256, FxBuildHasher),
            symlink_meta: DashMap::with_hasher(FxBuildHasher),
            symlink_canon: DashMap::with_hasher(FxBuildHasher),
            pkg_json: DashMap::with_capacity_and_hasher(64, FxBuildHasher),
        }
    }

    #[inline]
    pub fn get_dir(&self, dir: &Path) -> Option<Arc<DirEntries>> {
        if let Some(entry) = self.dirs.get(dir) {
            return entry.value().clone();
        }
        let loaded = DirEntries::read_from_disk(dir).map(Arc::new);
        self.dirs.insert(dir.to_path_buf(), loaded.clone());
        loaded
    }

    #[inline]
    fn symlink_is_file_dir(&self, path: &Path) -> Option<(bool, bool)> {
        if let Some(entry) = self.symlink_meta.get(path) {
            return *entry.value();
        }
        let meta = fs::metadata(path).ok().map(|m| (m.is_file(), m.is_dir()));
        self.symlink_meta.insert(path.to_path_buf(), meta);
        meta
    }

    #[inline]
    fn canonicalize_symlink(&self, path: &Path) -> Option<PathBuf> {
        if let Some(entry) = self.symlink_canon.get(path) {
            return entry.value().clone();
        }
        let canon = crate::utils::path::canonicalize_clean(path).ok();
        self.symlink_canon.insert(path.to_path_buf(), canon.clone());
        canon
    }

    /// Fast canonical file check returning a ready `String` without intermediate `PathBuf::join`.
    #[inline]
    pub fn check_file_in_dir_canonical_str(
        &self,
        dir: &Path,
        entries: &DirEntries,
        name: &str,
    ) -> Option<String> {
        let (exact_name, kind) = entries.lookup(OsStr::new(name))?;
        match kind {
            EntryKind::File => {
                if let (Some(base_str), Some(name_str)) =
                    (entries.canonical_dir_str(dir), exact_name.to_str())
                {
                    let mut out = String::with_capacity(base_str.len() + 1 + name_str.len());
                    out.push_str(base_str);
                    if !base_str.ends_with(std::path::MAIN_SEPARATOR) {
                        out.push(std::path::MAIN_SEPARATOR);
                    }
                    out.push_str(name_str);
                    Some(out)
                } else {
                    let base = entries.canonical_dir(dir).unwrap_or(dir);
                    Some(base.join(exact_name).to_string_lossy().into_owned())
                }
            }
            EntryKind::Symlink => {
                let full = dir.join(exact_name);
                if let Some((true, _)) = self.symlink_is_file_dir(&full) {
                    Some(
                        self.canonicalize_symlink(&full)
                            .unwrap_or(full)
                            .to_string_lossy()
                            .into_owned(),
                    )
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    /// Check if `name` inside `dir` is a file, returning the resolved canonical file path if so.
    #[inline]
    pub fn check_file_in_dir(
        &self,
        dir: &Path,
        entries: &DirEntries,
        name: &str,
        canonicalize: bool,
    ) -> Option<PathBuf> {
        let (exact_name, kind) = entries.lookup(OsStr::new(name))?;
        match kind {
            EntryKind::File => {
                if canonicalize {
                    let base = entries.canonical_dir(dir).unwrap_or(dir);
                    Some(base.join(exact_name))
                } else {
                    Some(dir.join(exact_name))
                }
            }
            EntryKind::Symlink => {
                let full = dir.join(exact_name);
                if let Some((true, _)) = self.symlink_is_file_dir(&full) {
                    if canonicalize {
                        Some(self.canonicalize_symlink(&full).unwrap_or(full))
                    } else {
                        Some(full)
                    }
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    /// Check if `name` inside `dir` is a directory.
    #[inline]
    pub fn check_dir_in_dir(&self, dir: &Path, entries: &DirEntries, name: &str) -> bool {
        let Some((exact_name, kind)) = entries.lookup(OsStr::new(name)) else {
            return false;
        };
        match kind {
            EntryKind::Dir => true,
            EntryKind::Symlink => {
                let full = dir.join(exact_name);
                matches!(self.symlink_is_file_dir(&full), Some((_, true)))
            }
            _ => false,
        }
    }

    #[inline]
    pub fn is_file(&self, path: &Path) -> bool {
        let Some(parent) = path.parent() else {
            return path.is_file();
        };
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            return path.is_file();
        };
        let Some(entries) = self.get_dir(parent) else {
            return false;
        };
        self.check_file_in_dir(parent, &entries, name, false)
            .is_some()
    }

    #[inline]
    pub fn is_dir(&self, path: &Path) -> bool {
        let Some(parent) = path.parent() else {
            return path.is_dir();
        };
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            return path.is_dir();
        };
        let Some(entries) = self.get_dir(parent) else {
            return false;
        };
        self.check_dir_in_dir(parent, &entries, name)
    }

    /// Fast canonicalization: zero syscalls for regular files in already-seen directories.
    #[inline]
    pub fn canonicalize(&self, path: &Path) -> PathBuf {
        if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
            if let Some(entries) = self.get_dir(parent) {
                if let Some((exact_name, kind)) = entries.lookup(name) {
                    match kind {
                        EntryKind::File => {
                            if let Some(canon_parent) = entries.canonical_dir(parent) {
                                return canon_parent.join(exact_name);
                            }
                        }
                        EntryKind::Dir => {
                            if let Some(sub) = self.get_dir(path) {
                                if let Some(canon) = sub.canonical_dir(path) {
                                    return canon.to_path_buf();
                                }
                            }
                        }
                        EntryKind::Symlink => {
                            return self
                                .canonicalize_symlink(path)
                                .unwrap_or_else(|| path.to_path_buf());
                        }
                        EntryKind::Other => {}
                    }
                }
            }
        }
        crate::utils::path::canonicalize_clean(path).unwrap_or_else(|_| path.to_path_buf())
    }

    /// Read and cache minimal `package.json` metadata (`name`, `module`, `main`).
    pub fn read_pkg_json(&self, pkg_path: &Path) -> Option<Arc<PkgJsonInfo>> {
        if let Some(entry) = self.pkg_json.get(pkg_path) {
            return entry.value().clone();
        }
        let parsed = fs::read_to_string(pkg_path).ok().and_then(|raw| {
            let val: RawPkgJson = serde_json::from_str(&raw).ok()?;
            Some(Arc::new(PkgJsonInfo {
                name: val
                    .name
                    .and_then(|v| v.as_str().filter(|s| !s.is_empty()).map(String::from)),
                module: val
                    .module
                    .and_then(|v| v.as_str().map(String::from)),
                main: val.main.and_then(|v| v.as_str().map(String::from)),
            }))
        });
        self.pkg_json.insert(pkg_path.to_path_buf(), parsed.clone());
        parsed
    }
}

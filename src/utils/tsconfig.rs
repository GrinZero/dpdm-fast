use crate::utils::alias::{CompiledAliasPattern, CompiledAliasTarget};
use crate::utils::fs_cache::{DirEntries, FsCache};
use crate::utils::json::strip_jsonc_comments;
use crate::utils::path::{fast_join_path, join_paths};
use dashmap::DashMap;
use rustc_hash::{FxBuildHasher, FxHashMap};
use serde::de::{self, Deserializer, MapAccess, SeqAccess, Visitor};
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashSet;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const CONFIG_DIR_TOKEN: &str = "${configDir}";

#[inline]
fn starts_with_config_dir(value: &str) -> bool {
    value.starts_with(CONFIG_DIR_TOKEN)
}

#[inline]
fn normalize_tsconfig_rel(raw: &str) -> String {
    #[cfg(windows)]
    {
        if raw.starts_with(r"\\") {
            return raw.to_string();
        }
    }
    if raw.as_bytes().contains(&b'\\') {
        raw.replace('\\', "/")
    } else {
        raw.to_string()
    }
}

fn join_dir_and_raw_suffix(dir: &Path, suffix: &str) -> String {
    let base = dir.to_string_lossy();
    if base.ends_with('/') || (cfg!(windows) && base.ends_with('\\')) {
        format!("{}{}", base, suffix)
    } else {
        format!("{}{}{}", base, std::path::MAIN_SEPARATOR, suffix)
    }
}

/// Join a normalized relative path/pattern (which may contain `*` wildcards) onto `base`.
/// Resolves `..` segments strictly before the segment containing `*` so any `..` after `*`
/// is preserved until wildcard substitution runs.
fn join_pattern_target(base: &Path, normalized_rel: &str) -> String {
    let trimmed = normalized_rel.trim_start_matches('/');
    if trimmed.is_empty() {
        return join_paths(&[base]).to_string_lossy().into_owned();
    }
    if let Some(star_pos) = trimmed.find('*') {
        if let Some(slash_pos) = trimmed[..star_pos].rfind('/') {
            let prefix_dir = fast_join_path(base, &trimmed[..slash_pos]);
            let suffix = &trimmed[slash_pos + 1..];
            return join_dir_and_raw_suffix(&prefix_dir, suffix);
        }
        let clean_base = join_paths(&[base]);
        return join_dir_and_raw_suffix(&clean_base, trimmed);
    }
    fast_join_path(base, trimmed).to_string_lossy().into_owned()
}

#[inline]
fn trim_trailing_slash(s: &str) -> &str {
    if s.is_empty() {
        return "";
    }
    if s == "/" {
        return s;
    }
    let trimmed = s.trim_end_matches('/');
    if trimmed.is_empty() {
        return "/";
    }
    // Keep Windows drive root (`C:/`) absolute without slicing bare drive prefixes like `C:`.
    let bytes = trimmed.as_bytes();
    if bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        if s.len() >= 3 && s.as_bytes()[2] == b'/' {
            return &s[..3];
        }
        return trimmed;
    }
    trimmed
}

/// Expand a `${configDir}`-prefixed tsconfig path against `leaf_config_dir`.
/// Aligns with TypeScript 5.5+: `getNormalizedAbsolutePath(value.replace("${configDir}", "./"), configDir)`.
fn expand_config_dir_path(raw: &str, leaf_config_dir: &Path) -> PathBuf {
    debug_assert!(starts_with_config_dir(raw));
    let rest = &raw[CONFIG_DIR_TOKEN.len()..];
    let normalized = normalize_tsconfig_rel(rest);
    let trimmed = normalized.trim_matches('/');
    if trimmed.is_empty() {
        join_paths(&[leaf_config_dir])
    } else {
        fast_join_path(leaf_config_dir, trimmed)
    }
}

#[derive(Clone, Debug)]
enum TsConfigPathValue {
    /// Already resolved relative to the tsconfig file that defined it (or absolute).
    Resolved(PathBuf),
    /// Starts with `${configDir}`; expanded against the leaf tsconfig directory on finalization.
    ConfigDirTemplate(String),
}

impl TsConfigPathValue {
    fn from_raw(raw: &str, defining_dir: &Path) -> Self {
        if starts_with_config_dir(raw) {
            Self::ConfigDirTemplate(raw.to_string())
        } else {
            let norm = normalize_tsconfig_rel(raw);
            let clean = trim_trailing_slash(&norm);
            Self::Resolved(fast_join_path(defining_dir, clean))
        }
    }

    fn resolve(&self, leaf_dir: &Path) -> PathBuf {
        match self {
            Self::Resolved(p) => p.clone(),
            Self::ConfigDirTemplate(raw) => expand_config_dir_path(raw, leaf_dir),
        }
    }
}

#[derive(Clone, Debug, Default)]
enum InheritedOption<T> {
    #[default]
    Unset,
    Cleared,
    Set(T),
}

impl<T> InheritedOption<T> {
    fn apply_override(&mut self, incoming: Self) {
        match incoming {
            Self::Unset => {}
            other => *self = other,
        }
    }

    fn into_option(self) -> Option<T> {
        match self {
            Self::Set(v) => Some(v),
            Self::Unset | Self::Cleared => None,
        }
    }
}

type RawPathsEntries = Vec<(String, Vec<String>)>;

#[derive(Clone, Debug)]
struct RawPathsTable {
    entries: RawPathsEntries,
    /// Directory of the tsconfig file that declared this `paths` table (`pathsBasePath`).
    origin_dir: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RootDirGroup {
    pub dirs: Vec<PathBuf>,
    pub project_dir: PathBuf,
    pub files: Option<Vec<PathBuf>>,
    pub include: Option<Vec<PathBuf>>,
    pub exclude: Option<Vec<PathBuf>>,
}

#[inline]
fn path_seg_eq(a: &str, b: &str) -> bool {
    if cfg!(windows) {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}

fn split_normalized_path_segs(path: &Path) -> Vec<String> {
    let raw = crate::utils::path::normalize_slashes(&path.to_string_lossy());
    let trimmed = trim_trailing_slash(&raw);
    trimmed
        .split('/')
        .filter(|s| !s.is_empty() && *s != ".")
        .map(String::from)
        .collect()
}

fn glob_match_segment(pat: &str, text: &str) -> bool {
    let p: Vec<char> = pat.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti: usize = 0;

    while ti < t.len() {
        if pi < p.len()
            && (p[pi] == '?'
                || (if cfg!(windows) {
                    p[pi].eq_ignore_ascii_case(&t[ti])
                } else {
                    p[pi] == t[ti]
                }))
        {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }

    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// Common package directories implicitly excluded by TypeScript's `include` wildcards
/// (`commonPackageFolders` in TypeScript's `getSubPatternFromSpec`).
#[inline]
fn is_common_package_folder(seg: &str) -> bool {
    path_seg_eq(seg, "node_modules")
        || path_seg_eq(seg, "bower_components")
        || path_seg_eq(seg, "jspm_packages")
}

/// Whether TypeScript's `**` wildcard in `include` (`filesMatcher.doubleAsteriskRegexFragment`)
/// may traverse a path segment: skips dot-prefixed segments and common package folders.
#[inline]
fn include_double_star_allows(seg: &str) -> bool {
    !seg.starts_with('.') && !is_common_package_folder(seg)
}

#[inline]
fn segment_matches(pat: &str, text: &str, is_include: bool) -> bool {
    let has_wild = pat.as_bytes().iter().any(|&b| b == b'*' || b == b'?');
    if !has_wild {
        return path_seg_eq(pat, text);
    }
    if is_include {
        if is_common_package_folder(text) {
            return false;
        }
        // Matches TypeScript's `getSubPatternFromSpec`:
        // - Leading `?` compiles to `[^./]` (never matches leading `.`).
        // - Leading `*` compiles to `(?:[^./][^/]*)?`, so when `text` starts with `.`
        //   the leading `*` can only match empty string and `pat[1..]` must match `text`.
        if text.starts_with('.') {
            if pat.starts_with('?') {
                return false;
            }
            if let Some(suffix) = pat.strip_prefix('*') {
                return glob_match_segment(suffix, text);
            }
        }
    }
    glob_match_segment(pat, text)
}

/// Exact DP segment matcher supporting TypeScript's `include` (`filesMatcher`) and
/// `exclude` (`excludeMatcher`) wildcard semantics.
fn glob_match_segments(pat_segs: &[String], path_segs: &[String], is_include: bool) -> bool {
    let n = path_segs.len();
    let mut dp = vec![false; n + 1];
    dp[0] = true;

    for pat in pat_segs {
        let mut next = vec![false; n + 1];
        if pat == "**" {
            let mut active = false;
            for i in 0..=n {
                if dp[i] {
                    active = true;
                }
                if active {
                    next[i] = true;
                }
                if active && i < n && is_include && !include_double_star_allows(&path_segs[i]) {
                    active = false;
                }
            }
        } else {
            for i in 0..n {
                if dp[i] && segment_matches(pat, &path_segs[i], is_include) {
                    next[i + 1] = true;
                }
            }
        }
        dp = next;
    }

    dp[n]
}

fn pattern_has_wildcard(pat_segs: &[String]) -> bool {
    pat_segs
        .iter()
        .any(|s| s.as_bytes().contains(&b'*') || s.as_bytes().contains(&b'?'))
}

/// Matches TypeScript's `isImplicitGlob(lastPathComponent)`: a trailing path component
/// without `.`, `*`, or `?` is treated as a directory with an implicit `/**/*` suffix.
#[inline]
fn is_implicit_glob_segment(seg: &str) -> bool {
    !seg.as_bytes()
        .iter()
        .any(|&b| b == b'.' || b == b'*' || b == b'?')
}

#[inline]
fn segs_has_prefix(path_segs: &[String], prefix_segs: &[String]) -> bool {
    path_segs.len() >= prefix_segs.len()
        && prefix_segs
            .iter()
            .zip(path_segs.iter())
            .all(|(p, f)| path_seg_eq(p, f))
}

fn glob_matches_any_prefix(pat_segs: &[String], path_segs: &[String], is_include: bool) -> bool {
    (1..=path_segs.len()).any(|end| glob_match_segments(pat_segs, &path_segs[..end], is_include))
}

/// Expand a tsconfig `include` pattern into normalized segments following TypeScript's
/// `getSubPatternFromSpec(..., "files")` rules.
fn expand_include_pattern_segs(pattern: &Path) -> Option<Vec<String>> {
    let mut pat_segs = split_normalized_path_segs(pattern);
    if pat_segs.is_empty() {
        return None;
    }
    if pat_segs.last().map(String::as_str) == Some("**") {
        // TypeScript ignores `include` patterns ending with `**`.
        return None;
    }
    if pat_segs
        .last()
        .is_some_and(|last| is_implicit_glob_segment(last))
    {
        pat_segs.push("**".to_string());
        pat_segs.push("*".to_string());
    }
    Some(pat_segs)
}

/// Match a tsconfig `include` pattern against a file path, aligned with TypeScript's
/// `getPatternFromSpec(..., "files")`: implicit `**/*` for extensionless non-wildcard
/// trailing segments, while wildcards skip dot-prefixed entries and common package folders
/// unless explicitly named in the pattern.
fn tsconfig_include_matches_file(pattern: &Path, file_segs: &[String]) -> bool {
    let Some(pat_segs) = expand_include_pattern_segs(pattern) else {
        return false;
    };
    glob_match_segments(&pat_segs, file_segs, true)
}

/// Match a tsconfig `exclude` pattern against a file path, aligned with TypeScript's
/// `getPatternFromSpec(..., "exclude")` (`(?:$|/)` terminator and `excludeMatcher`,
/// which matches dot-prefixed entries and ancestor directories).
fn tsconfig_exclude_matches_file(pattern: &Path, file_segs: &[String]) -> bool {
    let pat_segs = split_normalized_path_segs(pattern);
    if pat_segs.is_empty() {
        return false;
    }
    if !pattern_has_wildcard(&pat_segs) {
        return segs_has_prefix(file_segs, &pat_segs);
    }
    glob_matches_any_prefix(&pat_segs, file_segs, false)
}

fn tsconfig_include_may_match_dir(pattern: &Path, dir_segs: &[String]) -> bool {
    let Some(pat_segs) = expand_include_pattern_segs(pattern) else {
        return false;
    };
    if pat_segs.len() < 2 {
        return false;
    }
    // A file directly inside `dir` has segments `[dir_segs..., "<filename>"]`.
    // Because the last segment matches the filename (never `**`), matching `pat_segs[..len - 1]`
    // against `dir_segs` under TypeScript's `include` rules determines whether `dir` is reachable.
    glob_match_segments(&pat_segs[..pat_segs.len() - 1], dir_segs, true)
}

fn tsconfig_exclude_matches_dir(pattern: &Path, dir_segs: &[String]) -> bool {
    let pat_segs = split_normalized_path_segs(pattern);
    if pat_segs.is_empty() {
        return false;
    }
    if !pattern_has_wildcard(&pat_segs) {
        return segs_has_prefix(dir_segs, &pat_segs);
    }
    // If the exclude pattern matches the directory itself or any ancestor directory,
    // every file inside the directory is excluded (e.g. `**/tests`, `src/*/tests`, `**/dist/**`).
    if glob_matches_any_prefix(&pat_segs, dir_segs, false) {
        return true;
    }
    // A trailing `*` (e.g. `src/tests/*` or `**/tests/**/*`) excludes every file in a
    // directory matched by its parent pattern (or any ancestor of that directory).
    if pat_segs.last().map(String::as_str) == Some("*") && pat_segs.len() > 1 {
        return glob_matches_any_prefix(&pat_segs[..pat_segs.len() - 1], dir_segs, false);
    }
    false
}

impl RootDirGroup {
    #[inline]
    pub fn has_explicit_scope(&self) -> bool {
        self.files.is_some() || self.include.is_some() || self.exclude.is_some()
    }

    fn default_include_matches_file(&self, file_segs: &[String]) -> bool {
        let mut pat_segs = split_normalized_path_segs(&self.project_dir);
        if pat_segs.is_empty() {
            return false;
        }
        pat_segs.push("**".to_string());
        pat_segs.push("*".to_string());
        glob_match_segments(&pat_segs, file_segs, true)
    }

    fn default_include_may_match_dir(&self, dir_segs: &[String]) -> bool {
        let mut pat_segs = split_normalized_path_segs(&self.project_dir);
        if pat_segs.is_empty() {
            return false;
        }
        pat_segs.push("**".to_string());
        glob_match_segments(&pat_segs, dir_segs, true)
    }

    pub fn owns_file(&self, file_path: &Path) -> bool {
        let file_segs = split_normalized_path_segs(file_path);
        if let Some(ref files) = self.files {
            if files.iter().any(|f| {
                let f_segs = split_normalized_path_segs(f);
                f_segs.len() == file_segs.len()
                    && f_segs
                        .iter()
                        .zip(file_segs.iter())
                        .all(|(a, b)| path_seg_eq(a, b))
            }) {
                return true;
            }
        }

        let included = match self.include {
            Some(ref inc) => inc
                .iter()
                .any(|pat| tsconfig_include_matches_file(pat, &file_segs)),
            None => {
                if self.files.is_some() {
                    false
                } else {
                    self.default_include_matches_file(&file_segs)
                }
            }
        };
        if !included {
            return false;
        }
        if let Some(ref excl) = self.exclude {
            if excl
                .iter()
                .any(|pat| tsconfig_exclude_matches_file(pat, &file_segs))
            {
                return false;
            }
        }
        true
    }

    pub fn may_own_dir(&self, dir_path: &Path) -> bool {
        let dir_segs = split_normalized_path_segs(dir_path);
        if let Some(ref files) = self.files {
            if files.iter().any(|f| {
                f.parent().is_some_and(|p| {
                    let p_segs = split_normalized_path_segs(p);
                    p_segs.len() == dir_segs.len()
                        && p_segs
                            .iter()
                            .zip(dir_segs.iter())
                            .all(|(a, b)| path_seg_eq(a, b))
                })
            }) {
                return true;
            }
        }

        let included = match self.include {
            Some(ref inc) => inc
                .iter()
                .any(|pat| tsconfig_include_may_match_dir(pat, &dir_segs)),
            None => {
                if self.files.is_some() {
                    false
                } else {
                    self.default_include_may_match_dir(&dir_segs)
                }
            }
        };
        if !included {
            return false;
        }
        if let Some(ref excl) = self.exclude {
            if excl
                .iter()
                .any(|pat| tsconfig_exclude_matches_dir(pat, &dir_segs))
            {
                return false;
            }
        }
        true
    }
}

#[derive(Clone)]
pub struct TsConfigProject {
    pub dir: PathBuf,
    pub base_url: Option<PathBuf>,
    pub base_url_dir: Option<Arc<DirEntries>>,
    pub paths: Vec<(String, Vec<String>)>,
    pub compiled_paths: Vec<(CompiledAliasPattern, Vec<CompiledAliasTarget>)>,
    pub alias_root_path: PathBuf,
    pub root_dirs: Vec<PathBuf>,
    /// Per-project `rootDirs` groups with each referenced project's file scope so merged
    /// same-dir referenced projects isolate `rootDirs` even when sharing a source root.
    pub root_dir_groups: Vec<RootDirGroup>,
    pub out_dir: Option<PathBuf>,
    pub declaration_dir: Option<PathBuf>,
    pub out_file: Option<PathBuf>,
    pub files: Option<Vec<PathBuf>>,
    pub include: Option<Vec<PathBuf>>,
    pub exclude: Option<Vec<PathBuf>>,
    pub has_wildcard_start_alias: bool,
    pub alias_first_byte_mask: [bool; 128],
}

impl std::fmt::Debug for TsConfigProject {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TsConfigProject")
            .field("dir", &self.dir)
            .field("base_url", &self.base_url)
            .field("paths", &self.paths)
            .field("root_dirs", &self.root_dirs)
            .field("out_dir", &self.out_dir)
            .field("declaration_dir", &self.declaration_dir)
            .field("out_file", &self.out_file)
            .field("files", &self.files)
            .field("include", &self.include)
            .field("exclude", &self.exclude)
            .finish()
    }
}

#[derive(Clone, Default)]
struct ProjectExtraFields {
    root_dirs: Vec<PathBuf>,
    root_dir_groups: Vec<RootDirGroup>,
    out_dir: Option<PathBuf>,
    declaration_dir: Option<PathBuf>,
    out_file: Option<PathBuf>,
    files: Option<Vec<PathBuf>>,
    include: Option<Vec<PathBuf>>,
    exclude: Option<Vec<PathBuf>>,
}

impl TsConfigProject {
    fn from_raw(
        dir: PathBuf,
        base_url: Option<PathBuf>,
        paths: Vec<(String, Vec<String>)>,
        extra: ProjectExtraFields,
        fs_cache: Option<&FsCache>,
    ) -> Self {
        let alias_root_path = base_url.clone().unwrap_or_else(|| dir.clone());
        let base_url_dir = base_url
            .as_ref()
            .and_then(|bu| fs_cache.and_then(|fc| fc.get_dir(bu)));
        let mut compiled_paths = Vec::with_capacity(paths.len());
        let mut has_wildcard_start_alias = false;
        let mut alias_first_byte_mask = [false; 128];

        for (pattern, targets) in &paths {
            let compiled_pat = CompiledAliasPattern::compile(pattern);
            match &compiled_pat {
                CompiledAliasPattern::Exact(s) => {
                    if let Some(&b) = s.as_bytes().first() {
                        if (b as usize) < 128 {
                            alias_first_byte_mask[b as usize] = true;
                        } else {
                            has_wildcard_start_alias = true;
                        }
                    } else {
                        has_wildcard_start_alias = true;
                    }
                }
                CompiledAliasPattern::PrefixSuffix { prefix, .. } => {
                    if let Some(&b) = prefix.as_bytes().first() {
                        if (b as usize) < 128 {
                            alias_first_byte_mask[b as usize] = true;
                        } else {
                            has_wildcard_start_alias = true;
                        }
                    } else {
                        has_wildcard_start_alias = true;
                    }
                }
                CompiledAliasPattern::MultiWildcard(_) => {
                    has_wildcard_start_alias = true;
                }
            }
            let compiled_targets = targets
                .iter()
                .map(|t| CompiledAliasTarget::compile(t))
                .collect();
            compiled_paths.push((compiled_pat, compiled_targets));
        }

        // Stable sort matching TypeScript's `matchPatternOrExact`:
        // 1. Exact matches (no `*`) beat wildcard patterns
        // 2. Wildcard patterns sorted by longest static prefix descending; equal prefix lengths
        //    keep JSON declaration order
        // 3. Multi-wildcard regex patterns last
        compiled_paths.sort_by_key(|(pat, _)| match pat {
            CompiledAliasPattern::Exact(_) => (0u8, std::cmp::Reverse(0usize)),
            CompiledAliasPattern::PrefixSuffix { prefix, .. } => {
                (1u8, std::cmp::Reverse(prefix.len()))
            }
            CompiledAliasPattern::MultiWildcard(_) => (2u8, std::cmp::Reverse(0usize)),
        });

        let root_dir_groups = if !extra.root_dir_groups.is_empty() {
            extra.root_dir_groups
        } else if !extra.root_dirs.is_empty() {
            vec![RootDirGroup {
                dirs: extra.root_dirs.clone(),
                project_dir: dir.clone(),
                files: extra.files.clone(),
                include: extra.include.clone(),
                exclude: extra.exclude.clone(),
            }]
        } else {
            Vec::new()
        };

        Self {
            dir,
            base_url,
            base_url_dir,
            paths,
            compiled_paths,
            alias_root_path,
            root_dirs: extra.root_dirs,
            root_dir_groups,
            out_dir: extra.out_dir,
            declaration_dir: extra.declaration_dir,
            out_file: extra.out_file,
            files: extra.files,
            include: extra.include,
            exclude: extra.exclude,
            has_wildcard_start_alias,
            alias_first_byte_mask,
        }
    }

    #[inline]
    pub fn alias_root(&self) -> &Path {
        &self.alias_root_path
    }

    /// Find the longest `rootDirs` entry matching `candidate` on a directory boundary.
    /// When `candidate == root_dir` (empty suffix), only matches if the original request ended
    /// with a path separator (e.g. `./`, not `.` or `../src`), matching TypeScript's `rootDirs`.
    #[inline]
    pub fn longest_root_dir_match<'a>(
        &self,
        candidate: &'a Path,
        request_trailing_sep: bool,
    ) -> Option<(usize, &'a Path)> {
        let mut best: Option<(usize, usize, &'a Path)> = None;
        for (idx, root_dir) in self.root_dirs.iter().enumerate() {
            if let Ok(suffix) = candidate.strip_prefix(root_dir) {
                if suffix.as_os_str().is_empty() && !request_trailing_sep {
                    continue;
                }
                let len = root_dir.as_os_str().len();
                if best.map_or(true, |(_, best_len, _)| len > best_len) {
                    best = Some((idx, len, suffix));
                }
            }
        }
        best.map(|(idx, _, suffix)| (idx, suffix))
    }

    /// Returns true when merged same-dir referenced projects carry distinct file scopes,
    /// meaning two files in the same directory may belong to different `rootDirs` groups.
    #[inline]
    pub fn has_file_scoped_root_dirs(&self) -> bool {
        self.root_dir_groups.len() > 1
            && self
                .root_dir_groups
                .iter()
                .any(|g| g.has_explicit_scope())
    }

    /// Build fallback candidate paths within the owning project's `rootDirs` group.
    pub fn root_dir_candidates(&self, candidate: &Path, request_trailing_sep: bool) -> Vec<String> {
        self.root_dir_candidates_for_importer(None, None, candidate, request_trailing_sep)
    }

    /// Build fallback candidate paths using the importing file (or directory) to select the
    /// owning referenced project's `rootDirs` group before matching the longest prefix inside it.
    pub fn root_dir_candidates_for_importer(
        &self,
        importer_file: Option<&Path>,
        importer_dir: Option<&Path>,
        candidate: &Path,
        request_trailing_sep: bool,
    ) -> Vec<String> {
        if self.root_dir_groups.is_empty() {
            return Vec::new();
        }

        let active_indices: Vec<usize> = if self.root_dir_groups.len() == 1 {
            vec![0]
        } else if let Some(file) = importer_file {
            let explicit: Vec<usize> = self
                .root_dir_groups
                .iter()
                .enumerate()
                .filter(|(_, g)| g.has_explicit_scope() && g.owns_file(file))
                .map(|(i, _)| i)
                .collect();
            if !explicit.is_empty() {
                explicit
            } else {
                let owners: Vec<usize> = self
                    .root_dir_groups
                    .iter()
                    .enumerate()
                    .filter(|(_, g)| g.owns_file(file))
                    .map(|(i, _)| i)
                    .collect();
                if !owners.is_empty() {
                    owners
                } else {
                    (0..self.root_dir_groups.len()).collect()
                }
            }
        } else if let Some(dir) = importer_dir {
            let explicit: Vec<usize> = self
                .root_dir_groups
                .iter()
                .enumerate()
                .filter(|(_, g)| g.has_explicit_scope() && g.may_own_dir(dir))
                .map(|(i, _)| i)
                .collect();
            if !explicit.is_empty() {
                explicit
            } else {
                let owners: Vec<usize> = self
                    .root_dir_groups
                    .iter()
                    .enumerate()
                    .filter(|(_, g)| g.may_own_dir(dir))
                    .map(|(i, _)| i)
                    .collect();
                if !owners.is_empty() {
                    owners
                } else {
                    (0..self.root_dir_groups.len()).collect()
                }
            }
        } else {
            (0..self.root_dir_groups.len()).collect()
        };

        let mut best_len: usize = 0;
        let mut best_matches: Vec<(usize, usize, &Path)> = Vec::new();
        for group_idx in active_indices {
            let group = &self.root_dir_groups[group_idx];
            let mut group_best: Option<(usize, usize, &Path)> = None;
            for (idx, root_dir) in group.dirs.iter().enumerate() {
                if let Ok(suffix) = candidate.strip_prefix(root_dir) {
                    if suffix.as_os_str().is_empty() && !request_trailing_sep {
                        continue;
                    }
                    let len = root_dir.as_os_str().len();
                    if group_best.map_or(true, |(_, bl, _)| len > bl) {
                        group_best = Some((idx, len, suffix));
                    }
                }
            }
            if let Some((idx, len, suffix)) = group_best {
                if best_matches.is_empty() || len > best_len {
                    best_len = len;
                    best_matches.clear();
                    best_matches.push((group_idx, idx, suffix));
                } else if len == best_len {
                    best_matches.push((group_idx, idx, suffix));
                }
            }
        }
        if best_matches.is_empty() {
            return Vec::new();
        }

        let mut out = Vec::new();
        for (group_idx, matched_idx, suffix) in best_matches {
            let group = &self.root_dir_groups[group_idx];
            let suffix_empty = suffix.as_os_str().is_empty();
            for (idx, root_dir) in group.dirs.iter().enumerate() {
                if idx == matched_idx {
                    continue;
                }
                let alt_str = if suffix_empty {
                    let mut s = root_dir.to_string_lossy().into_owned();
                    if !s.ends_with('/') && !(cfg!(windows) && s.ends_with('\\')) {
                        s.push('/');
                    }
                    s
                } else {
                    let alt = join_paths(&[root_dir.as_path(), suffix]);
                    let mut s = alt.to_string_lossy().into_owned();
                    if request_trailing_sep
                        && !s.ends_with('/')
                        && !(cfg!(windows) && s.ends_with('\\'))
                    {
                        s.push('/');
                    }
                    s
                };
                if !out.contains(&alt_str) {
                    out.push(alt_str);
                }
            }
        }
        out
    }

    #[inline]
    pub fn may_match_any_alias(&self, request: &str) -> bool {
        if self.compiled_paths.is_empty() {
            return false;
        }
        if self.has_wildcard_start_alias {
            return true;
        }
        match request.as_bytes().first() {
            Some(&b) if (b as usize) < 128 => self.alias_first_byte_mask[b as usize],
            Some(_) => true,
            None => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TsConfigErrorKind {
    Io(String),
    Parse {
        message: String,
        line: usize,
        column: usize,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TsConfigError {
    pub path: PathBuf,
    pub kind: TsConfigErrorKind,
}

pub type TsConfigDiagnostic = TsConfigError;

impl TsConfigError {
    pub fn format_warning(&self, context: &str) -> String {
        let display_path =
            crate::utils::shorten::shorten_path(&self.path.to_string_lossy(), context);
        match &self.kind {
            TsConfigErrorKind::Io(msg) => {
                format!("tsconfig \"{}\": failed to read ({})", display_path, msg)
            }
            TsConfigErrorKind::Parse { message, .. } => {
                format!("tsconfig \"{}\": {}", display_path, message)
            }
        }
    }
}

impl fmt::Display for TsConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.kind {
            TsConfigErrorKind::Io(msg) => {
                write!(
                    f,
                    "Failed to read tsconfig \"{}\": {}",
                    self.path.display(),
                    msg
                )
            }
            TsConfigErrorKind::Parse { message, .. } => {
                write!(
                    f,
                    "Failed to parse tsconfig \"{}\": {}",
                    self.path.display(),
                    message
                )
            }
        }
    }
}

impl std::error::Error for TsConfigError {}

pub struct TsConfigResolver {
    explicit_tsconfig: Option<PathBuf>,
    fallback_ts_search_dir: Option<PathBuf>,
    ts_version_override: Option<(u32, u32, u32)>,
    fs_cache: Arc<FsCache>,
    project_cache: DashMap<PathBuf, Arc<Vec<Arc<TsConfigProject>>>, FxBuildHasher>,
    nearest_cache: DashMap<PathBuf, Option<PathBuf>, FxBuildHasher>,
    context_project_cache: DashMap<PathBuf, Option<Arc<TsConfigProject>>, FxBuildHasher>,
    diagnostics: DashMap<PathBuf, TsConfigDiagnostic, FxBuildHasher>,
}

impl Default for TsConfigResolver {
    fn default() -> Self {
        Self::new(None)
    }
}

impl std::fmt::Debug for TsConfigResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TsConfigResolver")
            .field("explicit_tsconfig", &self.explicit_tsconfig)
            .field("ts_version_override", &self.ts_version_override)
            .finish()
    }
}

impl TsConfigResolver {
    pub fn new(explicit_tsconfig: Option<PathBuf>) -> Self {
        Self::with_fs_cache(explicit_tsconfig, Arc::new(FsCache::new()))
    }

    pub fn with_fs_cache(explicit_tsconfig: Option<PathBuf>, fs_cache: Arc<FsCache>) -> Self {
        Self::with_fs_cache_and_cwd(explicit_tsconfig, fs_cache, None)
    }

    pub fn with_fs_cache_and_cwd(
        explicit_tsconfig: Option<PathBuf>,
        fs_cache: Arc<FsCache>,
        fallback_ts_search_dir: Option<PathBuf>,
    ) -> Self {
        Self::try_with_fs_cache_and_cwd(explicit_tsconfig, false, fs_cache, fallback_ts_search_dir)
            .expect("non-explicit tsconfig resolver initialization does not fail")
    }

    pub fn try_with_fs_cache_and_cwd(
        tsconfig: Option<PathBuf>,
        tsconfig_is_explicit: bool,
        fs_cache: Arc<FsCache>,
        fallback_ts_search_dir: Option<PathBuf>,
    ) -> Result<Self, TsConfigError> {
        let resolved_explicit = tsconfig.map(|p| canonicalize_entry_path(&p, Some(&fs_cache)));
        let resolver = Self {
            explicit_tsconfig: resolved_explicit.clone(),
            fallback_ts_search_dir,
            ts_version_override: None,
            fs_cache,
            project_cache: DashMap::with_hasher(FxBuildHasher),
            nearest_cache: DashMap::with_hasher(FxBuildHasher),
            context_project_cache: DashMap::with_capacity_and_hasher(64, FxBuildHasher),
            diagnostics: DashMap::with_hasher(FxBuildHasher),
        };
        if let Some(ref ts_path) = resolved_explicit {
            let _ = resolver.get_or_load_projects_checked(ts_path, tsconfig_is_explicit)?;
        }
        Ok(resolver)
    }

    /// Return deduplicated tsconfig read/parse diagnostics sorted deterministically by path.
    pub fn diagnostics(&self) -> Vec<TsConfigDiagnostic> {
        let mut list: Vec<TsConfigDiagnostic> = self
            .diagnostics
            .iter()
            .map(|entry| entry.value().clone())
            .collect();
        list.sort_by(|a, b| a.path.cmp(&b.path));
        list
    }

    /// Explicitly override the TypeScript version used when evaluating `types@<range>`
    /// package export conditions during `extends` resolution.
    pub fn with_ts_version(mut self, version: (u32, u32, u32)) -> Self {
        self.ts_version_override = Some(version);
        self.project_cache.clear();
        self.context_project_cache.clear();
        self.diagnostics.clear();
        if let Some(ref ts_path) = self.explicit_tsconfig {
            let _ = self.get_or_load_projects(ts_path);
        }
        self
    }

    #[inline]
    pub fn resolve_project_arc(&self, context_dir: &Path) -> Option<Arc<TsConfigProject>> {
        if let Some(cached) = self.context_project_cache.get(context_dir) {
            return cached.value().clone();
        }

        let result = self.resolve_project_uncached(context_dir);
        self.context_project_cache
            .insert(context_dir.to_path_buf(), result.clone());
        result
    }

    pub fn resolve_project_for_context(&self, context_dir: &Path) -> Option<TsConfigProject> {
        self.resolve_project_arc(context_dir).map(|p| (*p).clone())
    }

    fn resolve_project_uncached(&self, context_dir: &Path) -> Option<Arc<TsConfigProject>> {
        let tsconfig_path = match &self.explicit_tsconfig {
            Some(p) => Some(p.clone()),
            None => self.find_nearest_tsconfig_cached(context_dir),
        }?;

        let projects = self.get_or_load_projects(&tsconfig_path);
        if projects.is_empty() {
            return None;
        }
        let canonical_ctx = self.fs_cache.canonicalize(context_dir);
        let max_len = projects
            .iter()
            .filter(|p| canonical_ctx.starts_with(&p.dir))
            .map(|p| p.dir.as_os_str().len())
            .max();
        let best = match max_len {
            Some(ml) => {
                let matching: Vec<&Arc<TsConfigProject>> = projects
                    .iter()
                    .filter(|p| canonical_ctx.starts_with(&p.dir) && p.dir.as_os_str().len() == ml)
                    .collect();
                if matching.len() == 1 {
                    Arc::clone(matching[0])
                } else {
                    // When multiple referenced tsconfigs share the exact same deepest directory
                    // (e.g. `tsconfig.json` referencing `./tsconfig.node.json`, or a Vite solution
                    // `tsconfig.json` referencing `./tsconfig.app.json` + `./tsconfig.node.json`),
                    // pick the first project that defines `paths` or `base_url` as the anchor and
                    // merge additional paths from same-dir siblings sharing the same alias root.
                    let anchor = matching
                        .iter()
                        .copied()
                        .find(|p| !p.paths.is_empty() || p.base_url.is_some())
                        .unwrap_or(matching[0]);
                    let mut merged_paths = anchor.paths.clone();
                    let mut merged_root_dir_groups = anchor.root_dir_groups.clone();
                    for proj in &matching {
                        if std::ptr::eq(Arc::as_ptr(proj), Arc::as_ptr(anchor)) {
                            continue;
                        }
                        if proj.alias_root_path == anchor.alias_root_path {
                            for (k, v) in &proj.paths {
                                if !merged_paths.iter().any(|(ek, _)| ek == k) {
                                    merged_paths.push((k.clone(), v.clone()));
                                }
                            }
                        }
                        for group in &proj.root_dir_groups {
                            if !group.dirs.is_empty() && !merged_root_dir_groups.contains(group) {
                                merged_root_dir_groups.push(group.clone());
                            }
                        }
                    }
                    let primary_root_dirs = if !anchor.root_dirs.is_empty() {
                        anchor.root_dirs.clone()
                    } else {
                        merged_root_dir_groups
                            .first()
                            .map(|g| g.dirs.clone())
                            .unwrap_or_default()
                    };
                    if merged_paths.len() == anchor.paths.len()
                        && merged_root_dir_groups.len() == anchor.root_dir_groups.len()
                    {
                        Arc::clone(anchor)
                    } else {
                        Arc::new(TsConfigProject::from_raw(
                            anchor.dir.clone(),
                            anchor.base_url.clone(),
                            merged_paths,
                            ProjectExtraFields {
                                root_dirs: primary_root_dirs,
                                root_dir_groups: merged_root_dir_groups,
                                out_dir: anchor.out_dir.clone(),
                                declaration_dir: anchor.declaration_dir.clone(),
                                out_file: anchor.out_file.clone(),
                                files: anchor.files.clone(),
                                include: anchor.include.clone(),
                                exclude: anchor.exclude.clone(),
                            },
                            Some(&self.fs_cache),
                        ))
                    }
                }
            }
            None => Arc::clone(&projects[0]),
        };
        Some(best)
    }

    fn find_nearest_tsconfig_cached(&self, context_dir: &Path) -> Option<PathBuf> {
        if let Some(entry) = self.nearest_cache.get(context_dir) {
            return entry.value().clone();
        }
        let mut current = self.fs_cache.canonicalize(context_dir);
        let mut visited: Vec<PathBuf> = Vec::new();
        let found = loop {
            if let Some(entry) = self.nearest_cache.get(&current) {
                break entry.value().clone();
            }
            visited.push(current.clone());
            if let Some(entries) = self.fs_cache.get_dir(&current) {
                if let Some(path) =
                    self.fs_cache
                        .check_file_in_dir(&current, &entries, "tsconfig.json", false)
                {
                    break Some(path);
                }
            }
            match current.parent() {
                Some(parent) if parent != current => {
                    current = parent.to_path_buf();
                }
                _ => break None,
            }
        };
        for dir in visited {
            self.nearest_cache.insert(dir, found.clone());
        }
        self.nearest_cache
            .insert(context_dir.to_path_buf(), found.clone());
        found
    }

    fn get_or_load_projects(&self, canonical_tsconfig: &Path) -> Arc<Vec<Arc<TsConfigProject>>> {
        self.get_or_load_projects_checked(canonical_tsconfig, false)
            .expect("non-explicit tsconfig load does not fail")
    }

    fn get_or_load_projects_checked(
        &self,
        canonical_tsconfig: &Path,
        fail_on_root_error: bool,
    ) -> Result<Arc<Vec<Arc<TsConfigProject>>>, TsConfigError> {
        if let Some(entry) = self.project_cache.get(canonical_tsconfig) {
            return Ok(Arc::clone(entry.value()));
        }
        let loaded = Arc::new(
            load_tsconfig_projects_with_options(
                canonical_tsconfig,
                Some(&self.fs_cache),
                self.ts_version_override,
                self.fallback_ts_search_dir.as_deref(),
                fail_on_root_error,
                Some(&self.diagnostics),
            )?
            .into_iter()
            .map(Arc::new)
            .collect(),
        );
        self.project_cache
            .insert(canonical_tsconfig.to_path_buf(), Arc::clone(&loaded));
        Ok(loaded)
    }
}

#[derive(Clone, Default)]
struct RawCompilerOptionsDoc {
    base_url: InheritedOption<String>,
    paths: InheritedOption<RawPathsEntries>,
    root_dirs: InheritedOption<Vec<String>>,
    out_dir: InheritedOption<String>,
    declaration_dir: InheritedOption<String>,
    out_file: InheritedOption<String>,
}

#[derive(Clone, Default)]
struct RawTsConfigDoc {
    extends: Vec<String>,
    references: Vec<String>,
    compiler_options: RawCompilerOptionsDoc,
    files: InheritedOption<Vec<String>>,
    include: InheritedOption<Vec<String>>,
    exclude: InheritedOption<Vec<String>>,
}

fn deserialize_tri_state_string<'de, D>(
    deserializer: D,
) -> Result<InheritedOption<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let val = Value::deserialize(deserializer)?;
    Ok(if val.is_null() {
        InheritedOption::Cleared
    } else if let Some(s) = val.as_str() {
        InheritedOption::Set(s.to_string())
    } else {
        InheritedOption::Unset
    })
}

fn deserialize_tri_state_string_list<'de, D>(
    deserializer: D,
) -> Result<InheritedOption<Vec<String>>, D::Error>
where
    D: Deserializer<'de>,
{
    let val = Value::deserialize(deserializer)?;
    Ok(if val.is_null() {
        InheritedOption::Cleared
    } else if let Some(arr) = val.as_array() {
        let items = arr
            .iter()
            .filter_map(|item| item.as_str().map(String::from))
            .collect();
        InheritedOption::Set(items)
    } else {
        InheritedOption::Unset
    })
}

fn deserialize_tri_state_paths<'de, D>(
    deserializer: D,
) -> Result<InheritedOption<RawPathsEntries>, D::Error>
where
    D: Deserializer<'de>,
{
    struct PathsVisitor;

    impl<'de> Visitor<'de> for PathsVisitor {
        type Value = InheritedOption<RawPathsEntries>;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("null or a paths mapping object")
        }

        fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok(InheritedOption::Cleared)
        }

        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            // Preserve exact JSON declaration order (serde_json::Map defaults to BTreeMap).
            let mut entries: Vec<(String, Vec<String>)> = Vec::new();
            while let Some((key, raw_val)) = map.next_entry::<String, Value>()? {
                if let Some(arr) = raw_val.as_array() {
                    let targets: Vec<String> = arr
                        .iter()
                        .filter_map(|item| item.as_str().map(String::from))
                        .collect();
                    if let Some(existing) = entries.iter_mut().find(|(k, _)| *k == key) {
                        existing.1 = targets;
                    } else {
                        entries.push((key, targets));
                    }
                }
            }
            Ok(InheritedOption::Set(entries))
        }

        fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
            Ok(InheritedOption::Unset)
        }
        fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
            Ok(InheritedOption::Unset)
        }
        fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
            Ok(InheritedOption::Unset)
        }
        fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
            Ok(InheritedOption::Unset)
        }
        fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> {
            Ok(InheritedOption::Unset)
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            while seq.next_element::<de::IgnoredAny>()?.is_some() {}
            Ok(InheritedOption::Unset)
        }
    }

    deserializer.deserialize_any(PathsVisitor)
}

impl<'de> Deserialize<'de> for RawCompilerOptionsDoc {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct CoVisitor;

        impl<'de> Visitor<'de> for CoVisitor {
            type Value = RawCompilerOptionsDoc;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("compilerOptions object")
            }

            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(RawCompilerOptionsDoc::default())
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut doc = RawCompilerOptionsDoc::default();
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "baseUrl" => {
                            doc.base_url = map.next_value_seed(TriStateStringSeed)?;
                        }
                        "paths" => {
                            doc.paths = map.next_value_seed(TriStatePathsSeed)?;
                        }
                        "rootDirs" => {
                            doc.root_dirs = map.next_value_seed(TriStateStringListSeed)?;
                        }
                        "outDir" => {
                            doc.out_dir = map.next_value_seed(TriStateStringSeed)?;
                        }
                        "declarationDir" => {
                            doc.declaration_dir = map.next_value_seed(TriStateStringSeed)?;
                        }
                        "outFile" => {
                            doc.out_file = map.next_value_seed(TriStateStringSeed)?;
                        }
                        _ => {
                            let _ = map.next_value::<de::IgnoredAny>()?;
                        }
                    }
                }
                Ok(doc)
            }

            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
                Ok(RawCompilerOptionsDoc::default())
            }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
                Ok(RawCompilerOptionsDoc::default())
            }
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
                Ok(RawCompilerOptionsDoc::default())
            }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
                Ok(RawCompilerOptionsDoc::default())
            }
            fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> {
                Ok(RawCompilerOptionsDoc::default())
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                while seq.next_element::<de::IgnoredAny>()?.is_some() {}
                Ok(RawCompilerOptionsDoc::default())
            }
        }

        deserializer.deserialize_any(CoVisitor)
    }
}

fn deserialize_optional_string_list<'de, D>(
    deserializer: D,
) -> Result<InheritedOption<Vec<String>>, D::Error>
where
    D: Deserializer<'de>,
{
    let val = Value::deserialize(deserializer)?;
    // Top-level `files`/`include`/`exclude: null` behaves as omitted in TypeScript (keeps parent).
    Ok(if let Some(arr) = val.as_array() {
        let items = arr
            .iter()
            .filter_map(|item| item.as_str().map(String::from))
            .collect();
        InheritedOption::Set(items)
    } else {
        InheritedOption::Unset
    })
}

struct OptionalStringListSeed;
impl<'de> de::DeserializeSeed<'de> for OptionalStringListSeed {
    type Value = InheritedOption<Vec<String>>;
    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserialize_optional_string_list(deserializer)
    }
}

struct TriStateStringSeed;
impl<'de> de::DeserializeSeed<'de> for TriStateStringSeed {
    type Value = InheritedOption<String>;
    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserialize_tri_state_string(deserializer)
    }
}

struct TriStateStringListSeed;
impl<'de> de::DeserializeSeed<'de> for TriStateStringListSeed {
    type Value = InheritedOption<Vec<String>>;
    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserialize_tri_state_string_list(deserializer)
    }
}

struct TriStatePathsSeed;
impl<'de> de::DeserializeSeed<'de> for TriStatePathsSeed {
    type Value = InheritedOption<RawPathsEntries>;
    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserialize_tri_state_paths(deserializer)
    }
}

impl<'de> Deserialize<'de> for RawTsConfigDoc {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct DocVisitor;

        impl<'de> Visitor<'de> for DocVisitor {
            type Value = RawTsConfigDoc;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("tsconfig JSON object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut doc = RawTsConfigDoc::default();
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "extends" => {
                            let val = map.next_value::<Value>()?;
                            doc.extends.clear();
                            if let Some(s) = val.as_str() {
                                doc.extends.push(s.to_string());
                            } else if let Some(arr) = val.as_array() {
                                for item in arr {
                                    if let Some(s) = item.as_str() {
                                        doc.extends.push(s.to_string());
                                    }
                                }
                            }
                        }
                        "references" => {
                            let val = map.next_value::<Value>()?;
                            doc.references.clear();
                            if let Some(arr) = val.as_array() {
                                for reference in arr {
                                    if let Some(ref_path) =
                                        reference.get("path").and_then(|v| v.as_str())
                                    {
                                        doc.references.push(ref_path.to_string());
                                    }
                                }
                            }
                        }
                        "compilerOptions" => {
                            doc.compiler_options = map.next_value::<RawCompilerOptionsDoc>()?;
                        }
                        "files" => {
                            doc.files = map.next_value_seed(OptionalStringListSeed)?;
                        }
                        "include" => {
                            doc.include = map.next_value_seed(OptionalStringListSeed)?;
                        }
                        "exclude" => {
                            doc.exclude = map.next_value_seed(OptionalStringListSeed)?;
                        }
                        _ => {
                            let _ = map.next_value::<de::IgnoredAny>()?;
                        }
                    }
                }
                Ok(doc)
            }
        }

        deserializer.deserialize_map(DocVisitor)
    }
}

fn read_tsconfig_doc(tsconfig_path: &Path) -> Result<RawTsConfigDoc, TsConfigError> {
    let content = fs::read_to_string(tsconfig_path).map_err(|err| TsConfigError {
        path: tsconfig_path.to_path_buf(),
        kind: TsConfigErrorKind::Io(err.to_string()),
    })?;
    if let Ok(doc) = serde_json::from_str::<RawTsConfigDoc>(&content) {
        return Ok(doc);
    }
    let cleaned = strip_jsonc_comments(&content, true);
    serde_json::from_str::<RawTsConfigDoc>(&cleaned).map_err(|err| TsConfigError {
        path: tsconfig_path.to_path_buf(),
        kind: TsConfigErrorKind::Parse {
            message: err.to_string(),
            line: err.line(),
            column: err.column(),
        },
    })
}

fn record_diagnostic(
    diagnostics: Option<&DashMap<PathBuf, TsConfigDiagnostic, FxBuildHasher>>,
    real_path: &Path,
    err: &TsConfigError,
) {
    if let Some(map) = diagnostics {
        map.entry(real_path.to_path_buf())
            .or_insert_with(|| err.clone());
    }
}

fn split_package_specifier(spec: &str) -> Option<(&str, &str)> {
    if spec.starts_with('@') {
        let first_slash = spec.find('/')?;
        let rest = &spec[first_slash + 1..];
        if rest.is_empty() {
            return None;
        }
        match rest.find('/') {
            Some(second_rel) => {
                let split = first_slash + 1 + second_rel;
                Some((&spec[..split], &spec[split + 1..]))
            }
            None => Some((spec, "")),
        }
    } else {
        match spec.find('/') {
            Some(idx) => Some((&spec[..idx], &spec[idx + 1..])),
            None => Some((spec, "")),
        }
    }
}

fn probe_config_candidate(candidate: PathBuf, fs_cache: Option<&FsCache>) -> Option<PathBuf> {
    let is_file = |p: &Path| match fs_cache {
        Some(fc) => fc.is_file(p),
        None => p.is_file(),
    };
    if is_file(&candidate) {
        return Some(candidate);
    }
    let with_json = PathBuf::from(format!("{}.json", candidate.to_string_lossy()));
    if is_file(&with_json) {
        return Some(with_json);
    }
    let dir_tsconfig = candidate.join("tsconfig.json");
    if is_file(&dir_tsconfig) {
        return Some(dir_tsconfig);
    }
    None
}

type TsVersion = (u32, u32, u32);
type ParsedProjectCache = FxHashMap<(PathBuf, TsVersion), Option<RawParsedProject>>;

const DEFAULT_TS_VERSION: TsVersion = (5, 9, 0);

#[derive(Clone, Copy)]
enum ExportMatch<'a> {
    Exact,
    Wildcard(&'a str),
    DirPrefix(&'a str),
}

fn canonicalize_entry_path(path: &Path, _fs_cache: Option<&FsCache>) -> PathBuf {
    crate::utils::path::canonicalize_parent_preserve_leaf(path)
}

fn read_typescript_package_version(pkg_json_path: &Path) -> Option<(u32, u32, u32)> {
    let raw = fs::read_to_string(pkg_json_path).ok()?;
    let val: Value = serde_json::from_str(&raw).ok()?;
    let ver_str = val.get("version")?.as_str()?;
    let (maj, min, pat) = parse_partial_version(ver_str)?;
    Some((maj, min.unwrap_or(0), pat.unwrap_or(0)))
}

fn detect_typescript_version_from_dir(
    start_dir: &Path,
    fs_cache: Option<&FsCache>,
) -> Option<(u32, u32, u32)> {
    let is_file = |p: &Path| match fs_cache {
        Some(fc) => fc.is_file(p),
        None => p.is_file(),
    };
    let mut cur = Some(start_dir);
    while let Some(dir) = cur {
        let pkg_json = dir
            .join("node_modules")
            .join("typescript")
            .join("package.json");
        if is_file(&pkg_json) {
            if let Some(ver) = read_typescript_package_version(&pkg_json) {
                return Some(ver);
            }
        }
        cur = dir.parent().filter(|p| *p != dir);
    }
    None
}

fn resolve_effective_ts_version(
    leaf_dir: &Path,
    explicit_override: Option<(u32, u32, u32)>,
    fallback_dir: Option<&Path>,
    fs_cache: Option<&FsCache>,
) -> (u32, u32, u32) {
    if let Some(ver) = explicit_override {
        return ver;
    }
    if let Some(ver) = detect_typescript_version_from_dir(leaf_dir, fs_cache) {
        return ver;
    }
    if let Some(fb) = fallback_dir {
        if fb != leaf_dir {
            if let Some(ver) = detect_typescript_version_from_dir(fb, fs_cache) {
                return ver;
            }
        }
    }
    DEFAULT_TS_VERSION
}

fn parse_partial_version(raw: &str) -> Option<(u32, Option<u32>, Option<u32>)> {
    let trimmed = raw
        .trim()
        .trim_start_matches(['v', 'V'])
        .split(['-', '+'])
        .next()?;
    if trimmed.is_empty() {
        return None;
    }
    let mut parts = trimmed.split('.');
    let major_str = parts.next()?;
    if major_str == "*" || major_str.eq_ignore_ascii_case("x") {
        return None;
    }
    let major = major_str.parse::<u32>().ok()?;
    let minor = match parts.next() {
        None => None,
        Some(s) if s == "*" || s.eq_ignore_ascii_case("x") => None,
        Some(s) => Some(s.parse::<u32>().ok()?),
    };
    let patch = match parts.next() {
        None => None,
        Some(s) if s == "*" || s.eq_ignore_ascii_case("x") => None,
        Some(s) => Some(s.parse::<u32>().ok()?),
    };
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

fn matches_version_comparator(token: &str, ver: (u32, u32, u32)) -> Option<bool> {
    let t = token.trim();
    if t.is_empty() || t == "*" || t.eq_ignore_ascii_case("x") {
        return Some(true);
    }
    if let Some(rest) = t.strip_prefix(">=") {
        let (maj, min, pat) = parse_partial_version(rest)?;
        return Some(ver >= (maj, min.unwrap_or(0), pat.unwrap_or(0)));
    }
    if let Some(rest) = t.strip_prefix("<=") {
        let (maj, min, pat) = parse_partial_version(rest)?;
        return Some(match (min, pat) {
            (Some(m), Some(p)) => ver <= (maj, m, p),
            (Some(m), None) => ver < (maj, m.saturating_add(1), 0),
            (None, _) => ver < (maj.saturating_add(1), 0, 0),
        });
    }
    if let Some(rest) = t.strip_prefix('>') {
        let (maj, min, pat) = parse_partial_version(rest)?;
        return Some(match (min, pat) {
            (Some(m), Some(p)) => ver > (maj, m, p),
            (Some(m), None) => ver >= (maj, m.saturating_add(1), 0),
            (None, _) => ver >= (maj.saturating_add(1), 0, 0),
        });
    }
    if let Some(rest) = t.strip_prefix('<') {
        let (maj, min, pat) = parse_partial_version(rest)?;
        return Some(ver < (maj, min.unwrap_or(0), pat.unwrap_or(0)));
    }
    if let Some(rest) = t.strip_prefix('^') {
        let (maj, min, pat) = parse_partial_version(rest)?;
        let low = (maj, min.unwrap_or(0), pat.unwrap_or(0));
        let upper = if maj > 0 {
            (maj.saturating_add(1), 0, 0)
        } else if let Some(m) = min {
            if m > 0 {
                (0, m.saturating_add(1), 0)
            } else if let Some(p) = pat {
                (0, 0, p.saturating_add(1))
            } else {
                (0, 1, 0)
            }
        } else {
            (1, 0, 0)
        };
        return Some(ver >= low && ver < upper);
    }
    if let Some(rest) = t.strip_prefix('~') {
        let (maj, min, pat) = parse_partial_version(rest)?;
        let low = (maj, min.unwrap_or(0), pat.unwrap_or(0));
        let upper = match min {
            Some(m) => (maj, m.saturating_add(1), 0),
            None => (maj.saturating_add(1), 0, 0),
        };
        return Some(ver >= low && ver < upper);
    }
    let bare = t.strip_prefix('=').unwrap_or(t).trim();
    if bare == "*" || bare.eq_ignore_ascii_case("x") {
        return Some(true);
    }
    let (maj, min, pat) = parse_partial_version(bare)?;
    Some(match (min, pat) {
        (Some(m), Some(p)) => ver == (maj, m, p),
        (Some(m), None) => ver.0 == maj && ver.1 == m,
        (None, _) => ver.0 == maj,
    })
}

fn matches_ts_version_range(range: &str, ver: (u32, u32, u32)) -> bool {
    let range = range.trim();
    if range.is_empty() {
        return false;
    }
    for disjunct in range.split("||") {
        let clause = disjunct.trim();
        if clause.is_empty() {
            continue;
        }
        if let Some((lhs, rhs)) = clause.split_once(" - ") {
            if let (Some(lo), Some(hi)) = (
                matches_version_comparator(&format!(">={}", lhs.trim()), ver),
                matches_version_comparator(&format!("<={}", rhs.trim()), ver),
            ) {
                if lo && hi {
                    return true;
                }
            }
            continue;
        }
        let raw_tokens: Vec<&str> = clause.split_whitespace().collect();
        let mut idx = 0;
        let mut clause_valid = !raw_tokens.is_empty();
        let mut clause_match = true;
        while idx < raw_tokens.len() {
            let tok = raw_tokens[idx];
            let combined;
            let cmp = if matches!(tok, ">=" | "<=" | ">" | "<" | "=" | "^" | "~")
                && idx + 1 < raw_tokens.len()
            {
                combined = format!("{}{}", tok, raw_tokens[idx + 1]);
                idx += 2;
                combined.as_str()
            } else {
                idx += 1;
                tok
            };
            match matches_version_comparator(cmp, ver) {
                Some(true) => {}
                Some(false) => {
                    clause_match = false;
                }
                None => {
                    clause_valid = false;
                    break;
                }
            }
        }
        if clause_valid && clause_match {
            return true;
        }
    }
    false
}

fn is_active_export_condition(cond: &str, ts_version: (u32, u32, u32)) -> bool {
    if matches!(cond, "node" | "require" | "types" | "default") {
        return true;
    }
    if let Some(range) = cond.strip_prefix("types@") {
        return matches_ts_version_range(range, ts_version);
    }
    false
}

fn resolve_export_target_file(
    pkg_dir: &Path,
    target_template: &str,
    export_match: ExportMatch<'_>,
    fs_cache: Option<&FsCache>,
) -> Option<PathBuf> {
    if !target_template.starts_with("./") && target_template != "." {
        return None;
    }
    let substituted = match export_match {
        ExportMatch::Exact => target_template.to_string(),
        ExportMatch::Wildcard(wc) if target_template.contains('*') => {
            target_template.replace('*', wc)
        }
        ExportMatch::Wildcard(_) => target_template.to_string(),
        ExportMatch::DirPrefix(rest) => {
            if !target_template.ends_with('/') {
                return None;
            }
            format!("{}{}", target_template, rest)
        }
    };
    let norm = normalize_tsconfig_rel(&substituted);
    let candidate = fast_join_path(pkg_dir, &norm);
    // Prevent `..` traversal outside the package root.
    if !candidate.starts_with(pkg_dir) {
        return None;
    }
    let is_file = |p: &Path| match fs_cache {
        Some(fc) => fc.is_file(p),
        None => p.is_file(),
    };
    if is_file(&candidate) {
        let is_json = candidate
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("json"))
            .unwrap_or(false);
        if is_json {
            return Some(candidate);
        }
        return None;
    }
    let with_json = PathBuf::from(format!("{}.json", candidate.to_string_lossy()));
    if with_json.starts_with(pkg_dir) && is_file(&with_json) {
        return Some(with_json);
    }
    None
}

enum OrderedJson {
    Null,
    String(String),
    Array(Vec<OrderedJson>),
    Object(Vec<(String, OrderedJson)>),
    Other,
}

impl OrderedJson {
    fn get(&self, key: &str) -> Option<&OrderedJson> {
        match self {
            OrderedJson::Object(entries) => entries.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            OrderedJson::String(s) => Some(s.as_str()),
            _ => None,
        }
    }
}

impl<'de> Deserialize<'de> for OrderedJson {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct OrderedJsonVisitor;

        impl<'de> Visitor<'de> for OrderedJsonVisitor {
            type Value = OrderedJson;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("any JSON value")
            }

            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(OrderedJson::Null)
            }

            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
                Ok(OrderedJson::Other)
            }

            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
                Ok(OrderedJson::Other)
            }

            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
                Ok(OrderedJson::Other)
            }

            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
                Ok(OrderedJson::Other)
            }

            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(OrderedJson::String(v.to_string()))
            }

            fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
                Ok(OrderedJson::String(v))
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut items = Vec::new();
                while let Some(item) = seq.next_element::<OrderedJson>()? {
                    items.push(item);
                }
                Ok(OrderedJson::Array(items))
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut entries: Vec<(String, OrderedJson)> = Vec::new();
                while let Some((k, v)) = map.next_entry::<String, OrderedJson>()? {
                    if let Some(existing) = entries.iter_mut().find(|(ek, _)| *ek == k) {
                        existing.1 = v;
                    } else {
                        entries.push((k, v));
                    }
                }
                Ok(OrderedJson::Object(entries))
            }
        }

        deserializer.deserialize_any(OrderedJsonVisitor)
    }
}

fn resolve_export_value(
    pkg_dir: &Path,
    val: &OrderedJson,
    export_match: ExportMatch<'_>,
    ts_version: (u32, u32, u32),
    fs_cache: Option<&FsCache>,
) -> Option<PathBuf> {
    match val {
        OrderedJson::Null => None,
        OrderedJson::String(s) => resolve_export_target_file(pkg_dir, s, export_match, fs_cache),
        OrderedJson::Array(arr) => {
            for item in arr {
                if let Some(found) =
                    resolve_export_value(pkg_dir, item, export_match, ts_version, fs_cache)
                {
                    return Some(found);
                }
            }
            None
        }
        OrderedJson::Object(entries) => {
            // TypeScript's `nodeNextJsonConfigResolver` checks active conditions
            // (`node`, `require`, `types`, `types@<range>`, `default`) in package.json order.
            // A `null` condition value does not block subsequent matching conditions.
            for (cond, cond_val) in entries {
                if is_active_export_condition(cond, ts_version) {
                    if let Some(found) =
                        resolve_export_value(pkg_dir, cond_val, export_match, ts_version, fs_cache)
                    {
                        return Some(found);
                    }
                }
            }
            None
        }
        OrderedJson::Other => None,
    }
}

fn resolve_package_exports_config(
    pkg_dir: &Path,
    exports: &OrderedJson,
    subpath: &str,
    ts_version: (u32, u32, u32),
    fs_cache: Option<&FsCache>,
) -> Option<PathBuf> {
    let export_key = if subpath.is_empty() {
        ".".to_string()
    } else {
        format!("./{}", subpath.trim_start_matches('/'))
    };

    match exports {
        OrderedJson::String(_) | OrderedJson::Array(_) => {
            if export_key == "." {
                resolve_export_value(pkg_dir, exports, ExportMatch::Exact, ts_version, fs_cache)
            } else {
                None
            }
        }
        OrderedJson::Object(entries) => {
            let is_subpath_map = entries.iter().any(|(k, _)| k.starts_with('.'));
            if !is_subpath_map {
                return if export_key == "." {
                    resolve_export_value(pkg_dir, exports, ExportMatch::Exact, ts_version, fs_cache)
                } else {
                    None
                };
            }

            if let Some((_, exact_val)) = entries.iter().find(|(k, _)| k == &export_key) {
                return resolve_export_value(
                    pkg_dir,
                    exact_val,
                    ExportMatch::Exact,
                    ts_version,
                    fs_cache,
                );
            }

            // Pattern (`./*`, `./*.json`) and trailing-slash directory prefix (`./presets/`) match.
            // Matches TypeScript's `comparePatternKeys`:
            // 1. Larger `base_len` wins (wildcard counts `*` as `star + 1`; dir prefix uses `key.len()`)
            // 2. On equal `base_len`, wildcard beats non-wildcard directory prefix
            // 3. On equal wildcard kind, longer total key length wins
            let mut best: Option<((usize, bool, usize), ExportMatch<'_>, &OrderedJson)> = None;
            for (pat_key, pat_val) in entries {
                if let Some(star) = pat_key.find('*') {
                    if pat_key[star + 1..].contains('*') {
                        continue;
                    }
                    let prefix = &pat_key[..star];
                    let suffix = &pat_key[star + 1..];
                    if export_key.len() >= prefix.len() + suffix.len()
                        && export_key.starts_with(prefix)
                        && export_key.ends_with(suffix)
                    {
                        let matched = &export_key[prefix.len()..export_key.len() - suffix.len()];
                        let score = (star + 1, true, pat_key.len());
                        if best.map_or(true, |(best_score, _, _)| score > best_score) {
                            best = Some((score, ExportMatch::Wildcard(matched), pat_val));
                        }
                    }
                } else if pat_key.ends_with('/') {
                    if let Some(rest) = export_key.strip_prefix(pat_key.as_str()) {
                        let score = (pat_key.len(), false, pat_key.len());
                        if best.map_or(true, |(best_score, _, _)| score > best_score) {
                            best = Some((score, ExportMatch::DirPrefix(rest), pat_val));
                        }
                    }
                }
            }
            if let Some((_, export_match, pat_val)) = best {
                return resolve_export_value(pkg_dir, pat_val, export_match, ts_version, fs_cache);
            }
            None
        }
        _ => None,
    }
}

fn resolve_package_extends_in_dir(
    pkg_dir: &Path,
    subpath: &str,
    ts_version: (u32, u32, u32),
    fs_cache: Option<&FsCache>,
) -> Option<PathBuf> {
    let pkg_json_path = pkg_dir.join("package.json");
    let pkg_json = fs::read_to_string(&pkg_json_path)
        .ok()
        .and_then(|raw| serde_json::from_str::<OrderedJson>(&raw).ok());

    if let Some(ref pkg) = pkg_json {
        if let Some(exports) = pkg.get("exports") {
            if matches!(
                exports,
                OrderedJson::String(_) | OrderedJson::Array(_) | OrderedJson::Object(_)
            ) {
                return resolve_package_exports_config(
                    pkg_dir, exports, subpath, ts_version, fs_cache,
                );
            }
        }
        if subpath.is_empty() {
            if let Some(ts_entry) = pkg.get("tsconfig").and_then(|v| v.as_str()) {
                let norm = normalize_tsconfig_rel(ts_entry);
                let candidate = fast_join_path(pkg_dir, &norm);
                if let Some(found) = probe_config_candidate(candidate, fs_cache) {
                    return Some(found);
                }
            }
        }
    }

    if subpath.is_empty() {
        let default_ts = pkg_dir.join("tsconfig.json");
        let is_file = match fs_cache {
            Some(fc) => fc.is_file(&default_ts),
            None => default_ts.is_file(),
        };
        if is_file {
            return Some(default_ts);
        }
        return None;
    }

    let candidate = fast_join_path(pkg_dir, subpath);
    probe_config_candidate(candidate, fs_cache)
}

fn resolve_extends_path(
    base_dir: &Path,
    extends_str: &str,
    ts_version: (u32, u32, u32),
    fs_cache: Option<&FsCache>,
) -> Option<PathBuf> {
    let norm_ext = normalize_tsconfig_rel(extends_str);
    if norm_ext.starts_with('.') || Path::new(&norm_ext).is_absolute() {
        let candidate = fast_join_path(base_dir, &norm_ext);
        return probe_config_candidate(candidate, fs_cache);
    }

    let (pkg_name, subpath) = split_package_specifier(&norm_ext)?;
    let is_dir = |p: &Path| match fs_cache {
        Some(fc) => fc.is_dir(p),
        None => p.is_dir(),
    };
    let mut cur = Some(base_dir);
    while let Some(dir) = cur {
        let pkg_dir = fast_join_path(&dir.join("node_modules"), pkg_name);
        if is_dir(&pkg_dir) {
            if let Some(config) =
                resolve_package_extends_in_dir(&pkg_dir, subpath, ts_version, fs_cache)
            {
                // TypeScript resolves package `extends` via `nodeNextJsonConfigResolver`, which
                // returns the canonical real file path so subsequent relative `extends` inside a
                // symlinked config resolve next to the real target file.
                let real_config = match fs_cache {
                    Some(fc) => fc.canonicalize(&config),
                    None => crate::utils::path::canonicalize_clean(&config).unwrap_or(config),
                };
                return Some(real_config);
            }
        }
        cur = dir.parent().filter(|p| *p != dir);
    }
    None
}

fn convert_path_list(
    list: InheritedOption<Vec<String>>,
    defining_dir: &Path,
) -> InheritedOption<Vec<TsConfigPathValue>> {
    match list {
        InheritedOption::Unset => InheritedOption::Unset,
        InheritedOption::Cleared => InheritedOption::Cleared,
        InheritedOption::Set(items) => InheritedOption::Set(
            items
                .into_iter()
                .map(|s| TsConfigPathValue::from_raw(&s, defining_dir))
                .collect(),
        ),
    }
}

fn convert_path_value(
    val: InheritedOption<String>,
    defining_dir: &Path,
) -> InheritedOption<TsConfigPathValue> {
    match val {
        InheritedOption::Unset => InheritedOption::Unset,
        InheritedOption::Cleared => InheritedOption::Cleared,
        InheritedOption::Set(s) => {
            InheritedOption::Set(TsConfigPathValue::from_raw(&s, defining_dir))
        }
    }
}

#[derive(Clone)]
struct RawParsedProject {
    dir: PathBuf,
    base_url: InheritedOption<TsConfigPathValue>,
    paths: InheritedOption<RawPathsTable>,
    root_dirs: InheritedOption<Vec<TsConfigPathValue>>,
    out_dir: InheritedOption<TsConfigPathValue>,
    declaration_dir: InheritedOption<TsConfigPathValue>,
    out_file: InheritedOption<TsConfigPathValue>,
    files: InheritedOption<Vec<TsConfigPathValue>>,
    include: InheritedOption<Vec<TsConfigPathValue>>,
    exclude: InheritedOption<Vec<TsConfigPathValue>>,
}

#[allow(clippy::too_many_arguments)]
fn parse_single_project_cached(
    tsconfig_path: &Path,
    ts_version: TsVersion,
    visited_extends: &mut HashSet<PathBuf>,
    doc_cache: &mut FxHashMap<PathBuf, Result<RawTsConfigDoc, TsConfigError>>,
    parsed_cache: &mut ParsedProjectCache,
    fs_cache: Option<&FsCache>,
    diagnostics: Option<&DashMap<PathBuf, TsConfigDiagnostic, FxBuildHasher>>,
) -> Option<RawParsedProject> {
    let entry_path = canonicalize_entry_path(tsconfig_path, fs_cache);
    let real_path = match fs_cache {
        Some(fc) => fc.canonicalize(&entry_path),
        None => crate::utils::path::canonicalize_clean(&entry_path)
            .unwrap_or_else(|_| entry_path.clone()),
    };

    let cache_key = (entry_path.clone(), ts_version);
    if let Some(cached) = parsed_cache.get(&cache_key) {
        return cached.clone();
    }

    if !visited_extends.insert(real_path.clone()) {
        return None;
    }

    let doc = match doc_cache
        .entry(real_path.clone())
        .or_insert_with(|| read_tsconfig_doc(&real_path))
        .clone()
    {
        Ok(val) => val,
        Err(err) => {
            record_diagnostic(diagnostics, &real_path, &err);
            visited_extends.remove(&real_path);
            return None;
        }
    };
    let Some(dir) = entry_path.parent().map(Path::to_path_buf) else {
        visited_extends.remove(&real_path);
        return None;
    };

    let mut base_url: InheritedOption<TsConfigPathValue> = InheritedOption::Unset;
    let mut paths: InheritedOption<RawPathsTable> = InheritedOption::Unset;
    let mut root_dirs: InheritedOption<Vec<TsConfigPathValue>> = InheritedOption::Unset;
    let mut out_dir: InheritedOption<TsConfigPathValue> = InheritedOption::Unset;
    let mut declaration_dir: InheritedOption<TsConfigPathValue> = InheritedOption::Unset;
    let mut out_file: InheritedOption<TsConfigPathValue> = InheritedOption::Unset;
    let mut files: InheritedOption<Vec<TsConfigPathValue>> = InheritedOption::Unset;
    let mut include: InheritedOption<Vec<TsConfigPathValue>> = InheritedOption::Unset;
    let mut exclude: InheritedOption<Vec<TsConfigPathValue>> = InheritedOption::Unset;

    for spec in &doc.extends {
        if let Some(parent_path) = resolve_extends_path(&dir, spec, ts_version, fs_cache) {
            if let Some(parent_proj) = parse_single_project_cached(
                &parent_path,
                ts_version,
                visited_extends,
                doc_cache,
                parsed_cache,
                fs_cache,
                diagnostics,
            ) {
                base_url.apply_override(parent_proj.base_url);
                paths.apply_override(parent_proj.paths);
                root_dirs.apply_override(parent_proj.root_dirs);
                out_dir.apply_override(parent_proj.out_dir);
                declaration_dir.apply_override(parent_proj.declaration_dir);
                out_file.apply_override(parent_proj.out_file);
                files.apply_override(parent_proj.files);
                include.apply_override(parent_proj.include);
                exclude.apply_override(parent_proj.exclude);
            }
        }
    }

    let co = doc.compiler_options;
    base_url.apply_override(convert_path_value(co.base_url, &dir));
    paths.apply_override(match co.paths {
        InheritedOption::Unset => InheritedOption::Unset,
        InheritedOption::Cleared => InheritedOption::Cleared,
        InheritedOption::Set(entries) => InheritedOption::Set(RawPathsTable {
            entries,
            origin_dir: dir.clone(),
        }),
    });
    root_dirs.apply_override(convert_path_list(co.root_dirs, &dir));
    out_dir.apply_override(convert_path_value(co.out_dir, &dir));
    declaration_dir.apply_override(convert_path_value(co.declaration_dir, &dir));
    out_file.apply_override(convert_path_value(co.out_file, &dir));

    files.apply_override(convert_path_list(doc.files, &dir));
    include.apply_override(convert_path_list(doc.include, &dir));
    exclude.apply_override(convert_path_list(doc.exclude, &dir));

    visited_extends.remove(&real_path);

    let proj = RawParsedProject {
        dir,
        base_url,
        paths,
        root_dirs,
        out_dir,
        declaration_dir,
        out_file,
        files,
        include,
        exclude,
    };
    parsed_cache.insert(cache_key, Some(proj.clone()));
    Some(proj)
}

fn finalize_raw_project(raw: RawParsedProject, fs_cache: Option<&FsCache>) -> TsConfigProject {
    let leaf_dir = raw.dir;
    let base_url = raw.base_url.into_option().map(|v| v.resolve(&leaf_dir));

    let finalized_paths: Vec<(String, Vec<String>)> = match raw.paths.into_option() {
        Some(table) => table
            .entries
            .into_iter()
            .map(|(pattern, raw_targets)| {
                let targets = raw_targets
                    .into_iter()
                    .map(|target| {
                        if starts_with_config_dir(&target) {
                            // TypeScript normalizes `${configDir}` targets (collapsing `..` and
                            // stripping trailing `/`) before wildcard substitution.
                            expand_config_dir_path(&target, &leaf_dir)
                                .to_string_lossy()
                                .into_owned()
                        } else {
                            let norm = normalize_tsconfig_rel(&target);
                            if Path::new(&norm).is_absolute() {
                                norm
                            } else if base_url.is_none() && table.origin_dir != leaf_dir {
                                // Without `baseUrl`, relative `paths` targets resolve against the
                                // defining config's directory (`pathsBasePath`).
                                join_pattern_target(&table.origin_dir, &norm)
                            } else {
                                norm
                            }
                        }
                    })
                    .collect();
                (pattern, targets)
            })
            .collect(),
        None => Vec::new(),
    };

    let root_dirs = raw
        .root_dirs
        .into_option()
        .unwrap_or_default()
        .into_iter()
        .map(|v| {
            let p = v.resolve(&leaf_dir);
            match fs_cache {
                Some(fc) if fc.is_dir(&p) => fc.canonicalize(&p),
                None if p.is_dir() => crate::utils::path::canonicalize_clean(&p).unwrap_or(p),
                _ => p,
            }
        })
        .collect();

    let out_dir = raw.out_dir.into_option().map(|v| v.resolve(&leaf_dir));
    let declaration_dir = raw
        .declaration_dir
        .into_option()
        .map(|v| v.resolve(&leaf_dir));
    let out_file = raw.out_file.into_option().map(|v| v.resolve(&leaf_dir));
    let files = raw
        .files
        .into_option()
        .map(|list| list.into_iter().map(|v| v.resolve(&leaf_dir)).collect());
    let include = raw
        .include
        .into_option()
        .map(|list| list.into_iter().map(|v| v.resolve(&leaf_dir)).collect());
    let exclude = match raw.exclude.into_option() {
        Some(list) => Some(list.into_iter().map(|v| v.resolve(&leaf_dir)).collect()),
        None => {
            let mut derived = Vec::new();
            if let Some(ref od) = out_dir {
                derived.push(od.clone());
            }
            if let Some(ref dd) = declaration_dir {
                if !derived.contains(dd) {
                    derived.push(dd.clone());
                }
            }
            if derived.is_empty() {
                None
            } else {
                Some(derived)
            }
        }
    };

    TsConfigProject::from_raw(
        leaf_dir,
        base_url,
        finalized_paths,
        ProjectExtraFields {
            root_dirs,
            root_dir_groups: Vec::new(),
            out_dir,
            declaration_dir,
            out_file,
            files,
            include,
            exclude,
        },
        fs_cache,
    )
}

fn resolve_reference_tsconfig(
    base_dir: &Path,
    reference_path: &str,
    fs_cache: Option<&FsCache>,
) -> PathBuf {
    let norm = normalize_tsconfig_rel(reference_path);
    let target = fast_join_path(base_dir, &norm);
    let is_dir = match fs_cache {
        Some(fc) => fc.is_dir(&target),
        None => target.is_dir(),
    };
    if target.extension().is_some() && !is_dir {
        target
    } else {
        target.join("tsconfig.json")
    }
}

fn load_tsconfig_projects_with_options(
    tsconfig_path: &Path,
    fs_cache: Option<&FsCache>,
    ts_version_override: Option<(u32, u32, u32)>,
    fallback_ts_search_dir: Option<&Path>,
    fail_on_root_error: bool,
    diagnostics: Option<&DashMap<PathBuf, TsConfigDiagnostic, FxBuildHasher>>,
) -> Result<Vec<TsConfigProject>, TsConfigError> {
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut projects: Vec<TsConfigProject> = Vec::new();
    let mut doc_cache: FxHashMap<PathBuf, Result<RawTsConfigDoc, TsConfigError>> =
        FxHashMap::default();
    let mut parsed_cache: ParsedProjectCache = FxHashMap::default();

    #[allow(clippy::too_many_arguments)]
    fn visit(
        current: &Path,
        is_root: bool,
        fail_on_root_error: bool,
        seen: &mut HashSet<PathBuf>,
        projects: &mut Vec<TsConfigProject>,
        doc_cache: &mut FxHashMap<PathBuf, Result<RawTsConfigDoc, TsConfigError>>,
        parsed_cache: &mut ParsedProjectCache,
        fs_cache: Option<&FsCache>,
        ts_version_override: Option<TsVersion>,
        fallback_ts_search_dir: Option<&Path>,
        diagnostics: Option<&DashMap<PathBuf, TsConfigDiagnostic, FxBuildHasher>>,
    ) -> Result<(), TsConfigError> {
        let entry_path = canonicalize_entry_path(current, fs_cache);
        let real_path = match fs_cache {
            Some(fc) => fc.canonicalize(&entry_path),
            None => crate::utils::path::canonicalize_clean(&entry_path)
                .unwrap_or_else(|_| entry_path.clone()),
        };
        if !seen.insert(entry_path.clone()) {
            return Ok(());
        }
        let doc = match doc_cache
            .entry(real_path.clone())
            .or_insert_with(|| read_tsconfig_doc(&real_path))
            .clone()
        {
            Ok(val) => val,
            Err(err) => {
                if is_root && fail_on_root_error {
                    return Err(err);
                }
                record_diagnostic(diagnostics, &real_path, &err);
                return Ok(());
            }
        };
        let Some(base_dir) = entry_path.parent() else {
            return Ok(());
        };
        let ts_version = resolve_effective_ts_version(
            base_dir,
            ts_version_override,
            fallback_ts_search_dir,
            fs_cache,
        );
        let mut visited_extends = HashSet::new();
        if let Some(raw) = parse_single_project_cached(
            &entry_path,
            ts_version,
            &mut visited_extends,
            doc_cache,
            parsed_cache,
            fs_cache,
            diagnostics,
        ) {
            projects.push(finalize_raw_project(raw, fs_cache));
        }
        for ref_path in &doc.references {
            let target = resolve_reference_tsconfig(base_dir, ref_path, fs_cache);
            visit(
                &target,
                false,
                false,
                seen,
                projects,
                doc_cache,
                parsed_cache,
                fs_cache,
                ts_version_override,
                fallback_ts_search_dir,
                diagnostics,
            )?;
        }
        Ok(())
    }

    visit(
        tsconfig_path,
        true,
        fail_on_root_error,
        &mut seen,
        &mut projects,
        &mut doc_cache,
        &mut parsed_cache,
        fs_cache,
        ts_version_override,
        fallback_ts_search_dir,
        diagnostics,
    )?;
    Ok(projects)
}

pub fn load_tsconfig_projects(tsconfig_path: &Path) -> Vec<TsConfigProject> {
    load_tsconfig_projects_with_options(tsconfig_path, None, None, None, false, None)
        .unwrap_or_default()
}

pub fn find_nearest_tsconfig(context_dir: &Path) -> Option<PathBuf> {
    let mut current = crate::utils::path::canonicalize_clean(context_dir)
        .unwrap_or_else(|_| join_paths(&[context_dir]));
    loop {
        let candidate = current.join("tsconfig.json");
        if candidate.is_file() {
            return Some(candidate);
        }
        match current.parent() {
            Some(parent) if parent != current => {
                current = parent.to_path_buf();
            }
            _ => return None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn make_temp_dir(label: &str) -> PathBuf {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "dpdm_tsconfig_test_{}_{}_{}",
            label,
            std::process::id(),
            ts
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn compiled_paths_prioritize_exact_and_longest_prefix_over_wildcard() {
        let dir = make_temp_dir("paths_precedence");
        let tsconfig_path = dir.join("tsconfig.json");
        fs::write(
            &tsconfig_path,
            r#"{
  "compilerOptions": {
    "paths": {
      "@lobehub/ui/*": ["./src/*"],
      "@lobehub/ui/form": ["./src/FormKit"],
      "@lobehub/ui/mdx/*": ["./src/mdx/*"],
      "*": ["./fallback/*"]
    }
  }
}"#,
        )
        .unwrap();

        let resolver = TsConfigResolver::new(Some(tsconfig_path));
        let proj = resolver.resolve_project_arc(&dir).expect("project loaded");

        let match_first = |req: &str| -> Option<String> {
            for (pat, targets) in &proj.compiled_paths {
                if let Some(wc) = pat.match_wildcard(req) {
                    return Some(targets[0].apply(&proj.alias_root_path, wc));
                }
            }
            None
        };

        let form_path = match_first("@lobehub/ui/form").unwrap().replace('\\', "/");
        assert!(
            form_path.ends_with("/src/FormKit"),
            "exact path must beat wildcard `@lobehub/ui/*`, got: {}",
            form_path
        );

        let mdx_path = match_first("@lobehub/ui/mdx/Code").unwrap().replace('\\', "/");
        assert!(
            mdx_path.ends_with("/src/mdx/Code"),
            "longer prefix `@lobehub/ui/mdx/*` must beat `@lobehub/ui/*`, got: {}",
            mdx_path
        );

        let other_path = match_first("@lobehub/ui/Button").unwrap().replace('\\', "/");
        assert!(
            other_path.ends_with("/src/Button"),
            "wildcard `@lobehub/ui/*` should still match other subpaths, got: {}",
            other_path
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn same_dir_tsconfig_reference_does_not_override_root_paths() {
        // Repro: KittyCAD root tsconfig.json with paths referencing empty ./tsconfig.node.json
        let dir = make_temp_dir("same_dir_ref");
        let src_dir = dir.join("src");
        fs::create_dir_all(&src_dir).unwrap();

        let root_ts = dir.join("tsconfig.json");
        let node_ts = dir.join("tsconfig.node.json");
        fs::write(
            &root_ts,
            r#"{
  "compilerOptions": {
    "paths": {
      "@src/*": ["./src/*"]
    }
  },
  "references": [{ "path": "./tsconfig.node.json" }]
}"#,
        )
        .unwrap();
        fs::write(
            &node_ts,
            r#"{
  "compilerOptions": {
    "composite": true
  }
}"#,
        )
        .unwrap();

        let resolver = TsConfigResolver::new(Some(root_ts));
        let proj = resolver
            .resolve_project_arc(&src_dir)
            .expect("project loaded");
        assert!(
            proj.paths.iter().any(|(k, _)| k == "@src/*"),
            "root tsconfig paths must not be shadowed by empty sibling tsconfig.node.json: {:?}",
            proj.paths
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn vite_solution_tsconfig_inherits_referenced_same_dir_paths() {
        let dir = make_temp_dir("vite_solution_ref");
        let src_dir = dir.join("src");
        fs::create_dir_all(&src_dir).unwrap();

        let root_ts = dir.join("tsconfig.json");
        let app_ts = dir.join("tsconfig.app.json");
        let node_ts = dir.join("tsconfig.node.json");
        fs::write(
            &root_ts,
            r#"{
  "files": [],
  "references": [
    { "path": "./tsconfig.app.json" },
    { "path": "./tsconfig.node.json" }
  ]
}"#,
        )
        .unwrap();
        fs::write(
            &app_ts,
            r#"{
  "compilerOptions": {
    "paths": {
      "@/*": ["./src/*"]
    }
  }
}"#,
        )
        .unwrap();
        fs::write(&node_ts, r#"{ "compilerOptions": {} }"#).unwrap();

        let resolver = TsConfigResolver::new(Some(root_ts));
        let proj = resolver
            .resolve_project_arc(&src_dir)
            .expect("project loaded");
        assert!(
            proj.paths.iter().any(|(k, _)| k == "@/*"),
            "solution tsconfig should pick up paths from sibling tsconfig.app.json: {:?}",
            proj.paths
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn inherited_configdir_paths_expand_to_leaf_config_dir_across_single_and_multilevel_extends() {
        let dir = make_temp_dir("configdir_multilevel");
        let grand_dir = dir.join("grand");
        let mid_dir = dir.join("mid");
        let app_dir = dir.join("app");
        let app_src = app_dir.join("src");
        let grand_src = grand_dir.join("src");
        fs::create_dir_all(&grand_src).unwrap();
        fs::create_dir_all(&mid_dir).unwrap();
        fs::create_dir_all(&app_src).unwrap();

        fs::write(
            grand_dir.join("base.json"),
            r#"{
  "compilerOptions": {
    "paths": {
      "@local/*": ["${configDir}/src/*"],
      "@fallback/*": ["${configDir}/gen/*", "${configDir}/src/*"],
      "@parent/*": ["${configDir}/../shared/*"],
      "@exact": ["${configDir}"],
      "@backslash/*": ["${configDir}\\src\\*"],
      "@nosep/*": ["${configDir}src/*"],
      "@mid-ignored/*": ["foo/${configDir}/src/*"],
      "@dot-ignored/*": ["./${configDir}/src/*"],
      "@upper-ignored/*": ["${CONFIGDIR}/src/*"]
    }
  }
}"#,
        )
        .unwrap();
        fs::write(
            mid_dir.join("mid.json"),
            r#"{ "extends": "../grand/base.json" }"#,
        )
        .unwrap();
        let app_ts = app_dir.join("tsconfig.json");
        fs::write(&app_ts, r#"{ "extends": "../mid/mid.json" }"#).unwrap();

        let resolver = TsConfigResolver::new(Some(app_ts));
        let proj = resolver.resolve_project_arc(&app_src).expect("project");
        let canonical_app = crate::utils::path::canonicalize_clean(&app_dir).unwrap();
        let canonical_root = crate::utils::path::canonicalize_clean(&dir).unwrap();

        let resolve_target = |req: &str| -> Vec<String> {
            for (pat, targets) in &proj.compiled_paths {
                if let Some(wc) = pat.match_wildcard(req) {
                    return targets
                        .iter()
                        .map(|t| t.apply(&proj.alias_root_path, wc).replace('\\', "/"))
                        .collect();
                }
            }
            vec![]
        };

        let app_str = canonical_app.to_string_lossy().replace('\\', "/");
        let root_str = canonical_root.to_string_lossy().replace('\\', "/");

        assert_eq!(
            resolve_target("@local/b"),
            vec![format!("{}/src/b", app_str)]
        );
        assert_eq!(
            resolve_target("@fallback/b"),
            vec![format!("{}/gen/b", app_str), format!("{}/src/b", app_str)]
        );
        assert_eq!(
            resolve_target("@parent/util"),
            vec![format!("{}/shared/util", root_str)]
        );
        assert_eq!(resolve_target("@exact"), vec![app_str.clone()]);
        assert_eq!(
            resolve_target("@backslash/b"),
            vec![format!("{}/src/b", app_str)]
        );
        assert_eq!(
            resolve_target("@nosep/b"),
            vec![format!("{}/src/b", app_str)]
        );

        // Non-leading or wrong-case `${configDir}` must NOT be expanded
        let mid_ignored = &resolve_target("@mid-ignored/b")[0];
        assert!(
            mid_ignored.contains("${configDir}"),
            "non-leading configDir must stay literal, got: {}",
            mid_ignored
        );
        let dot_ignored = &resolve_target("@dot-ignored/b")[0];
        assert!(
            dot_ignored.contains("${configDir}"),
            "./ prefixed configDir must stay literal, got: {}",
            dot_ignored
        );
        let upper_ignored = &resolve_target("@upper-ignored/b")[0];
        assert!(
            upper_ignored.contains("${CONFIGDIR}"),
            "wrong-case CONFIGDIR must stay literal, got: {}",
            upper_ignored
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn inherited_non_configdir_paths_and_baseurl_preserve_ts_defining_dir_semantics() {
        let dir = make_temp_dir("non_configdir_semantics");
        let base_dir = dir.join("base");
        let app_dir = dir.join("app");
        fs::create_dir_all(base_dir.join("src")).unwrap();
        fs::create_dir_all(app_dir.join("src")).unwrap();

        let canonical_base = crate::utils::path::canonicalize_clean(&base_dir).unwrap();
        let canonical_app = crate::utils::path::canonicalize_clean(&app_dir).unwrap();
        let base_str = canonical_base.to_string_lossy().replace('\\', "/");
        let app_str = canonical_app.to_string_lossy().replace('\\', "/");

        // 1. Parent relative paths with NO baseUrl -> resolves against parent dir (base/)
        fs::write(
            base_dir.join("rel_only.json"),
            r#"{ "compilerOptions": { "paths": { "@rel/*": ["./src/*"] } } }"#,
        )
        .unwrap();
        let app_rel = app_dir.join("tsconfig.rel.json");
        fs::write(&app_rel, r#"{ "extends": "../base/rel_only.json" }"#).unwrap();
        let proj_rel = TsConfigResolver::new(Some(app_rel))
            .resolve_project_arc(&app_dir)
            .unwrap();
        let mapped_rel = proj_rel.compiled_paths[0].1[0]
            .apply(&proj_rel.alias_root_path, "b")
            .replace('\\', "/");
        assert_eq!(mapped_rel, format!("{}/src/b", base_str));

        // 2. Parent baseUrl="${configDir}" + relative paths -> resolves against leaf dir (app/)
        fs::write(
            base_dir.join("cd_baseurl.json"),
            r#"{ "compilerOptions": { "baseUrl": "${configDir}", "paths": { "@rel/*": ["src/*"] } } }"#,
        )
        .unwrap();
        let app_cd_bu = app_dir.join("tsconfig.cd_bu.json");
        fs::write(&app_cd_bu, r#"{ "extends": "../base/cd_baseurl.json" }"#).unwrap();
        let proj_cd_bu = TsConfigResolver::new(Some(app_cd_bu))
            .resolve_project_arc(&app_dir)
            .unwrap();
        assert_eq!(
            proj_cd_bu.base_url.as_deref(),
            Some(canonical_app.as_path())
        );
        let mapped_cd_bu = proj_cd_bu.compiled_paths[0].1[0]
            .apply(&proj_cd_bu.alias_root_path, "b")
            .replace('\\', "/");
        assert_eq!(mapped_cd_bu, format!("{}/src/b", app_str));

        // 3. Parent baseUrl="." (base/) + child ${configDir} paths -> baseUrl stays base/, paths hits app/
        fs::write(
            base_dir.join("dot_baseurl.json"),
            r#"{ "compilerOptions": { "baseUrl": "." } }"#,
        )
        .unwrap();
        let app_mix = app_dir.join("tsconfig.mix.json");
        fs::write(
            &app_mix,
            r#"{
  "extends": "../base/dot_baseurl.json",
  "compilerOptions": {
    "paths": {
      "@local/*": ["${configDir}/src/*"],
      "@from-bu/*": ["./src/*"]
    }
  }
}"#,
        )
        .unwrap();
        let proj_mix = TsConfigResolver::new(Some(app_mix))
            .resolve_project_arc(&app_dir)
            .unwrap();
        assert_eq!(proj_mix.base_url.as_deref(), Some(canonical_base.as_path()));
        let lookup = |req: &str| -> String {
            for (pat, targets) in &proj_mix.compiled_paths {
                if let Some(wc) = pat.match_wildcard(req) {
                    return targets[0]
                        .apply(&proj_mix.alias_root_path, wc)
                        .replace('\\', "/");
                }
            }
            panic!("missing pattern for {}", req);
        };
        assert_eq!(lookup("@local/b"), format!("{}/src/b", app_str));
        assert_eq!(lookup("@from-bu/b"), format!("{}/src/b", base_str));

        // 4. Parent relative paths + child baseUrl="." -> relative paths resolve against child baseUrl (app/)
        let app_child_bu = app_dir.join("tsconfig.child_bu.json");
        fs::write(
            &app_child_bu,
            r#"{ "extends": "../base/rel_only.json", "compilerOptions": { "baseUrl": "." } }"#,
        )
        .unwrap();
        let proj_child_bu = TsConfigResolver::new(Some(app_child_bu))
            .resolve_project_arc(&app_dir)
            .unwrap();
        assert_eq!(
            proj_child_bu.base_url.as_deref(),
            Some(canonical_app.as_path())
        );
        let mapped_child_bu = proj_child_bu.compiled_paths[0].1[0]
            .apply(&proj_child_bu.alias_root_path, "b")
            .replace('\\', "/");
        assert_eq!(mapped_child_bu, format!("{}/src/b", app_str));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn inherited_files_include_exclude_outdir_rootdirs_and_prefix_collision_safety() {
        let dir = make_temp_dir("fields_and_prefix_collision");
        let base_dir = dir.join("base");
        let app_dir = dir.join("app");
        let app2_dir = dir.join("app2");
        fs::create_dir_all(&base_dir).unwrap();
        fs::create_dir_all(app_dir.join("src")).unwrap();
        fs::create_dir_all(app_dir.join("gen")).unwrap();
        fs::create_dir_all(app2_dir.join("src")).unwrap();

        let canonical_base = crate::utils::path::canonicalize_clean(&base_dir).unwrap();
        let canonical_app = crate::utils::path::canonicalize_clean(&app_dir).unwrap();
        let canonical_app2 = crate::utils::path::canonicalize_clean(&app2_dir).unwrap();

        // 1. Inherited ${configDir} fields + default exclude derived from outDir & declarationDir
        fs::write(
            base_dir.join("cd.json"),
            r#"{
  "compilerOptions": {
    "rootDirs": ["${configDir}/src", "${configDir}/gen"],
    "outDir": "${configDir}/dist/",
    "declarationDir": "${configDir}/types",
    "outFile": "${configDir}/bundle.js"
  },
  "files": ["${configDir}/src/entry.ts"],
  "include": ["${configDir}/src/**/*.ts"]
}"#,
        )
        .unwrap();
        let app_cd = app_dir.join("tsconfig.cd.json");
        fs::write(&app_cd, r#"{ "extends": "../base/cd.json" }"#).unwrap();
        let proj_cd = TsConfigResolver::new(Some(app_cd))
            .resolve_project_arc(&app_dir)
            .unwrap();

        assert_eq!(
            proj_cd.root_dirs,
            vec![canonical_app.join("src"), canonical_app.join("gen")]
        );
        assert_eq!(proj_cd.out_dir, Some(canonical_app.join("dist")));
        assert_eq!(proj_cd.declaration_dir, Some(canonical_app.join("types")));
        assert_eq!(proj_cd.out_file, Some(canonical_app.join("bundle.js")));
        assert_eq!(
            proj_cd.files,
            Some(vec![canonical_app.join("src/entry.ts")])
        );
        assert_eq!(
            proj_cd.include,
            Some(vec![canonical_app.join("src/**/*.ts")])
        );
        assert_eq!(
            proj_cd.exclude,
            Some(vec![
                canonical_app.join("dist"),
                canonical_app.join("types"),
            ])
        );

        // Component-safe prefix checks: /repo/app does not match /repo/app2,
        // and rootDirs requires a trailing separator when candidate equals root_dir.
        assert_eq!(
            proj_cd.longest_root_dir_match(&canonical_app.join("src/a.ts"), false),
            Some((0, Path::new("a.ts")))
        );
        assert_eq!(
            proj_cd.longest_root_dir_match(&canonical_app2.join("src/a.ts"), false),
            None
        );
        assert_eq!(
            proj_cd.longest_root_dir_match(&canonical_app.join("src"), false),
            None
        );
        assert_eq!(
            proj_cd.longest_root_dir_match(&canonical_app.join("src"), true),
            Some((0, Path::new("")))
        );

        // 2. Explicit exclude overrides default outDir/declarationDir exclude
        fs::write(
            base_dir.join("explicit_excl.json"),
            r#"{
  "compilerOptions": { "outDir": "${configDir}/dist" },
  "exclude": ["${configDir}/custom_ignore"]
}"#,
        )
        .unwrap();
        let app_excl = app_dir.join("tsconfig.excl.json");
        fs::write(&app_excl, r#"{ "extends": "../base/explicit_excl.json" }"#).unwrap();
        let proj_excl = TsConfigResolver::new(Some(app_excl))
            .resolve_project_arc(&app_dir)
            .unwrap();
        assert_eq!(
            proj_excl.exclude,
            Some(vec![canonical_app.join("custom_ignore")])
        );

        // 3. Traditional relative fields (NO ${configDir}) resolve relative to defining config (base/)
        fs::write(
            base_dir.join("rel.json"),
            r#"{
  "compilerOptions": {
    "rootDirs": ["./src", "./gen"],
    "outDir": "./dist",
    "declarationDir": "./types"
  },
  "include": ["src/**/*.ts"]
}"#,
        )
        .unwrap();
        let app_rel = app_dir.join("tsconfig.rel.json");
        fs::write(&app_rel, r#"{ "extends": "../base/rel.json" }"#).unwrap();
        let proj_rel = TsConfigResolver::new(Some(app_rel))
            .resolve_project_arc(&app_dir)
            .unwrap();
        assert_eq!(
            proj_rel.root_dirs,
            vec![canonical_base.join("src"), canonical_base.join("gen")]
        );
        assert_eq!(proj_rel.out_dir, Some(canonical_base.join("dist")));
        assert_eq!(
            proj_rel.include,
            Some(vec![canonical_base.join("src/**/*.ts")])
        );
        assert_eq!(
            proj_rel.exclude,
            Some(vec![
                canonical_base.join("dist"),
                canonical_base.join("types"),
            ])
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn shared_base_configdir_is_not_poisoned_across_referenced_projects() {
        let dir = make_temp_dir("shared_base_refs");
        let base_dir = dir.join("base");
        let app1_dir = dir.join("app");
        let app2_dir = dir.join("app2");
        fs::create_dir_all(&base_dir).unwrap();
        fs::create_dir_all(app1_dir.join("src")).unwrap();
        fs::create_dir_all(app2_dir.join("src")).unwrap();

        fs::write(
            base_dir.join("base.json"),
            r#"{
  "compilerOptions": {
    "baseUrl": "${configDir}",
    "paths": { "@local/*": ["${configDir}/src/*"] }
  }
}"#,
        )
        .unwrap();
        fs::write(
            app1_dir.join("tsconfig.json"),
            r#"{ "extends": "../base/base.json" }"#,
        )
        .unwrap();
        fs::write(
            app2_dir.join("tsconfig.json"),
            r#"{ "extends": "../base/base.json" }"#,
        )
        .unwrap();
        let root_ts = dir.join("tsconfig.json");
        fs::write(
            &root_ts,
            r#"{
  "files": [],
  "references": [{ "path": "./app" }, { "path": "./app2" }]
}"#,
        )
        .unwrap();

        let resolver = TsConfigResolver::new(Some(root_ts));
        let p1 = resolver.resolve_project_arc(&app1_dir.join("src")).unwrap();
        let p2 = resolver.resolve_project_arc(&app2_dir.join("src")).unwrap();

        let c1 = crate::utils::path::canonicalize_clean(&app1_dir).unwrap();
        let c2 = crate::utils::path::canonicalize_clean(&app2_dir).unwrap();

        assert_eq!(p1.base_url.as_deref(), Some(c1.as_path()));
        assert_eq!(p2.base_url.as_deref(), Some(c2.as_path()));

        let m1 = p1.compiled_paths[0].1[0]
            .apply(&p1.alias_root_path, "b")
            .replace('\\', "/");
        let m2 = p2.compiled_paths[0].1[0]
            .apply(&p2.alias_root_path, "b")
            .replace('\\', "/");
        assert_eq!(
            m1,
            format!("{}/src/b", c1.to_string_lossy().replace('\\', "/"))
        );
        assert_eq!(
            m2,
            format!("{}/src/b", c2.to_string_lossy().replace('\\', "/"))
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn paths_whole_table_replacement_and_explicit_null_resets() {
        let dir = make_temp_dir("paths_replace_and_null");
        let base_dir = dir.join("base");
        let app_dir = dir.join("app");
        fs::create_dir_all(base_dir.join("src")).unwrap();
        fs::create_dir_all(app_dir.join("src")).unwrap();

        let canonical_base = crate::utils::path::canonicalize_clean(&base_dir).unwrap();
        let base_str = canonical_base.to_string_lossy().replace('\\', "/");

        fs::write(
            base_dir.join("base.json"),
            r#"{
  "compilerOptions": {
    "baseUrl": "${configDir}",
    "paths": {
      "@local/*": ["./src/*"]
    },
    "rootDirs": ["${configDir}/src", "${configDir}/gen"],
    "outDir": "${configDir}/dist",
    "declarationDir": "${configDir}/types",
    "outFile": "${configDir}/out.js"
  },
  "files": ["${configDir}/src/a.ts"],
  "include": ["${configDir}/src/**/*"],
  "exclude": ["${configDir}/ignored"]
}"#,
        )
        .unwrap();

        // Child resets baseUrl, rootDirs, outDir, declarationDir, outFile, files, include, exclude to null.
        // Without baseUrl, inherited relative paths fall back to base/ (pathsBasePath).
        let null_ts = app_dir.join("tsconfig.null.json");
        fs::write(
            &null_ts,
            r#"{
  "extends": "../base/base.json",
  "compilerOptions": {
    "baseUrl": null,
    "rootDirs": null,
    "outDir": null,
    "declarationDir": null,
    "outFile": null
  },
  "files": null,
  "include": null,
  "exclude": null
}"#,
        )
        .unwrap();
        let canonical_app = crate::utils::path::canonicalize_clean(&app_dir).unwrap();
        let proj_null = TsConfigResolver::new(Some(null_ts))
            .resolve_project_arc(&app_dir)
            .unwrap();
        assert_eq!(proj_null.base_url, None);
        assert!(proj_null.root_dirs.is_empty());
        assert_eq!(proj_null.out_dir, None);
        assert_eq!(proj_null.declaration_dir, None);
        assert_eq!(proj_null.out_file, None);
        // Top-level files/include/exclude: null preserves parent arrays in TypeScript.
        assert_eq!(proj_null.files, Some(vec![canonical_app.join("src/a.ts")]));
        assert_eq!(
            proj_null.include,
            Some(vec![canonical_app.join("src/**/*")])
        );
        assert_eq!(proj_null.exclude, Some(vec![canonical_app.join("ignored")]));
        let mapped = proj_null.compiled_paths[0].1[0]
            .apply(&proj_null.alias_root_path, "b")
            .replace('\\', "/");
        assert_eq!(mapped, format!("{}/src/b", base_str));

        // Child clears paths via empty object `{}` or `null`
        let empty_paths_ts = app_dir.join("tsconfig.empty_paths.json");
        fs::write(
            &empty_paths_ts,
            r#"{ "extends": "../base/base.json", "compilerOptions": { "paths": {} } }"#,
        )
        .unwrap();
        let proj_empty = TsConfigResolver::new(Some(empty_paths_ts))
            .resolve_project_arc(&app_dir)
            .unwrap();
        assert!(proj_empty.paths.is_empty());

        let null_paths_ts = app_dir.join("tsconfig.null_paths.json");
        fs::write(
            &null_paths_ts,
            r#"{ "extends": "../base/base.json", "compilerOptions": { "paths": null } }"#,
        )
        .unwrap();
        let proj_null_paths = TsConfigResolver::new(Some(null_paths_ts))
            .resolve_project_arc(&app_dir)
            .unwrap();
        assert!(proj_null_paths.paths.is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn equal_prefix_paths_keep_declaration_order_and_template_targets_normalize_early() {
        let dir = make_temp_dir("paths_order_and_template_norm");
        let base_dir = dir.join("base");
        let app_dir = dir.join("app");
        fs::create_dir_all(&base_dir).unwrap();
        fs::create_dir_all(app_dir.join("src")).unwrap();

        let canonical_app = crate::utils::path::canonicalize_clean(&app_dir).unwrap();
        let app_str = canonical_app.to_string_lossy().replace('\\', "/");

        fs::write(
            base_dir.join("base.json"),
            r#"{
  "compilerOptions": {
    "paths": {
      "@eq/*zz": ["${configDir}/first/*"],
      "@eq/*aa": ["${configDir}/second/*"],
      "@eq/*a": ["${configDir}/third/*"],
      "@norm/*": ["${configDir}/src/*/../b"],
      "@trail": ["${configDir}/src/b/"]
    }
  }
}"#,
        )
        .unwrap();
        let app_ts = app_dir.join("tsconfig.json");
        fs::write(&app_ts, r#"{ "extends": "../base/base.json" }"#).unwrap();

        let proj = TsConfigResolver::new(Some(app_ts))
            .resolve_project_arc(&app_dir)
            .unwrap();

        // Exact patterns sort first, then equal-prefix `@eq/*` entries preserve JSON order.
        let ordered_keys: Vec<&str> = proj
            .compiled_paths
            .iter()
            .filter_map(|(pat, _)| match pat {
                CompiledAliasPattern::PrefixSuffix { prefix, suffix } if prefix == "@eq/" => {
                    Some(suffix.as_str())
                }
                _ => None,
            })
            .collect();
        assert_eq!(ordered_keys, vec!["zz", "aa", "a"]);

        let match_target = |req: &str| -> String {
            for (pat, targets) in &proj.compiled_paths {
                if let Some(wc) = pat.match_wildcard(req) {
                    return targets[0]
                        .apply(&proj.alias_root_path, wc)
                        .replace('\\', "/");
                }
            }
            panic!("missing pattern for {}", req);
        };
        assert_eq!(match_target("@norm/sub/dir"), format!("{}/src/b", app_str));
        assert_eq!(match_target("@trail"), format!("{}/src/b", app_str));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn same_dir_solution_rootdirs_does_not_shadow_referenced_paths_or_baseurl() {
        let dir = make_temp_dir("same_dir_rootdirs_solution");
        let src_dir = dir.join("src");
        let gen_dir = dir.join("gen");
        fs::create_dir_all(&src_dir).unwrap();
        fs::create_dir_all(&gen_dir).unwrap();

        let root_ts = dir.join("tsconfig.json");
        let app_ts = dir.join("tsconfig.app.json");
        fs::write(
            &root_ts,
            r#"{
  "files": [],
  "references": [{ "path": "./tsconfig.app.json" }],
  "compilerOptions": {
    "rootDirs": ["src", "gen"]
  }
}"#,
        )
        .unwrap();
        fs::write(
            &app_ts,
            r#"{
  "compilerOptions": {
    "baseUrl": "./src",
    "paths": {
      "@local/*": ["*"]
    }
  }
}"#,
        )
        .unwrap();

        let resolver = TsConfigResolver::new(Some(root_ts));
        let proj = resolver.resolve_project_arc(&src_dir).unwrap();
        let canonical_src = crate::utils::path::canonicalize_clean(&src_dir).unwrap();
        let canonical_gen = crate::utils::path::canonicalize_clean(&gen_dir).unwrap();

        assert_eq!(proj.base_url.as_deref(), Some(canonical_src.as_path()));
        assert!(proj.paths.iter().any(|(k, _)| k == "@local/*"));
        assert_eq!(proj.root_dirs, vec![canonical_src, canonical_gen]);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn references_do_not_expand_configdir_and_trim_preserves_drive_and_unc_roots() {
        let dir = make_temp_dir("ref_literal_and_roots");
        let src_dir = dir.join("src");
        fs::create_dir_all(&src_dir).unwrap();
        fs::write(
            src_dir.join("tsconfig.json"),
            r#"{ "compilerOptions": { "paths": { "@ref/*": ["./*"] } } }"#,
        )
        .unwrap();
        let root_ts = dir.join("tsconfig.json");
        fs::write(
            &root_ts,
            r#"{ "files": [], "references": [{ "path": "${configDir}/src" }] }"#,
        )
        .unwrap();

        let projects = load_tsconfig_projects(&root_ts);
        assert_eq!(
            projects.len(),
            1,
            "references[].path should keep ${{configDir}} literal"
        );

        // Empty string, bare drive prefix, Windows drive roots, and UNC roots
        assert_eq!(trim_trailing_slash(""), "");
        assert_eq!(trim_trailing_slash("/"), "/");
        assert_eq!(trim_trailing_slash("///"), "/");
        assert_eq!(trim_trailing_slash("C:"), "C:");
        assert_eq!(trim_trailing_slash("C:/"), "C:/");
        assert_eq!(trim_trailing_slash("C:///"), "C:/");
        assert_eq!(trim_trailing_slash("C:/dist/"), "C:/dist");
        assert_eq!(trim_trailing_slash("//server/share/"), "//server/share");

        // Empty baseUrl resolves to defining config dir; bare drive prefix does not panic
        let empty_bu_ts = dir.join("tsconfig.empty_bu.json");
        fs::write(&empty_bu_ts, r#"{ "compilerOptions": { "baseUrl": "" } }"#).unwrap();
        let proj_empty_bu = TsConfigResolver::new(Some(empty_bu_ts))
            .resolve_project_arc(&dir)
            .unwrap();
        let canonical_dir = crate::utils::path::canonicalize_clean(&dir).unwrap();
        assert_eq!(
            proj_empty_bu.base_url.as_deref(),
            Some(canonical_dir.as_path())
        );

        let bare_drive_ts = dir.join("tsconfig.bare_drive.json");
        fs::write(
            &bare_drive_ts,
            r#"{ "compilerOptions": { "baseUrl": "C:" } }"#,
        )
        .unwrap();
        let proj_bare_drive = TsConfigResolver::new(Some(bare_drive_ts))
            .resolve_project_arc(&dir)
            .unwrap();
        assert!(proj_bare_drive.base_url.is_some());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn package_extends_respects_tsconfig_field_and_strict_exports() {
        let dir = make_temp_dir("pkg_extends_exports");
        let pkg_a = dir.join("node_modules/@org/cfg-a");
        let pkg_b = dir.join("node_modules/@org/cfg-b/configs");
        let app_dir = dir.join("app");
        fs::create_dir_all(&pkg_a).unwrap();
        fs::create_dir_all(&pkg_b).unwrap();
        fs::create_dir_all(app_dir.join("src")).unwrap();

        // 1. Package `tsconfig` field beats default `tsconfig.json`
        fs::write(
            pkg_a.join("package.json"),
            r#"{ "name": "@org/cfg-a", "tsconfig": "./custom.json" }"#,
        )
        .unwrap();
        fs::write(
            pkg_a.join("custom.json"),
            r#"{ "compilerOptions": { "paths": { "@local/*": ["${configDir}/src/*"] } } }"#,
        )
        .unwrap();
        fs::write(
            pkg_a.join("tsconfig.json"),
            r#"{ "compilerOptions": { "paths": { "@local/*": ["${configDir}/wrong/*"] } } }"#,
        )
        .unwrap();

        let ts_a = app_dir.join("tsconfig.a.json");
        fs::write(&ts_a, r#"{ "extends": "@org/cfg-a" }"#).unwrap();
        let proj_a = TsConfigResolver::new(Some(ts_a))
            .resolve_project_arc(&app_dir)
            .unwrap();
        assert!(proj_a.paths[0].1[0]
            .replace('\\', "/")
            .ends_with("/app/src/*"));

        // 2. Package `exports` evaluates active conditions in JSON declaration order,
        // ignores inactive conditions (`import`, `tsconfig`), supports wildcards, and blocks unexported files.
        let pkg_b_root = dir.join("node_modules/@org/cfg-b");
        fs::write(
            pkg_b_root.join("package.json"),
            r#"{
  "name": "@org/cfg-b",
  "exports": {
    "./inactive": {
      "import": "./configs/wrong.json",
      "tsconfig": "./configs/wrong.json",
      "default": "./configs/base.json"
    },
    "./req-first": {
      "require": "./configs/base.json",
      "node": "./configs/wrong.json"
    },
    "./node-first": {
      "node": "./configs/base.json",
      "require": "./configs/wrong.json"
    },
    "./*": "./configs/*.json"
  }
}"#,
        )
        .unwrap();
        fs::write(
            pkg_b.join("base.json"),
            r#"{ "compilerOptions": { "paths": { "@from-base/*": ["${configDir}/src/*"] } } }"#,
        )
        .unwrap();
        fs::write(
            pkg_b.join("wrong.json"),
            r#"{ "compilerOptions": { "paths": { "@from-wrong/*": ["${configDir}/gen/*"] } } }"#,
        )
        .unwrap();
        fs::write(
            pkg_b.join("extra.json"),
            r#"{ "compilerOptions": { "paths": { "@from-wild/*": ["${configDir}/src/*"] } } }"#,
        )
        .unwrap();
        fs::write(
            pkg_b_root.join("secret.json"),
            r#"{ "compilerOptions": { "paths": { "@secret/*": ["${configDir}/src/*"] } } }"#,
        )
        .unwrap();

        for (name, spec) in [
            ("tsconfig.inactive.json", "@org/cfg-b/inactive"),
            ("tsconfig.req_first.json", "@org/cfg-b/req-first"),
            ("tsconfig.node_first.json", "@org/cfg-b/node-first"),
        ] {
            let ts_path = app_dir.join(name);
            fs::write(&ts_path, format!(r#"{{ "extends": "{}" }}"#, spec)).unwrap();
            let proj = TsConfigResolver::new(Some(ts_path))
                .resolve_project_arc(&app_dir)
                .unwrap();
            assert_eq!(proj.paths[0].0, "@from-base/*", "failed for {}", spec);
        }

        let ts_wild = app_dir.join("tsconfig.wild.json");
        fs::write(&ts_wild, r#"{ "extends": "@org/cfg-b/extra" }"#).unwrap();
        let proj_wild = TsConfigResolver::new(Some(ts_wild))
            .resolve_project_arc(&app_dir)
            .unwrap();
        assert_eq!(proj_wild.paths[0].0, "@from-wild/*");

        // Unexported subpath is blocked (exports maps `./secret` to `./configs/secret.json`, which does not exist,
        // and must not bypass exports to read root `secret.json`).
        let ts_secret = app_dir.join("tsconfig.secret.json");
        fs::write(&ts_secret, r#"{ "extends": "@org/cfg-b/secret" }"#).unwrap();
        let proj_secret = TsConfigResolver::new(Some(ts_secret))
            .resolve_project_arc(&app_dir)
            .unwrap();
        assert!(proj_secret.paths.is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn package_extends_edge_cases_match_tsc_ground_truth() {
        // 0004: version range matching for `types@<range>`
        assert!(matches_ts_version_range(">=5.5", (5, 9, 0)));
        assert!(matches_ts_version_range(">=5.5.0 <6.0.0", (5, 9, 0)));
        assert!(matches_ts_version_range("^5.5", (5, 9, 0)));
        assert!(matches_ts_version_range("~5.9.0", (5, 9, 0)));
        assert!(matches_ts_version_range("5.0 - 5.9", (5, 9, 0)));
        assert!(matches_ts_version_range("<4.0 || >=5.5", (5, 9, 0)));
        assert!(matches_ts_version_range("*", (5, 9, 0)));
        assert!(!matches_ts_version_range(">=99.0", (5, 9, 0)));
        assert!(!matches_ts_version_range("<5.5", (5, 9, 0)));
        assert!(!matches_ts_version_range("~5.5.0", (5, 9, 0)));

        let dir = make_temp_dir("pkg_extends_devin_edges");
        let app_dir = dir.join("app");
        fs::create_dir_all(app_dir.join("src")).unwrap();

        // 0002: nearest node_modules/cfg lacks preset (both without exports and with exports blocking);
        // outer node_modules/cfg/preset.json is resolved by continuing ancestor search.
        let outer_cfg = dir.join("node_modules/cfg");
        let near_cfg = app_dir.join("node_modules/cfg");
        fs::create_dir_all(&outer_cfg).unwrap();
        fs::create_dir_all(&near_cfg).unwrap();
        fs::write(
            outer_cfg.join("package.json"),
            r#"{ "name": "cfg" }"#,
        )
        .unwrap();
        fs::write(
            outer_cfg.join("preset.json"),
            r#"{ "compilerOptions": { "paths": { "@outer/*": ["${configDir}/src/*"] } } }"#,
        )
        .unwrap();
        fs::write(
            near_cfg.join("package.json"),
            r#"{ "name": "cfg", "exports": { "./other": "./other.json" } }"#,
        )
        .unwrap();
        let ts_climb = app_dir.join("tsconfig.climb.json");
        fs::write(&ts_climb, r#"{ "extends": "cfg/preset.json" }"#).unwrap();
        let proj_climb = TsConfigResolver::new(Some(ts_climb))
            .resolve_project_arc(&app_dir)
            .unwrap();
        assert_eq!(proj_climb.paths[0].0, "@outer/*");

        // 0004 & 0005 & 0008: `types@<range>`, `null` condition fallback vs subpath `null` block,
        // and trailing-slash directory prefix exports (`./presets/`: `./published/`).
        let exp_pkg = dir.join("node_modules/exp-edges");
        fs::create_dir_all(exp_pkg.join("published/v2")).unwrap();
        fs::write(
            exp_pkg.join("package.json"),
            r#"{
  "name": "exp-edges",
  "exports": {
    "./ver-ok": { "types@>=5.5": "./modern.json", "default": "./legacy.json" },
    "./ver-hi": { "types@>=99.0": "./modern.json", "default": "./legacy.json" },
    "./cond-null": { "types": null, "require": null, "default": "./legacy.json" },
    "./sub-null": null,
    "./presets/": "./published/",
    "./presets/v2/": "./published/v2/"
  }
}"#,
        )
        .unwrap();
        fs::write(
            exp_pkg.join("modern.json"),
            r#"{ "compilerOptions": { "paths": { "@modern/*": ["${configDir}/src/*"] } } }"#,
        )
        .unwrap();
        fs::write(
            exp_pkg.join("legacy.json"),
            r#"{ "compilerOptions": { "paths": { "@legacy/*": ["${configDir}/src/*"] } } }"#,
        )
        .unwrap();
        fs::write(
            exp_pkg.join("published/node.json"),
            r#"{ "compilerOptions": { "paths": { "@preset/*": ["${configDir}/src/*"] } } }"#,
        )
        .unwrap();
        fs::write(
            exp_pkg.join("published/v2/node.json"),
            r#"{ "compilerOptions": { "paths": { "@preset-v2/*": ["${configDir}/src/*"] } } }"#,
        )
        .unwrap();

        for (file, spec, expected_key) in [
            ("tsconfig.ver_ok.json", "exp-edges/ver-ok", "@modern/*"),
            ("tsconfig.ver_hi.json", "exp-edges/ver-hi", "@legacy/*"),
            ("tsconfig.cond_null.json", "exp-edges/cond-null", "@legacy/*"),
            ("tsconfig.preset.json", "exp-edges/presets/node.json", "@preset/*"),
            ("tsconfig.preset_v2.json", "exp-edges/presets/v2/node.json", "@preset-v2/*"),
        ] {
            let ts = app_dir.join(file);
            fs::write(&ts, format!(r#"{{ "extends": "{}" }}"#, spec)).unwrap();
            let proj = TsConfigResolver::new(Some(ts))
                .resolve_project_arc(&app_dir)
                .unwrap();
            assert_eq!(proj.paths[0].0, expected_key, "mismatch for {}", spec);
        }

        let ts_sub_null = app_dir.join("tsconfig.sub_null.json");
        fs::write(&ts_sub_null, r#"{ "extends": "exp-edges/sub-null" }"#).unwrap();
        let proj_sub_null = TsConfigResolver::new(Some(ts_sub_null))
            .resolve_project_arc(&app_dir)
            .unwrap();
        assert!(proj_sub_null.paths.is_empty());

        // 0006: root `exports: null` falls back to `tsconfig` field and subpath files.
        let null_exp_pkg = dir.join("node_modules/null-exp");
        fs::create_dir_all(&null_exp_pkg).unwrap();
        fs::write(
            null_exp_pkg.join("package.json"),
            r#"{ "name": "null-exp", "exports": null, "tsconfig": "./custom.json" }"#,
        )
        .unwrap();
        fs::write(
            null_exp_pkg.join("custom.json"),
            r#"{ "compilerOptions": { "paths": { "@custom/*": ["${configDir}/src/*"] } } }"#,
        )
        .unwrap();
        fs::write(
            null_exp_pkg.join("sub.json"),
            r#"{ "compilerOptions": { "paths": { "@sub/*": ["${configDir}/src/*"] } } }"#,
        )
        .unwrap();

        let ts_ne_bare = app_dir.join("tsconfig.ne_bare.json");
        fs::write(&ts_ne_bare, r#"{ "extends": "null-exp" }"#).unwrap();
        let proj_ne_bare = TsConfigResolver::new(Some(ts_ne_bare))
            .resolve_project_arc(&app_dir)
            .unwrap();
        assert_eq!(proj_ne_bare.paths[0].0, "@custom/*");

        let ts_ne_sub = app_dir.join("tsconfig.ne_sub.json");
        fs::write(&ts_ne_sub, r#"{ "extends": "null-exp/sub" }"#).unwrap();
        let proj_ne_sub = TsConfigResolver::new(Some(ts_ne_sub))
            .resolve_project_arc(&app_dir)
            .unwrap();
        assert_eq!(proj_ne_sub.paths[0].0, "@sub/*");

        // 0007: missing `package.json#tsconfig` falls back to package `tsconfig.json`.
        let fallback_pkg = dir.join("node_modules/missing-ts-field");
        fs::create_dir_all(&fallback_pkg).unwrap();
        fs::write(
            fallback_pkg.join("package.json"),
            r#"{ "name": "missing-ts-field", "tsconfig": "./does-not-exist.json" }"#,
        )
        .unwrap();
        fs::write(
            fallback_pkg.join("tsconfig.json"),
            r#"{ "compilerOptions": { "paths": { "@fb/*": ["${configDir}/src/*"] } } }"#,
        )
        .unwrap();
        let ts_fb = app_dir.join("tsconfig.fb.json");
        fs::write(&ts_fb, r#"{ "extends": "missing-ts-field" }"#).unwrap();
        let proj_fb = TsConfigResolver::new(Some(ts_fb))
            .resolve_project_arc(&app_dir)
            .unwrap();
        assert_eq!(proj_fb.paths[0].0, "@fb/*");

        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_leaf_tsconfig_expands_configdir_against_entry_dir() {
        use std::os::unix::fs::symlink;

        let dir = make_temp_dir("symlink_leaf_tsconfig");
        let configs_dir = dir.join("configs");
        let app1_dir = dir.join("app1");
        let app2_dir = dir.join("app2");
        fs::create_dir_all(&configs_dir).unwrap();
        fs::create_dir_all(app1_dir.join("src")).unwrap();
        fs::create_dir_all(app2_dir.join("src")).unwrap();

        let shared = configs_dir.join("shared.json");
        fs::write(
            &shared,
            r#"{
  "compilerOptions": {
    "paths": {
      "@local/*": ["${configDir}/src/*"]
    }
  }
}"#,
        )
        .unwrap();

        let app1_ts = app1_dir.join("tsconfig.json");
        let app2_ts = app2_dir.join("tsconfig.json");
        symlink("../configs/shared.json", &app1_ts).unwrap();
        symlink("../configs/shared.json", &app2_ts).unwrap();

        let c1 = crate::utils::path::canonicalize_clean(&app1_dir).unwrap();
        let c2 = crate::utils::path::canonicalize_clean(&app2_dir).unwrap();

        // Explicit symlinked tsconfig expands `${configDir}` to app1/ (not configs/)
        let proj1 = TsConfigResolver::new(Some(app1_ts))
            .resolve_project_arc(&app1_dir.join("src"))
            .unwrap();
        assert_eq!(proj1.dir, c1);
        assert_eq!(
            proj1.paths[0].1[0].replace('\\', "/"),
            format!("{}/src/*", c1.to_string_lossy().replace('\\', "/"))
        );

        // Nearest-tsconfig auto-discovery preserves symlinked entry dir too, and two apps
        // sharing the same symlink target do not collide in project_cache.
        let auto_resolver = TsConfigResolver::new(None);
        let auto1 = auto_resolver
            .resolve_project_arc(&app1_dir.join("src"))
            .unwrap();
        let auto2 = auto_resolver
            .resolve_project_arc(&app2_dir.join("src"))
            .unwrap();
        assert_eq!(auto1.dir, c1);
        assert_eq!(auto2.dir, c2);
        assert_eq!(
            auto1.paths[0].1[0].replace('\\', "/"),
            format!("{}/src/*", c1.to_string_lossy().replace('\\', "/"))
        );
        assert_eq!(
            auto2.paths[0].1[0].replace('\\', "/"),
            format!("{}/src/*", c2.to_string_lossy().replace('\\', "/"))
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn shared_source_root_rootdirs_selects_owning_referenced_project_by_scope() {
        let dir = make_temp_dir("shared_rootdirs_scope");
        fs::create_dir_all(dir.join("src/app")).unwrap();
        fs::create_dir_all(dir.join("src/tests")).unwrap();
        fs::create_dir_all(dir.join("gen-app/tests")).unwrap();
        fs::create_dir_all(dir.join("gen-test/tests")).unwrap();

        let root_ts = dir.join("tsconfig.json");
        fs::write(
            &root_ts,
            r#"{
  "files": [],
  "references": [
    { "path": "./tsconfig.app.json" },
    { "path": "./tsconfig.test.json" }
  ]
}"#,
        )
        .unwrap();
        fs::write(
            dir.join("tsconfig.app.json"),
            r#"{
  "include": ["src/app"],
  "compilerOptions": { "rootDirs": ["src", "gen-app"] }
}"#,
        )
        .unwrap();
        fs::write(
            dir.join("tsconfig.test.json"),
            r#"{
  "include": ["src/tests"],
  "compilerOptions": { "rootDirs": ["src", "gen-test"] }
}"#,
        )
        .unwrap();

        let canonical_dir = crate::utils::path::canonicalize_clean(&dir).unwrap();
        let resolver = TsConfigResolver::new(Some(root_ts));
        let proj = resolver
            .resolve_project_arc(&dir.join("src/tests"))
            .expect("merged project");
        assert!(proj.has_file_scoped_root_dirs());

        let test_file = canonical_dir.join("src").join("tests").join("a.ts");
        let test_candidate = canonical_dir.join("src").join("tests").join("fixture");
        let test_alts = proj.root_dir_candidates_for_importer(
            Some(&test_file),
            Some(&canonical_dir.join("src").join("tests")),
            &test_candidate,
            false,
        );
        assert_eq!(
            test_alts,
            vec![canonical_dir
                .join("gen-test")
                .join("tests")
                .join("fixture")
                .to_string_lossy()
                .into_owned()]
        );

        let app_file = canonical_dir.join("src").join("app").join("a.ts");
        let app_candidate = canonical_dir.join("src").join("app").join("fixture");
        let app_alts = proj.root_dir_candidates_for_importer(
            Some(&app_file),
            Some(&canonical_dir.join("src").join("app")),
            &app_candidate,
            false,
        );
        assert_eq!(
            app_alts,
            vec![canonical_dir
                .join("gen-app")
                .join("app")
                .join("fixture")
                .to_string_lossy()
                .into_owned()]
        );

        // Generated file outside `include: ["src/tests"]` still falls back to matching `gen-test`
        let gen_file = canonical_dir.join("gen-test").join("tests").join("fixture.ts");
        let gen_candidate = canonical_dir.join("gen-test").join("tests").join("a");
        let gen_alts = proj.root_dir_candidates_for_importer(
            Some(&gen_file),
            Some(&canonical_dir.join("gen-test").join("tests")),
            &gen_candidate,
            false,
        );
        assert_eq!(
            gen_alts,
            vec![canonical_dir
                .join("src")
                .join("tests")
                .join("a")
                .to_string_lossy()
                .into_owned()]
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn wildcard_directory_include_and_exclude_match_tsc_semantics() {
        let dir = make_temp_dir("wildcard_dir_scope");
        let c = crate::utils::path::canonicalize_clean(&dir).unwrap();

        // 1. `exclude: ["**/tests"]` excludes descendants (`src/tests/a.ts`, `src/pkg/tests/deep/b.ts`)
        //    but does not exclude `src/tests.ts` or `src/app/a.ts`.
        let app_group = RootDirGroup {
            dirs: vec![c.join("src"), c.join("gen-app")],
            project_dir: c.clone(),
            files: None,
            include: Some(vec![c.join("src")]),
            exclude: Some(vec![c.join("**").join("tests")]),
        };
        assert!(app_group.owns_file(&c.join("src").join("app").join("a.ts")));
        assert!(app_group.owns_file(&c.join("src").join("tests.ts")));
        assert!(!app_group.owns_file(&c.join("src").join("tests").join("a.ts")));
        assert!(!app_group.owns_file(&c.join("src").join("tests").join("deep").join("b.ts")));
        assert!(!app_group.owns_file(&c.join("src").join("pkg").join("tests").join("deep").join("c.ts")));
        assert!(!app_group.may_own_dir(&c.join("src").join("tests")));
        assert!(!app_group.may_own_dir(&c.join("src").join("tests").join("deep")));
        assert!(app_group.may_own_dir(&c.join("src").join("app")));

        // 2. `exclude: ["src/*/tests"]` only excludes one-level-nested `tests` dirs, not `src/tests/`
        let mid_excl = RootDirGroup {
            dirs: vec![c.join("src")],
            project_dir: c.clone(),
            files: None,
            include: Some(vec![c.join("src")]),
            exclude: Some(vec![c.join("src").join("*").join("tests")]),
        };
        assert!(mid_excl.owns_file(&c.join("src").join("tests").join("a.ts")));
        assert!(!mid_excl.owns_file(&c.join("src").join("pkg").join("tests").join("a.ts")));
        assert!(!mid_excl.owns_file(&c.join("src").join("pkg").join("tests").join("deep").join("a.ts")));

        // 3. `exclude: ["src/tests/*"]` excludes both direct files and subdirs under `src/tests/`,
        //    whereas `exclude: ["**/tests/*.ts"]` only excludes direct `.ts` files, not `deep/b.ts`.
        let star_excl = RootDirGroup {
            dirs: vec![c.join("src")],
            project_dir: c.clone(),
            files: None,
            include: Some(vec![c.join("src")]),
            exclude: Some(vec![c.join("src").join("tests").join("*")]),
        };
        assert!(!star_excl.owns_file(&c.join("src").join("tests").join("a.ts")));
        assert!(!star_excl.owns_file(&c.join("src").join("tests").join("deep").join("b.ts")));
        assert!(!star_excl.may_own_dir(&c.join("src").join("tests")));

        let ext_excl = RootDirGroup {
            dirs: vec![c.join("src")],
            project_dir: c.clone(),
            files: None,
            include: Some(vec![c.join("src")]),
            exclude: Some(vec![c.join("**").join("tests").join("*.ts")]),
        };
        assert!(!ext_excl.owns_file(&c.join("src").join("tests").join("a.ts")));
        assert!(ext_excl.owns_file(&c.join("src").join("tests").join("deep").join("b.ts")));

        // 4. `include: ["**/tests"]` implicitly includes descendants (matching tsc `isImplicitGlob`),
        //    while `include: ["src/*"]` only matches direct children of `src/`.
        let inc_tests = RootDirGroup {
            dirs: vec![c.join("src")],
            project_dir: c.clone(),
            files: None,
            include: Some(vec![c.join("**").join("tests")]),
            exclude: None,
        };
        assert!(inc_tests.owns_file(&c.join("src").join("tests").join("a.ts")));
        assert!(inc_tests.owns_file(&c.join("src").join("pkg").join("tests").join("deep").join("b.ts")));
        assert!(!inc_tests.owns_file(&c.join("src").join("tests.ts")));
        assert!(!inc_tests.owns_file(&c.join("src").join("app").join("a.ts")));
        assert!(inc_tests.may_own_dir(&c.join("src").join("tests").join("deep")));
        assert!(!inc_tests.may_own_dir(&c.join("src").join("app")));

        let inc_star = RootDirGroup {
            dirs: vec![c.join("src")],
            project_dir: c.clone(),
            files: None,
            include: Some(vec![c.join("src").join("*")]),
            exclude: None,
        };
        assert!(inc_star.owns_file(&c.join("src").join("a.ts")));
        assert!(!inc_star.owns_file(&c.join("src").join("sub").join("b.ts")));

        // 5. Explicit `files` overrides `exclude` (matching TypeScript)
        let explicit_files = RootDirGroup {
            dirs: vec![c.join("src")],
            project_dir: c.clone(),
            files: Some(vec![c.join("src").join("tests").join("keep.ts")]),
            include: Some(vec![c.join("src")]),
            exclude: Some(vec![c.join("**").join("tests")]),
        };
        assert!(explicit_files.owns_file(&c.join("src").join("tests").join("keep.ts")));
        assert!(!explicit_files.owns_file(&c.join("src").join("tests").join("drop.ts")));

        // 6. Dot-prefixed hidden directories/files and common package folders match TypeScript's
        //    `filesMatcher` vs `excludeMatcher` rules:
        //    - Implicit/explicit `include` wildcards (`**/tests`, `src`, `src/**/*`, `src/*`, default)
        //      do NOT enter dot-prefixed dirs or match dot-prefixed files or `node_modules`.
        assert!(!inc_tests.owns_file(&c.join("src").join("tests").join(".fixtures").join("a.ts")));
        assert!(!inc_tests.owns_file(&c.join("src").join("tests").join(".hidden.ts")));
        assert!(!inc_tests.owns_file(
            &c.join("src")
                .join("tests")
                .join("node_modules")
                .join("pkg")
                .join("d.ts")
        ));
        assert!(!inc_tests.may_own_dir(&c.join("src").join("tests").join(".fixtures")));
        assert!(!inc_tests.may_own_dir(&c.join("src").join("tests").join("node_modules")));

        let inc_src = RootDirGroup {
            dirs: vec![c.join("src")],
            project_dir: c.clone(),
            files: None,
            include: Some(vec![c.join("src")]),
            exclude: None,
        };
        assert!(inc_src.owns_file(&c.join("src").join("a.ts")));
        assert!(!inc_src.owns_file(&c.join("src").join(".hidden.ts")));
        assert!(!inc_src.owns_file(&c.join("src").join(".fixtures").join("a.ts")));
        assert!(!inc_src.may_own_dir(&c.join("src").join(".fixtures")));

        let default_scope = RootDirGroup {
            dirs: vec![c.join("src")],
            project_dir: c.clone(),
            files: None,
            include: None,
            exclude: None,
        };
        assert!(default_scope.owns_file(&c.join("src").join("a.ts")));
        assert!(!default_scope.owns_file(&c.join(".hidden").join("a.ts")));
        assert!(!default_scope.owns_file(&c.join("src").join("tests").join(".fixtures").join("a.ts")));
        assert!(!default_scope.may_own_dir(&c.join("src").join("tests").join(".fixtures")));

        //    - Explicit dot-prefixed segments (`src/tests/.fixtures/**/*.ts`, `src/.*`, `src/tests/.*/**/*.ts`)
        //      ARE matched, while nested dot-dirs matched by `**` (`.deep`) are still skipped.
        let explicit_hidden = RootDirGroup {
            dirs: vec![c.join("src")],
            project_dir: c.clone(),
            files: None,
            include: Some(vec![c
                .join("src")
                .join("tests")
                .join(".fixtures")
                .join("**")
                .join("*.ts")]),
            exclude: None,
        };
        assert!(explicit_hidden.owns_file(&c.join("src").join("tests").join(".fixtures").join("a.ts")));
        assert!(explicit_hidden.owns_file(
            &c.join("src")
                .join("tests")
                .join(".fixtures")
                .join("sub")
                .join("b.ts")
        ));
        assert!(!explicit_hidden.owns_file(
            &c.join("src")
                .join("tests")
                .join(".fixtures")
                .join(".deep")
                .join("c.ts")
        ));
        assert!(explicit_hidden.may_own_dir(&c.join("src").join("tests").join(".fixtures")));
        assert!(explicit_hidden.may_own_dir(
            &c.join("src")
                .join("tests")
                .join(".fixtures")
                .join("sub")
        ));
        assert!(!explicit_hidden.may_own_dir(
            &c.join("src")
                .join("tests")
                .join(".fixtures")
                .join(".deep")
        ));

        //    - `include: ["src/tests/.fixtures"]` (contains `.`, not `isImplicitGlob`) does NOT expand to `**/*`.
        let literal_dot_dir = RootDirGroup {
            dirs: vec![c.join("src")],
            project_dir: c.clone(),
            files: None,
            include: Some(vec![c.join("src").join("tests").join(".fixtures")]),
            exclude: None,
        };
        assert!(!literal_dot_dir.owns_file(&c.join("src").join("tests").join(".fixtures").join("a.ts")));
        assert!(!literal_dot_dir.may_own_dir(&c.join("src").join("tests").join(".fixtures")));

        //    - Leading `?` or `*` cannot match leading `.`, whereas leading `.` (`.*`) can.
        let dot_star = RootDirGroup {
            dirs: vec![c.join("src")],
            project_dir: c.clone(),
            files: None,
            include: Some(vec![c.join("src").join(".*")]),
            exclude: None,
        };
        assert!(dot_star.owns_file(&c.join("src").join(".hidden.ts")));
        assert!(!inc_star.owns_file(&c.join("src").join(".hidden.ts")));

        let q_dot = RootDirGroup {
            dirs: vec![c.join("src")],
            project_dir: c.clone(),
            files: None,
            include: Some(vec![c
                .join("src")
                .join("tests")
                .join("?.fixtures")
                .join("*.ts")]),
            exclude: None,
        };
        assert!(!q_dot.owns_file(&c.join("src").join("tests").join(".fixtures").join("a.ts")));

        //    - `exclude` uses `excludeMatcher` and DOES match dot-prefixed entries (`**/.fixtures`, `src/tests/*`, `**/tests`).
        let excl_hidden = RootDirGroup {
            dirs: vec![c.join("src")],
            project_dir: c.clone(),
            files: None,
            include: Some(vec![c
                .join("src")
                .join("tests")
                .join(".fixtures")
                .join("**")
                .join("*.ts")]),
            exclude: Some(vec![c.join("**").join(".fixtures")]),
        };
        assert!(!excl_hidden.owns_file(&c.join("src").join("tests").join(".fixtures").join("a.ts")));
        assert!(!excl_hidden.may_own_dir(&c.join("src").join("tests").join(".fixtures")));

        let excl_star_hidden = RootDirGroup {
            dirs: vec![c.join("src")],
            project_dir: c.clone(),
            files: None,
            include: Some(vec![c
                .join("src")
                .join("tests")
                .join(".fixtures")
                .join("**")
                .join("*.ts")]),
            exclude: Some(vec![c.join("src").join("tests").join("*")]),
        };
        assert!(!excl_star_hidden.owns_file(&c.join("src").join("tests").join(".fixtures").join("a.ts")));
        assert!(!excl_star_hidden.may_own_dir(&c.join("src").join("tests").join(".fixtures")));

        //    - Leading `*` compiles to `(?:[^./][^/]*)?` in TypeScript, so it can match empty
        //      before a literal dot suffix (e.g. `*.config.ts` matches `.config.ts` but not
        //      `.foo.config.ts`; `*.ts` matches `.ts` but not `.hidden.ts`; `**.config.ts` and
        //      `*.*` match dot-prefixed entries via the second wildcard; `?.config.ts`, `?*`, and
        //      bare `*` reject dot-prefixed entries).
        let star_config = RootDirGroup {
            dirs: vec![c.join("src")],
            project_dir: c.clone(),
            files: None,
            include: Some(vec![c.join("src").join("*.config.ts")]),
            exclude: None,
        };
        assert!(star_config.owns_file(&c.join("src").join(".config.ts")));
        assert!(star_config.owns_file(&c.join("src").join("a.config.ts")));
        assert!(!star_config.owns_file(&c.join("src").join(".foo.config.ts")));

        let double_star_config = RootDirGroup {
            dirs: vec![c.join("src")],
            project_dir: c.clone(),
            files: None,
            include: Some(vec![c.join("src").join("**.config.ts")]),
            exclude: None,
        };
        assert!(double_star_config.owns_file(&c.join("src").join(".config.ts")));
        assert!(double_star_config.owns_file(&c.join("src").join(".foo.config.ts")));
        assert!(double_star_config.owns_file(&c.join("src").join("a.config.ts")));

        let star_q_config = RootDirGroup {
            dirs: vec![c.join("src")],
            project_dir: c.clone(),
            files: None,
            include: Some(vec![c.join("src").join("*?.config.ts")]),
            exclude: None,
        };
        assert!(!star_q_config.owns_file(&c.join("src").join(".config.ts")));
        assert!(!star_q_config.owns_file(&c.join("src").join(".foo.config.ts")));
        assert!(star_q_config.owns_file(&c.join("src").join("..config.ts")));
        assert!(star_q_config.owns_file(&c.join("src").join("a.config.ts")));

        let star_dot_star = RootDirGroup {
            dirs: vec![c.join("src")],
            project_dir: c.clone(),
            files: None,
            include: Some(vec![c.join("src").join("*.*")]),
            exclude: None,
        };
        assert!(star_dot_star.owns_file(&c.join("src").join(".config.ts")));
        assert!(star_dot_star.owns_file(&c.join("src").join(".foo.ts")));
        assert!(star_dot_star.owns_file(&c.join("src").join("a.ts")));

        let star_ts = RootDirGroup {
            dirs: vec![c.join("src")],
            project_dir: c.clone(),
            files: None,
            include: Some(vec![c.join("src").join("*.ts")]),
            exclude: None,
        };
        assert!(star_ts.owns_file(&c.join("src").join(".ts")));
        assert!(!star_ts.owns_file(&c.join("src").join(".hidden.ts")));
        assert!(star_ts.owns_file(&c.join("src").join("a.ts")));

        let q_config = RootDirGroup {
            dirs: vec![c.join("src")],
            project_dir: c.clone(),
            files: None,
            include: Some(vec![c.join("src").join("?.config.ts")]),
            exclude: None,
        };
        assert!(!q_config.owns_file(&c.join("src").join(".config.ts")));
        assert!(q_config.owns_file(&c.join("src").join("a.config.ts")));

        let q_star = RootDirGroup {
            dirs: vec![c.join("src")],
            project_dir: c.clone(),
            files: None,
            include: Some(vec![c.join("src").join("?*")]),
            exclude: None,
        };
        assert!(!q_star.owns_file(&c.join("src").join(".foo")));
        assert!(q_star.owns_file(&c.join("src").join("a.ts")));
        assert!(!inc_star.owns_file(&c.join("src").join(".config.ts")));
        assert!(!inc_star.owns_file(&c.join("src").join(".ts")));

        let trailing_double_star = RootDirGroup {
            dirs: vec![c.join("src")],
            project_dir: c.clone(),
            files: None,
            include: Some(vec![c.join("src").join("**")]),
            exclude: None,
        };
        assert!(!trailing_double_star.owns_file(&c.join("src").join(".config.ts")));
        assert!(!trailing_double_star.owns_file(&c.join("src").join("a.ts")));

        //    - Explicitly named `node_modules` segment in `include` IS matched (matching tsc).
        let explicit_nm = RootDirGroup {
            dirs: vec![c.join("src")],
            project_dir: c.clone(),
            files: None,
            include: Some(vec![c.join("src").join("tests").join("node_modules")]),
            exclude: None,
        };
        assert!(explicit_nm.owns_file(
            &c.join("src")
                .join("tests")
                .join("node_modules")
                .join("pkg")
                .join("d.ts")
        ));

        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn package_extends_symlink_resolves_relative_extends_from_real_target_dir() {
        use std::os::unix::fs::symlink;

        let dir = make_temp_dir("pkg_extends_symlink_real");
        let shared = dir.join("shared");
        let links = dir.join("links");
        let pkg = dir.join("app/node_modules/cfg");
        let app = dir.join("app");
        fs::create_dir_all(&shared).unwrap();
        fs::create_dir_all(&links).unwrap();
        fs::create_dir_all(&pkg).unwrap();
        fs::create_dir_all(app.join("src")).unwrap();

        fs::write(
            shared.join("base.json"),
            r#"{ "compilerOptions": { "paths": { "@from-real/*": ["${configDir}/src/*"] } } }"#,
        )
        .unwrap();
        fs::write(
            links.join("base.json"),
            r#"{ "compilerOptions": { "paths": { "@from-link/*": ["${configDir}/src/*"] } } }"#,
        )
        .unwrap();
        fs::write(shared.join("preset.json"), r#"{ "extends": "./base.json" }"#).unwrap();
        fs::write(
            pkg.join("package.json"),
            r#"{ "name": "cfg", "exports": { ".": "./preset.json" } }"#,
        )
        .unwrap();
        symlink(shared.join("preset.json"), pkg.join("preset.json")).unwrap();
        symlink(shared.join("preset.json"), links.join("preset.json")).unwrap();

        // Package extends follows symlink to real file (`shared/preset.json`), loading `shared/base.json`.
        let ts_pkg = app.join("tsconfig.pkg.json");
        fs::write(&ts_pkg, r#"{ "extends": "cfg" }"#).unwrap();
        let proj_pkg = TsConfigResolver::new(Some(ts_pkg))
            .resolve_project_arc(&app)
            .unwrap();
        assert_eq!(proj_pkg.paths.len(), 1);
        assert_eq!(proj_pkg.paths[0].0, "@from-real/*");
        assert!(proj_pkg.paths[0].1[0]
            .replace('\\', "/")
            .ends_with("/app/src/*"));

        // Relative extends preserves symlink entry dir (`links/preset.json`), loading `links/base.json`.
        let ts_rel = app.join("tsconfig.rel.json");
        fs::write(&ts_rel, r#"{ "extends": "../links/preset.json" }"#).unwrap();
        let proj_rel = TsConfigResolver::new(Some(ts_rel))
            .resolve_project_arc(&app)
            .unwrap();
        assert_eq!(proj_rel.paths.len(), 1);
        assert_eq!(proj_rel.paths[0].0, "@from-link/*");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn package_exports_wildcard_beats_dir_prefix_regardless_of_order() {
        let dir = make_temp_dir("pkg_exports_pattern_order");
        let app = dir.join("app");
        fs::create_dir_all(&app).unwrap();

        // Test both declaration orders: dir-first and wildcard-first
        for (pkg_name, exports_json) in [
            (
                "cfg-dir-first",
                r#"{
  "./presets/": "./legacy/",
  "./presets/*": "./modern/*"
}"#,
            ),
            (
                "cfg-wild-first",
                r#"{
  "./presets/*": "./modern/*",
  "./presets/": "./legacy/"
}"#,
            ),
            (
                "cfg-tie-baselen",
                r#"{
  "./presets/": "./legacy/",
  "./preset/*": "./modern/*"
}"#,
            ),
            (
                "cfg-trailer-wins",
                r#"{
  "./presets/*": "./legacy/*",
  "./presets/*.json": "./modern/*.json"
}"#,
            ),
        ] {
            let pkg = dir.join("node_modules").join(pkg_name);
            fs::create_dir_all(pkg.join("legacy")).unwrap();
            fs::create_dir_all(pkg.join("modern")).unwrap();
            fs::write(
                pkg.join("package.json"),
                format!(r#"{{ "name": "{}", "exports": {} }}"#, pkg_name, exports_json),
            )
            .unwrap();
            fs::write(
                pkg.join("legacy/node.json"),
                r#"{ "compilerOptions": { "paths": { "@legacy/*": ["${configDir}/src/*"] } } }"#,
            )
            .unwrap();
            fs::write(
                pkg.join("modern/node.json"),
                r#"{ "compilerOptions": { "paths": { "@modern/*": ["${configDir}/src/*"] } } }"#,
            )
            .unwrap();

            let spec = format!("{}/presets/node.json", pkg_name);
            let ts = app.join(format!("tsconfig.{}.json", pkg_name));
            fs::write(&ts, format!(r#"{{ "extends": "{}" }}"#, spec)).unwrap();
            let proj = TsConfigResolver::new(Some(ts))
                .resolve_project_arc(&app)
                .unwrap();
            if pkg_name == "cfg-tie-baselen" {
                // `./preset/*` does not match `./presets/node.json` (`./preset/` prefix mismatch),
                // so `./presets/` is the only matching key.
                assert_eq!(proj.paths[0].0, "@legacy/*");
            } else {
                assert_eq!(
                    proj.paths[0].0, "@modern/*",
                    "expected wildcard/trailer preset to win for {}",
                    pkg_name
                );
            }
        }

        // Exact equal base_len where BOTH match: `./presets/` (base_len 10) vs `./preset*` (star at 8 -> base_len 9),
        // and `./ab/` (base_len 5, non-wildcard) vs `./ab*` (star at 4 -> base_len 5, wildcard)!
        let pkg_eq = dir.join("node_modules/cfg-eq-base");
        fs::create_dir_all(pkg_eq.join("legacy")).unwrap();
        fs::create_dir_all(pkg_eq.join("modern")).unwrap();
        fs::write(
            pkg_eq.join("package.json"),
            r#"{
  "name": "cfg-eq-base",
  "exports": {
    "./ab/": "./legacy/",
    "./ab*": "./modern*"
  }
}"#,
        )
        .unwrap();
        fs::write(
            pkg_eq.join("legacy/node.json"),
            r#"{ "compilerOptions": { "paths": { "@legacy/*": ["${configDir}/src/*"] } } }"#,
        )
        .unwrap();
        fs::write(
            pkg_eq.join("modern/node.json"),
            r#"{ "compilerOptions": { "paths": { "@modern/*": ["${configDir}/src/*"] } } }"#,
        )
        .unwrap();
        let ts_eq = app.join("tsconfig.eq.json");
        fs::write(&ts_eq, r#"{ "extends": "cfg-eq-base/ab/node.json" }"#).unwrap();
        let proj_eq = TsConfigResolver::new(Some(ts_eq))
            .resolve_project_arc(&app)
            .unwrap();
        assert_eq!(
            proj_eq.paths[0].0, "@modern/*",
            "wildcard `./ab*` must beat dir prefix `./ab/` on equal base_len"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn package_exports_types_version_uses_project_typescript_and_explicit_override() {
        let dir = make_temp_dir("pkg_exports_ts_version");
        let shared_pkg = dir.join("node_modules/cfg");
        fs::create_dir_all(&shared_pkg).unwrap();
        fs::write(
            shared_pkg.join("package.json"),
            r#"{
  "name": "cfg",
  "exports": {
    ".": {
      "types@>=5.9.2": "./modern.json",
      "default": "./legacy.json"
    }
  }
}"#,
        )
        .unwrap();
        fs::write(
            shared_pkg.join("modern.json"),
            r#"{ "compilerOptions": { "paths": { "@modern/*": ["${configDir}/src/*"] } } }"#,
        )
        .unwrap();
        fs::write(
            shared_pkg.join("legacy.json"),
            r#"{ "compilerOptions": { "paths": { "@legacy/*": ["${configDir}/src/*"] } } }"#,
        )
        .unwrap();

        // Shared intermediate base config extended by two sibling monorepo projects with different TS versions
        let shared_base = dir.join("shared/base.json");
        fs::create_dir_all(dir.join("shared")).unwrap();
        fs::write(&shared_base, r#"{ "extends": "cfg" }"#).unwrap();

        let app_modern = dir.join("packages/modern");
        let app_legacy = dir.join("packages/legacy");
        fs::create_dir_all(app_modern.join("node_modules/typescript")).unwrap();
        fs::create_dir_all(app_legacy.join("node_modules/typescript")).unwrap();
        fs::write(
            app_modern.join("node_modules/typescript/package.json"),
            r#"{ "name": "typescript", "version": "5.9.3" }"#,
        )
        .unwrap();
        fs::write(
            app_legacy.join("node_modules/typescript/package.json"),
            r#"{ "name": "typescript", "version": "5.9.0" }"#,
        )
        .unwrap();
        fs::write(
            app_modern.join("tsconfig.json"),
            r#"{ "extends": "../../shared/base.json" }"#,
        )
        .unwrap();
        fs::write(
            app_legacy.join("tsconfig.json"),
            r#"{ "extends": "../../shared/base.json" }"#,
        )
        .unwrap();

        // Monorepo solution referencing both projects must not cross-contaminate parsed_cache
        let root_ts = dir.join("tsconfig.json");
        fs::write(
            &root_ts,
            r#"{
  "files": [],
  "references": [
    { "path": "./packages/modern" },
    { "path": "./packages/legacy" }
  ]
}"#,
        )
        .unwrap();
        let mono_resolver = TsConfigResolver::new(Some(root_ts));
        let proj_modern = mono_resolver.resolve_project_arc(&app_modern).unwrap();
        let proj_legacy = mono_resolver.resolve_project_arc(&app_legacy).unwrap();
        assert_eq!(proj_modern.paths[0].0, "@modern/*");
        assert_eq!(proj_legacy.paths[0].0, "@legacy/*");

        // Explicit version override selects different presets on the exact same tsconfig without installed typescript
        let standalone = dir.join("standalone");
        fs::create_dir_all(&standalone).unwrap();
        let standalone_ts = standalone.join("tsconfig.json");
        fs::write(&standalone_ts, r#"{ "extends": "cfg" }"#).unwrap();

        let proj_default = TsConfigResolver::new(Some(standalone_ts.clone()))
            .resolve_project_arc(&standalone)
            .unwrap();
        assert_eq!(proj_default.paths[0].0, "@legacy/*");

        let proj_v593 = TsConfigResolver::new(Some(standalone_ts.clone()))
            .with_ts_version((5, 9, 3))
            .resolve_project_arc(&standalone)
            .unwrap();
        assert_eq!(proj_v593.paths[0].0, "@modern/*");

        let proj_v580 = TsConfigResolver::new(Some(standalone_ts))
            .with_ts_version((5, 8, 0))
            .resolve_project_arc(&standalone)
            .unwrap();
        assert_eq!(proj_v580.paths[0].0, "@legacy/*");

        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn absolute_tsconfig_with_symlink_and_dotdot_loads_os_target() {
        use std::os::unix::fs::symlink;

        let dir = make_temp_dir("abs_tsconfig_symlink_dotdot");
        let r1_app = dir.join("releases/r1/app");
        let workspace = dir.join("workspace");
        fs::create_dir_all(&r1_app).unwrap();
        fs::create_dir_all(&workspace).unwrap();

        fs::write(
            dir.join("releases/r1/tsconfig.json"),
            r#"{ "compilerOptions": { "paths": { "@r1/*": ["./src/*"] } } }"#,
        )
        .unwrap();
        fs::write(
            workspace.join("tsconfig.json"),
            r#"{ "compilerOptions": { "paths": { "@ws/*": ["./src/*"] } } }"#,
        )
        .unwrap();
        symlink(&r1_app, workspace.join("current")).unwrap();

        let raw = PathBuf::from(format!(
            "{}/current/../tsconfig.json",
            workspace.to_string_lossy()
        ));
        let proj = TsConfigResolver::new(Some(raw))
            .resolve_project_arc(&dir.join("releases/r1"))
            .unwrap();
        assert_eq!(proj.paths[0].0, "@r1/*");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_tsconfig_doc_returns_typed_io_and_parse_errors_and_preserves_jsonc() {
        let dir = make_temp_dir("read_tsconfig_doc_typed_errors");

        // 1. Missing file -> Io error with path
        let missing = dir.join("missing.json");
        let io_err = read_tsconfig_doc(&missing).err().unwrap();
        assert_eq!(io_err.path, missing);
        assert!(matches!(io_err.kind, TsConfigErrorKind::Io(_)));
        assert!(io_err.to_string().contains("missing.json"));

        // 2. Valid JSONC with comments and trailing commas -> Ok
        let valid_jsonc = dir.join("tsconfig.valid.json");
        fs::write(
            &valid_jsonc,
            r#"{
  // line comment
  "compilerOptions": {
    /* block comment */
    "paths": {
      "@app/*": ["./src/*",],
    },
  },
}"#,
        )
        .unwrap();
        let doc = read_tsconfig_doc(&valid_jsonc).expect("valid JSONC should parse");
        assert!(matches!(doc.compiler_options.paths, InheritedOption::Set(_)));

        // 3. Invalid JSONC -> Parse error with exact line and column
        let broken = dir.join("tsconfig.broken.json");
        fs::write(
            &broken,
            "{\n  // comment\n  \"compilerOptions\": {\n    \"paths\": { broken }\n  }\n}\n",
        )
        .unwrap();
        let parse_err = read_tsconfig_doc(&broken).err().unwrap();
        assert_eq!(parse_err.path, broken);
        match parse_err.kind {
            TsConfigErrorKind::Parse {
                ref message,
                line,
                column,
            } => {
                assert_eq!(line, 4, "unexpected error line: {}", message);
                assert!(column > 0, "expected positive column: {}", message);
                assert!(message.contains("line 4"), "message: {}", message);
            }
            other => panic!("expected Parse error, got {:?}", other),
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn explicit_tsconfig_fails_fast_while_auto_extends_and_references_deduplicate_diagnostics() {
        let dir = make_temp_dir("tsconfig_fail_fast_and_diagnostics");
        let broken_explicit = dir.join("tsconfig.bad.json");
        fs::write(&broken_explicit, "{\n  \"compilerOptions\": {\n    \"paths\": [\n  }\n}\n")
            .unwrap();

        let fs_cache = Arc::new(FsCache::new());
        let err = TsConfigResolver::try_with_fs_cache_and_cwd(
            Some(broken_explicit.clone()),
            true,
            Arc::clone(&fs_cache),
            Some(dir.clone()),
        )
        .unwrap_err();
        assert!(err.to_string().contains("tsconfig.bad.json"));
        assert!(matches!(err.kind, TsConfigErrorKind::Parse { .. }));

        // Valid explicit root with broken extends and broken references: succeeds and records deduplicated diagnostics
        let broken_base = dir.join("tsconfig.base.json");
        fs::write(&broken_base, "{ invalid_base }").unwrap();
        let ref_dir = dir.join("packages/broken-ref");
        fs::create_dir_all(&ref_dir).unwrap();
        let broken_ref = ref_dir.join("tsconfig.json");
        fs::write(&broken_ref, "{\n  \"compilerOptions\": {\n    \"baseUrl\": ,\n  }\n}\n")
            .unwrap();
        let root_ts = dir.join("tsconfig.root.json");
        fs::write(
            &root_ts,
            r#"{
  "extends": "./tsconfig.base.json",
  "references": [
    { "path": "./packages/broken-ref" },
    { "path": "./packages/broken-ref/tsconfig.json" }
  ]
}"#,
        )
        .unwrap();

        let resolver = TsConfigResolver::try_with_fs_cache_and_cwd(
            Some(root_ts),
            true,
            Arc::new(FsCache::new()),
            Some(dir.clone()),
        )
        .expect("broken extends/references should not abort valid explicit root");
        let diags = resolver.diagnostics();
        assert_eq!(diags.len(), 2, "expected 2 deduplicated diagnostics: {:?}", diags);

        // Concurrent auto-discovery of the same broken nearest tsconfig produces exactly 1 diagnostic
        let pkg_a = dir.join("packages/concurrent-bad/src/a");
        let pkg_b = dir.join("packages/concurrent-bad/src/b");
        fs::create_dir_all(&pkg_a).unwrap();
        fs::create_dir_all(&pkg_b).unwrap();
        fs::write(
            dir.join("packages/concurrent-bad/tsconfig.json"),
            "{\n  \"compilerOptions\": { bad }\n}\n",
        )
        .unwrap();

        let auto_resolver = Arc::new(
            TsConfigResolver::try_with_fs_cache_and_cwd(
                None,
                false,
                Arc::new(FsCache::new()),
                Some(dir.clone()),
            )
            .unwrap(),
        );
        std::thread::scope(|s| {
            for i in 0..8 {
                let r = Arc::clone(&auto_resolver);
                let target = if i % 2 == 0 { pkg_a.clone() } else { pkg_b.clone() };
                s.spawn(move || {
                    assert!(r.resolve_project_arc(&target).is_none());
                });
            }
        });
        let auto_diags = auto_resolver.diagnostics();
        assert_eq!(
            auto_diags.len(),
            1,
            "concurrent discovery should deduplicate to 1 diagnostic: {:?}",
            auto_diags
        );

        let _ = fs::remove_dir_all(&dir);
    }
}

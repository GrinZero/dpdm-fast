use crate::utils::alias::{CompiledAliasPattern, CompiledAliasTarget};
use crate::utils::fs_cache::{DirEntries, FsCache};
use crate::utils::json::strip_jsonc_comments;
use crate::utils::path::{fast_join_path, join_paths};
use dashmap::DashMap;
use rustc_hash::{FxBuildHasher, FxHashMap};
use serde_json::Value;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Clone)]
pub struct TsConfigProject {
    pub dir: PathBuf,
    pub base_url: Option<PathBuf>,
    pub base_url_dir: Option<Arc<DirEntries>>,
    pub paths: Vec<(String, Vec<String>)>,
    pub compiled_paths: Vec<(CompiledAliasPattern, Vec<CompiledAliasTarget>)>,
    pub alias_root_path: PathBuf,
    pub has_dot_alias: bool,
    pub has_wildcard_start_alias: bool,
    pub alias_first_byte_mask: [bool; 128],
}

impl std::fmt::Debug for TsConfigProject {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TsConfigProject")
            .field("dir", &self.dir)
            .field("base_url", &self.base_url)
            .field("paths", &self.paths)
            .finish()
    }
}

impl TsConfigProject {
    fn from_raw(
        dir: PathBuf,
        base_url: Option<PathBuf>,
        paths: Vec<(String, Vec<String>)>,
        fs_cache: Option<&FsCache>,
    ) -> Self {
        let alias_root_path = base_url.clone().unwrap_or_else(|| dir.clone());
        let base_url_dir = base_url
            .as_ref()
            .and_then(|bu| fs_cache.and_then(|fc| fc.get_dir(bu)));
        let mut compiled_paths = Vec::with_capacity(paths.len());
        let mut has_dot_alias = false;
        let mut has_wildcard_start_alias = false;
        let mut alias_first_byte_mask = [false; 128];

        for (pattern, targets) in &paths {
            let compiled_pat = CompiledAliasPattern::compile(pattern);
            if compiled_pat.can_match_dot_relative() {
                has_dot_alias = true;
            }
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

        // Sort compiled_paths to match TypeScript's `matchPatternOrExact` precedence:
        // 1. Exact matches (no `*`) always take priority over wildcard patterns
        // 2. Wildcard patterns sorted by longest static prefix descending, then longest suffix descending
        // 3. Multi-wildcard regex patterns last
        compiled_paths.sort_by_key(|(pat, _)| match pat {
            CompiledAliasPattern::Exact(_) => {
                (0u8, std::cmp::Reverse(0usize), std::cmp::Reverse(0usize))
            }
            CompiledAliasPattern::PrefixSuffix { prefix, suffix } => (
                1u8,
                std::cmp::Reverse(prefix.len()),
                std::cmp::Reverse(suffix.len()),
            ),
            CompiledAliasPattern::MultiWildcard(_) => {
                (2u8, std::cmp::Reverse(0usize), std::cmp::Reverse(0usize))
            }
        });

        Self {
            dir,
            base_url,
            base_url_dir,
            paths,
            compiled_paths,
            alias_root_path,
            has_dot_alias,
            has_wildcard_start_alias,
            alias_first_byte_mask,
        }
    }

    #[inline]
    pub fn alias_root(&self) -> &Path {
        &self.alias_root_path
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

pub struct TsConfigResolver {
    explicit_tsconfig: Option<PathBuf>,
    fs_cache: Arc<FsCache>,
    project_cache: DashMap<PathBuf, Arc<Vec<Arc<TsConfigProject>>>, FxBuildHasher>,
    nearest_cache: DashMap<PathBuf, Option<PathBuf>, FxBuildHasher>,
    context_project_cache: DashMap<PathBuf, Option<Arc<TsConfigProject>>, FxBuildHasher>,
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
            .finish()
    }
}

impl TsConfigResolver {
    pub fn new(explicit_tsconfig: Option<PathBuf>) -> Self {
        Self::with_fs_cache(explicit_tsconfig, Arc::new(FsCache::new()))
    }

    pub fn with_fs_cache(explicit_tsconfig: Option<PathBuf>, fs_cache: Arc<FsCache>) -> Self {
        let canonical_explicit = explicit_tsconfig.map(|p| fs_cache.canonicalize(&p));
        let resolver = Self {
            explicit_tsconfig: canonical_explicit.clone(),
            fs_cache,
            project_cache: DashMap::with_hasher(FxBuildHasher),
            nearest_cache: DashMap::with_hasher(FxBuildHasher),
            context_project_cache: DashMap::with_capacity_and_hasher(64, FxBuildHasher),
        };
        if let Some(ref ts_path) = canonical_explicit {
            let _ = resolver.get_or_load_projects(ts_path);
        }
        resolver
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
                    for proj in &matching {
                        if std::ptr::eq(Arc::as_ptr(proj), Arc::as_ptr(anchor)) {
                            continue;
                        }
                        if proj.alias_root_path != anchor.alias_root_path {
                            continue;
                        }
                        for (k, v) in &proj.paths {
                            if !merged_paths.iter().any(|(ek, _)| ek == k) {
                                merged_paths.push((k.clone(), v.clone()));
                            }
                        }
                    }
                    if merged_paths.len() == anchor.paths.len() {
                        Arc::clone(anchor)
                    } else {
                        Arc::new(TsConfigProject::from_raw(
                            anchor.dir.clone(),
                            anchor.base_url.clone(),
                            merged_paths,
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
                        .check_file_in_dir(&current, &entries, "tsconfig.json", true)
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
        if let Some(entry) = self.project_cache.get(canonical_tsconfig) {
            return Arc::clone(entry.value());
        }
        let loaded = Arc::new(
            load_tsconfig_projects_with_cache(canonical_tsconfig, Some(&self.fs_cache))
                .into_iter()
                .map(Arc::new)
                .collect(),
        );
        self.project_cache
            .insert(canonical_tsconfig.to_path_buf(), Arc::clone(&loaded));
        loaded
    }
}

fn read_tsconfig_json(tsconfig_path: &Path) -> Option<Value> {
    let content = fs::read_to_string(tsconfig_path).ok()?;
    // Fast path: standard valid JSON without comments/trailing commas
    if let Ok(val) = serde_json::from_str::<Value>(&content) {
        return Some(val);
    }
    let cleaned = strip_jsonc_comments(&content, true);
    serde_json::from_str::<Value>(&cleaned).ok()
}

fn resolve_extends_path(
    base_dir: &Path,
    extends_str: &str,
    fs_cache: Option<&FsCache>,
) -> Option<PathBuf> {
    if extends_str.starts_with('.') || Path::new(extends_str).is_absolute() {
        let candidate = fast_join_path(base_dir, extends_str);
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
    }
    None
}

#[derive(Clone)]
struct RawParsedProject {
    dir: PathBuf,
    base_url: Option<PathBuf>,
    paths: Vec<(String, Vec<String>)>,
}

fn parse_single_project_cached(
    tsconfig_path: &Path,
    visited_extends: &mut HashSet<PathBuf>,
    json_cache: &mut FxHashMap<PathBuf, Option<Value>>,
    parsed_cache: &mut FxHashMap<PathBuf, Option<RawParsedProject>>,
    fs_cache: Option<&FsCache>,
) -> Option<RawParsedProject> {
    let full_path = match fs_cache {
        Some(fc) => fc.canonicalize(tsconfig_path),
        None => crate::utils::path::canonicalize_clean(tsconfig_path)
            .unwrap_or_else(|_| join_paths(&[tsconfig_path])),
    };

    if let Some(cached) = parsed_cache.get(&full_path) {
        return cached.clone();
    }

    if !visited_extends.insert(full_path.clone()) {
        return None;
    }

    let json = json_cache
        .entry(full_path.clone())
        .or_insert_with(|| read_tsconfig_json(&full_path))
        .clone()?;
    let dir = full_path.parent()?.to_path_buf();

    let mut base_url: Option<PathBuf> = None;
    let mut paths_map: Vec<(String, Vec<String>)> = Vec::new();

    if let Some(ext_val) = json.get("extends") {
        let mut parent_specs: Vec<&str> = Vec::new();
        if let Some(s) = ext_val.as_str() {
            parent_specs.push(s);
        } else if let Some(arr) = ext_val.as_array() {
            for item in arr {
                if let Some(s) = item.as_str() {
                    parent_specs.push(s);
                }
            }
        }
        for spec in parent_specs {
            if let Some(parent_path) = resolve_extends_path(&dir, spec, fs_cache) {
                if let Some(parent_proj) = parse_single_project_cached(
                    &parent_path,
                    visited_extends,
                    json_cache,
                    parsed_cache,
                    fs_cache,
                ) {
                    if parent_proj.base_url.is_some() {
                        base_url = parent_proj.base_url;
                    }
                    for (k, v) in parent_proj.paths {
                        if let Some(existing) = paths_map.iter_mut().find(|(ek, _)| ek == &k) {
                            existing.1 = v;
                        } else {
                            paths_map.push((k, v));
                        }
                    }
                }
            }
        }
    }

    if let Some(co) = json.get("compilerOptions") {
        if let Some(bu) = co.get("baseUrl").and_then(|v| v.as_str()) {
            base_url = Some(fast_join_path(&dir, bu));
        }
        if let Some(paths_obj) = co.get("paths").and_then(|v| v.as_object()) {
            for (k, v) in paths_obj {
                if let Some(arr) = v.as_array() {
                    let values: Vec<String> = arr
                        .iter()
                        .filter_map(|item| item.as_str().map(String::from))
                        .collect();
                    if let Some(existing) = paths_map.iter_mut().find(|(ek, _)| ek == k) {
                        existing.1 = values;
                    } else {
                        paths_map.push((k.clone(), values));
                    }
                }
            }
        }
    }

    let proj = RawParsedProject {
        dir,
        base_url,
        paths: paths_map,
    };
    parsed_cache.insert(full_path, Some(proj.clone()));
    Some(proj)
}

fn resolve_reference_tsconfig(
    base_dir: &Path,
    reference_path: &str,
    fs_cache: Option<&FsCache>,
) -> PathBuf {
    let target = fast_join_path(base_dir, reference_path);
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

fn load_tsconfig_projects_with_cache(
    tsconfig_path: &Path,
    fs_cache: Option<&FsCache>,
) -> Vec<TsConfigProject> {
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut projects: Vec<TsConfigProject> = Vec::new();
    let mut json_cache: FxHashMap<PathBuf, Option<Value>> = FxHashMap::default();
    let mut parsed_cache: FxHashMap<PathBuf, Option<RawParsedProject>> = FxHashMap::default();

    fn visit(
        current: &Path,
        seen: &mut HashSet<PathBuf>,
        projects: &mut Vec<TsConfigProject>,
        json_cache: &mut FxHashMap<PathBuf, Option<Value>>,
        parsed_cache: &mut FxHashMap<PathBuf, Option<RawParsedProject>>,
        fs_cache: Option<&FsCache>,
    ) {
        let full_path = match fs_cache {
            Some(fc) => fc.canonicalize(current),
            None => crate::utils::path::canonicalize_clean(current)
                .unwrap_or_else(|_| join_paths(&[current])),
        };
        if !seen.insert(full_path.clone()) {
            return;
        }
        let Some(json) = json_cache
            .entry(full_path.clone())
            .or_insert_with(|| read_tsconfig_json(&full_path))
            .clone()
        else {
            return;
        };
        let mut visited_extends = HashSet::new();
        if let Some(raw) = parse_single_project_cached(
            &full_path,
            &mut visited_extends,
            json_cache,
            parsed_cache,
            fs_cache,
        ) {
            projects.push(TsConfigProject::from_raw(
                raw.dir,
                raw.base_url,
                raw.paths,
                fs_cache,
            ));
        }
        let Some(base_dir) = full_path.parent() else {
            return;
        };
        if let Some(refs) = json.get("references").and_then(|v| v.as_array()) {
            for reference in refs {
                if let Some(ref_path) = reference.get("path").and_then(|v| v.as_str()) {
                    let target = resolve_reference_tsconfig(base_dir, ref_path, fs_cache);
                    visit(&target, seen, projects, json_cache, parsed_cache, fs_cache);
                }
            }
        }
    }

    visit(
        tsconfig_path,
        &mut seen,
        &mut projects,
        &mut json_cache,
        &mut parsed_cache,
        fs_cache,
    );
    projects
}

pub fn load_tsconfig_projects(tsconfig_path: &Path) -> Vec<TsConfigProject> {
    load_tsconfig_projects_with_cache(tsconfig_path, None)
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
}

use regex::Regex;
use rustc_hash::{FxHashMap, FxHashSet};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::node_resolve::node_builtins::is_builtin;
use crate::parser::consts::DependencyKind;
use crate::parser::types::{Dependency, DependencyTree};
use crate::utils::fs_cache::FsCache;
use crate::utils::path::{fast_join_path, relative_path};

pub type SkippedImport = (String, String);

#[derive(Debug, Default, Clone)]
pub struct WarningOptions {
    pub ignore_miss_warnings: Vec<Regex>,
    pub ignore_skip_warnings: Vec<Regex>,
}

pub fn is_empty<T>(v: &T) -> bool
where
    T: ?Sized + serde::Serialize,
{
    let json = serde_json::to_value(v).unwrap_or_default();
    match json {
        serde_json::Value::Object(map) => map.is_empty(),
        serde_json::Value::Array(arr) => arr.is_empty(),
        _ => false,
    }
}

fn create_skipped_imports_regex(skip_imports: &[SkippedImport]) -> Option<Regex> {
    if skip_imports.is_empty() {
        return None;
    }
    let pattern = format!(
        "^(?:{})$",
        skip_imports
            .iter()
            .map(|(issuer, dep)| format!("{}:{}", issuer, dep))
            .collect::<Vec<_>>()
            .join("|")
    );
    Regex::new(&pattern).ok()
}

fn parse_circular_indexed(
    keys: &[&str],
    nodes: &[Option<&[Dependency]>],
    skip_dynamic_imports: bool,
    skip_imports: &[SkippedImport],
) -> Vec<Vec<String>> {
    let n = keys.len();
    if n == 0 {
        return Vec::new();
    }

    let skipped_regex = create_skipped_imports_regex(skip_imports);

    let mut key_to_idx: FxHashMap<&str, usize> =
        FxHashMap::with_capacity_and_hasher(n, Default::default());
    for (idx, &k) in keys.iter().enumerate() {
        key_to_idx.insert(k, idx);
    }

    let mut visited = vec![false; n];
    let mut in_path = vec![u32::MAX; n];
    let mut path: Vec<usize> = Vec::with_capacity(64);
    let mut circulars: Vec<Vec<String>> = Vec::new();
    let mut edge_buf = String::new();

    #[allow(clippy::too_many_arguments)]
    fn visit(
        u: usize,
        keys: &[&str],
        nodes: &[Option<&[Dependency]>],
        key_to_idx: &FxHashMap<&str, usize>,
        visited: &mut [bool],
        in_path: &mut [u32],
        path: &mut Vec<usize>,
        skip_dynamic_imports: bool,
        skipped_regex: &Option<Regex>,
        edge_buf: &mut String,
        circulars: &mut Vec<Vec<String>>,
    ) {
        let pos = in_path[u];
        if pos != u32::MAX {
            let start = pos as usize;
            let mut cycle = Vec::with_capacity(path.len() - start);
            for &idx in &path[start..] {
                cycle.push(keys[idx].to_string());
            }
            circulars.push(cycle);
            return;
        }
        if visited[u] {
            return;
        }
        visited[u] = true;

        let Some(deps) = nodes[u] else {
            return;
        };

        in_path[u] = path.len() as u32;
        path.push(u);

        for dep in deps {
            if !skip_dynamic_imports || dep.kind != DependencyKind::DynamicImport {
                if let Some(dep_id) = dep.id.as_deref() {
                    if let Some(re) = skipped_regex {
                        edge_buf.clear();
                        edge_buf.push_str(&dep.issuer);
                        edge_buf.push(':');
                        edge_buf.push_str(dep_id);
                        if re.is_match(edge_buf) {
                            continue;
                        }
                    }
                    if let Some(&v) = key_to_idx.get(dep_id) {
                        visit(
                            v,
                            keys,
                            nodes,
                            key_to_idx,
                            visited,
                            in_path,
                            path,
                            skip_dynamic_imports,
                            skipped_regex,
                            edge_buf,
                            circulars,
                        );
                    }
                }
            }
        }

        path.pop();
        in_path[u] = u32::MAX;
    }

    for start in 0..n {
        if !visited[start] {
            visit(
                start,
                keys,
                nodes,
                &key_to_idx,
                &mut visited,
                &mut in_path,
                &mut path,
                skip_dynamic_imports,
                &skipped_regex,
                &mut edge_buf,
                &mut circulars,
            );
        }
    }

    circulars
}

/// Zero-clone, dense integer-indexed DFS circular dependency detector preserving caller key order.
pub fn parse_circular_ordered(
    entries: &[(String, Option<Vec<Dependency>>)],
    skip_dynamic_imports: bool,
    skip_imports: &[SkippedImport],
) -> Vec<Vec<String>> {
    let n = entries.len();
    if n == 0 {
        return Vec::new();
    }
    let mut keys: Vec<&str> = Vec::with_capacity(n);
    let mut nodes: Vec<Option<&[Dependency]>> = Vec::with_capacity(n);
    for (k, deps) in entries {
        keys.push(k.as_str());
        nodes.push(deps.as_deref());
    }
    parse_circular_indexed(&keys, &nodes, skip_dynamic_imports, skip_imports)
}

/// Zero-clone, dense integer-indexed DFS circular dependency detector.
/// Produces exact identical cycles and ordering as upstream `parseCircular`.
pub fn parse_circular_ref(
    tree: &DependencyTree,
    skip_dynamic_imports: bool,
    skip_imports: &[SkippedImport],
) -> Vec<Vec<String>> {
    let n = tree.len();
    if n == 0 {
        return Vec::new();
    }

    let mut keys: Vec<&str> = tree.keys().map(|s| s.as_str()).collect();
    keys.sort_unstable();

    let mut nodes: Vec<Option<&[Dependency]>> = Vec::with_capacity(n);
    for &k in &keys {
        nodes.push(tree[k].as_ref().as_deref());
    }
    parse_circular_indexed(&keys, &nodes, skip_dynamic_imports, skip_imports)
}

pub fn parse_circular(
    tree: &mut DependencyTree,
    skip_dynamic_imports: bool,
    skip_imports: &[SkippedImport],
) -> Vec<Vec<String>> {
    parse_circular_ref(tree, skip_dynamic_imports, skip_imports)
}

pub fn parse_dependents(tree: &DependencyTree) -> HashMap<String, Vec<String>> {
    let mut output: HashMap<String, Vec<String>> = HashMap::with_capacity(tree.len());
    for (k, deps) in tree {
        if let Some(deps) = deps.as_ref() {
            for dep in deps {
                if let Some(id) = &dep.id {
                    output.entry(id.clone()).or_default().push(k.clone());
                }
            }
        }
    }
    for list in output.values_mut() {
        list.sort_unstable();
    }
    output
}

#[inline]
fn quote_json_str(s: &str) -> String {
    if !s
        .bytes()
        .any(|b| b == b'"' || b == b'\\' || b < 0x20)
    {
        let mut out = String::with_capacity(s.len() + 2);
        out.push('"');
        out.push_str(s);
        out.push('"');
        out
    } else {
        serde_json::to_string(s).unwrap_or_else(|_| format!("\"{}\"", s))
    }
}

pub fn parse_warnings_with_dependents(
    tree: &DependencyTree,
    dependents_override: Option<&HashMap<String, Vec<String>>>,
    options: &WarningOptions,
) -> Vec<String> {
    let has_any_skipped = tree.values().any(|v| v.is_none());
    let computed_dependents = if dependents_override.is_none() && has_any_skipped {
        Some(parse_dependents(tree))
    } else {
        None
    };
    let dependents = dependents_override.or(computed_dependents.as_ref());

    let mut warnings: Vec<String> = Vec::new();
    let mut builtin: FxHashSet<&str> = FxHashSet::default();

    for (key, deps) in tree {
        if is_builtin(key) {
            builtin.insert(key.as_str());
        }
        if deps.is_none() {
            if options
                .ignore_skip_warnings
                .iter()
                .any(|re| re.is_match(key))
            {
                continue;
            }
            let parents = dependents
                .and_then(|d| d.get(key))
                .map(|v| v.as_slice())
                .unwrap_or(&[]);
            let total = parents.len();
            let preview = parents
                .iter()
                .take(2)
                .map(|id| quote_json_str(id))
                .collect::<Vec<_>>()
                .join(", ");
            let suffix = if total > 2 {
                format!(" ({} more...)", total - 2)
            } else {
                String::new()
            };
            warnings.push(format!(
                "skip {}, issuers: {}{}",
                quote_json_str(key),
                preview,
                suffix
            ));
        } else if let Some(deps_list) = deps.as_ref() {
            for dep in deps_list {
                if dep.id.is_none()
                    && !options
                        .ignore_miss_warnings
                        .iter()
                        .any(|re| re.is_match(&dep.request))
                {
                    warnings.push(format!(
                        "miss {} in {}",
                        quote_json_str(&dep.request),
                        quote_json_str(&dep.issuer)
                    ));
                }
            }
        }
    }

    if !builtin.is_empty() {
        let mut sorted_builtins: Vec<&str> = builtin.into_iter().collect();
        sorted_builtins.sort_unstable();
        let formatted = sorted_builtins
            .iter()
            .map(|item| quote_json_str(item))
            .collect::<Vec<_>>()
            .join(", ");
        warnings.push(format!("node {}", formatted));
    }

    warnings.sort_unstable();
    warnings
}

pub fn parse_warnings(tree: &DependencyTree, options: &WarningOptions) -> Vec<String> {
    parse_warnings_with_dependents(tree, None, options)
}

fn get_package_name_from_request(request: &str) -> Option<String> {
    if request.starts_with('.') || Path::new(request).is_absolute() {
        return None;
    }
    if request.starts_with('@') {
        let mut parts = request.split('/');
        let scope = parts.next()?;
        if let Some(name) = parts.next() {
            let mut out = String::with_capacity(scope.len() + 1 + name.len());
            out.push_str(scope);
            out.push('/');
            out.push_str(name);
            Some(out)
        } else {
            Some(request.to_string())
        }
    } else {
        request
            .split('/')
            .next()
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
    }
}

pub struct PackageNameCache<'a> {
    fs_cache: &'a FsCache,
    dir_to_pkg: FxHashMap<PathBuf, Option<Arc<str>>>,
    short_dir_to_pkg: FxHashMap<String, Option<Arc<str>>>,
}

impl<'a> PackageNameCache<'a> {
    pub fn new(fs_cache: &'a FsCache) -> Self {
        Self {
            fs_cache,
            dir_to_pkg: FxHashMap::with_capacity_and_hasher(64, Default::default()),
            short_dir_to_pkg: FxHashMap::with_capacity_and_hasher(64, Default::default()),
        }
    }

    pub fn get_package_name_arc(&mut self, context: &str, id: &str) -> Option<Arc<str>> {
        if is_builtin(id) {
            return Some(Arc::from(id));
        }

        let short_dir_key = match id.rfind('/') {
            Some(slash) => {
                let tail = &id[slash + 1..];
                if tail.contains('.') {
                    &id[..slash]
                } else {
                    id
                }
            }
            None => {
                if id.contains('.') {
                    ""
                } else {
                    id
                }
            }
        };
        if let Some(cached) = self.short_dir_to_pkg.get(short_dir_key) {
            return cached.clone();
        }

        let full_path = if Path::new(id).is_absolute() {
            PathBuf::from(id)
        } else {
            fast_join_path(Path::new(context), id)
        };
        let mut current = if full_path.extension().is_some() {
            full_path.parent().unwrap_or(&full_path).to_path_buf()
        } else {
            full_path
        };

        if let Some(cached) = self.dir_to_pkg.get(&current) {
            let res = cached.clone();
            self.short_dir_to_pkg
                .insert(short_dir_key.to_string(), res.clone());
            return res;
        }

        let mut visited_dirs: Vec<PathBuf> = Vec::new();
        let found: Option<Arc<str>> = loop {
            if let Some(cached) = self.dir_to_pkg.get(&current) {
                break cached.clone();
            }
            visited_dirs.push(current.clone());

            if let Some(entries) = self.fs_cache.get_dir(&current) {
                if let Some(pkg_path) =
                    self.fs_cache
                        .check_file_in_dir(&current, &entries, "package.json", false)
                {
                    if let Some(pkg) = self.fs_cache.read_pkg_json(&pkg_path) {
                        let name = pkg.name.clone().unwrap_or_else(|| {
                            let rel = relative_path(context, &current);
                            if rel.is_empty() {
                                current
                                    .file_name()
                                    .map(|n| n.to_string_lossy().into_owned())
                                    .unwrap_or_default()
                            } else {
                                rel
                            }
                        });
                        break Some(Arc::from(name));
                    }
                }
            }

            match current.parent() {
                Some(parent) if parent != current => {
                    current = parent.to_path_buf();
                }
                _ => break None,
            }
        };

        for dir in visited_dirs {
            self.dir_to_pkg.insert(dir, found.clone());
        }
        self.short_dir_to_pkg
            .insert(short_dir_key.to_string(), found.clone());
        found
    }

    pub fn get_package_name(&mut self, context: &str, id: &str) -> Option<String> {
        self.get_package_name_arc(context, id)
            .map(|s| s.as_ref().to_string())
    }
}

pub fn get_package_name(context: &str, id: &str) -> Option<String> {
    let fs_cache = FsCache::new();
    let mut cache = PackageNameCache::new(&fs_cache);
    cache.get_package_name(context, id)
}

pub fn group_dependency_tree_by_package_cached(
    tree: &DependencyTree,
    context: &str,
    pkg_cache: &mut PackageNameCache<'_>,
) -> DependencyTree {
    let mut packages: BTreeMap<Arc<str>, Option<Vec<Dependency>>> = BTreeMap::new();
    let mut edges: FxHashMap<Arc<str>, FxHashSet<Arc<str>>> = FxHashMap::default();

    fn ensure_package(
        packages: &mut BTreeMap<Arc<str>, Option<Vec<Dependency>>>,
        id: &Arc<str>,
        ignored: bool,
    ) {
        match packages.get_mut(id) {
            None => {
                packages.insert(
                    Arc::clone(id),
                    if ignored { None } else { Some(Vec::new()) },
                );
            }
            Some(slot) if slot.is_none() && !ignored => {
                *slot = Some(Vec::new());
            }
            _ => {}
        }
    }

    let mut keys: Vec<&str> = tree.keys().map(|s| s.as_str()).collect();
    keys.sort_unstable();

    for id in keys {
        let deps = &tree[id];
        let issuer_package = pkg_cache
            .get_package_name_arc(context, id)
            .unwrap_or_else(|| Arc::from(id));
        ensure_package(&mut packages, &issuer_package, deps.is_none());

        let Some(dep_list) = deps.as_ref() else {
            continue;
        };

        for dep in dep_list {
            let dependency_package: Option<Arc<str>> = match &dep.id {
                Some(dep_id) => pkg_cache.get_package_name_arc(context, dep_id),
                None => get_package_name_from_request(&dep.request).map(Arc::from),
            };
            let Some(dep_pkg) = dependency_package else {
                continue;
            };
            if dep_pkg == issuer_package {
                continue;
            }

            let dep_ignored = dep
                .id
                .as_ref()
                .and_then(|dep_id| tree.get(dep_id))
                .map(|v| v.is_none())
                .unwrap_or(false);
            ensure_package(&mut packages, &dep_pkg, dep_ignored);

            let inserted = match edges.get_mut(&issuer_package) {
                Some(edge_set) => {
                    if edge_set.contains(&dep_pkg) {
                        false
                    } else {
                        edge_set.insert(Arc::clone(&dep_pkg))
                    }
                }
                None => {
                    let mut set = FxHashSet::default();
                    set.insert(Arc::clone(&dep_pkg));
                    edges.insert(Arc::clone(&issuer_package), set);
                    true
                }
            };
            if !inserted {
                continue;
            }

            if let Some(Some(list)) = packages.get_mut(&issuer_package) {
                list.push(Dependency {
                    issuer: issuer_package.as_ref().to_string(),
                    request: dep.request.clone(),
                    kind: dep.kind.clone(),
                    id: Some(dep_pkg.as_ref().to_string()),
                });
            }
        }
    }

    let mut output: DependencyTree = HashMap::with_capacity(packages.len());
    for (id, mut deps) in packages {
        if let Some(list) = deps.as_mut() {
            list.sort_by(|a, b| a.id.cmp(&b.id));
        }
        output.insert(id.as_ref().to_string(), Arc::new(deps));
    }
    output
}

pub fn group_dependency_tree_by_package(tree: &DependencyTree, context: &str) -> DependencyTree {
    let fs_cache = FsCache::new();
    let mut cache = PackageNameCache::new(&fs_cache);
    group_dependency_tree_by_package_cached(tree, context, &mut cache)
}

pub fn group_entries_by_package_cached(
    entries: &[String],
    context: &str,
    pkg_cache: &mut PackageNameCache<'_>,
) -> Vec<String> {
    let mut output = Vec::with_capacity(entries.len());
    let mut seen: FxHashSet<String> = FxHashSet::default();
    for entry in entries {
        let id = pkg_cache
            .get_package_name(context, entry)
            .unwrap_or_else(|| entry.clone());
        if seen.insert(id.clone()) {
            output.push(id);
        }
    }
    output
}

pub fn group_entries_by_package(entries: &[String], context: &str) -> Vec<String> {
    let fs_cache = FsCache::new();
    let mut cache = PackageNameCache::new(&fs_cache);
    group_entries_by_package_cached(entries, context, &mut cache)
}

fn get_circular_key(circular: &[String]) -> String {
    let len = circular.len();
    if len == 0 {
        return String::new();
    }
    if len == 1 {
        return circular[0].clone();
    }
    // Find lexicographically minimal rotation index without allocating `len` copies
    let mut best = 0usize;
    for cand in 1..len {
        for offset in 0..len {
            let a = &circular[(cand + offset) % len];
            let b = &circular[(best + offset) % len];
            match a.cmp(b) {
                std::cmp::Ordering::Less => {
                    best = cand;
                    break;
                }
                std::cmp::Ordering::Greater => break,
                std::cmp::Ordering::Equal => {}
            }
        }
    }
    let total_bytes: usize = circular.iter().map(|s| s.len()).sum::<usize>() + len;
    let mut out = String::with_capacity(total_bytes);
    for offset in 0..len {
        if offset > 0 {
            out.push('\0');
        }
        out.push_str(&circular[(best + offset) % len]);
    }
    out
}

pub fn unique_circulars(circulars: Vec<Vec<String>>) -> Vec<Vec<String>> {
    let mut output = Vec::with_capacity(circulars.len());
    let mut seen: HashSet<String> = HashSet::with_capacity(circulars.len());
    for circular in circulars {
        let key = get_circular_key(&circular);
        if seen.insert(key) {
            output.push(circular);
        }
    }
    output
}

pub fn group_circulars_by_package_cached(
    circulars: &[Vec<String>],
    context: &str,
    pkg_cache: &mut PackageNameCache<'_>,
) -> Vec<Vec<String>> {
    let mapped: Vec<Vec<String>> = circulars
        .iter()
        .map(|circular| {
            let mut packages: Vec<String> = Vec::with_capacity(circular.len());
            for id in circular {
                let pkg = pkg_cache
                    .get_package_name(context, id)
                    .unwrap_or_else(|| id.clone());
                if packages.last() != Some(&pkg) {
                    packages.push(pkg);
                }
            }
            packages
        })
        .collect();
    unique_circulars(mapped)
}

pub fn group_circulars_by_package(circulars: &[Vec<String>], context: &str) -> Vec<Vec<String>> {
    let fs_cache = FsCache::new();
    let mut cache = PackageNameCache::new(&fs_cache);
    group_circulars_by_package_cached(circulars, context, &mut cache)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dep_factory(id: &str, issuer: &str) -> Dependency {
        Dependency {
            issuer: issuer.to_string(),
            request: String::new(),
            kind: DependencyKind::StaticImport,
            id: Some(id.to_string()),
        }
    }

    fn make_tree(entries: Vec<(&str, Option<Vec<Dependency>>)>) -> DependencyTree {
        entries
            .into_iter()
            .map(|(k, v)| (k.to_string(), Arc::new(v)))
            .collect()
    }

    #[test]
    fn skip_imports_ignores_matching_edge_and_regex() {
        let mut tree = make_tree(vec![
            ("a", Some(vec![dep_factory("b", "a")])),
            ("b", Some(vec![dep_factory("a", "b")])),
        ]);
        assert_eq!(
            parse_circular(&mut tree.clone(), false, &[]),
            vec![vec!["a".to_string(), "b".to_string()]]
        );
        assert!(parse_circular(&mut tree, false, &[("b".into(), "a".into())]).is_empty());

        let mut tree_regex = make_tree(vec![
            (
                "src/a.js",
                Some(vec![
                    dep_factory("src/b.js", "src/a.js"),
                    dep_factory("src/c.js", "src/a.js"),
                ]),
            ),
            ("src/b.js", Some(vec![dep_factory("src/a.js", "src/b.js")])),
            ("src/c.js", Some(vec![dep_factory("src/a.js", "src/c.js")])),
        ]);
        assert!(parse_circular(
            &mut tree_regex,
            false,
            &[("src/a.js".into(), ".*".into())]
        )
        .is_empty());

        let mut tree_prefix = make_tree(vec![
            ("a", Some(vec![dep_factory("bc", "a")])),
            ("bc", Some(vec![dep_factory("a", "bc")])),
        ]);
        assert_eq!(
            parse_circular(&mut tree_prefix, false, &[("a".into(), "b".into())]),
            vec![vec!["a".to_string(), "bc".to_string()]]
        );
    }

    #[test]
    fn warnings_respect_ignore_miss_and_skip_patterns() {
        let tree = make_tree(vec![
            (
                "src/index.ts",
                Some(vec![
                    Dependency {
                        issuer: "src/index.ts".into(),
                        request: "vscode".into(),
                        kind: DependencyKind::StaticImport,
                        id: None,
                    },
                    Dependency {
                        issuer: "src/index.ts".into(),
                        request: "missing-runtime".into(),
                        kind: DependencyKind::StaticImport,
                        id: None,
                    },
                    Dependency {
                        issuer: "src/index.ts".into(),
                        request: "pkg".into(),
                        kind: DependencyKind::StaticImport,
                        id: Some("node_modules/pkg/index.js".into()),
                    },
                    Dependency {
                        issuer: "src/index.ts".into(),
                        request: "./ignored".into(),
                        kind: DependencyKind::StaticImport,
                        id: Some("src/ignored.ts".into()),
                    },
                ]),
            ),
            ("node_modules/pkg/index.js", None),
            ("src/ignored.ts", None),
        ]);

        let warnings = parse_warnings(
            &tree,
            &WarningOptions {
                ignore_miss_warnings: vec![Regex::new("^vscode$").unwrap()],
                ignore_skip_warnings: vec![Regex::new(r"^node_modules/").unwrap()],
            },
        );
        assert_eq!(
            warnings,
            vec![
                "miss \"missing-runtime\" in \"src/index.ts\"".to_string(),
                "skip \"src/ignored.ts\", issuers: \"src/index.ts\"".to_string(),
            ]
        );
    }
}

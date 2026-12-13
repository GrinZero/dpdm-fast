use regex::Regex;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::node_resolve::node_builtins::BUILTINS;
use crate::parser::consts::DependencyKind;
use crate::parser::types::{Dependency, DependencyTree};
use crate::utils::path::{join_paths, relative_path};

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

pub fn parse_circular(
    tree: &mut DependencyTree,
    skip_dynamic_imports: bool,
    skip_imports: &[SkippedImport],
) -> Vec<Vec<String>> {
    let mut circulars: Vec<Vec<String>> = Vec::new();
    let skipped_regex = create_skipped_imports_regex(skip_imports);

    fn visit(
        id: String,
        mut used: Vec<String>,
        tree: &mut DependencyTree,
        skip_dynamic_imports: bool,
        skipped_regex: &Option<Regex>,
        circulars: &mut Vec<Vec<String>>,
    ) {
        if let Some(index) = used.iter().position(|x| x == &id) {
            circulars.push(used[index..].to_vec());
        } else if let Some(deps) = tree.remove(&id) {
            used.push(id.clone());

            if let Some(deps) = deps.as_ref() {
                for dep in deps {
                    if !skip_dynamic_imports || dep.kind != DependencyKind::DynamicImport {
                        if let Some(dep_id) = dep.id.as_deref() {
                            if let Some(re) = skipped_regex {
                                let edge = format!("{}:{}", dep.issuer, dep_id);
                                if re.is_match(&edge) {
                                    continue;
                                }
                            }
                            visit(
                                dep_id.to_string(),
                                used.clone(),
                                tree,
                                skip_dynamic_imports,
                                skipped_regex,
                                circulars,
                            );
                        }
                    }
                }
            }
        }
    }

    let mut keys: Vec<String> = tree.keys().cloned().collect();
    keys.sort();
    for id in keys {
        visit(
            id,
            Vec::new(),
            tree,
            skip_dynamic_imports,
            &skipped_regex,
            &mut circulars,
        );
    }

    circulars
}

pub fn parse_dependents(tree: &DependencyTree) -> HashMap<String, Vec<String>> {
    let mut output: HashMap<String, Vec<String>> = HashMap::new();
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
        list.sort();
    }
    output
}

pub fn parse_warnings(tree: &DependencyTree, options: &WarningOptions) -> Vec<String> {
    let dependents = parse_dependents(tree);
    let mut warnings: Vec<String> = Vec::new();
    let mut builtin: HashSet<String> = HashSet::new();

    for (key, deps) in tree {
        if BUILTINS.contains(&key.as_str()) {
            builtin.insert(key.clone());
        }
        if deps.is_none() {
            if options
                .ignore_skip_warnings
                .iter()
                .any(|re| re.is_match(key))
            {
                continue;
            }
            let parents = dependents.get(key).map(|v| v.as_slice()).unwrap_or(&[]);
            let total = parents.len();
            let preview = parents
                .iter()
                .take(2)
                .map(|id| serde_json::to_string(id).unwrap_or_else(|_| format!("\"{}\"", id)))
                .collect::<Vec<_>>()
                .join(", ");
            let suffix = if total > 2 {
                format!(" ({} more...)", total - 2)
            } else {
                String::new()
            };
            warnings.push(format!(
                "skip {}, issuers: {}{}",
                serde_json::to_string(key).unwrap_or_else(|_| format!("\"{}\"", key)),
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
                        serde_json::to_string(&dep.request)
                            .unwrap_or_else(|_| format!("\"{}\"", dep.request)),
                        serde_json::to_string(&dep.issuer)
                            .unwrap_or_else(|_| format!("\"{}\"", dep.issuer))
                    ));
                }
            }
        }
    }

    if !builtin.is_empty() {
        let mut sorted_builtins: Vec<String> = builtin.into_iter().collect();
        sorted_builtins.sort();
        let formatted = sorted_builtins
            .iter()
            .map(|item| serde_json::to_string(item).unwrap_or_else(|_| format!("\"{}\"", item)))
            .collect::<Vec<_>>()
            .join(", ");
        warnings.push(format!("node {}", formatted));
    }

    warnings.sort();
    warnings
}

fn get_package_name_from_request(request: &str) -> Option<String> {
    if request.starts_with('.') || Path::new(request).is_absolute() {
        return None;
    }
    let parts: Vec<&str> = request.split('/').collect();
    if request.starts_with('@') {
        if parts.len() > 1 {
            Some(parts[..2].join("/"))
        } else {
            Some(request.to_string())
        }
    } else {
        parts
            .first()
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
    }
}

fn get_package_name_from_path(
    context: &str,
    id: &str,
    cache: &mut HashMap<PathBuf, Option<String>>,
) -> Option<String> {
    if BUILTINS.contains(&id) {
        return Some(id.to_string());
    }
    let full_path = if Path::new(id).is_absolute() {
        PathBuf::from(id)
    } else {
        join_paths(&[Path::new(context), Path::new(id)])
    };
    let mut current = if full_path.extension().is_some() {
        full_path.parent().unwrap_or(&full_path).to_path_buf()
    } else {
        full_path
    };

    loop {
        if let Some(cached) = cache.get(&current) {
            return cached.clone();
        }
        let pkg_json_path = current.join("package.json");
        if pkg_json_path.is_file() {
            if let Ok(raw) = fs::read_to_string(&pkg_json_path) {
                if let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) {
                    let name = val
                        .get("name")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                        .map(String::from)
                        .unwrap_or_else(|| {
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
                    cache.insert(current.clone(), Some(name.clone()));
                    return Some(name);
                }
            }
        }
        match current.parent() {
            Some(parent) if parent != current => {
                current = parent.to_path_buf();
            }
            _ => {
                cache.insert(current.clone(), None);
                return None;
            }
        }
    }
}

pub fn get_package_name(context: &str, id: &str) -> Option<String> {
    let mut cache = HashMap::new();
    get_package_name_from_path(context, id, &mut cache)
}

pub fn group_dependency_tree_by_package(tree: &DependencyTree, context: &str) -> DependencyTree {
    let mut packages: BTreeMap<String, Option<Vec<Dependency>>> = BTreeMap::new();
    let mut edges: HashMap<String, HashSet<String>> = HashMap::new();
    let mut cache: HashMap<PathBuf, Option<String>> = HashMap::new();

    fn ensure_package(
        packages: &mut BTreeMap<String, Option<Vec<Dependency>>>,
        id: &str,
        ignored: bool,
    ) {
        match packages.get_mut(id) {
            None => {
                packages.insert(id.to_string(), if ignored { None } else { Some(Vec::new()) });
            }
            Some(slot) if slot.is_none() && !ignored => {
                *slot = Some(Vec::new());
            }
            _ => {}
        }
    }

    let mut keys: Vec<String> = tree.keys().cloned().collect();
    keys.sort();

    for id in keys {
        let deps = &tree[&id];
        let issuer_package =
            get_package_name_from_path(context, &id, &mut cache).unwrap_or_else(|| id.clone());
        ensure_package(&mut packages, &issuer_package, deps.is_none());

        let Some(dep_list) = deps.as_ref() else {
            continue;
        };

        for dep in dep_list {
            let dependency_package = match &dep.id {
                Some(dep_id) => get_package_name_from_path(context, dep_id, &mut cache),
                None => get_package_name_from_request(&dep.request),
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

            let edge_set = edges.entry(issuer_package.clone()).or_default();
            if !edge_set.insert(dep_pkg.clone()) {
                continue;
            }

            if let Some(Some(list)) = packages.get_mut(&issuer_package) {
                list.push(Dependency {
                    issuer: issuer_package.clone(),
                    request: dep.request.clone(),
                    kind: dep.kind.clone(),
                    id: Some(dep_pkg),
                });
            }
        }
    }

    let mut output: DependencyTree = HashMap::new();
    for (id, mut deps) in packages {
        if let Some(list) = deps.as_mut() {
            list.sort_by(|a, b| a.id.cmp(&b.id));
        }
        output.insert(id, Arc::new(deps));
    }
    output
}

pub fn group_entries_by_package(entries: &[String], context: &str) -> Vec<String> {
    let mut output = Vec::new();
    let mut seen = HashSet::new();
    let mut cache = HashMap::new();
    for entry in entries {
        let id = get_package_name_from_path(context, entry, &mut cache)
            .unwrap_or_else(|| entry.clone());
        if seen.insert(id.clone()) {
            output.push(id);
        }
    }
    output
}

fn get_circular_key(circular: &[String]) -> String {
    if circular.len() < 2 {
        return circular.join("\0");
    }
    let mut rotations: Vec<String> = (0..circular.len())
        .map(|i| {
            let mut rot = Vec::with_capacity(circular.len());
            rot.extend_from_slice(&circular[i..]);
            rot.extend_from_slice(&circular[..i]);
            rot.join("\0")
        })
        .collect();
    rotations.sort();
    rotations.into_iter().next().unwrap_or_default()
}

pub fn unique_circulars(circulars: Vec<Vec<String>>) -> Vec<Vec<String>> {
    let mut output = Vec::new();
    let mut seen = HashSet::new();
    for circular in circulars {
        let key = get_circular_key(&circular);
        if seen.insert(key) {
            output.push(circular);
        }
    }
    output
}

pub fn group_circulars_by_package(circulars: &[Vec<String>], context: &str) -> Vec<Vec<String>> {
    let mut cache = HashMap::new();
    let mapped: Vec<Vec<String>> = circulars
        .iter()
        .map(|circular| {
            let mut packages: Vec<String> = Vec::new();
            for id in circular {
                let pkg = get_package_name_from_path(context, id, &mut cache)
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
        assert!(
            parse_circular(&mut tree_regex, false, &[("src/a.js".into(), ".*".into())]).is_empty()
        );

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

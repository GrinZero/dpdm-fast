use crate::utils::json::strip_jsonc_comments;
use crate::utils::path::join_paths;
use dashmap::DashMap;
use serde_json::Value;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Debug, Clone)]
pub struct TsConfigProject {
    pub dir: PathBuf,
    pub base_url: Option<PathBuf>,
    pub paths: Vec<(String, Vec<String>)>,
}

impl TsConfigProject {
    pub fn alias_root(&self) -> &Path {
        self.base_url.as_deref().unwrap_or(&self.dir)
    }
}

#[derive(Debug, Default)]
pub struct TsConfigResolver {
    explicit_tsconfig: Option<PathBuf>,
    project_cache: DashMap<PathBuf, Arc<Vec<TsConfigProject>>>,
    nearest_cache: DashMap<PathBuf, Option<PathBuf>>,
}

impl TsConfigResolver {
    pub fn new(explicit_tsconfig: Option<PathBuf>) -> Self {
        Self {
            explicit_tsconfig,
            project_cache: DashMap::new(),
            nearest_cache: DashMap::new(),
        }
    }

    pub fn resolve_project_for_context(&self, context_dir: &Path) -> Option<TsConfigProject> {
        let tsconfig_path = match &self.explicit_tsconfig {
            Some(p) => Some(p.clone()),
            None => self.find_nearest_tsconfig_cached(context_dir),
        }?;

        let projects = self.get_or_load_projects(&tsconfig_path);
        if projects.is_empty() {
            return None;
        }
        Some(find_project_for_context(&projects, context_dir).clone())
    }

    fn find_nearest_tsconfig_cached(&self, context_dir: &Path) -> Option<PathBuf> {
        let key = join_paths(&[context_dir]);
        if let Some(entry) = self.nearest_cache.get(&key) {
            return entry.clone();
        }
        let found = find_nearest_tsconfig(&key);
        self.nearest_cache.insert(key, found.clone());
        found
    }

    fn get_or_load_projects(&self, tsconfig_path: &Path) -> Arc<Vec<TsConfigProject>> {
        let canonical = fs::canonicalize(tsconfig_path).unwrap_or_else(|_| join_paths(&[tsconfig_path]));
        if let Some(entry) = self.project_cache.get(&canonical) {
            return Arc::clone(entry.value());
        }
        let loaded = Arc::new(load_tsconfig_projects(&canonical));
        self.project_cache.insert(canonical, Arc::clone(&loaded));
        loaded
    }
}

fn read_tsconfig_json(tsconfig_path: &Path) -> Option<Value> {
    let content = fs::read_to_string(tsconfig_path).ok()?;
    let cleaned = strip_jsonc_comments(&content, true);
    serde_json::from_str::<Value>(&cleaned).ok()
}

fn resolve_extends_path(base_dir: &Path, extends_str: &str) -> Option<PathBuf> {
    if extends_str.starts_with('.') || Path::new(extends_str).is_absolute() {
        let candidate = join_paths(&[base_dir, Path::new(extends_str)]);
        if candidate.is_file() {
            return Some(candidate);
        }
        let with_json = PathBuf::from(format!("{}.json", candidate.to_string_lossy()));
        if with_json.is_file() {
            return Some(with_json);
        }
        let dir_tsconfig = candidate.join("tsconfig.json");
        if dir_tsconfig.is_file() {
            return Some(dir_tsconfig);
        }
    }
    None
}

fn parse_single_project(tsconfig_path: &Path, visited_extends: &mut HashSet<PathBuf>) -> Option<TsConfigProject> {
    let full_path = fs::canonicalize(tsconfig_path).unwrap_or_else(|_| join_paths(&[tsconfig_path]));
    if !visited_extends.insert(full_path.clone()) {
        return None;
    }

    let json = read_tsconfig_json(&full_path)?;
    let dir = full_path.parent()?.to_path_buf();

    let mut base_url: Option<PathBuf> = None;
    let mut paths_map: Vec<(String, Vec<String>)> = Vec::new();

    // Handle `extends` (string or array of strings in TS 5.0+)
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
            if let Some(parent_path) = resolve_extends_path(&dir, spec) {
                if let Some(parent_proj) = parse_single_project(&parent_path, visited_extends) {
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
            base_url = Some(join_paths(&[&dir, Path::new(bu)]));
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

    Some(TsConfigProject {
        dir,
        base_url,
        paths: paths_map,
    })
}

fn resolve_reference_tsconfig(base_dir: &Path, reference_path: &str) -> PathBuf {
    let target = join_paths(&[base_dir, Path::new(reference_path)]);
    if target.extension().is_some() && !target.is_dir() {
        target
    } else {
        target.join("tsconfig.json")
    }
}

pub fn load_tsconfig_projects(tsconfig_path: &Path) -> Vec<TsConfigProject> {
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut projects: Vec<TsConfigProject> = Vec::new();

    fn visit(current: &Path, seen: &mut HashSet<PathBuf>, projects: &mut Vec<TsConfigProject>) {
        let full_path = fs::canonicalize(current).unwrap_or_else(|_| join_paths(&[current]));
        if !seen.insert(full_path.clone()) {
            return;
        }
        let Some(json) = read_tsconfig_json(&full_path) else {
            return;
        };
        let mut visited_extends = HashSet::new();
        if let Some(project) = parse_single_project(&full_path, &mut visited_extends) {
            projects.push(project);
        }
        let Some(base_dir) = full_path.parent() else {
            return;
        };
        if let Some(refs) = json.get("references").and_then(|v| v.as_array()) {
            for reference in refs {
                if let Some(ref_path) = reference.get("path").and_then(|v| v.as_str()) {
                    let target = resolve_reference_tsconfig(base_dir, ref_path);
                    visit(&target, seen, projects);
                }
            }
        }
    }

    visit(tsconfig_path, &mut seen, &mut projects);
    projects
}

fn is_inside_path(parent: &Path, child: &Path) -> bool {
    let parent_norm = join_paths(&[parent]);
    let child_norm = join_paths(&[child]);
    child_norm.starts_with(&parent_norm)
}

fn find_project_for_context<'a>(
    projects: &'a [TsConfigProject],
    context_dir: &Path,
) -> &'a TsConfigProject {
    let canonical_ctx = fs::canonicalize(context_dir).unwrap_or_else(|_| join_paths(&[context_dir]));
    projects
        .iter()
        .filter(|p| is_inside_path(&p.dir, &canonical_ctx))
        .max_by_key(|p| p.dir.as_os_str().len())
        .unwrap_or(&projects[0])
}

pub fn find_nearest_tsconfig(context_dir: &Path) -> Option<PathBuf> {
    let mut current = fs::canonicalize(context_dir).unwrap_or_else(|_| join_paths(&[context_dir]));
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

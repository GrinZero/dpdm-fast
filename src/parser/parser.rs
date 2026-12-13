use super::parse_tree_recursive::parse_tree_recursive;
use super::types::{DependencyTree, ParseOptions, SymbolTree};
use crate::utils::options::normalize_options;
use crate::utils::path::{join_paths, normalize_slashes};
use crate::utils::shorten::{shorten_symbol_tree, shorten_tree};
use crate::utils::tsconfig::TsConfigResolver;
use glob::glob;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use swc_core::common::{sync::Lrc, SourceMap};

pub fn glob_files(pattern: &str, cwd: &Path) -> Vec<PathBuf> {
    let normalized = normalize_slashes(pattern);
    let full_pattern = if Path::new(&normalized).is_absolute() {
        normalized.clone()
    } else {
        let joined = join_paths(&[cwd, Path::new(&normalized)]);
        normalize_slashes(&joined.to_string_lossy())
    };

    let mut matches: Vec<PathBuf> = match glob(&full_pattern) {
        Ok(paths) => paths.filter_map(Result::ok).collect(),
        Err(_) => Vec::new(),
    };

    // Fallback when entry is an exact file path (e.g. contains glob-like chars or omits extension)
    if matches.is_empty() {
        let direct = if Path::new(&normalized).is_absolute() {
            PathBuf::from(&normalized)
        } else {
            join_paths(&[cwd, Path::new(&normalized)])
        };
        if direct.exists() || !normalized.contains('*') {
            matches.push(direct);
        }
    }

    matches.sort();
    matches
}

pub async fn parse_dependency_tree(
    entries: &[String],
    base_options: &ParseOptions,
) -> (DependencyTree, SymbolTree) {
    let options: ParseOptions = normalize_options(Some(base_options.clone()));
    let cwd_path = PathBuf::from(&options.cwd);

    let tsconfig_resolver = Arc::new(TsConfigResolver::new(
        options.tsconfig.as_ref().map(PathBuf::from),
    ));

    let cm = Lrc::new(SourceMap::default());
    let output: Arc<Mutex<DependencyTree>> = Arc::new(Mutex::new(HashMap::new()));
    let symbol_output: Arc<Mutex<SymbolTree>> = Arc::new(Mutex::new(HashMap::new()));

    let mut tasks = vec![];
    for entry in entries {
        for matched_path in glob_files(entry, &cwd_path) {
            let output_clone = Arc::clone(&output);
            let symbol_output_clone = Arc::clone(&symbol_output);
            let cm_clone = Arc::new(cm.clone());
            let options_clone = Arc::new(options.clone());
            let tsconfig_clone = Arc::clone(&tsconfig_resolver);
            let cwd_clone = cwd_path.clone();
            let task = parse_tree_recursive(
                cwd_clone,
                matched_path,
                output_clone,
                symbol_output_clone,
                cm_clone,
                options_clone,
                tsconfig_clone,
            );
            tasks.push(task);
        }
    }

    futures::future::join_all(tasks).await;

    let output_lock = output.lock().unwrap();
    let symbol_lock = symbol_output.lock().unwrap();
    let deps_tree = shorten_tree(&options.context, &output_lock);
    let symbol_tree = shorten_symbol_tree(&options.context, &symbol_lock);
    (deps_tree, symbol_tree)
}

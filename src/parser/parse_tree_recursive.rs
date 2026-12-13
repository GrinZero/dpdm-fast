use super::swc_parse::parse_file_with_swc;
use super::types::{DependencyTree, ParseOptions, SymbolTree};
use crate::node_resolve::node_builtins::is_builtin;
use crate::utils::resolver::simple_resolver;
use crate::utils::tsconfig::TsConfigResolver;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use swc_core::common::{sync::Lrc, SourceMap};

pub async fn parse_tree_recursive(
    context: PathBuf,
    path: PathBuf,
    output: Arc<Mutex<DependencyTree>>,
    symbol_output: Arc<Mutex<SymbolTree>>,
    cm: Arc<Lrc<SourceMap>>,
    options: Arc<ParseOptions>,
    tsconfig_resolver: Arc<TsConfigResolver>,
) -> Option<String> {
    let resolved_id: Option<String> = match simple_resolver(
        &context.to_string_lossy(),
        &path.to_string_lossy(),
        &options.extensions,
        Some(tsconfig_resolver.as_ref()),
    )
    .await
    {
        Ok(id) => id,
        Err(e) => {
            eprintln!("{:?}", e);
            return None;
        }
    };

    let id: String = match resolved_id {
        Some(raw_id) => {
            let id = if is_builtin(&raw_id) {
                raw_id
            } else {
                fs::canonicalize(&raw_id)
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or(raw_id)
            };

            let mut output_lock = output.lock().unwrap();
            if output_lock.contains_key(&id) {
                return Some(id);
            }
            if !options.include.is_match(&id) || options.exclude.is_match(&id) {
                output_lock.insert(id.clone(), Arc::new(None));
                return Some(id);
            }
            let is_js = if is_builtin(&id) {
                false
            } else {
                match Path::new(&id).extension() {
                    Some(ext) => {
                        let ext_str = ext.to_string_lossy();
                        let ext_with_dot = if ext_str.is_empty() {
                            String::new()
                        } else {
                            format!(".{}", ext_str)
                        };
                        options.js.contains(&ext_with_dot)
                    }
                    None => false,
                }
            };
            if !is_js {
                output_lock.insert(id.clone(), Arc::new(Some(Vec::new())));
                return Some(id);
            }
            output_lock.insert(id.clone(), Arc::new(Some(Vec::new())));
            id
        }
        None => {
            return None;
        }
    };

    let file_content = match fs::read_to_string(&id) {
        Ok(content) => content,
        Err(_) => return Some(id),
    };

    let Some((mut collected_deps, symbol_node)) = parse_file_with_swc(
        &file_content,
        &id,
        path.clone(),
        options.transform,
        options.symbol,
        options.skip_dynamic_imports,
        &options.is_module,
    ) else {
        return Some(id);
    };

    if let Some(sym) = symbol_node {
        let mut symbol_tree_lock = symbol_output.lock().unwrap();
        symbol_tree_lock.insert(id.clone(), Arc::new(Some(sym)));
    }

    let new_context: PathBuf = Path::new(&id).parent().unwrap().to_path_buf();
    let mut deps: Vec<_> = Vec::new();
    for dep in &collected_deps {
        let dep_path: PathBuf = PathBuf::from(dep.request.clone());
        let new_context_clone: PathBuf = new_context.clone();
        let output_clone = Arc::clone(&output);
        let symbol_output_clone = Arc::clone(&symbol_output);
        let cm_clone = Arc::clone(&cm);
        let options_clone = Arc::clone(&options);
        let tsconfig_clone = Arc::clone(&tsconfig_resolver);
        let dep_future = async move {
            Box::pin(parse_tree_recursive(
                new_context_clone,
                dep_path,
                output_clone,
                symbol_output_clone,
                cm_clone,
                options_clone,
                tsconfig_clone,
            ))
            .await
        };
        deps.push(dep_future);
    }

    let results = futures::future::join_all(deps).await;
    for (i, dep_id) in results.into_iter().enumerate() {
        collected_deps[i].id = dep_id;
    }

    {
        let mut output_lock = output.lock().unwrap();
        output_lock.insert(id.clone(), Arc::new(Some(collected_deps)));
    }

    Some(id)
}

use rustc_hash::FxHashMap;
use std::collections::HashMap;
use std::sync::Arc;

use crate::node_resolve::node_builtins::is_builtin;
use crate::parser::types::{Dependency, DependencyTree, SymbolTree};
use crate::utils::path::relative_path;

#[inline]
pub fn shorten_path(path: &str, context: &str) -> String {
    if is_builtin(path) {
        return path.to_string();
    }
    relative_path(context, path)
}

pub fn shorten_tree(context: &str, tree: &DependencyTree) -> DependencyTree {
    // Pre-compute shortened path once per unique key in tree
    let mut short_cache: FxHashMap<&str, String> =
        FxHashMap::with_capacity_and_hasher(tree.len(), Default::default());
    for key in tree.keys() {
        short_cache.insert(key.as_str(), shorten_path(key, context));
    }

    let mut output: DependencyTree = HashMap::with_capacity(tree.len());
    for (key, dependencies) in tree.iter() {
        let short_key = short_cache[key.as_str()].clone();
        let mapped = match dependencies.as_ref() {
            Some(deps) => {
                let mut vec = Vec::with_capacity(deps.len());
                for item in deps {
                    let short_id = item.id.as_deref().map(|id| {
                        short_cache
                            .get(id)
                            .cloned()
                            .unwrap_or_else(|| shorten_path(id, context))
                    });
                    vec.push(Dependency {
                        issuer: short_key.clone(),
                        request: item.request.clone(),
                        kind: item.kind.clone(),
                        id: short_id,
                    });
                }
                Arc::new(Some(vec))
            }
            None => Arc::new(None),
        };
        output.insert(short_key, mapped);
    }
    output
}

pub fn shorten_symbol_tree(context: &str, tree: &SymbolTree) -> SymbolTree {
    let mut output: SymbolTree = HashMap::with_capacity(tree.len());
    for (key, symbol_node) in tree.iter() {
        let short_key = shorten_path(key, context);
        output.insert(short_key, Arc::clone(symbol_node));
    }
    output
}

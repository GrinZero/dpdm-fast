use std::collections::HashMap;

use crate::node_resolve::node_builtins::BUILTINS;
use crate::parser::types::{Dependency, DependencyTree, SymbolTree};
use crate::utils::path::relative_path;

pub fn shorten_path(path: &str, context: &str) -> String {
    if BUILTINS.contains(&path) {
        return path.to_string();
    }
    relative_path(context, path)
}

pub fn shorten_tree(context: &str, tree: &DependencyTree) -> DependencyTree {
    let mut output: DependencyTree = HashMap::new();
    for (key, dependencies) in tree.iter() {
        let short_key = shorten_path(key, context);
        output.insert(
            short_key.clone(),
            dependencies
                .as_ref()
                .as_ref()
                .map(|deps| {
                    deps.iter()
                        .map(|item| Dependency {
                            issuer: short_key.clone(),
                            request: item.request.clone(),
                            kind: item.kind.clone(),
                            id: item.id.as_ref().map(|id| shorten_path(id, context)),
                        })
                        .collect::<Vec<Dependency>>()
                })
                .into(),
        );
    }
    output
}

pub fn shorten_symbol_tree(context: &str, tree: &SymbolTree) -> SymbolTree {
    let mut output: SymbolTree = HashMap::new();
    for (key, symbol_node) in tree.iter() {
        let short_key = shorten_path(key, context);
        output.insert(short_key, symbol_node.clone());
    }
    output
}

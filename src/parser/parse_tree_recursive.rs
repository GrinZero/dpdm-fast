use super::dependenct_collector::DependencyCollector;
use super::types::{Dependency, IsModule, ParseOptions};
use crate::node_resolve::node_builtins::BUILTINS;
use crate::parser::strip_type_only_imports::StripTypeOnlyImports;
use crate::parser::types::{DependencyTree, ExportSymbol, ImportSymbol, SymbolNode, SymbolTree};
use crate::utils::resolver::simple_resolver;
use crate::utils::tsconfig::TsConfigResolver;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use swc_core::common::comments::SingleThreadedComments;
use swc_core::common::{sync::Lrc, FileName, Globals, Mark, SourceMap, GLOBALS};
use swc_core::ecma::ast::{EsVersion, Program};
use swc_core::ecma::parser::{Lexer, Parser, StringInput, Syntax, TsSyntax};
use swc_core::ecma::transforms::base::resolver;
use swc_core::ecma::transforms::typescript::strip;
use swc_core::ecma::utils::swc_common;
use swc_core::ecma::visit::{VisitMutWith, VisitWith};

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
            // Keep Node built-ins as bare names; canonicalize real file paths so symlinks/aliases unify
            let id = if BUILTINS.contains(&raw_id.as_str()) {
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
            let is_js = if BUILTINS.contains(&id.as_str()) {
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
            // Reserve slot before async/parsing work to prevent duplicate concurrent parsing
            output_lock.insert(id.clone(), Arc::new(Some(Vec::new())));
            id
        }
        None => {
            return None;
        }
    };

    if let Some(progress) = &options.progress {
        {
            let mut total = progress.total.lock().unwrap();
            *total += 1;
        }
        {
            let mut current = progress.current.lock().unwrap();
            *current = id.clone();
        }
        {
            let mut spinner = progress.spinner.lock().unwrap();
            let text = format!(
                "[{}/{}] Analyzing {}...",
                *progress.ended.lock().unwrap(),
                *progress.total.lock().unwrap(),
                *progress.current.lock().unwrap()
            );
            spinner.update_text(text);
        }
    }

    let file_content = match fs::read_to_string(&id) {
        Ok(content) => content,
        Err(_) => return Some(id),
    };

    let id_path: PathBuf = Path::new(&id).to_path_buf();
    let comments = SingleThreadedComments::default();

    // 使用 swc 解析代码
    let fm: Lrc<swc_common::SourceFile> =
        cm.new_source_file(FileName::Real(id_path.clone()).into(), file_content);
    let lexer = Lexer::new(
        Syntax::Typescript(TsSyntax {
            tsx: true,
            decorators: true,
            ..Default::default()
        }),
        EsVersion::EsNext,
        StringInput::from(&*fm),
        Some(&comments),
    );

    let mut parser: Parser<Lexer<'_>> = Parser::new_from(lexer);
    let program_result = match options.is_module {
        IsModule::Bool(true) => parser.parse_module().map(Program::Module),
        IsModule::Bool(false) => parser.parse_script().map(Program::Script),
        IsModule::Unknown => parser.parse_program(),
    };

    let mut program: Program = match program_result {
        Ok(program) => program,
        Err(_err) => {
            return Some(id);
        }
    };

    program = match options.transform {
        true => match id.ends_with(".tsx") || id.ends_with(".ts") || id.ends_with(".mts") || id.ends_with(".cts") {
            true => GLOBALS.set(&Globals::new(), || {
                let unresolved_mark = Mark::new();
                let top_level_mark = Mark::new();

                program.visit_mut_with(&mut resolver(unresolved_mark, top_level_mark, true));
                program.visit_mut_with(&mut StripTypeOnlyImports);
                program.mutate(&mut strip(unresolved_mark, top_level_mark));

                program
            }),
            false => program,
        },
        false => program,
    };

    let new_context: PathBuf = Path::new(&id).parent().unwrap().to_path_buf();

    let dependencies: Vec<Dependency> = Vec::new();
    let exports: Vec<ExportSymbol> = Vec::new();
    let imports: Vec<ImportSymbol> = Vec::new();

    let mut collector: DependencyCollector = DependencyCollector {
        id,
        path: path.clone(),
        dependencies,
        collect_symbol: options.symbol,
        skip_dynamic_imports: options.skip_dynamic_imports,
        exports,
        imports,
        next_import_id: 0,
        local_symbol_map: HashMap::new(),
        dynamic_import_expr_to_id_map: HashMap::new(),
        comments: &comments,
        stmt_spans: Vec::new(),
    };

    program.visit_with(&mut collector);

    let collected_id = collector.id.clone();
    let mut collected_deps = collector.dependencies;

    if options.symbol {
        let symbol_node = SymbolNode {
            exports: collector.exports,
            imports: collector.imports,
        };
        let mut symbol_tree_lock = symbol_output.lock().unwrap();
        symbol_tree_lock.insert(collected_id.clone(), Arc::new(Some(symbol_node)));
    }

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

    let dependencies = Arc::new(Some(collected_deps));
    {
        let mut output_lock = output.lock().unwrap();
        output_lock.insert(collected_id.clone(), dependencies);
    }

    if let Some(progress) = &options.progress {
        {
            let mut ended = progress.ended.lock().unwrap();
            *ended += 1;
        }
        {
            let mut spinner = progress.spinner.lock().unwrap();
            let text = format!(
                "[{}/{}] Analyzing {}...",
                *progress.ended.lock().unwrap(),
                *progress.total.lock().unwrap(),
                *progress.current.lock().unwrap()
            );
            spinner.update_text(text);
        }
    }
    Some(collected_id)
}

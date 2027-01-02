use super::dependenct_collector::DependencyCollector;
use super::fast_scan::{allows_jsx, is_ts_file_ext};
use super::strip_type_only_imports::StripTypeOnlyImports;
use super::types::{Dependency, IsModule, SymbolNode};
use memchr::memmem;
use std::path::PathBuf;
use swc_core::common::comments::SingleThreadedComments;
use swc_core::common::{BytePos, Globals, Mark, GLOBALS};
use swc_core::ecma::ast::{EsVersion, Program};
use swc_core::ecma::parser::{Lexer, Parser, StringInput, Syntax, TsSyntax};
use swc_core::ecma::transforms::base::resolver;
use swc_core::ecma::transforms::typescript::strip;
use swc_core::ecma::visit::{VisitMutWith, VisitWith};

thread_local! {
    static THREAD_GLOBALS: Globals = Globals::new();
}

/// Zero-SourceMap, thread-local-Globals SWC parser + optional TS transform + dependency/symbol collector.
pub fn parse_file_with_swc(
    src: &str,
    id: &str,
    issuer_path: PathBuf,
    transform: bool,
    collect_symbol: bool,
    skip_dynamic_imports: bool,
    enable_comments: bool,
    is_module: &IsModule,
) -> Option<(Vec<Dependency>, Option<SymbolNode>)> {
    let has_ignore = enable_comments && memmem::find(src.as_bytes(), b"@dpdm-ignore").is_some();
    let comments_storage = if has_ignore {
        Some(SingleThreadedComments::default())
    } else {
        None
    };

    let input = StringInput::new(src, BytePos(0), BytePos(src.len() as u32));
    let lexer = Lexer::new(
        Syntax::Typescript(TsSyntax {
            tsx: allows_jsx(id),
            decorators: true,
            ..Default::default()
        }),
        EsVersion::EsNext,
        input,
        comments_storage
            .as_ref()
            .map(|c| c as &dyn swc_core::common::comments::Comments),
    );

    let mut parser = Parser::new_from(lexer);
    let program_result = match is_module {
        IsModule::Bool(true) => parser.parse_module().map(Program::Module),
        IsModule::Bool(false) => parser.parse_script().map(Program::Script),
        IsModule::Unknown => parser.parse_program(),
    };

    let mut program = program_result.ok()?;

    if transform && is_ts_file_ext(id) {
        THREAD_GLOBALS.with(|globals| {
            GLOBALS.set(globals, || {
                let unresolved_mark = Mark::new();
                let top_level_mark = Mark::new();

                program.visit_mut_with(&mut resolver(unresolved_mark, top_level_mark, true));
                program.visit_mut_with(&mut StripTypeOnlyImports);
                program.mutate(&mut strip(unresolved_mark, top_level_mark));
            });
        });
    }

    let mut collector = DependencyCollector::new_with_mode(
        String::new(),
        issuer_path,
        collect_symbol,
        skip_dynamic_imports,
        comments_storage.as_ref(),
        true,
    );

    program.visit_with(&mut collector);

    let symbol_node = if collect_symbol {
        Some(SymbolNode {
            exports: collector.exports,
            imports: collector.imports,
        })
    } else {
        None
    };

    Some((collector.dependencies, symbol_node))
}

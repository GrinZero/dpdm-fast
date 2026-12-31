use crate::parser::types::{ExportSymbol, ImportSymbol};

use super::consts::DependencyKind;
use super::types::Dependency;
use rustc_hash::{FxHashMap, FxHashSet};
use std::collections::HashMap;
use std::path::PathBuf;
use swc_core::common::comments::{Comments, SingleThreadedComments};
use swc_core::common::{Span, Spanned};
use swc_core::ecma::ast::{
    Callee, Decl, ExportDecl, Ident, ImportSpecifier, ModuleExportName, Pat,
};
use swc_core::ecma::atoms::Atom;
use swc_core::ecma::ast as swc_ecma_ast;
use swc_core::ecma::visit::{Visit, VisitWith};

pub struct DependencyCollector<'c> {
    pub path: PathBuf,
    pub dependencies: Vec<Dependency>,
    pub id: String,
    pub skip_dynamic_imports: bool,
    pub collect_symbol: bool,
    pub imports: Vec<ImportSymbol>,
    pub exports: Vec<ExportSymbol>,
    pub local_symbol_map: FxHashMap<Atom, Vec<Atom>>,
    pub import_local_map: FxHashMap<Atom, Vec<usize>>,
    pub next_import_id: usize,
    pub dynamic_import_expr_to_id_map: HashMap<String, usize>,
    pub comments: Option<&'c SingleThreadedComments>,
    pub stmt_spans: Vec<Span>,
    issuer_str: String,
    defer_issuer_id: bool,
    skip_next_var_decl: bool,
    skip_next_fn_decl: bool,
    skip_next_class_decl: bool,
    ident_seen: FxHashSet<Atom>,
}

impl<'c> DependencyCollector<'c> {
    pub fn new(
        id: String,
        path: PathBuf,
        collect_symbol: bool,
        skip_dynamic_imports: bool,
        comments: Option<&'c SingleThreadedComments>,
    ) -> Self {
        Self::new_with_mode(id, path, collect_symbol, skip_dynamic_imports, comments, false)
    }

    pub fn new_with_mode(
        id: String,
        path: PathBuf,
        collect_symbol: bool,
        skip_dynamic_imports: bool,
        comments: Option<&'c SingleThreadedComments>,
        defer_issuer_id: bool,
    ) -> Self {
        let issuer_str = if defer_issuer_id {
            String::new()
        } else {
            path.to_string_lossy().into_owned()
        };
        Self {
            path,
            dependencies: Vec::with_capacity(8),
            id,
            skip_dynamic_imports,
            collect_symbol,
            imports: Vec::new(),
            exports: Vec::new(),
            local_symbol_map: FxHashMap::default(),
            import_local_map: FxHashMap::default(),
            next_import_id: 0,
            dynamic_import_expr_to_id_map: HashMap::new(),
            comments,
            stmt_spans: Vec::with_capacity(8),
            issuer_str,
            defer_issuer_id,
            skip_next_var_decl: false,
            skip_next_fn_decl: false,
            skip_next_class_decl: false,
            ident_seen: FxHashSet::default(),
        }
    }

    #[inline]
    fn push_dep(&mut self, request: String, kind: DependencyKind) {
        if self.defer_issuer_id {
            self.dependencies.push(Dependency {
                issuer: String::new(),
                request,
                kind,
                id: None,
            });
        } else {
            self.dependencies.push(Dependency {
                issuer: self.issuer_str.clone(),
                request,
                kind,
                id: Some(self.id.clone()),
            });
        }
    }

    #[inline]
    fn collect_idents_from<T>(&mut self, node: &T) -> Vec<Atom>
    where
        T: for<'a> VisitWith<IdentCollector<'a>>,
    {
        self.ident_seen.clear();
        let mut idents = Vec::new();
        let mut collector = IdentCollector {
            seen: &mut self.ident_seen,
            idents: &mut idents,
        };
        node.visit_with(&mut collector);
        idents
    }

    #[inline]
    fn has_dpdm_ignore_at(&self, span: Span) -> bool {
        let Some(comments) = self.comments else {
            return false;
        };
        comments
            .get_leading(span.lo)
            .map(|list| list.iter().any(|c| c.text.contains("@dpdm-ignore")))
            .unwrap_or(false)
    }

    #[inline]
    fn is_dpdm_ignored(&self, span: Span, check_enclosing_stmt: bool) -> bool {
        if self.comments.is_none() {
            return false;
        }
        if self.has_dpdm_ignore_at(span) {
            return true;
        }
        if check_enclosing_stmt {
            if let Some(&stmt_span) = self.stmt_spans.last() {
                if stmt_span != span && self.has_dpdm_ignore_at(stmt_span) {
                    return true;
                }
            }
        }
        false
    }

    fn collect_dynamic_import_ids(&mut self, expr: &swc_ecma_ast::Expr) -> Vec<usize> {
        struct ImportIdCollector<'a, 'c> {
            found_ids: Vec<usize>,
            collector: &'a mut DependencyCollector<'c>,
        }
        impl<'a, 'c> Visit for ImportIdCollector<'a, 'c> {
            fn visit_call_expr(&mut self, call_expr: &swc_ecma_ast::CallExpr) {
                if let Callee::Import(_) = &call_expr.callee {
                    if let Some(arg) = call_expr.args.first() {
                        if let swc_ecma_ast::Expr::Lit(swc_ecma_ast::Lit::Str(ref s)) = *arg.expr {
                            if !self.collector.is_dpdm_ignored(call_expr.span, true) {
                                let request = s.value.to_string();
                                if let Some(&id) =
                                    self.collector.dynamic_import_expr_to_id_map.get(&request)
                                {
                                    self.found_ids.push(id);
                                } else {
                                    let new_id = self.collector.next_import_id;
                                    self.collector.next_import_id += 1;

                                    self.collector
                                        .dynamic_import_expr_to_id_map
                                        .insert(request.clone(), new_id);

                                    let local_str = format!("__dynamic_import_{}", new_id);
                                    self.collector
                                        .import_local_map
                                        .entry(Atom::from(local_str.as_str()))
                                        .or_default()
                                        .push(new_id);
                                    let symbol = ImportSymbol {
                                        id: new_id,
                                        local: local_str,
                                        imported: "*".to_string(),
                                        source: request,
                                    };
                                    self.collector.imports.push(symbol);
                                    self.found_ids.push(new_id);
                                }
                            }
                        }
                    }
                }
                call_expr.visit_children_with(self);
            }
        }

        let mut collector = ImportIdCollector {
            found_ids: vec![],
            collector: self,
        };
        expr.visit_with(&mut collector);
        collector.found_ids
    }

    fn add_import(&mut self, local_atom: Atom, imported: String, source: String) {
        let id = self.next_import_id;
        self.next_import_id += 1;
        let local = local_atom.to_string();
        self.import_local_map
            .entry(local_atom)
            .or_default()
            .push(id);
        self.imports.push(ImportSymbol {
            id,
            local,
            imported,
            source,
        });
    }

    #[inline]
    fn find_import_ids(&self, local: &Atom) -> Vec<usize> {
        self.import_local_map
            .get(local)
            .cloned()
            .unwrap_or_default()
    }

    fn find_unique_import_ids_recursive(&self, roots: &[Atom]) -> Vec<usize> {
        if self.import_local_map.is_empty() || roots.is_empty() {
            return Vec::new();
        }
        let mut visited: FxHashSet<&Atom> = FxHashSet::default();
        let mut stack: Vec<&Atom> = roots.iter().collect();
        let mut result: FxHashSet<usize> = FxHashSet::default();

        while let Some(sym) = stack.pop() {
            if visited.insert(sym) {
                if let Some(deps) = self.local_symbol_map.get(sym) {
                    for dep in deps {
                        if !visited.contains(dep) {
                            stack.push(dep);
                        }
                    }
                } else if let Some(ids) = self.import_local_map.get(sym) {
                    for &id in ids {
                        result.insert(id);
                    }
                }
            }
        }

        let mut out: Vec<usize> = result.into_iter().collect();
        out.sort_unstable();
        out
    }
}

pub struct IdentCollector<'a> {
    pub seen: &'a mut FxHashSet<Atom>,
    pub idents: &'a mut Vec<Atom>,
}

impl<'a> Visit for IdentCollector<'a> {
    #[inline]
    fn visit_ident(&mut self, ident: &Ident) {
        if self.seen.insert(ident.sym.clone()) {
            self.idents.push(ident.sym.clone());
        }
    }
}

impl<'c> Visit for DependencyCollector<'c> {
    fn visit_module_decl(&mut self, decl: &swc_ecma_ast::ModuleDecl) {
        if self.comments.is_some() {
            self.stmt_spans.push(decl.span());
            decl.visit_children_with(self);
            self.stmt_spans.pop();
        } else {
            decl.visit_children_with(self);
        }
    }

    fn visit_stmt(&mut self, stmt: &swc_ecma_ast::Stmt) {
        if self.comments.is_some() {
            self.stmt_spans.push(stmt.span());
            stmt.visit_children_with(self);
            self.stmt_spans.pop();
        } else {
            stmt.visit_children_with(self);
        }
    }

    fn visit_import_decl(&mut self, import: &swc_ecma_ast::ImportDecl) {
        if self.is_dpdm_ignored(import.span, false) {
            return;
        }
        let request = import.src.value.to_string();
        if !self.collect_symbol {
            self.push_dep(request, DependencyKind::StaticImport);
            return;
        }
        self.push_dep(request.clone(), DependencyKind::StaticImport);

        for specifier in &import.specifiers {
            match specifier {
                ImportSpecifier::Named(named) => {
                    let local_atom = named.local.sym.clone();
                    let imported = match &named.imported {
                        Some(ModuleExportName::Ident(ident)) => ident.sym.to_string(),
                        Some(ModuleExportName::Str(s)) => s.value.to_string(),
                        None => local_atom.to_string(),
                    };
                    self.add_import(local_atom, imported, request.clone());
                }
                ImportSpecifier::Default(default) => {
                    self.add_import(
                        default.local.sym.clone(),
                        "default".to_string(),
                        request.clone(),
                    );
                }
                ImportSpecifier::Namespace(ns) => {
                    self.add_import(ns.local.sym.clone(), "*".to_string(), request.clone());
                }
            }
        }
    }

    fn visit_call_expr(&mut self, expr: &swc_ecma_ast::CallExpr) {
        if let Callee::Import(_) = &expr.callee {
            if let Some(arg) = expr.args.first() {
                if let swc_ecma_ast::Expr::Lit(swc_ecma_ast::Lit::Str(ref s)) = *arg.expr {
                    if !self.is_dpdm_ignored(expr.span, true) {
                        let request = s.value.to_string();
                        if !self.skip_dynamic_imports {
                            self.push_dep(request.clone(), DependencyKind::DynamicImport);
                        }

                        if self.collect_symbol {
                            let id = if let Some(&existing_id) =
                                self.dynamic_import_expr_to_id_map.get(&request)
                            {
                                existing_id
                            } else {
                                let new_id = self.next_import_id;
                                self.next_import_id += 1;
                                self.dynamic_import_expr_to_id_map
                                    .insert(request.clone(), new_id);
                                let local_str = format!("__dynamic_import_{}", new_id);
                                self.import_local_map
                                    .entry(Atom::from(local_str.as_str()))
                                    .or_default()
                                    .push(new_id);
                                self.imports.push(ImportSymbol {
                                    id: new_id,
                                    local: local_str,
                                    imported: "*".to_string(),
                                    source: request,
                                });
                                new_id
                            };
                            let _ = id;
                        }
                    }
                }
            }
        }

        if let swc_ecma_ast::Callee::Expr(ref callee_expr) = expr.callee {
            if let swc_ecma_ast::Expr::Ident(ref ident) = &**callee_expr {
                if ident.sym == *"require" {
                    if let Some(arg) = expr.args.first() {
                        if let swc_ecma_ast::Expr::Lit(swc_ecma_ast::Lit::Str(ref s)) = *arg.expr {
                            if !self.is_dpdm_ignored(expr.span, true) {
                                self.push_dep(s.value.to_string(), DependencyKind::CommonJS);
                            }
                        }
                    }
                }
            }
        }
        expr.visit_children_with(self);
    }

    fn visit_export_all(&mut self, node: &swc_ecma_ast::ExportAll) {
        if self.is_dpdm_ignored(node.span, false) {
            return;
        }
        let request = node.src.value.to_string();
        if self.collect_symbol {
            self.push_dep(request.clone(), DependencyKind::StaticExport);
            self.exports.push(ExportSymbol {
                local: "*".to_string(),
                exported: "*".to_string(),
                reexport_source: Some(request),
                depends_on: vec![],
            });
        } else {
            self.push_dep(request, DependencyKind::StaticExport);
        }
    }

    fn visit_var_decl(&mut self, var: &swc_ecma_ast::VarDecl) {
        if !self.collect_symbol {
            return var.visit_children_with(self);
        }
        if self.skip_next_var_decl {
            self.skip_next_var_decl = false;
            return var.visit_children_with(self);
        }

        for decl in &var.decls {
            let local = match &decl.name {
                Pat::Ident(binding) => binding.id.sym.clone(),
                Pat::Object(_) | Pat::Array(_) => Atom::from("<destructured>"),
                _ => Atom::from("<unknown>"),
            };

            let used_idents = if let Some(init) = &decl.init {
                self.collect_idents_from(init)
            } else {
                Vec::new()
            };

            self.local_symbol_map.insert(local, used_idents);
        }
        var.visit_children_with(self);
    }

    fn visit_fn_decl(&mut self, func: &swc_ecma_ast::FnDecl) {
        if !self.collect_symbol {
            return func.visit_children_with(self);
        }
        if self.skip_next_fn_decl {
            self.skip_next_fn_decl = false;
            return func.visit_children_with(self);
        }

        let local = func.ident.sym.clone();
        let used_idents = self.collect_idents_from(&func.function);
        self.local_symbol_map.insert(local, used_idents);

        func.visit_children_with(self);
    }

    fn visit_class_decl(&mut self, class: &swc_ecma_ast::ClassDecl) {
        if !self.collect_symbol {
            return class.visit_children_with(self);
        }
        if self.skip_next_class_decl {
            self.skip_next_class_decl = false;
            return class.visit_children_with(self);
        }

        let local = class.ident.sym.clone();
        let used_idents = self.collect_idents_from(&class.class);
        self.local_symbol_map.insert(local, used_idents);

        class.visit_children_with(self);
    }

    fn visit_named_export(&mut self, export: &swc_ecma_ast::NamedExport) {
        if export.src.is_some() && self.is_dpdm_ignored(export.span, false) {
            return;
        }

        let request = export.src.as_ref().map(|src| src.value.to_string());

        if let Some(req) = &request {
            self.push_dep(req.clone(), DependencyKind::StaticExport);
        }

        if !self.collect_symbol {
            return;
        }

        for specifier in &export.specifiers {
            match specifier {
                swc_ecma_ast::ExportSpecifier::Named(named) => {
                    let (local_atom, local_str) = match &named.orig {
                        swc_ecma_ast::ModuleExportName::Ident(ident) => {
                            (ident.sym.clone(), ident.sym.to_string())
                        }
                        swc_ecma_ast::ModuleExportName::Str(s) => {
                            (s.value.clone(), s.value.to_string())
                        }
                    };
                    let exported = match &named.exported {
                        Some(ModuleExportName::Ident(ident)) => ident.sym.to_string(),
                        Some(ModuleExportName::Str(s)) => s.value.to_string(),
                        None => local_str.clone(),
                    };

                    let depends_on = if request.is_some() {
                        vec![]
                    } else {
                        self.find_import_ids(&local_atom)
                    };

                    self.exports.push(ExportSymbol {
                        local: local_str,
                        exported,
                        reexport_source: request.clone(),
                        depends_on,
                    });
                }
                swc_ecma_ast::ExportSpecifier::Default(_) => {}
                swc_ecma_ast::ExportSpecifier::Namespace(ns) => {
                    let exported = match &ns.name {
                        swc_ecma_ast::ModuleExportName::Ident(ident) => ident.sym.to_string(),
                        swc_ecma_ast::ModuleExportName::Str(s) => s.value.to_string(),
                    };
                    self.exports.push(ExportSymbol {
                        local: "*".to_string(),
                        exported,
                        reexport_source: request.clone(),
                        depends_on: vec![],
                    });
                }
            }
        }
    }

    fn visit_export_decl(&mut self, export: &ExportDecl) {
        if !self.collect_symbol {
            return export.visit_children_with(self);
        }

        match &export.decl {
            Decl::Class(class) => {
                let local_atom = class.ident.sym.clone();
                let used_idents = self.collect_idents_from(class);
                let depends_on = self.find_unique_import_ids_recursive(&used_idents);
                self.local_symbol_map.insert(local_atom.clone(), used_idents);

                let local = local_atom.to_string();
                self.exports.push(ExportSymbol {
                    local: local.clone(),
                    exported: local,
                    reexport_source: None,
                    depends_on,
                });
                self.skip_next_class_decl = true;
            }
            Decl::Fn(func) => {
                let local_atom = func.ident.sym.clone();
                let used_idents = self.collect_idents_from(func);
                let depends_on = self.find_unique_import_ids_recursive(&used_idents);
                self.local_symbol_map.insert(local_atom.clone(), used_idents);

                let local = local_atom.to_string();
                self.exports.push(ExportSymbol {
                    local: local.clone(),
                    exported: local,
                    reexport_source: None,
                    depends_on,
                });
                self.skip_next_fn_decl = true;
            }
            Decl::Var(var) => {
                for decl in &var.decls {
                    let local_atom = match &decl.name {
                        Pat::Ident(binding) => binding.id.sym.clone(),
                        Pat::Object(_) | Pat::Array(_) => Atom::from("<destructured>"),
                        _ => Atom::from("<unknown>"),
                    };

                    let used_idents = if let Some(init) = &decl.init {
                        self.collect_idents_from(init)
                    } else {
                        Vec::new()
                    };

                    self.local_symbol_map.insert(local_atom.clone(), used_idents);
                    let mut depends_on =
                        self.find_unique_import_ids_recursive(&[local_atom.clone()]);

                    if let Some(init) = &decl.init {
                        depends_on.extend(self.collect_dynamic_import_ids(init));
                    }
                    let local = local_atom.to_string();
                    self.exports.push(ExportSymbol {
                        local: local.clone(),
                        exported: local,
                        reexport_source: None,
                        depends_on,
                    });
                }
                self.skip_next_var_decl = true;
            }
            _ => {}
        }

        export.visit_children_with(self);
    }

    fn visit_export_default_decl(&mut self, export: &swc_ecma_ast::ExportDefaultDecl) {
        if !self.collect_symbol {
            return export.visit_children_with(self);
        }
        let local_atom = match &export.decl {
            swc_ecma_ast::DefaultDecl::Class(class) => class
                .ident
                .as_ref()
                .map(|id| id.sym.clone())
                .unwrap_or_else(|| Atom::from("default")),
            swc_ecma_ast::DefaultDecl::Fn(func) => func
                .ident
                .as_ref()
                .map(|id| id.sym.clone())
                .unwrap_or_else(|| Atom::from("default")),
            swc_ecma_ast::DefaultDecl::TsInterfaceDecl(_) => Atom::from("default"),
        };

        let used_idents = self.collect_idents_from(&export.decl);
        let depends_on = self.find_unique_import_ids_recursive(&used_idents);
        self.local_symbol_map.insert(local_atom.clone(), used_idents);

        self.exports.push(ExportSymbol {
            local: local_atom.to_string(),
            exported: "default".to_string(),
            reexport_source: None,
            depends_on,
        });
        export.visit_children_with(self);
    }

    fn visit_export_default_expr(&mut self, export: &swc_ecma_ast::ExportDefaultExpr) {
        if !self.collect_symbol {
            return export.visit_children_with(self);
        }

        let used_idents = self.collect_idents_from(&export.expr);
        let depends_on = self.find_unique_import_ids_recursive(&used_idents);

        self.exports.push(ExportSymbol {
            local: "default".to_string(),
            exported: "default".to_string(),
            reexport_source: None,
            depends_on,
        });

        export.visit_children_with(self);
    }
}

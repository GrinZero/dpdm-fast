use swc_core::ecma::ast::*;
use swc_core::ecma::visit::VisitMut;

pub struct StripTypeOnlyImports;

impl VisitMut for StripTypeOnlyImports {
    fn visit_mut_module_items(&mut self, items: &mut Vec<ModuleItem>) {
        items.retain_mut(|item| match item {
            ModuleItem::ModuleDecl(ModuleDecl::Import(import_decl)) => {
                if import_decl.type_only {
                    return false;
                }
                // 原本没有 specifiers 的是副作用导入（如 `import './a'`），必须保留
                if import_decl.specifiers.is_empty() {
                    return true;
                }
                import_decl.specifiers.retain(|s| match s {
                    ImportSpecifier::Named(named) => !named.is_type_only,
                    _ => true,
                });
                !import_decl.specifiers.is_empty()
            }
            ModuleItem::ModuleDecl(ModuleDecl::ExportNamed(export_named)) => {
                if export_named.type_only {
                    return false;
                }
                if export_named.specifiers.is_empty() {
                    return true;
                }
                export_named.specifiers.retain(|s| match s {
                    ExportSpecifier::Named(named) => !named.is_type_only,
                    _ => true,
                });
                !export_named.specifiers.is_empty()
            }
            ModuleItem::ModuleDecl(ModuleDecl::ExportAll(export_all)) => !export_all.type_only,
            _ => true,
        });
    }
}

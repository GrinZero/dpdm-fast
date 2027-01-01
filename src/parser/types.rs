use crate::parser::consts::DependencyKind;
pub use crate::utils::progress::Progress;
use regex::Regex;
use serde::{self, Serializer};
use std::{collections::HashMap, path::PathBuf, sync::Arc};

fn serialize_regex<S>(regex: &Regex, serializer: S) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    serializer.serialize_str(&regex.to_string())
}

#[derive(Clone)]
pub struct ProgressCallback(pub Arc<dyn Fn(&str, &str) + Send + Sync>);

impl ProgressCallback {
    pub fn new<F>(f: F) -> Self
    where
        F: Fn(&str, &str) + Send + Sync + 'static,
    {
        Self(Arc::new(f))
    }

    #[inline]
    pub fn emit(&self, event: &str, target: &str) {
        (self.0)(event, target);
    }
}

impl std::fmt::Debug for ProgressCallback {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ProgressCallback(..)")
    }
}

#[derive(Debug, Clone, serde::Serialize)]
pub enum IsModule {
    Bool(bool),
    Unknown,
}

#[derive(Debug, serde::Serialize, Clone)]
pub struct ParseOptions {
    pub cwd: String,
    pub context: String,
    pub extensions: Vec<String>,
    pub js: Vec<String>,
    #[serde(serialize_with = "serialize_regex")]
    pub include: Regex,
    #[serde(serialize_with = "serialize_regex")]
    pub exclude: Regex,
    pub tsconfig: Option<String>,
    #[serde(skip)]
    pub tsconfig_is_explicit: Option<bool>,
    #[serde(skip)]
    pub progress: Option<Progress>,
    #[serde(skip)]
    pub on_progress: Option<ProgressCallback>,

    pub symbol: bool,
    pub transform: bool,
    pub skip_dynamic_imports: bool,
    pub is_module: IsModule, // 是否是 ESM 模块
}

impl Default for ParseOptions {
    fn default() -> Self {
        let current_dir = std::env::current_dir()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        Self {
            cwd: current_dir,
            context: String::new(),
            extensions: vec![
                "".to_string(),
                ".ts".to_string(),
                ".tsx".to_string(),
                ".mjs".to_string(),
                ".js".to_string(),
                ".jsx".to_string(),
                ".json".to_string(),
            ],
            js: vec![
                ".ts".to_string(),
                ".tsx".to_string(),
                ".mjs".to_string(),
                ".js".to_string(),
                ".jsx".to_string(),
            ],
            include: Regex::new(".*").unwrap(),
            exclude: Regex::new("node_modules").unwrap(),
            tsconfig: None,
            tsconfig_is_explicit: None,
            progress: None,
            on_progress: None,
            symbol: false,
            transform: false,
            skip_dynamic_imports: false,
            is_module: IsModule::Unknown,
        }
    }
}

#[derive(Debug, serde::Serialize, Clone)]
pub struct Dependency {
    pub issuer: String,
    pub request: String,
    pub kind: DependencyKind,
    pub id: Option<String>,
}

#[derive(Debug, serde::Serialize, Clone)]
pub struct ImportSymbol {
    pub id: usize,
    pub local: String,    // 本地变量名
    pub imported: String, // 从外部导入的符号名（对于 default/namespace 特别标记）
    pub source: String,   // 来源模块
}

#[derive(Debug, serde::Serialize, Clone)]
pub struct ExportSymbol {
    pub local: String,                   // 本地符号名
    pub exported: String,                // 导出的符号名
    pub reexport_source: Option<String>, // 如果是 re-export，标记源模块
    pub depends_on: Vec<usize>,
}

pub type DependencyTree = HashMap<String, Arc<Option<Vec<Dependency>>>>;

#[derive(Debug, serde::Serialize, Clone)]
pub struct SymbolNode {
    pub exports: Vec<ExportSymbol>,
    pub imports: Vec<ImportSymbol>,
}
pub type SymbolTree = HashMap<String, Arc<Option<SymbolNode>>>;

#[derive(Debug, Clone)]
pub struct Alias {
    pub root: PathBuf,
    pub paths: HashMap<String, Vec<String>>,
}

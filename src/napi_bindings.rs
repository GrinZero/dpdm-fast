use crate::config::{find_config_file as rs_find_config_file, load_config as rs_load_config};
use crate::node_resolve::lib::resolve_from;
use crate::node_resolve::node_builtins::is_builtin;
use crate::parser::consts::DependencyKind;
use crate::parser::parser::try_parse_dependency_tree_sync;
use crate::parser::types::{Dependency, DependencyTree, IsModule, ParseOptions, ProgressCallback};
use crate::utils::fs_cache::FsCache;
use crate::utils::options::try_normalize_options;
use crate::utils::path::{join_paths, normalize_slashes, relative_path};
use crate::utils::pretty::{
    pretty_circular as rs_pretty_circular, pretty_tree as rs_pretty_tree,
    pretty_warning as rs_pretty_warning,
};
use crate::utils::resolver::FastResolver;
use crate::utils::shorten::shorten_tree as rs_shorten_tree;
use crate::utils::tree::{
    canonical_tree_keys, get_package_name as rs_get_package_name,
    group_circulars_by_package as rs_group_circulars_by_package,
    group_dependency_tree_by_package as rs_group_dependency_tree_by_package,
    group_entries_by_package as rs_group_entries_by_package,
    parse_dependents as rs_parse_dependents, parse_warnings_with_dependents,
    try_parse_circular_ordered, unique_circulars as rs_unique_circulars, SkippedImport,
    WarningOptions,
};
use napi::bindgen_prelude::*;
use napi::threadsafe_function::{ErrorStrategy, ThreadsafeFunction, ThreadsafeFunctionCallMode};
use napi::{JsFunction, JsObject, JsString, JsUnknown, Ref, Task, ValueType};
use napi_derive::napi;
use parking_lot::Mutex;
use regex::Regex;
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[napi(object)]
#[derive(Default)]
pub struct NativeParseOptions {
    pub cwd: Option<String>,
    pub context: Option<String>,
    pub extensions: Option<Vec<String>>,
    pub js: Option<Vec<String>>,
    pub include: Option<String>,
    pub exclude: Option<String>,
    pub tsconfig: Option<String>,
    pub transform: Option<bool>,
    pub symbol: Option<bool>,
    pub skip_dynamic_imports: Option<bool>,
    pub enable_comments: Option<bool>,
}

#[napi(object)]
pub struct NativeNormalizedOptions {
    pub cwd: String,
    pub context: String,
    pub extensions: Vec<String>,
    pub js: Vec<String>,
    pub include: String,
    pub exclude: String,
    pub tsconfig: Option<String>,
    pub transform: bool,
    pub skip_dynamic_imports: bool,
    pub enable_comments: bool,
}

fn build_regex(pattern: Option<&str>, default_pat: &str, name: &str) -> Result<Regex> {
    let raw = pattern.unwrap_or(default_pat);
    // Match JS empty regex or explicit never-match sentinel
    if raw.is_empty() {
        return Regex::new(".*").map_err(|e| Error::from_reason(format!("Invalid {}: {}", name, e)));
    }
    Regex::new(raw).map_err(|e| Error::from_reason(format!("Invalid {} regexp \"{}\": {}", name, raw, e)))
}

fn to_rust_parse_options(opts: &NativeParseOptions) -> Result<ParseOptions> {
    let mut base = ParseOptions::default();
    if let Some(ref cwd) = opts.cwd {
        base.cwd = cwd.clone();
    }
    if let Some(ref context) = opts.context {
        base.context = context.clone();
    }
    if let Some(ref extensions) = opts.extensions {
        base.extensions = extensions.clone();
    }
    if let Some(ref js) = opts.js {
        base.js = js.clone();
    }
    if let Some(ref include) = opts.include {
        base.include = build_regex(Some(include.as_str()), ".*", "include")?;
    }
    if let Some(ref exclude) = opts.exclude {
        if exclude == "$." || exclude == "a^" {
            base.exclude = Regex::new("a^").unwrap();
        } else {
            base.exclude = build_regex(Some(exclude.as_str()), "node_modules", "exclude")?;
        }
    }
    base.tsconfig = opts.tsconfig.clone();
    if let Some(transform) = opts.transform {
        base.transform = transform;
    }
    if let Some(symbol) = opts.symbol {
        base.symbol = symbol;
    }
    if let Some(skip) = opts.skip_dynamic_imports {
        base.skip_dynamic_imports = skip;
    }
    if let Some(enable_comments) = opts.enable_comments {
        base.enable_comments = enable_comments;
    }
    base.is_module = IsModule::Unknown;
    Ok(base)
}

#[inline]
fn kind_to_str(kind: &DependencyKind) -> &'static str {
    match kind {
        DependencyKind::CommonJS => "CommonJS",
        DependencyKind::StaticImport => "StaticImport",
        DependencyKind::DynamicImport => "DynamicImport",
        DependencyKind::StaticExport => "StaticExport",
    }
}

#[inline]
fn str_to_kind(s: &str) -> Result<DependencyKind> {
    match s {
        "CommonJS" => Ok(DependencyKind::CommonJS),
        "StaticImport" => Ok(DependencyKind::StaticImport),
        "DynamicImport" => Ok(DependencyKind::DynamicImport),
        "StaticExport" => Ok(DependencyKind::StaticExport),
        other => Err(Error::from_reason(format!(
            "Unknown DependencyKind \"{}\"",
            other
        ))),
    }
}

fn dep_to_js_object(env: &Env, dep: &Dependency) -> Result<JsObject> {
    let mut obj = env.create_object()?;
    obj.set_named_property("issuer", dep.issuer.as_str())?;
    obj.set_named_property("request", dep.request.as_str())?;
    obj.set_named_property("kind", kind_to_str(&dep.kind))?;
    match &dep.id {
        Some(id) => obj.set_named_property("id", id.as_str())?,
        None => obj.set_named_property("id", env.get_null()?)?,
    }
    Ok(obj)
}

fn tree_to_js_object_with_keys(
    env: &Env,
    tree: &DependencyTree,
    keys: &[&str],
) -> Result<JsObject> {
    let mut out = env.create_object()?;
    for &key in keys {
        match tree[key].as_ref() {
            None => {
                out.set_named_property(key, env.get_null()?)?;
            }
            Some(deps) => {
                let mut arr = env.create_array_with_length(deps.len())?;
                for (i, dep) in deps.iter().enumerate() {
                    arr.set_element(i as u32, dep_to_js_object(env, dep)?)?;
                }
                out.set_named_property(key, arr)?;
            }
        }
    }
    Ok(out)
}

fn tree_to_js_object(env: &Env, tree: &DependencyTree) -> Result<JsObject> {
    let keys = canonical_tree_keys(tree, &[]);
    tree_to_js_object_with_keys(env, tree, &keys)
}

fn tree_to_js_object_ordered(
    env: &Env,
    tree: &DependencyTree,
    entries: &[String],
) -> Result<JsObject> {
    let keys = canonical_tree_keys(tree, entries);
    tree_to_js_object_with_keys(env, tree, &keys)
}

fn js_object_to_dep(obj: &JsObject) -> Result<Dependency> {
    let issuer: String = obj.get_named_property("issuer")?;
    let request: String = obj.get_named_property("request")?;
    let kind_str: String = obj.get_named_property("kind")?;
    let id_val: JsUnknown = obj.get_named_property("id")?;
    let id = match id_val.get_type()? {
        ValueType::Null | ValueType::Undefined => None,
        ValueType::String => Some(id_val.coerce_to_string()?.into_utf8()?.into_owned()?),
        _ => {
            return Err(Error::from_reason(
                "Dependency.id must be a string or null",
            ))
        }
    };
    Ok(Dependency {
        issuer,
        request,
        kind: str_to_kind(&kind_str)?,
        id,
    })
}

fn js_object_to_ordered_tree(obj: &JsObject) -> Result<Vec<(String, Option<Vec<Dependency>>)>> {
    let keys_arr = obj.get_property_names()?;
    let len = keys_arr.get_array_length()?;
    let mut entries = Vec::with_capacity(len as usize);
    for i in 0..len {
        let key_js: JsString = keys_arr.get_element(i)?;
        let key = key_js.into_utf8()?.into_owned()?;
        let val: JsUnknown = obj.get_named_property(&key)?;
        match val.get_type()? {
            ValueType::Null | ValueType::Undefined => {
                entries.push((key, None));
            }
            ValueType::Object => {
                let arr: JsObject = unsafe { val.cast() };
                if !arr.is_array()? {
                    return Err(Error::from_reason(format!(
                        "DependencyTree[\"{}\"] must be an array or null",
                        key
                    )));
                }
                let dep_len = arr.get_array_length()?;
                let mut deps = Vec::with_capacity(dep_len as usize);
                for j in 0..dep_len {
                    let dep_obj: JsObject = arr.get_element(j)?;
                    deps.push(js_object_to_dep(&dep_obj)?);
                }
                entries.push((key, Some(deps)));
            }
            _ => {
                return Err(Error::from_reason(format!(
                    "DependencyTree[\"{}\"] must be an array or null",
                    key
                )));
            }
        }
    }
    Ok(entries)
}

fn js_object_to_tree(obj: &JsObject) -> Result<DependencyTree> {
    let ordered = js_object_to_ordered_tree(obj)?;
    let mut tree = HashMap::with_capacity(ordered.len());
    for (k, v) in ordered {
        tree.insert(k, Arc::new(v));
    }
    Ok(tree)
}

struct ProgressBridge {
    queue: Arc<Mutex<VecDeque<(String, String)>>>,
    cb_ref: Arc<Mutex<Option<Ref<()>>>>,
    tsfn: Option<ThreadsafeFunction<(), ErrorStrategy::Fatal>>,
}

impl ProgressBridge {
    fn drain_on_main_thread(&self, env: &Env) -> Result<()> {
        let mut events = Vec::new();
        {
            let mut q = self.queue.lock();
            while let Some(ev) = q.pop_front() {
                events.push(ev);
            }
        }
        if events.is_empty() {
            return Ok(());
        }
        let guard = self.cb_ref.lock();
        if let Some(ref cb_ref) = *guard {
            let func: JsFunction = env.get_reference_value(cb_ref)?;
            for (event, target) in events {
                let js_ev = env.create_string(&event)?;
                let js_target = env.create_string(&target)?;
                func.call(None, &[js_ev, js_target])?;
            }
        }
        Ok(())
    }

    fn cleanup(&mut self, env: &Env) {
        self.tsfn.take();
        if let Some(mut cb_ref) = self.cb_ref.lock().take() {
            let _ = cb_ref.unref(*env);
        }
    }
}

pub struct ParseTreeTask {
    entries: Vec<String>,
    options: ParseOptions,
    progress_bridge: Option<ProgressBridge>,
}

impl Task for ParseTreeTask {
    type Output = (DependencyTree, Vec<String>);
    type JsValue = JsObject;

    fn compute(&mut self) -> Result<Self::Output> {
        let res = try_parse_dependency_tree_sync(&self.entries, &self.options)
            .map_err(Error::from_reason)?;
        Ok((res.tree, res.entries))
    }

    fn resolve(&mut self, env: Env, output: Self::Output) -> Result<Self::JsValue> {
        if let Some(mut bridge) = self.progress_bridge.take() {
            let drain_res = bridge.drain_on_main_thread(&env);
            bridge.cleanup(&env);
            drain_res?;
        }
        let (tree, entries) = output;
        tree_to_js_object_ordered(&env, &tree, &entries)
    }

    fn reject(&mut self, env: Env, err: Error) -> Result<Self::JsValue> {
        if let Some(mut bridge) = self.progress_bridge.take() {
            bridge.cleanup(&env);
        }
        Err(err)
    }
}

#[napi(js_name = "parseDependencyTree")]
pub fn parse_dependency_tree_napi(
    env: Env,
    entries: Vec<String>,
    options: Option<NativeParseOptions>,
    on_progress: Option<JsFunction>,
) -> Result<AsyncTask<ParseTreeTask>> {
    let native_opts = options.unwrap_or_default();
    let mut rs_opts = to_rust_parse_options(&native_opts)?;

    let progress_bridge = if let Some(cb) = on_progress {
        let queue: Arc<Mutex<VecDeque<(String, String)>>> = Arc::new(Mutex::new(VecDeque::new()));
        let cb_ref = Arc::new(Mutex::new(Some(env.create_reference(cb)?)));

        let drain_queue = Arc::clone(&queue);
        let drain_ref = Arc::clone(&cb_ref);
        let drain_fn = env.create_function_from_closure("dpdmProgressDrain", move |ctx| {
            let mut events = Vec::new();
            {
                let mut q = drain_queue.lock();
                while let Some(ev) = q.pop_front() {
                    events.push(ev);
                }
            }
            if !events.is_empty() {
                let guard = drain_ref.lock();
                if let Some(ref r) = *guard {
                    let func: JsFunction = ctx.env.get_reference_value(r)?;
                    for (ev, target) in events {
                        let js_ev = ctx.env.create_string(&ev)?;
                        let js_target = ctx.env.create_string(&target)?;
                        let _ = func.call(None, &[js_ev, js_target]);
                    }
                }
            }
            ctx.env.get_undefined()
        })?;

        let tsfn: ThreadsafeFunction<(), ErrorStrategy::Fatal> =
            drain_fn.create_threadsafe_function(0, |_ctx| Ok(Vec::<JsUnknown>::new()))?;

        let q_worker = Arc::clone(&queue);
        let tsfn_worker = tsfn.clone();
        rs_opts.on_progress = Some(ProgressCallback::new(move |ev, target| {
            q_worker
                .lock()
                .push_back((ev.to_string(), target.to_string()));
            let _ = tsfn_worker.call((), ThreadsafeFunctionCallMode::NonBlocking);
        }));

        Some(ProgressBridge {
            queue,
            cb_ref,
            tsfn: Some(tsfn),
        })
    } else {
        None
    };

    Ok(AsyncTask::new(ParseTreeTask {
        entries,
        options: rs_opts,
        progress_bridge,
    }))
}

#[napi(js_name = "normalizeOptions")]
pub fn normalize_options_napi(
    options: Option<NativeParseOptions>,
) -> Result<NativeNormalizedOptions> {
    let native_opts = options.unwrap_or_default();
    let rs_opts = to_rust_parse_options(&native_opts)?;
    let normalized = try_normalize_options(Some(rs_opts)).map_err(Error::from_reason)?;
    Ok(NativeNormalizedOptions {
        cwd: normalized.cwd,
        context: normalized.context,
        extensions: normalized.extensions,
        js: normalized.js,
        include: normalized.include.to_string(),
        exclude: normalized.exclude.to_string(),
        tsconfig: normalized.tsconfig,
        transform: normalized.transform,
        skip_dynamic_imports: normalized.skip_dynamic_imports,
        enable_comments: normalized.enable_comments,
    })
}

#[napi(js_name = "globFiles")]
pub fn glob_files_napi(pattern: String, cwd: String) -> Result<Vec<String>> {
    let normalized = normalize_slashes(&pattern);
    let cwd_path = Path::new(&cwd);
    let is_abs = Path::new(&normalized).is_absolute();
    let has_glob_meta =
        normalized.contains('*') || normalized.contains('?') || normalized.contains('[');

    let matched_paths: Vec<PathBuf> = if !has_glob_meta {
        let direct = if is_abs {
            PathBuf::from(&normalized)
        } else {
            join_paths(&[cwd_path, Path::new(&normalized)])
        };
        if direct.exists() {
            vec![direct]
        } else {
            Vec::new()
        }
    } else {
        let full_pattern = if is_abs {
            normalized.clone()
        } else {
            let joined = join_paths(&[cwd_path, Path::new(&normalized)]);
            normalize_slashes(&joined.to_string_lossy())
        };
        let mut out: Vec<PathBuf> = match glob::glob(&full_pattern) {
            Ok(paths) => paths.filter_map(std::result::Result::ok).collect(),
            Err(e) => return Err(Error::from_reason(format!("Invalid glob pattern: {}", e))),
        };
        out.sort();
        out
    };

    let results = matched_paths
        .into_iter()
        .map(|p| {
            if is_abs {
                normalize_slashes(&p.to_string_lossy())
            } else {
                relative_path(&cwd, &p)
            }
        })
        .collect();
    Ok(results)
}

fn nodenext_ts_fallbacks(stem: &str) -> Option<(&str, &'static [&'static str])> {
    if let Some(base) = stem.strip_suffix(".js") {
        Some((base, &[".ts", ".tsx"]))
    } else if let Some(base) = stem.strip_suffix(".jsx") {
        Some((base, &[".tsx", ".ts"]))
    } else if let Some(base) = stem.strip_suffix(".mjs") {
        Some((base, &[".mts"]))
    } else if let Some(base) = stem.strip_suffix(".cjs") {
        Some((base, &[".cts"]))
    } else {
        None
    }
}

fn append_suffix_sync(request: &str, extensions: &[String]) -> Option<String> {
    for ext in extensions {
        let candidate = format!("{}{}", request, ext);
        if let Ok(meta) = fs::metadata(&candidate) {
            if meta.is_file() {
                return Some(candidate);
            }
        }
    }
    if let Some((base, fallbacks)) = nodenext_ts_fallbacks(request) {
        for fb in fallbacks {
            let candidate = format!("{}{}", base, fb);
            if let Ok(meta) = fs::metadata(&candidate) {
                if meta.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    if let Ok(meta) = fs::metadata(request) {
        if meta.is_dir() {
            let index_path = Path::new(request).join("index");
            return append_suffix_sync(&index_path.to_string_lossy(), extensions);
        }
    }
    None
}

fn simple_resolver_sync(context: &str, request: &str, extensions: &[String]) -> Option<String> {
    if Path::new(request).is_absolute() {
        return append_suffix_sync(request, extensions);
    }
    if request.starts_with('.') {
        let new_path = join_paths(&[Path::new(context), Path::new(request)]);
        return append_suffix_sync(&new_path.to_string_lossy(), extensions);
    }
    if is_builtin(request) {
        return Some(request.to_string());
    }

    let base_dir = PathBuf::from(context);
    let pkg_path = Path::new(request)
        .join("package.json")
        .to_string_lossy()
        .into_owned();
    if let Ok(resolved_path) = resolve_from(&pkg_path, base_dir.clone()) {
        if let Ok(raw) = fs::read_to_string(&resolved_path) {
            if let Ok(pkg_json) = serde_json::from_str::<serde_json::Value>(&raw) {
                if let Some(entry) = pkg_json
                    .get("module")
                    .or_else(|| pkg_json.get("main"))
                    .and_then(|v| v.as_str())
                {
                    if let Some(parent_path) = resolved_path.parent() {
                        let id = join_paths(&[parent_path, Path::new(entry)]);
                        if let Some(found) = append_suffix_sync(&id.to_string_lossy(), extensions) {
                            return Some(found);
                        }
                    }
                }
            }
        }
    }

    if let Ok(resolved_path) = resolve_from(request, base_dir) {
        return Some(resolved_path.to_string_lossy().into_owned());
    }
    None
}

#[napi(js_name = "appendSuffix")]
pub fn append_suffix_napi(request: String, extensions: Vec<String>) -> Option<String> {
    append_suffix_sync(&request, &extensions)
}

#[napi(js_name = "simpleResolver")]
pub fn simple_resolver_napi(
    context: String,
    request: String,
    extensions: Vec<String>,
) -> Option<String> {
    simple_resolver_sync(&context, &request, &extensions)
}

#[napi]
pub struct NativeCachedResolver {
    inner: FastResolver,
}

#[napi]
impl NativeCachedResolver {
    #[napi(constructor)]
    pub fn new() -> Self {
        let fs_cache = Arc::new(FsCache::new());
        Self {
            inner: FastResolver::new(fs_cache, None),
        }
    }

    #[napi]
    pub fn resolve(
        &self,
        context: String,
        request: String,
        extensions: Vec<String>,
    ) -> Option<String> {
        self.inner.resolve(Path::new(&context), &request, &extensions)
    }
}

#[napi(js_name = "shortenTree")]
pub fn shorten_tree_napi(env: Env, context: String, tree: JsObject) -> Result<JsObject> {
    let rs_tree = js_object_to_tree(&tree)?;
    let shortened = rs_shorten_tree(&context, &rs_tree);
    tree_to_js_object(&env, &shortened)
}

#[napi(js_name = "getPackageName")]
pub fn get_package_name_napi(context: String, id: String) -> Option<String> {
    rs_get_package_name(&context, &id)
}

#[napi(js_name = "groupDependencyTreeByPackage")]
pub fn group_dependency_tree_by_package_napi(
    env: Env,
    tree: JsObject,
    context: String,
) -> Result<JsObject> {
    let rs_tree = js_object_to_tree(&tree)?;
    let grouped = rs_group_dependency_tree_by_package(&rs_tree, &context);
    tree_to_js_object(&env, &grouped)
}

#[napi(js_name = "groupEntriesByPackage")]
pub fn group_entries_by_package_napi(entries: Vec<String>, context: String) -> Vec<String> {
    rs_group_entries_by_package(&entries, &context)
}

#[napi(js_name = "uniqueCirculars")]
pub fn unique_circulars_napi(circulars: Vec<Vec<String>>) -> Vec<Vec<String>> {
    rs_unique_circulars(circulars)
}

#[napi(js_name = "groupCircularsByPackage")]
pub fn group_circulars_by_package_napi(
    circulars: Vec<Vec<String>>,
    context: String,
) -> Vec<Vec<String>> {
    rs_group_circulars_by_package(&circulars, &context)
}

#[napi(js_name = "parseCircular")]
pub fn parse_circular_napi(
    tree: JsObject,
    skip_dynamic_imports: Option<bool>,
    skip_imports: Option<Vec<Vec<String>>>,
) -> Result<Vec<Vec<String>>> {
    let ordered = js_object_to_ordered_tree(&tree)?;
    let skip_dyn = skip_dynamic_imports.unwrap_or(false);
    let skipped: Vec<SkippedImport> = skip_imports
        .unwrap_or_default()
        .into_iter()
        .filter_map(|pair| {
            let mut it = pair.into_iter();
            let a = it.next()?;
            let b = it.next()?;
            Some((a, b))
        })
        .collect();
    try_parse_circular_ordered(&ordered, skip_dyn, &skipped).map_err(Error::from_reason)
}

#[napi(js_name = "parseDependents")]
pub fn parse_dependents_napi(tree: JsObject) -> Result<HashMap<String, Vec<String>>> {
    let rs_tree = js_object_to_tree(&tree)?;
    Ok(rs_parse_dependents(&rs_tree))
}

#[napi(js_name = "parseWarnings")]
pub fn parse_warnings_napi(
    tree: JsObject,
    dependents: Option<HashMap<String, Vec<String>>>,
    ignore_miss_patterns: Option<Vec<String>>,
    ignore_skip_patterns: Option<Vec<String>>,
) -> Result<Vec<String>> {
    let rs_tree = js_object_to_tree(&tree)?;
    let ignore_miss_warnings = ignore_miss_patterns
        .unwrap_or_default()
        .into_iter()
        .map(|p| {
            Regex::new(&p)
                .map_err(|e| Error::from_reason(format!("Invalid ignoreMissWarnings \"{}\": {}", p, e)))
        })
        .collect::<Result<Vec<_>>>()?;
    let ignore_skip_warnings = ignore_skip_patterns
        .unwrap_or_default()
        .into_iter()
        .map(|p| {
            Regex::new(&p)
                .map_err(|e| Error::from_reason(format!("Invalid ignoreSkipWarnings \"{}\": {}", p, e)))
        })
        .collect::<Result<Vec<_>>>()?;

    let opts = WarningOptions {
        ignore_miss_warnings,
        ignore_skip_warnings,
    };
    Ok(parse_warnings_with_dependents(
        &rs_tree,
        dependents.as_ref(),
        &opts,
    ))
}

#[napi(js_name = "prettyTree")]
pub fn pretty_tree_napi(
    tree: JsObject,
    entries: Vec<String>,
    prefix: Option<String>,
) -> Result<String> {
    let rs_tree = js_object_to_tree(&tree)?;
    Ok(rs_pretty_tree(
        &rs_tree,
        &entries,
        prefix.as_deref().unwrap_or("  "),
    ))
}

#[napi(js_name = "prettyCircular")]
pub fn pretty_circular_napi(circulars: Vec<Vec<String>>, prefix: Option<String>) -> String {
    rs_pretty_circular(&circulars, prefix.as_deref().unwrap_or("  "))
}

#[napi(js_name = "prettyWarning")]
pub fn pretty_warning_napi(warnings: Vec<String>, prefix: Option<String>) -> String {
    rs_pretty_warning(&warnings, prefix.as_deref().unwrap_or("  "))
}

#[napi(js_name = "findConfigFile")]
pub fn find_config_file_napi(cwd: String) -> Option<String> {
    rs_find_config_file(Path::new(&cwd)).map(|p| p.to_string_lossy().into_owned())
}

#[napi(js_name = "loadConfig")]
pub fn load_config_napi(cwd: String, config_path: Option<String>) -> Result<serde_json::Value> {
    let cfg = rs_load_config(Path::new(&cwd), config_path.as_deref()).map_err(Error::from_reason)?;
    serde_json::to_value(&cfg)
        .map_err(|e| Error::from_reason(format!("Failed to serialize config: {}", e)))
}

#[napi(js_name = "runCli")]
pub fn run_cli_napi(args: Vec<String>) -> i32 {
    if args.is_empty() {
        crate::cli::run_cli(["dpdm"])
    } else {
        crate::cli::run_cli(args)
    }
}

use super::fast_scan::{scan_dependencies, ScanOutcome};
use super::swc_parse::parse_file_with_swc;
use super::types::{Dependency, DependencyTree, IsModule, ParseOptions, SymbolTree};
use crate::node_resolve::node_builtins::is_builtin;
use crate::utils::fs_cache::FsCache;
use crate::utils::options::try_normalize_options;
use crate::utils::path::{join_paths, normalize_slashes};
use crate::utils::resolver::{DirResolveCtx, FastResolver};
use crate::utils::shorten::shorten_path;
use crate::utils::tsconfig::{TsConfigDiagnostic, TsConfigResolver};
use dashmap::DashMap;
use glob::glob;
use memchr::memmem;
use parking_lot::{Condvar, Mutex};
use regex::Regex;
use rustc_hash::FxBuildHasher;
use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Instant;

pub struct ParseResult {
    pub tree: DependencyTree,
    pub symbol_tree: SymbolTree,
    pub entries: Vec<String>,
    pub fs_cache: Arc<FsCache>,
    pub tsconfig_diagnostics: Vec<TsConfigDiagnostic>,
}

enum FastMatcher {
    MatchAll,
    MatchNever,
    Substring(memmem::Finder<'static>),
    Regex(Regex),
}

impl FastMatcher {
    fn from_regex(re: &Regex) -> Self {
        let pat = re.as_str();
        if pat == ".*" {
            return FastMatcher::MatchAll;
        }
        if pat == "a^" {
            return FastMatcher::MatchNever;
        }
        let is_literal = !pat.is_empty()
            && pat.bytes().all(|b| {
                !matches!(
                    b,
                    b'.' | b'^'
                        | b'$'
                        | b'*'
                        | b'+'
                        | b'?'
                        | b'('
                        | b')'
                        | b'['
                        | b']'
                        | b'{'
                        | b'}'
                        | b'|'
                        | b'\\'
                )
            });
        if is_literal {
            let owned = pat.as_bytes().to_vec();
            FastMatcher::Substring(memmem::Finder::new(&owned).into_owned())
        } else {
            FastMatcher::Regex(re.clone())
        }
    }

    #[inline]
    fn is_match(&self, text: &str) -> bool {
        match self {
            FastMatcher::MatchAll => true,
            FastMatcher::MatchNever => false,
            FastMatcher::Substring(finder) => finder.find(text.as_bytes()).is_some(),
            FastMatcher::Regex(re) => re.is_match(text),
        }
    }
}

// Expand comma-separated brace alternatives, e.g. "src/**/*.{ts,tsx}".
// With no brace expression the existing file/glob handling is unchanged.
fn brace_alternatives(pattern: &str) -> Option<impl Iterator<Item = String> + '_> {
    let (prefix, rest) = pattern.split_once('{')?;
    let (choices, suffix) = rest.split_once('}')?;
    if !choices.contains(',') || choices.contains('{') || prefix.rfind('[') > prefix.rfind(']') {
        return None;
    }
    Some(choices.split(',').map(move |choice| format!("{prefix}{choice}{suffix}")))
}

pub fn glob_files(pattern: &str, cwd: &Path) -> Vec<PathBuf> {
    if let Some(alternatives) = brace_alternatives(pattern) {
        let mut pending: Vec<_> = alternatives.take(1025).collect();
        let mut expanded = Vec::new();
        while let Some(next) = pending.pop() {
            if let Some(more) = brace_alternatives(&next).map(|it| it.take(1025).collect::<Vec<_>>()) {
                pending.extend(more);
            } else {
                expanded.push(next);
            }
            if pending.len() + expanded.len() > 1024 {
                // Avoid exponential expansion of many successive groups.
                return Vec::new();
            }
        }
        let mut paths: Vec<_> = expanded.into_iter()
            .flat_map(|p| glob_files_single(&p, cwd))
            .filter(|p| p.exists())
            .collect();
        paths.sort();
        paths.dedup();
        if !paths.is_empty() {
            return paths;
        }
        return glob_files_single(pattern, cwd)
            .into_iter()
            .filter(|p| p.exists())
            .collect();
    }
    glob_files_single(pattern, cwd)
}

fn glob_files_single(pattern: &str, cwd: &Path) -> Vec<PathBuf> {
    let normalized = normalize_slashes(pattern);
    let has_glob_meta =
        normalized.contains('*') || normalized.contains('?') || normalized.contains('[');

    if !has_glob_meta {
        let direct = if Path::new(&normalized).is_absolute() {
            PathBuf::from(&normalized)
        } else {
            join_paths(&[cwd, Path::new(&normalized)])
        };
        return vec![direct];
    }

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

    if matches.is_empty() {
        let direct = if Path::new(&normalized).is_absolute() {
            PathBuf::from(&normalized)
        } else {
            join_paths(&[cwd, Path::new(&normalized)])
        };
        if direct.exists() {
            matches.push(direct);
        }
    }

    matches.sort();
    matches
}

#[inline]
fn is_js_like(id: &str, js_exts: &[String]) -> bool {
    if is_builtin(id) {
        return false;
    }
    let Some(ext) = Path::new(id).extension().and_then(|e| e.to_str()) else {
        return false;
    };
    if ext.is_empty() {
        return false;
    }
    for j in js_exts {
        if let Some(rest) = j.strip_prefix('.') {
            if rest == ext {
                return true;
            }
        } else if j == ext {
            return true;
        }
    }
    false
}

struct FileTask {
    canonical_id: String,
    short_id: String,
}

struct WorkQueue {
    /// LIFO stack for shared overflow tasks
    stack: Mutex<Vec<FileTask>>,
    cv: Condvar,
    in_flight: AtomicUsize,
    waiting: AtomicUsize,
}

impl WorkQueue {
    fn new() -> Self {
        Self {
            stack: Mutex::new(Vec::with_capacity(256)),
            cv: Condvar::new(),
            in_flight: AtomicUsize::new(0),
            waiting: AtomicUsize::new(0),
        }
    }

    fn push_initial(&self, task: FileTask) {
        let mut q = self.stack.lock();
        self.in_flight.fetch_add(1, Ordering::Relaxed);
        q.push(task);
    }

    #[inline]
    fn add_in_flight(&self, count: usize) {
        if count > 0 {
            self.in_flight.fetch_add(count, Ordering::AcqRel);
        }
    }

    fn push_shared_already_counted(&self, items: Vec<FileTask>) {
        if items.is_empty() {
            return;
        }
        let count = items.len();
        let mut q = self.stack.lock();
        q.extend(items);
        if count == 1 {
            self.cv.notify_one();
        } else {
            self.cv.notify_all();
        }
    }

    fn pop_blocking(&self) -> Option<FileTask> {
        let mut q = self.stack.lock();
        loop {
            if let Some(item) = q.pop() {
                return Some(item);
            }
            if self.in_flight.load(Ordering::Acquire) == 0 {
                return None;
            }
            self.waiting.fetch_add(1, Ordering::Relaxed);
            self.cv.wait(&mut q);
            self.waiting.fetch_sub(1, Ordering::Relaxed);
        }
    }

    fn try_pop(&self) -> Option<FileTask> {
        self.stack.lock().pop()
    }

    #[inline]
    fn finish_one(&self) {
        if self.in_flight.fetch_sub(1, Ordering::AcqRel) == 1 {
            let _q = self.stack.lock();
            self.cv.notify_all();
        }
    }

    fn queued_len(&self) -> usize {
        self.stack.lock().len()
    }
}

struct DirCtxCache {
    last_dir: PathBuf,
    last_dir_ctx: Option<Arc<DirResolveCtx>>,
}

impl DirCtxCache {
    #[inline]
    fn get(&mut self, resolver: &FastResolver, dir: &Path) -> Arc<DirResolveCtx> {
        if let Some(ref ctx) = self.last_dir_ctx {
            if self.last_dir.as_path() == dir {
                return Arc::clone(ctx);
            }
        }
        let ctx = resolver.get_dir_ctx(dir);
        self.last_dir.clear();
        self.last_dir.push(dir);
        self.last_dir_ctx = Some(Arc::clone(&ctx));
        ctx
    }
}

struct WorkerState {
    read_buf: Vec<u8>,
    local_stack: Vec<FileTask>,
    dir_cache: DirCtxCache,
}

impl WorkerState {
    fn new() -> Self {
        Self {
            read_buf: Vec::with_capacity(64 * 1024),
            local_stack: Vec::with_capacity(64),
            dir_cache: DirCtxCache {
                last_dir: PathBuf::new(),
                last_dir_ctx: None,
            },
        }
    }
}

struct CrawlContext {
    options: ParseOptions,
    include_matcher: FastMatcher,
    exclude_matcher: FastMatcher,
    resolver: FastResolver,
    seen: DashMap<String, String, FxBuildHasher>,
    short_tree: DashMap<String, Arc<Option<Vec<Dependency>>>, FxBuildHasher>,
    short_symbol: DashMap<String, Arc<Option<super::types::SymbolNode>>, FxBuildHasher>,
    work: WorkQueue,
    use_fast_scan: bool,
    profile: bool,
    stat_files: AtomicUsize,
    stat_fast_hits: AtomicUsize,
    stat_swc_hits: AtomicUsize,
    stat_read_ns: AtomicU64,
    stat_parse_ns: AtomicU64,
    stat_resolve_ns: AtomicU64,
}

impl CrawlContext {
    #[inline]
    fn register_node(&self, canonical_id: &str) -> (String, Option<FileTask>) {
        if let Some(existing) = self.seen.get(canonical_id) {
            return (existing.value().clone(), None);
        }
        let short_id = shorten_path(canonical_id, &self.options.context);
        let entry = self.seen.entry(canonical_id.to_string());
        match entry {
            dashmap::mapref::entry::Entry::Occupied(occ) => (occ.get().clone(), None),
            dashmap::mapref::entry::Entry::Vacant(vac) => {
                vac.insert(short_id.clone());

                if !self.include_matcher.is_match(canonical_id)
                    || self.exclude_matcher.is_match(canonical_id)
                {
                    self.short_tree.insert(short_id.clone(), Arc::new(None));
                    return (short_id, None);
                }

                if !is_js_like(canonical_id, &self.options.js) {
                    self.short_tree
                        .insert(short_id.clone(), Arc::new(Some(Vec::new())));
                    return (short_id, None);
                }

                (
                    short_id.clone(),
                    Some(FileTask {
                        canonical_id: canonical_id.to_string(),
                        short_id,
                    }),
                )
            }
        }
    }

    /// Resolve `request` from `dir_ctx`, directly returning an already-registered shortened ID.
    /// On cache hit: ZERO 160-byte canonical path clone, ZERO `seen` lookup, ZERO `register_node`!
    #[inline]
    fn resolve_and_register(
        &self,
        dir_ctx: &DirResolveCtx,
        importer_file: &Path,
        request: &str,
        new_tasks: &mut Vec<FileTask>,
    ) -> Option<String> {
        let bypass_dir_cache = request.starts_with('.')
            && dir_ctx
                .ts_project
                .as_ref()
                .is_some_and(|p| p.has_file_scoped_root_dirs());

        if !bypass_dir_cache {
            if let Some(cached) = dir_ctx.registered_short_cache.get(request) {
                return cached.value().clone();
            }
        }

        let resolved_short = self
            .resolver
            .resolve_in_ctx_for_file(
                dir_ctx,
                Some(importer_file),
                request,
                &self.options.extensions,
            )
            .map(|dep_canon| {
                let (dep_short, maybe_task) = self.register_node(&dep_canon);
                if let Some(t) = maybe_task {
                    new_tasks.push(t);
                }
                dep_short
            });

        if !bypass_dir_cache {
            dir_ctx
                .registered_short_cache
                .insert(request.to_string(), resolved_short.clone());
        }
        resolved_short
    }

    fn process_file(&self, task: FileTask, ws: &mut WorkerState, multi_thread: bool) {
        let FileTask {
            canonical_id: id,
            short_id,
        } = task;

        if let Some(ref progress) = self.options.progress {
            progress.on_start(&short_id);
        }
        if let Some(ref cb) = self.options.on_progress {
            cb.emit("start", &id);
        }

        let t0 = if self.profile {
            Some(Instant::now())
        } else {
            None
        };
        ws.read_buf.clear();
        let read_ok = File::open(&id)
            .and_then(|mut f| f.read_to_end(&mut ws.read_buf))
            .is_ok();
        if let Some(t) = t0 {
            self.stat_read_ns
                .fetch_add(t.elapsed().as_nanos() as u64, Ordering::Relaxed);
            self.stat_files.fetch_add(1, Ordering::Relaxed);
        }
        if !read_ok {
            self.short_tree
                .insert(short_id, Arc::new(Some(Vec::new())));
            if let Some(ref progress) = self.options.progress {
                progress.on_end();
            }
            if let Some(ref cb) = self.options.on_progress {
                cb.emit("end", &id);
            }
            return;
        }
        let Ok(src) = std::str::from_utf8(&ws.read_buf) else {
            self.short_tree
                .insert(short_id, Arc::new(Some(Vec::new())));
            if let Some(ref progress) = self.options.progress {
                progress.on_end();
            }
            if let Some(ref cb) = self.options.on_progress {
                cb.emit("end", &id);
            }
            return;
        };

        let parent_dir = Path::new(&id).parent().unwrap_or_else(|| Path::new(""));
        let mut new_tasks: Vec<FileTask> = Vec::new();
        let mut collected_deps: Vec<Dependency> = Vec::new();

        let t_parse = if self.profile {
            Some(Instant::now())
        } else {
            None
        };
        let used_fast = if self.use_fast_scan {
            match scan_dependencies(
                src,
                &id,
                self.options.transform,
                self.options.skip_dynamic_imports,
                self.options.enable_comments,
            ) {
                ScanOutcome::Deps(raw_deps) => {
                    if let Some(t) = t_parse {
                        self.stat_parse_ns
                            .fetch_add(t.elapsed().as_nanos() as u64, Ordering::Relaxed);
                        self.stat_fast_hits.fetch_add(1, Ordering::Relaxed);
                    }
                    if !raw_deps.is_empty() {
                        let t_res = if self.profile {
                            Some(Instant::now())
                        } else {
                            None
                        };
                        let importer_path = Path::new(&id);
                        let dir_ctx = ws.dir_cache.get(&self.resolver, parent_dir);
                        collected_deps.reserve(raw_deps.len());
                        for raw in raw_deps {
                            let resolved_short = self.resolve_and_register(
                                &dir_ctx,
                                importer_path,
                                raw.request.as_ref(),
                                &mut new_tasks,
                            );
                            collected_deps.push(Dependency {
                                issuer: short_id.clone(),
                                request: raw.request.into_owned(),
                                kind: raw.kind,
                                id: resolved_short,
                            });
                        }
                        if let Some(t) = t_res {
                            self.stat_resolve_ns
                                .fetch_add(t.elapsed().as_nanos() as u64, Ordering::Relaxed);
                        }
                    }
                    true
                }
                ScanOutcome::FallbackToSwc => false,
            }
        } else {
            false
        };

        let mut parse_failed = false;
        if !used_fast {
            let swc_res = parse_file_with_swc(
                src,
                &id,
                PathBuf::from(&short_id),
                self.options.transform,
                self.options.symbol,
                self.options.skip_dynamic_imports,
                self.options.enable_comments,
                &self.options.is_module,
            );
            if let Some(t) = t_parse {
                self.stat_parse_ns
                    .fetch_add(t.elapsed().as_nanos() as u64, Ordering::Relaxed);
                self.stat_swc_hits.fetch_add(1, Ordering::Relaxed);
            }
            if let Some((mut swc_deps, symbol_node)) = swc_res {
                if let Some(sym) = symbol_node {
                    self.short_symbol
                        .insert(short_id.clone(), Arc::new(Some(sym)));
                }
                if !swc_deps.is_empty() {
                    let t_res = if self.profile {
                        Some(Instant::now())
                    } else {
                        None
                    };
                    let importer_path = Path::new(&id);
                    let dir_ctx = ws.dir_cache.get(&self.resolver, parent_dir);
                    for dep in &mut swc_deps {
                        dep.issuer = short_id.clone();
                        dep.id = self.resolve_and_register(
                            &dir_ctx,
                            importer_path,
                            &dep.request,
                            &mut new_tasks,
                        );
                    }
                    if let Some(t) = t_res {
                        self.stat_resolve_ns
                            .fetch_add(t.elapsed().as_nanos() as u64, Ordering::Relaxed);
                    }
                }
                collected_deps = swc_deps;
            } else {
                parse_failed = true;
            }
        }

        self.short_tree
            .insert(short_id, Arc::new((!parse_failed).then_some(collected_deps)));

        if !new_tasks.is_empty() {
            self.work.add_in_flight(new_tasks.len());
            if !multi_thread {
                self.work.push_shared_already_counted(new_tasks);
            } else {
                // Keep directory locality on local LIFO stack while feeding any waiting workers!
                let waiting = self.work.waiting.load(Ordering::Relaxed);
                if waiting > 0 && (ws.local_stack.len() + new_tasks.len()) > 1 {
                    // Push new_tasks onto local_stack, then shed bottom half to shared queue
                    ws.local_stack.extend(new_tasks);
                    let total_local = ws.local_stack.len();
                    let shed_count = (total_local / 2).max(1).min(total_local - 1);
                    let shed: Vec<FileTask> = ws.local_stack.drain(0..shed_count).collect();
                    self.work.push_shared_already_counted(shed);
                } else {
                    ws.local_stack.extend(new_tasks);
                }
            }
        }

        if let Some(ref progress) = self.options.progress {
            progress.on_end();
        }
        if let Some(ref cb) = self.options.on_progress {
            cb.emit("end", &id);
        }
    }

    fn run_worker_loop(&self, ws: &mut WorkerState) {
        loop {
            let task = match ws.local_stack.pop() {
                Some(t) => t,
                None => match self.work.pop_blocking() {
                    Some(t) => t,
                    None => break,
                },
            };
            self.process_file(task, ws, true);
            self.work.finish_one();
        }
    }
}

/// Fallible parallel dependency tree parser returning `Err` instead of panicking on invalid options.
pub fn try_parse_dependency_tree_sync(
    entries: &[String],
    base_options: &ParseOptions,
) -> Result<ParseResult, String> {
    let profile = std::env::var_os("DPDM_PROFILE").is_some();
    let t_total = Instant::now();
    let options: ParseOptions = try_normalize_options(Some(base_options.clone()))?;
    let cwd_path = PathBuf::from(&options.cwd);

    let fs_cache = Arc::new(FsCache::new());
    let tsconfig_is_explicit = options.tsconfig_is_explicit.unwrap_or(false);
    let tsconfig_resolver = Arc::new(
        TsConfigResolver::try_with_fs_cache_and_cwd(
            options.tsconfig.as_ref().map(PathBuf::from),
            tsconfig_is_explicit,
            Arc::clone(&fs_cache),
            Some(cwd_path.clone()),
        )
        .map_err(|e| e.to_string())?,
    );
    let resolver = FastResolver::new(Arc::clone(&fs_cache), Some(Arc::clone(&tsconfig_resolver)));

    let include_matcher = FastMatcher::from_regex(&options.include);
    let exclude_matcher = FastMatcher::from_regex(&options.exclude);
    let use_fast_scan = !options.symbol && matches!(options.is_module, IsModule::Unknown);

    let ctx = CrawlContext {
        options,
        include_matcher,
        exclude_matcher,
        resolver,
        seen: DashMap::with_capacity_and_hasher(256, FxBuildHasher),
        short_tree: DashMap::with_capacity_and_hasher(256, FxBuildHasher),
        short_symbol: DashMap::with_hasher(FxBuildHasher),
        work: WorkQueue::new(),
        use_fast_scan,
        profile,
        stat_files: AtomicUsize::new(0),
        stat_fast_hits: AtomicUsize::new(0),
        stat_swc_hits: AtomicUsize::new(0),
        stat_read_ns: AtomicU64::new(0),
        stat_parse_ns: AtomicU64::new(0),
        stat_resolve_ns: AtomicU64::new(0),
    };
    let t_setup = t_total.elapsed();

    let mut resolved_entries: Vec<String> = Vec::new();
    let cwd_dir_ctx = ctx.resolver.get_dir_ctx(&cwd_path);
    for entry in entries {
        for matched_path in glob_files(entry, &cwd_path) {
            let full_name = matched_path.to_string_lossy();
            let resolved =
                ctx.resolver
                    .resolve_in_ctx(&cwd_dir_ctx, &full_name, &ctx.options.extensions);
            if let Some(ref resolved_id) = resolved {
                let (short_id, maybe_task) = ctx.register_node(resolved_id);
                resolved_entries.push(short_id);
                if let Some(task) = maybe_task {
                    ctx.work.push_initial(task);
                }
            } else {
                let canon = fs_cache.canonicalize(&matched_path);
                resolved_entries.push(shorten_path(&canon.to_string_lossy(), &ctx.options.context));
            }
        }
    }

    let mut main_ws = WorkerState::new();
    while ctx.work.queued_len() < 3 {
        let Some(next) = ctx.work.try_pop() else {
            break;
        };
        ctx.process_file(next, &mut main_ws, false);
        ctx.work.finish_one();
    }

    if ctx.work.in_flight.load(Ordering::Acquire) > 0 {
        let hw_cpus = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4);
        // On macOS APFS, I/O-bound fast_scan peaks at 4 threads (avoiding XNU vnode lock contention),
        // while CPU-bound SWC `-S` mode scales across all CPU cores!
        let max_workers = if cfg!(target_os = "macos") {
            if ctx.use_fast_scan {
                4
            } else {
                12
            }
        } else {
            16
        };
        let num_workers = hw_cpus.clamp(2, max_workers);

        let ctx_ref = &ctx;
        std::thread::scope(|s| {
            for _ in 1..num_workers {
                s.spawn(move || {
                    let mut ws = WorkerState::new();
                    ctx_ref.run_worker_loop(&mut ws);
                });
            }
            ctx_ref.run_worker_loop(&mut main_ws);
        });
    }

    let t_crawl_end = t_total.elapsed();

    let mut deps_tree: DependencyTree = HashMap::with_capacity(ctx.short_tree.len());
    for (k, v) in ctx.short_tree.into_iter() {
        deps_tree.insert(k, v);
    }

    let mut symbol_tree: SymbolTree = HashMap::with_capacity(ctx.short_symbol.len());
    if ctx.options.symbol {
        for (k, v) in ctx.short_symbol.into_iter() {
            symbol_tree.insert(k, v);
        }
    }

    if profile {
        let t_end = t_total.elapsed();
        eprintln!(
            "[DPDM_PROFILE] parse_tree={:.2}ms setup={:.2}ms crawl={:.2}ms collect={:.2}ms | files={} fast={} swc={} | cpu_sum: read={:.2}ms parse={:.2}ms resolve={:.2}ms",
            t_end.as_secs_f64() * 1000.0,
            t_setup.as_secs_f64() * 1000.0,
            (t_crawl_end - t_setup).as_secs_f64() * 1000.0,
            (t_end - t_crawl_end).as_secs_f64() * 1000.0,
            ctx.stat_files.load(Ordering::Relaxed),
            ctx.stat_fast_hits.load(Ordering::Relaxed),
            ctx.stat_swc_hits.load(Ordering::Relaxed),
            ctx.stat_read_ns.load(Ordering::Relaxed) as f64 / 1e6,
            ctx.stat_parse_ns.load(Ordering::Relaxed) as f64 / 1e6,
            ctx.stat_resolve_ns.load(Ordering::Relaxed) as f64 / 1e6,
        );
    }

    let tsconfig_diagnostics = tsconfig_resolver.diagnostics();

    Ok(ParseResult {
        tree: deps_tree,
        symbol_tree,
        entries: resolved_entries,
        fs_cache,
        tsconfig_diagnostics,
    })
}

/// High-performance synchronous parallel dependency tree parser returning tree, symbol tree,
/// already-resolved shortened entries, and the populated `FsCache` for downstream reuse.
pub fn parse_dependency_tree_sync(
    entries: &[String],
    base_options: &ParseOptions,
) -> ParseResult {
    try_parse_dependency_tree_sync(entries, base_options).unwrap_or_else(|e| panic!("{}", e))
}

/// Backwards-compatible async entry point wrapping the parallel sync engine.
pub async fn parse_dependency_tree(
    entries: &[String],
    base_options: &ParseOptions,
) -> (DependencyTree, SymbolTree) {
    let res = parse_dependency_tree_sync(entries, base_options);
    (res.tree, res.symbol_tree)
}

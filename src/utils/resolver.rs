use dashmap::DashMap;
use rustc_hash::FxBuildHasher;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::node_resolve::lib::resolve_from;
use crate::node_resolve::node_builtins::is_builtin;
use crate::utils::fs_cache::{DirEntries, FsCache};
use crate::utils::path::{fast_join_path, join_paths};
use crate::utils::tsconfig::{TsConfigProject, TsConfigResolver};

const NODE_DEFAULT_EXTS: [&str; 3] = [".js", ".json", ".node"];

#[inline]
fn is_relative_module_request(request: &str) -> bool {
    if let Some(rest) = request.strip_prefix('.') {
        if rest.is_empty() || rest.starts_with('/') || rest.starts_with('\\') {
            return true;
        }
        if let Some(rest2) = rest.strip_prefix('.') {
            return rest2.is_empty() || rest2.starts_with('/') || rest2.starts_with('\\');
        }
    }
    false
}

#[inline]
fn has_trailing_sep(request: &str) -> bool {
    request.ends_with('/') || (cfg!(windows) && request.ends_with('\\'))
}

#[inline]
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

/// Per-directory cached resolution context: fetched ONCE per file (instead of once per import!).
pub struct DirResolveCtx {
    pub dir: PathBuf,
    pub dir_entries: Option<Arc<DirEntries>>,
    pub ts_project: Option<Arc<TsConfigProject>>,
    /// Full (request -> Option<canonical_id>) cache for standalone resolver calls
    pub request_cache: DashMap<String, Option<String>, FxBuildHasher>,
    /// Direct (request -> Option<short_id>) cache for already-registered crawler nodes (zero canonical String clone & zero seen lookup!)
    pub registered_short_cache: DashMap<String, Option<String>, FxBuildHasher>,
}

/// High-performance, thread-safe, directory-cached module resolver.
pub struct FastResolver {
    pub fs_cache: Arc<FsCache>,
    pub tsconfig_resolver: Option<Arc<TsConfigResolver>>,
    nm_ancestors: DashMap<PathBuf, Arc<Vec<PathBuf>>, FxBuildHasher>,
    dir_ctxs: DashMap<PathBuf, Arc<DirResolveCtx>, FxBuildHasher>,
}

impl FastResolver {
    pub fn new(fs_cache: Arc<FsCache>, tsconfig_resolver: Option<Arc<TsConfigResolver>>) -> Self {
        Self {
            fs_cache,
            tsconfig_resolver,
            nm_ancestors: DashMap::with_capacity_and_hasher(64, FxBuildHasher),
            dir_ctxs: DashMap::with_capacity_and_hasher(64, FxBuildHasher),
        }
    }

    /// Fetch or initialize the cached resolution context for `dir` ONCE per file.
    #[inline]
    pub fn get_dir_ctx(&self, dir: &Path) -> Arc<DirResolveCtx> {
        if let Some(existing) = self.dir_ctxs.get(dir) {
            return Arc::clone(existing.value());
        }
        let dir_entries = self.fs_cache.get_dir(dir);
        let ts_project = self
            .tsconfig_resolver
            .as_ref()
            .and_then(|tsr| tsr.resolve_project_arc(dir));
        let ctx = Arc::new(DirResolveCtx {
            dir: dir.to_path_buf(),
            dir_entries,
            ts_project,
            request_cache: DashMap::with_capacity_and_hasher(64, FxBuildHasher),
            registered_short_cache: DashMap::with_capacity_and_hasher(64, FxBuildHasher),
        });
        self.dir_ctxs.insert(dir.to_path_buf(), Arc::clone(&ctx));
        ctx
    }

    #[inline]
    fn probe_in_dir(
        &self,
        parent: &Path,
        dir_entries: &DirEntries,
        stem: &str,
        extensions: &[String],
        full_req: Option<&str>,
    ) -> Option<String> {
        let mut stack_buf = [0u8; 256];
        let stem_bytes = stem.as_bytes();

        for ext in extensions {
            if ext.is_empty() {
                if let Some(p) = self
                    .fs_cache
                    .check_file_in_dir_canonical_str(parent, dir_entries, stem)
                {
                    return Some(p);
                }
            } else if !ext.as_bytes().contains(&b'/') && !ext.as_bytes().contains(&b'\\') {
                let ext_bytes = ext.as_bytes();
                let total = stem_bytes.len() + ext_bytes.len();
                if total <= stack_buf.len() {
                    stack_buf[..stem_bytes.len()].copy_from_slice(stem_bytes);
                    stack_buf[stem_bytes.len()..total].copy_from_slice(ext_bytes);
                    // Both stem and ext are valid UTF-8, so their concatenation is valid UTF-8
                    let candidate = unsafe { std::str::from_utf8_unchecked(&stack_buf[..total]) };
                    if let Some(p) = self.fs_cache.check_file_in_dir_canonical_str(
                        parent,
                        dir_entries,
                        candidate,
                    ) {
                        return Some(p);
                    }
                } else {
                    let mut buf = String::with_capacity(total);
                    buf.push_str(stem);
                    buf.push_str(ext);
                    if let Some(p) = self
                        .fs_cache
                        .check_file_in_dir_canonical_str(parent, dir_entries, &buf)
                    {
                        return Some(p);
                    }
                }
            } else if let Some(req) = full_req {
                let full = format!("{}{}", req, ext);
                let full_p = Path::new(&full);
                if self.fs_cache.is_file(full_p) {
                    return Some(
                        self.fs_cache
                            .canonicalize(full_p)
                            .to_string_lossy()
                            .into_owned(),
                    );
                }
            }
        }

        if let Some((base, fallbacks)) = nodenext_ts_fallbacks(stem) {
            let base_bytes = base.as_bytes();
            for fb in fallbacks {
                let fb_bytes = fb.as_bytes();
                let total = base_bytes.len() + fb_bytes.len();
                if total <= stack_buf.len() {
                    stack_buf[..base_bytes.len()].copy_from_slice(base_bytes);
                    stack_buf[base_bytes.len()..total].copy_from_slice(fb_bytes);
                    let candidate = unsafe { std::str::from_utf8_unchecked(&stack_buf[..total]) };
                    if let Some(p) = self.fs_cache.check_file_in_dir_canonical_str(
                        parent,
                        dir_entries,
                        candidate,
                    ) {
                        return Some(p);
                    }
                } else {
                    let mut buf = String::with_capacity(total);
                    buf.push_str(base);
                    buf.push_str(fb);
                    if let Some(p) = self
                        .fs_cache
                        .check_file_in_dir_canonical_str(parent, dir_entries, &buf)
                    {
                        return Some(p);
                    }
                }
            }
        }

        if self.fs_cache.check_dir_in_dir(parent, dir_entries, stem) {
            let sub = parent.join(stem);
            return self.probe_dir_index(&sub, extensions);
        }

        None
    }

    pub fn append_suffix_canonical(&self, request: &str, extensions: &[String]) -> Option<String> {
        let trailing_slash = request.ends_with('/') || (cfg!(windows) && request.ends_with('\\'));
        let req_path = Path::new(request);

        if trailing_slash {
            if self.fs_cache.is_dir(req_path) {
                return self.probe_dir_index(req_path, extensions);
            }
            return None;
        }

        let parent = req_path.parent();
        let file_name = req_path.file_name().and_then(|s| s.to_str());

        if let (Some(parent), Some(stem)) = (parent, file_name) {
            let dir_entries = self.fs_cache.get_dir(parent)?;
            return self.probe_in_dir(parent, &dir_entries, stem, extensions, Some(request));
        }

        if self.fs_cache.is_dir(req_path) {
            return self.probe_dir_index(req_path, extensions);
        }
        None
    }

    fn probe_dir_index(&self, dir: &Path, extensions: &[String]) -> Option<String> {
        let dir_entries = self.fs_cache.get_dir(dir)?;
        let mut buf = String::with_capacity(16);
        for ext in extensions {
            if ext.is_empty() {
                if let Some(p) = self
                    .fs_cache
                    .check_file_in_dir(dir, &dir_entries, "index", true)
                {
                    return Some(p.to_string_lossy().into_owned());
                }
            } else {
                buf.clear();
                buf.push_str("index");
                buf.push_str(ext);
                if let Some(p) = self
                    .fs_cache
                    .check_file_in_dir(dir, &dir_entries, &buf, true)
                {
                    return Some(p.to_string_lossy().into_owned());
                }
            }
        }
        if self.fs_cache.check_dir_in_dir(dir, &dir_entries, "index") {
            return self.probe_dir_index(&dir.join("index"), extensions);
        }
        None
    }

    fn get_nm_ancestors(&self, context: &Path) -> Arc<Vec<PathBuf>> {
        if let Some(cached) = self.nm_ancestors.get(context) {
            return Arc::clone(cached.value());
        }
        let mut list = Vec::new();
        let mut cur = context;
        loop {
            if let Some(entries) = self.fs_cache.get_dir(cur) {
                if self.fs_cache.check_dir_in_dir(cur, &entries, "node_modules") {
                    list.push(cur.join("node_modules"));
                }
            }
            match cur.parent() {
                Some(parent) if parent != cur => cur = parent,
                _ => break,
            }
        }
        let arc = Arc::new(list);
        self.nm_ancestors
            .insert(context.to_path_buf(), Arc::clone(&arc));
        arc
    }

    fn resolve_node_file(&self, path: &Path) -> Option<PathBuf> {
        let parent = path.parent()?;
        let stem = path.file_name()?.to_str()?;
        let dir_entries = self.fs_cache.get_dir(parent)?;
        if let Some(p) = self
            .fs_cache
            .check_file_in_dir(parent, &dir_entries, stem, true)
        {
            return Some(p);
        }
        let mut buf = String::with_capacity(stem.len() + 6);
        for ext in NODE_DEFAULT_EXTS {
            buf.clear();
            buf.push_str(stem);
            buf.push_str(ext);
            if let Some(p) = self
                .fs_cache
                .check_file_in_dir(parent, &dir_entries, &buf, true)
            {
                return Some(p);
            }
        }
        None
    }

    fn resolve_node_dir(&self, path: &Path) -> Option<PathBuf> {
        if !self.fs_cache.is_dir(path) {
            return None;
        }
        let dir_entries = self.fs_cache.get_dir(path)?;
        if let Some(pkg_path) =
            self.fs_cache
                .check_file_in_dir(path, &dir_entries, "package.json", false)
        {
            if let Some(pkg) = self.fs_cache.read_pkg_json(&pkg_path) {
                if let Some(main_str) = pkg.main.as_deref() {
                    let target = fast_join_path(path, main_str);
                    if let Some(p) = self
                        .resolve_node_file(&target)
                        .or_else(|| self.resolve_node_dir(&target))
                    {
                        return Some(p);
                    }
                }
            }
        }
        for ext in NODE_DEFAULT_EXTS {
            let name = match ext {
                ".js" => "index.js",
                ".json" => "index.json",
                _ => "index.node",
            };
            if let Some(p) = self
                .fs_cache
                .check_file_in_dir(path, &dir_entries, name, true)
            {
                return Some(p);
            }
        }
        None
    }

    fn resolve_bare_uncached(
        &self,
        context: &Path,
        request: &str,
        extensions: &[String],
    ) -> Option<String> {
        let ancestors = self.get_nm_ancestors(context);
        if ancestors.is_empty() {
            return None;
        }

        for nm_dir in ancestors.iter() {
            let pkg_dir = fast_join_path(nm_dir, request);
            if let Some(dir_entries) = self.fs_cache.get_dir(&pkg_dir) {
                if let Some(pkg_path) =
                    self.fs_cache
                        .check_file_in_dir(&pkg_dir, &dir_entries, "package.json", false)
                {
                    if let Some(pkg) = self.fs_cache.read_pkg_json(&pkg_path) {
                        if let Some(entry) = pkg.module.as_deref().or(pkg.main.as_deref()) {
                            let target = fast_join_path(&pkg_dir, entry);
                            if let Some(found) =
                                self.append_suffix_canonical(&target.to_string_lossy(), extensions)
                            {
                                return Some(found);
                            }
                        }
                    }
                    break;
                }
            }
        }

        for nm_dir in ancestors.iter() {
            let candidate = fast_join_path(nm_dir, request);
            if let Some(resolved) = self
                .resolve_node_file(&candidate)
                .or_else(|| self.resolve_node_dir(&candidate))
            {
                return Some(resolved.to_string_lossy().into_owned());
            }
        }

        None
    }

    fn resolve_via_root_dirs(
        &self,
        project: &TsConfigProject,
        dir: &Path,
        importer_file: Option<&Path>,
        request: &str,
        candidate: &Path,
        extensions: &[String],
    ) -> Option<String> {
        let trailing_sep = has_trailing_sep(request);
        let canonical_file = importer_file.map(|f| self.fs_cache.canonicalize(f));
        let canonical_dir = self.fs_cache.canonicalize(dir);
        let mut candidates = project.root_dir_candidates_for_importer(
            canonical_file.as_deref(),
            Some(&canonical_dir),
            candidate,
            trailing_sep,
        );
        if candidates.is_empty() && canonical_dir != dir {
            let canonical_candidate = fast_join_path(&canonical_dir, request);
            candidates = project.root_dir_candidates_for_importer(
                canonical_file.as_deref(),
                Some(&canonical_dir),
                &canonical_candidate,
                trailing_sep,
            );
        }
        for alt in candidates {
            if let Some(resolved) = self.append_suffix_canonical(&alt, extensions) {
                return Some(resolved);
            }
        }
        None
    }

    /// Ultra-fast resolution using a pre-fetched `DirResolveCtx`.
    #[inline]
    pub fn resolve_in_ctx(
        &self,
        dir_ctx: &DirResolveCtx,
        request: &str,
        extensions: &[String],
    ) -> Option<String> {
        // 0. Per-directory full positive + negative cache hit (covers relative, alias, baseUrl, bare, builtins, missing!)
        if let Some(cached) = dir_ctx.request_cache.get(request) {
            return cached.value().clone();
        }

        let resolved = self.resolve_in_ctx_uncached(dir_ctx, request, extensions);
        dir_ctx
            .request_cache
            .insert(request.to_string(), resolved.clone());
        resolved
    }

    pub fn resolve_in_ctx_uncached(
        &self,
        dir_ctx: &DirResolveCtx,
        request: &str,
        extensions: &[String],
    ) -> Option<String> {
        self.resolve_in_ctx_for_file(dir_ctx, None, request, extensions)
    }

    pub fn resolve_in_ctx_for_file(
        &self,
        dir_ctx: &DirResolveCtx,
        importer_file: Option<&Path>,
        request: &str,
        extensions: &[String],
    ) -> Option<String> {
        let is_relative = is_relative_module_request(request);
        let is_absolute = if cfg!(unix) {
            request.starts_with('/')
        } else {
            Path::new(request).is_absolute()
        };

        // 1. Try tsconfig paths & baseUrl resolution for current file's context
        if let Some(project) = &dir_ctx.ts_project {
            if !is_relative && project.may_match_any_alias(request) {
                for (pattern, targets) in &project.compiled_paths {
                    if let Some(wildcard) = pattern.match_wildcard(request) {
                        for target in targets {
                            let mapped = target.apply(&project.alias_root_path, wildcard);
                            if let Some(resolved) =
                                self.append_suffix_canonical(&mapped, extensions)
                            {
                                return Some(resolved);
                            }
                        }
                        break;
                    }
                }
            }

            if !is_relative && !is_absolute {
                if let Some(base_url) = &project.base_url {
                    // Fast single-segment baseUrl probe using pre-fetched DirEntries
                    if !request.as_bytes().contains(&b'/') && !request.as_bytes().contains(&b'\\') {
                        if let Some(ref bu_entries) = project.base_url_dir {
                            if let Some(resolved) =
                                self.probe_in_dir(base_url, bu_entries, request, extensions, None)
                            {
                                return Some(resolved);
                            }
                        }
                    } else {
                        let root_joined = fast_join_path(base_url, request);
                        if let Some(resolved) =
                            self.append_suffix_canonical(&root_joined.to_string_lossy(), extensions)
                        {
                            return Some(resolved);
                        }
                    }
                }
            }
        }

        // 2. Absolute path
        if is_absolute {
            return self.append_suffix_canonical(request, extensions);
        }

        // 3. Relative path
        if is_relative {
            // Ultra-fast same-directory relative import (`./foo` with no nested `/`)
            if let Some(stem) = request.strip_prefix("./") {
                if !stem.is_empty()
                    && stem != "."
                    && stem != ".."
                    && !stem.as_bytes().contains(&b'/')
                    && !stem.as_bytes().contains(&b'\\')
                {
                    if let Some(ref entries) = dir_ctx.dir_entries {
                        if let Some(resolved) =
                            self.probe_in_dir(&dir_ctx.dir, entries, stem, extensions, None)
                        {
                            return Some(resolved);
                        }
                        if let Some(project) = &dir_ctx.ts_project {
                            if !project.root_dir_groups.is_empty() {
                                let candidate = fast_join_path(&dir_ctx.dir, request);
                                if let Some(resolved) = self.resolve_via_root_dirs(
                                    project,
                                    &dir_ctx.dir,
                                    importer_file,
                                    request,
                                    &candidate,
                                    extensions,
                                ) {
                                    return Some(resolved);
                                }
                            }
                        }
                        return None;
                    }
                }
            }
            let new_path = fast_join_path(&dir_ctx.dir, request);
            if let Some(resolved) =
                self.append_suffix_canonical(&new_path.to_string_lossy(), extensions)
            {
                return Some(resolved);
            }
            if let Some(project) = &dir_ctx.ts_project {
                if !project.root_dir_groups.is_empty() {
                    return self.resolve_via_root_dirs(
                        project,
                        &dir_ctx.dir,
                        importer_file,
                        request,
                        &new_path,
                        extensions,
                    );
                }
            }
            return None;
        }

        // 4. Node builtin fast check (before walking node_modules)
        if is_builtin(request) {
            return Some(request.to_string());
        }

        // 5. Bare package resolution
        self.resolve_bare_uncached(&dir_ctx.dir, request, extensions)
    }

    #[inline]
    pub fn resolve(&self, context: &Path, request: &str, extensions: &[String]) -> Option<String> {
        let dir_ctx = self.get_dir_ctx(context);
        self.resolve_in_ctx(&dir_ctx, request, extensions)
    }
}

// --- Backwards-compatible public async functions ---

pub async fn append_suffix(
    request: &str,
    extensions: &[String],
) -> Result<Option<String>, Box<dyn std::error::Error>> {
    for ext in extensions {
        let path_with_ext = format!("{}{}", request, ext);
        if let Ok(metadata) = fs::metadata(&path_with_ext) {
            if metadata.is_file() {
                return Ok(Some(path_with_ext));
            }
        }
    }

    if let Some((base, fallbacks)) = nodenext_ts_fallbacks(request) {
        for fb in fallbacks {
            let candidate = format!("{}{}", base, fb);
            if let Ok(metadata) = fs::metadata(&candidate) {
                if metadata.is_file() {
                    return Ok(Some(candidate));
                }
            }
        }
    }

    if let Ok(metadata) = fs::metadata(request) {
        if metadata.is_dir() {
            return append_suffix_boxed(&format!("{}/index", request), extensions).await;
        }
    }

    Ok(None)
}

async fn append_suffix_boxed(
    request: &str,
    extensions: &[String],
) -> Result<Option<String>, Box<dyn std::error::Error>> {
    Box::pin(append_suffix(request, extensions)).await
}

pub async fn simple_resolver(
    context: &str,
    request: &str,
    extensions: &[String],
    tsconfig_resolver: Option<&TsConfigResolver>,
) -> Result<Option<String>, Box<dyn std::error::Error>> {
    let is_relative = is_relative_module_request(request);
    if let Some(ts_resolver) = tsconfig_resolver {
        let ctx_path = Path::new(context);
        if let Some(project) = ts_resolver.resolve_project_arc(ctx_path) {
            if !is_relative && project.may_match_any_alias(request) {
                for (pattern, targets) in &project.compiled_paths {
                    if let Some(wc) = pattern.match_wildcard(request) {
                        for target in targets {
                            let mapped = target.apply(&project.alias_root_path, wc);
                            if let Some(resolved) = append_suffix(&mapped, extensions).await? {
                                return Ok(Some(resolved));
                            }
                        }
                        break;
                    }
                }
            }

            if let Some(base_url) = &project.base_url {
                if !is_relative && !Path::new(request).is_absolute() {
                    let root_joined = join_paths(&[base_url.as_path(), Path::new(request)]);
                    if let Some(resolved) =
                        append_suffix(&root_joined.to_string_lossy(), extensions).await?
                    {
                        return Ok(Some(resolved));
                    }
                }
            }
        }
    }

    if Path::new(request).is_absolute() {
        return append_suffix(request, extensions).await;
    }

    if is_relative {
        let new_path = join_paths(&[context, request]);
        if let Some(resolved) = append_suffix(&new_path.to_string_lossy(), extensions).await? {
            return Ok(Some(resolved));
        }
        if let Some(ts_resolver) = tsconfig_resolver {
            let ctx_path = Path::new(context);
            if let Some(project) = ts_resolver.resolve_project_arc(ctx_path) {
                if !project.root_dir_groups.is_empty() {
                    let canonical_ctx = crate::utils::path::canonicalize_clean(ctx_path)
                        .unwrap_or_else(|_| ctx_path.to_path_buf());
                    let candidate = fast_join_path(&canonical_ctx, request);
                    let trailing_sep = has_trailing_sep(request);
                    for alt in project.root_dir_candidates_for_importer(
                        None,
                        Some(&canonical_ctx),
                        &candidate,
                        trailing_sep,
                    ) {
                        if let Some(resolved) = append_suffix(&alt, extensions).await? {
                            return Ok(Some(resolved));
                        }
                    }
                }
            }
        }
        return Ok(None);
    }

    if is_builtin(request) {
        return Ok(Some(request.to_string()));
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
                    let parent_path = resolved_path.parent().unwrap();
                    let id = join_paths(&[parent_path, Path::new(entry)]);
                    if let Some(found) = append_suffix(&id.to_string_lossy(), extensions).await? {
                        return Ok(Some(found));
                    }
                }
            }
        }
    }

    if let Ok(resolved_path) = resolve_from(request, base_dir) {
        return Ok(Some(resolved_path.to_string_lossy().into_owned()));
    }

    Ok(None)
}

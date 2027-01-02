use clap::{ArgAction, CommandFactory, Parser};
use colored::Colorize;
use crate::config::{load_config, Config, SkipDynamicImports};
use crate::parser::consts::DependencyKind;
use crate::parser::parser::{
    expand_brace_patterns, try_glob_files_single, try_parse_dependency_tree_sync, GlobError,
    GlobOptions, GlobOutput,
};
use crate::parser::types::{DependencyTree, IsModule, ParseOptions, Progress, SymbolTree};
use crate::utils;
use crate::utils::fs_cache::{EntryKind, FsCache};
use crate::utils::options::{
    default_extensions, default_js_extensions, normalize_ext_list, try_normalize_options,
};
use crate::utils::path::{join_paths, normalize_slashes, relative_path};
use crate::utils::pretty::pretty_tree;
use crate::utils::progress::default_progress_enabled;
use crate::utils::shorten::shorten_path;
use crate::utils::tree::{
    canonical_tree_keys, create_skipped_imports_regex, group_circulars_by_package_cached,
    group_dependency_tree_by_package_cached, group_entries_by_package_cached, parse_warnings,
    skipped_import_pair_pattern, try_parse_circular_with_entries, unique_circulars,
    PackageNameCache, SkippedImport, WarningOptions,
};
use regex::Regex;
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::time::Instant;

#[derive(Parser, Debug)]
#[clap(
    version = env!("CARGO_PKG_VERSION"),
    name = "dpdm",
    about = "Analyze the files' dependencies."
)]
struct Args {
    /// The file paths or globs
    files: Vec<String>,

    /// The config file path, default searches dpdm.config.* in cwd
    #[arg(long)]
    config: Option<String>,

    /// The context directory to shorten path, default is cwd
    #[arg(long)]
    context: Option<String>,

    /// The working directory used to match files and resolve relative paths, default is current directory
    #[arg(long)]
    cwd: Option<String>,

    /// Comma separated extensions to resolve
    #[arg(short = 'e', long, visible_alias = "ext")]
    extensions: Option<String>,

    /// Comma separated extensions indicate the file is js like
    #[arg(long)]
    js: Option<String>,

    /// Included filenames regexp in string, default includes all files
    #[arg(long)]
    include: Option<String>,

    /// Excluded filenames regexp in string, set as empty string to include all files
    #[arg(long)]
    exclude: Option<String>,

    /// Output json to file
    #[arg(short, long)]
    output: Option<String>,

    /// Print tree to stdout
    #[arg(long, action = ArgAction::SetTrue, overrides_with = "no_tree")]
    tree: bool,

    /// Do not print tree to stdout
    #[arg(long, action = ArgAction::SetTrue, overrides_with = "tree")]
    no_tree: bool,

    /// Print circular to stdout
    #[arg(long, action = ArgAction::SetTrue, overrides_with = "no_circular")]
    circular: bool,

    /// Do not print circular to stdout
    #[arg(long, action = ArgAction::SetTrue, overrides_with = "circular")]
    no_circular: bool,

    /// Print warning to stdout
    #[arg(long, action = ArgAction::SetTrue, overrides_with = "no_warning")]
    warning: bool,

    /// Do not print warning to stdout
    #[arg(long, action = ArgAction::SetTrue, overrides_with = "warning")]
    no_warning: bool,

    /// Enable symbol-level dependency analysis (dpdm-fast extension)
    #[arg(short = 'S', long, action = ArgAction::SetTrue, overrides_with = "no_symbol")]
    symbol: bool,

    /// Disable symbol-level dependency analysis
    #[arg(long, action = ArgAction::SetTrue, overrides_with = "symbol")]
    no_symbol: bool,

    /// The tsconfig path, which is used for resolve path alias
    #[arg(long)]
    tsconfig: Option<String>,

    /// Transform typescript modules to javascript before analyze
    #[arg(short = 'T', long, action = ArgAction::SetTrue, overrides_with = "no_transform")]
    transform: bool,

    /// Do not transform TypeScript before analysis
    #[arg(long, action = ArgAction::SetTrue, overrides_with = "transform")]
    no_transform: bool,

    /// Exit with specified code (CASE:CODE, e.g. circular:1)
    #[arg(long)]
    exit_code: Option<String>,

    /// Show progress bar (default: enabled in interactive TTY outside CI)
    #[arg(long, action = ArgAction::SetTrue, overrides_with = "no_progress")]
    progress: bool,

    /// Do not show progress bar
    #[arg(long, action = ArgAction::SetTrue, overrides_with = "progress")]
    no_progress: bool,

    /// This file is a glob, used for finding unused files
    #[arg(long)]
    detect_unused_files_from: Option<String>,

    /// Skip parse import(...) statement (`tree` or `circular`)
    #[arg(long, short = 'd', value_enum)]
    skip_dynamic_imports: Option<SkipDynamicImports>,

    /// Skip import edges from circular checks. Values are regexp ISSUER:DEPENDENCY pairs.
    #[arg(long, action = ArgAction::Append)]
    skip_imports: Vec<String>,

    /// Ignore miss warnings whose import request matches any specified regexp
    #[arg(long, action = ArgAction::Append)]
    ignore_miss_warning: Vec<String>,

    /// Ignore skip warnings whose skipped file matches any specified regexp
    #[arg(long, action = ArgAction::Append)]
    ignore_skip_warning: Vec<String>,

    /// Print dependencies and circulars grouped by nearest package.json
    #[arg(long, action = ArgAction::SetTrue, overrides_with = "no_group_by_package")]
    group_by_package: bool,

    /// Do not group dependencies and circulars by nearest package.json
    #[arg(long, action = ArgAction::SetTrue, overrides_with = "group_by_package")]
    no_group_by_package: bool,

    /// Honor `@dpdm-ignore` comments to ignore dependencies
    #[arg(long, action = ArgAction::SetTrue, overrides_with = "no_enable_comments")]
    enable_comments: bool,

    /// Do not honor `@dpdm-ignore` comments
    #[arg(long, action = ArgAction::SetTrue, overrides_with = "enable_comments")]
    no_enable_comments: bool,
}

#[inline]
fn push_json_str(buf: &mut Vec<u8>, s: &str) {
    buf.push(b'"');
    let bytes = s.as_bytes();
    let mut last = 0;
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'"' || b == b'\\' || b < 0x20 {
            if i > last {
                buf.extend_from_slice(&bytes[last..i]);
            }
            match b {
                b'"' => buf.extend_from_slice(b"\\\""),
                b'\\' => buf.extend_from_slice(b"\\\\"),
                b'\n' => buf.extend_from_slice(b"\\n"),
                b'\r' => buf.extend_from_slice(b"\\r"),
                b'\t' => buf.extend_from_slice(b"\\t"),
                0x08 => buf.extend_from_slice(b"\\b"),
                0x0c => buf.extend_from_slice(b"\\f"),
                other => {
                    const HEX: &[u8; 16] = b"0123456789abcdef";
                    buf.extend_from_slice(&[
                        b'\\',
                        b'u',
                        b'0',
                        b'0',
                        HEX[(other >> 4) as usize],
                        HEX[(other & 0xf) as usize],
                    ]);
                }
            }
            last = i + 1;
        }
    }
    if last < bytes.len() {
        buf.extend_from_slice(&bytes[last..]);
    }
    buf.push(b'"');
}

#[inline]
fn push_usize(buf: &mut Vec<u8>, mut n: usize) {
    if n == 0 {
        buf.push(b'0');
        return;
    }
    let mut tmp = [0u8; 20];
    let mut idx = 20;
    while n > 0 {
        idx -= 1;
        tmp[idx] = b'0' + (n % 10) as u8;
        n /= 10;
    }
    buf.extend_from_slice(&tmp[idx..]);
}

#[inline]
fn kind_str(kind: &DependencyKind) -> &'static str {
    match kind {
        DependencyKind::CommonJS => "CommonJS",
        DependencyKind::StaticImport => "StaticImport",
        DependencyKind::DynamicImport => "DynamicImport",
        DependencyKind::StaticExport => "StaticExport",
    }
}

/// Fast single-buffer pretty JSON writer producing byte-exact deterministic JSON.
fn write_output_json(
    path: &Path,
    entries: &[String],
    tree: &DependencyTree,
    circulars: &[Vec<String>],
    symbol_tree: Option<&SymbolTree>,
) -> io::Result<()> {
    let est_cap = tree.len() * 320 + symbol_tree.map(|s| s.len() * 512).unwrap_or(0) + 1024;
    let mut buf: Vec<u8> = Vec::with_capacity(est_cap);

    buf.extend_from_slice(b"{\n  \"circulars\": ");
    if circulars.is_empty() {
        buf.extend_from_slice(b"[]");
    } else {
        buf.extend_from_slice(b"[\n");
        for (ci, cycle) in circulars.iter().enumerate() {
            if ci > 0 {
                buf.extend_from_slice(b",\n");
            }
            if cycle.is_empty() {
                buf.extend_from_slice(b"    []");
            } else {
                buf.extend_from_slice(b"    [\n");
                for (i, item) in cycle.iter().enumerate() {
                    if i > 0 {
                        buf.extend_from_slice(b",\n");
                    }
                    buf.extend_from_slice(b"      ");
                    push_json_str(&mut buf, item);
                }
                buf.extend_from_slice(b"\n    ]");
            }
        }
        buf.extend_from_slice(b"\n  ]");
    }

    buf.extend_from_slice(b",\n  \"entries\": ");
    if entries.is_empty() {
        buf.extend_from_slice(b"[]");
    } else {
        buf.extend_from_slice(b"[\n");
        for (i, entry) in entries.iter().enumerate() {
            if i > 0 {
                buf.extend_from_slice(b",\n");
            }
            buf.extend_from_slice(b"    ");
            push_json_str(&mut buf, entry);
        }
        buf.extend_from_slice(b"\n  ]");
    }

    if let Some(sym_tree) = symbol_tree {
        buf.extend_from_slice(b",\n  \"symbol\": ");
        if sym_tree.is_empty() {
            buf.extend_from_slice(b"{}");
        } else {
            let mut sym_keys: Vec<&str> = sym_tree.keys().map(|s| s.as_str()).collect();
            sym_keys.sort_unstable();
            buf.extend_from_slice(b"{\n");
            for (ki, k) in sym_keys.iter().enumerate() {
                if ki > 0 {
                    buf.extend_from_slice(b",\n");
                }
                buf.extend_from_slice(b"    ");
                push_json_str(&mut buf, k);
                buf.extend_from_slice(b": ");
                match sym_tree[*k].as_ref() {
                    None => buf.extend_from_slice(b"null"),
                    Some(node) => {
                        buf.extend_from_slice(b"{\n      \"exports\": ");
                        if node.exports.is_empty() {
                            buf.extend_from_slice(b"[]");
                        } else {
                            buf.extend_from_slice(b"[\n");
                            for (ei, exp) in node.exports.iter().enumerate() {
                                if ei > 0 {
                                    buf.extend_from_slice(b",\n");
                                }
                                buf.extend_from_slice(b"        {\n          \"depends_on\": ");
                                if exp.depends_on.is_empty() {
                                    buf.extend_from_slice(b"[]");
                                } else {
                                    buf.extend_from_slice(b"[\n");
                                    for (di, &dep_id) in exp.depends_on.iter().enumerate() {
                                        if di > 0 {
                                            buf.extend_from_slice(b",\n");
                                        }
                                        buf.extend_from_slice(b"            ");
                                        push_usize(&mut buf, dep_id);
                                    }
                                    buf.extend_from_slice(b"\n          ]");
                                }
                                buf.extend_from_slice(b",\n          \"exported\": ");
                                push_json_str(&mut buf, &exp.exported);
                                buf.extend_from_slice(b",\n          \"local\": ");
                                push_json_str(&mut buf, &exp.local);
                                buf.extend_from_slice(b",\n          \"reexport_source\": ");
                                match &exp.reexport_source {
                                    Some(src) => push_json_str(&mut buf, src),
                                    None => buf.extend_from_slice(b"null"),
                                }
                                buf.extend_from_slice(b"\n        }");
                            }
                            buf.extend_from_slice(b"\n      ]");
                        }
                        buf.extend_from_slice(b",\n      \"imports\": ");
                        if node.imports.is_empty() {
                            buf.extend_from_slice(b"[]");
                        } else {
                            buf.extend_from_slice(b"[\n");
                            for (ii, imp) in node.imports.iter().enumerate() {
                                if ii > 0 {
                                    buf.extend_from_slice(b",\n");
                                }
                                buf.extend_from_slice(b"        {\n          \"id\": ");
                                push_usize(&mut buf, imp.id);
                                buf.extend_from_slice(b",\n          \"imported\": ");
                                push_json_str(&mut buf, &imp.imported);
                                buf.extend_from_slice(b",\n          \"local\": ");
                                push_json_str(&mut buf, &imp.local);
                                buf.extend_from_slice(b",\n          \"source\": ");
                                push_json_str(&mut buf, &imp.source);
                                buf.extend_from_slice(b"\n        }");
                            }
                            buf.extend_from_slice(b"\n      ]");
                        }
                        buf.extend_from_slice(b"\n    }");
                    }
                }
            }
            buf.extend_from_slice(b"\n  }");
        }
    }

    buf.extend_from_slice(b",\n  \"tree\": ");
    if tree.is_empty() {
        buf.extend_from_slice(b"{}");
    } else {
        let keys: Vec<&str> = canonical_tree_keys(tree, entries);
        buf.extend_from_slice(b"{\n");
        for (ki, k) in keys.iter().enumerate() {
            if ki > 0 {
                buf.extend_from_slice(b",\n");
            }
            buf.extend_from_slice(b"    ");
            push_json_str(&mut buf, k);
            buf.extend_from_slice(b": ");
            match tree[*k].as_ref() {
                None => buf.extend_from_slice(b"null"),
                Some(deps) if deps.is_empty() => buf.extend_from_slice(b"[]"),
                Some(deps) => {
                    buf.extend_from_slice(b"[\n");
                    for (di, dep) in deps.iter().enumerate() {
                        if di > 0 {
                            buf.extend_from_slice(b",\n");
                        }
                        buf.extend_from_slice(b"      {\n        \"id\": ");
                        match &dep.id {
                            Some(id) => push_json_str(&mut buf, id),
                            None => buf.extend_from_slice(b"null"),
                        }
                        buf.extend_from_slice(b",\n        \"issuer\": ");
                        push_json_str(&mut buf, &dep.issuer);
                        buf.extend_from_slice(b",\n        \"kind\": \"");
                        buf.extend_from_slice(kind_str(&dep.kind).as_bytes());
                        buf.extend_from_slice(b"\",\n        \"request\": ");
                        push_json_str(&mut buf, &dep.request);
                        buf.extend_from_slice(b"\n      }");
                    }
                    buf.extend_from_slice(b"\n    ]");
                }
            }
        }
        buf.extend_from_slice(b"\n  }");
    }

    buf.extend_from_slice(b"\n}");
    let mut file = File::create(path)?;
    file.write_all(&buf)?;
    Ok(())
}

fn resolve_bool_flag(pos: bool, neg: bool, config_val: Option<bool>, default: bool) -> bool {
    if pos {
        true
    } else if neg {
        false
    } else {
        config_val.unwrap_or(default)
    }
}

fn normalize_circular_id(context: &str, id: &str) -> String {
    let full = if Path::new(id).is_absolute() {
        PathBuf::from(id)
    } else {
        join_paths(&[Path::new(context), Path::new(id)])
    };
    relative_path(context, &full)
}

fn parse_skip_imports(raw: &[String], context: &str) -> Result<Vec<SkippedImport>, String> {
    let mut result = Vec::new();
    for entry in raw {
        for item in entry.split(',').filter(|s| !s.is_empty()) {
            let parts: Vec<&str> = item.split(':').collect();
            if parts.len() != 2 || parts[0].is_empty() || parts[1].is_empty() {
                return Err(format!(
                    "Invalid skipImports rule \"{}\": skip import should be in the format ISSUER:DEPENDENCY",
                    item
                ));
            }
            let issuer = normalize_circular_id(context, parts[0]);
            let dependency = normalize_circular_id(context, parts[1]);
            Regex::new(&issuer).map_err(|e| {
                format!(
                    "Invalid skipImports regexp in rule \"{}\" (issuer \"{}\"): {}",
                    item, issuer, e
                )
            })?;
            Regex::new(&dependency).map_err(|e| {
                format!(
                    "Invalid skipImports regexp in rule \"{}\" (dependency \"{}\"): {}",
                    item, dependency, e
                )
            })?;
            let pair_pattern = format!(
                "^(?:{})$",
                skipped_import_pair_pattern(&issuer, &dependency)
            );
            Regex::new(&pair_pattern).map_err(|e| {
                format!(
                    "Invalid skipImports regexp in rule \"{}\": {}",
                    item, e
                )
            })?;
            result.push((issuer, dependency));
        }
    }
    create_skipped_imports_regex(&result)?;
    Ok(result)
}

fn compile_regex_list(patterns: &[String]) -> Result<Vec<Regex>, String> {
    patterns
        .iter()
        .map(|p| Regex::new(p).map_err(|e| format!("Invalid regexp \"{}\": {}", p, e)))
        .collect()
}

fn never_match_regex() -> Regex {
    Regex::new("a^").unwrap()
}

enum ScanOp {
    Enter(PathBuf),
    Exit(PathBuf),
}

fn collect_files_recursive(
    base_dir: &Path,
    fs_cache: &FsCache,
    include_file: impl Fn(&Path) -> bool,
    dedup_dirs_globally: bool,
) -> GlobOutput {
    let mut out = Vec::new();
    let mut diagnostics = Vec::new();
    if !fs_cache.is_dir(base_dir) {
        return GlobOutput {
            paths: out,
            diagnostics,
        };
    }

    let mut visited_dirs: HashSet<PathBuf> = HashSet::new();
    let mut stack = vec![ScanOp::Enter(base_dir.to_path_buf())];
    while let Some(op) = stack.pop() {
        let dir = match op {
            ScanOp::Exit(canon_dir) => {
                visited_dirs.remove(&canon_dir);
                continue;
            }
            ScanOp::Enter(dir) => dir,
        };
        let canon_dir = fs_cache.canonicalize(&dir);
        if !visited_dirs.insert(canon_dir.clone()) {
            continue;
        }
        if !dedup_dirs_globally {
            stack.push(ScanOp::Exit(canon_dir));
        }
        let Some(entries) = fs_cache.get_dir(&dir) else {
            let message = match fs::read_dir(&dir) {
                Err(err) => err.to_string(),
                Ok(_) => "failed to read directory".to_string(),
            };
            diagnostics.push(GlobError::Traversal {
                path: dir.clone(),
                message,
            });
            continue;
        };
        for (name, &kind) in &entries.entries {
            match kind {
                EntryKind::Dir => {
                    stack.push(ScanOp::Enter(dir.join(name)));
                }
                EntryKind::File => {
                    let full = dir.join(name);
                    if include_file(&full) {
                        out.push(full);
                    }
                }
                EntryKind::Symlink => {
                    let full = dir.join(name);
                    if fs_cache.is_dir(&full) {
                        stack.push(ScanOp::Enter(full));
                    } else if fs_cache.is_file(&full) && include_file(&full) {
                        out.push(full);
                    }
                }
                EntryKind::Other => {}
            }
        }
    }
    out.sort_unstable();
    out.dedup();
    GlobOutput {
        paths: out,
        diagnostics,
    }
}

fn has_recursive_glob(pattern: &str) -> bool {
    pattern.split('/').any(|component| component == "**")
}

fn static_glob_prefix(full_pattern: &str) -> PathBuf {
    let bytes = full_pattern.as_bytes();
    let Some(meta_pos) = bytes
        .iter()
        .position(|b| matches!(b, b'*' | b'?' | b'['))
    else {
        return PathBuf::from(full_pattern);
    };
    let Some(slash_pos) = full_pattern[..meta_pos].rfind('/') else {
        return PathBuf::from(".");
    };
    let end = if slash_pos == 0 || (slash_pos == 2 && bytes.get(1) == Some(&b':')) {
        slash_pos + 1
    } else {
        slash_pos
    };
    if end == 0 {
        PathBuf::from(".")
    } else {
        PathBuf::from(&full_pattern[..end])
    }
}

fn try_recursive_glob_files_unused(
    pattern: &str,
    original_pattern: &str,
    cwd: &Path,
    fs_cache: &FsCache,
) -> Result<GlobOutput, GlobError> {
    let normalized = normalize_slashes(pattern);
    let full_pattern = if Path::new(&normalized).is_absolute() {
        normalized.clone()
    } else {
        let joined = join_paths(&[cwd, Path::new(&normalized)]);
        normalize_slashes(&joined.to_string_lossy())
    };
    let compiled = glob::Pattern::new(&full_pattern).map_err(|err| GlobError::InvalidPattern {
        pattern: original_pattern.to_string(),
        message: err.to_string(),
    })?;
    let mut match_options = glob::MatchOptions::new();
    match_options.require_literal_separator = true;

    let terminal_recursive_only = normalized
        .trim_end_matches('/')
        .split('/')
        .next_back()
        == Some("**");
    let scan_root = static_glob_prefix(&full_pattern);
    let collected = collect_files_recursive(
        &scan_root,
        fs_cache,
        |path| {
            if terminal_recursive_only {
                return false;
            }
            let normalized_path = if cfg!(windows) {
                normalize_slashes(&path.to_string_lossy())
            } else {
                path.to_string_lossy().into_owned()
            };
            compiled.matches_with(&normalized_path, match_options)
        },
        false,
    );
    let mut matches = collected.paths;

    if matches.is_empty() {
        let direct = if Path::new(&normalized).is_absolute() {
            PathBuf::from(&normalized)
        } else {
            join_paths(&[cwd, Path::new(&normalized)])
        };
        if fs_cache.is_file(&direct) {
            matches.push(direct);
        }
    }

    matches.sort();
    Ok(GlobOutput {
        paths: matches,
        diagnostics: collected.diagnostics,
    })
}

fn try_glob_files_unused_single(
    pattern: &str,
    original_pattern: &str,
    cwd: &Path,
    fs_cache: &FsCache,
) -> Result<GlobOutput, GlobError> {
    let normalized = normalize_slashes(pattern);
    if has_recursive_glob(&normalized) {
        try_recursive_glob_files_unused(pattern, original_pattern, cwd, fs_cache)
    } else {
        try_glob_files_single(
            pattern,
            original_pattern,
            cwd,
            GlobOptions { files_only: true },
        )
    }
}

fn try_glob_files_unused(
    pattern: &str,
    cwd: &Path,
    fs_cache: &FsCache,
) -> Result<GlobOutput, GlobError> {
    if let Some(expanded) = expand_brace_patterns(pattern)? {
        let mut paths = Vec::new();
        let mut diagnostics = Vec::new();
        for p in expanded {
            let sub = try_glob_files_unused_single(&p, pattern, cwd, fs_cache)?;
            diagnostics.extend(sub.diagnostics);
            paths.extend(sub.paths);
        }
        paths.sort();
        paths.dedup();
        if !paths.is_empty() {
            return Ok(GlobOutput { paths, diagnostics });
        }
        let literal = try_glob_files_unused_single(pattern, pattern, cwd, fs_cache)?;
        diagnostics.extend(literal.diagnostics);
        return Ok(GlobOutput {
            paths: literal.paths,
            diagnostics,
        });
    }
    try_glob_files_unused_single(pattern, pattern, cwd, fs_cache)
}

fn fast_glob_unused(
    pattern: &str,
    cwd: &Path,
    fs_cache: &FsCache,
) -> Result<GlobOutput, GlobError> {
    let normalized = normalize_slashes(pattern);
    if let Some((prefix_raw, suffix_raw)) = normalized.split_once("/**/") {
        if !prefix_raw.contains('*')
            && !prefix_raw.contains('?')
            && !prefix_raw.contains('[')
            && !prefix_raw.contains('{')
            && !prefix_raw.contains('}')
            && !suffix_raw.contains('/')
            && !suffix_raw.contains('?')
            && !suffix_raw.contains('[')
            && !suffix_raw.contains('{')
            && !suffix_raw.contains('}')
        {
            if let Some(ext_filter) = suffix_raw.strip_prefix('*') {
                if ext_filter.is_empty() || ext_filter == ".*" || !ext_filter.contains('*') {
                    let base_dir = if Path::new(prefix_raw).is_absolute() {
                        PathBuf::from(prefix_raw)
                    } else {
                        join_paths(&[cwd, Path::new(prefix_raw)])
                    };
                    if fs_cache.is_dir(&base_dir) {
                        let collected = collect_files_recursive(
                            &base_dir,
                            fs_cache,
                            |path| {
                                let Some(name_str) = path
                                    .file_name()
                                    .and_then(|name| name.to_str())
                                else {
                                    return false;
                                };
                                if ext_filter.is_empty() {
                                    true
                                } else if ext_filter == ".*" {
                                    name_str.contains('.')
                                } else {
                                    name_str.ends_with(ext_filter)
                                }
                            },
                            true,
                        );
                        let mut out: Vec<PathBuf> = collected
                            .paths
                            .into_iter()
                            .map(|path| fs_cache.canonicalize(&path))
                            .collect();
                        out.sort_unstable();
                        out.dedup();
                        return Ok(GlobOutput {
                            paths: out,
                            diagnostics: collected.diagnostics,
                        });
                    }
                }
            }
        }
    }

    let glob_out = try_glob_files_unused(pattern, cwd, fs_cache)?;
    let mut paths: Vec<PathBuf> = glob_out
        .paths
        .into_iter()
        .filter(|p| fs_cache.is_file(p))
        .map(|p| fs_cache.canonicalize(&p))
        .collect();
    paths.sort_unstable();
    paths.dedup();
    Ok(GlobOutput {
        paths,
        diagnostics: glob_out.diagnostics,
    })
}

// Upstream dpdm also takes explicit boolean values, such as "--tree false"
// and "-T true". Normalize those forms before clap so the values don't become
// bogus input files. Leave bare flags, other options, and arguments after "--" alone.
fn normalize_boolean_args(args: impl IntoIterator<Item = OsString>) -> Vec<OsString> {
    let mut args = args.into_iter().peekable();
    let mut normalized = Vec::new();
    normalized.extend(args.next()); // program name
    while let Some(arg) = args.next() {
        if arg == OsStr::new("--") {
            normalized.push(arg);
            normalized.extend(args);
            break;
        }
        let Some(raw) = arg.to_str() else {
            normalized.push(arg);
            continue;
        };
        let (flag, inline) = raw
            .split_once('=')
            .map_or((raw, None), |(flag, value)| (flag, Some(value)));
        let names = match flag {
            "--tree" => Some(("--tree", "--no-tree")),
            "--warning" => Some(("--warning", "--no-warning")),
            "--circular" => Some(("--circular", "--no-circular")),
            "--progress" => Some(("--progress", "--no-progress")),
            "-T" | "--transform" => Some(("--transform", "--no-transform")),
            "-S" | "--symbol" => Some(("--symbol", "--no-symbol")),
            "--group-by-package" => Some(("--group-by-package", "--no-group-by-package")),
            "--enable-comments" => Some(("--enable-comments", "--no-enable-comments")),
            _ => None,
        };
        let Some((enable, disable)) = names else {
            normalized.push(arg);
            continue;
        };
        let value = inline.or_else(|| args.peek().and_then(|next| next.to_str()));
        if let Some(value @ ("true" | "false")) = value {
            normalized.push(OsString::from(if value == "true" { enable } else { disable }));
            if inline.is_none() {
                args.next();
            }
        } else {
            normalized.push(arg);
        }
    }
    normalized
}

pub fn run_cli<I, T>(raw_args: I) -> i32
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let profile = std::env::var_os("DPDM_PROFILE").is_some();
    let t_main = Instant::now();
    let args = match Args::try_parse_from(normalize_boolean_args(raw_args.into_iter().map(Into::into))) {
        Ok(a) => a,
        Err(e) => {
            let _ = e.print();
            let _ = io::stdout().flush();
            let _ = io::stderr().flush();
            return e.exit_code();
        }
    };

    let process_cwd = match std::env::current_dir() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("Failed to determine current directory: {}", e);
            return 1;
        }
    };

    let config_search_cwd = match &args.cwd {
        Some(cwd) => {
            let p = if Path::new(cwd).is_absolute() {
                PathBuf::from(cwd)
            } else {
                join_paths(&[&process_cwd, Path::new(cwd)])
            };
            crate::utils::path::canonicalize_clean(&p).unwrap_or(p)
        }
        None => process_cwd.clone(),
    };

    let config: Config = match load_config(&config_search_cwd, args.config.as_deref()) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{}", e);
            return 1;
        }
    };

    let files: Vec<String> = if !args.files.is_empty() {
        args.files.clone()
    } else {
        config
            .files
            .clone()
            .map(|f| f.into_vec())
            .unwrap_or_default()
    };

    if files.is_empty() {
        let _ = Args::command().print_help();
        println!("\nMissing entry file");
        return 1;
    }

    let exit_cases: HashSet<&str> = ["circular"].iter().cloned().collect();
    let mut exit_codes: Vec<(String, i32)> = Vec::new();
    let exit_code_str = args
        .exit_code
        .clone()
        .or_else(|| config.exit_code.clone())
        .unwrap_or_default();

    if !exit_code_str.is_empty() {
        for c in exit_code_str.split(',') {
            let parts: Vec<&str> = c.split(':').collect();
            if parts.len() != 2 {
                eprintln!("Invalid exit code format");
                return 1;
            }
            let label = parts[0];
            let code: i32 = match parts[1].parse() {
                Ok(v) => v,
                Err(_) => {
                    eprintln!("exit code should be a number");
                    return 1;
                }
            };

            if !exit_cases.contains(label) {
                eprintln!("unsupported exit case \"{}\"", label);
                return 1;
            }
            exit_codes.push((label.to_string(), code));
        }
    }

    let cwd_raw = args
        .cwd
        .clone()
        .or_else(|| config.cwd.clone())
        .unwrap_or_else(|| process_cwd.to_string_lossy().into_owned());
    let cwd_path = {
        let p = if Path::new(&cwd_raw).is_absolute() {
            PathBuf::from(&cwd_raw)
        } else {
            join_paths(&[&process_cwd, Path::new(&cwd_raw)])
        };
        crate::utils::path::canonicalize_clean(&p).unwrap_or(p)
    };
    let cwd = cwd_path.to_string_lossy().into_owned();

    let context_raw = args.context.clone().or_else(|| config.context.clone());
    let context_path = match context_raw {
        Some(ctx) => {
            let p = if Path::new(&ctx).is_absolute() {
                PathBuf::from(&ctx)
            } else {
                join_paths(&[&cwd_path, Path::new(&ctx)])
            };
            crate::utils::path::canonicalize_clean(&p).unwrap_or(p)
        }
        None => cwd_path.clone(),
    };
    let context = context_path.to_string_lossy().into_owned();

    let show_tree = resolve_bool_flag(args.tree, args.no_tree, config.tree, true);
    let show_circular = resolve_bool_flag(args.circular, args.no_circular, config.circular, true);
    let show_warning = resolve_bool_flag(args.warning, args.no_warning, config.warning, true);
    let show_progress = resolve_bool_flag(
        args.progress,
        args.no_progress,
        config.progress,
        default_progress_enabled(),
    );
    let group_by_package = resolve_bool_flag(
        args.group_by_package,
        args.no_group_by_package,
        config.group_by_package,
        false,
    );
    let transform = resolve_bool_flag(args.transform, args.no_transform, config.transform, false);
    let enable_comments = resolve_bool_flag(
        args.enable_comments,
        args.no_enable_comments,
        config.enable_comments,
        false,
    );
    let symbol = resolve_bool_flag(args.symbol, args.no_symbol, config.symbol, false);

    let skip_dynamic_imports = args
        .skip_dynamic_imports
        .or(config.skip_dynamic_imports);

    let output = args.output.clone().or_else(|| config.output.clone());
    let detect_unused_files_from = args
        .detect_unused_files_from
        .clone()
        .or_else(|| config.detect_unused_files_from.clone());

    let skip_imports_raw: Vec<String> = if !args.skip_imports.is_empty() {
        args.skip_imports.clone()
    } else {
        config
            .skip_imports
            .clone()
            .map(|v| v.into_vec())
            .unwrap_or_default()
    };
    let skipped_imports = match parse_skip_imports(&skip_imports_raw, &context) {
        Ok(list) => list,
        Err(e) => {
            eprintln!("{}", e);
            return 1;
        }
    };

    let ignore_miss_raw: Vec<String> = if !args.ignore_miss_warning.is_empty() {
        args.ignore_miss_warning.clone()
    } else {
        config
            .ignore_miss_warning
            .clone()
            .or_else(|| config.ignore_miss_warnings.clone())
            .map(|v| v.into_vec())
            .unwrap_or_default()
    };
    let ignore_skip_raw: Vec<String> = if !args.ignore_skip_warning.is_empty() {
        args.ignore_skip_warning.clone()
    } else {
        config
            .ignore_skip_warning
            .clone()
            .or_else(|| config.ignore_skip_warnings.clone())
            .map(|v| v.into_vec())
            .unwrap_or_default()
    };

    let warning_options = WarningOptions {
        ignore_miss_warnings: match compile_regex_list(&ignore_miss_raw) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("{}", e);
                return 1;
            }
        },
        ignore_skip_warnings: match compile_regex_list(&ignore_skip_raw) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("{}", e);
                return 1;
            }
        },
    };

    let mut extensions = if let Some(ext_str) = &args.extensions {
        let raw: Vec<String> = ext_str.split(',').map(String::from).collect();
        normalize_ext_list(&raw)
    } else if let Some(ext_cfg) = config.extensions.clone() {
        normalize_ext_list(&ext_cfg.into_comma_vec())
    } else {
        default_extensions()
    };
    if !extensions.contains(&String::new()) {
        extensions.insert(0, String::new());
    }

    let js = if let Some(js_str) = &args.js {
        let raw: Vec<String> = js_str.split(',').map(String::from).collect();
        normalize_ext_list(&raw)
    } else if let Some(js_cfg) = config.js.clone() {
        normalize_ext_list(&js_cfg.into_comma_vec())
    } else {
        default_js_extensions()
    };

    let include_str = args
        .include
        .clone()
        .or_else(|| config.include.clone())
        .unwrap_or_else(|| ".*".to_string());
    let include = if include_str.is_empty() {
        Regex::new(".*").unwrap()
    } else {
        match Regex::new(&include_str) {
            Ok(re) => re,
            Err(e) => {
                eprintln!("Invalid --include regexp \"{}\": {}", include_str, e);
                return 1;
            }
        }
    };

    let exclude_opt = args.exclude.clone().or_else(|| config.exclude.clone());
    let exclude = match exclude_opt {
        Some(s) if s.is_empty() => never_match_regex(),
        Some(s) => match Regex::new(&s) {
            Ok(re) => re,
            Err(e) => {
                eprintln!("Invalid --exclude regexp \"{}\": {}", s, e);
                return 1;
            }
        },
        None => Regex::new("node_modules").unwrap(),
    };

    let tsconfig = args.tsconfig.clone().or_else(|| config.tsconfig.clone());

    let raw_options = ParseOptions {
        cwd: cwd.clone(),
        context: context.clone(),
        extensions,
        js,
        include,
        exclude,
        tsconfig,
        tsconfig_is_explicit: None,
        transform,
        symbol,
        skip_dynamic_imports: skip_dynamic_imports == Some(SkipDynamicImports::Tree),
        enable_comments,
        is_module: IsModule::Unknown,
        progress: None,
        on_progress: None,
    };

    let mut options = match try_normalize_options(Some(raw_options)) {
        Ok(opts) => opts,
        Err(err) => {
            eprintln!("{}", err);
            return 1;
        }
    };

    let progress = Progress::start(show_progress);
    options.progress = Some(progress.clone());

    let t_before_parse = t_main.elapsed();
    let parse_res = match try_parse_dependency_tree_sync(&files, &options) {
        Ok(res) => res,
        Err(err) => {
            progress.fail(&err);
            return 1;
        }
    };
    let t_after_parse = t_main.elapsed();

    let dependency_tree: DependencyTree = parse_res.tree;
    let symbol_tree: SymbolTree = parse_res.symbol_tree;
    let entries: Vec<String> = parse_res.entries;
    let fs_cache = parse_res.fs_cache;
    let tsconfig_diagnostics = parse_res.tsconfig_diagnostics;
    let glob_diagnostics = parse_res.glob_diagnostics;

    if dependency_tree.is_empty() {
        progress.fail("No entry files were matched.");
        return 1;
    }

    progress.succeed_analyze_done();

    let mut pkg_cache = PackageNameCache::new(&fs_cache);
    let grouped_tree_opt = if group_by_package {
        Some(group_dependency_tree_by_package_cached(
            &dependency_tree,
            &context,
            &mut pkg_cache,
        ))
    } else {
        None
    };
    let displayed_tree: &DependencyTree = grouped_tree_opt.as_ref().unwrap_or(&dependency_tree);

    let displayed_entries: Vec<String> = if group_by_package {
        group_entries_by_package_cached(&entries, &context, &mut pkg_cache)
    } else {
        entries.clone()
    };

    let skip_dyn_circular = skip_dynamic_imports == Some(SkipDynamicImports::Circular);
    let circulars: Vec<Vec<String>> = if show_circular || output.is_some() || !exit_codes.is_empty()
    {
        if group_by_package {
            let mut combined = match try_parse_circular_with_entries(
                displayed_tree,
                &displayed_entries,
                skip_dyn_circular,
                &skipped_imports,
            ) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("{}", e);
                    return 1;
                }
            };
            let file_circulars = match try_parse_circular_with_entries(
                &dependency_tree,
                &entries,
                skip_dyn_circular,
                &skipped_imports,
            ) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("{}", e);
                    return 1;
                }
            };
            combined.extend(group_circulars_by_package_cached(
                &file_circulars,
                &context,
                &mut pkg_cache,
            ));
            unique_circulars(combined)
        } else {
            match try_parse_circular_with_entries(
                displayed_tree,
                &entries,
                skip_dyn_circular,
                &skipped_imports,
            ) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("{}", e);
                    return 1;
                }
            }
        }
    } else {
        vec![]
    };
    let t_after_circ = t_main.elapsed();

    let stdout = io::stdout();
    let mut out = BufWriter::with_capacity(64 * 1024, stdout.lock());

    if output.is_some() || show_tree {
        if let Some(ref output_path) = output {
            let resolved_out = if Path::new(output_path).is_absolute() {
                PathBuf::from(output_path)
            } else {
                join_paths(&[&process_cwd, Path::new(output_path)])
            };
            if let Some(parent) = resolved_out.parent() {
                let _ = fs::create_dir_all(parent);
            }
            if let Err(e) = write_output_json(
                &resolved_out,
                &displayed_entries,
                displayed_tree,
                &circulars,
                if symbol { Some(&symbol_tree) } else { None },
            ) {
                eprintln!("Failed to write JSON: {}", e);
                return 1;
            }
        }

        if show_tree {
            let _ = writeln!(
                out,
                "{}",
                if group_by_package {
                    "• Package Dependencies Tree".bold()
                } else {
                    "• Dependencies Tree".bold()
                }
            );
            let _ = writeln!(out, "{}", pretty_tree(displayed_tree, &displayed_entries, ""));
            let _ = writeln!(out);
        }
    }
    let t_after_json_tree = t_main.elapsed();

    let is_circular_empty = circulars.is_empty();
    if show_circular {
        let title = if group_by_package {
            "• Package Circular Dependencies"
        } else {
            "• Circular Dependencies"
        };
        let _ = writeln!(
            out,
            "{}",
            title
                .bold()
                .color(if is_circular_empty { "green" } else { "red" })
        );
        if is_circular_empty {
            let _ = writeln!(out, "🚀 No circular dependencies found.");
        } else {
            let _ = writeln!(out, "{}", utils::pretty::pretty_circular(&circulars, "  "));
        }
    }

    if show_warning {
        let mut warnings = parse_warnings(&dependency_tree, &warning_options);
        for diag in &tsconfig_diagnostics {
            warnings.push(diag.format_warning(&context));
        }
        for diag in &glob_diagnostics {
            warnings.push(diag.format_warning(&context));
        }
        let _ = writeln!(out, "\n{}", "• Warnings".bold().yellow());
        let _ = writeln!(out, "{}", utils::pretty::pretty_warning(&warnings, "  "));
    }

    if let Some(detect_unused) = detect_unused_files_from {
        let glob_out = match fast_glob_unused(&detect_unused, &cwd_path, &fs_cache) {
            Ok(out_res) => out_res,
            Err(err) => {
                let _ = out.flush();
                eprintln!("{}", err);
                return 1;
            }
        };
        let all_files = glob_out.paths;
        let total_count = all_files.len();
        let mut unused_files: Vec<String> = all_files
            .into_iter()
            .map(|v| shorten_path(&v.to_string_lossy(), &context))
            .filter(|v| !dependency_tree.contains_key(v))
            .collect();
        unused_files.sort_unstable();
        let _ = writeln!(out, "{}", "• Unused files".bold().cyan());
        for diag in &glob_out.diagnostics {
            let _ = writeln!(
                out,
                "{}",
                format!("  ⚠️ {}", diag.format_warning(&context)).yellow()
            );
        }
        if total_count == 0 {
            let _ = writeln!(
                out,
                "{}",
                format!(
                    "  ⚠️ Warning: pattern \"{}\" matched 0 files in \"{}\". Check the pattern for typos.",
                    detect_unused,
                    cwd_path.display()
                )
                .bold()
                .yellow()
            );
        } else if unused_files.is_empty() {
            let _ = writeln!(
                out,
                "{}",
                format!(
                    "  ✅ Congratulations, no unused file was found in your project. (total: {}, used: {})",
                    total_count,
                    dependency_tree.len()
                )
                .bold()
                .green()
            );
        } else {
            let len = unused_files.len().to_string().len();
            for (i, f) in unused_files.iter().enumerate() {
                let _ = writeln!(out, "{:0width$}) {}", i, f, width = len);
            }
        }
    }

    let _ = out.flush();

    if profile {
        let t_end = t_main.elapsed();
        eprintln!(
            "[DPDM_MAIN] total={:.2}ms cli_cfg={:.2}ms parse={:.2}ms group+circ={:.2}ms json+tree={:.2}ms rest={:.2}ms",
            t_end.as_secs_f64() * 1000.0,
            t_before_parse.as_secs_f64() * 1000.0,
            (t_after_parse - t_before_parse).as_secs_f64() * 1000.0,
            (t_after_circ - t_after_parse).as_secs_f64() * 1000.0,
            (t_after_json_tree - t_after_circ).as_secs_f64() * 1000.0,
            (t_end - t_after_json_tree).as_secs_f64() * 1000.0,
        );
    }

    for (label, code) in exit_codes {
        if label == "circular" && !circulars.is_empty() {
            return code;
        }
    }

    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static UNIT_COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn temp_test_dir(name: &str) -> PathBuf {
        let id = UNIT_COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "dpdm_cli_unit_{}_{}_{}",
            name,
            std::process::id(),
            id
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn fast_glob_unused_filters_dirs_and_nonexistent_literals() {
        let dir = temp_test_dir("filter_fallback");
        fs::create_dir_all(dir.join("src/nested")).unwrap();
        fs::write(dir.join("src/a.ts"), "export const a = 1;\n").unwrap();
        fs::write(dir.join("src/nested/b.ts"), "export const b = 2;\n").unwrap();

        let fs_cache = FsCache::new();

        // Fallback glob `src/*` must not return `src/nested` directory
        let star = fast_glob_unused("src/*", &dir, &fs_cache).unwrap();
        assert_eq!(star.paths.len(), 1);
        assert!(star.paths[0].ends_with("a.ts"));

        // Non-existent literal path must not be reported as an unused file
        let missing = fast_glob_unused("src/does-not-exist.ts", &dir, &fs_cache).unwrap();
        assert!(missing.paths.is_empty());

        // Existing directory literal must not be reported as an unused file
        let dir_lit = fast_glob_unused("src/nested", &dir, &fs_cache).unwrap();
        assert!(dir_lit.paths.is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn fast_glob_unused_errors_on_invalid_glob_and_brace_overflow() {
        let dir = temp_test_dir("invalid_and_brace");
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(dir.join("src/a.ts"), "export const a = 1;\n").unwrap();

        let fs_cache = FsCache::new();

        let invalid = fast_glob_unused("src/[bad", &dir, &fs_cache).unwrap_err();
        assert!(matches!(invalid, GlobError::InvalidPattern { .. }));
        assert!(invalid.to_string().contains("src/[bad"));

        // 2^11 = 2048 > 1024 brace expansions
        let overflow_pat = "src/**/*.{a,b}{a,b}{a,b}{a,b}{a,b}{a,b}{a,b}{a,b}{a,b}{a,b}{a,b}.ts";
        let overflow = fast_glob_unused(overflow_pat, &dir, &fs_cache).unwrap_err();
        assert!(matches!(
            overflow,
            GlobError::BraceExpansionLimit { limit: 1024, .. }
        ));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn fast_glob_unused_expands_braces_before_recursive_fallback() {
        let dir = temp_test_dir("brace_recursive_fallback");
        fs::create_dir_all(dir.join("src/nested")).unwrap();
        fs::write(dir.join("src/a.ts"), "export const a = 1;\n").unwrap();
        fs::write(dir.join("src/nested/b.tsx"), "export const b = 1;\n").unwrap();
        fs::write(dir.join("src/nested/c.js"), "export const c = 1;\n").unwrap();

        let fs_cache = FsCache::new();
        let res = fast_glob_unused("src/**/*.{ts,tsx}", &dir, &fs_cache).unwrap();
        let _ = fs::remove_dir_all(&dir);

        assert_eq!(res.paths.len(), 2, "unexpected files: {:?}", res.paths);
        assert!(res.paths.iter().any(|p| p.ends_with("a.ts")));
        assert!(res.paths.iter().any(|p| p.ends_with("b.tsx")));
    }

    #[test]
    fn fast_glob_unused_recursive_fallback_matches_glob_crate() {
        let dir = temp_test_dir("recursive_fallback_semantics");
        fs::create_dir_all(dir.join("src/nested/deeper")).unwrap();
        fs::write(dir.join("src/index.ts"), "export const a = 1;\n").unwrap();
        fs::write(dir.join("src/used.ts"), "export const u = 1;\n").unwrap();
        fs::write(dir.join("src/nested/deep.ts"), "export const d = 1;\n").unwrap();
        fs::write(dir.join("src/nested/index.tsx"), "export const x = 1;\n").unwrap();
        fs::write(dir.join("src/nested/.hidden.ts"), "export const h = 1;\n").unwrap();
        fs::write(dir.join("src/nested/deeper/index.ts"), "export const di = 1;\n").unwrap();
        fs::write(dir.join("src/other.txt"), "text\n").unwrap();

        let fs_cache = FsCache::new();
        let mut results = Vec::new();
        for pattern in [
            "src/**/*.t?",
            "src/**/[u]sed.ts",
            "src/**/index?.ts",
            "src/**",
            "src/**/**/index.ts",
            "src/**/nested/*.ts",
            "src/*/**/*.ts",
            "src/**/deep*.ts",
            "src/**/*hidden.ts",
            "src/**/.hidden.ts",
        ] {
            let actual = fast_glob_unused(pattern, &dir, &fs_cache).unwrap();
            let normalized = normalize_slashes(pattern);
            let joined = join_paths(&[&dir, Path::new(&normalized)]);
            let full_pattern = normalize_slashes(&joined.to_string_lossy());
            let mut expected: Vec<PathBuf> = glob::glob(&full_pattern)
                .unwrap()
                .filter_map(std::result::Result::ok)
                .filter(|path| path.is_file())
                .map(|path| fs_cache.canonicalize(&path))
                .collect();
            expected.sort_unstable();
            expected.dedup();
            results.push((pattern, actual.paths, expected));
        }
        let _ = fs::remove_dir_all(&dir);

        for (pattern, actual, expected) in results {
            assert_eq!(actual, expected, "pattern {}", pattern);
        }
    }

    #[cfg(unix)]
    #[test]
    fn fast_glob_unused_reports_unreadable_directories() {
        use std::os::unix::fs::PermissionsExt;

        if unsafe { libc::geteuid() } == 0 {
            return;
        }

        let dir = temp_test_dir("unreadable_dir");
        fs::create_dir_all(dir.join("src/secret")).unwrap();
        fs::write(dir.join("src/a.ts"), "export const a = 1;\n").unwrap();
        fs::write(dir.join("src/secret/hidden.ts"), "export const hidden = 2;\n").unwrap();
        fs::set_permissions(dir.join("src/secret"), fs::Permissions::from_mode(0o000)).unwrap();

        let fs_cache = FsCache::new();
        let res = fast_glob_unused("src/**/*.ts", &dir, &fs_cache).unwrap();

        let _ = fs::set_permissions(dir.join("src/secret"), fs::Permissions::from_mode(0o755));
        let _ = fs::remove_dir_all(&dir);

        assert!(res.paths.iter().any(|p| p.ends_with("a.ts")));
        assert!(!res.paths.iter().any(|p| p.ends_with("hidden.ts")));
        assert!(res.diagnostics.iter().any(|diag| matches!(
            diag,
            GlobError::Traversal { path, .. } if path.ends_with("secret")
        )));
    }

    #[cfg(unix)]
    #[test]
    fn fast_glob_unused_terminates_on_symlink_directory_cycle() {
        use std::os::unix::fs::symlink;

        let dir = temp_test_dir("symlink_cycle");
        fs::create_dir_all(dir.join("src/sub")).unwrap();
        fs::write(dir.join("src/index.ts"), "export const a = 1;\n").unwrap();
        fs::write(dir.join("src/sub/leaf.ts"), "export const b = 2;\n").unwrap();

        // Create symlink pointing back to ancestor `src` and to `sub`
        symlink(dir.join("src"), dir.join("src/sub/loop_to_src")).unwrap();
        symlink(dir.join("src/sub"), dir.join("src/alias_sub")).unwrap();

        let fs_cache = FsCache::new();
        let res = fast_glob_unused("src/**/*.ts", &dir, &fs_cache).unwrap();
        assert_eq!(res.paths.len(), 2, "unexpected files: {:?}", res.paths);
        assert!(res.paths.iter().any(|p| p.ends_with("index.ts")));
        assert!(res.paths.iter().any(|p| p.ends_with("leaf.ts")));

        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn fast_glob_unused_preserves_matching_symlink_alias_paths() {
        use std::os::unix::fs::symlink;

        let dir = temp_test_dir("symlink_alias_matching");
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::create_dir_all(dir.join("target")).unwrap();
        fs::write(dir.join("src/index.ts"), "export const a = 1;\n").unwrap();
        fs::write(dir.join("target/leaf.ts"), "export const b = 2;\n").unwrap();
        symlink(dir.join("target"), dir.join("src/a-link")).unwrap();
        symlink(dir.join("target"), dir.join("src/b-link")).unwrap();

        let fs_cache = FsCache::new();
        let a_res = fast_glob_unused("src/a*/**/*.ts", &dir, &fs_cache).unwrap();
        let b_res = fast_glob_unused("src/b*/**/*.ts", &dir, &fs_cache).unwrap();

        let _ = fs::remove_dir_all(&dir);

        assert_eq!(a_res.paths.len(), 1, "unexpected files: {:?}", a_res.paths);
        assert_eq!(b_res.paths.len(), 1, "unexpected files: {:?}", b_res.paths);
        assert!(a_res.paths[0].ends_with("leaf.ts"));
        assert!(b_res.paths[0].ends_with("leaf.ts"));
    }

    fn norm(args: &[&str]) -> Vec<String> {
        normalize_boolean_args(args.iter().map(OsString::from))
            .into_iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn normalize_boolean_args_handles_symbol_and_group_by_package() {
        assert_eq!(
            norm(&["dpdm", "--symbol", "false", "src/index.ts"]),
            vec!["dpdm", "--no-symbol", "src/index.ts"]
        );
        assert_eq!(
            norm(&["dpdm", "-S", "false", "src/index.ts"]),
            vec!["dpdm", "--no-symbol", "src/index.ts"]
        );
        assert_eq!(
            norm(&["dpdm", "--symbol=true", "--group-by-package=false", "src/index.ts"]),
            vec!["dpdm", "--symbol", "--no-group-by-package", "src/index.ts"]
        );
        assert_eq!(
            norm(&["dpdm", "--group-by-package", "false", "src/index.ts"]),
            vec!["dpdm", "--no-group-by-package", "src/index.ts"]
        );

        let parsed = Args::try_parse_from(normalize_boolean_args(
            ["dpdm", "-S", "--symbol=false", "--group-by-package", "--no-group-by-package", "src/a.ts"]
                .into_iter()
                .map(OsString::from),
        ))
        .expect("should parse overridden boolean flags");
        assert!(!parsed.symbol);
        assert!(parsed.no_symbol);
        assert!(!parsed.group_by_package);
        assert!(parsed.no_group_by_package);
        assert_eq!(parsed.files, vec!["src/a.ts"]);

        assert!(!resolve_bool_flag(parsed.symbol, parsed.no_symbol, Some(true), false));
        assert!(!resolve_bool_flag(
            parsed.group_by_package,
            parsed.no_group_by_package,
            Some(true),
            false
        ));
    }

    #[test]
    fn parse_skip_imports_rejects_invalid_regex_with_rule_context() {
        let ok = parse_skip_imports(
            &["src/a.ts:src/b.ts".to_string(), "src/c.ts:.*".to_string()],
            "/repo",
        )
        .expect("valid skipImports should succeed");
        assert_eq!(ok.len(), 2);

        let err = parse_skip_imports(
            &["src/a.ts:src/b.ts".to_string(), "src/a.ts:[invalid".to_string()],
            "/repo",
        )
        .unwrap_err();
        assert!(
            err.contains("src/a.ts:[invalid"),
            "expected offending rule in error, got: {}",
            err
        );

        let bad_fmt = parse_skip_imports(&["no_colon".to_string()], "/repo").unwrap_err();
        assert!(bad_fmt.contains("no_colon"), "got: {}", bad_fmt);
    }
}

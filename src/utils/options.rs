use crate::parser::types::{IsModule, ParseOptions};
use crate::utils::path::join_paths;
use regex::Regex;
use std::fs;
use std::path::{Path, PathBuf};

pub const DEFAULT_EXTENSIONS: &[&str] = &[
    "", ".ts", ".tsx", ".mts", ".cts", ".mjs", ".cjs", ".js", ".jsx", ".json",
];

pub const DEFAULT_JS_EXTENSIONS: &[&str] = &[
    ".ts", ".tsx", ".mts", ".cts", ".mjs", ".cjs", ".js", ".jsx",
];

pub fn default_extensions() -> Vec<String> {
    DEFAULT_EXTENSIONS.iter().map(|s| (*s).to_string()).collect()
}

pub fn default_js_extensions() -> Vec<String> {
    DEFAULT_JS_EXTENSIONS
        .iter()
        .map(|s| (*s).to_string())
        .collect()
}

pub fn normalize_ext_list(raw: &[String]) -> Vec<String> {
    raw.iter()
        .filter(|s| !s.trim().is_empty())
        .map(|s| {
            let trimmed = s.trim();
            if trimmed.starts_with('.') {
                trimmed.to_string()
            } else {
                format!(".{}", trimmed)
            }
        })
        .collect()
}

pub fn try_normalize_options(options: Option<ParseOptions>) -> Result<ParseOptions, String> {
    let current_dir = std::env::current_dir()
        .map_err(|e| format!("failed to determine current directory: {}", e))?
        .to_string_lossy()
        .into_owned();

    let mut new_options = ParseOptions {
        cwd: current_dir.clone(),
        context: String::new(),
        extensions: default_extensions(),
        symbol: false,
        js: default_js_extensions(),
        include: Regex::new(".*").unwrap(),
        exclude: Regex::new("node_modules").unwrap(),
        tsconfig: None,
        tsconfig_is_explicit: None,
        transform: false,
        skip_dynamic_imports: false,
        enable_comments: false,
        progress: None,
        on_progress: None,
        is_module: IsModule::Unknown,
    };

    if let Some(opts) = options {
        if !opts.cwd.is_empty() {
            new_options.cwd = opts.cwd;
        }
        new_options.context = opts.context;
        if !opts.extensions.is_empty() {
            let mut exts = normalize_ext_list(&opts.extensions);
            if !exts.contains(&"".to_string()) {
                exts.insert(0, "".to_string());
            }
            new_options.extensions = exts;
        }
        if !opts.js.is_empty() {
            new_options.js = normalize_ext_list(&opts.js);
        }
        new_options.tsconfig = opts.tsconfig;
        new_options.tsconfig_is_explicit = opts.tsconfig_is_explicit;
        new_options.transform = opts.transform;
        new_options.skip_dynamic_imports = opts.skip_dynamic_imports;
        new_options.enable_comments = opts.enable_comments;
        new_options.progress = opts.progress;
        new_options.on_progress = opts.on_progress;
        new_options.exclude = opts.exclude;
        new_options.include = opts.include;
        new_options.symbol = opts.symbol;
        new_options.is_module = opts.is_module;
    }

    if !new_options.extensions.contains(&"".to_string()) {
        new_options.extensions.insert(0, "".to_string());
    }

    // Resolve cwd to canonical absolute path
    let cwd_abs = if Path::new(&new_options.cwd).is_absolute() {
        PathBuf::from(&new_options.cwd)
    } else {
        join_paths(&[Path::new(&current_dir), Path::new(&new_options.cwd)])
    };
    let cwd_canonical = crate::utils::path::strip_windows_verbatim(
        fs::canonicalize(&cwd_abs).unwrap_or(cwd_abs),
    );
    new_options.cwd = cwd_canonical.to_string_lossy().into_owned();

    // Resolve context relative to cwd (defaults to cwd)
    let ctx_abs = if new_options.context.is_empty() {
        cwd_canonical.clone()
    } else if Path::new(&new_options.context).is_absolute() {
        PathBuf::from(&new_options.context)
    } else {
        join_paths(&[cwd_canonical.as_path(), Path::new(&new_options.context)])
    };
    let ctx_canonical = crate::utils::path::strip_windows_verbatim(
        fs::canonicalize(&ctx_abs).unwrap_or(ctx_abs),
    );
    new_options.context = ctx_canonical.to_string_lossy().into_owned();

    // Resolve tsconfig:
    // - If omitted: use context/tsconfig.json if it exists (marked as auto-discovered);
    //   otherwise leave None so TsConfigResolver discovers the nearest package tsconfig per source file.
    // - If provided explicitly: resolve relative to cwd and verify it is a file.
    if new_options.tsconfig.is_none() {
        let default_tsconfig = ctx_canonical.join("tsconfig.json");
        if default_tsconfig.is_file() {
            new_options.tsconfig = Some(default_tsconfig.to_string_lossy().into_owned());
        }
        new_options.tsconfig_is_explicit = Some(false);
    } else {
        let is_explicit = new_options.tsconfig_is_explicit.unwrap_or(true);
        let raw_ts = new_options.tsconfig.as_ref().unwrap();
        let ts_path = if Path::new(raw_ts).is_absolute() {
            PathBuf::from(raw_ts)
        } else {
            cwd_canonical.join(raw_ts)
        };
        if is_explicit {
            if !ts_path.is_file() {
                return Err(format!("specified tsconfig \"{}\" is not a file", raw_ts));
            }
            let ts_resolved = crate::utils::path::canonicalize_parent_preserve_leaf(&ts_path);
            new_options.tsconfig = Some(ts_resolved.to_string_lossy().into_owned());
            new_options.tsconfig_is_explicit = Some(true);
        } else {
            if ts_path.is_file() {
                let ts_resolved = crate::utils::path::canonicalize_parent_preserve_leaf(&ts_path);
                new_options.tsconfig = Some(ts_resolved.to_string_lossy().into_owned());
            } else {
                new_options.tsconfig = None;
            }
            new_options.tsconfig_is_explicit = Some(false);
        }
    }

    Ok(new_options)
}

pub fn normalize_options(options: Option<ParseOptions>) -> ParseOptions {
    try_normalize_options(options).unwrap_or_else(|e| panic!("{}", e))
}

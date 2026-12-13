use clap::{ArgAction, CommandFactory, Parser};
use colored::Colorize;
use dpdm::config::{load_config, Config};
use dpdm::parser::parser::{glob_files, parse_dependency_tree};
use dpdm::parser::types::{IsModule, ParseOptions, Progress};
use dpdm::utils;
use dpdm::utils::options::normalize_ext_list;
use dpdm::utils::path::{join_paths, relative_path};
use dpdm::utils::pretty::pretty_tree;
use dpdm::utils::resolver::simple_resolver;
use dpdm::utils::shorten::shorten_path;
use dpdm::utils::tree::{
    group_circulars_by_package, group_dependency_tree_by_package, group_entries_by_package,
    parse_circular, parse_warnings, unique_circulars, SkippedImport, WarningOptions,
};
use regex::Regex;
use serde_json::json;
use spinoff::{spinners, Color, Spinner};
use std::collections::HashSet;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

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
    #[arg(short = 'S', long, action = ArgAction::SetTrue)]
    symbol: bool,

    /// The tsconfig path, which is used for resolve path alias
    #[arg(long)]
    tsconfig: Option<String>,

    /// Transform typescript modules to javascript before analyze
    #[arg(short = 'T', long, action = ArgAction::SetTrue)]
    transform: bool,

    /// Exit with specified code (CASE:CODE, e.g. circular:1)
    #[arg(long)]
    exit_code: Option<String>,

    /// Show progress bar
    #[arg(long, action = ArgAction::SetTrue, overrides_with = "no_progress")]
    progress: bool,

    /// Do not show progress bar (default for maximum speed in dpdm-fast)
    #[arg(long, action = ArgAction::SetTrue, overrides_with = "progress")]
    no_progress: bool,

    /// This file is a glob, used for finding unused files
    #[arg(long)]
    detect_unused_files_from: Option<String>,

    /// Skip parse import(...) statement (`tree` or `circular`)
    #[arg(long, short = 'd', value_parser = ["tree", "circular"])]
    skip_dynamic_imports: Option<String>,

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
    #[arg(long, action = ArgAction::SetTrue)]
    group_by_package: bool,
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
                return Err("skip import should be in the format ISSUER:DEPENDENCY".to_string());
            }
            result.push((
                normalize_circular_id(context, parts[0]),
                normalize_circular_id(context, parts[1]),
            ));
        }
    }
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

#[tokio::main]
async fn main() {
    let args = Args::parse();

    let process_cwd = std::env::current_dir().unwrap_or_else(|e| {
        eprintln!("Failed to determine current directory: {}", e);
        std::process::exit(1);
    });

    let config_search_cwd = match &args.cwd {
        Some(cwd) => {
            let p = if Path::new(cwd).is_absolute() {
                PathBuf::from(cwd)
            } else {
                join_paths(&[&process_cwd, Path::new(cwd)])
            };
            fs::canonicalize(&p).unwrap_or(p)
        }
        None => process_cwd.clone(),
    };

    let config: Config = match load_config(&config_search_cwd, args.config.as_deref()) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{}", e);
            std::process::exit(1);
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
        std::process::exit(1);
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
                std::process::exit(1);
            }
            let label = parts[0];
            let code: i32 = parts[1].parse().unwrap_or_else(|_| {
                eprintln!("exit code should be a number");
                std::process::exit(1);
            });

            if !exit_cases.contains(label) {
                eprintln!("unsupported exit case \"{}\"", label);
                std::process::exit(1);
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
        fs::canonicalize(&p).unwrap_or(p)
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
            fs::canonicalize(&p).unwrap_or(p)
        }
        None => cwd_path.clone(),
    };
    let context = context_path.to_string_lossy().into_owned();

    // Defaults: tree/circular/warning = true; progress = false (dpdm-fast performance default)
    let show_tree = resolve_bool_flag(args.tree, args.no_tree, config.tree, true);
    let show_circular = resolve_bool_flag(args.circular, args.no_circular, config.circular, true);
    let show_warning = resolve_bool_flag(args.warning, args.no_warning, config.warning, true);
    let show_progress = resolve_bool_flag(args.progress, args.no_progress, config.progress, false);
    let group_by_package = args.group_by_package || config.group_by_package.unwrap_or(false);
    let transform = args.transform || config.transform.unwrap_or(false);
    let symbol = args.symbol || config.symbol.unwrap_or(false);

    let skip_dynamic_imports = args
        .skip_dynamic_imports
        .clone()
        .or_else(|| config.skip_dynamic_imports.clone());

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
            std::process::exit(1);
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
                std::process::exit(1);
            }
        },
        ignore_skip_warnings: match compile_regex_list(&ignore_skip_raw) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("{}", e);
                std::process::exit(1);
            }
        },
    };

    let default_extensions = vec![
        ".ts".to_string(),
        ".tsx".to_string(),
        ".mjs".to_string(),
        ".js".to_string(),
        ".jsx".to_string(),
        ".json".to_string(),
    ];
    let mut extensions = if let Some(ext_str) = &args.extensions {
        let raw: Vec<String> = ext_str.split(',').map(String::from).collect();
        normalize_ext_list(&raw)
    } else if let Some(ext_cfg) = config.extensions.clone() {
        normalize_ext_list(&ext_cfg.into_comma_vec())
    } else {
        default_extensions
    };
    if !extensions.contains(&String::new()) {
        extensions.insert(0, String::new());
    }

    let default_js = vec![
        ".ts".to_string(),
        ".tsx".to_string(),
        ".mjs".to_string(),
        ".js".to_string(),
        ".jsx".to_string(),
    ];
    let js = if let Some(js_str) = &args.js {
        let raw: Vec<String> = js_str.split(',').map(String::from).collect();
        normalize_ext_list(&raw)
    } else if let Some(js_cfg) = config.js.clone() {
        normalize_ext_list(&js_cfg.into_comma_vec())
    } else {
        default_js
    };

    let include_str = args
        .include
        .clone()
        .or_else(|| config.include.clone())
        .unwrap_or_else(|| ".*".to_string());
    let include = if include_str.is_empty() {
        Regex::new(".*").unwrap()
    } else {
        Regex::new(&include_str).unwrap_or_else(|e| {
            eprintln!("Invalid --include regexp \"{}\": {}", include_str, e);
            std::process::exit(1);
        })
    };

    let exclude_opt = args.exclude.clone().or_else(|| config.exclude.clone());
    let exclude = match exclude_opt {
        Some(s) if s.is_empty() => never_match_regex(),
        Some(s) => Regex::new(&s).unwrap_or_else(|e| {
            eprintln!("Invalid --exclude regexp \"{}\": {}", s, e);
            std::process::exit(1);
        }),
        None => Regex::new("node_modules").unwrap(),
    };

    let tsconfig = args.tsconfig.clone().or_else(|| config.tsconfig.clone());

    let progress = if show_progress {
        let spinner = Arc::new(Mutex::new(Spinner::new(
            spinners::Dots,
            "Start analyzing dependencies...",
            Color::Green,
        )));
        Some(Progress {
            total: Arc::new(Mutex::new(0)),
            current: Arc::new(Mutex::new(String::new())),
            ended: Arc::new(Mutex::new(0)),
            spinner,
        })
    } else {
        None
    };

    let options = ParseOptions {
        cwd: cwd.clone(),
        context: context.clone(),
        extensions,
        js,
        include,
        exclude,
        tsconfig,
        transform,
        symbol,
        skip_dynamic_imports: skip_dynamic_imports.as_deref() == Some("tree"),
        is_module: IsModule::Unknown,
        progress: progress.clone(),
    };

    let (dependency_tree, symbol_tree) = parse_dependency_tree(&files, &options).await;

    if let Some(ref p) = progress {
        p.spinner.lock().unwrap().stop();
    }

    if utils::tree::is_empty(&dependency_tree) {
        println!("\nNo entry files were matched.");
        std::process::exit(1);
    }

    let displayed_tree = if group_by_package {
        group_dependency_tree_by_package(&dependency_tree, &context)
    } else {
        dependency_tree.clone()
    };

    let skip_dyn_circular = skip_dynamic_imports.as_deref() == Some("circular");
    let circulars: Vec<Vec<String>> = if show_circular || output.is_some() || !exit_codes.is_empty()
    {
        if group_by_package {
            let mut combined = parse_circular(
                &mut displayed_tree.clone(),
                skip_dyn_circular,
                &skipped_imports,
            );
            let file_circulars = parse_circular(
                &mut dependency_tree.clone(),
                skip_dyn_circular,
                &skipped_imports,
            );
            combined.extend(group_circulars_by_package(&file_circulars, &context));
            unique_circulars(combined)
        } else {
            parse_circular(
                &mut displayed_tree.clone(),
                skip_dyn_circular,
                &skipped_imports,
            )
        }
    } else {
        vec![]
    };

    if output.is_some() || show_tree {
        let mut raw_entries: Vec<PathBuf> = Vec::new();
        for g in &files {
            raw_entries.extend(glob_files(g, &cwd_path));
        }

        let entries: Vec<String> = futures::future::join_all(raw_entries.into_iter().map(|name| {
            let cwd_clone = cwd.clone();
            let context_clone = context.clone();
            let extensions_clone = options.extensions.clone();
            let full_name = name.to_string_lossy().into_owned();
            async move {
                let resolved = simple_resolver(&cwd_clone, &full_name, &extensions_clone, None)
                    .await
                    .ok()
                    .flatten()
                    .unwrap_or(full_name);
                let canonical = fs::canonicalize(&resolved)
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or(resolved);
                shorten_path(&canonical, &context_clone)
            }
        }))
        .await;

        let displayed_entries = if group_by_package {
            group_entries_by_package(&entries, &context)
        } else {
            entries
        };

        if let Some(ref output_path) = output {
            let resolved_out = if Path::new(output_path).is_absolute() {
                PathBuf::from(output_path)
            } else {
                join_paths(&[&process_cwd, Path::new(output_path)])
            };
            if let Some(parent) = resolved_out.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let file = File::create(&resolved_out).expect("Failed to create output file");
            let mut data = json!({
                "entries": displayed_entries,
                "tree": displayed_tree,
                "circulars": circulars,
            });
            if symbol {
                data["symbol"] = json!(symbol_tree);
            }
            serde_json::to_writer_pretty(file, &data).expect("Failed to write JSON");
        }

        if show_tree {
            println!(
                "{}",
                if group_by_package {
                    "• Package Dependencies Tree".bold()
                } else {
                    "• Dependencies Tree".bold()
                }
            );
            println!("{}", pretty_tree(&displayed_tree, &displayed_entries, ""));
            println!();
        }
    }

    let is_circular_empty = circulars.is_empty();
    if show_circular {
        let title = if group_by_package {
            "• Package Circular Dependencies"
        } else {
            "• Circular Dependencies"
        };
        println!(
            "{}",
            title
                .bold()
                .color(if is_circular_empty { "green" } else { "red" })
        );
        if is_circular_empty {
            println!("🚀 No circular dependencies found.");
        } else {
            println!("{}", utils::pretty::pretty_circular(&circulars, "  "));
        }
    }

    if show_warning {
        println!("\n{}", "• Warnings".bold().yellow());
        println!(
            "{}",
            utils::pretty::pretty_warning(&parse_warnings(&dependency_tree, &warning_options), "  ")
        );
    }

    if let Some(detect_unused) = detect_unused_files_from {
        let all_files = glob_files(&detect_unused, &cwd_path);
        let short_all_files: Vec<String> = all_files
            .iter()
            .map(|v| {
                let canonical = fs::canonicalize(v).unwrap_or_else(|_| v.clone());
                shorten_path(&canonical.to_string_lossy(), &context)
            })
            .collect();
        let mut unused_files: Vec<String> = short_all_files
            .into_iter()
            .filter(|v| !dependency_tree.contains_key(v))
            .collect();
        unused_files.sort();
        println!("{}", "• Unused files".bold().cyan());
        if unused_files.is_empty() {
            println!(
                "{}",
                format!(
                    "  ✅ Congratulations, no unused file was found in your project. (total: {}, used: {})",
                    all_files.len(),
                    dependency_tree.len()
                )
                .bold()
                .green()
            );
        } else {
            let len = unused_files.len().to_string().len();
            for (i, f) in unused_files.iter().enumerate() {
                println!("{:0width$}) {}", i, f, width = len);
            }
        }
    }

    for (label, code) in exit_codes {
        if label == "circular" && !circulars.is_empty() {
            std::process::exit(code);
        }
    }

    println!("Analyze done!");
}

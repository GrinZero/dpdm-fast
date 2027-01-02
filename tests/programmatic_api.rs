use dpdm::config::{find_config_file, load_config};
use dpdm::parser::consts::DependencyKind;
use dpdm::parser::parser::{
    glob_files, try_glob_files, try_glob_files_with_options, try_parse_dependency_tree_sync,
    GlobError, GlobOptions, MAX_BRACE_EXPANSIONS,
};
use dpdm::parser::types::{Dependency, DependencyTree, ParseOptions, ProgressCallback};
use dpdm::utils::fs_cache::FsCache;
use dpdm::utils::options::try_normalize_options;
use dpdm::utils::pretty::{pretty_circular, pretty_tree, pretty_warning};
use dpdm::utils::resolver::FastResolver;
use dpdm::utils::shorten::shorten_tree;
use dpdm::utils::tree::{
    get_package_name, group_circulars_by_package, group_dependency_tree_by_package,
    group_entries_by_package, parse_circular_ordered, parse_circular_ref, parse_dependents,
    parse_warnings, parse_warnings_with_dependents, unique_circulars, WarningOptions,
};
use regex::Regex;
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn monorepo_fixture() -> PathBuf {
    repo_root().join("fixtures/parser/monorepo")
}

fn dep(id: Option<&str>, issuer: &str, request: &str, kind: DependencyKind) -> Dependency {
    Dependency {
        issuer: issuer.to_string(),
        request: request.to_string(),
        kind,
        id: id.map(String::from),
    }
}

fn strip_ansi(input: &str) -> String {
    let re = Regex::new(r"\x1b\[[0-9;]*m").unwrap();
    re.replace_all(input, "").into_owned()
}

#[test]
fn programmatic_parse_dependency_tree_monorepo_and_progress() {
    let fixture = monorepo_fixture();
    let events: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let events_clone = Arc::clone(&events);

    let opts = ParseOptions {
        cwd: fixture.to_string_lossy().into_owned(),
        on_progress: Some(ProgressCallback::new(move |ev, target| {
            events_clone
                .lock()
                .unwrap()
                .push((ev.to_string(), target.to_string()));
        })),
        ..ParseOptions::default()
    };

    let res = try_parse_dependency_tree_sync(&["packages/shared/src/index.ts".into()], &opts)
        .expect("should parse relative entry");

    let index_deps = res.tree["packages/shared/src/index.ts"]
        .as_ref()
        .as_ref()
        .unwrap();
    assert_eq!(index_deps.len(), 1);
    assert_eq!(index_deps[0].request, "./dep");
    assert_eq!(index_deps[0].kind, DependencyKind::StaticExport);
    assert_eq!(
        index_deps[0].id.as_deref(),
        Some("packages/shared/src/dep.ts")
    );
    assert!(res.tree["packages/shared/src/dep.ts"]
        .as_ref()
        .as_ref()
        .unwrap()
        .is_empty());

    let recorded = events.lock().unwrap();
    let mut starts: Vec<_> = recorded
        .iter()
        .filter(|(e, _)| e == "start")
        .map(|(_, t)| t.clone())
        .collect();
    let mut ends: Vec<_> = recorded
        .iter()
        .filter(|(e, _)| e == "end")
        .map(|(_, t)| t.clone())
        .collect();
    starts.sort();
    ends.sort();
    assert_eq!(starts.len(), 2);
    assert_eq!(starts, ends);
}

#[test]
fn programmatic_invalid_tsconfig_returns_error() {
    let fixture = monorepo_fixture();
    let opts = ParseOptions {
        cwd: fixture.to_string_lossy().into_owned(),
        tsconfig: Some("non-existent-tsconfig.json".into()),
        ..ParseOptions::default()
    };
    let err = try_normalize_options(Some(opts.clone())).unwrap_err();
    assert!(err.contains("not a file"), "unexpected err: {}", err);

    let err2 = try_parse_dependency_tree_sync(&["packages/shared/src/index.ts".into()], &opts)
        .err()
        .unwrap();
    assert!(err2.contains("not a file"), "unexpected err: {}", err2);
}

#[test]
fn programmatic_transform_and_skip_dynamic_imports() {
    let transform_dir = repo_root().join("fixtures/transform");
    let opts = ParseOptions {
        cwd: transform_dir.to_string_lossy().into_owned(),
        transform: true,
        ..ParseOptions::default()
    };
    let res = try_parse_dependency_tree_sync(&["index.ts".into()], &opts).unwrap();
    let reqs: Vec<&str> = res.tree["index.ts"]
        .as_ref()
        .as_ref()
        .unwrap()
        .iter()
        .map(|d| d.request.as_str())
        .collect();
    assert_eq!(reqs, vec!["./side-effect", "./mixed"]);
    assert!(!res.tree.contains_key("types.ts"));
    assert!(!res.tree.contains_key("type-only-usage.ts"));

    let symbol_dir = repo_root().join("fixtures/symbol");
    let skip_opts = ParseOptions {
        cwd: symbol_dir.to_string_lossy().into_owned(),
        skip_dynamic_imports: true,
        ..ParseOptions::default()
    };
    let res_skip = try_parse_dependency_tree_sync(&["index.ts".into()], &skip_opts).unwrap();
    assert!(!res_skip.tree.contains_key("lazy.ts"));
}

#[test]
fn programmatic_circular_ordered_matches_js_topologies() {
    let empty: Vec<(String, Option<Vec<Dependency>>)> = vec![];
    assert!(parse_circular_ordered(&empty, false, &[]).is_empty());

    let no_cycle = vec![
        (
            "a".to_string(),
            Some(vec![dep(Some("b"), "a", "", DependencyKind::StaticImport)]),
        ),
        ("b".to_string(), Some(vec![])),
    ];
    assert!(parse_circular_ordered(&no_cycle, false, &[]).is_empty());

    // Two cycles from common node (`start` inserted before `left`/`right`)
    let common_node = vec![
        (
            "start".to_string(),
            Some(vec![
                dep(Some("left"), "start", "", DependencyKind::StaticImport),
                dep(Some("right"), "start", "", DependencyKind::StaticImport),
            ]),
        ),
        (
            "left".to_string(),
            Some(vec![dep(
                Some("start"),
                "left",
                "",
                DependencyKind::StaticImport,
            )]),
        ),
        (
            "right".to_string(),
            Some(vec![dep(
                Some("start"),
                "right",
                "",
                DependencyKind::StaticImport,
            )]),
        ),
    ];
    assert_eq!(
        parse_circular_ordered(&common_node, false, &[]),
        vec![
            vec!["start".to_string(), "left".to_string()],
            vec!["start".to_string(), "right".to_string()],
        ]
    );

    // Two cycles with multi-node intersection
    let multi = vec![
        (
            "start".to_string(),
            Some(vec![dep(
                Some("mid"),
                "start",
                "",
                DependencyKind::StaticImport,
            )]),
        ),
        (
            "mid".to_string(),
            Some(vec![
                dep(Some("left"), "mid", "", DependencyKind::StaticImport),
                dep(Some("right"), "mid", "", DependencyKind::StaticImport),
            ]),
        ),
        (
            "left".to_string(),
            Some(vec![dep(
                Some("start"),
                "left",
                "",
                DependencyKind::StaticImport,
            )]),
        ),
        (
            "right".to_string(),
            Some(vec![dep(
                Some("start"),
                "right",
                "",
                DependencyKind::StaticImport,
            )]),
        ),
    ];
    assert_eq!(
        parse_circular_ordered(&multi, false, &[]),
        vec![
            vec!["start".to_string(), "mid".to_string(), "left".to_string()],
            vec!["start".to_string(), "mid".to_string(), "right".to_string()],
        ]
    );

    // Dynamic import skip
    let dyn_cycle = vec![
        (
            "a".to_string(),
            Some(vec![dep(Some("b"), "a", "", DependencyKind::StaticImport)]),
        ),
        (
            "b".to_string(),
            Some(vec![dep(Some("a"), "b", "", DependencyKind::DynamicImport)]),
        ),
    ];
    assert_eq!(
        parse_circular_ordered(&dyn_cycle, false, &[]),
        vec![vec!["a".to_string(), "b".to_string()]]
    );
    assert!(parse_circular_ordered(&dyn_cycle, true, &[]).is_empty());
}

#[test]
fn programmatic_package_grouping_dependents_warnings_and_pretty() {
    let fixture = monorepo_fixture();
    let fixture_str = fixture.to_string_lossy().into_owned();

    assert_eq!(
        get_package_name(&fixture_str, "packages/app/src/index.ts").as_deref(),
        Some("@repo/app")
    );
    assert_eq!(get_package_name(&fixture_str, "fs").as_deref(), Some("fs"));

    assert_eq!(
        unique_circulars(vec![
            vec!["a".into(), "b".into(), "c".into()],
            vec!["b".into(), "c".into(), "a".into()],
            vec!["x".into(), "y".into()],
        ]),
        vec![
            vec!["a".to_string(), "b".to_string(), "c".to_string()],
            vec!["x".to_string(), "y".to_string()],
        ]
    );

    assert_eq!(
        group_entries_by_package(
            &[
                "packages/app/src/index.ts".into(),
                "packages/app/src/other.ts".into(),
                "packages/ui/src/index.ts".into(),
            ],
            &fixture_str
        ),
        vec!["@repo/app".to_string(), "@repo/ui".to_string()]
    );

    assert_eq!(
        group_circulars_by_package(
            &[
                vec![
                    "packages/cycle-a/src/index.ts".into(),
                    "packages/cycle-b/src/index.ts".into()
                ],
                vec![
                    "packages/cycle-b/src/index.ts".into(),
                    "packages/cycle-a/src/index.ts".into()
                ],
            ],
            &fixture_str
        ),
        vec![vec!["@repo/cycle-a".to_string(), "@repo/cycle-b".to_string()]]
    );

    let opts = ParseOptions {
        cwd: fixture_str.clone(),
        ..ParseOptions::default()
    };
    let parsed = try_parse_dependency_tree_sync(
        &[
            "packages/app/src/index.ts".into(),
            "packages/ui/src/index.ts".into(),
        ],
        &opts,
    )
    .unwrap();
    let pkg_tree = group_dependency_tree_by_package(&parsed.tree, &fixture_str);
    assert!(parse_circular_ref(&pkg_tree, false, &[]).is_empty());

    // Dependents + warnings
    let mut tree: DependencyTree = HashMap::new();
    tree.insert(
        "src/c.ts".into(),
        Arc::new(Some(vec![dep(
            Some("src/shared.ts"),
            "src/c.ts",
            "./shared",
            DependencyKind::StaticImport,
        )])),
    );
    tree.insert(
        "src/a.ts".into(),
        Arc::new(Some(vec![dep(
            Some("src/shared.ts"),
            "src/a.ts",
            "./shared",
            DependencyKind::StaticImport,
        )])),
    );
    tree.insert(
        "src/b.ts".into(),
        Arc::new(Some(vec![dep(
            Some("src/shared.ts"),
            "src/b.ts",
            "./shared",
            DependencyKind::StaticImport,
        )])),
    );
    tree.insert("src/shared.ts".into(), Arc::new(None));
    tree.insert("fs".into(), Arc::new(Some(vec![])));

    let dependents = parse_dependents(&tree);
    assert_eq!(
        dependents["src/shared.ts"],
        vec!["src/a.ts", "src/b.ts", "src/c.ts"]
    );
    let warnings = parse_warnings_with_dependents(&tree, Some(&dependents), &WarningOptions::default());
    assert_eq!(
        warnings,
        vec![
            "node \"fs\"",
            "skip \"src/shared.ts\", issuers: \"src/a.ts\", \"src/b.ts\" (1 more...)",
        ]
    );
    assert_eq!(parse_warnings(&tree, &WarningOptions::default()), warnings);

    // Shorten tree
    let mut abs_tree: DependencyTree = HashMap::new();
    abs_tree.insert(
        "/ws/app/src/a.ts".into(),
        Arc::new(Some(vec![dep(
            Some("/ws/app/src/b.ts"),
            "/ws/app/src/a.ts",
            "./b",
            DependencyKind::StaticImport,
        )])),
    );
    abs_tree.insert("/ws/app/src/b.ts".into(), Arc::new(None));
    let shortened = shorten_tree("/ws/app", &abs_tree);
    assert!(shortened.contains_key("src/a.ts"));
    assert!(shortened["src/b.ts"].is_none());

    // Pretty formatters (also verifies id=0 reuse in Rust)
    let mut pt: DependencyTree = HashMap::new();
    pt.insert(
        "a.ts".into(),
        Arc::new(Some(vec![
            dep(Some("b.ts"), "a.ts", "./b", DependencyKind::StaticImport),
            dep(Some("fs"), "a.ts", "fs", DependencyKind::StaticImport),
        ])),
    );
    pt.insert(
        "b.ts".into(),
        Arc::new(Some(vec![dep(
            Some("a.ts"),
            "b.ts",
            "./a",
            DependencyKind::StaticImport,
        )])),
    );
    pt.insert("fs".into(), Arc::new(Some(vec![])));

    let tree_lines: Vec<String> = strip_ansi(&pretty_tree(&pt, &["a.ts".into()], "  "))
        .lines()
        .map(String::from)
        .collect();
    assert_eq!(
        tree_lines,
        vec![
            "  - 0) a.ts",
            "      - 1) b.ts",
            "      ·   - 0) a.ts",
            "      - 2) fs",
        ]
    );
    assert_eq!(
        strip_ansi(&pretty_circular(&[vec!["a.ts".into(), "b.ts".into()]], "  ")),
        "  1) a.ts -> b.ts"
    );
    assert_eq!(
        strip_ansi(&pretty_warning(
            &["miss \"x\" in \"a.ts\"".into(), "node \"fs\"".into()],
            "  "
        )),
        "  1) miss \"x\" in \"a.ts\"\n  2) node \"fs\""
    );
}

#[test]
fn programmatic_resolver_glob_and_config() {
    let fixture = monorepo_fixture();
    let matched = glob_files("packages/cycle-*/src/index.ts", &fixture);
    assert_eq!(matched.len(), 2);

    let fs_cache = Arc::new(FsCache::new());
    let resolver = FastResolver::new(fs_cache, None);
    let ext_dir = repo_root().join("fixtures/extensions");
    let exts = vec![
        "".to_string(),
        ".ts".to_string(),
        ".mjs".to_string(),
        ".js".to_string(),
        ".json".to_string(),
    ];
    let resolved = resolver.resolve(&ext_dir, "./js-file", &exts);
    assert!(resolved.unwrap().ends_with("js-file.js"));
    assert_eq!(resolver.resolve(&ext_dir, "fs", &exts).as_deref(), Some("fs"));
    assert!(resolver.resolve(&ext_dir, "./missing", &exts).is_none());

    let cfg_dir = repo_root().join("fixtures/config");
    assert_eq!(
        find_config_file(&cfg_dir),
        Some(cfg_dir.join("dpdm.config.ts"))
    );
    let cfg = load_config(&cfg_dir, None).unwrap();
    assert_eq!(cfg.tree, Some(false));
    assert_eq!(cfg.circular, Some(true));

    let empty_dir = std::env::temp_dir().join(format!("dpdm_rust_cfg_empty_{}", std::process::id()));
    let _ = fs::remove_dir_all(&empty_dir);
    fs::create_dir_all(&empty_dir).unwrap();
    assert!(find_config_file(&empty_dir).is_none());
    let empty_cfg = load_config(&empty_dir, None).unwrap();
    assert!(empty_cfg.files.is_none());
    let _ = fs::remove_dir_all(&empty_dir);
}

#[test]
fn programmatic_explicit_vs_auto_discovered_malformed_tsconfig() {
    let dir = std::env::temp_dir().join(format!(
        "dpdm_rust_tsconfig_diag_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::write(dir.join("src/index.ts"), "import './a';\nimport './b';\n").unwrap();
    fs::write(dir.join("src/a.ts"), "export const a = 1;\n").unwrap();
    fs::write(dir.join("src/b.ts"), "export const b = 2;\n").unwrap();
    fs::write(
        dir.join("tsconfig.json"),
        "{\n  \"compilerOptions\": {\n    \"paths\": { broken }\n  }\n}\n",
    )
    .unwrap();

    // Auto-discovered context/tsconfig.json: succeeds and reports 1 deduplicated diagnostic
    let auto_opts = ParseOptions {
        cwd: dir.to_string_lossy().into_owned(),
        ..ParseOptions::default()
    };
    let normalized_auto = try_normalize_options(Some(auto_opts.clone())).unwrap();
    assert_eq!(normalized_auto.tsconfig_is_explicit, Some(false));
    let auto_res = try_parse_dependency_tree_sync(&["src/index.ts".into()], &auto_opts)
        .expect("auto-discovered broken tsconfig should not fail fast");
    assert_eq!(auto_res.tsconfig_diagnostics.len(), 1);
    assert!(auto_res.tsconfig_diagnostics[0]
        .to_string()
        .contains("line 3"));

    // Explicit tsconfig: fails fast with path and line/column
    let explicit_opts = ParseOptions {
        cwd: dir.to_string_lossy().into_owned(),
        tsconfig: Some("tsconfig.json".into()),
        ..ParseOptions::default()
    };
    let normalized_explicit = try_normalize_options(Some(explicit_opts.clone())).unwrap();
    assert_eq!(normalized_explicit.tsconfig_is_explicit, Some(true));
    let err = try_parse_dependency_tree_sync(&["src/index.ts".into()], &explicit_opts)
        .err()
        .expect("explicit broken tsconfig must fail fast");
    assert!(err.contains("tsconfig.json"), "unexpected err: {}", err);
    assert!(err.contains("line 3"), "unexpected err: {}", err);

    // Explicit directory tsconfig: fails fast with not a file
    let dir_opts = ParseOptions {
        cwd: dir.to_string_lossy().into_owned(),
        tsconfig: Some("src".into()),
        ..ParseOptions::default()
    };
    let dir_err = try_parse_dependency_tree_sync(&["src/index.ts".into()], &dir_opts)
        .err()
        .expect("directory tsconfig must fail fast");
    assert!(dir_err.contains("not a file"), "unexpected err: {}", dir_err);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn programmatic_try_glob_files_errors_options_and_compat() {
    let dir = std::env::temp_dir().join(format!(
        "dpdm_rust_try_glob_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("src/nested")).unwrap();
    fs::write(dir.join("src/index.ts"), "export const x = 1;\n").unwrap();
    fs::write(dir.join("src/nested/child.ts"), "export const y = 2;\n").unwrap();

    // Invalid glob syntax returns GlobError::InvalidPattern
    let invalid = try_glob_files("src/[bad", &dir).unwrap_err();
    assert!(matches!(invalid, GlobError::InvalidPattern { .. }));
    assert!(invalid.to_string().contains("src/[bad"));
    // Backwards-compatible glob_files still returns empty vec
    assert!(glob_files("src/[bad", &dir).is_empty());

    // Brace expansion exceeding 1024 returns GlobError::BraceExpansionLimit
    let overflow_pat = "{a,b}{a,b}{a,b}{a,b}{a,b}{a,b}{a,b}{a,b}{a,b}{a,b}{a,b}.ts";
    let overflow = try_glob_files(overflow_pat, &dir).unwrap_err();
    assert!(matches!(
        overflow,
        GlobError::BraceExpansionLimit {
            limit: MAX_BRACE_EXPANSIONS,
            ..
        }
    ));
    assert!(overflow.to_string().contains("1024"));
    assert!(glob_files(overflow_pat, &dir).is_empty());

    // Default mode keeps extensionless literal entry paths (e.g. `src/index`)
    let default_lit = try_glob_files("src/index", &dir).unwrap();
    assert_eq!(default_lit.paths.len(), 1);
    assert!(default_lit.paths[0].ends_with("src/index"));

    // Strict files_only mode filters out non-existent literals and directories
    let strict_lit = try_glob_files_with_options(
        "src/index",
        &dir,
        GlobOptions { files_only: true },
    )
    .unwrap();
    assert!(strict_lit.paths.is_empty());

    let strict_glob = try_glob_files_with_options(
        "src/*",
        &dir,
        GlobOptions { files_only: true },
    )
    .unwrap();
    assert_eq!(strict_glob.paths.len(), 1);
    assert!(strict_glob.paths[0].ends_with("index.ts"));

    // Mixed valid + invalid entry globs fail fast in try_parse_dependency_tree_sync
    let opts = ParseOptions {
        cwd: dir.to_string_lossy().into_owned(),
        ..ParseOptions::default()
    };
    let parse_err = try_parse_dependency_tree_sync(
        &["src/index.ts".into(), "src/[bad".into()],
        &opts,
    )
    .err()
    .expect("mixed valid + invalid glob must return Err");
    assert!(parse_err.contains("src/[bad"), "got: {}", parse_err);

    // Extensionless entry `src/index` continues to resolve cleanly
    let ok_res = try_parse_dependency_tree_sync(&["src/index".into()], &opts)
        .expect("extensionless entry should resolve");
    assert!(ok_res.tree.contains_key("src/index.ts"));

    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn programmatic_try_glob_files_collects_traversal_diagnostics() {
    use std::os::unix::fs::PermissionsExt;

    // Skip if running as root (chmod 0o000 is still readable by root)
    if unsafe { libc::geteuid() } == 0 {
        return;
    }

    let dir = std::env::temp_dir().join(format!(
        "dpdm_rust_glob_traversal_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("src/secret")).unwrap();
    fs::write(dir.join("src/index.ts"), "export const ok = 1;\n").unwrap();
    fs::write(dir.join("src/secret/hidden.ts"), "export const hidden = 2;\n").unwrap();

    fs::set_permissions(dir.join("src/secret"), fs::Permissions::from_mode(0o000)).unwrap();

    let out = try_glob_files("src/**/*.ts", &dir).unwrap();
    assert!(out.paths.iter().any(|p| p.ends_with("index.ts")));
    assert!(
        !out.diagnostics.is_empty(),
        "expected traversal diagnostic for unreadable directory"
    );
    assert!(matches!(out.diagnostics[0], GlobError::Traversal { .. }));

    let opts = ParseOptions {
        cwd: dir.to_string_lossy().into_owned(),
        ..ParseOptions::default()
    };
    let parse_res = try_parse_dependency_tree_sync(&["src/**/*.ts".into()], &opts).unwrap();
    assert!(!parse_res.glob_diagnostics.is_empty());

    // Restore permissions before cleanup
    let _ = fs::set_permissions(dir.join("src/secret"), fs::Permissions::from_mode(0o755));
    let _ = fs::remove_dir_all(&dir);
}

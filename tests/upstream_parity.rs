use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

static TEST_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn bin_path() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_dpdm"))
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn monorepo_fixture() -> PathBuf {
    repo_root().join("fixtures/parser/monorepo")
}

fn config_fixture() -> PathBuf {
    repo_root().join("fixtures/config")
}

fn temp_json_path(name: &str) -> PathBuf {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join("dpdm_fast_upstream_tests");
    fs::create_dir_all(&dir).unwrap();
    dir.join(format!("{}_{}_{}.json", name, std::process::id(), id))
}

fn run_dpdm(args: &[&str], cwd: &Path) -> Output {
    Command::new(bin_path())
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("failed to execute dpdm binary")
}

fn run_dpdm_json(args: &[&str], cwd: &Path, name: &str) -> (Output, Value) {
    let out_file = temp_json_path(name);
    let out_str = out_file.to_string_lossy().to_string();
    let mut full_args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    full_args.push("-o".to_string());
    full_args.push(out_str);
    let arg_refs: Vec<&str> = full_args.iter().map(|s| s.as_str()).collect();
    let output = run_dpdm(&arg_refs, cwd);
    assert!(
        output.status.success(),
        "dpdm failed (status {:?})\nstdout:\n{}\nstderr:\n{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let raw = fs::read_to_string(&out_file).expect("output json file missing");
    let _ = fs::remove_file(&out_file);
    let json: Value = serde_json::from_str(&raw).expect("invalid json output");
    (output, json)
}

#[test]
fn upstream_custom_cwd_relative_entry() {
    let fixture = monorepo_fixture();
    let fixture_str = fixture.to_string_lossy().to_string();
    let (_, json) = run_dpdm_json(
        &[
            "--cwd",
            &fixture_str,
            "--no-tree",
            "--no-circular",
            "--no-warning",
            "packages/shared/src/index.ts",
        ],
        &repo_root(),
        "custom_cwd",
    );

    assert_eq!(
        json["tree"],
        serde_json::json!({
            "packages/shared/src/index.ts": [
                {
                    "issuer": "packages/shared/src/index.ts",
                    "request": "./dep",
                    "kind": "StaticExport",
                    "id": "packages/shared/src/dep.ts"
                }
            ],
            "packages/shared/src/dep.ts": []
        })
    );
}

#[test]
fn upstream_windows_path_separators_in_entry() {
    let fixture = monorepo_fixture();
    let fixture_str = fixture.to_string_lossy().to_string();
    let (_, json) = run_dpdm_json(
        &[
            "--cwd",
            &fixture_str,
            "--no-tree",
            "--no-circular",
            "--no-warning",
            r"packages\shared\src\index.ts",
        ],
        &repo_root(),
        "win_sep",
    );

    assert_eq!(
        json["tree"]["packages/shared/src/index.ts"][0]["id"],
        "packages/shared/src/dep.ts"
    );
}

#[test]
fn upstream_absolute_entry_with_context() {
    let fixture = monorepo_fixture();
    let fixture_str = fixture.to_string_lossy().to_string();
    let abs_entry = fixture
        .join("packages/shared/src/index.ts")
        .to_string_lossy()
        .to_string();

    let (_, json) = run_dpdm_json(
        &[
            "--context",
            &fixture_str,
            "--no-tree",
            "--no-circular",
            "--no-warning",
            &abs_entry,
        ],
        &repo_root(),
        "abs_entry",
    );

    assert_eq!(
        json["tree"]["packages/shared/src/index.ts"][0]["id"],
        "packages/shared/src/dep.ts"
    );
}

#[test]
fn upstream_aliases_from_absolute_tsconfig() {
    let fixture = monorepo_fixture();
    let fixture_str = fixture.to_string_lossy().to_string();
    let abs_entry = fixture
        .join("packages/alias-user/src/index.ts")
        .to_string_lossy()
        .to_string();
    let abs_tsconfig = fixture
        .join("tsconfig.json")
        .to_string_lossy()
        .to_string();

    let (_, json) = run_dpdm_json(
        &[
            "--context",
            &fixture_str,
            "--tsconfig",
            &abs_tsconfig,
            "--no-tree",
            "--no-circular",
            "--no-warning",
            &abs_entry,
        ],
        &repo_root(),
        "abs_tsconfig_alias",
    );

    assert_eq!(
        json["tree"]["packages/alias-user/src/index.ts"],
        serde_json::json!([
            {
                "issuer": "packages/alias-user/src/index.ts",
                "request": "~/dep",
                "kind": "StaticImport",
                "id": "packages/shared/src/dep.ts"
            }
        ])
    );
}

#[test]
fn upstream_dpdm_ignore_comments_plain_and_transform() {
    let fixture = monorepo_fixture();
    let fixture_str = fixture.to_string_lossy().to_string();

    for (name, extra_args) in [
        ("dpdm_ignore_plain", vec!["--enable-comments"]),
        ("dpdm_ignore_transform", vec!["--enable-comments", "-T"]),
    ] {
        let mut args = vec![
            "--cwd",
            &fixture_str,
            "--no-tree",
            "--no-warning",
            "packages/comment-ignore/src/index.ts",
            "packages/comment-ignore/src/cycle-b.ts",
        ];
        args.extend(extra_args);

        let (_, json) = run_dpdm_json(&args, &repo_root(), name);

        assert_eq!(
            json["tree"]["packages/comment-ignore/src/index.ts"],
            serde_json::json!([]),
            "case {}",
            name
        );
        assert_eq!(
            json["tree"]["packages/comment-ignore/src/cycle-b.ts"],
            serde_json::json!([
                {
                    "issuer": "packages/comment-ignore/src/cycle-b.ts",
                    "request": "./index",
                    "kind": "StaticImport",
                    "id": "packages/comment-ignore/src/index.ts"
                }
            ]),
            "case {}",
            name
        );
        assert!(json["tree"].get("packages/shared/src/dep.ts").is_none());
        assert!(json["tree"].get("packages/ui/src/index.ts").is_none());
        assert_eq!(json["circulars"], serde_json::json!([]));
    }

    // By default (without --enable-comments), @dpdm-ignore comments are not honored
    let (_, default_json) = run_dpdm_json(
        &[
            "--cwd",
            &fixture_str,
            "--no-tree",
            "--no-warning",
            "packages/comment-ignore/src/index.ts",
            "packages/comment-ignore/src/cycle-b.ts",
        ],
        &repo_root(),
        "dpdm_ignore_default_disabled",
    );
    assert!(
        !default_json["tree"]["packages/comment-ignore/src/index.ts"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        default_json["circulars"],
        serde_json::json!([[
            "packages/comment-ignore/src/index.ts",
            "packages/comment-ignore/src/cycle-b.ts"
        ]])
    );
}

#[test]
fn upstream_nearest_package_tsconfig_and_nodenext_js_ext() {
    let source = monorepo_fixture().join("packages/ref-cycle/src");
    let source_str = source.to_string_lossy().to_string();

    let (_, json) = run_dpdm_json(
        &[
            "--cwd",
            &source_str,
            "--no-tree",
            "--no-warning",
            "index.ts",
        ],
        &repo_root(),
        "nearest_tsconfig",
    );

    assert_eq!(
        json["tree"],
        serde_json::json!({
            "index.ts": [
                {
                    "issuer": "index.ts",
                    "request": "#ref-cycle/a.js",
                    "kind": "StaticExport",
                    "id": "a.ts"
                }
            ],
            "a.ts": [
                {
                    "issuer": "a.ts",
                    "request": "./b.js",
                    "kind": "StaticImport",
                    "id": "b.ts"
                }
            ],
            "b.ts": [
                {
                    "issuer": "b.ts",
                    "request": "./a.js",
                    "kind": "StaticImport",
                    "id": "a.ts"
                }
            ]
        })
    );

    let circulars = json["circulars"].as_array().unwrap();
    assert_eq!(circulars.len(), 1);
    let mut cycle: Vec<String> = circulars[0]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    cycle.sort();
    assert_eq!(cycle, vec!["a.ts", "b.ts"]);
}

#[test]
fn upstream_referenced_tsconfig_projects_and_group_by_package() {
    let packages = monorepo_fixture().join("packages");
    let packages_str = packages.to_string_lossy().to_string();

    let (_, json) = run_dpdm_json(
        &[
            "--cwd",
            &packages_str,
            "--tsconfig",
            "tsconfig.json",
            "--group-by-package",
            "--no-tree",
            "--no-warning",
            "ref-cycle/src/index.ts",
        ],
        &repo_root(),
        "referenced_tsconfig",
    );

    assert_eq!(
        json["circulars"],
        serde_json::json!([["@repo/ref-cycle"]])
    );
}

#[test]
fn upstream_group_by_package_tree_and_circulars() {
    let fixture = monorepo_fixture();
    let fixture_str = fixture.to_string_lossy().to_string();

    let (_, json) = run_dpdm_json(
        &[
            "--cwd",
            &fixture_str,
            "--group-by-package",
            "--no-tree",
            "--no-warning",
            "packages/app/src/index.ts",
            "packages/ui/src/index.ts",
        ],
        &repo_root(),
        "group_by_pkg_tree",
    );

    assert_eq!(json["entries"], serde_json::json!(["@repo/app", "@repo/ui"]));
    assert_eq!(
        json["tree"],
        serde_json::json!({
            "@repo/app": [
                {
                    "issuer": "@repo/app",
                    "request": "../../shared/src",
                    "kind": "StaticImport",
                    "id": "@repo/shared"
                },
                {
                    "issuer": "@repo/app",
                    "request": "../../ui/src",
                    "kind": "StaticImport",
                    "id": "@repo/ui"
                }
            ],
            "@repo/ui": [
                {
                    "issuer": "@repo/ui",
                    "request": "../../shared/src",
                    "kind": "StaticImport",
                    "id": "@repo/shared"
                }
            ],
            "@repo/shared": []
        })
    );
    assert_eq!(json["circulars"], serde_json::json!([]));

    let (_, cycle_json) = run_dpdm_json(
        &[
            "--cwd",
            &fixture_str,
            "--group-by-package",
            "--no-tree",
            "--no-warning",
            "packages/cycle-a/src/index.ts",
            "packages/cycle-b/src/index.ts",
        ],
        &repo_root(),
        "group_by_pkg_cycle",
    );

    let circulars = cycle_json["circulars"].as_array().unwrap();
    assert_eq!(circulars.len(), 1);
    let mut cycle: Vec<String> = circulars[0]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    cycle.sort();
    assert_eq!(cycle, vec!["@repo/cycle-a", "@repo/cycle-b"]);
}

#[test]
fn upstream_skip_imports_in_circular_check() {
    let fixture = monorepo_fixture();
    let fixture_str = fixture.to_string_lossy().to_string();

    let (_, json) = run_dpdm_json(
        &[
            "--cwd",
            &fixture_str,
            "--skip-imports",
            "packages/cycle-b/src/index.ts:packages/cycle-a/src/index.ts",
            "--no-tree",
            "--no-warning",
            "packages/cycle-a/src/index.ts",
            "packages/cycle-b/src/index.ts",
        ],
        &repo_root(),
        "skip_imports_exact",
    );
    assert_eq!(json["circulars"], serde_json::json!([]));

    let (_, json_regex) = run_dpdm_json(
        &[
            "--cwd",
            &fixture_str,
            "--skip-imports",
            "packages/cycle-a/src/index.ts:.*",
            "--no-tree",
            "--no-warning",
            "packages/cycle-a/src/index.ts",
        ],
        &repo_root(),
        "skip_imports_regex",
    );
    assert_eq!(json_regex["circulars"], serde_json::json!([]));
}

#[test]
fn upstream_ignore_miss_and_skip_warnings() {
    // Use fixtures/config/src so fixtures/config/dpdm.config.ts is NOT auto-loaded
    let src_dir = config_fixture().join("src");
    let src_dir_str = src_dir.to_string_lossy().to_string();

    // Without ignore: should warn about miss "vscode"
    let output_with_warn = run_dpdm(
        &[
            "--cwd",
            &src_dir_str,
            "--no-tree",
            "--no-circular",
            "--warning",
            "index.ts",
        ],
        &repo_root(),
    );
    assert!(output_with_warn.status.success());
    let stdout_warn = String::from_utf8_lossy(&output_with_warn.stdout);
    assert!(
        stdout_warn.contains("miss \"vscode\""),
        "expected miss vscode warning, got:\n{}",
        stdout_warn
    );

    // With --ignore-miss-warning: should suppress miss "vscode"
    let output_ignored = run_dpdm(
        &[
            "--cwd",
            &src_dir_str,
            "--no-tree",
            "--no-circular",
            "--warning",
            "--ignore-miss-warning",
            "^vscode$",
            "index.ts",
        ],
        &repo_root(),
    );
    assert!(output_ignored.status.success());
    let stdout_ignored = String::from_utf8_lossy(&output_ignored.stdout);
    assert!(
        !stdout_ignored.contains("miss \"vscode\""),
        "expected miss vscode warning to be suppressed, got:\n{}",
        stdout_ignored
    );

    // Test skip warning appears by default and is suppressed by --ignore-skip-warning
    let output_skip_default = run_dpdm(
        &[
            "--no-tree",
            "--no-circular",
            "--warning",
            "./example/index.js",
        ],
        &repo_root(),
    );
    assert!(output_skip_default.status.success());
    let stdout_skip_default = String::from_utf8_lossy(&output_skip_default.stdout);
    assert!(
        stdout_skip_default.contains("skip \"example/node_modules/include.js\""),
        "expected skip warning for node_modules by default, got:\n{}",
        stdout_skip_default
    );

    let output_skip_ignored = run_dpdm(
        &[
            "--no-tree",
            "--no-circular",
            "--warning",
            "--ignore-skip-warning",
            "node_modules",
            "./example/index.js",
        ],
        &repo_root(),
    );
    assert!(output_skip_ignored.status.success());
    let stdout_skip = String::from_utf8_lossy(&output_skip_ignored.stdout);
    assert!(
        !stdout_skip.contains("skip \"example/node_modules"),
        "expected skip warning to be suppressed, got:\n{}",
        stdout_skip
    );
}

#[test]
fn upstream_exclude_empty_string_includes_node_modules() {
    let (_, json) = run_dpdm_json(
        &[
            "--exclude",
            "",
            "--no-tree",
            "--no-circular",
            "--no-warning",
            "./example/index.js",
        ],
        &repo_root(),
        "exclude_empty",
    );
    let node_mod = json["tree"]
        .get("example/node_modules/include.js")
        .expect("node_modules/include.js should be in tree");
    assert!(
        node_mod.is_array(),
        "with --exclude \"\", node_modules file should be parsed (array), not skipped (null), got: {:?}",
        node_mod
    );
}

#[test]
fn upstream_explicit_json_config_with_symbol_extension() {
    let temp_dir = std::env::temp_dir().join(format!(
        "dpdm_json_cfg_test_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&temp_dir);
    fs::create_dir_all(&temp_dir).unwrap();

    let cfg_path = temp_dir.join("custom.config.json");
    let out_path = temp_dir.join("out.json");
    let symbol_fixture = repo_root().join("fixtures/symbol");

    fs::write(
        &cfg_path,
        serde_json::json!({
            "cwd": symbol_fixture.to_string_lossy(),
            "files": ["index.ts"],
            "symbol": true,
            "tree": false,
            "circular": false,
            "warning": false,
            "output": out_path.to_string_lossy()
        })
        .to_string(),
    )
    .unwrap();

    let output = run_dpdm(
        &["--config", &cfg_path.to_string_lossy()],
        &repo_root(),
    );
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let json: Value = serde_json::from_str(&fs::read_to_string(&out_path).unwrap()).unwrap();
    let _ = fs::remove_dir_all(&temp_dir);

    assert!(json["tree"].get("index.ts").is_some());
    assert!(
        json["symbol"].get("index.ts").is_some(),
        "dpdm-fast `symbol: true` in config should emit symbol graph"
    );
}

#[test]
fn upstream_config_file_auto_discovery_and_cli_override() {
    let fixture = config_fixture();
    let fixture_str = fixture.to_string_lossy().to_string();

    // Run with no positional files; should load dpdm.config.ts from cwd
    let output = run_dpdm(&["--cwd", &fixture_str], &repo_root());
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        !stdout.contains("Dependencies Tree"),
        "config sets tree: false, got:\n{}",
        stdout
    );
    assert!(
        stdout.contains("Circular Dependencies"),
        "config sets circular: true, got:\n{}",
        stdout
    );
    assert!(
        !stdout.contains("Warnings"),
        "config sets warning: false, got:\n{}",
        stdout
    );

    // CLI override: --tree --warning should override config's tree: false, warning: false
    let output_override = run_dpdm(
        &["--cwd", &fixture_str, "--tree", "--warning"],
        &repo_root(),
    );
    assert!(output_override.status.success());
    let stdout_override = String::from_utf8_lossy(&output_override.stdout);
    assert!(
        stdout_override.contains("Dependencies Tree"),
        "CLI --tree should override config tree: false, got:\n{}",
        stdout_override
    );
    assert!(
        stdout_override.contains("Warnings"),
        "CLI --warning should override config warning: false, got:\n{}",
        stdout_override
    );
    // Config's ignoreMissWarning: ['^vscode$'] should still apply
    assert!(
        !stdout_override.contains("miss \"vscode\""),
        "config ignoreMissWarning should still apply, got:\n{}",
        stdout_override
    );
}

#[test]
fn upstream_cli_flag_compatibility_ext_dotted_and_positive_booleans() {
    let out_file = temp_json_path("cli_compat");
    let out_str = out_file.to_string_lossy().to_string();

    let output = run_dpdm(
        &[
            "./example/index.js",
            "--ext",
            ".ts,.tsx,.mjs,.js,.jsx,.json",
            "--js",
            ".ts,.tsx,.mjs,.js,.jsx",
            "--tree",
            "--circular",
            "--no-warning",
            "--no-progress",
            "-o",
            &out_str,
        ],
        &repo_root(),
    );
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let _ = fs::remove_file(&out_file);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Dependencies Tree"));
    assert!(stdout.contains("Circular Dependencies"));
    assert!(!stdout.contains("Warnings"));
}

#[test]
fn upstream_overlapping_cycles_entry_order_and_determinism() {
    let fixture = repo_root().join("fixtures/overlapping-cycles");
    let fixture_str = fixture.to_string_lossy().to_string();

    // Entry b.ts -> matches upstream dpdm 3.14 / 4.3 / 5.0 (3 cycles rooted at b.ts)
    let (_, json_b) = run_dpdm_json(
        &[
            "--cwd",
            &fixture_str,
            "--no-tree",
            "--no-warning",
            "--no-progress",
            "./b.ts",
        ],
        &repo_root(),
        "overlapping_b",
    );
    assert_eq!(
        json_b["circulars"],
        serde_json::json!([
            ["b.ts", "c.ts", "a.ts"],
            ["c.ts", "a.ts"],
            ["b.ts", "c.ts"],
        ])
    );

    // Entry a.ts -> matches upstream dpdm 3.14 / 4.3 / 5.0 (2 cycles rooted at a.ts)
    let (_, json_a) = run_dpdm_json(
        &[
            "--cwd",
            &fixture_str,
            "--no-tree",
            "--no-warning",
            "--no-progress",
            "./a.ts",
        ],
        &repo_root(),
        "overlapping_a",
    );
    assert_eq!(
        json_a["circulars"],
        serde_json::json!([
            ["a.ts", "b.ts", "c.ts"],
            ["b.ts", "c.ts"],
        ])
    );

    // Entry c.ts -> matches upstream dpdm 3.14 / 4.3 / 5.0 (2 cycles rooted at c.ts)
    let (_, json_c) = run_dpdm_json(
        &[
            "--cwd",
            &fixture_str,
            "--no-tree",
            "--no-warning",
            "--no-progress",
            "./c.ts",
        ],
        &repo_root(),
        "overlapping_c",
    );
    assert_eq!(
        json_c["circulars"],
        serde_json::json!([
            ["c.ts", "a.ts", "b.ts"],
            ["c.ts", "a.ts"],
        ])
    );

    // Explicit multi-entry order is preserved (`b.ts a.ts` starts at `b.ts` -> 3 cycles)
    let (_, json_ba) = run_dpdm_json(
        &[
            "--cwd",
            &fixture_str,
            "--no-tree",
            "--no-warning",
            "--no-progress",
            "./b.ts",
            "./a.ts",
        ],
        &repo_root(),
        "overlapping_ba",
    );
    assert_eq!(json_ba["circulars"], json_b["circulars"]);

    // Multi-file glob is strictly deterministic across repeated runs
    let expected_glob_circulars = serde_json::json!([
        ["a.ts", "b.ts", "c.ts"],
        ["b.ts", "c.ts"],
    ]);
    for run in 0..5 {
        let (_, json_glob) = run_dpdm_json(
            &[
                "--cwd",
                &fixture_str,
                "--no-tree",
                "--no-warning",
                "--no-progress",
                "./*.ts",
            ],
            &repo_root(),
            &format!("overlapping_glob_{run}"),
        );
        assert_eq!(json_glob["entries"], serde_json::json!(["a.ts", "b.ts", "c.ts"]));
        assert_eq!(json_glob["circulars"], expected_glob_circulars);
    }
}

#[test]
fn upstream_group_by_package_collapses_wraparound_mid_package_cycle() {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "dpdm_fast_pkg_wraparound_{}_{}",
        std::process::id(),
        id
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("packages/pkg-a")).unwrap();
    fs::create_dir_all(dir.join("packages/pkg-b")).unwrap();
    fs::create_dir_all(dir.join("packages/pkg-c")).unwrap();

    fs::write(
        dir.join("packages/pkg-a/package.json"),
        r#"{"name":"@repo/pkg-a"}"#,
    )
    .unwrap();
    fs::write(
        dir.join("packages/pkg-b/package.json"),
        r#"{"name":"@repo/pkg-b"}"#,
    )
    .unwrap();
    fs::write(
        dir.join("packages/pkg-c/package.json"),
        r#"{"name":"@repo/pkg-c"}"#,
    )
    .unwrap();

    // Cross-package cycle spanning two files in pkg-a: a1 -> a2 -> b -> a1
    fs::write(dir.join("packages/pkg-a/a1.ts"), "import './a2';\n").unwrap();
    fs::write(dir.join("packages/pkg-a/a2.ts"), "import '../pkg-b/b';\n").unwrap();
    fs::write(dir.join("packages/pkg-b/b.ts"), "import '../pkg-a/a1';\n").unwrap();

    // Intra-package cycle inside pkg-c: c1 -> c2 -> c1
    fs::write(dir.join("packages/pkg-c/c1.ts"), "import './c2';\n").unwrap();
    fs::write(dir.join("packages/pkg-c/c2.ts"), "import './c1';\n").unwrap();

    let dir_str = dir.to_string_lossy().to_string();

    // Starting mid-package at a2.ts must collapse [pkg-a, pkg-b, pkg-a] to [pkg-a, pkg-b]
    // and deduplicate with the package-tree cycle so only one cycle is reported.
    let (_, json_a2) = run_dpdm_json(
        &[
            "--cwd",
            &dir_str,
            "--group-by-package",
            "--no-tree",
            "--no-warning",
            "--no-progress",
            "packages/pkg-a/a2.ts",
        ],
        &repo_root(),
        "pkg_wraparound_a2",
    );
    assert_eq!(
        json_a2["circulars"],
        serde_json::json!([["@repo/pkg-a", "@repo/pkg-b"]])
    );

    // Starting at a1.ts produces the identical single collapsed cycle.
    let (_, json_a1) = run_dpdm_json(
        &[
            "--cwd",
            &dir_str,
            "--group-by-package",
            "--no-tree",
            "--no-warning",
            "--no-progress",
            "packages/pkg-a/a1.ts",
        ],
        &repo_root(),
        "pkg_wraparound_a1",
    );
    assert_eq!(
        json_a1["circulars"],
        serde_json::json!([["@repo/pkg-a", "@repo/pkg-b"]])
    );

    // Starting at b.ts produces the single rotation ["@repo/pkg-b", "@repo/pkg-a"] (no duplicates).
    let (_, json_b) = run_dpdm_json(
        &[
            "--cwd",
            &dir_str,
            "--group-by-package",
            "--no-tree",
            "--no-warning",
            "--no-progress",
            "packages/pkg-b/b.ts",
        ],
        &repo_root(),
        "pkg_wraparound_b",
    );
    assert_eq!(
        json_b["circulars"],
        serde_json::json!([["@repo/pkg-b", "@repo/pkg-a"]])
    );

    // Intra-package-only cycle collapses to ["@repo/pkg-c"].
    let (_, json_c) = run_dpdm_json(
        &[
            "--cwd",
            &dir_str,
            "--group-by-package",
            "--no-tree",
            "--no-warning",
            "--no-progress",
            "packages/pkg-c/c1.ts",
        ],
        &repo_root(),
        "pkg_wraparound_intra",
    );
    assert_eq!(json_c["circulars"], serde_json::json!([["@repo/pkg-c"]]));

    let _ = fs::remove_dir_all(&dir);
}

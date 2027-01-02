use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

static TEST_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn bin_path() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_dpdm"))
}

fn temp_dir(name: &str) -> PathBuf {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "dpdm_cfg_validation_{}_{}_{}",
        name,
        std::process::id(),
        id
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn write_file(base: &Path, rel: &str, content: &str) {
    let p = base.join(rel);
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(p, content).unwrap();
}

fn run_dpdm(args: &[&str], cwd: &Path) -> Output {
    Command::new(bin_path())
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("failed to execute dpdm binary")
}

#[test]
fn unknown_config_fields_fail_fast_across_json_static_ts_and_dynamic_js() {
    let dir = temp_dir("unknown_fields");
    write_file(&dir, "src/index.ts", "export const x = 1;\n");

    // 1. JSON with unknown field -> exit 1 + field name on stderr
    write_file(
        &dir,
        "bad.config.json",
        r#"{ "files": ["src/index.ts"], "exitcode": "circular:1" }"#,
    );
    let out_json = run_dpdm(&["--config", "bad.config.json", "--no-progress"], &dir);
    assert_eq!(out_json.status.code(), Some(1));
    let stderr_json = String::from_utf8_lossy(&out_json.stderr);
    assert!(stderr_json.contains("exitcode"), "stderr: {}", stderr_json);

    // 2. JSON with $schema -> exit 0
    write_file(
        &dir,
        "schema.config.json",
        r#"{ "$schema": "https://example.com/dpdm.schema.json", "files": ["src/index.ts"], "tree": false, "warning": false }"#,
    );
    let out_schema = run_dpdm(&["--config", "schema.config.json", "--no-progress"], &dir);
    assert!(
        out_schema.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out_schema.stderr)
    );

    // 3. Static TS with unknown field -> exit 1 + field name on stderr
    write_file(
        &dir,
        "bad.config.ts",
        r#"
export default {
  files: ['src/index.ts'],
  exitcode: 'circular:1',
};
"#,
    );
    let out_ts = run_dpdm(&["--config", "bad.config.ts", "--no-progress"], &dir);
    assert_eq!(out_ts.status.code(), Some(1));
    let stderr_ts = String::from_utf8_lossy(&out_ts.stderr);
    assert!(stderr_ts.contains("exitcode"), "stderr: {}", stderr_ts);

    // 4. Dynamic CJS (Node fallback) with unknown field -> exit 1 + field name on stderr
    write_file(
        &dir,
        "bad.config.cjs",
        r#"
const entry = ['src', 'index.ts'].join('/');
module.exports = {
  files: [entry],
  exitcode: 'circular:1',
};
"#,
    );
    let out_cjs = run_dpdm(&["--config", "bad.config.cjs", "--no-progress"], &dir);
    assert_eq!(out_cjs.status.code(), Some(1));
    let stderr_cjs = String::from_utf8_lossy(&out_cjs.stderr);
    assert!(stderr_cjs.contains("exitcode"), "stderr: {}", stderr_cjs);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn invalid_skip_dynamic_imports_in_config_fails_with_allowed_values() {
    let dir = temp_dir("invalid_skip_dyn");
    write_file(&dir, "src/index.ts", "export const x = 1;\n");

    for (file, content) in [
        (
            "all.config.json",
            r#"{ "files": ["src/index.ts"], "skipDynamicImports": "all" }"#,
        ),
        (
            "case.config.ts",
            r#"export default { files: ['src/index.ts'], skipDynamicImports: 'Circular' };"#,
        ),
    ] {
        write_file(&dir, file, content);
        let out = run_dpdm(&["--config", file, "--no-progress"], &dir);
        assert_eq!(out.status.code(), Some(1), "file: {}", file);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("tree") && stderr.contains("circular"),
            "expected allowed values in stderr for {}, got: {}",
            file,
            stderr
        );
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn cli_boolean_overrides_can_disable_symbol_and_group_by_package_from_config() {
    let dir = temp_dir("bool_overrides");
    write_file(&dir, "packages/a/package.json", r#"{"name": "@scope/a"}"#);
    write_file(&dir, "packages/b/package.json", r#"{"name": "@scope/b"}"#);
    write_file(
        &dir,
        "packages/a/index.ts",
        "import { b } from '../b/index';\nexport const a = b + 1;\n",
    );
    write_file(&dir, "packages/b/index.ts", "export const b = 1;\n");
    write_file(
        &dir,
        "dpdm.config.json",
        r#"{
  "files": ["packages/a/index.ts"],
  "symbol": true,
  "groupByPackage": true,
  "tree": true,
  "circular": false,
  "warning": false
}"#,
    );

    // Baseline: config enables both symbol and groupByPackage
    let out_base_json = dir.join("base.json");
    let out_base = run_dpdm(
        &["--no-progress", "-o", out_base_json.to_str().unwrap()],
        &dir,
    );
    assert!(
        out_base.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out_base.stderr)
    );
    let base_val: Value = serde_json::from_slice(&fs::read(&out_base_json).unwrap()).unwrap();
    assert!(base_val.get("symbol").is_some(), "config should enable symbol");
    assert_eq!(base_val["entries"], serde_json::json!(["@scope/a"]));

    // Override forms: --no-symbol, --symbol false, --symbol=false, -S false,
    // --no-group-by-package, --group-by-package=false, --group-by-package false
    let cases: &[&[&str]] = &[
        &["--no-symbol", "--no-group-by-package"],
        &["--symbol", "false", "--group-by-package=false"],
        &["--symbol=false", "--group-by-package", "false"],
        &["-S", "false", "--no-group-by-package"],
    ];

    for (idx, flags) in cases.iter().enumerate() {
        let json_path = dir.join(format!("override_{}.json", idx));
        let mut args: Vec<&str> = flags.to_vec();
        args.extend(["--no-progress", "-o", json_path.to_str().unwrap()]);
        let out = run_dpdm(&args, &dir);
        assert!(
            out.status.success(),
            "flags {:?} failed; stderr: {}",
            flags,
            String::from_utf8_lossy(&out.stderr)
        );
        let val: Value = serde_json::from_slice(&fs::read(&json_path).unwrap()).unwrap();
        assert!(
            val.get("symbol").is_none(),
            "symbol should be disabled for {:?}",
            flags
        );
        assert_eq!(
            val["entries"],
            serde_json::json!(["packages/a/index.ts"]),
            "groupByPackage should be disabled and 'false' not treated as entry file for {:?}",
            flags
        );
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn non_json_dynamic_config_values_fail_fast() {
    let dir = temp_dir("non_json_dynamic_values");
    write_file(&dir, "src/index.ts", "export const x = 1;\n");

    write_file(
        &dir,
        "function.config.cjs",
        r#"module.exports = { files: ['src/index.ts'], tree: () => true };"#,
    );
    let out_function = run_dpdm(&["--config", "function.config.cjs", "--no-progress"], &dir);
    assert_eq!(out_function.status.code(), Some(1));
    let stderr_function = String::from_utf8_lossy(&out_function.stderr);
    assert!(
        stderr_function.contains("config.tree") && stderr_function.contains("function"),
        "expected function type error, got: {}",
        stderr_function
    );

    write_file(
        &dir,
        "nan.config.cjs",
        r#"module.exports = { files: ['src/index.ts'], progress: NaN };"#,
    );
    let out_nan = run_dpdm(&["--config", "nan.config.cjs", "--no-progress"], &dir);
    assert_eq!(out_nan.status.code(), Some(1));
    let stderr_nan = String::from_utf8_lossy(&out_nan.stderr);
    assert!(
        stderr_nan.contains("config.progress") && stderr_nan.contains("non-finite"),
        "expected non-finite number error, got: {}",
        stderr_nan
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn invalid_skip_imports_regex_fails_fast_instead_of_disabling_all_rules() {
    let dir = temp_dir("invalid_skip_imports");
    write_file(&dir, "src/a.ts", "import './b';\n");
    write_file(&dir, "src/b.ts", "import './a';\n");

    // CLI path with one valid rule and one invalid regex rule
    let out_cli = run_dpdm(
        &[
            "src/a.ts",
            "--no-progress",
            "--skip-imports",
            "src/b.ts:src/a.ts",
            "--skip-imports",
            "src/a.ts:[invalid",
        ],
        &dir,
    );
    assert_eq!(out_cli.status.code(), Some(1));
    let stderr_cli = String::from_utf8_lossy(&out_cli.stderr);
    assert!(
        stderr_cli.contains("src/a.ts:[invalid"),
        "expected offending rule in stderr, got: {}",
        stderr_cli
    );

    // Config path with one valid rule and one invalid regex rule
    write_file(
        &dir,
        "dpdm.config.json",
        r#"{ "files": ["src/a.ts"], "skipImports": ["src/b.ts:src/a.ts", "src/a.ts:[invalid"] }"#,
    );
    let out_cfg = run_dpdm(&["--no-progress"], &dir);
    assert_eq!(out_cfg.status.code(), Some(1));
    let stderr_cfg = String::from_utf8_lossy(&out_cfg.stderr);
    assert!(
        stderr_cfg.contains("src/a.ts:[invalid"),
        "expected offending rule in stderr, got: {}",
        stderr_cfg
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn regex_literal_flags_work_consistently_in_static_ts_and_node_fallback() {
    let dir = temp_dir("regex_flags");
    write_file(
        &dir,
        "src/index.ts",
        "import '../DIST/index';\nimport './keep';\n",
    );
    write_file(&dir, "src/keep.ts", "export const k = 1;\n");
    write_file(&dir, "DIST/index.ts", "import './inner';\n");
    write_file(&dir, "DIST/inner.ts", "export const d = 2;\n");

    // 1. Static TS config with /dist/i -> DIST/index.ts is excluded (null in tree, DIST/inner.ts not traversed)
    write_file(
        &dir,
        "static.config.ts",
        r#"
export default {
  files: ['src/index.ts'],
  exclude: /dist/i,
  tree: false,
  circular: false,
  warning: false,
};
"#,
    );
    let out_static_json = dir.join("static.json");
    let out_static = run_dpdm(
        &[
            "--config",
            "static.config.ts",
            "--no-progress",
            "-o",
            out_static_json.to_str().unwrap(),
        ],
        &dir,
    );
    assert!(
        out_static.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out_static.stderr)
    );
    let static_val: Value = serde_json::from_slice(&fs::read(&out_static_json).unwrap()).unwrap();
    assert!(
        static_val["tree"]["DIST/index.ts"].is_null(),
        "DIST/index.ts should be excluded by /dist/i in static path: {}",
        static_val
    );
    assert!(
        static_val["tree"].get("DIST/inner.ts").is_none(),
        "DIST/inner.ts should not be traversed when DIST/index.ts is excluded"
    );

    // 2. Dynamic CJS config (Node fallback) with /dist/i -> identical behavior
    write_file(
        &dir,
        "dynamic.config.cjs",
        r#"
const entry = ['src', 'index.ts'].join('/');
module.exports = {
  files: [entry],
  exclude: /dist/i,
  tree: false,
  circular: false,
  warning: false,
};
"#,
    );
    let out_dyn_json = dir.join("dynamic.json");
    let out_dyn = run_dpdm(
        &[
            "--config",
            "dynamic.config.cjs",
            "--no-progress",
            "-o",
            out_dyn_json.to_str().unwrap(),
        ],
        &dir,
    );
    assert!(
        out_dyn.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out_dyn.stderr)
    );
    let dyn_val: Value = serde_json::from_slice(&fs::read(&out_dyn_json).unwrap()).unwrap();
    assert!(
        dyn_val["tree"]["DIST/index.ts"].is_null(),
        "DIST/index.ts should be excluded by /dist/i in Node path: {}",
        dyn_val
    );
    assert!(dyn_val["tree"].get("DIST/inner.ts").is_none());

    // 3. Unsupported flag /dist/g -> exit 1 + clear error in both static and dynamic paths
    write_file(
        &dir,
        "bad-static.config.ts",
        r#"export default { files: ['src/index.ts'], exclude: /dist/g };"#,
    );
    let bad_static = run_dpdm(&["--config", "bad-static.config.ts", "--no-progress"], &dir);
    assert_eq!(bad_static.status.code(), Some(1));
    let bad_static_err = String::from_utf8_lossy(&bad_static.stderr);
    assert!(
        bad_static_err.contains("Unsupported regexp flag"),
        "stderr: {}",
        bad_static_err
    );

    write_file(
        &dir,
        "bad-dynamic.config.cjs",
        r#"const entry = ['src', 'index.ts'].join('/'); module.exports = { files: [entry], exclude: /dist/g };"#,
    );
    let bad_dyn = run_dpdm(&["--config", "bad-dynamic.config.cjs", "--no-progress"], &dir);
    assert_eq!(bad_dyn.status.code(), Some(1));
    let bad_dyn_err = String::from_utf8_lossy(&bad_dyn.stderr);
    assert!(
        bad_dyn_err.contains("Unsupported regexp flag"),
        "stderr: {}",
        bad_dyn_err
    );

    let _ = fs::remove_dir_all(&dir);
}

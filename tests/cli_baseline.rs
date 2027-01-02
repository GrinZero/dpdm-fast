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

fn temp_json_path(name: &str) -> PathBuf {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join("dpdm_fast_tests");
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

#[test]
fn example_json_output_and_circular_detection() {
    let out_file = temp_json_path("example_basic");
    let out_str = out_file.to_string_lossy().to_string();

    let output = run_dpdm(
        &[
            "./example/index.js",
            "-o",
            &out_str,
            "--no-tree",
            "--no-warning",
            "--no-progress",
        ],
        &repo_root(),
    );

    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let raw = fs::read_to_string(&out_file).expect("output json should exist");
    let _ = fs::remove_file(&out_file);
    let json: Value = serde_json::from_str(&raw).expect("valid json");

    let entries = json["entries"].as_array().expect("entries array");
    assert_eq!(entries, &[Value::String("example/index.js".to_string())]);

    let tree = json["tree"].as_object().expect("tree object");
    assert!(tree.contains_key("example/index.js"));
    assert!(tree.contains_key("example/circular_a.js"));
    assert!(tree.contains_key("example/circular_b.js"));

    let circulars = json["circulars"].as_array().expect("circulars array");
    assert!(!circulars.is_empty(), "example should contain circular deps");
}

#[test]
fn exit_code_circular_returns_specified_code() {
    let output = run_dpdm(
        &[
            "./example/index.js",
            "--no-tree",
            "--no-warning",
            "--no-progress",
            "--exit-code",
            "circular:1",
        ],
        &repo_root(),
    );

    assert_eq!(output.status.code(), Some(1));
}

#[test]
fn skip_dynamic_imports_modes_work() {
    let out_tree = temp_json_path("skip_dyn_tree");
    let out_tree_str = out_tree.to_string_lossy().to_string();

    let res = run_dpdm(
        &[
            "./fixtures/symbol/index.ts",
            "-d",
            "tree",
            "-o",
            &out_tree_str,
            "--no-tree",
            "--no-circular",
            "--no-warning",
            "--no-progress",
        ],
        &repo_root(),
    );
    assert!(res.status.success());

    let json: Value = serde_json::from_str(&fs::read_to_string(&out_tree).unwrap()).unwrap();
    let _ = fs::remove_file(&out_tree);
    let tree = json["tree"].as_object().unwrap();
    assert!(
        !tree.contains_key("fixtures/symbol/lazy.ts"),
        "dynamic import target should be skipped in tree mode"
    );
}

#[test]
fn symbol_analysis_outputs_imports_exports_and_rebindings() {
    let out_file = temp_json_path("symbol_mode");
    let out_str = out_file.to_string_lossy().to_string();

    let res = run_dpdm(
        &[
            "./fixtures/symbol/index.ts",
            "-S",
            "-o",
            &out_str,
            "--no-tree",
            "--no-circular",
            "--no-warning",
            "--no-progress",
        ],
        &repo_root(),
    );
    assert!(
        res.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&res.stderr)
    );

    let json: Value = serde_json::from_str(&fs::read_to_string(&out_file).unwrap()).unwrap();
    let _ = fs::remove_file(&out_file);

    let symbol = json["symbol"].as_object().expect("symbol object expected");
    let entry_sym = symbol
        .get("fixtures/symbol/index.ts")
        .and_then(|v| v.as_object())
        .expect("entry symbol node expected");

    let imports = entry_sym["imports"].as_array().expect("imports array");
    let exports = entry_sym["exports"].as_array().expect("exports array");

    assert!(
        imports
            .iter()
            .any(|i| i["local"] == "h" && i["imported"] == "helper" && i["source"] == "./helper"),
        "expected aliased import `h` from `./helper`, got: {:?}",
        imports
    );
    assert!(
        imports
            .iter()
            .any(|i| i["local"] == "DefaultVal" && i["imported"] == "default"),
        "expected default import `DefaultVal`, got: {:?}",
        imports
    );
    assert!(
        exports.iter().any(|e| e["exported"] == "result"),
        "expected export `result`, got: {:?}",
        exports
    );
    assert!(
        exports
            .iter()
            .any(|e| e["exported"] == "*" && e["reexport_source"] == "./reexport"),
        "expected star re-export from `./reexport`, got: {:?}",
        exports
    );
}

#[test]
fn transform_strips_type_only_imports_but_keeps_side_effect_and_runtime_imports() {
    let out_file = temp_json_path("transform_mode");
    let out_str = out_file.to_string_lossy().to_string();

    let res = run_dpdm(
        &[
            "./fixtures/transform/index.ts",
            "-T",
            "-o",
            &out_str,
            "--no-tree",
            "--no-circular",
            "--no-warning",
            "--no-progress",
        ],
        &repo_root(),
    );
    assert!(
        res.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&res.stderr)
    );

    let json: Value = serde_json::from_str(&fs::read_to_string(&out_file).unwrap()).unwrap();
    let _ = fs::remove_file(&out_file);

    let tree = json["tree"].as_object().unwrap();
    let deps = tree["fixtures/transform/index.ts"]
        .as_array()
        .expect("deps array");
    let requests: Vec<&str> = deps
        .iter()
        .filter_map(|d| d["request"].as_str())
        .collect();

    assert!(
        requests.contains(&"./side-effect"),
        "side-effect import must be preserved in -T mode, got: {:?}",
        requests
    );
    assert!(
        requests.contains(&"./mixed"),
        "mixed runtime import must be preserved in -T mode, got: {:?}",
        requests
    );
    assert!(
        !requests.contains(&"./types"),
        "import type should be stripped in -T mode, got: {:?}",
        requests
    );
    assert!(
        !requests.contains(&"./type-only-usage"),
        "type-only referenced import should be stripped in -T mode, got: {:?}",
        requests
    );
}

#[test]
fn typescript_angle_assertions_and_tsx_keep_runtime_imports() {
    for (entry, transform) in [
        ("fixtures/ts-syntax/assertion.ts", false),
        ("fixtures/ts-syntax/assertion.ts", true),
        ("fixtures/ts-syntax/view.tsx", true),
    ] {
        let path = temp_json_path("ts_syntax");
        let mut args = vec![entry, "-o", path.to_str().unwrap(), "--no-progress"];
        if transform {
            args.push("-T");
        }
        let output = run_dpdm(&args, &repo_root());
        assert!(output.status.success(), "{:?}", output);
        let json: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let _ = fs::remove_file(&path);
        assert!(
            json["tree"][entry].as_array().unwrap().iter().any(|dep| {
                dep["id"] == "fixtures/ts-syntax/value.ts" && dep["kind"] == "StaticImport"
            }),
            "{entry} (transform={transform}): {json}"
        );
    }
}

#[test]
fn swc_parse_failure_is_reported_as_skipped_not_empty() {
    let entry = "fixtures/ts-syntax/invalid.ts";
    let path = temp_json_path("parse_failure");
    let output = run_dpdm(
        &[entry, "-S", "--no-tree", "--no-progress", "-o", path.to_str().unwrap()],
        &repo_root(),
    );
    assert!(output.status.success(), "{:?}", output);
    let json: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let _ = fs::remove_file(&path);
    assert_eq!(json["tree"].as_object().unwrap().get(entry), Some(&Value::Null));
    assert!(String::from_utf8_lossy(&output.stdout).contains("skip"), "{:?}", output);
}

#[test]
fn transform_keeps_tsx_component_edge_inside_switch_case_in_callback() {
    let entry = "fixtures/ts-syntax/switch-case-tsx/entry.tsx";
    let path = temp_json_path("switch_case_tsx");
    let output = run_dpdm(
        &[
            entry,
            "-T",
            "--no-tree",
            "--no-warning",
            "--no-progress",
            "-o",
            path.to_str().unwrap(),
        ],
        &repo_root(),
    );
    assert!(output.status.success(), "{:?}", output);
    let json: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let _ = fs::remove_file(&path);
    let edges = json["tree"][entry].as_array().unwrap();
    assert_eq!(edges.len(), 1, "{json}");
    assert_eq!(
        edges[0]["id"],
        "fixtures/ts-syntax/switch-case-tsx/state.tsx"
    );
    assert_eq!(edges[0]["kind"], "StaticImport");
    assert_eq!(edges[0]["request"], "./state");
}

#[test]
fn transform_distinguishes_type_queries_from_runtime_imports() {
    let entry = "fixtures/ts-syntax/typeof-import.ts";
    for transform in [false, true] {
        let path = temp_json_path(if transform {
            "typeof_import_t"
        } else {
            "typeof_import_no_t"
        });
        let mut args = vec![entry, "--no-progress", "-o", path.to_str().unwrap()];
        if transform {
            args.push("-T");
        }
        let output = run_dpdm(&args, &repo_root());
        assert!(output.status.success(), "transform={transform}: {:?}", output);
        let json: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let _ = fs::remove_file(&path);
        let edges = json["tree"][entry].as_array().unwrap();
        assert_eq!(edges.len(), 1, "transform={transform}: {json}");
        assert_eq!(edges[0]["id"], "fixtures/ts-syntax/runtime.ts");
        assert_eq!(edges[0]["kind"], "DynamicImport");
    }
}

#[test]
fn issue_31_typeof_import_type_query_vs_dynamic_import_cli_parity() {
    // 1. Minimal repro from issue #31: type query `typeof import('./store').store` adds no edge
    // and exits 0 both without -T and with -T.
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir_type_only = std::env::temp_dir().join(format!(
        "dpdm_fast_issue_31_type_query_{}_{}",
        std::process::id(),
        id
    ));
    let _ = fs::remove_dir_all(&dir_type_only);
    fs::create_dir_all(&dir_type_only).unwrap();

    fs::write(
        dir_type_only.join("handler.ts"),
        "export interface Options { store?: typeof import('./store').store }\nexport const key = 1;\n",
    )
    .unwrap();
    fs::write(
        dir_type_only.join("store.ts"),
        "import { key } from './handler';\nexport const store = { key };\n",
    )
    .unwrap();

    for transform in [false, true] {
        let out_path = dir_type_only.join(format!("out_{transform}.json"));
        let mut args = vec![
            "--no-tree",
            "--warning=false",
            "--no-progress",
            "--exit-code",
            "circular:1",
            "-o",
            out_path.to_str().unwrap(),
            "./store.ts",
        ];
        if transform {
            args.push("-T");
        }
        let output = run_dpdm(&args, &dir_type_only);
        assert_eq!(
            output.status.code(),
            Some(0),
            "type query repro should exit 0 (transform={transform})\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let json: Value = serde_json::from_slice(&fs::read(&out_path).unwrap()).unwrap();
        assert_eq!(json["tree"]["handler.ts"], serde_json::json!([]), "{json}");
        assert_eq!(json["circulars"], serde_json::json!([]), "{json}");
    }
    let _ = fs::remove_dir_all(&dir_type_only);

    // 2. Real expression-level dynamic `import('./store')` produces a DynamicImport edge,
    // a cycle `store.ts -> handler.ts`, and exits 1 both without -T and with -T.
    let id2 = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir_dyn = std::env::temp_dir().join(format!(
        "dpdm_fast_issue_31_dynamic_{}_{}",
        std::process::id(),
        id2
    ));
    let _ = fs::remove_dir_all(&dir_dyn);
    fs::create_dir_all(&dir_dyn).unwrap();

    fs::write(
        dir_dyn.join("handler.ts"),
        "export const key = 1;\nexport const loadStore = () => import('./store');\n",
    )
    .unwrap();
    fs::write(
        dir_dyn.join("store.ts"),
        "import { key } from './handler';\nexport const store = { key };\n",
    )
    .unwrap();

    for transform in [false, true] {
        let out_path = dir_dyn.join(format!("out_{transform}.json"));
        let mut args = vec![
            "--no-tree",
            "--warning=false",
            "--no-progress",
            "--exit-code",
            "circular:1",
            "-o",
            out_path.to_str().unwrap(),
            "./store.ts",
        ];
        if transform {
            args.push("-T");
        }
        let output = run_dpdm(&args, &dir_dyn);
        assert_eq!(
            output.status.code(),
            Some(1),
            "expression dynamic import should exit 1 (transform={transform})"
        );
        let json: Value = serde_json::from_slice(&fs::read(&out_path).unwrap()).unwrap();
        let handler_deps = json["tree"]["handler.ts"].as_array().unwrap();
        assert_eq!(handler_deps.len(), 1, "{json}");
        assert_eq!(handler_deps[0]["kind"], "DynamicImport");
        assert_eq!(handler_deps[0]["id"], "store.ts");
        assert_eq!(
            json["circulars"],
            serde_json::json!([["store.ts", "handler.ts"]])
        );
    }
    let _ = fs::remove_dir_all(&dir_dyn);

    // 3. File containing BOTH a type-query `typeof import('./store').store` AND a real
    // expression-level dynamic `import('./runtime')`: only the runtime dynamic import is recorded.
    let id3 = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir_mixed = std::env::temp_dir().join(format!(
        "dpdm_fast_issue_31_mixed_{}_{}",
        std::process::id(),
        id3
    ));
    let _ = fs::remove_dir_all(&dir_mixed);
    fs::create_dir_all(&dir_mixed).unwrap();

    fs::write(
        dir_mixed.join("handler.ts"),
        "export interface Options { store?: typeof import('./store').store }\nexport const key = 1;\nexport const loadRuntime = () => import('./runtime');\n",
    )
    .unwrap();
    fs::write(
        dir_mixed.join("store.ts"),
        "import { key } from './handler';\nexport const store = { key };\n",
    )
    .unwrap();
    fs::write(
        dir_mixed.join("runtime.ts"),
        "import { key } from './handler';\nexport const runtime = { key };\n",
    )
    .unwrap();

    for transform in [false, true] {
        let out_path = dir_mixed.join(format!("out_{transform}.json"));
        let mut args = vec![
            "--no-tree",
            "--warning=false",
            "--no-progress",
            "--exit-code",
            "circular:1",
            "-o",
            out_path.to_str().unwrap(),
            "./store.ts",
        ];
        if transform {
            args.push("-T");
        }
        let output = run_dpdm(&args, &dir_mixed);
        assert_eq!(
            output.status.code(),
            Some(1),
            "mixed file with real runtime cycle should exit 1 (transform={transform})"
        );
        let json: Value = serde_json::from_slice(&fs::read(&out_path).unwrap()).unwrap();
        let handler_deps = json["tree"]["handler.ts"].as_array().unwrap();
        assert_eq!(handler_deps.len(), 1, "only runtime import should exist: {json}");
        assert_eq!(handler_deps[0]["kind"], "DynamicImport");
        assert_eq!(handler_deps[0]["id"], "runtime.ts");
        assert_eq!(
            json["circulars"],
            serde_json::json!([["handler.ts", "runtime.ts"]]),
            "store.ts must not be part of the cycle: {json}"
        );
    }
    let _ = fs::remove_dir_all(&dir_mixed);
}

#[test]
fn issue_31_dpdm_ignore_on_exported_dynamic_import_with_and_without_transform() {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "dpdm_fast_issue_31_ignore_export_dyn_{}_{}",
        std::process::id(),
        id
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    fs::write(
        dir.join("main.ts"),
        "export const key = 1;\n// @dpdm-ignore\nexport const load = import('./feature');\n// @dpdm-ignore\nexport const loadArrow = () => import('./feature');\n// @dpdm-ignore\nexport default import('./feature');\n",
    )
    .unwrap();
    fs::write(
        dir.join("feature.ts"),
        "import { key } from './main';\nexport const feature = { key };\n",
    )
    .unwrap();

    for transform in [false, true] {
        let out_path = dir.join(format!("out_{transform}.json"));
        let mut args = vec![
            "--no-tree",
            "--warning=false",
            "--no-progress",
            "--enable-comments",
            "--exit-code",
            "circular:1",
            "-o",
            out_path.to_str().unwrap(),
            "./main.ts",
            "./feature.ts",
        ];
        if transform {
            args.push("-T");
        }
        let output = run_dpdm(&args, &dir);
        assert_eq!(
            output.status.code(),
            Some(0),
            "@dpdm-ignore on exported dynamic import should exit 0 with --enable-comments (transform={transform})\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let json: Value = serde_json::from_slice(&fs::read(&out_path).unwrap()).unwrap();
        assert_eq!(json["tree"]["main.ts"], serde_json::json!([]), "{json}");
        assert_eq!(json["circulars"], serde_json::json!([]), "{json}");

        // Without --enable-comments (default), @dpdm-ignore is not honored
        let out_default = dir.join(format!("out_default_{transform}.json"));
        let mut default_args = vec![
            "--no-tree",
            "--warning=false",
            "--no-progress",
            "--exit-code",
            "circular:1",
            "-o",
            out_default.to_str().unwrap(),
            "./main.ts",
            "./feature.ts",
        ];
        if transform {
            default_args.push("-T");
        }
        let default_output = run_dpdm(&default_args, &dir);
        assert_eq!(
            default_output.status.code(),
            Some(1),
            "@dpdm-ignore should be ignored by default without --enable-comments (transform={transform})"
        );
        let default_json: Value = serde_json::from_slice(&fs::read(&out_default).unwrap()).unwrap();
        assert_eq!(default_json["tree"]["main.ts"].as_array().unwrap().len(), 3, "{default_json}");
        assert!(!default_json["circulars"].as_array().unwrap().is_empty(), "{default_json}");
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn transform_keeps_class_extends_factory_arg_edge_and_exits_1_on_cycle() {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "dpdm_fast_issue_18_{}_{}",
        std::process::id(),
        id
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    fs::write(
        dir.join("a.ts"),
        "import { make } from './factory';\nimport { Value } from './b';\nexport class Result extends make()({ cause: Value }) {}\n",
    )
    .unwrap();
    fs::write(
        dir.join("b.ts"),
        "import './a';\nexport class Value {}\n",
    )
    .unwrap();
    fs::write(
        dir.join("factory.ts"),
        "export const make = () => (_: object) => class {};\n",
    )
    .unwrap();

    let out_path = dir.join("out.json");
    let output = run_dpdm(
        &[
            "-T",
            "--no-warning",
            "--no-tree",
            "--no-progress",
            "--exit-code",
            "circular:1",
            "-o",
            out_path.to_str().unwrap(),
            "a.ts",
            "b.ts",
        ],
        &dir,
    );

    assert_eq!(
        output.status.code(),
        Some(1),
        "expected exit code 1 on cycle under -T\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let json: Value = serde_json::from_slice(&fs::read(&out_path).unwrap()).unwrap();
    let a_edges = json["tree"]["a.ts"].as_array().expect("a.ts edges");
    assert!(
        a_edges
            .iter()
            .any(|dep| dep["id"] == "b.ts" && dep["request"] == "./b" && dep["kind"] == "StaticImport"),
        "expected runtime edge a.ts -> b.ts, got: {json}"
    );
    assert!(
        a_edges.iter().any(|dep| {
            dep["id"] == "factory.ts"
                && dep["request"] == "./factory"
                && dep["kind"] == "StaticImport"
        }),
        "expected runtime edge a.ts -> factory.ts, got: {json}"
    );

    let circulars = json["circulars"].as_array().expect("circulars array");
    assert_eq!(circulars.len(), 1, "expected 1 circular dependency: {json}");
    let cycle: Vec<&str> = circulars[0]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert_eq!(cycle, vec!["a.ts", "b.ts"]);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn transform_class_heritage_keeps_runtime_args_and_strips_type_only_refs() {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "dpdm_fast_heritage_{}_{}",
        std::process::id(),
        id
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    fs::write(
        dir.join("entry.ts"),
        r#"import { make } from './factory';
import { Value } from './value';
import { TypeArg } from './type-arg';
import { Iface } from './iface';
import { FieldType } from './field-type';

export class Result extends make<TypeArg>()({ cause: Value }) implements Iface {
  detail?: FieldType;
}
"#,
    )
    .unwrap();
    fs::write(
        dir.join("factory.ts"),
        "export const make = <T>() => (_: object) => class {};\n",
    )
    .unwrap();
    fs::write(dir.join("value.ts"), "export class Value {}\n").unwrap();
    fs::write(dir.join("type-arg.ts"), "export type TypeArg = string;\n").unwrap();
    fs::write(dir.join("iface.ts"), "export interface Iface {}\n").unwrap();
    fs::write(dir.join("field-type.ts"), "export type FieldType = number;\n").unwrap();

    let out_path = dir.join("out.json");
    let output = run_dpdm(
        &[
            "-T",
            "--no-warning",
            "--no-tree",
            "--no-circular",
            "--no-progress",
            "-o",
            out_path.to_str().unwrap(),
            "entry.ts",
        ],
        &dir,
    );
    assert!(output.status.success(), "{:?}", output);

    let json: Value = serde_json::from_slice(&fs::read(&out_path).unwrap()).unwrap();
    let edges = json["tree"]["entry.ts"].as_array().expect("entry.ts edges");
    let ids: Vec<&str> = edges.iter().filter_map(|d| d["id"].as_str()).collect();
    assert_eq!(ids, vec!["factory.ts", "value.ts"], "got: {json}");
    assert!(json["tree"].get("type-arg.ts").is_none());
    assert!(json["tree"].get("iface.ts").is_none());
    assert!(json["tree"].get("field-type.ts").is_none());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn cli_explicit_tsconfig_missing_directory_and_malformed_exit_cleanly_with_code_1() {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "dpdm_fast_tsconfig_cli_err_{}_{}",
        std::process::id(),
        id
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("subdir")).unwrap();
    fs::write(dir.join("index.ts"), "export const x = 1;\n").unwrap();
    fs::write(
        dir.join("tsconfig.broken.json"),
        "{\n  \"compilerOptions\": {\n    \"paths\": { broken }\n  }\n}\n",
    )
    .unwrap();

    // 1. Missing --tsconfig path
    let missing = run_dpdm(
        &[
            "index.ts",
            "--tsconfig",
            "does-not-exist.json",
            "--no-tree",
            "--no-circular",
            "--no-warning",
        ],
        &dir,
    );
    assert_eq!(missing.status.code(), Some(1), "stderr: {}", String::from_utf8_lossy(&missing.stderr));
    let missing_err = String::from_utf8_lossy(&missing.stderr);
    assert!(
        missing_err.contains("does-not-exist.json") && missing_err.contains("not a file"),
        "unexpected stderr: {}",
        missing_err
    );

    // 2. Directory --tsconfig path
    let is_dir = run_dpdm(
        &[
            "index.ts",
            "--tsconfig",
            "subdir",
            "--no-tree",
            "--no-circular",
            "--no-warning",
        ],
        &dir,
    );
    assert_eq!(is_dir.status.code(), Some(1), "stderr: {}", String::from_utf8_lossy(&is_dir.stderr));
    let dir_err = String::from_utf8_lossy(&is_dir.stderr);
    assert!(
        dir_err.contains("subdir") && dir_err.contains("not a file"),
        "unexpected stderr: {}",
        dir_err
    );

    // 3. Syntax-invalid explicit --tsconfig
    let malformed = run_dpdm(
        &[
            "index.ts",
            "--tsconfig",
            "tsconfig.broken.json",
            "--no-tree",
            "--no-circular",
            "--no-warning",
        ],
        &dir,
    );
    assert_eq!(
        malformed.status.code(),
        Some(1),
        "stderr: {}",
        String::from_utf8_lossy(&malformed.stderr)
    );
    let malformed_err = String::from_utf8_lossy(&malformed.stderr);
    assert!(
        malformed_err.contains("tsconfig.broken.json")
            && malformed_err.contains("line 3")
            && malformed_err.contains("column"),
        "expected path + line/column in stderr, got: {}",
        malformed_err
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn cli_auto_discovered_and_referenced_malformed_tsconfig_emit_deduplicated_warnings() {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "dpdm_fast_tsconfig_cli_warn_{}_{}",
        std::process::id(),
        id
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("packages/app/src")).unwrap();
    fs::create_dir_all(dir.join("packages/broken-ref")).unwrap();
    fs::create_dir_all(dir.join("packages/unrelated-fixture")).unwrap();

    // Unrelated broken tsconfig should never abort or appear when not touched
    fs::write(
        dir.join("packages/unrelated-fixture/tsconfig.json"),
        "{ totally invalid json ",
    )
    .unwrap();

    // Auto-discovered root tsconfig.json with broken JSONC syntax
    fs::write(
        dir.join("tsconfig.json"),
        "{\n  \"compilerOptions\": {\n    \"baseUrl\": invalid_token\n  }\n}\n",
    )
    .unwrap();
    fs::write(
        dir.join("packages/app/src/index.ts"),
        "import './a';\nimport './b';\n",
    )
    .unwrap();
    fs::write(dir.join("packages/app/src/a.ts"), "export const a = 1;\n").unwrap();
    fs::write(dir.join("packages/app/src/b.ts"), "export const b = 2;\n").unwrap();

    let auto_out = run_dpdm(
        &[
            "packages/app/src/index.ts",
            "--no-tree",
            "--no-circular",
            "--no-progress",
        ],
        &dir,
    );
    assert!(
        auto_out.status.success(),
        "auto-discovered malformed tsconfig should not abort scan; stderr: {}",
        String::from_utf8_lossy(&auto_out.stderr)
    );
    let auto_stdout = String::from_utf8_lossy(&auto_out.stdout);
    assert!(
        auto_stdout.contains("tsconfig \"tsconfig.json\"")
            && auto_stdout.contains("line 3")
            && auto_stdout.contains("column"),
        "expected tsconfig warning with path and line/column, got:\n{}",
        auto_stdout
    );
    assert_eq!(
        auto_stdout.matches("tsconfig \"tsconfig.json\"").count(),
        1,
        "expected deduplicated single warning, got:\n{}",
        auto_stdout
    );
    assert!(
        !auto_stdout.contains("unrelated-fixture"),
        "unrelated fixture should not be reported:\n{}",
        auto_stdout
    );

    // Valid explicit tsconfig with a broken referenced tsconfig
    fs::write(
        dir.join("tsconfig.valid.json"),
        r#"{
  "files": [],
  "references": [
    { "path": "./packages/broken-ref" },
    { "path": "./packages/broken-ref/tsconfig.json" }
  ]
}"#,
    )
    .unwrap();
    fs::write(
        dir.join("packages/broken-ref/tsconfig.json"),
        "{\n  \"compilerOptions\": { bad }\n}\n",
    )
    .unwrap();

    let ref_out = run_dpdm(
        &[
            "packages/app/src/index.ts",
            "--tsconfig",
            "tsconfig.valid.json",
            "--no-tree",
            "--no-circular",
            "--no-progress",
        ],
        &dir,
    );
    assert!(
        ref_out.status.success(),
        "broken referenced tsconfig should not abort scan; stderr: {}",
        String::from_utf8_lossy(&ref_out.stderr)
    );
    let ref_stdout = String::from_utf8_lossy(&ref_out.stdout);
    assert!(
        ref_stdout.contains("tsconfig \"packages/broken-ref/tsconfig.json\"")
            && ref_stdout.contains("line 2")
            && ref_stdout.contains("column"),
        "expected referenced tsconfig warning, got:\n{}",
        ref_stdout
    );
    assert_eq!(
        ref_stdout
            .matches("tsconfig \"packages/broken-ref/tsconfig.json\"")
            .count(),
        1,
        "expected deduplicated referenced tsconfig warning, got:\n{}",
        ref_stdout
    );

    let _ = fs::remove_dir_all(&dir);
}

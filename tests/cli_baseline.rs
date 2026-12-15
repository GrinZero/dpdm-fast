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
    let path = temp_json_path("typeof_import");
    let output = run_dpdm(
        &[entry, "-T", "--no-progress", "-o", path.to_str().unwrap()],
        &repo_root(),
    );
    assert!(output.status.success(), "{:?}", output);
    let json: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let _ = fs::remove_file(&path);
    let edges = json["tree"][entry].as_array().unwrap();
    assert_eq!(edges.len(), 1, "{json}");
    assert_eq!(edges[0]["id"], "fixtures/ts-syntax/runtime.ts");
    assert_eq!(edges[0]["kind"], "DynamicImport");
}

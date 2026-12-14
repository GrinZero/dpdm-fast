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
fn upstream_brace_glob_and_boolean_values_work_together() {
    let path = temp_json_path("brace_boolean");
    let output = run_dpdm(
        &[
            "fixtures/cli-compat/{entry,view}.{ts,tsx}",
            "--warning", "false", "--tree", "false", "-T", "true",
            "--no-progress", "-o", path.to_str().unwrap(),
        ],
        &repo_root(),
    );
    assert!(output.status.success(), "{:?}", output);
    let json: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let _ = fs::remove_file(&path);
    assert_eq!(
        json["entries"],
        serde_json::json!(["fixtures/cli-compat/entry.ts", "fixtures/cli-compat/view.tsx"])
    );
    assert!(!String::from_utf8_lossy(&output.stdout).contains("Dependencies Tree"));
}

#[test]
fn explicit_false_transform_overrides_earlier_flag() {
    let path = temp_json_path("explicit_false_transform");
    let output = run_dpdm(
        &[
            "fixtures/cli-compat/type-only.ts", "-T", "--transform=false",
            "--no-progress", "-o", path.to_str().unwrap(),
        ],
        &repo_root(),
    );
    assert!(output.status.success(), "{:?}", output);
    let json: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let _ = fs::remove_file(&path);
    assert_eq!(json["entries"], serde_json::json!(["fixtures/cli-compat/type-only.ts"]));
    assert_eq!(json["tree"]["fixtures/cli-compat/type-only.ts"][0]["request"], "./value");
}

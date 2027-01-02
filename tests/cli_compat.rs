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

fn temp_project_dir(name: &str) -> PathBuf {
    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "dpdm_cli_compat_{}_{}_{}",
        name,
        std::process::id(),
        id
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("src/nested")).unwrap();
    fs::write(dir.join("src/index.ts"), "import './used';\n").unwrap();
    fs::write(dir.join("src/used.ts"), "export const u = 1;\n").unwrap();
    fs::write(dir.join("src/unused.ts"), "export const d = 2;\n").unwrap();
    fs::write(dir.join("src/nested/deep.ts"), "export const deep = 3;\n").unwrap();
    dir
}

#[test]
fn mixed_valid_and_invalid_entry_glob_fails_with_exit_code_1() {
    let dir = temp_project_dir("mixed_invalid_entry");
    let output = run_dpdm(&["src/index.ts", "src/[bad", "--no-progress"], &dir);
    let _ = fs::remove_dir_all(&dir);

    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("src/[bad"), "stderr was:\n{}", stderr);
}

#[test]
fn entry_brace_expansion_overflow_fails_with_exit_code_1() {
    let dir = temp_project_dir("entry_brace_overflow");
    let overflow_pat = "src/{a,b}{a,b}{a,b}{a,b}{a,b}{a,b}{a,b}{a,b}{a,b}{a,b}{a,b}.ts";
    let output = run_dpdm(&["src/index.ts", overflow_pat, "--no-progress"], &dir);
    let _ = fs::remove_dir_all(&dir);

    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("1024"), "stderr was:\n{}", stderr);
}

#[test]
fn extensionless_entry_continues_to_resolve() {
    let dir = temp_project_dir("extensionless_entry");
    let output = run_dpdm(
        &["src/index", "--no-progress", "--no-warning", "--no-circular"],
        &dir,
    );
    let _ = fs::remove_dir_all(&dir);

    assert!(output.status.success(), "{:?}", output);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("src/index.ts"), "stdout was:\n{}", stdout);
    assert!(stdout.contains("src/used.ts"), "stdout was:\n{}", stdout);
}

#[test]
fn detect_unused_invalid_glob_and_brace_overflow_fail_with_exit_code_1() {
    let dir = temp_project_dir("unused_invalid_glob");

    let bad_out = run_dpdm(
        &[
            "src/index.ts",
            "--no-progress",
            "--no-tree",
            "--no-warning",
            "--no-circular",
            "--detect-unused-files-from",
            "src/[bad",
        ],
        &dir,
    );
    assert_eq!(bad_out.status.code(), Some(1));
    let bad_stderr = String::from_utf8_lossy(&bad_out.stderr);
    assert!(bad_stderr.contains("src/[bad"), "stderr was:\n{}", bad_stderr);

    let overflow_pat = "src/**/*.{a,b}{a,b}{a,b}{a,b}{a,b}{a,b}{a,b}{a,b}{a,b}{a,b}{a,b}.ts";
    let overflow_out = run_dpdm(
        &[
            "src/index.ts",
            "--no-progress",
            "--no-tree",
            "--no-warning",
            "--no-circular",
            "--detect-unused-files-from",
            overflow_pat,
        ],
        &dir,
    );
    let _ = fs::remove_dir_all(&dir);

    assert_eq!(overflow_out.status.code(), Some(1));
    let overflow_stderr = String::from_utf8_lossy(&overflow_out.stderr);
    assert!(
        overflow_stderr.contains("1024"),
        "stderr was:\n{}",
        overflow_stderr
    );
}

#[test]
fn detect_unused_zero_matches_warns_instead_of_green_success() {
    let dir = temp_project_dir("unused_zero_match");
    let output = run_dpdm(
        &[
            "src/index.ts",
            "--no-progress",
            "--no-tree",
            "--no-warning",
            "--no-circular",
            "--detect-unused-files-from",
            "srcc/**/*.*",
        ],
        &dir,
    );
    let _ = fs::remove_dir_all(&dir);

    assert!(output.status.success(), "{:?}", output);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        !stdout.contains("Congratulations, no unused file was found"),
        "must not print green success on 0 matches; got:\n{}",
        stdout
    );
    assert!(stdout.contains("Warning"), "stdout was:\n{}", stdout);
    assert!(stdout.contains("srcc/**/*.*"), "stdout was:\n{}", stdout);
}

#[test]
fn detect_unused_fallback_does_not_report_subdirs_or_nonexistent_literals() {
    let dir = temp_project_dir("unused_fallback_filter");

    // `src/*` matches `src/nested` (directory) as well as files; `src/nested` must not appear
    let star_out = run_dpdm(
        &[
            "src/index.ts",
            "--no-progress",
            "--no-tree",
            "--no-warning",
            "--no-circular",
            "--detect-unused-files-from",
            "src/*",
        ],
        &dir,
    );
    assert!(star_out.status.success(), "{:?}", star_out);
    let star_stdout = String::from_utf8_lossy(&star_out.stdout);
    assert!(star_stdout.contains("src/unused.ts"), "got:\n{}", star_stdout);
    assert!(
        !star_stdout.contains("src/nested"),
        "directory must not be reported as unused file; got:\n{}",
        star_stdout
    );

    // Non-existent literal path must warn (0 matches), not report itself as unused
    let missing_out = run_dpdm(
        &[
            "src/index.ts",
            "--no-progress",
            "--no-tree",
            "--no-warning",
            "--no-circular",
            "--detect-unused-files-from",
            "src/nonexistent.ts",
        ],
        &dir,
    );
    let _ = fs::remove_dir_all(&dir);

    assert!(missing_out.status.success(), "{:?}", missing_out);
    let missing_stdout = String::from_utf8_lossy(&missing_out.stdout);
    assert!(
        !missing_stdout.contains("0) src/nonexistent.ts"),
        "non-existent literal must not be reported as unused; got:\n{}",
        missing_stdout
    );
    assert!(
        missing_stdout.contains("matched 0 files"),
        "expected 0-match warning; got:\n{}",
        missing_stdout
    );
}

#[cfg(unix)]
#[test]
fn detect_unused_terminates_cleanly_on_symlink_cycle() {
    use std::os::unix::fs::symlink;

    let dir = temp_project_dir("unused_symlink_cycle");
    symlink(dir.join("src"), dir.join("src/nested/loop_back")).unwrap();

    let output = run_dpdm(
        &[
            "src/index.ts",
            "--no-progress",
            "--no-tree",
            "--no-warning",
            "--no-circular",
            "--detect-unused-files-from",
            "src/**/*.ts",
        ],
        &dir,
    );
    let _ = fs::remove_dir_all(&dir);

    assert!(output.status.success(), "{:?}", output);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("src/unused.ts"), "got:\n{}", stdout);
    assert!(stdout.contains("src/nested/deep.ts"), "got:\n{}", stdout);
}

use dpdm::parser::consts::DependencyKind;
use dpdm::parser::fast_scan::{scan_dependencies, ScanOutcome};
use dpdm::parser::swc_parse::parse_file_with_swc;
use dpdm::parser::types::IsModule;
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

static MATRIX_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn bin_path() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_dpdm"))
}

fn temp_dir(prefix: &str) -> PathBuf {
    let id = MATRIX_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "dpdm_matrix_{}_{}_{}",
        prefix,
        std::process::id(),
        id
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn write_file(base: &Path, rel: &str, content: &str) {
    let full = base.join(rel);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(full, content).unwrap();
}

fn run_dpdm(args: &[&str], cwd: &Path) -> Output {
    Command::new(bin_path())
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("failed to execute dpdm binary")
}

fn run_dpdm_json(args: &[&str], cwd: &Path, out_file: &Path) -> (Output, Value) {
    let out_str = out_file.to_string_lossy().to_string();
    let mut full: Vec<&str> = args.to_vec();
    full.push("-o");
    full.push(&out_str);
    let output = run_dpdm(&full, cwd);
    assert!(
        output.status.success(),
        "dpdm failed (status {:?})\nstdout:\n{}\nstderr:\n{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let raw = fs::read_to_string(out_file).expect("output json missing");
    let json: Value = serde_json::from_str(&raw).expect("valid json expected");
    (output, json)
}

/// Differential verifier: ensures `fast_scan` (with its SWC fallback) matches pure SWC 100%
/// across both `transform = false/true` and `skip_dynamic_imports = false/true`.
fn assert_fast_scan_matches_swc(label: &str, filename: &str, src: &str) {
    for transform in [false, true] {
        for skip_dyn in [false, true] {
            let swc_expected: Vec<(String, DependencyKind)> = parse_file_with_swc(
                src,
                filename,
                PathBuf::from(filename),
                transform,
                false,
                skip_dyn,
                &IsModule::Unknown,
            )
            .map(|(deps, _)| deps.into_iter().map(|d| (d.request, d.kind)).collect())
            .unwrap_or_default();

            let actual: Vec<(String, DependencyKind)> =
                match scan_dependencies(src, filename, transform, skip_dyn) {
                    ScanOutcome::Deps(raw) => raw
                        .into_iter()
                        .map(|d| (d.request.into_owned(), d.kind))
                        .collect(),
                    ScanOutcome::FallbackToSwc => swc_expected.clone(),
                };

            assert_eq!(
                actual, swc_expected,
                "fast_scan != SWC for case `{}` (file={}, transform={}, skip_dyn={})",
                label, filename, transform, skip_dyn
            );
        }
    }
}

#[test]
fn differential_fast_scan_matches_swc_on_edge_cases() {
    let cases: &[(&str, &str, &str)] = &[
        (
            "explicit_and_inline_type_imports",
            "a.ts",
            r#"
import './side';
import type { A } from './t1';
import { type B, type C } from './t2';
import { type D, val } from './mixed';
import { ImplicitType } from './implicit';
export type { E } from './et1';
export { type F, g } from './et2';
export type * from './et3';
export * from './reall';
export const out: A | B | C | D | ImplicitType = val;
"#,
        ),
        (
            "import_named_type_value",
            "type_ident.ts",
            r#"
import type from './default-type-val';
import { type } from './named-type-val';
import { type as t } from './aliased-type-val';
export const x = [type, t];
"#,
        ),
        (
            "shadowed_param_and_arrow_and_destructure",
            "shadow.ts",
            r#"
import { A } from './a';
import { B } from './b';
import { C } from './c';
import { D } from './d';
export function f(A: number) { return A; }
export const g = (B: string) => B;
export const h = C => C;
export function k(obj: any) { const { D } = obj; return D; }
"#,
        ),
        (
            "object_keys_vs_shorthand_vs_member",
            "obj.ts",
            r#"
import { KeyOnly } from './key-only';
import { Shorthand } from './shorthand';
import { PropOnly } from './prop-only';
import { BaseVal } from './base-val';
export const o = { KeyOnly: 1, Shorthand, x: BaseVal.PropOnly };
export const y = o.PropOnly;
"#,
        ),
        (
            "jsx_components_and_intrinsic_and_apostrophes",
            "comp.tsx",
            r#"
import { Card } from './card';
import * as Icons from './icons';
import { OnlyType } from './only-type';
import { Unused } from './unused';
export function View(props: OnlyType) {
  return (
    <div data-x="import 'fake'">
      <p>Don't break on / slashes or 'quotes' or import 'nope'</p>
      <Card header={{ title: "It's ok" }}>
        {(() => {
          const inner = { Unused: 1 };
          return <Icons.Check size={inner.Unused} />;
        })()}
      </Card>
    </div>
  );
}
"#,
        ),
        (
            "class_extends_vs_implements_and_fields",
            "cls.ts",
            r#"
import { Base } from './base';
import { Iface } from './iface';
import { FieldType } from './field-type';
import { FieldInit } from './field-init';
export class Sub extends Base implements Iface {
  prop: FieldType = FieldInit;
  method(x: FieldType): Iface { return this; }
}
"#,
        ),
        (
            "class_extends_factory_object_arg_issue_18",
            "heritage_repro.ts",
            r#"
import { make } from './factory';
import { Value } from './b';
export class Result extends make()({ cause: Value }) {}
"#,
        ),
        (
            "class_extends_generics_chained_factory_and_implements",
            "heritage_complex.ts",
            r#"
import { make } from './factory';
import { BoundType } from './bound-type';
import { TypeOnlyA } from './type-a';
import { TypeOnlyB } from './type-b';
import { Value } from './value';
import { Iface } from './iface';
import { IfaceArg } from './iface-arg';
import { FieldType } from './field-type';
export class Result<T extends BoundType>
  extends make<TypeOnlyA, { x: TypeOnlyB }>()({ cause: Value })
  implements Iface<{ y: IfaceArg }>
{
  field?: FieldType;
}
"#,
        ),
        (
            "class_extends_nested_class_and_class_key_and_fn_expr",
            "heritage_misc.ts",
            r#"
import { mixin } from './mixin';
import { InnerType } from './inner-type';
import { OuterType } from './outer-type';
import { RuntimeVal } from './runtime-val';
import { ObjVal } from './obj-val';
export class Outer extends mixin(class Inner { a: InnerType }) {
  b: OuterType;
  run() { return RuntimeVal; }
}
export const cfg = { class: 'btn', nested: { cause: ObjVal } };
"#,
        ),
        (
            "class_extends_unparenthesized_function_expr",
            "heritage_fn.ts",
            r#"
import { Base } from './base';
import { FieldType } from './field-type';
export class Sub extends function () { return Base; }() {
  field: FieldType;
}
"#,
        ),
        (
            "as_satisfies_typeof_and_local_reexport",
            "exprs.ts",
            r#"
import { AsType } from './as-type';
import { SatType } from './sat-type';
import { TypeOfInType } from './typeof-type';
import { TypeOfInVal } from './typeof-val';
import { ReExported } from './re-exported';
import { TypeReExported } from './type-re-exported';
export type T = typeof TypeOfInType;
export const a = (1 as AsType);
export const b = ({} satisfies SatType);
export const c = typeof TypeOfInVal;
export { ReExported };
export type { TypeReExported };
"#,
        ),
        (
            "templates_regexes_division_and_comments",
            "lex.ts",
            r#"
// import './fake1'
/* require('./fake2') */
const a = 10 / 2 / 5;
const r1 = /import ['"]\.\/fake3['"]\/g/gi;
const r2 = /[/'"]import/i;
if (a > 0) /require\('fake4'\)/.test("x");
const t = `outer ${`inner ${require('./real-nested-cjs')}`} ${import('./real-nested-dyn')}`;
export const keep = [a, r1, r2, t];
"#,
        ),
        (
            "dpdm_ignore_all_forms",
            "ignore.ts",
            r#"
// @dpdm-ignore
import './ig1';
/* @dpdm-ignore */
export * from './ig2';
// @dpdm-ignore
const r = require('./ig3');
export async function load() {
  // @dpdm-ignore
  return import('./ig4');
}
import './keep';
export const ok = [r];
"#,
        ),
        (
            "declare_enum_namespace_fallback",
            "ambient.ts",
            r#"
import { EnumVal } from './enum-val';
import { UnusedAmbient } from './unused-ambient';
declare module 'virtual-mod' {
  export const x: UnusedAmbient;
}
export enum MyEnum {
  A = EnumVal,
}
"#,
        ),
        (
            "syntax_error_returns_empty_like_swc",
            "broken.ts",
            r#"
import './a';
const unclosed = "oops
"#,
        ),
        (
            "plain_js_not_transformed_even_with_T",
            "plain.js",
            r#"
import { UnusedInJs } from './unused-js';
const cjs = require('./cjs-dep');
export const x = cjs;
"#,
        ),
    ];

    for &(label, filename, src) in cases {
        assert_fast_scan_matches_swc(label, filename, src);
    }
}

#[test]
fn config_matrix_extensions_js_include_exclude_and_context() {
    let dir = temp_dir("ext_inc_exc");
    write_file(
        &dir,
        "workspace/src/entry.customjs",
        r#"
import './style.css';
import './data.json';
import './kept.mts';
import './ignored_part.customjs';
"#,
    );
    write_file(&dir, "workspace/src/style.css", "body { color: red; }\n");
    write_file(&dir, "workspace/src/data.json", "{\"ok\":true}\n");
    write_file(
        &dir,
        "workspace/src/kept.mts",
        "import './nodenext_sub.mjs';\nexport const k = 1;\n",
    );
    write_file(
        &dir,
        "workspace/src/nodenext_sub.mts",
        "export const sub = 2;\n",
    );
    write_file(
        &dir,
        "workspace/src/ignored_part.customjs",
        "import './never_reached.customjs';\n",
    );
    write_file(
        &dir,
        "workspace/src/never_reached.customjs",
        "export const n = 0;\n",
    );

    let out_file = dir.join("out.json");
    let ws = dir.join("workspace");
    let ws_str = ws.to_string_lossy().to_string();
    let ctx_str = dir.to_string_lossy().to_string();

    let (_, json) = run_dpdm_json(
        &[
            "--cwd",
            &ws_str,
            "--context",
            &ctx_str,
            "--ext",
            "customjs,.mts,.css,.json",
            "--js",
            "customjs,.mts",
            "--include",
            r"workspace[\\/]src[\\/]",
            "--exclude",
            "ignored_part",
            "--no-tree",
            "--no-circular",
            "--no-warning",
            "src/entry.customjs",
        ],
        &dir,
        &out_file,
    );

    let tree = json["tree"].as_object().unwrap();
    // Non-JS `.css` and `.json` files must appear as empty arrays, not parsed
    assert_eq!(tree["workspace/src/style.css"], serde_json::json!([]));
    assert_eq!(tree["workspace/src/data.json"], serde_json::json!([]));
    // Excluded file appears as null and its dependencies are NOT traversed
    assert_eq!(
        tree["workspace/src/ignored_part.customjs"],
        Value::Null
    );
    assert!(tree.get("workspace/src/never_reached.customjs").is_none());
    // NodeNext `.mjs` -> `.mts` fallback works
    assert_eq!(
        tree["workspace/src/kept.mts"][0]["id"],
        "workspace/src/nodenext_sub.mts"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn config_matrix_tsconfig_extends_array_baseurl_jsonc_and_multi_target_paths() {
    let dir = temp_dir("tsconfig_full");
    write_file(
        &dir,
        "tsconfig.base1.json",
        r#"{
  // JSONC comment + trailing comma
  "compilerOptions": {
    "baseUrl": ".",
    "paths": {
      "@multi/*": ["./missing_dir/*", "./real_dir/*",],
    },
  },
}"#,
    );
    write_file(
        &dir,
        "tsconfig.base2.json",
        r#"{
  "compilerOptions": {
    "paths": {
      "@exact": ["./exact/target.ts"]
    }
  }
}"#,
    );
    write_file(
        &dir,
        "tsconfig.json",
        r#"{
  /* multi-extends array (TS 5.0+) */
  "extends": ["./tsconfig.base1.json", "./tsconfig.base2.json"],
  "compilerOptions": {
    "paths": {
      "@local/*": ["./src/*"]
    }
  }
}"#,
    );
    write_file(
        &dir,
        "src/index.ts",
        r#"
import { a } from '@multi/item';
import { b } from '@exact';
import { c } from 'base_mod';
import { d } from '@local/helper.cjs';
export const all = [a, b, c, d];
"#,
    );
    write_file(&dir, "real_dir/item.ts", "export const a = 1;\n");
    write_file(&dir, "exact/target.ts", "export const b = 2;\n");
    write_file(&dir, "base_mod.ts", "export const c = 3;\n");
    write_file(&dir, "src/helper.cts", "export const d = 4;\n");

    let out_file = dir.join("out.json");
    let (_, json) = run_dpdm_json(
        &[
            "src/index.ts",
            "--no-tree",
            "--no-circular",
            "--no-warning",
        ],
        &dir,
        &out_file,
    );

    let deps = json["tree"]["src/index.ts"].as_array().unwrap();
    let ids: Vec<Option<&str>> = deps.iter().map(|d| d["id"].as_str()).collect();
    assert_eq!(
        ids,
        vec![
            Some("real_dir/item.ts"),
            Some("exact/target.ts"),
            Some("base_mod.ts"),
            Some("src/helper.cts"),
        ]
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn config_matrix_static_and_dynamic_config_files_and_unused_files() {
    let dir = temp_dir("configs_and_unused");
    write_file(&dir, "src/index.ts", "import './used';\n");
    write_file(&dir, "src/used.ts", "export const ok = 1;\n");
    write_file(&dir, "src/unused_a.ts", "export const deadA = 1;\n");
    write_file(&dir, "src/nested/unused_b.ts", "export const deadB = 2;\n");

    // 1. Static TS config using `defineConfig` and RegExp literals (parsed in pure Rust!)
    write_file(
        &dir,
        "static.config.ts",
        r#"
import { defineConfig } from 'dpdm-fast';

export default defineConfig({
  files: ['src/index.ts'],
  tree: false,
  circular: false,
  warning: false,
  exclude: /node_modules/,
  detectUnusedFilesFrom: 'src/**/*.ts',
});
"#,
    );
    let out_static = run_dpdm(&["--config", "static.config.ts"], &dir);
    assert!(
        out_static.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out_static.stderr)
    );
    let stdout_static = String::from_utf8_lossy(&out_static.stdout);
    assert!(stdout_static.contains("src/nested/unused_b.ts"), "got:\n{}", stdout_static);
    assert!(stdout_static.contains("src/unused_a.ts"), "got:\n{}", stdout_static);
    assert!(!stdout_static.contains("src/used.ts"), "got:\n{}", stdout_static);

    // 2. Dynamic CJS config using runtime JS computation (must fall back cleanly to Node!)
    write_file(
        &dir,
        "dynamic.config.cjs",
        r#"
const target = ['src', 'index.ts'].join('/');
module.exports = {
  files: [target],
  tree: false,
  circular: false,
  warning: false,
  detectUnusedFilesFrom: 'src/**/*.ts',
};
"#,
    );
    let out_dyn = run_dpdm(&["--config", "dynamic.config.cjs"], &dir);
    assert!(
        out_dyn.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out_dyn.stderr)
    );
    let stdout_dyn = String::from_utf8_lossy(&out_dyn.stdout);
    assert!(stdout_dyn.contains("src/unused_a.ts"), "got:\n{}", stdout_dyn);
    assert!(stdout_dyn.contains("src/nested/unused_b.ts"), "got:\n{}", stdout_dyn);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn config_matrix_transform_plus_symbol_combined_and_skip_dynamic_circular() {
    let dir = temp_dir("transform_symbol_dyn");
    write_file(
        &dir,
        "src/a.ts",
        r#"
import type { OnlyT } from './t';
import { valB } from './b';
export const outA: OnlyT = valB;
export async function lazy() { return import('./c'); }
"#,
    );
    write_file(
        &dir,
        "src/b.ts",
        "export const valB = 42;\n",
    );
    write_file(
        &dir,
        "src/c.ts",
        "import { outA } from './a';\nexport const fromC = outA;\n",
    );
    write_file(
        &dir,
        "src/t.ts",
        "import './a';\nexport type OnlyT = number;\n",
    );

    // -T -S -d circular: `t.ts` stripped (no type-only cycle!), `c.ts` kept in tree, but dynamic cycle a->c->a ignored!
    let out_file = dir.join("out.json");
    let (_, json) = run_dpdm_json(
        &[
            "src/a.ts",
            "-T",
            "-S",
            "-d",
            "circular",
            "--no-tree",
            "--no-warning",
        ],
        &dir,
        &out_file,
    );

    let tree = json["tree"].as_object().unwrap();
    assert!(tree.get("src/t.ts").is_none(), "type-only dep should be stripped");
    assert!(tree.get("src/c.ts").is_some(), "dynamic dep should remain in tree under -d circular");
    assert_eq!(json["circulars"], serde_json::json!([]), "dynamic cycle should be ignored under -d circular");
    assert!(json["symbol"].get("src/a.ts").is_some(), "symbol info must be present");

    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn config_matrix_symlinks_deduplicate_to_canonical_node() {
    use std::os::unix::fs::symlink;
    let dir = temp_dir("symlink_dedup");
    write_file(&dir, "real/shared.ts", "export const s = 1;\n");
    write_file(
        &dir,
        "src/index.ts",
        "import { s as s1 } from '../real/shared';\nimport { s as s2 } from './link_shared';\nexport const out = s1 + s2;\n",
    );
    symlink(dir.join("real/shared.ts"), dir.join("src/link_shared.ts")).unwrap();

    let out_file = dir.join("out.json");
    let (_, json) = run_dpdm_json(
        &["src/index.ts", "--no-tree", "--no-circular", "--no-warning"],
        &dir,
        &out_file,
    );
    let deps = json["tree"]["src/index.ts"].as_array().unwrap();
    assert_eq!(deps[0]["id"], "real/shared.ts");
    assert_eq!(deps[1]["id"], "real/shared.ts");
    assert_eq!(json["tree"].as_object().unwrap().len(), 2);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn progress_bar_upstream_alignment_and_stream_isolation() {
    let dir = temp_dir("progress_upstream");
    write_file(&dir, "src/index.ts", "import './a';\nimport './b';\n");
    write_file(&dir, "src/a.ts", "export const a = 1;\n");
    write_file(&dir, "src/b.ts", "export const b = 2;\n");

    // 1. Standard non-TTY run: stdout stays clean, stderr receives `✔ [3/3] Analyze done!` without cursor/spinner ANSI
    let out = Command::new(bin_path())
        .current_dir(&dir)
        .env_remove("LC_ALL")
        .env_remove("LC_CTYPE")
        .env("LANG", "en_US.UTF-8")
        .env("WT_SESSION", "1")
        .args(["src/index.ts", "--no-tree", "--no-circular", "--no-warning"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !stdout.contains("Analyze done!"),
        "stdout must not be polluted by progress summary: {:?}",
        stdout
    );
    assert!(
        stderr.contains("✔ [3/3] Analyze done!"),
        "expected upstream ora succeed line on stderr, got: {:?}",
        stderr
    );
    assert!(
        !stderr.contains("\x1b[?25l") && !stderr.contains("\x1b[?2026h"),
        "non-TTY stderr must not emit spinner ANSI control sequences: {:?}",
        stderr
    );

    // 2. --no-progress and CI=1: clean completion on stderr, pure stdout
    let out_ci = Command::new(bin_path())
        .current_dir(&dir)
        .env("CI", "true")
        .env_remove("LC_ALL")
        .env("LANG", "en_US.UTF-8")
        .env("WT_SESSION", "1")
        .args([
            "src/index.ts",
            "--no-progress",
            "--no-tree",
            "--no-circular",
            "--no-warning",
        ])
        .output()
        .unwrap();
    assert!(out_ci.status.success());
    let stderr_ci = String::from_utf8_lossy(&out_ci.stderr);
    assert!(stderr_ci.contains("✔ [3/3] Analyze done!"), "got: {:?}", stderr_ci);
    assert!(!stderr_ci.contains("\x1b[?25l"));

    // 3. ASCII fallback under POSIX/C locale / non-Unicode Windows console (`√` instead of `✔`)
    let out_ascii = Command::new(bin_path())
        .current_dir(&dir)
        .env("LC_ALL", "C")
        .env_remove("WT_SESSION")
        .env_remove("TERMINUS_SUBLIME")
        .env_remove("TERM_PROGRAM")
        .env_remove("TERM")
        .env_remove("ConEmuTask")
        .args(["src/index.ts", "--no-tree", "--no-circular", "--no-warning"])
        .output()
        .unwrap();
    assert!(out_ascii.status.success());
    let stderr_ascii = String::from_utf8_lossy(&out_ascii.stderr);
    assert!(
        stderr_ascii.contains("√ [3/3] Analyze done!"),
        "expected ASCII fallback symbol under LC_ALL=C, got: {:?}",
        stderr_ascii
    );

    // 4. Unmatched entry fails with upstream `✖` symbol on stderr and exits non-zero
    let out_miss = Command::new(bin_path())
        .current_dir(&dir)
        .env_remove("LC_ALL")
        .env("LANG", "en_US.UTF-8")
        .env("WT_SESSION", "1")
        .args(["src/does-not-exist.ts"])
        .output()
        .unwrap();
    assert!(!out_miss.status.success());
    let stderr_miss = String::from_utf8_lossy(&out_miss.stderr);
    assert!(
        stderr_miss.contains("✖ No entry files were matched."),
        "expected fail symbol on stderr, got: {:?}",
        stderr_miss
    );

    // 5. Config progress: false + CLI --progress override works without error
    write_file(
        &dir,
        "dpdm.config.json",
        r#"{ "files": ["src/index.ts"], "progress": false, "tree": false, "circular": false, "warning": false }"#,
    );
    let out_cfg = Command::new(bin_path())
        .current_dir(&dir)
        .env_remove("LC_ALL")
        .env("LANG", "en_US.UTF-8")
        .env("WT_SESSION", "1")
        .args(["--progress"])
        .output()
        .unwrap();
    assert!(out_cfg.status.success());
    let stderr_cfg = String::from_utf8_lossy(&out_cfg.stderr);
    assert!(stderr_cfg.contains("✔ [3/3] Analyze done!"), "got: {:?}", stderr_cfg);

    let _ = fs::remove_dir_all(&dir);
}

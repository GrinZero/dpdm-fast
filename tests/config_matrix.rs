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
/// across `transform`, `skip_dynamic_imports`, and `enable_comments` combinations.
fn assert_fast_scan_matches_swc(label: &str, filename: &str, src: &str) {
    for transform in [false, true] {
        for skip_dyn in [false, true] {
            for enable_comments in [false, true] {
                let swc_expected: Vec<(String, DependencyKind)> = parse_file_with_swc(
                    src,
                    filename,
                    PathBuf::from(filename),
                    transform,
                    false,
                    skip_dyn,
                    enable_comments,
                    &IsModule::Unknown,
                )
                .map(|(deps, _)| deps.into_iter().map(|d| (d.request, d.kind)).collect())
                .unwrap_or_default();

                let actual: Vec<(String, DependencyKind)> =
                    match scan_dependencies(src, filename, transform, skip_dyn, enable_comments) {
                        ScanOutcome::Deps(raw) => raw
                            .into_iter()
                            .map(|d| (d.request.into_owned(), d.kind))
                            .collect(),
                        ScanOutcome::FallbackToSwc => swc_expected.clone(),
                    };

                assert_eq!(
                    actual, swc_expected,
                    "fast_scan != SWC for case `{}` (file={}, transform={}, skip_dyn={}, enable_comments={})",
                    label, filename, transform, skip_dyn, enable_comments
                );
            }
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
            "dpdm_ignore_exported_dynamic_imports_and_require",
            "ignore_export_dyn.ts",
            r#"
// @dpdm-ignore
export const load = import('./ignored-direct');
// @dpdm-ignore
export const loadTyped: Promise<unknown> = import('./ignored-typed');
// @dpdm-ignore
export const loadArrow = () => import('./ignored-arrow');
// @dpdm-ignore
export const cjs = require('./ignored-cjs');
// @dpdm-ignore
export default import('./ignored-default');
export const inlineIgnored = /* @dpdm-ignore */ import('./ignored-inline');
export const kept = import('./kept-dyn');
export const keptBlock = () => {
  return import('./kept-block');
};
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
            "typeof_import_type_queries_vs_runtime_dynamic_imports",
            "typeof_import_cases.ts",
            r#"
export interface Options { store?: typeof import('./store').store }
export type A = import('./store').Store;
export type B = typeof import('./store').store;
export const valAnnot: import('./store').Store = {} as unknown as typeof import('./store').store;
export const valSat = {} satisfies import('./store').Store;
export function fn<T = import('./store').Store>(a: import('./store').Store): typeof import('./store').store { return a as never; }
export const genericCall = fn<string, import('./store').Store>({} as never);
export const realTypeofExpr = typeof import('./runtime-typeof');
export const realArrowDynamic = () => import('./runtime-arrow');
export async function realReturnDynamic() { return import('./runtime-return'); }
export async function realAwaitDynamic() { return await import('./runtime-await'); }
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
      "@superseded/*": ["./real_dir/*",],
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
      "@multi/*": ["./missing_dir/*", "./real_dir/*"],
      "@exact": ["./exact/target.ts"],
      "@local/*": ["./src/*"]
    }
  }
}"#,
    );
    write_file(
        &dir,
        "tsconfig.json",
        r#"{
  /* multi-extends array (TS 5.0+): inherits baseUrl from base1, paths from base2 */
  "extends": ["./tsconfig.base1.json", "./tsconfig.base2.json"]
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
import { e } from '@superseded/item';
export const all = [a, b, c, d, e];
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
            None,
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

#[test]
fn issue_29_inherited_configdir_paths_detects_circular_and_ignores_base_sentinel() {
    let dir = temp_dir("issue_29_configdir_repro");
    write_file(
        &dir,
        "base/base.json",
        r#"{"compilerOptions":{"paths":{"@local/*":["${configDir}/src/*"]}}}"#,
    );
    write_file(
        &dir,
        "app/tsconfig.json",
        r#"{"extends":"../base/base.json","include":["src/**/*.ts"]}"#,
    );
    write_file(
        &dir,
        "app/src/a.ts",
        "import { b } from '@local/b'; export const a = b;\n",
    );
    write_file(&dir, "app/src/b.ts", "import './a'; export const b = 1;\n");
    // Sentinel file in base config dir should not match when ${configDir} expands to app/
    write_file(&dir, "base/src/b.ts", "export const b = 'wrong root';\n");

    let out_file = dir.join("out.json");
    let out = run_dpdm(
        &[
            "--tsconfig",
            "app/tsconfig.json",
            "--no-progress",
            "--exit-code",
            "circular:1",
            "-o",
            out_file.to_str().unwrap(),
            "app/src/a.ts",
        ],
        &dir,
    );
    assert_eq!(
        out.status.code(),
        Some(1),
        "expected exit code 1 for circular dependency; stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let json: Value = serde_json::from_str(&fs::read_to_string(&out_file).unwrap()).unwrap();
    let deps_a = json["tree"]["app/src/a.ts"].as_array().unwrap();
    assert_eq!(deps_a.len(), 1);
    assert_eq!(deps_a[0]["id"].as_str(), Some("app/src/b.ts"));
    assert_ne!(deps_a[0]["id"].as_str(), Some("base/src/b.ts"));
    let circulars = json["circulars"].as_array().unwrap();
    assert_eq!(circulars.len(), 1);
    assert_eq!(
        circulars[0],
        serde_json::json!(["app/src/a.ts", "app/src/b.ts"])
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn configdir_multilevel_extends_fallbacks_baseurl_and_rootdirs_detect_cycles() {
    let dir = temp_dir("configdir_multilevel_cli");

    write_file(
        &dir,
        "grand/base.json",
        r#"{
  "compilerOptions": {
    "baseUrl": "${configDir}/wrong_base",
    "paths": {
      "@local/*": ["${configDir}/src/*"],
      "@fallback/*": ["${configDir}/gen/*", "${configDir}/src/*"],
      "@backslash/*": ["${configDir}\\src\\*"]
    },
    "rootDirs": ["${configDir}/src", "${configDir}/virtual"]
  }
}"#,
    );
    write_file(
        &dir,
        "mid/a.json",
        r#"{
  "extends": "../grand/base.json",
  "compilerOptions": {
    "baseUrl": "${configDir}/src"
  }
}"#,
    );
    write_file(
        &dir,
        "app/tsconfig.json",
        r#"{ "extends": "../mid/a.json" }"#,
    );

    write_file(&dir, "grand/src/b.ts", "export const wrong = 1;\n");
    write_file(&dir, "mid/src/b.ts", "export const wrong = 2;\n");

    write_file(
        &dir,
        "app/src/a.ts",
        r#"
import { p } from '@local/b';
import { f } from '@fallback/fb';
import { bs } from '@backslash/bs';
import { bu } from 'bare_from_baseurl';
import { v } from './virt';
export const all = [p, f, bs, bu, v];
"#,
    );
    write_file(&dir, "app/src/b.ts", "import './a'; export const p = 1;\n");
    write_file(&dir, "app/src/fb.ts", "export const f = 2;\n");
    write_file(&dir, "app/src/bs.ts", "export const bs = 3;\n");
    write_file(
        &dir,
        "app/src/bare_from_baseurl.ts",
        "export const bu = 4;\n",
    );
    write_file(
        &dir,
        "app/virtual/virt.ts",
        "import './a'; export const v = 5;\n",
    );

    let out_file = dir.join("out.json");
    let out = run_dpdm(
        &[
            "--tsconfig",
            "app/tsconfig.json",
            "--no-progress",
            "--exit-code",
            "circular:1",
            "-o",
            out_file.to_str().unwrap(),
            "app/src/a.ts",
        ],
        &dir,
    );
    assert_eq!(out.status.code(), Some(1));

    let json: Value = serde_json::from_str(&fs::read_to_string(&out_file).unwrap()).unwrap();
    let deps = json["tree"]["app/src/a.ts"].as_array().unwrap();
    let ids: Vec<Option<&str>> = deps.iter().map(|d| d["id"].as_str()).collect();
    assert_eq!(
        ids,
        vec![
            Some("app/src/b.ts"),
            Some("app/src/fb.ts"),
            Some("app/src/bs.ts"),
            Some("app/src/bare_from_baseurl.ts"),
            Some("app/virtual/virt.ts"),
        ]
    );
    assert_eq!(json["circulars"].as_array().unwrap().len(), 2);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn tsconfig_paths_whole_table_replacement_and_null_reset_match_ts() {
    let dir = temp_dir("paths_replace_null_cli");

    write_file(
        &dir,
        "base/a.json",
        r#"{
  "compilerOptions": {
    "baseUrl": "${configDir}",
    "paths": {
      "@local/*": ["./src/*"]
    }
  }
}"#,
    );
    write_file(
        &dir,
        "base/b.json",
        r#"{
  "compilerOptions": {
    "paths": {
      "@other/*": ["${configDir}/src/*"]
    }
  }
}"#,
    );
    write_file(
        &dir,
        "app/src/a.ts",
        "import { b } from '@local/b'; export const a = b;\n",
    );
    write_file(&dir, "app/src/b.ts", "import './a'; export const b = 1;\n");
    write_file(&dir, "base/src/b.ts", "export const b = 'base';\n");

    // 1. Child declares `paths: {}` -> clears inherited `@local/*`, no cycle, exits 0
    write_file(
        &dir,
        "app/tsconfig.empty.json",
        r#"{ "extends": "../base/a.json", "compilerOptions": { "paths": {} } }"#,
    );
    let out_empty_json = dir.join("empty.json");
    let out_empty = run_dpdm(
        &[
            "--tsconfig",
            "app/tsconfig.empty.json",
            "--no-progress",
            "--exit-code",
            "circular:1",
            "-o",
            out_empty_json.to_str().unwrap(),
            "app/src/a.ts",
        ],
        &dir,
    );
    assert_eq!(out_empty.status.code(), Some(0));
    let json_empty: Value =
        serde_json::from_str(&fs::read_to_string(&out_empty_json).unwrap()).unwrap();
    assert_eq!(json_empty["tree"]["app/src/a.ts"][0]["id"], Value::Null);
    assert_eq!(json_empty["circulars"], serde_json::json!([]));

    // 2. Later entry in `extends` array replaces `paths` table wholesale -> `@local/*` unresolved
    write_file(
        &dir,
        "app/tsconfig.arr.json",
        r#"{ "extends": ["../base/a.json", "../base/b.json"] }"#,
    );
    let out_arr_json = dir.join("arr.json");
    let out_arr = run_dpdm(
        &[
            "--tsconfig",
            "app/tsconfig.arr.json",
            "--no-progress",
            "--exit-code",
            "circular:1",
            "-o",
            out_arr_json.to_str().unwrap(),
            "app/src/a.ts",
        ],
        &dir,
    );
    assert_eq!(out_arr.status.code(), Some(0));
    let json_arr: Value =
        serde_json::from_str(&fs::read_to_string(&out_arr_json).unwrap()).unwrap();
    assert_eq!(json_arr["tree"]["app/src/a.ts"][0]["id"], Value::Null);

    // 3. Child resets inherited `baseUrl` with `null` -> inherited relative `./src/*` resolves to base/src/b.ts (no cycle)
    write_file(
        &dir,
        "app/tsconfig.null_bu.json",
        r#"{ "extends": "../base/a.json", "compilerOptions": { "baseUrl": null } }"#,
    );
    let out_null_json = dir.join("null_bu.json");
    let out_null = run_dpdm(
        &[
            "--tsconfig",
            "app/tsconfig.null_bu.json",
            "--no-progress",
            "--exit-code",
            "circular:1",
            "-o",
            out_null_json.to_str().unwrap(),
            "app/src/a.ts",
        ],
        &dir,
    );
    assert_eq!(out_null.status.code(), Some(0));
    let json_null: Value =
        serde_json::from_str(&fs::read_to_string(&out_null_json).unwrap()).unwrap();
    assert_eq!(
        json_null["tree"]["app/src/a.ts"][0]["id"].as_str(),
        Some("base/src/b.ts")
    );
    assert_eq!(json_null["circulars"], serde_json::json!([]));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn wildcard_paths_skip_relative_imports_and_use_best_pattern_only() {
    let dir = temp_dir("wildcard_relative_and_best_pattern");

    write_file(
        &dir,
        "base/base.json",
        r#"{
  "compilerOptions": {
    "paths": {
      "*": ["${configDir}/gen/*"],
      "@local/miss": ["${configDir}/missing/file"],
      "@local/*": ["${configDir}/src/*"],
      "@eq/*x": ["${configDir}/first/*"],
      "@eq/*xx": ["${configDir}/second/*"]
    }
  }
}"#,
    );
    write_file(
        &dir,
        "app/tsconfig.json",
        r#"{ "extends": "../base/base.json" }"#,
    );
    write_file(
        &dir,
        "app/src/a.ts",
        r#"
import { b } from './b';
import { m } from '@local/miss';
import { eq } from '@eq/item_xx';
export const all = [b, m, eq];
"#,
    );
    write_file(&dir, "app/src/b.ts", "import './a'; export const b = 1;\n");
    write_file(&dir, "app/src/miss.ts", "export const m = 'wrong';\n");
    write_file(&dir, "app/gen/b.ts", "export const b = 'acyclic';\n");
    write_file(&dir, "app/first/item_x.ts", "export const eq = 1;\n");
    write_file(&dir, "app/second/item_.ts", "export const eq = 2;\n");

    let out_file = dir.join("out.json");
    let out = run_dpdm(
        &[
            "--tsconfig",
            "app/tsconfig.json",
            "--no-progress",
            "--exit-code",
            "circular:1",
            "-o",
            out_file.to_str().unwrap(),
            "app/src/a.ts",
        ],
        &dir,
    );
    assert_eq!(out.status.code(), Some(1));

    let json: Value = serde_json::from_str(&fs::read_to_string(&out_file).unwrap()).unwrap();
    let deps = json["tree"]["app/src/a.ts"].as_array().unwrap();
    let ids: Vec<Option<&str>> = deps.iter().map(|d| d["id"].as_str()).collect();
    assert_eq!(
        ids,
        vec![Some("app/src/b.ts"), None, Some("app/first/item_x.ts")]
    );
    assert_eq!(
        json["circulars"],
        serde_json::json!([["app/src/a.ts", "app/src/b.ts"]])
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn same_dir_solution_reference_rootdirs_does_not_shadow_app_paths() {
    let dir = temp_dir("solution_rootdirs_ref_cli");

    write_file(
        &dir,
        "app/tsconfig.json",
        r#"{
  "files": [],
  "references": [{ "path": "./tsconfig.app.json" }],
  "compilerOptions": {
    "rootDirs": ["src", "gen"]
  }
}"#,
    );
    write_file(
        &dir,
        "app/tsconfig.app.json",
        r#"{
  "compilerOptions": {
    "baseUrl": "./src",
    "paths": {
      "@local/*": ["*"]
    }
  }
}"#,
    );
    write_file(
        &dir,
        "app/src/a.ts",
        "import { b } from '@local/b'; export const a = b;\n",
    );
    write_file(&dir, "app/src/b.ts", "import './a'; export const b = 1;\n");
    write_file(&dir, "app/gen/placeholder.ts", "export const g = 1;\n");

    let out_file = dir.join("out.json");
    let out = run_dpdm(
        &[
            "--tsconfig",
            "app/tsconfig.json",
            "--no-progress",
            "--exit-code",
            "circular:1",
            "-o",
            out_file.to_str().unwrap(),
            "app/src/a.ts",
        ],
        &dir,
    );
    assert_eq!(out.status.code(), Some(1));

    let json: Value = serde_json::from_str(&fs::read_to_string(&out_file).unwrap()).unwrap();
    assert_eq!(
        json["tree"]["app/src/a.ts"][0]["id"].as_str(),
        Some("app/src/b.ts")
    );
    assert_eq!(
        json["circulars"],
        serde_json::json!([["app/src/a.ts", "app/src/b.ts"]])
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn package_extends_supports_tsconfig_field_and_strict_exports_cli() {
    let dir = temp_dir("pkg_extends_cli");

    write_file(
        &dir,
        "node_modules/@org/cfg/package.json",
        r#"{ "name": "@org/cfg", "tsconfig": "./config.json" }"#,
    );
    write_file(
        &dir,
        "node_modules/@org/cfg/config.json",
        r#"{"compilerOptions":{"paths":{"@local/*":["${configDir}/src/*"]}}}"#,
    );
    write_file(
        &dir,
        "node_modules/@org/cfg/tsconfig.json",
        r#"{"compilerOptions":{"paths":{"@local/*":["${configDir}/gen/*"]}}}"#,
    );

    write_file(
        &dir,
        "node_modules/@org/exp/package.json",
        r#"{
  "name": "@org/exp",
  "exports": {
    "./base": { "import": "./wrong.json", "tsconfig": "./wrong.json", "default": "./config.json" },
    "./req-first": { "require": "./config.json", "node": "./wrong.json" },
    "./node-first": { "node": "./config.json", "require": "./wrong.json" }
  }
}"#,
    );
    write_file(
        &dir,
        "node_modules/@org/exp/config.json",
        r#"{"compilerOptions":{"paths":{"@local/*":["${configDir}/src/*"]}}}"#,
    );
    write_file(
        &dir,
        "node_modules/@org/exp/wrong.json",
        r#"{"compilerOptions":{"paths":{"@local/*":["${configDir}/gen/*"]}}}"#,
    );
    write_file(
        &dir,
        "node_modules/@org/exp/secret.json",
        r#"{"compilerOptions":{"paths":{"@local/*":["${configDir}/src/*"]}}}"#,
    );

    write_file(
        &dir,
        "app/src/a.ts",
        "import { b } from '@local/b'; export const a = b;\n",
    );
    write_file(&dir, "app/src/b.ts", "import './a'; export const b = 1;\n");
    write_file(&dir, "app/gen/b.ts", "export const b = 'wrong';\n");

    // 1. Bare `@org/cfg` follows `package.json#tsconfig` over decoy `tsconfig.json`
    write_file(
        &dir,
        "app/tsconfig.cfg.json",
        r#"{ "extends": "@org/cfg" }"#,
    );
    let out1 = run_dpdm(
        &[
            "--tsconfig",
            "app/tsconfig.cfg.json",
            "--no-progress",
            "--exit-code",
            "circular:1",
            "app/src/a.ts",
        ],
        &dir,
    );
    assert_eq!(out1.status.code(), Some(1));

    // 2. Conditional exports ignore inactive conditions and follow JSON key declaration order
    for (file, spec) in [
        ("app/tsconfig.exp.json", "@org/exp/base"),
        ("app/tsconfig.req_first.json", "@org/exp/req-first"),
        ("app/tsconfig.node_first.json", "@org/exp/node-first"),
    ] {
        write_file(&dir, file, &format!(r#"{{ "extends": "{}" }}"#, spec));
        let out_file = dir.join(format!("{}.out.json", spec.replace('/', "_")));
        let out = run_dpdm(
            &[
                "--tsconfig",
                file,
                "--no-progress",
                "--exit-code",
                "circular:1",
                "-o",
                out_file.to_str().unwrap(),
                "app/src/a.ts",
            ],
            &dir,
        );
        assert_eq!(out.status.code(), Some(1), "expected cycle for {}", spec);
        let json: Value = serde_json::from_str(&fs::read_to_string(&out_file).unwrap()).unwrap();
        assert_eq!(
            json["tree"]["app/src/a.ts"][0]["id"].as_str(),
            Some("app/src/b.ts"),
            "wrong target for {}",
            spec
        );
    }

    // 3. Unexported `@org/exp/secret` does not bypass `exports`
    write_file(
        &dir,
        "app/tsconfig.secret.json",
        r#"{ "extends": "@org/exp/secret" }"#,
    );
    let out3 = run_dpdm(
        &[
            "--tsconfig",
            "app/tsconfig.secret.json",
            "--no-progress",
            "--exit-code",
            "circular:1",
            "app/src/a.ts",
        ],
        &dir,
    );
    assert_eq!(out3.status.code(), Some(0));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn empty_baseurl_and_bare_drive_prefix_do_not_break_or_panic() {
    let dir = temp_dir("empty_baseurl_and_bare_drive");
    write_file(
        &dir,
        "app/src/a.ts",
        "import { b } from '@local/b'; export const a = b;\n",
    );
    write_file(&dir, "app/src/b.ts", "import './a'; export const b = 1;\n");

    // 1. Empty baseUrl resolves against app/ and detects the cycle
    write_file(
        &dir,
        "app/tsconfig.empty_bu.json",
        r#"{"compilerOptions":{"baseUrl":"","paths":{"@local/*":["./src/*"]}}}"#,
    );
    let out_empty_json = dir.join("empty_bu.json");
    let out_empty = run_dpdm(
        &[
            "--tsconfig",
            "app/tsconfig.empty_bu.json",
            "--no-progress",
            "--exit-code",
            "circular:1",
            "-o",
            out_empty_json.to_str().unwrap(),
            "app/src/a.ts",
        ],
        &dir,
    );
    assert_eq!(out_empty.status.code(), Some(1));
    let json_empty: Value =
        serde_json::from_str(&fs::read_to_string(&out_empty_json).unwrap()).unwrap();
    assert_eq!(
        json_empty["tree"]["app/src/a.ts"][0]["id"].as_str(),
        Some("app/src/b.ts")
    );

    // 2. Bare Windows drive prefix `C:` does not panic during config parsing
    write_file(
        &dir,
        "app/tsconfig.drive.json",
        r#"{"compilerOptions":{"baseUrl":"C:"}}"#,
    );
    let out_drive = run_dpdm(
        &[
            "--tsconfig",
            "app/tsconfig.drive.json",
            "--no-progress",
            "app/src/a.ts",
        ],
        &dir,
    );
    assert!(
        out_drive.status.success(),
        "bare drive baseUrl should not panic; stderr:\n{}",
        String::from_utf8_lossy(&out_drive.stderr)
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn same_dir_referenced_projects_isolate_rootdirs_groups_on_duplicate_filenames() {
    let dir = temp_dir("isolated_sibling_rootdirs");

    write_file(
        &dir,
        "tsconfig.json",
        r#"{
  "files": [],
  "references": [
    { "path": "./tsconfig.app.json" },
    { "path": "./tsconfig.test.json" }
  ]
}"#,
    );
    write_file(
        &dir,
        "tsconfig.app.json",
        r#"{ "compilerOptions": { "rootDirs": ["src", "gen-app"] } }"#,
    );
    write_file(
        &dir,
        "tsconfig.test.json",
        r#"{ "compilerOptions": { "rootDirs": ["tests", "gen-test"] } }"#,
    );
    write_file(
        &dir,
        "src/a.ts",
        "import { f } from './fixture'; export const a = f;\n",
    );
    write_file(
        &dir,
        "tests/a.ts",
        "import { f } from './fixture'; export const t = f;\n",
    );
    write_file(
        &dir,
        "gen-app/fixture.ts",
        "export const f = 'app';\n",
    );
    write_file(
        &dir,
        "gen-test/fixture.ts",
        "import './a'; export const f = 'test';\n",
    );

    let out_file = dir.join("out.json");
    let out = run_dpdm(
        &[
            "--tsconfig",
            "tsconfig.json",
            "--no-progress",
            "--exit-code",
            "circular:1",
            "-o",
            out_file.to_str().unwrap(),
            "src/a.ts",
            "tests/a.ts",
        ],
        &dir,
    );
    assert_eq!(out.status.code(), Some(1));

    let json: Value = serde_json::from_str(&fs::read_to_string(&out_file).unwrap()).unwrap();
    assert_eq!(
        json["tree"]["src/a.ts"][0]["id"].as_str(),
        Some("gen-app/fixture.ts")
    );
    assert_eq!(
        json["tree"]["tests/a.ts"][0]["id"].as_str(),
        Some("gen-test/fixture.ts")
    );
    assert_eq!(
        json["circulars"],
        serde_json::json!([["tests/a.ts", "gen-test/fixture.ts"]])
    );

    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn symlinked_leaf_tsconfig_detects_cycle_in_entry_dir_cli() {
    use std::os::unix::fs::symlink;

    let dir = temp_dir("symlink_leaf_tsconfig_cli");
    write_file(
        &dir,
        "configs/shared.json",
        r#"{"compilerOptions":{"paths":{"@local/*":["${configDir}/src/*"]}}}"#,
    );
    write_file(
        &dir,
        "configs/src/b.ts",
        "export const b = 'wrong target dir';\n",
    );
    write_file(
        &dir,
        "app/src/a.ts",
        "import { b } from '@local/b'; export const a = b;\n",
    );
    write_file(&dir, "app/src/b.ts", "import './a'; export const b = 1;\n");
    symlink("../configs/shared.json", dir.join("app/tsconfig.json")).unwrap();

    let out_file = dir.join("out.json");
    let out = run_dpdm(
        &[
            "--tsconfig",
            "app/tsconfig.json",
            "--no-progress",
            "--exit-code",
            "circular:1",
            "-o",
            out_file.to_str().unwrap(),
            "app/src/a.ts",
        ],
        &dir,
    );
    assert_eq!(out.status.code(), Some(1));
    let json: Value = serde_json::from_str(&fs::read_to_string(&out_file).unwrap()).unwrap();
    assert_eq!(
        json["tree"]["app/src/a.ts"][0]["id"].as_str(),
        Some("app/src/b.ts")
    );
    assert_eq!(
        json["circulars"],
        serde_json::json!([["app/src/a.ts", "app/src/b.ts"]])
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rootdirs_trailing_sep_boundary_and_configdir_template_normalization_cli() {
    let dir = temp_dir("rootdirs_sep_and_template_norm_cli");

    write_file(
        &dir,
        "base/base.json",
        r#"{
  "compilerOptions": {
    "rootDirs": ["${configDir}/src", "${configDir}/gen"],
    "paths": {
      "@norm/*": ["${configDir}/src/*/../b"],
      "@trail": ["${configDir}/src/b/"]
    }
  }
}"#,
    );
    write_file(
        &dir,
        "app/tsconfig.json",
        r#"{ "extends": "../base/base.json" }"#,
    );
    write_file(
        &dir,
        "app/src/a.ts",
        r#"
import r1 from '../src';
import r2 from '.';
import r3 from './';
import { b as b1 } from '@norm/sub/dir';
import { b as b2 } from '@trail';
export const all = [r1, r2, r3, b1, b2];
"#,
    );
    write_file(&dir, "app/src/b.ts", "export const b = 1;\n");
    write_file(&dir, "app/gen/index.ts", "export default 42;\n");

    let out_file = dir.join("out.json");
    let (_, json) = run_dpdm_json(
        &[
            "--tsconfig",
            "app/tsconfig.json",
            "--no-tree",
            "--no-circular",
            "--no-warning",
            "app/src/a.ts",
        ],
        &dir,
        &out_file,
    );

    let deps = json["tree"]["app/src/a.ts"].as_array().unwrap();
    let ids: Vec<Option<&str>> = deps.iter().map(|d| d["id"].as_str()).collect();
    assert_eq!(
        ids,
        vec![
            None,
            None,
            Some("app/gen/index.ts"),
            Some("app/src/b.ts"),
            Some("app/src/b.ts"),
        ]
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn non_configdir_parent_baseurl_and_paths_match_ts_semantics() {
    let dir = temp_dir("non_configdir_cli_regression");

    write_file(
        &dir,
        "base/base.json",
        r#"{
  "compilerOptions": {
    "baseUrl": ".",
    "paths": {
      "@shared/*": ["shared/*"]
    }
  }
}"#,
    );
    write_file(&dir, "base/shared/s.ts", "export const s = 1;\n");
    write_file(&dir, "base/from_bu.ts", "export const bu = 2;\n");
    write_file(&dir, "app/src/b.ts", "export const b = 3;\n");
    write_file(
        &dir,
        "app/src/a.ts",
        r#"
import { s } from '@shared/s';
import { bu } from 'from_bu';
import { b } from '@local/b';
export const all = [s, bu, b];
"#,
    );

    // 1. Child omits `paths` -> inherits parent's relative `@shared/*` and `baseUrl: "."` against `base/`
    write_file(
        &dir,
        "app/tsconfig.inherit.json",
        r#"{ "extends": "../base/base.json" }"#,
    );
    let out_inherit = dir.join("inherit.json");
    let (_, json_inherit) = run_dpdm_json(
        &[
            "--tsconfig",
            "app/tsconfig.inherit.json",
            "--no-tree",
            "--no-circular",
            "--no-warning",
            "app/src/a.ts",
        ],
        &dir,
        &out_inherit,
    );
    let ids_inherit: Vec<Option<&str>> = json_inherit["tree"]["app/src/a.ts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["id"].as_str())
        .collect();
    assert_eq!(
        ids_inherit,
        vec![Some("base/shared/s.ts"), Some("base/from_bu.ts"), None]
    );

    // 2. Child declares `paths` -> replaces parent's `paths` while keeping inherited `baseUrl`
    write_file(
        &dir,
        "app/tsconfig.override.json",
        r#"{
  "extends": "../base/base.json",
  "compilerOptions": {
    "paths": {
      "@local/*": ["${configDir}/src/*"]
    }
  }
}"#,
    );
    let out_override = dir.join("override.json");
    let (_, json_override) = run_dpdm_json(
        &[
            "--tsconfig",
            "app/tsconfig.override.json",
            "--no-tree",
            "--no-circular",
            "--no-warning",
            "app/src/a.ts",
        ],
        &dir,
        &out_override,
    );
    let ids_override: Vec<Option<&str>> = json_override["tree"]["app/src/a.ts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["id"].as_str())
        .collect();
    assert_eq!(
        ids_override,
        vec![None, Some("base/from_bu.ts"), Some("app/src/b.ts")]
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn shared_source_root_referenced_projects_resolve_rootdirs_by_include_and_files_cli() {
    // Case A: Two referenced projects share `src` in `rootDirs`, distinguished by `include`
    let dir = temp_dir("shared_rootdirs_include_cli");
    write_file(
        &dir,
        "tsconfig.json",
        r#"{
  "files": [],
  "references": [
    { "path": "./tsconfig.app.json" },
    { "path": "./tsconfig.test.json" }
  ]
}"#,
    );
    write_file(
        &dir,
        "tsconfig.app.json",
        r#"{
  "include": ["src/app"],
  "compilerOptions": { "rootDirs": ["src", "gen-app"] }
}"#,
    );
    write_file(
        &dir,
        "tsconfig.test.json",
        r#"{
  "include": ["src/tests"],
  "compilerOptions": { "rootDirs": ["src", "gen-test"] }
}"#,
    );
    write_file(
        &dir,
        "src/app/a.ts",
        "import { f } from './fixture'; export const a = f;\n",
    );
    write_file(
        &dir,
        "src/tests/a.ts",
        "import { f } from './fixture'; export const t = f;\n",
    );
    write_file(
        &dir,
        "gen-app/app/fixture.ts",
        "export const f = 'app';\n",
    );
    // Decoy file in gen-app/tests/ must NOT shadow gen-test/tests/fixture.ts for src/tests/a.ts
    write_file(
        &dir,
        "gen-app/tests/fixture.ts",
        "export const f = 'wrong-app-gen';\n",
    );
    write_file(
        &dir,
        "gen-test/tests/fixture.ts",
        "import './a'; export const f = 'test';\n",
    );

    let out_file = dir.join("out.json");
    let out = run_dpdm(
        &[
            "--tsconfig",
            "tsconfig.json",
            "--no-progress",
            "--exit-code",
            "circular:1",
            "-o",
            out_file.to_str().unwrap(),
            "src/app/a.ts",
            "src/tests/a.ts",
        ],
        &dir,
    );
    assert_eq!(out.status.code(), Some(1));
    let json: Value = serde_json::from_str(&fs::read_to_string(&out_file).unwrap()).unwrap();
    assert_eq!(
        json["tree"]["src/app/a.ts"][0]["id"].as_str(),
        Some("gen-app/app/fixture.ts")
    );
    assert_eq!(
        json["tree"]["src/tests/a.ts"][0]["id"].as_str(),
        Some("gen-test/tests/fixture.ts")
    );
    assert_eq!(
        json["circulars"],
        serde_json::json!([["src/tests/a.ts", "gen-test/tests/fixture.ts"]])
    );
    let _ = fs::remove_dir_all(&dir);

    // Case B: Two referenced projects share `src` AND files live in the SAME directory, distinguished by `files`
    let dir_same = temp_dir("shared_rootdirs_same_dir_files_cli");
    write_file(
        &dir_same,
        "tsconfig.json",
        r#"{
  "files": [],
  "references": [
    { "path": "./tsconfig.app.json" },
    { "path": "./tsconfig.test.json" }
  ]
}"#,
    );
    write_file(
        &dir_same,
        "tsconfig.app.json",
        r#"{
  "files": ["src/app.ts"],
  "compilerOptions": { "rootDirs": ["src", "gen-app"] }
}"#,
    );
    write_file(
        &dir_same,
        "tsconfig.test.json",
        r#"{
  "files": ["src/test.ts"],
  "compilerOptions": { "rootDirs": ["src", "gen-test"] }
}"#,
    );
    write_file(
        &dir_same,
        "src/app.ts",
        "import { f } from './fixture'; export const a = f;\n",
    );
    write_file(
        &dir_same,
        "src/test.ts",
        "import { f } from './fixture'; export const t = f;\n",
    );
    write_file(
        &dir_same,
        "gen-app/fixture.ts",
        "export const f = 'app';\n",
    );
    write_file(
        &dir_same,
        "gen-test/fixture.ts",
        "import './test'; export const f = 'test';\n",
    );

    let out_same = dir_same.join("out.json");
    let out_b = run_dpdm(
        &[
            "--tsconfig",
            "tsconfig.json",
            "--no-progress",
            "--exit-code",
            "circular:1",
            "-o",
            out_same.to_str().unwrap(),
            "src/app.ts",
            "src/test.ts",
        ],
        &dir_same,
    );
    assert_eq!(out_b.status.code(), Some(1));
    let json_b: Value = serde_json::from_str(&fs::read_to_string(&out_same).unwrap()).unwrap();
    assert_eq!(
        json_b["tree"]["src/app.ts"][0]["id"].as_str(),
        Some("gen-app/fixture.ts")
    );
    assert_eq!(
        json_b["tree"]["src/test.ts"][0]["id"].as_str(),
        Some("gen-test/fixture.ts")
    );
    assert_eq!(
        json_b["circulars"],
        serde_json::json!([["src/test.ts", "gen-test/fixture.ts"]])
    );
    let _ = fs::remove_dir_all(&dir_same);

    // Case C: Wildcard directory `exclude: ["**/tests"]` on app project must not steal
    // `src/tests/a.ts` from a sibling test project using default scope + `rootDirs: ["src", "gen-test"]`.
    let dir_excl = temp_dir("shared_rootdirs_wildcard_exclude_cli");
    write_file(
        &dir_excl,
        "tsconfig.json",
        r#"{
  "files": [],
  "references": [
    { "path": "./tsconfig.test.json" },
    { "path": "./tsconfig.app.json" }
  ]
}"#,
    );
    write_file(
        &dir_excl,
        "tsconfig.test.json",
        r#"{
  "compilerOptions": { "rootDirs": ["src", "gen-test"] }
}"#,
    );
    write_file(
        &dir_excl,
        "tsconfig.app.json",
        r#"{
  "include": ["src"],
  "exclude": ["**/tests"],
  "compilerOptions": { "rootDirs": ["src", "gen-app"] }
}"#,
    );
    write_file(
        &dir_excl,
        "src/app/a.ts",
        "import { f } from './fixture'; export const a = f;\n",
    );
    write_file(
        &dir_excl,
        "src/tests/a.ts",
        "import { f } from './fixture'; export const t = f;\n",
    );
    write_file(
        &dir_excl,
        "gen-app/app/fixture.ts",
        "export const f = 'app';\n",
    );
    // Decoy file under gen-app/tests/ must NOT be chosen for src/tests/a.ts
    write_file(
        &dir_excl,
        "gen-app/tests/fixture.ts",
        "export const f = 'wrong-app-gen';\n",
    );
    write_file(
        &dir_excl,
        "gen-test/tests/fixture.ts",
        "import './a'; export const f = 'test';\n",
    );

    let out_excl = dir_excl.join("out.json");
    let out_c = run_dpdm(
        &[
            "--tsconfig",
            "tsconfig.json",
            "--no-progress",
            "--exit-code",
            "circular:1",
            "-o",
            out_excl.to_str().unwrap(),
            "src/app/a.ts",
            "src/tests/a.ts",
        ],
        &dir_excl,
    );
    assert_eq!(out_c.status.code(), Some(1));
    let json_c: Value = serde_json::from_str(&fs::read_to_string(&out_excl).unwrap()).unwrap();
    assert_eq!(
        json_c["tree"]["src/app/a.ts"][0]["id"].as_str(),
        Some("gen-app/app/fixture.ts")
    );
    assert_eq!(
        json_c["tree"]["src/tests/a.ts"][0]["id"].as_str(),
        Some("gen-test/tests/fixture.ts")
    );
    assert_eq!(
        json_c["circulars"],
        serde_json::json!([["src/tests/a.ts", "gen-test/tests/fixture.ts"]])
    );
    let _ = fs::remove_dir_all(&dir_excl);

    // Case D: Implicit `include: ["**/tests"]` does NOT enter dot-prefixed `.fixtures` dirs
    // (matching TypeScript's `filesMatcher`), so `src/tests/.fixtures/a.ts` resolves exclusively
    // via the sibling project with `include: ["src/tests/.fixtures/**/*.ts"]` even when a decoy
    // exists under `gen-app/tests/.fixtures/fixture.ts`.
    let dir_hidden = temp_dir("shared_rootdirs_hidden_dot_dir_cli");
    write_file(
        &dir_hidden,
        "tsconfig.json",
        r#"{
  "files": [],
  "references": [
    { "path": "./tsconfig.app.json" },
    { "path": "./tsconfig.fixtures.json" }
  ]
}"#,
    );
    write_file(
        &dir_hidden,
        "tsconfig.app.json",
        r#"{
  "include": ["**/tests"],
  "compilerOptions": { "rootDirs": ["src", "gen-app"] }
}"#,
    );
    write_file(
        &dir_hidden,
        "tsconfig.fixtures.json",
        r#"{
  "include": ["src/tests/.fixtures/**/*.ts"],
  "compilerOptions": { "rootDirs": ["src", "gen-fixtures"] }
}"#,
    );
    write_file(
        &dir_hidden,
        "src/tests/normal.ts",
        "import { f } from './fixture'; export const n = f;\n",
    );
    write_file(
        &dir_hidden,
        "gen-app/tests/fixture.ts",
        "export const f = 'app-normal';\n",
    );
    write_file(
        &dir_hidden,
        "src/tests/.fixtures/a.ts",
        "import { f } from './fixture'; export const a = f;\n",
    );
    // Decoy file under gen-app/tests/.fixtures/ must NOT shadow gen-fixtures/tests/.fixtures/fixture.ts
    write_file(
        &dir_hidden,
        "gen-app/tests/.fixtures/fixture.ts",
        "export const f = 'wrong-app-hidden';\n",
    );
    write_file(
        &dir_hidden,
        "gen-fixtures/tests/.fixtures/fixture.ts",
        "import './a'; export const f = 'fixtures-hidden';\n",
    );

    let out_hidden = dir_hidden.join("out.json");
    let out_d = run_dpdm(
        &[
            "--tsconfig",
            "tsconfig.json",
            "--no-progress",
            "--exit-code",
            "circular:1",
            "-o",
            out_hidden.to_str().unwrap(),
            "src/tests/normal.ts",
            "src/tests/.fixtures/a.ts",
        ],
        &dir_hidden,
    );
    assert_eq!(out_d.status.code(), Some(1));
    let json_d: Value = serde_json::from_str(&fs::read_to_string(&out_hidden).unwrap()).unwrap();
    assert_eq!(
        json_d["tree"]["src/tests/normal.ts"][0]["id"].as_str(),
        Some("gen-app/tests/fixture.ts")
    );
    assert_eq!(
        json_d["tree"]["src/tests/.fixtures/a.ts"][0]["id"].as_str(),
        Some("gen-fixtures/tests/.fixtures/fixture.ts")
    );
    assert_eq!(
        json_d["circulars"],
        serde_json::json!([["src/tests/.fixtures/a.ts", "gen-fixtures/tests/.fixtures/fixture.ts"]])
    );
    let _ = fs::remove_dir_all(&dir_hidden);
}

#[cfg(unix)]
#[test]
fn package_extends_symlink_and_absolute_dotdot_tsconfig_cli() {
    use std::os::unix::fs::symlink;

    // 1. Package extends hitting symlinked config resolves relative `./base.json` from real target dir
    let dir = temp_dir("pkg_extends_symlink_cli");
    write_file(
        &dir,
        "shared/base.json",
        r#"{ "compilerOptions": { "paths": { "@local/*": ["${configDir}/src/*"] } } }"#,
    );
    write_file(&dir, "shared/preset.json", r#"{ "extends": "./base.json" }"#);
    write_file(
        &dir,
        "app/node_modules/cfg/package.json",
        r#"{ "name": "cfg", "exports": { ".": "./preset.json" } }"#,
    );
    symlink(
        dir.join("shared/preset.json"),
        dir.join("app/node_modules/cfg/preset.json"),
    )
    .unwrap();
    write_file(&dir, "app/tsconfig.json", r#"{ "extends": "cfg" }"#);
    write_file(
        &dir,
        "app/src/a.ts",
        "import { b } from '@local/b'; export const a = b;\n",
    );
    write_file(&dir, "app/src/b.ts", "import './a'; export const b = 1;\n");

    let out_file = dir.join("out.json");
    let out = run_dpdm(
        &[
            "--tsconfig",
            "app/tsconfig.json",
            "--no-progress",
            "--exit-code",
            "circular:1",
            "-o",
            out_file.to_str().unwrap(),
            "app/src/a.ts",
        ],
        &dir,
    );
    assert_eq!(out.status.code(), Some(1));
    let json: Value = serde_json::from_str(&fs::read_to_string(&out_file).unwrap()).unwrap();
    assert_eq!(
        json["tree"]["app/src/a.ts"][0]["id"].as_str(),
        Some("app/src/b.ts")
    );
    assert_eq!(
        json["circulars"],
        serde_json::json!([["app/src/a.ts", "app/src/b.ts"]])
    );
    let _ = fs::remove_dir_all(&dir);

    // 2. Absolute and relative `--tsconfig` through symlink + `..` loads OS-resolved parent config
    let dir2 = temp_dir("abs_dotdot_symlink_tsconfig_cli");
    write_file(
        &dir2,
        "releases/r1/tsconfig.json",
        r#"{ "compilerOptions": { "paths": { "@r1/*": ["./app/src/*"] } } }"#,
    );
    write_file(
        &dir2,
        "workspace/tsconfig.json",
        r#"{ "compilerOptions": { "paths": { "@ws/*": ["./src/*"] } } }"#,
    );
    write_file(
        &dir2,
        "releases/r1/app/src/a.ts",
        "import { b } from '@r1/b'; export const a = b;\n",
    );
    write_file(&dir2, "releases/r1/app/src/b.ts", "export const b = 1;\n");
    symlink(
        dir2.join("releases/r1/app"),
        dir2.join("workspace/current"),
    )
    .unwrap();

    let raw_abs = format!(
        "{}/workspace/current/../tsconfig.json",
        dir2.to_string_lossy()
    );
    let out_abs = dir2.join("out_abs.json");
    let (_, json_abs) = run_dpdm_json(
        &[
            "--tsconfig",
            &raw_abs,
            "--no-tree",
            "--no-circular",
            "--no-warning",
            "releases/r1/app/src/a.ts",
        ],
        &dir2,
        &out_abs,
    );
    assert_eq!(
        json_abs["tree"]["releases/r1/app/src/a.ts"][0]["id"].as_str(),
        Some("releases/r1/app/src/b.ts")
    );

    // Also works when `workspace/tsconfig.json` does NOT exist and `--tsconfig` is relative
    fs::remove_file(dir2.join("workspace/tsconfig.json")).unwrap();
    let out_rel = dir2.join("out_rel.json");
    let (_, json_rel) = run_dpdm_json(
        &[
            "--tsconfig",
            "current/../tsconfig.json",
            "--no-tree",
            "--no-circular",
            "--no-warning",
            "../releases/r1/app/src/a.ts",
        ],
        &dir2.join("workspace"),
        &out_rel,
    );
    assert_eq!(
        json_rel["tree"]["../releases/r1/app/src/a.ts"][0]["id"].as_str(),
        Some("../releases/r1/app/src/b.ts")
    );

    let _ = fs::remove_dir_all(&dir2);
}

#[test]
fn package_exports_types_version_selects_preset_from_project_typescript_cli() {
    let dir = temp_dir("types_version_cli");
    write_file(
        &dir,
        "node_modules/cfg/package.json",
        r#"{
  "name": "cfg",
  "exports": {
    ".": {
      "types@>=5.9.2": "./modern.json",
      "default": "./legacy.json"
    }
  }
}"#,
    );
    write_file(
        &dir,
        "node_modules/cfg/modern.json",
        r#"{ "compilerOptions": { "paths": { "@preset/*": ["${configDir}/src/modern/*"] } } }"#,
    );
    write_file(
        &dir,
        "node_modules/cfg/legacy.json",
        r#"{ "compilerOptions": { "paths": { "@preset/*": ["${configDir}/src/legacy/*"] } } }"#,
    );

    for (app_name, ts_ver, expected) in [
        ("app-modern", "5.9.3", "app-modern/src/modern/b.ts"),
        ("app-legacy", "5.8.0", "app-legacy/src/legacy/b.ts"),
    ] {
        write_file(
            &dir,
            &format!("{}/node_modules/typescript/package.json", app_name),
            &format!(r#"{{ "name": "typescript", "version": "{}" }}"#, ts_ver),
        );
        write_file(
            &dir,
            &format!("{}/tsconfig.json", app_name),
            r#"{ "extends": "cfg" }"#,
        );
        write_file(
            &dir,
            &format!("{}/src/a.ts", app_name),
            "import { b } from '@preset/b'; export const a = b;\n",
        );
        write_file(
            &dir,
            &format!("{}/src/modern/b.ts", app_name),
            "export const b = 'modern';\n",
        );
        write_file(
            &dir,
            &format!("{}/src/legacy/b.ts", app_name),
            "export const b = 'legacy';\n",
        );

        let out_file = dir.join(format!("{}.json", app_name));
        let (_, json) = run_dpdm_json(
            &[
                "--tsconfig",
                &format!("{}/tsconfig.json", app_name),
                "--no-tree",
                "--no-circular",
                "--no-warning",
                &format!("{}/src/a.ts", app_name),
            ],
            &dir,
            &out_file,
        );
        assert_eq!(
            json["tree"][format!("{}/src/a.ts", app_name)][0]["id"].as_str(),
            Some(expected),
            "unexpected preset for {} (TS {})",
            app_name,
            ts_ver
        );
    }

    let _ = fs::remove_dir_all(&dir);
}

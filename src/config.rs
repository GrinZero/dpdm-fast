use crate::utils::json::strip_jsonc_comments;
use crate::utils::path::join_paths;
use serde::Deserialize;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const CONFIG_NAMES: &[&str] = &[
    "dpdm.config.ts",
    "dpdm.config.mts",
    "dpdm.config.cts",
    "dpdm.config.mjs",
    "dpdm.config.cjs",
    "dpdm.config.js",
    "dpdm.config.json",
];

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum StringOrVec {
    One(String),
    Many(Vec<String>),
}

impl StringOrVec {
    pub fn into_vec(self) -> Vec<String> {
        match self {
            StringOrVec::One(s) => vec![s],
            StringOrVec::Many(v) => v,
        }
    }

    pub fn into_comma_vec(self) -> Vec<String> {
        match self {
            StringOrVec::One(s) => s
                .split(',')
                .filter(|item| !item.is_empty())
                .map(String::from)
                .collect(),
            StringOrVec::Many(v) => v.into_iter().filter(|item| !item.is_empty()).collect(),
        }
    }
}

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Config {
    pub files: Option<StringOrVec>,
    pub cwd: Option<String>,
    pub context: Option<String>,
    pub extensions: Option<StringOrVec>,
    pub js: Option<StringOrVec>,
    pub include: Option<String>,
    pub exclude: Option<String>,
    pub output: Option<String>,
    pub tree: Option<bool>,
    pub circular: Option<bool>,
    pub warning: Option<bool>,
    pub tsconfig: Option<String>,
    pub transform: Option<bool>,
    pub symbol: Option<bool>,
    pub exit_code: Option<String>,
    pub progress: Option<bool>,
    pub detect_unused_files_from: Option<String>,
    pub skip_dynamic_imports: Option<String>,
    pub skip_imports: Option<StringOrVec>,
    pub group_by_package: Option<bool>,
    pub ignore_miss_warning: Option<StringOrVec>,
    pub ignore_miss_warnings: Option<StringOrVec>,
    pub ignore_skip_warning: Option<StringOrVec>,
    pub ignore_skip_warnings: Option<StringOrVec>,
}

pub fn find_config_file(cwd: &Path) -> Option<PathBuf> {
    for name in CONFIG_NAMES {
        let candidate = cwd.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

pub fn load_config(cwd: &Path, config_path: Option<&str>) -> Result<Config, String> {
    let filename = match config_path {
        Some(p) => {
            let resolved = if Path::new(p).is_absolute() {
                PathBuf::from(p)
            } else {
                join_paths(&[cwd, Path::new(p)])
            };
            if !resolved.is_file() {
                return Err(format!("specified config \"{}\" is not a file", p));
            }
            resolved
        }
        None => match find_config_file(cwd) {
            Some(found) => found,
            None => return Ok(Config::default()),
        },
    };

    let ext = filename
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();

    if ext == "json" {
        let raw = fs::read_to_string(&filename)
            .map_err(|e| format!("Failed to read config {}: {}", filename.display(), e))?;
        let cleaned = strip_jsonc_comments(&raw, true);
        let value: serde_json::Value = serde_json::from_str(&cleaned)
            .map_err(|e| format!("Failed to parse JSON config {}: {}", filename.display(), e))?;
        if !value.is_object() {
            return Err("dpdm config should export an object".to_string());
        }
        return serde_json::from_value(value)
            .map_err(|e| format!("Invalid config {}: {}", filename.display(), e));
    }

    load_js_or_ts_config_via_node(&filename)
}

fn load_js_or_ts_config_via_node(filename: &Path) -> Result<Config, String> {
    let loader_script = r#"
const fs = require('fs');
const path = require('path');
const { createRequire, registerHooks } = require('module');
const { pathToFileURL } = require('url');

function unwrap(value) {
  const cfg = value && typeof value === 'object' && 'default' in value && value.default ? value.default : value;
  if (!cfg || typeof cfg !== 'object' || Array.isArray(cfg)) {
    throw new TypeError('dpdm config should export an object');
  }
  return cfg;
}

function serializeConfig(cfg) {
  const out = {};
  for (const [k, v] of Object.entries(cfg)) {
    if (v instanceof RegExp) {
      out[k] = v.source;
    } else if (Array.isArray(v)) {
      out[k] = v.map((item) => (item instanceof RegExp ? item.source : item));
    } else {
      out[k] = v;
    }
  }
  return out;
}

async function run() {
  const file = process.argv[1];
  const ext = path.extname(file).toLowerCase();

  // Provide virtual defineConfig for 'dpdm' / 'dpdm-fast' if not installed locally
  const stubDefineConfig = { defineConfig: (c) => c };
  const makeRequire = (target) => {
    const baseReq = createRequire(target);
    return (id) => {
      try {
        return baseReq(id);
      } catch (err) {
        if (id === 'dpdm' || id === 'dpdm-fast') {
          return stubDefineConfig;
        }
        throw err;
      }
    };
  };

  let loaded;
  if (ext === '.ts' || ext === '.mts' || ext === '.cts') {
    let ts = null;
    try {
      ts = require('typescript');
    } catch {
      try {
        ts = createRequire(file)('typescript');
      } catch {}
    }
    if (ts) {
      const source = fs.readFileSync(file, 'utf8');
      const output = ts.transpileModule(source, {
        compilerOptions: {
          esModuleInterop: true,
          module: ts.ModuleKind.CommonJS,
          target: ts.ScriptTarget.ES2020,
        },
        fileName: file,
      }).outputText;
      const mod = { exports: {} };
      const fn = new Function('exports', 'require', 'module', '__filename', '__dirname', output);
      fn(mod.exports, makeRequire(file), mod, file, path.dirname(file));
      loaded = mod.exports;
    } else {
      loaded = await import(pathToFileURL(file).href);
    }
  } else {
    loaded = await import(pathToFileURL(file).href);
  }

  const config = serializeConfig(unwrap(loaded));
  process.stdout.write(JSON.stringify(config));
}

run().catch((err) => {
  process.stderr.write((err && err.stack) || String(err));
  process.exit(1);
});
"#;

    let output = Command::new("node")
        .arg("-e")
        .arg(loader_script)
        .arg(filename)
        .output()
        .map_err(|e| format!("Failed to invoke node to load config {}: {}", filename.display(), e))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "Failed to load config {}: {}",
            filename.display(),
            stderr.trim()
        ));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    serde_json::from_str::<Config>(&stdout).map_err(|e| {
        format!(
            "Failed to deserialize config {}: {} (raw: {})",
            filename.display(),
            e,
            stdout
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_and_loads_ts_config_fixture() {
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/config");
        assert_eq!(
            find_config_file(&fixture),
            Some(fixture.join("dpdm.config.ts"))
        );
        let cfg = load_config(&fixture, None).expect("should load dpdm.config.ts");
        assert_eq!(
            cfg.files.map(|f| f.into_vec()),
            Some(vec!["src/index.ts".to_string()])
        );
        assert_eq!(cfg.tree, Some(false));
        assert_eq!(cfg.circular, Some(true));
        assert_eq!(cfg.warning, Some(false));
        assert_eq!(
            cfg.ignore_miss_warning.map(|v| v.into_vec()),
            Some(vec!["^vscode$".to_string()])
        );
    }
}

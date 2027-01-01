use crate::utils::json::strip_jsonc_comments;
use crate::utils::path::join_paths;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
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

#[derive(Debug, Clone, Deserialize, Serialize)]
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

#[derive(Debug, Default, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Config {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub files: Option<StringOrVec>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extensions: Option<StringOrVec>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub js: Option<StringOrVec>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub include: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exclude: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tree: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub circular: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tsconfig: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transform: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub symbol: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub progress: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detect_unused_files_from: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skip_dynamic_imports: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enable_comments: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skip_imports: Option<StringOrVec>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group_by_package: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ignore_miss_warning: Option<StringOrVec>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ignore_miss_warnings: Option<StringOrVec>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ignore_skip_warning: Option<StringOrVec>,
    #[serde(skip_serializing_if = "Option::is_none")]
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

    // Fast path: parse static JS/TS config literals directly in Rust (<0.05ms, zero Node spawn!).
    // Any dynamic JS expressions automatically fall back to Node.
    if let Ok(raw) = fs::read_to_string(&filename) {
        if let Some(cfg) = try_parse_static_js_ts_config(&raw) {
            return Ok(cfg);
        }
    }

    load_js_or_ts_config_via_node(&filename)
}

/// Pure-Rust zero-subprocess parser for static JS/TS config files:
/// supports `export default { ... }`, `export default defineConfig({ ... })`,
/// `module.exports = { ... }`, `module.exports = defineConfig({ ... })`,
/// optional leading `import` statements, TS `as ...` / `satisfies ...`,
/// single/double/backtick strings, booleans, regex literals `/pat/flags`, arrays, comments, and trailing commas.
/// Returns `None` if anything dynamic is present so the caller falls back to Node.
fn try_parse_static_js_ts_config(src: &str) -> Option<Config> {
    let mut p = StaticCfgParser {
        bytes: src.as_bytes(),
        pos: 0,
    };
    if p.bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        p.pos = 3;
    }

    // Skip leading `import ... from ...;` or `const { defineConfig } = require(...);`
    loop {
        p.skip_ws_comments()?;
        if p.pos >= p.bytes.len() {
            return None;
        }
        if p.consume_kw(b"import") {
            p.skip_until_stmt_end()?;
            continue;
        }
        if p.peek_kw(b"export") {
            p.pos += 6;
            p.skip_ws_comments()?;
            if !p.consume_kw(b"default") {
                return None;
            }
            break;
        }
        if p.peek_kw(b"module") {
            p.pos += 6;
            p.skip_ws_comments()?;
            if !p.consume_byte(b'.') {
                return None;
            }
            p.skip_ws_comments()?;
            if !p.consume_kw(b"exports") {
                return None;
            }
            p.skip_ws_comments()?;
            if !p.consume_byte(b'=') {
                return None;
            }
            break;
        }
        if p.peek_kw(b"const") || p.peek_kw(b"let") || p.peek_kw(b"var") {
            // Only allow `const { defineConfig } = require('dpdm' | 'dpdm-fast');`
            let saved = p.pos;
            p.skip_until_stmt_end()?;
            let stmt = &p.bytes[saved..p.pos];
            if stmt.windows(12).any(|w| w == b"defineConfig")
                && stmt.windows(7).any(|w| w == b"require")
            {
                continue;
            }
            return None;
        }
        return None;
    }

    p.skip_ws_comments()?;
    let mut wrapped_parens = false;
    if p.consume_kw(b"defineConfig") {
        p.skip_ws_comments()?;
        if !p.consume_byte(b'(') {
            return None;
        }
        wrapped_parens = true;
        p.skip_ws_comments()?;
    }

    let val = p.parse_object()?;

    if wrapped_parens {
        p.skip_ws_comments()?;
        if !p.consume_byte(b')') {
            return None;
        }
    }

    // Allow optional trailing `as const` / `as Config` / `satisfies Config` and `;`
    p.skip_ws_comments()?;
    if p.consume_kw(b"as") || p.consume_kw(b"satisfies") {
        p.skip_ws_comments()?;
        while p.pos < p.bytes.len()
            && (p.bytes[p.pos].is_ascii_alphanumeric()
                || matches!(p.bytes[p.pos], b'_' | b'$' | b'.' | b'<' | b'>'))
        {
            p.pos += 1;
        }
    }
    p.skip_ws_comments()?;
    let _ = p.consume_byte(b';');
    p.skip_ws_comments()?;
    if p.pos != p.bytes.len() {
        return None;
    }

    serde_json::from_value::<Config>(val).ok()
}

struct StaticCfgParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> StaticCfgParser<'a> {
    fn skip_ws_comments(&mut self) -> Option<()> {
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b.is_ascii_whitespace() {
                self.pos += 1;
            } else if b == b'/' && self.pos + 1 < self.bytes.len() && self.bytes[self.pos + 1] == b'/'
            {
                self.pos += 2;
                while self.pos < self.bytes.len() && self.bytes[self.pos] != b'\n' {
                    self.pos += 1;
                }
            } else if b == b'/' && self.pos + 1 < self.bytes.len() && self.bytes[self.pos + 1] == b'*'
            {
                self.pos += 2;
                let mut closed = false;
                while self.pos + 1 < self.bytes.len() {
                    if self.bytes[self.pos] == b'*' && self.bytes[self.pos + 1] == b'/' {
                        self.pos += 2;
                        closed = true;
                        break;
                    }
                    self.pos += 1;
                }
                if !closed {
                    return None;
                }
            } else {
                break;
            }
        }
        Some(())
    }

    fn peek_kw(&self, kw: &[u8]) -> bool {
        self.bytes[self.pos..].starts_with(kw)
            && (self.pos + kw.len() == self.bytes.len()
                || !(self.bytes[self.pos + kw.len()].is_ascii_alphanumeric()
                    || self.bytes[self.pos + kw.len()] == b'_'
                    || self.bytes[self.pos + kw.len()] == b'$'))
    }

    fn consume_kw(&mut self, kw: &[u8]) -> bool {
        if self.peek_kw(kw) {
            self.pos += kw.len();
            true
        } else {
            false
        }
    }

    fn consume_byte(&mut self, ch: u8) -> bool {
        if self.pos < self.bytes.len() && self.bytes[self.pos] == ch {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn skip_until_stmt_end(&mut self) -> Option<()> {
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b == b'\'' || b == b'"' {
                let _ = self.parse_string()?;
            } else if b == b';' {
                self.pos += 1;
                return Some(());
            } else if b == b'\n' {
                self.pos += 1;
                return Some(());
            } else {
                self.pos += 1;
            }
        }
        Some(())
    }

    fn parse_object(&mut self) -> Option<Value> {
        self.skip_ws_comments()?;
        if !self.consume_byte(b'{') {
            return None;
        }
        let mut map = Map::new();
        loop {
            self.skip_ws_comments()?;
            if self.consume_byte(b'}') {
                return Some(Value::Object(map));
            }
            let key = if self.pos < self.bytes.len()
                && (self.bytes[self.pos] == b'\'' || self.bytes[self.pos] == b'"')
            {
                self.parse_string()?
            } else {
                self.parse_ident()?
            };
            self.skip_ws_comments()?;
            if !self.consume_byte(b':') {
                return None;
            }
            self.skip_ws_comments()?;
            if self.consume_kw(b"undefined") {
                // Omit undefined fields
            } else {
                let val = self.parse_value()?;
                map.insert(key, val);
            }
            self.skip_ws_comments()?;
            if self.consume_byte(b',') {
                continue;
            }
            if self.consume_byte(b'}') {
                return Some(Value::Object(map));
            }
            return None;
        }
    }

    fn parse_value(&mut self) -> Option<Value> {
        self.skip_ws_comments()?;
        if self.pos >= self.bytes.len() {
            return None;
        }
        let b = self.bytes[self.pos];
        match b {
            b'\'' | b'"' => Some(Value::String(self.parse_string()?)),
            b'`' => Some(Value::String(self.parse_static_template()?)),
            b'/' => Some(Value::String(self.parse_regex_source()?)),
            b'[' => self.parse_array(),
            b'{' => self.parse_object(),
            _ if self.consume_kw(b"true") => Some(Value::Bool(true)),
            _ if self.consume_kw(b"false") => Some(Value::Bool(false)),
            _ if self.consume_kw(b"null") => Some(Value::Null),
            _ => None,
        }
    }

    fn parse_array(&mut self) -> Option<Value> {
        if !self.consume_byte(b'[') {
            return None;
        }
        let mut arr = Vec::new();
        loop {
            self.skip_ws_comments()?;
            if self.consume_byte(b']') {
                return Some(Value::Array(arr));
            }
            arr.push(self.parse_value()?);
            self.skip_ws_comments()?;
            if self.consume_byte(b',') {
                continue;
            }
            if self.consume_byte(b']') {
                return Some(Value::Array(arr));
            }
            return None;
        }
    }

    fn parse_ident(&mut self) -> Option<String> {
        if self.pos >= self.bytes.len() {
            return None;
        }
        let b = self.bytes[self.pos];
        if !(b.is_ascii_alphabetic() || b == b'_' || b == b'$') {
            return None;
        }
        let start = self.pos;
        self.pos += 1;
        while self.pos < self.bytes.len()
            && (self.bytes[self.pos].is_ascii_alphanumeric()
                || self.bytes[self.pos] == b'_'
                || self.bytes[self.pos] == b'$')
        {
            self.pos += 1;
        }
        std::str::from_utf8(&self.bytes[start..self.pos])
            .ok()
            .map(String::from)
    }

    fn parse_string(&mut self) -> Option<String> {
        let quote = *self.bytes.get(self.pos)?;
        if quote != b'\'' && quote != b'"' {
            return None;
        }
        self.pos += 1;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b == quote {
                self.pos += 1;
                return Some(out);
            }
            if b == b'\n' || b == b'\r' {
                return None;
            }
            if b == b'\\' {
                self.pos += 1;
                let esc = *self.bytes.get(self.pos)?;
                self.pos += 1;
                match esc {
                    b'\\' => out.push('\\'),
                    b'\'' => out.push('\''),
                    b'"' => out.push('"'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'/' => out.push('/'),
                    _ => return None, // Complex escape -> let Node handle it
                }
            } else if b < 0x80 {
                out.push(b as char);
                self.pos += 1;
            } else {
                let s = std::str::from_utf8(&self.bytes[self.pos..]).ok()?;
                let ch = s.chars().next()?;
                out.push(ch);
                self.pos += ch.len_utf8();
            }
        }
        None
    }

    fn parse_static_template(&mut self) -> Option<String> {
        if !self.consume_byte(b'`') {
            return None;
        }
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b == b'`' {
                self.pos += 1;
                return Some(out);
            }
            if b == b'$' && self.bytes.get(self.pos + 1) == Some(&b'{') {
                return None; // Dynamic interpolation -> Node fallback
            }
            if b == b'\\' {
                self.pos += 1;
                let esc = *self.bytes.get(self.pos)?;
                self.pos += 1;
                match esc {
                    b'\\' => out.push('\\'),
                    b'`' => out.push('`'),
                    b'$' => out.push('$'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    _ => return None,
                }
            } else if b < 0x80 {
                out.push(b as char);
                self.pos += 1;
            } else {
                let s = std::str::from_utf8(&self.bytes[self.pos..]).ok()?;
                let ch = s.chars().next()?;
                out.push(ch);
                self.pos += ch.len_utf8();
            }
        }
        None
    }

    fn parse_regex_source(&mut self) -> Option<String> {
        if !self.consume_byte(b'/') {
            return None;
        }
        let start = self.pos;
        let mut in_class = false;
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            match b {
                b'\\' => {
                    if self.pos + 1 >= self.bytes.len() {
                        return None;
                    }
                    self.pos += 2;
                }
                b'[' => {
                    in_class = true;
                    self.pos += 1;
                }
                b']' => {
                    in_class = false;
                    self.pos += 1;
                }
                b'/' if !in_class => {
                    let source = std::str::from_utf8(&self.bytes[start..self.pos])
                        .ok()?
                        .to_string();
                    self.pos += 1;
                    while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_alphabetic()
                    {
                        self.pos += 1;
                    }
                    return Some(source);
                }
                b'\n' | b'\r' => return None,
                _ => self.pos += 1,
            }
        }
        None
    }
}

fn load_js_or_ts_config_via_node(filename: &Path) -> Result<Config, String> {
    let loader_script = r#"
const fs = require('fs');
const path = require('path');
const { createRequire } = require('module');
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
    try {
      loaded = await import(pathToFileURL(file).href);
    } catch {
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
        throw new Error('Unable to load TypeScript config without native TS support or typescript package');
      }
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
        .map_err(|e| {
            format!(
                "Failed to invoke node to load config {}: {}",
                filename.display(),
                e
            )
        })?;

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

    #[test]
    fn parses_static_define_config_and_regex_in_rust() {
        let src = r#"
import { defineConfig } from 'dpdm-fast';

export default defineConfig({
  files: ['src/index.ts'],
  exclude: /node_modules/,
  transform: true,
  warning: false,
  ignoreMissWarning: [/^vscode$/, '^virtual:'],
});
"#;
        let cfg = try_parse_static_js_ts_config(src).expect("should parse statically");
        assert_eq!(cfg.exclude.as_deref(), Some("node_modules"));
        assert_eq!(cfg.transform, Some(true));
        assert_eq!(cfg.warning, Some(false));
        assert_eq!(
            cfg.ignore_miss_warning.map(|v| v.into_vec()),
            Some(vec!["^vscode$".to_string(), "^virtual:".to_string()])
        );
    }
}

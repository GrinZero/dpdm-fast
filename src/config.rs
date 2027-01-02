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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum SkipDynamicImports {
    Tree,
    Circular,
}

#[derive(Debug, Default, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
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
    pub skip_dynamic_imports: Option<SkipDynamicImports>,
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

fn deserialize_config_value(mut value: Value, filename: &Path) -> Result<Config, String> {
    let Some(map) = value.as_object_mut() else {
        return Err("dpdm config should export an object".to_string());
    };
    map.remove("$schema");
    serde_json::from_value(value)
        .map_err(|e| format!("Invalid config {}: {}", filename.display(), e))
}

fn format_js_regex(source: &str, flags: &str) -> Result<String, String> {
    let mut has_i = false;
    let mut has_m = false;
    let mut has_s = false;
    let mut has_u = false;
    let mut unsupported = Vec::new();

    for ch in flags.chars() {
        match ch {
            'i' => {
                if has_i {
                    return Err(format!(
                        "Invalid regexp /{}/{}: duplicate flag 'i'",
                        source, flags
                    ));
                }
                has_i = true;
            }
            'm' => {
                if has_m {
                    return Err(format!(
                        "Invalid regexp /{}/{}: duplicate flag 'm'",
                        source, flags
                    ));
                }
                has_m = true;
            }
            's' => {
                if has_s {
                    return Err(format!(
                        "Invalid regexp /{}/{}: duplicate flag 's'",
                        source, flags
                    ));
                }
                has_s = true;
            }
            'u' => {
                if has_u {
                    return Err(format!(
                        "Invalid regexp /{}/{}: duplicate flag 'u'",
                        source, flags
                    ));
                }
                has_u = true;
            }
            other => unsupported.push(other),
        }
    }

    if !unsupported.is_empty() {
        let bad: String = unsupported.into_iter().collect();
        return Err(format!(
            "Unsupported regexp flag(s) \"{}\" in /{}/{}: only flags i, m, s, u are supported",
            bad, source, flags
        ));
    }

    let mut inline = String::new();
    if has_i {
        inline.push('i');
    }
    if has_m {
        inline.push('m');
    }
    if has_s {
        inline.push('s');
    }

    if inline.is_empty() {
        Ok(source.to_string())
    } else {
        Ok(format!("(?{}){}", inline, source))
    }
}

#[derive(Debug)]
enum StaticParseOutcome {
    Parsed(Config),
    Invalid(String),
    Fallback,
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
        return deserialize_config_value(value, &filename);
    }

    // Fast path: parse static JS/TS config literals directly in Rust (<0.05ms, zero Node spawn!).
    // Definite config validation errors fail fast without spawning Node;
    // dynamic JS expressions automatically fall back to Node.
    if let Ok(raw) = fs::read_to_string(&filename) {
        match try_parse_static_js_ts_config(&raw, &filename) {
            StaticParseOutcome::Parsed(cfg) => return Ok(cfg),
            StaticParseOutcome::Invalid(err) => return Err(err),
            StaticParseOutcome::Fallback => {}
        }
    }

    load_js_or_ts_config_via_node(&filename)
}

/// Pure-Rust zero-subprocess parser for static JS/TS config files:
/// supports `export default { ... }`, `export default defineConfig({ ... })`,
/// `module.exports = { ... }`, `module.exports = defineConfig({ ... })`,
/// optional leading `import` statements, TS `as ...` / `satisfies ...`,
/// single/double/backtick strings, booleans, regex literals `/pat/flags`, arrays, comments, and trailing commas.
/// Returns `StaticParseOutcome::Fallback` if anything dynamic is present so the caller falls back to Node,
/// or `StaticParseOutcome::Invalid` on definite config errors (unknown fields, invalid enums, unsupported regex flags).
fn try_parse_static_js_ts_config(src: &str, filename: &Path) -> StaticParseOutcome {
    let mut p = StaticCfgParser {
        bytes: src.as_bytes(),
        pos: 0,
    };
    if p.bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        p.pos = 3;
    }

    // Skip leading `import ... from ...;` or `const { defineConfig } = require(...);`
    loop {
        if p.skip_ws_comments().is_none() {
            return StaticParseOutcome::Fallback;
        }
        if p.pos >= p.bytes.len() {
            return StaticParseOutcome::Fallback;
        }
        if p.consume_kw(b"import") {
            if p.skip_until_stmt_end().is_none() {
                return StaticParseOutcome::Fallback;
            }
            continue;
        }
        if p.peek_kw(b"export") {
            p.pos += 6;
            if p.skip_ws_comments().is_none() || !p.consume_kw(b"default") {
                return StaticParseOutcome::Fallback;
            }
            break;
        }
        if p.peek_kw(b"module") {
            p.pos += 6;
            if p.skip_ws_comments().is_none()
                || !p.consume_byte(b'.')
                || p.skip_ws_comments().is_none()
                || !p.consume_kw(b"exports")
                || p.skip_ws_comments().is_none()
                || !p.consume_byte(b'=')
            {
                return StaticParseOutcome::Fallback;
            }
            break;
        }
        if p.peek_kw(b"const") || p.peek_kw(b"let") || p.peek_kw(b"var") {
            // Only allow `const { defineConfig } = require('dpdm' | 'dpdm-fast');`
            let saved = p.pos;
            if p.skip_until_stmt_end().is_none() {
                return StaticParseOutcome::Fallback;
            }
            let stmt = &p.bytes[saved..p.pos];
            if stmt.windows(12).any(|w| w == b"defineConfig")
                && stmt.windows(7).any(|w| w == b"require")
            {
                continue;
            }
            return StaticParseOutcome::Fallback;
        }
        return StaticParseOutcome::Fallback;
    }

    if p.skip_ws_comments().is_none() {
        return StaticParseOutcome::Fallback;
    }
    let mut wrapped_parens = false;
    if p.consume_kw(b"defineConfig") {
        if p.skip_ws_comments().is_none() || !p.consume_byte(b'(') {
            return StaticParseOutcome::Fallback;
        }
        wrapped_parens = true;
        if p.skip_ws_comments().is_none() {
            return StaticParseOutcome::Fallback;
        }
    }

    let val = match p.parse_object() {
        Ok(Some(v)) => v,
        Ok(None) => return StaticParseOutcome::Fallback,
        Err(err) => {
            return StaticParseOutcome::Invalid(format!(
                "Invalid config {}: {}",
                filename.display(),
                err
            ))
        }
    };

    if wrapped_parens {
        if p.skip_ws_comments().is_none() || !p.consume_byte(b')') {
            return StaticParseOutcome::Fallback;
        }
    }

    // Allow optional trailing `as const` / `as Config` / `satisfies Config` and `;`
    if p.skip_ws_comments().is_none() {
        return StaticParseOutcome::Fallback;
    }
    if p.consume_kw(b"as") || p.consume_kw(b"satisfies") {
        if p.skip_ws_comments().is_none() {
            return StaticParseOutcome::Fallback;
        }
        while p.pos < p.bytes.len()
            && (p.bytes[p.pos].is_ascii_alphanumeric()
                || matches!(p.bytes[p.pos], b'_' | b'$' | b'.' | b'<' | b'>'))
        {
            p.pos += 1;
        }
    }
    if p.skip_ws_comments().is_none() {
        return StaticParseOutcome::Fallback;
    }
    let _ = p.consume_byte(b';');
    if p.skip_ws_comments().is_none() || p.pos != p.bytes.len() {
        return StaticParseOutcome::Fallback;
    }

    match deserialize_config_value(val, filename) {
        Ok(cfg) => StaticParseOutcome::Parsed(cfg),
        Err(err) => StaticParseOutcome::Invalid(err),
    }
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

    fn parse_object(&mut self) -> Result<Option<Value>, String> {
        if self.skip_ws_comments().is_none() || !self.consume_byte(b'{') {
            return Ok(None);
        }
        let mut map = Map::new();
        loop {
            if self.skip_ws_comments().is_none() {
                return Ok(None);
            }
            if self.consume_byte(b'}') {
                return Ok(Some(Value::Object(map)));
            }
            let key = if self.pos < self.bytes.len()
                && (self.bytes[self.pos] == b'\'' || self.bytes[self.pos] == b'"')
            {
                match self.parse_string() {
                    Some(k) => k,
                    None => return Ok(None),
                }
            } else {
                match self.parse_ident() {
                    Some(k) => k,
                    None => return Ok(None),
                }
            };
            if self.skip_ws_comments().is_none() || !self.consume_byte(b':') {
                return Ok(None);
            }
            if self.skip_ws_comments().is_none() {
                return Ok(None);
            }
            if self.consume_kw(b"undefined") {
                // Omit undefined fields
            } else {
                let Some(val) = self.parse_value()? else {
                    return Ok(None);
                };
                map.insert(key, val);
            }
            if self.skip_ws_comments().is_none() {
                return Ok(None);
            }
            if self.consume_byte(b',') {
                continue;
            }
            if self.consume_byte(b'}') {
                return Ok(Some(Value::Object(map)));
            }
            return Ok(None);
        }
    }

    fn parse_value(&mut self) -> Result<Option<Value>, String> {
        if self.skip_ws_comments().is_none() || self.pos >= self.bytes.len() {
            return Ok(None);
        }
        let b = self.bytes[self.pos];
        match b {
            b'\'' | b'"' => Ok(self.parse_string().map(Value::String)),
            b'`' => Ok(self.parse_static_template().map(Value::String)),
            b'/' => Ok(self.parse_regex_source()?.map(Value::String)),
            b'[' => self.parse_array(),
            b'{' => self.parse_object(),
            _ if self.consume_kw(b"true") => Ok(Some(Value::Bool(true))),
            _ if self.consume_kw(b"false") => Ok(Some(Value::Bool(false))),
            _ if self.consume_kw(b"null") => Ok(Some(Value::Null)),
            _ => Ok(None),
        }
    }

    fn parse_array(&mut self) -> Result<Option<Value>, String> {
        if !self.consume_byte(b'[') {
            return Ok(None);
        }
        let mut arr = Vec::new();
        loop {
            if self.skip_ws_comments().is_none() {
                return Ok(None);
            }
            if self.consume_byte(b']') {
                return Ok(Some(Value::Array(arr)));
            }
            let Some(item) = self.parse_value()? else {
                return Ok(None);
            };
            arr.push(item);
            if self.skip_ws_comments().is_none() {
                return Ok(None);
            }
            if self.consume_byte(b',') {
                continue;
            }
            if self.consume_byte(b']') {
                return Ok(Some(Value::Array(arr)));
            }
            return Ok(None);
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

    fn parse_regex_source(&mut self) -> Result<Option<String>, String> {
        if !self.consume_byte(b'/') {
            return Ok(None);
        }
        let start = self.pos;
        let mut in_class = false;
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            match b {
                b'\\' => {
                    if self.pos + 1 >= self.bytes.len() {
                        return Ok(None);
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
                    let Ok(source) = std::str::from_utf8(&self.bytes[start..self.pos]) else {
                        return Ok(None);
                    };
                    self.pos += 1;
                    let flags_start = self.pos;
                    while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_alphabetic()
                    {
                        self.pos += 1;
                    }
                    let Ok(flags) = std::str::from_utf8(&self.bytes[flags_start..self.pos]) else {
                        return Ok(None);
                    };
                    return format_js_regex(source, flags).map(Some);
                }
                b'\n' | b'\r' => return Ok(None),
                _ => self.pos += 1,
            }
        }
        Ok(None)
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

function serializeRegExp(re) {
  let inline = '';
  let unsupported = '';
  for (const ch of re.flags) {
    if (ch === 'i' || ch === 'm' || ch === 's') {
      inline += ch;
    } else if (ch === 'u') {
      // Rust regex is Unicode-aware by default.
    } else {
      unsupported += ch;
    }
  }
  if (unsupported) {
    const err = new Error(
      `Unsupported regexp flag(s) "${unsupported}" in /${re.source}/${re.flags}: only flags i, m, s, u are supported`
    );
    err.dpdmConfigError = true;
    throw err;
  }
  return inline ? `(?${inline})${re.source}` : re.source;
}

function configTypeError(message) {
  const err = new TypeError(message);
  err.dpdmConfigError = true;
  return err;
}

function assertJsonSerializableValue(value, path) {
  const type = typeof value;
  if (type === 'function' || type === 'symbol' || type === 'bigint') {
    throw configTypeError(`Invalid config value at ${path}: ${type} values are not supported`);
  }
  if (type === 'number' && !Number.isFinite(value)) {
    throw configTypeError(`Invalid config value at ${path}: non-finite numbers are not supported`);
  }
  if (Array.isArray(value)) {
    for (let i = 0; i < value.length; i++) {
      assertJsonSerializableValue(value[i], `${path}[${i}]`);
    }
  } else if (value && type === 'object' && !(value instanceof RegExp)) {
    for (const [key, item] of Object.entries(value)) {
      assertJsonSerializableValue(item, `${path}.${key}`);
    }
  }
}

function serializeConfig(cfg) {
  const out = {};
  for (const [k, v] of Object.entries(cfg)) {
    assertJsonSerializableValue(v, `config.${k}`);
    if (v instanceof RegExp) {
      out[k] = serializeRegExp(v);
    } else if (Array.isArray(v)) {
      out[k] = v.map((item) => (item instanceof RegExp ? serializeRegExp(item) : item));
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
  if (err && err.dpdmConfigError) {
    process.stderr.write(err.message);
  } else {
    process.stderr.write((err && err.stack) || String(err));
  }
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
    let value: serde_json::Value = serde_json::from_str(&stdout).map_err(|e| {
        format!(
            "Failed to parse serialized config {}: {}",
            filename.display(),
            e
        )
    })?;
    deserialize_config_value(value, filename)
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
        let cfg = match try_parse_static_js_ts_config(src, Path::new("dpdm.config.ts")) {
            StaticParseOutcome::Parsed(cfg) => cfg,
            other => panic!("expected Parsed, got {:?}", other),
        };
        assert_eq!(cfg.exclude.as_deref(), Some("node_modules"));
        assert_eq!(cfg.transform, Some(true));
        assert_eq!(cfg.warning, Some(false));
        assert_eq!(
            cfg.ignore_miss_warning.map(|v| v.into_vec()),
            Some(vec!["^vscode$".to_string(), "^virtual:".to_string()])
        );
    }

    #[test]
    fn rejects_unknown_fields_in_json_static_ts_and_node_fallback() {
        let dir = std::env::temp_dir().join(format!("dpdm_cfg_unknown_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        // 1. JSON with unknown field
        fs::write(
            dir.join("bad.config.json"),
            r#"{ "files": ["src/index.ts"], "exitcode": "circular:1" }"#,
        )
        .unwrap();
        let err = load_config(&dir, Some("bad.config.json")).unwrap_err();
        assert!(err.contains("exitcode"), "expected unknown field name, got: {}", err);

        // 2. JSON with $schema is accepted
        fs::write(
            dir.join("schema.config.json"),
            r#"{ "$schema": "https://example.com/dpdm.schema.json", "files": ["src/index.ts"], "tree": false }"#,
        )
        .unwrap();
        let ok = load_config(&dir, Some("schema.config.json")).expect("should allow $schema");
        assert_eq!(ok.tree, Some(false));

        // 3. Static TS with unknown field fails fast without Node fallback
        let static_src = r#"export default { files: ['src/index.ts'], excludes: /dist/ };"#;
        match try_parse_static_js_ts_config(static_src, Path::new("dpdm.config.ts")) {
            StaticParseOutcome::Invalid(msg) => {
                assert!(msg.contains("excludes"), "expected field name, got: {}", msg);
            }
            other => panic!("expected Invalid without Node fallback, got {:?}", other),
        }

        // 4. Dynamic CJS (Node fallback) with unknown field
        fs::write(
            dir.join("dynamic-bad.config.cjs"),
            r#"const k = ['src', 'index.ts'].join('/'); module.exports = { files: [k], exitcode: 'circular:1' };"#,
        )
        .unwrap();
        let err_dyn = load_config(&dir, Some("dynamic-bad.config.cjs")).unwrap_err();
        assert!(
            err_dyn.contains("exitcode"),
            "expected unknown field name from Node fallback, got: {}",
            err_dyn
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn validates_skip_dynamic_imports_enum_values() {
        let valid_tree = r#"export default { skipDynamicImports: 'tree' };"#;
        match try_parse_static_js_ts_config(valid_tree, Path::new("dpdm.config.ts")) {
            StaticParseOutcome::Parsed(cfg) => {
                assert_eq!(cfg.skip_dynamic_imports, Some(SkipDynamicImports::Tree));
            }
            other => panic!("expected Parsed, got {:?}", other),
        }

        let valid_circ = r#"export default { skipDynamicImports: 'circular' };"#;
        match try_parse_static_js_ts_config(valid_circ, Path::new("dpdm.config.ts")) {
            StaticParseOutcome::Parsed(cfg) => {
                assert_eq!(cfg.skip_dynamic_imports, Some(SkipDynamicImports::Circular));
            }
            other => panic!("expected Parsed, got {:?}", other),
        }

        for bad in [
            r#"export default { skipDynamicImports: 'all' };"#,
            r#"export default { skipDynamicImports: 'Circular' };"#,
            r#"export default { skipDynamicImports: true };"#,
        ] {
            match try_parse_static_js_ts_config(bad, Path::new("dpdm.config.ts")) {
                StaticParseOutcome::Invalid(msg) => {
                    assert!(
                        msg.contains("tree") || msg.contains("circular") || msg.contains("invalid type"),
                        "unexpected error: {}",
                        msg
                    );
                }
                other => panic!("expected Invalid for {}, got {:?}", bad, other),
            }
        }
    }

    #[test]
    fn preserves_supported_regex_flags_and_rejects_unsupported_flags_in_both_paths() {
        // Static path: supported flags i, m, s, u
        let src = r#"
export default {
  exclude: /dist|build/i,
  include: /^src/ims,
  ignoreMissWarning: [/^vscode$/iu, /^node:/u],
};
"#;
        let cfg = match try_parse_static_js_ts_config(src, Path::new("dpdm.config.ts")) {
            StaticParseOutcome::Parsed(cfg) => cfg,
            other => panic!("expected Parsed, got {:?}", other),
        };
        assert_eq!(cfg.exclude.as_deref(), Some("(?i)dist|build"));
        assert_eq!(cfg.include.as_deref(), Some("(?ims)^src"));
        assert_eq!(
            cfg.ignore_miss_warning.map(|v| v.into_vec()),
            Some(vec!["(?i)^vscode$".to_string(), "^node:".to_string()])
        );
        // Verify (?i) applies across alternation in Rust regex
        let re = regex::Regex::new(cfg.exclude.as_deref().unwrap()).unwrap();
        assert!(re.is_match("DIST/index.ts"));
        assert!(re.is_match("BUILD/index.ts"));

        // Static path: unsupported flags fail fast without Node fallback
        for bad_flag in ["g", "y", "d", "v", "ig"] {
            let bad_src = format!("export default {{ exclude: /dist/{} }};", bad_flag);
            match try_parse_static_js_ts_config(&bad_src, Path::new("dpdm.config.ts")) {
                StaticParseOutcome::Invalid(msg) => {
                    assert!(
                        msg.contains("Unsupported regexp flag"),
                        "expected unsupported flag error for /dist/{}, got: {}",
                        bad_flag,
                        msg
                    );
                }
                other => panic!("expected Invalid for /dist/{}, got {:?}", bad_flag, other),
            }
        }

        // Static path: duplicate flag
        let dup_src = "export default { exclude: /dist/ii };";
        match try_parse_static_js_ts_config(dup_src, Path::new("dpdm.config.ts")) {
            StaticParseOutcome::Invalid(msg) => {
                assert!(msg.contains("duplicate flag"), "got: {}", msg);
            }
            other => panic!("expected Invalid for duplicate flag, got {:?}", other),
        }

        // Node fallback path parity
        let dir = std::env::temp_dir().join(format!("dpdm_cfg_regex_node_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        fs::write(
            dir.join("ok.config.cjs"),
            r#"const p = ['src', 'index.ts'].join('/'); module.exports = { files: [p], exclude: /dist|build/iu, include: /^src/ims };"#,
        )
        .unwrap();
        let node_cfg = load_config(&dir, Some("ok.config.cjs")).expect("node regex flags ok");
        assert_eq!(node_cfg.exclude.as_deref(), Some("(?i)dist|build"));
        assert_eq!(node_cfg.include.as_deref(), Some("(?ims)^src"));

        fs::write(
            dir.join("bad.config.cjs"),
            r#"const p = ['src', 'index.ts'].join('/'); module.exports = { files: [p], exclude: /dist/g };"#,
        )
        .unwrap();
        let node_err = load_config(&dir, Some("bad.config.cjs")).unwrap_err();
        assert!(
            node_err.contains("Unsupported regexp flag"),
            "expected unsupported flag error from Node path, got: {}",
            node_err
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_non_json_values_in_node_fallback() {
        let dir = std::env::temp_dir().join(format!("dpdm_cfg_nonjson_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        fs::write(
            dir.join("function.config.cjs"),
            r#"module.exports = { files: ['src/index.ts'], tree: () => true };"#,
        )
        .unwrap();
        let function_err = load_config(&dir, Some("function.config.cjs")).unwrap_err();
        assert!(
            function_err.contains("config.tree") && function_err.contains("function"),
            "expected function type error, got: {}",
            function_err
        );

        fs::write(
            dir.join("nan.config.cjs"),
            r#"module.exports = { files: ['src/index.ts'], progress: NaN };"#,
        )
        .unwrap();
        let nan_err = load_config(&dir, Some("nan.config.cjs")).unwrap_err();
        assert!(
            nan_err.contains("config.progress") && nan_err.contains("non-finite"),
            "expected non-finite number error, got: {}",
            nan_err
        );

        fs::write(
            dir.join("unknown-function.config.cjs"),
            r#"module.exports = { files: ['src/index.ts'], exitcode: () => 'circular:1' };"#,
        )
        .unwrap();
        let unknown_err = load_config(&dir, Some("unknown-function.config.cjs")).unwrap_err();
        assert!(
            unknown_err.contains("config.exitcode") && unknown_err.contains("function"),
            "expected unknown function-valued field to fail, got: {}",
            unknown_err
        );

        let _ = fs::remove_dir_all(&dir);
    }
}

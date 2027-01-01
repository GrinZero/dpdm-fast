use crate::parser::consts::DependencyKind;
use memchr::{memchr, memchr2, memchr3, memmem};
use rustc_hash::FxHashMap;
use std::borrow::Cow;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawDep<'a> {
    pub request: Cow<'a, str>,
    pub kind: DependencyKind,
}

#[derive(Debug)]
pub enum ScanOutcome<'a> {
    Deps(Vec<RawDep<'a>>),
    FallbackToSwc,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ParenKind {
    Normal,
    ControlCond, // if (...), while (...), for (...), with (...)
    Params,      // function/method params where `:` starts a type annotation
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ScopeKind {
    Block,
    ClassBody,
    Object,
    TemplateExpr,
    JsxElement,
    JsxExpr,
    TypeBody,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum TypeAnnotMode {
    Normal,
    Return,
    AngleOnly,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct ClassHeader {
    depth: (usize, usize, usize),
    in_implements: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum TokKind {
    Start,
    Ident,
    Keyword,
    Number,
    String,
    Template,
    Regex,
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Dot,
    Colon,
    Question,
    Comma,
    Semi,
    Assign,
    Arrow,
    Lt,
    Gt,
    IncDec,
    At,
    OtherPunct,
}

struct PendingImport<'a> {
    dep_idx: usize,
    bindings: Vec<&'a [u8]>,
}

struct BindingState {
    used_as_value: bool,
    shadowed: bool,
    ambiguous: bool,
}

#[inline]
fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b == b'$' || b >= 0x80
}

#[inline]
fn is_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$' || b >= 0x80
}

#[inline]
fn is_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\r' | b'\n' | 0x0b | 0x0c)
}

#[inline]
fn keyword_allows_regex(kw: &[u8]) -> bool {
    matches!(
        kw,
        b"return"
            | b"throw"
            | b"case"
            | b"in"
            | b"instanceof"
            | b"typeof"
            | b"void"
            | b"delete"
            | b"new"
            | b"yield"
            | b"await"
            | b"of"
            | b"else"
            | b"do"
            | b"export"
            | b"default"
    )
}

#[inline]
fn is_control_cond_kw(kw: &[u8]) -> bool {
    matches!(kw, b"if" | b"while" | b"for" | b"with")
}

#[inline]
fn is_decl_kw(kw: &[u8]) -> bool {
    matches!(kw, b"const" | b"let" | b"var" | b"function" | b"class")
}

#[inline]
pub fn is_ts_file_ext(path: &str) -> bool {
    path.ends_with(".ts")
        || path.ends_with(".tsx")
        || path.ends_with(".mts")
        || path.ends_with(".cts")
}

// Keep JSX support for JS-like inputs, but use ordinary TypeScript syntax
// (including angle-bracket assertions) for non-TSX TypeScript files.
pub(super) fn allows_jsx(path: &str) -> bool {
    !is_ts_file_ext(path) || path.ends_with(".tsx")
}

/// Fast-path zero-copy SIMD scanner for JS/TS/TSX dependencies (with optional 2-tier exact `-T` type elision).
/// Returns `ScanOutcome::FallbackToSwc` whenever any syntactic ambiguity, syntax error,
/// shadowed imported binding, or complex TS construct is encountered so SWC guarantees 100% parity.
pub fn scan_dependencies<'a>(
    src: &'a str,
    file_path: &str,
    transform: bool,
    skip_dynamic_imports: bool,
    enable_comments: bool,
) -> ScanOutcome<'a> {
    let bytes = src.as_bytes();
    if bytes.is_empty() {
        return ScanOutcome::Deps(Vec::new());
    }

    // Ultra-fast SIMD pre-check: if none of "import", "export", "require" appear anywhere,
    // there can be zero dependencies!
    let has_import = memmem::find(bytes, b"import").is_some();
    let has_export = memmem::find(bytes, b"export").is_some();
    let has_require = memmem::find(bytes, b"require").is_some();
    if !has_import && !has_export && !has_require {
        return ScanOutcome::Deps(Vec::new());
    }

    let is_ts = is_ts_file_ext(file_path);
    let do_transform = transform && is_ts;
    let has_ignore = enable_comments && memmem::find(bytes, b"@dpdm-ignore").is_some();

    let mut scanner = FastScanner {
        bytes,
        pos: 0,
        is_ts,
        do_transform,
        skip_dynamic_imports,
        has_ignore,
        allow_jsx: allows_jsx(file_path),
        prev_tok: TokKind::Start,
        prev_word: b"",
        saw_newline: false,
        regex_allowed: true,
        pending_ignore: false,
        stmt_has_ignore: false,
        at_stmt_start: true,
        paren_stack: Vec::with_capacity(16),
        scopes: Vec::with_capacity(16),
        bracket_depth: 0,
        in_type_annotation: false,
        type_annot_depth: (0, 0, 0),
        type_annot_mode: TypeAnnotMode::Normal,
        type_annot_angle_depth: 0,
        ternary_depths: Vec::new(),
        in_var_decl_lhs: false,
        expect_param_list: false,
        class_headers: Vec::new(),
        saw_non_import_stmt: false,
        deps: Vec::with_capacity(8),
        dep_keep: Vec::with_capacity(8),
        pending_imports: Vec::new(),
        bindings: FxHashMap::default(),
        binding_first_byte: [false; 256],
    };

    match scanner.run() {
        Ok(()) => {
            if !do_transform || scanner.pending_imports.is_empty() {
                return ScanOutcome::Deps(scanner.deps);
            }

            // Evaluate 2-tier exact `-T` decision for each value-binding import
            for imp in &scanner.pending_imports {
                let mut definite_keep = false;
                let mut any_uncertain = false;

                for &name in &imp.bindings {
                    if let Some(st) = scanner.bindings.get(name) {
                        if st.used_as_value && !st.shadowed {
                            definite_keep = true;
                            break;
                        }
                        if st.shadowed || st.ambiguous {
                            any_uncertain = true;
                        }
                    }
                }

                if definite_keep {
                    scanner.dep_keep[imp.dep_idx] = true;
                } else if any_uncertain {
                    return ScanOutcome::FallbackToSwc;
                } else {
                    scanner.dep_keep[imp.dep_idx] = false;
                }
            }

            let mut out = Vec::with_capacity(scanner.deps.len());
            for (dep, keep) in scanner.deps.into_iter().zip(scanner.dep_keep.into_iter()) {
                if keep {
                    out.push(dep);
                }
            }
            ScanOutcome::Deps(out)
        }
        Err(()) => ScanOutcome::FallbackToSwc,
    }
}

struct FastScanner<'a> {
    bytes: &'a [u8],
    pos: usize,
    is_ts: bool,
    do_transform: bool,
    skip_dynamic_imports: bool,
    has_ignore: bool,
    allow_jsx: bool,

    prev_tok: TokKind,
    prev_word: &'a [u8],
    saw_newline: bool,
    regex_allowed: bool,

    pending_ignore: bool,
    stmt_has_ignore: bool,
    at_stmt_start: bool,

    paren_stack: Vec<(ParenKind, usize)>,
    scopes: Vec<ScopeKind>,
    bracket_depth: usize,

    in_type_annotation: bool,
    type_annot_depth: (usize, usize, usize),
    type_annot_mode: TypeAnnotMode,
    type_annot_angle_depth: usize,
    ternary_depths: Vec<(usize, usize, usize)>,
    in_var_decl_lhs: bool,
    expect_param_list: bool,
    class_headers: Vec<ClassHeader>,
    saw_non_import_stmt: bool,

    deps: Vec<RawDep<'a>>,
    dep_keep: Vec<bool>,
    pending_imports: Vec<PendingImport<'a>>,
    bindings: FxHashMap<&'a [u8], BindingState>,
    binding_first_byte: [bool; 256],
}

impl<'a> FastScanner<'a> {
    #[inline]
    fn current_depth(&self) -> (usize, usize, usize) {
        (self.paren_stack.len(), self.scopes.len(), self.bracket_depth)
    }

    #[inline]
    fn in_implements(&self) -> bool {
        self.class_headers.last().is_some_and(|h| h.in_implements)
    }

    #[inline]
    fn at_class_header_depth(&self) -> bool {
        self.class_headers
            .last()
            .is_some_and(|h| h.depth == self.current_depth())
    }

    #[inline]
    fn exit_type_annotation(&mut self) {
        self.in_type_annotation = false;
        self.type_annot_mode = TypeAnnotMode::Normal;
        self.type_annot_angle_depth = 0;
    }

    fn run(&mut self) -> Result<(), ()> {
        if self.bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
            self.pos = 3;
        }
        if self.pos + 1 < self.bytes.len()
            && self.bytes[self.pos] == b'#'
            && self.bytes[self.pos + 1] == b'!'
        {
            if let Some(nl) = memchr(b'\n', &self.bytes[self.pos..]) {
                self.pos += nl + 1;
            } else {
                self.pos = self.bytes.len();
                return Ok(());
            }
        }

        while self.pos < self.bytes.len() {
            if self.scopes.last() == Some(&ScopeKind::JsxElement) {
                self.scan_jsx_children()?;
                continue;
            }

            self.skip_ws_and_comments()?;
            if self.pos >= self.bytes.len() {
                break;
            }

            self.check_asi_after_newline()?;

            let b = self.bytes[self.pos];

            if b == b'\'' || b == b'"' {
                self.skip_string(b)?;
                self.finish_expr_tok(TokKind::String);
                continue;
            }

            if b == b'`' {
                self.pos += 1;
                self.scan_template_tail()?;
                continue;
            }

            if b.is_ascii_digit()
                || (b == b'.'
                    && self.pos + 1 < self.bytes.len()
                    && self.bytes[self.pos + 1].is_ascii_digit())
            {
                self.skip_number();
                self.finish_expr_tok(TokKind::Number);
                continue;
            }

            if is_ident_start(b) {
                let start = self.pos;
                self.pos += 1;
                while self.pos < self.bytes.len() && is_ident_continue(self.bytes[self.pos]) {
                    self.pos += 1;
                }
                let word = &self.bytes[start..self.pos];
                self.handle_word(word)?;
                continue;
            }

            self.handle_punct(b)?;
        }

        if !self.paren_stack.is_empty()
            || !self.scopes.is_empty()
            || self.bracket_depth != 0
            || !self.class_headers.is_empty()
        {
            return Err(());
        }

        Ok(())
    }

    #[inline]
    fn finish_expr_tok(&mut self, kind: TokKind) {
        self.prev_tok = kind;
        self.prev_word = b"";
        self.regex_allowed = false;
        self.at_stmt_start = false;
        self.pending_ignore = false;
    }

    fn check_asi_after_newline(&mut self) -> Result<(), ()> {
        if !self.saw_newline {
            return Ok(());
        }

        let mut exited_type_annot = false;
        if self.in_type_annotation
            && self.current_depth() == self.type_annot_depth
            && self.type_annot_angle_depth == 0
        {
            let prev_continues_type = matches!(
                self.prev_tok,
                TokKind::Colon
                    | TokKind::Arrow
                    | TokKind::Dot
                    | TokKind::Question
                    | TokKind::Lt
                    | TokKind::OtherPunct
            ) || matches!(
                self.prev_word,
                b"as"
                    | b"satisfies"
                    | b"extends"
                    | b"infer"
                    | b"keyof"
                    | b"readonly"
                    | b"typeof"
                    | b"unique"
                    | b"is"
                    | b"asserts"
                    | b"in"
                    | b"new"
            );

            let nb = self.bytes[self.pos];
            let nb2 = self.bytes.get(self.pos + 1).copied();
            let next_continues_type = (nb == b'|' && nb2 != Some(b'|'))
                || (nb == b'&' && nb2 != Some(b'&'))
                || (nb == b'?' && nb2 != Some(b'.') && nb2 != Some(b'?'))
                || nb == b':'
                || nb == b'.'
                || (nb == b'[' && self.scopes.last() != Some(&ScopeKind::ClassBody))
                || (nb == b'='
                    && nb2 == Some(b'>')
                    && self.type_annot_mode != TypeAnnotMode::Return)
                || self.peek_word_is(b"extends")
                || self.peek_word_is(b"is")
                || self.peek_word_is(b"as")
                || self.peek_word_is(b"satisfies");

            if !prev_continues_type && !next_continues_type {
                self.exit_type_annotation();
                exited_type_annot = true;
            }
        }

        // Detect ASI newline statement boundary
        if self.paren_stack.is_empty()
            && self.bracket_depth == 0
            && matches!(
                self.scopes.last(),
                None | Some(ScopeKind::Block) | Some(ScopeKind::ClassBody)
            )
        {
            let prev_ends_stmt = exited_type_annot
                || matches!(
                    self.prev_tok,
                    TokKind::Ident
                        | TokKind::Number
                        | TokKind::String
                        | TokKind::Template
                        | TokKind::Regex
                        | TokKind::RParen
                        | TokKind::RBracket
                        | TokKind::RBrace
                        | TokKind::IncDec
                )
                || matches!(
                    self.prev_word,
                    b"const" | b"void" | b"null" | b"true" | b"false" | b"this"
                );
            if prev_ends_stmt {
                self.at_stmt_start = true;
                self.stmt_has_ignore = self.pending_ignore;
                self.in_var_decl_lhs = false;
            }
        }

        Ok(())
    }

    fn skip_ws_and_comments(&mut self) -> Result<(), ()> {
        self.saw_newline = false;
        let bytes = self.bytes;
        let len = bytes.len();
        while self.pos < len {
            let b = bytes[self.pos];
            if is_ws(b) {
                if b == b'\n' || b == b'\r' {
                    self.saw_newline = true;
                }
                self.pos += 1;
                continue;
            }
            if b == b'/' && self.pos + 1 < len {
                let next = bytes[self.pos + 1];
                if next == b'/' {
                    let c_start = self.pos + 2;
                    let c_end = match memchr(b'\n', &bytes[c_start..]) {
                        Some(rel) => {
                            self.saw_newline = true;
                            self.pos = c_start + rel + 1;
                            c_start + rel
                        }
                        None => {
                            self.pos = len;
                            len
                        }
                    };
                    if self.has_ignore
                        && memmem::find(&bytes[c_start..c_end], b"@dpdm-ignore").is_some()
                    {
                        self.pending_ignore = true;
                        if self.at_stmt_start {
                            self.stmt_has_ignore = true;
                        }
                    }
                    continue;
                } else if next == b'*' {
                    let c_start = self.pos + 2;
                    let mut i = c_start;
                    let mut closed = false;
                    while i < len {
                        match memchr(b'*', &bytes[i..]) {
                            Some(rel) => {
                                let star = i + rel;
                                if star + 1 < len && bytes[star + 1] == b'/' {
                                    let comment = &bytes[c_start..star];
                                    if memchr(b'\n', comment).is_some() {
                                        self.saw_newline = true;
                                    }
                                    if self.has_ignore
                                        && memmem::find(comment, b"@dpdm-ignore").is_some()
                                    {
                                        self.pending_ignore = true;
                                        if self.at_stmt_start {
                                            self.stmt_has_ignore = true;
                                        }
                                    }
                                    self.pos = star + 2;
                                    closed = true;
                                    break;
                                }
                                i = star + 1;
                            }
                            None => break,
                        }
                    }
                    if !closed {
                        return Err(());
                    }
                    continue;
                }
            }
            break;
        }
        Ok(())
    }

    fn skip_string(&mut self, quote: u8) -> Result<(), ()> {
        let bytes = self.bytes;
        let len = bytes.len();
        self.pos += 1;
        while self.pos < len {
            match memchr3(quote, b'\\', b'\n', &bytes[self.pos..]) {
                Some(rel) => {
                    let idx = self.pos + rel;
                    let ch = bytes[idx];
                    if ch == quote {
                        self.pos = idx + 1;
                        return Ok(());
                    } else if ch == b'\\' {
                        if idx + 1 >= len {
                            return Err(());
                        }
                        if bytes[idx + 1] == b'\r' && idx + 2 < len && bytes[idx + 2] == b'\n' {
                            self.pos = idx + 3;
                        } else {
                            self.pos = idx + 2;
                        }
                    } else {
                        return Err(());
                    }
                }
                None => return Err(()),
            }
        }
        Err(())
    }

    fn parse_string_literal(&mut self) -> Result<Cow<'a, str>, ()> {
        let bytes = self.bytes;
        if self.pos >= bytes.len() {
            return Err(());
        }
        let quote = bytes[self.pos];
        if quote != b'\'' && quote != b'"' {
            return Err(());
        }
        let start = self.pos + 1;
        let mut i = start;
        let mut has_escape = false;
        while i < bytes.len() {
            match memchr3(quote, b'\\', b'\n', &bytes[i..]) {
                Some(rel) => {
                    let idx = i + rel;
                    let ch = bytes[idx];
                    if ch == quote {
                        self.pos = idx + 1;
                        let raw = &bytes[start..idx];
                        if !has_escape {
                            return std::str::from_utf8(raw)
                                .map(Cow::Borrowed)
                                .map_err(|_| ());
                        } else {
                            return unescape_simple_js_string(raw).map(Cow::Owned);
                        }
                    } else if ch == b'\\' {
                        has_escape = true;
                        if idx + 1 >= bytes.len() {
                            return Err(());
                        }
                        i = idx + 2;
                    } else {
                        return Err(());
                    }
                }
                None => return Err(()),
            }
        }
        Err(())
    }

    fn scan_template_tail(&mut self) -> Result<(), ()> {
        let bytes = self.bytes;
        let len = bytes.len();
        while self.pos < len {
            match memchr3(b'`', b'\\', b'$', &bytes[self.pos..]) {
                Some(rel) => {
                    let idx = self.pos + rel;
                    let ch = bytes[idx];
                    if ch == b'`' {
                        self.pos = idx + 1;
                        self.finish_expr_tok(TokKind::Template);
                        return Ok(());
                    } else if ch == b'\\' {
                        if idx + 1 >= len {
                            return Err(());
                        }
                        self.pos = idx + 2;
                    } else {
                        if idx + 1 < len && bytes[idx + 1] == b'{' {
                            self.pos = idx + 2;
                            self.scopes.push(ScopeKind::TemplateExpr);
                            self.prev_tok = TokKind::LBrace;
                            self.prev_word = b"";
                            self.regex_allowed = true;
                            self.at_stmt_start = false;
                            self.pending_ignore = false;
                            return Ok(());
                        }
                        self.pos = idx + 1;
                    }
                }
                None => return Err(()),
            }
        }
        Err(())
    }

    fn skip_regex(&mut self) -> Result<(), ()> {
        let bytes = self.bytes;
        let len = bytes.len();
        self.pos += 1;
        let mut in_class = false;
        while self.pos < len {
            let b = bytes[self.pos];
            match b {
                b'\\' => {
                    if self.pos + 1 >= len {
                        return Err(());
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
                    self.pos += 1;
                    while self.pos < len && bytes[self.pos].is_ascii_alphabetic() {
                        self.pos += 1;
                    }
                    return Ok(());
                }
                b'\n' | b'\r' => return Err(()),
                _ => self.pos += 1,
            }
        }
        Err(())
    }

    fn skip_number(&mut self) {
        let bytes = self.bytes;
        let len = bytes.len();
        while self.pos < len {
            let b = bytes[self.pos];
            if b.is_ascii_alphanumeric() || b == b'_' || b == b'.' {
                self.pos += 1;
                if (b == b'e' || b == b'E')
                    && self.pos < len
                    && (bytes[self.pos] == b'+' || bytes[self.pos] == b'-')
                {
                    self.pos += 1;
                }
            } else {
                break;
            }
        }
    }

    fn handle_word(&mut self, word: &'a [u8]) -> Result<(), ()> {
        let was_dot = self.prev_tok == TokKind::Dot;
        if was_dot {
            self.prev_tok = TokKind::Ident;
            self.prev_word = word;
            self.regex_allowed = false;
            self.at_stmt_start = false;
            self.pending_ignore = false;
            return Ok(());
        }

        let first = word[0];
        let wlen = word.len();

        // Ultra-fast path: identifiers that cannot be any JS/TS keyword (uppercase, `_`, `$`, len < 2 or > 10)
        if !first.is_ascii_lowercase() || !(2..=10).contains(&wlen) {
            if self.do_transform && !self.pending_imports.is_empty() {
                if self.binding_first_byte[first as usize] && self.bindings.contains_key(word) {
                    self.record_binding_occurrence(word);
                }
            }
            if self.do_transform && self.at_stmt_start {
                self.saw_non_import_stmt = true;
            }
            self.regex_allowed = false;
            self.prev_tok = TokKind::Ident;
            self.prev_word = word;
            self.at_stmt_start = false;
            self.pending_ignore = false;
            return Ok(());
        }

        let was_at_stmt = self.at_stmt_start;
        let had_pending_ignore = self.pending_ignore;
        let had_stmt_ignore = self.stmt_has_ignore;

        // Ambient `declare module` / `declare namespace` / `declare` fallback for 100% SWC parity
        if wlen == 7 && first == b'd' && word == b"declare" && (was_at_stmt || self.prev_word == b"export") {
            return Err(());
        }

        // Handle `import`
        if wlen == 6 && first == b'i' && word == b"import" {
            let saved_pos = self.pos;
            self.skip_ws_and_comments()?;
            if self.pos < self.bytes.len() {
                let next = self.bytes[self.pos];
                if next == b'(' {
                    if !self.in_type_annotation && !self.in_implements() {
                        // In TypeScript files, `import(...)` can be either a type-position
                        // `TSImportType` / `typeof import(...)` query (not a runtime import)
                        // or an expression-level dynamic `import(...)` call. Unless preceded
                        // by an unambiguous expression-only keyword, defer to SWC so type
                        // queries are never misclassified as `DynamicImport` (with or without `-T`).
                        let is_unambiguous_expr_import = self.prev_tok == TokKind::Keyword
                            && matches!(
                                self.prev_word,
                                b"return" | b"await" | b"yield" | b"throw"
                            );
                        if self.is_ts && !is_unambiguous_expr_import {
                            return Err(());
                        }
                        let ignored = had_pending_ignore || had_stmt_ignore;
                        self.try_parse_call_dep(DependencyKind::DynamicImport, ignored)?;
                        return Ok(());
                    }
                } else if next == b'.' {
                    self.prev_tok = TokKind::Ident;
                    self.prev_word = word;
                    self.regex_allowed = false;
                    self.at_stmt_start = false;
                    self.pending_ignore = false;
                    return Ok(());
                } else if next == b':' && self.scopes.last() == Some(&ScopeKind::Object) {
                    self.pos = saved_pos;
                    self.prev_tok = TokKind::Ident;
                    self.prev_word = word;
                    self.regex_allowed = false;
                    self.at_stmt_start = false;
                    self.pending_ignore = false;
                    return Ok(());
                } else if self.scopes.is_empty()
                    && self.paren_stack.is_empty()
                    && self.bracket_depth == 0
                {
                    self.parse_import_decl(had_pending_ignore)?;
                    return Ok(());
                }
            }
            self.pos = saved_pos;
        }

        // Handle `export`
        if wlen == 6
            && first == b'e'
            && word == b"export"
            && self.scopes.is_empty()
            && self.paren_stack.is_empty()
            && self.bracket_depth == 0
        {
            if self.try_parse_export(had_pending_ignore)? {
                return Ok(());
            }
            self.prev_tok = TokKind::Keyword;
            self.prev_word = word;
            self.regex_allowed = true;
            self.at_stmt_start = true;
            self.pending_ignore = had_pending_ignore;
            self.stmt_has_ignore = had_stmt_ignore;
            return Ok(());
        }

        // Handle `require('...')`
        if wlen == 7
            && first == b'r'
            && word == b"require"
            && !self.in_type_annotation
            && !self.in_implements()
            && !matches!(
                self.prev_word,
                b"function" | b"class" | b"get" | b"set" | b"async"
            )
        {
            let saved_pos = self.pos;
            self.skip_ws_and_comments()?;
            if self.pos < self.bytes.len() && self.bytes[self.pos] == b'(' {
                let ignored = had_pending_ignore || had_stmt_ignore;
                if self.try_parse_call_dep(DependencyKind::CommonJS, ignored)? {
                    return Ok(());
                }
            }
            self.pos = saved_pos;
        }

        // Exit type annotation on expression keywords at the annotation's own depth
        if self.in_type_annotation
            && self.current_depth() == self.type_annot_depth
            && self.type_annot_angle_depth == 0
        {
            let ends_type = (wlen == 10 && first == b'i' && word == b"instanceof")
                || (wlen == 2 && first == b'o' && word == b"of")
                || (wlen == 2
                    && first == b'i'
                    && word == b"in"
                    && self.paren_stack.last().map(|(k, _)| *k) == Some(ParenKind::ControlCond));
            if ends_type {
                self.exit_type_annotation();
            }
        }

        // In `-T` mode, always handle TS type-only constructs (even when `pending_imports` is empty,
        // e.g. pure type files containing `import("...").Type` inside `type` / `interface` aliases).
        if self.do_transform {
            if wlen == 9
                && first == b'i'
                && word == b"interface"
                && (was_at_stmt || self.prev_word == b"export")
            {
                self.skip_ts_interface()?;
                return Ok(());
            }

            if wlen == 4
                && first == b't'
                && word == b"type"
                && (was_at_stmt || self.prev_word == b"export")
            {
                let saved = self.pos;
                self.skip_ws_and_comments()?;
                if self.pos < self.bytes.len() && is_ident_start(self.bytes[self.pos]) {
                    self.skip_ts_type_alias()?;
                    return Ok(());
                }
                self.pos = saved;
            }

            if ((wlen == 4 && first == b'e' && word == b"enum")
                || (wlen == 9 && first == b'n' && word == b"namespace"))
                && (was_at_stmt || self.prev_word == b"export" || self.prev_word == b"const")
            {
                return Err(());
            }

            if ((wlen == 2 && first == b'a' && word == b"as")
                || (wlen == 9 && first == b's' && word == b"satisfies"))
                && !self.in_type_annotation
            {
                let can_be_type_assertion = !self.in_var_decl_lhs
                    && self.peek_non_ws_byte() != Some(b':')
                    && (matches!(
                        self.prev_tok,
                        TokKind::Ident
                            | TokKind::Number
                            | TokKind::String
                            | TokKind::Template
                            | TokKind::Regex
                            | TokKind::RParen
                            | TokKind::RBracket
                            | TokKind::RBrace
                            | TokKind::IncDec
                            | TokKind::Gt
                    ) || matches!(self.prev_word, b"this" | b"true" | b"false" | b"null"));
                if can_be_type_assertion {
                    self.in_type_annotation = true;
                    self.type_annot_depth = self.current_depth();
                    self.type_annot_mode = TypeAnnotMode::Normal;
                    self.type_annot_angle_depth = 0;
                    self.prev_tok = TokKind::Keyword;
                    self.prev_word = word;
                    self.regex_allowed = false;
                    self.at_stmt_start = false;
                    self.pending_ignore = false;
                    return Ok(());
                }
            }

            if wlen == 10
                && first == b'i'
                && word == b"implements"
                && !self.in_type_annotation
                && self.at_class_header_depth()
            {
                if let Some(h) = self.class_headers.last_mut() {
                    h.in_implements = true;
                }
                self.prev_tok = TokKind::Keyword;
                self.prev_word = word;
                self.regex_allowed = false;
                self.at_stmt_start = false;
                self.pending_ignore = false;
                return Ok(());
            }

            if !self.pending_imports.is_empty()
                && self.binding_first_byte[first as usize]
                && self.bindings.contains_key(word)
            {
                self.record_binding_occurrence(word);
            }
        }

        if self.do_transform {
            match (wlen, first) {
                (5, b'c') if word == b"const" => self.in_var_decl_lhs = true,
                (3, b'l') if word == b"let" => self.in_var_decl_lhs = true,
                (3, b'v') if word == b"var" => self.in_var_decl_lhs = true,
                (8, b'f') if word == b"function" => {
                    if !self.in_type_annotation && self.at_class_header_depth() {
                        return Err(());
                    }
                    self.expect_param_list = true;
                }
                (5, b'c') if word == b"class" => {
                    if !self.in_type_annotation && !self.in_implements() {
                        let next_byte = self.peek_next_code_byte();
                        let is_class_member_name = self.scopes.last()
                            == Some(&ScopeKind::ClassBody)
                            && (self.at_stmt_start
                                || matches!(
                                    self.prev_word,
                                    b"public"
                                        | b"private"
                                        | b"protected"
                                        | b"static"
                                        | b"readonly"
                                        | b"override"
                                        | b"abstract"
                                        | b"accessor"
                                        | b"declare"
                                        | b"get"
                                        | b"set"
                                        | b"async"
                                ));
                        let is_obj_member_name = self.scopes.last() == Some(&ScopeKind::Object)
                            && (matches!(next_byte, Some(b':') | Some(b'('))
                                || (next_byte == Some(b'<')
                                    && (matches!(self.prev_tok, TokKind::LBrace | TokKind::Comma)
                                        || matches!(self.prev_word, b"get" | b"set" | b"async"))));
                        let next_starts_class = next_byte
                            .is_some_and(|nb| nb == b'{' || nb == b'<' || is_ident_start(nb));
                        if !is_class_member_name && !is_obj_member_name && next_starts_class {
                            self.class_headers.push(ClassHeader {
                                depth: self.current_depth(),
                                in_implements: false,
                            });
                        }
                    }
                }
                _ => {}
            }
            if was_at_stmt && word != b"import" && word != b"export" {
                self.saw_non_import_stmt = true;
            }
        }

        self.regex_allowed = keyword_allows_regex(word);
        self.prev_tok = if self.regex_allowed || is_control_cond_kw(word) || is_decl_kw(word) {
            TokKind::Keyword
        } else {
            TokKind::Ident
        };
        self.prev_word = word;
        self.at_stmt_start = false;
        self.pending_ignore = false;
        Ok(())
    }

    fn record_binding_occurrence(&mut self, word: &'a [u8]) {
        if self.in_type_annotation || self.in_implements() {
            return;
        }

        let next_pos = self.skip_ws_peek(self.pos);
        let next_byte = self.bytes.get(next_pos).copied();

        // Object literal property key `{ Foo: val }`
        if self.scopes.last() == Some(&ScopeKind::Object)
            && next_byte == Some(b':')
            && matches!(self.prev_tok, TokKind::LBrace | TokKind::Comma)
        {
            return;
        }

        // Class field or method declaration name inside class body
        if self.scopes.last() == Some(&ScopeKind::ClassBody) && self.at_stmt_start {
            return;
        }

        // Single-param arrow `Foo => ...`
        if next_byte == Some(b'=') && self.bytes.get(next_pos + 1) == Some(&b'>') {
            if let Some(st) = self.bindings.get_mut(word) {
                st.shadowed = true;
            }
            return;
        }

        // Parenthesized arrow param `(Foo) => ...` or `(Foo: T) => ...`
        if !self.paren_stack.is_empty() {
            if next_byte == Some(b':')
                || (self.paren_stack.last().map(|(kind, _)| *kind) == Some(ParenKind::Params)
                    && matches!(self.prev_tok, TokKind::LParen | TokKind::Comma))
            {
                if let Some(st) = self.bindings.get_mut(word) {
                    st.shadowed = true;
                }
                return;
            }
            if next_byte == Some(b')') {
                let after_rp = self.skip_ws_peek(next_pos + 1);
                if self.bytes.get(after_rp) == Some(&b'=')
                    && self.bytes.get(after_rp + 1) == Some(&b'>')
                {
                    if let Some(st) = self.bindings.get_mut(word) {
                        st.shadowed = true;
                    }
                    return;
                }
            }
        }

        // Local declaration shadowing (`const Foo`, `const { Foo } = ...`, `function Foo`, `class Foo`, `catch (Foo)`)
        if self.in_var_decl_lhs
            || matches!(
                self.prev_word,
                b"const" | b"let" | b"var" | b"function" | b"class" | b"catch"
            )
        {
            if let Some(st) = self.bindings.get_mut(word) {
                st.shadowed = true;
            }
            return;
        }

        // Potential generic type argument `fn<Foo>(...)`
        if self.prev_tok == TokKind::Lt {
            if let Some(st) = self.bindings.get_mut(word) {
                st.ambiguous = true;
            }
            return;
        }

        if let Some(st) = self.bindings.get_mut(word) {
            st.used_as_value = true;
        }
    }

    #[inline]
    fn skip_ws_peek(&self, mut i: usize) -> usize {
        while i < self.bytes.len() && is_ws(self.bytes[i]) {
            i += 1;
        }
        i
    }

    #[inline]
    fn peek_non_ws_byte(&self) -> Option<u8> {
        self.bytes.get(self.skip_ws_peek(self.pos)).copied()
    }

    fn peek_next_code_byte(&self) -> Option<u8> {
        let bytes = self.bytes;
        let len = bytes.len();
        let mut i = self.pos;
        while i < len {
            let b = bytes[i];
            if is_ws(b) {
                i += 1;
                continue;
            }
            if b == b'/' && i + 1 < len {
                if bytes[i + 1] == b'/' {
                    match memchr(b'\n', &bytes[i + 2..]) {
                        Some(rel) => i = i + 2 + rel + 1,
                        None => return None,
                    }
                    continue;
                }
                if bytes[i + 1] == b'*' {
                    let mut j = i + 2;
                    let mut closed = false;
                    while j < len {
                        match memchr(b'*', &bytes[j..]) {
                            Some(rel) => {
                                let star = j + rel;
                                if star + 1 < len && bytes[star + 1] == b'/' {
                                    i = star + 2;
                                    closed = true;
                                    break;
                                }
                                j = star + 1;
                            }
                            None => return None,
                        }
                    }
                    if !closed {
                        return None;
                    }
                    continue;
                }
            }
            return Some(b);
        }
        None
    }

    fn try_parse_call_dep(&mut self, kind: DependencyKind, ignored: bool) -> Result<bool, ()> {
        let saved_pos = self.pos;
        self.pos += 1;
        self.skip_ws_and_comments()?;
        if self.pos < self.bytes.len()
            && (self.bytes[self.pos] == b'\'' || self.bytes[self.pos] == b'"')
        {
            if let Ok(spec) = self.parse_string_literal() {
                self.skip_ws_and_comments()?;
                if self.pos < self.bytes.len()
                    && (self.bytes[self.pos] == b')' || self.bytes[self.pos] == b',')
                {
                    if !ignored && !(kind == DependencyKind::DynamicImport && self.skip_dynamic_imports)
                    {
                        self.deps.push(RawDep {
                            request: spec,
                            kind,
                        });
                        self.dep_keep.push(true);
                    }
                    if self.bytes[self.pos] == b')' {
                        self.pos += 1;
                        self.finish_expr_tok(TokKind::RParen);
                    } else {
                        self.paren_stack
                            .push((ParenKind::Normal, self.scopes.len()));
                        self.pos += 1;
                        self.prev_tok = TokKind::Comma;
                        self.prev_word = b"";
                        self.regex_allowed = true;
                        self.at_stmt_start = false;
                        self.pending_ignore = false;
                    }
                    return Ok(true);
                }
            }
        }
        self.pos = saved_pos;
        self.prev_tok = TokKind::Ident;
        self.prev_word = b"";
        self.regex_allowed = false;
        self.at_stmt_start = false;
        self.pending_ignore = false;
        Ok(false)
    }

    fn parse_import_decl(&mut self, ignored: bool) -> Result<(), ()> {
        if self.do_transform && self.saw_non_import_stmt {
            return Err(());
        }
        if self.pos >= self.bytes.len() {
            return Err(());
        }

        let mut is_type_only = false;
        let mut local_bindings: Vec<&'a [u8]> = Vec::new();

        let b = self.bytes[self.pos];
        if b == b'\'' || b == b'"' {
            let spec = self.parse_string_literal()?;
            if !ignored {
                self.deps.push(RawDep {
                    request: spec,
                    kind: DependencyKind::StaticImport,
                });
                self.dep_keep.push(true);
            }
            self.finish_import_or_export_stmt();
            return Ok(());
        }

        if self.peek_word_is(b"type") {
            let saved = self.pos;
            self.pos += 4;
            self.skip_ws_and_comments()?;
            let next_is_from_or_comma_or_eq = self.peek_word_is(b"from")
                || self.bytes.get(self.pos) == Some(&b',')
                || self.bytes.get(self.pos) == Some(&b'=');
            if !next_is_from_or_comma_or_eq {
                is_type_only = true;
            } else {
                self.pos = saved;
            }
        }

        let mut had_any_specifier = false;
        let mut had_value_specifier = false;

        loop {
            self.skip_ws_and_comments()?;
            if self.pos >= self.bytes.len() {
                return Err(());
            }
            let ch = self.bytes[self.pos];

            if ch == b'*' {
                self.pos += 1;
                self.skip_ws_and_comments()?;
                if !self.consume_word(b"as") {
                    return Err(());
                }
                self.skip_ws_and_comments()?;
                let ns = self.read_ident()?;
                had_any_specifier = true;
                if !is_type_only {
                    had_value_specifier = true;
                    local_bindings.push(ns);
                }
            } else if ch == b'{' {
                self.pos += 1;
                let mut named_count = 0usize;
                loop {
                    self.skip_ws_and_comments()?;
                    if self.pos >= self.bytes.len() {
                        return Err(());
                    }
                    if self.bytes[self.pos] == b'}' {
                        self.pos += 1;
                        break;
                    }
                    let mut spec_is_type = is_type_only;
                    let first_is_str =
                        self.bytes[self.pos] == b'\'' || self.bytes[self.pos] == b'"';
                    let first_word = if first_is_str {
                        self.skip_string(self.bytes[self.pos])?;
                        b"" as &[u8]
                    } else {
                        self.read_ident()?
                    };

                    self.skip_ws_and_comments()?;
                    let mut local_name = first_word;

                    if !first_is_str
                        && first_word == b"type"
                        && self.pos < self.bytes.len()
                        && self.bytes[self.pos] != b','
                        && self.bytes[self.pos] != b'}'
                        && !self.peek_word_is(b"as")
                    {
                        spec_is_type = true;
                        if self.bytes[self.pos] == b'\'' || self.bytes[self.pos] == b'"' {
                            self.skip_string(self.bytes[self.pos])?;
                            local_name = b"";
                        } else {
                            local_name = self.read_ident()?;
                        }
                        self.skip_ws_and_comments()?;
                    }

                    if self.consume_word(b"as") {
                        self.skip_ws_and_comments()?;
                        local_name = self.read_ident()?;
                        self.skip_ws_and_comments()?;
                    }

                    named_count += 1;
                    had_any_specifier = true;
                    if !spec_is_type {
                        had_value_specifier = true;
                        if !local_name.is_empty() {
                            local_bindings.push(local_name);
                        }
                    }

                    if self.pos < self.bytes.len() && self.bytes[self.pos] == b',' {
                        self.pos += 1;
                    } else if self.pos < self.bytes.len() && self.bytes[self.pos] == b'}' {
                        self.pos += 1;
                        break;
                    } else {
                        return Err(());
                    }
                }
                if named_count == 0 && !had_any_specifier && self.do_transform {
                    return Err(());
                }
            } else if is_ident_start(ch) {
                let default_ident = self.read_ident()?;
                self.skip_ws_and_comments()?;
                if self.pos < self.bytes.len() && self.bytes[self.pos] == b'=' {
                    return Err(());
                }
                had_any_specifier = true;
                if !is_type_only {
                    had_value_specifier = true;
                    local_bindings.push(default_ident);
                }
            } else {
                return Err(());
            }

            self.skip_ws_and_comments()?;
            if self.pos < self.bytes.len() && self.bytes[self.pos] == b',' {
                self.pos += 1;
                continue;
            }
            break;
        }

        if !self.consume_word(b"from") {
            return Err(());
        }
        self.skip_ws_and_comments()?;
        let spec = self.parse_string_literal()?;

        if !ignored {
            if self.do_transform {
                if is_type_only || (had_any_specifier && !had_value_specifier) {
                    // Explicit type-only import -> elided
                } else if !had_any_specifier {
                    self.deps.push(RawDep {
                        request: spec,
                        kind: DependencyKind::StaticImport,
                    });
                    self.dep_keep.push(true);
                } else {
                    let dep_idx = self.deps.len();
                    self.deps.push(RawDep {
                        request: spec,
                        kind: DependencyKind::StaticImport,
                    });
                    self.dep_keep.push(false);
                    for &b_name in &local_bindings {
                        if let Some(&fb) = b_name.first() {
                            self.binding_first_byte[fb as usize] = true;
                        }
                        self.bindings.entry(b_name).or_insert(BindingState {
                            used_as_value: false,
                            shadowed: false,
                            ambiguous: false,
                        });
                    }
                    self.pending_imports.push(PendingImport {
                        dep_idx,
                        bindings: local_bindings,
                    });
                }
            } else {
                self.deps.push(RawDep {
                    request: spec,
                    kind: DependencyKind::StaticImport,
                });
                self.dep_keep.push(true);
            }
        }

        self.finish_import_or_export_stmt();
        Ok(())
    }

    fn try_parse_export(&mut self, ignored: bool) -> Result<bool, ()> {
        let saved = self.pos;
        self.skip_ws_and_comments()?;
        if self.pos >= self.bytes.len() {
            return Ok(false);
        }

        let mut is_type_only = false;
        if self.peek_word_is(b"type") {
            let save2 = self.pos;
            self.pos += 4;
            self.skip_ws_and_comments()?;
            if self.pos < self.bytes.len()
                && (self.bytes[self.pos] == b'*' || self.bytes[self.pos] == b'{')
            {
                is_type_only = true;
            } else {
                self.pos = save2;
                return Ok(false);
            }
        }

        let ch = self.bytes[self.pos];
        if ch == b'*' {
            self.pos += 1;
            self.skip_ws_and_comments()?;
            if self.consume_word(b"as") {
                self.skip_ws_and_comments()?;
                let _ = self.read_ident()?;
                self.skip_ws_and_comments()?;
            }
            if !self.consume_word(b"from") {
                return Err(());
            }
            self.skip_ws_and_comments()?;
            let spec = self.parse_string_literal()?;
            if !ignored && !(self.do_transform && is_type_only) {
                self.deps.push(RawDep {
                    request: spec,
                    kind: DependencyKind::StaticExport,
                });
                self.dep_keep.push(true);
            }
            self.finish_import_or_export_stmt();
            return Ok(true);
        }

        if ch == b'{' {
            self.pos += 1;
            let mut local_value_exports: Vec<&'a [u8]> = Vec::new();
            let mut had_any_spec = false;
            let mut had_value_spec = false;

            loop {
                self.skip_ws_and_comments()?;
                if self.pos >= self.bytes.len() {
                    return Err(());
                }
                if self.bytes[self.pos] == b'}' {
                    self.pos += 1;
                    break;
                }
                let mut spec_is_type = is_type_only;
                let first_is_str =
                    self.bytes[self.pos] == b'\'' || self.bytes[self.pos] == b'"';
                let mut orig_name = if first_is_str {
                    self.skip_string(self.bytes[self.pos])?;
                    b"" as &[u8]
                } else {
                    self.read_ident()?
                };
                self.skip_ws_and_comments()?;

                if !first_is_str
                    && orig_name == b"type"
                    && self.pos < self.bytes.len()
                    && self.bytes[self.pos] != b','
                    && self.bytes[self.pos] != b'}'
                    && !self.peek_word_is(b"as")
                {
                    spec_is_type = true;
                    if self.bytes[self.pos] == b'\'' || self.bytes[self.pos] == b'"' {
                        self.skip_string(self.bytes[self.pos])?;
                        orig_name = b"";
                    } else {
                        orig_name = self.read_ident()?;
                    }
                    self.skip_ws_and_comments()?;
                }

                if self.consume_word(b"as") {
                    self.skip_ws_and_comments()?;
                    if self.bytes[self.pos] == b'\'' || self.bytes[self.pos] == b'"' {
                        self.skip_string(self.bytes[self.pos])?;
                    } else {
                        let _ = self.read_ident()?;
                    }
                    self.skip_ws_and_comments()?;
                }

                had_any_spec = true;
                if !spec_is_type {
                    had_value_spec = true;
                    if !orig_name.is_empty() {
                        local_value_exports.push(orig_name);
                    }
                }

                if self.pos < self.bytes.len() && self.bytes[self.pos] == b',' {
                    self.pos += 1;
                } else if self.pos < self.bytes.len() && self.bytes[self.pos] == b'}' {
                    self.pos += 1;
                    break;
                } else {
                    return Err(());
                }
            }

            self.skip_ws_and_comments()?;
            if self.consume_word(b"from") {
                self.skip_ws_and_comments()?;
                let spec = self.parse_string_literal()?;
                if !ignored
                    && !(self.do_transform
                        && (is_type_only || (had_any_spec && !had_value_spec)))
                {
                    self.deps.push(RawDep {
                        request: spec,
                        kind: DependencyKind::StaticExport,
                    });
                    self.dep_keep.push(true);
                }
            } else if self.do_transform {
                for name in local_value_exports {
                    if let Some(st) = self.bindings.get_mut(name) {
                        st.used_as_value = true;
                    }
                }
            }

            self.finish_import_or_export_stmt();
            return Ok(true);
        }

        self.pos = saved;
        Ok(false)
    }

    fn finish_import_or_export_stmt(&mut self) {
        self.prev_tok = TokKind::String;
        self.prev_word = b"";
        self.regex_allowed = false;
        self.at_stmt_start = false;
        self.pending_ignore = false;
        self.stmt_has_ignore = false;
        let saved = self.pos;
        if self.skip_ws_and_comments().is_ok() {
            if self.peek_word_is(b"with") || self.peek_word_is(b"assert") {
                self.pos = saved;
                return;
            }
            if self.pos < self.bytes.len() && self.bytes[self.pos] == b';' {
                self.pos += 1;
                self.prev_tok = TokKind::Semi;
                self.regex_allowed = true;
                self.at_stmt_start = true;
            } else {
                self.pos = saved;
            }
        } else {
            self.pos = saved;
        }
    }

    #[inline]
    fn peek_word_is(&self, kw: &[u8]) -> bool {
        let len = kw.len();
        self.bytes[self.pos..].starts_with(kw)
            && (self.pos + len == self.bytes.len() || !is_ident_continue(self.bytes[self.pos + len]))
    }

    #[inline]
    fn consume_word(&mut self, kw: &[u8]) -> bool {
        if self.peek_word_is(kw) {
            self.pos += kw.len();
            true
        } else {
            false
        }
    }

    #[inline]
    fn read_ident(&mut self) -> Result<&'a [u8], ()> {
        if self.pos >= self.bytes.len() || !is_ident_start(self.bytes[self.pos]) {
            return Err(());
        }
        let start = self.pos;
        self.pos += 1;
        while self.pos < self.bytes.len() && is_ident_continue(self.bytes[self.pos]) {
            self.pos += 1;
        }
        Ok(&self.bytes[start..self.pos])
    }

    fn skip_ts_interface(&mut self) -> Result<(), ()> {
        while self.pos < self.bytes.len() {
            self.skip_ws_and_comments()?;
            if self.pos >= self.bytes.len() {
                return Err(());
            }
            let b = self.bytes[self.pos];
            if b == b'{' {
                self.pos += 1;
                let mut depth = 1usize;
                while self.pos < self.bytes.len() && depth > 0 {
                    self.skip_ws_and_comments()?;
                    if self.pos >= self.bytes.len() {
                        return Err(());
                    }
                    let ch = self.bytes[self.pos];
                    if ch == b'\'' || ch == b'"' {
                        self.skip_string(ch)?;
                    } else if ch == b'`' {
                        self.pos += 1;
                        self.skip_simple_template()?;
                    } else if ch == b'{' {
                        depth += 1;
                        self.pos += 1;
                    } else if ch == b'}' {
                        depth -= 1;
                        self.pos += 1;
                    } else {
                        self.pos += 1;
                    }
                }
                self.prev_tok = TokKind::RBrace;
                self.prev_word = b"";
                self.regex_allowed = true;
                self.at_stmt_start = true;
                self.pending_ignore = false;
                self.stmt_has_ignore = false;
                return Ok(());
            } else if b == b'\'' || b == b'"' {
                self.skip_string(b)?;
            } else {
                self.pos += 1;
            }
        }
        Err(())
    }

    fn skip_ts_type_alias(&mut self) -> Result<(), ()> {
        let mut angle = 0usize;
        let mut saw_eq = false;
        let mut prev_continues_rhs = false;
        let mut p_depth = 0usize;
        let mut b_depth = 0usize;
        let mut k_depth = 0usize;

        while self.pos < self.bytes.len() {
            self.skip_ws_and_comments()?;
            if self.pos >= self.bytes.len() {
                break;
            }
            if saw_eq
                && !prev_continues_rhs
                && self.saw_newline
                && p_depth == 0
                && b_depth == 0
                && k_depth == 0
                && angle == 0
            {
                let nb = self.bytes[self.pos];
                if !matches!(nb, b'|' | b'&' | b'?' | b':' | b'.' | b'[' | b'<')
                    && !self.peek_word_is(b"extends")
                    && !self.peek_word_is(b"is")
                {
                    break;
                }
            }
            let ch = self.bytes[self.pos];
            if ch == b'\'' || ch == b'"' {
                self.skip_string(ch)?;
                prev_continues_rhs = false;
                continue;
            }
            if ch == b'`' {
                self.pos += 1;
                self.skip_simple_template()?;
                prev_continues_rhs = false;
                continue;
            }
            if ch == b';' && p_depth == 0 && b_depth == 0 && k_depth == 0 && angle == 0 {
                self.pos += 1;
                break;
            }
            if ch == b'=' {
                if self.pos + 1 < self.bytes.len() && self.bytes[self.pos + 1] == b'>' {
                    self.pos += 2;
                    prev_continues_rhs = true;
                    continue;
                }
                if !saw_eq && p_depth == 0 && b_depth == 0 && k_depth == 0 && angle == 0 {
                    saw_eq = true;
                    prev_continues_rhs = true;
                }
                self.pos += 1;
                continue;
            }
            if is_ident_start(ch) {
                let start = self.pos;
                self.pos += 1;
                while self.pos < self.bytes.len() && is_ident_continue(self.bytes[self.pos]) {
                    self.pos += 1;
                }
                let word = &self.bytes[start..self.pos];
                prev_continues_rhs = matches!(
                    word,
                    b"extends"
                        | b"infer"
                        | b"keyof"
                        | b"readonly"
                        | b"typeof"
                        | b"unique"
                        | b"is"
                        | b"asserts"
                        | b"in"
                        | b"new"
                );
                continue;
            }
            match ch {
                b'(' => {
                    p_depth += 1;
                    prev_continues_rhs = false;
                }
                b')' => {
                    p_depth = p_depth.saturating_sub(1);
                    prev_continues_rhs = false;
                }
                b'{' => {
                    b_depth += 1;
                    prev_continues_rhs = false;
                }
                b'}' => {
                    b_depth = b_depth.saturating_sub(1);
                    prev_continues_rhs = false;
                }
                b'[' => {
                    k_depth += 1;
                    prev_continues_rhs = false;
                }
                b']' => {
                    k_depth = k_depth.saturating_sub(1);
                    prev_continues_rhs = false;
                }
                b'<' => {
                    angle += 1;
                    prev_continues_rhs = false;
                }
                b'>' => {
                    angle = angle.saturating_sub(1);
                    prev_continues_rhs = false;
                }
                b'|' | b'&' | b'?' | b':' | b'.' => {
                    prev_continues_rhs = true;
                }
                _ => {
                    prev_continues_rhs = false;
                }
            }
            self.pos += 1;
        }

        self.prev_tok = TokKind::Semi;
        self.prev_word = b"";
        self.regex_allowed = true;
        self.at_stmt_start = true;
        self.pending_ignore = false;
        self.stmt_has_ignore = false;
        Ok(())
    }

    fn skip_simple_template(&mut self) -> Result<(), ()> {
        let mut brace = 0usize;
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b == b'\\' {
                self.pos += 2;
            } else if b == b'`' && brace == 0 {
                self.pos += 1;
                return Ok(());
            } else if b == b'$' && self.pos + 1 < self.bytes.len() && self.bytes[self.pos + 1] == b'{'
            {
                brace += 1;
                self.pos += 2;
            } else if b == b'{' && brace > 0 {
                brace += 1;
                self.pos += 1;
            } else if b == b'}' && brace > 0 {
                brace -= 1;
                self.pos += 1;
            } else {
                self.pos += 1;
            }
        }
        Err(())
    }

    fn handle_punct(&mut self, b: u8) -> Result<(), ()> {
        let bytes = self.bytes;
        let len = bytes.len();

        if self.in_type_annotation && self.current_depth() == self.type_annot_depth {
            if self.type_annot_angle_depth > 0 && matches!(b, b';' | b')' | b']' | b'}') {
                // An unclosed `<` hit an enclosing delimiter (e.g. `if (x as number < MAX)`).
                // Fall back to SWC if pending imports exist so nothing after `<` was skipped.
                if self.do_transform && !self.pending_imports.is_empty() {
                    return Err(());
                }
                self.exit_type_annotation();
            } else if self.type_annot_angle_depth == 0 {
                match b {
                    b';' | b',' | b')' | b']' | b'}' => {
                        self.exit_type_annotation();
                    }
                    b'=' => {
                        if self.pos + 1 < len && bytes[self.pos + 1] == b'>' {
                            if self.type_annot_mode == TypeAnnotMode::Return {
                                self.exit_type_annotation();
                            }
                        } else {
                            self.exit_type_annotation();
                        }
                    }
                    b'{' => {
                        if self.type_annot_mode == TypeAnnotMode::Return
                            && self.prev_tok != TokKind::Colon
                        {
                            self.exit_type_annotation();
                        }
                    }
                    b'+' | b'-' | b'*' | b'/' | b'%' | b'^' => {
                        self.exit_type_annotation();
                    }
                    b'?' if self.pos + 1 < len
                        && (bytes[self.pos + 1] == b'?' || bytes[self.pos + 1] == b'.') =>
                    {
                        self.exit_type_annotation();
                    }
                    b'!' if self.pos + 1 < len && bytes[self.pos + 1] == b'=' => {
                        self.exit_type_annotation();
                    }
                    b'&' if self.pos + 1 < len && bytes[self.pos + 1] == b'&' => {
                        self.exit_type_annotation();
                    }
                    b'|' if self.pos + 1 < len && bytes[self.pos + 1] == b'|' => {
                        self.exit_type_annotation();
                    }
                    _ => {}
                }
            }
        }

        match b {
            b'/' => {
                if self.regex_allowed {
                    self.skip_regex()?;
                    self.finish_expr_tok(TokKind::Regex);
                } else {
                    self.pos += 1;
                    if self.pos < len && bytes[self.pos] == b'=' {
                        self.pos += 1;
                    }
                    self.prev_tok = TokKind::OtherPunct;
                    self.prev_word = b"";
                    self.regex_allowed = true;
                    self.at_stmt_start = false;
                    self.pending_ignore = false;
                }
            }
            b'<' => {
                if !self.in_type_annotation && self.at_class_header_depth() {
                    self.in_type_annotation = true;
                    self.type_annot_depth = self.current_depth();
                    self.type_annot_mode = TypeAnnotMode::AngleOnly;
                    self.type_annot_angle_depth = 1;
                } else {
                    if !self.in_type_annotation && self.regex_allowed {
                        if !self.allow_jsx {
                            // Let SWC distinguish a type assertion from generic syntax.
                            return Err(());
                        }
                        if self.try_scan_jsx_open_tag()? {
                            return Ok(());
                        }
                    }
                    if self.in_type_annotation && self.current_depth() == self.type_annot_depth {
                        self.type_annot_angle_depth += 1;
                    }
                }
                self.pos += 1;
                self.prev_tok = TokKind::Lt;
                self.prev_word = b"";
                self.regex_allowed = true;
                self.at_stmt_start = false;
                self.pending_ignore = false;
            }
            b'>' => {
                if self.in_type_annotation
                    && self.current_depth() == self.type_annot_depth
                    && self.type_annot_angle_depth > 0
                {
                    self.type_annot_angle_depth -= 1;
                    if self.type_annot_angle_depth == 0
                        && self.type_annot_mode == TypeAnnotMode::AngleOnly
                    {
                        self.exit_type_annotation();
                    }
                }
                self.pos += 1;
                self.prev_tok = TokKind::Gt;
                self.prev_word = b"";
                self.regex_allowed = true;
                self.at_stmt_start = false;
                self.pending_ignore = false;
            }
            b'(' => {
                let kind = if is_control_cond_kw(self.prev_word) {
                    ParenKind::ControlCond
                } else if self.expect_param_list {
                    self.expect_param_list = false;
                    ParenKind::Params
                } else {
                    ParenKind::Normal
                };
                self.paren_stack.push((kind, self.scopes.len()));
                self.pos += 1;
                self.prev_tok = TokKind::LParen;
                self.prev_word = b"";
                self.regex_allowed = true;
                self.at_stmt_start = false;
                self.pending_ignore = false;
            }
            b')' => {
                let (popped, _) = self.paren_stack.pop().ok_or(())?;
                self.pos += 1;
                self.prev_tok = TokKind::RParen;
                self.prev_word = b"";
                self.regex_allowed = popped == ParenKind::ControlCond;
                self.at_stmt_start = false;
                self.pending_ignore = false;
            }
            b'{' => {
                let kind = if self.in_type_annotation {
                    ScopeKind::TypeBody
                } else if self.at_class_header_depth() && self.prev_word != b"extends" {
                    self.class_headers.pop();
                    ScopeKind::ClassBody
                } else if (self.scopes.last() == Some(&ScopeKind::JsxExpr)
                    && self.prev_tok == TokKind::LBrace)
                    || matches!(
                        self.prev_tok,
                        TokKind::Assign
                            | TokKind::LParen
                            | TokKind::LBracket
                            | TokKind::Comma
                            | TokKind::Colon
                            | TokKind::Question
                            | TokKind::OtherPunct
                    )
                    || matches!(self.prev_word, b"return" | b"default" | b"extends")
                {
                    ScopeKind::Object
                } else {
                    ScopeKind::Block
                };
                self.scopes.push(kind);
                self.pos += 1;
                self.prev_tok = TokKind::LBrace;
                self.prev_word = b"";
                self.regex_allowed = true;
                self.at_stmt_start = matches!(kind, ScopeKind::Block | ScopeKind::ClassBody);
                self.pending_ignore = false;
                if matches!(kind, ScopeKind::Block | ScopeKind::ClassBody) {
                    self.stmt_has_ignore = false;
                }
            }
            b'}' => {
                let popped = self.scopes.pop().ok_or(())?;
                if popped == ScopeKind::JsxElement {
                    return Err(());
                }
                self.pos += 1;
                if popped == ScopeKind::TemplateExpr {
                    self.scan_template_tail()?;
                    return Ok(());
                }
                if popped == ScopeKind::JsxExpr {
                    self.prev_tok = TokKind::RBrace;
                    self.prev_word = b"";
                    self.regex_allowed = false;
                    self.at_stmt_start = false;
                    self.pending_ignore = false;
                    return Ok(());
                }
                let is_block = matches!(popped, ScopeKind::Block | ScopeKind::ClassBody);
                self.prev_tok = TokKind::RBrace;
                self.prev_word = b"";
                self.regex_allowed = is_block;
                self.at_stmt_start = is_block;
                self.pending_ignore = false;
                self.stmt_has_ignore = false;
                if is_block {
                    self.in_var_decl_lhs = false;
                }
            }
            b'[' => {
                self.bracket_depth += 1;
                self.pos += 1;
                self.prev_tok = TokKind::LBracket;
                self.prev_word = b"";
                self.regex_allowed = true;
                self.at_stmt_start = false;
                self.pending_ignore = false;
            }
            b']' => {
                if self.bracket_depth == 0 {
                    return Err(());
                }
                self.bracket_depth -= 1;
                self.pos += 1;
                self.prev_tok = TokKind::RBracket;
                self.prev_word = b"";
                self.regex_allowed = false;
                self.at_stmt_start = false;
                self.pending_ignore = false;
            }
            b'.' => {
                if self.pos + 2 < len && bytes[self.pos + 1] == b'.' && bytes[self.pos + 2] == b'.' {
                    self.pos += 3;
                    self.prev_tok = TokKind::OtherPunct;
                    self.regex_allowed = true;
                } else {
                    self.pos += 1;
                    self.prev_tok = TokKind::Dot;
                    self.regex_allowed = false;
                }
                self.prev_word = b"";
                self.at_stmt_start = false;
                self.pending_ignore = false;
            }
            b'?' => {
                if self.pos + 1 < len && bytes[self.pos + 1] == b'.' {
                    self.pos += 2;
                    self.prev_tok = TokKind::Dot;
                    self.regex_allowed = false;
                } else if self.pos + 1 < len && bytes[self.pos + 1] == b'?' {
                    self.pos += 2;
                    self.prev_tok = TokKind::OtherPunct;
                    self.regex_allowed = true;
                } else {
                    self.pos += 1;
                    let nb = self.peek_non_ws_byte();
                    if nb != Some(b':') && nb != Some(b',') && nb != Some(b')') {
                        self.ternary_depths.push(self.current_depth());
                    }
                    self.prev_tok = TokKind::Question;
                    self.regex_allowed = true;
                }
                self.prev_word = b"";
                self.at_stmt_start = false;
                self.pending_ignore = false;
            }
            b':' => {
                self.pos += 1;
                // Colons inside a branch's object/JSX expression must not
                // consume the enclosing conditional's question mark.
                if self.ternary_depths.last() == Some(&self.current_depth()) {
                    self.ternary_depths.pop();
                } else if self.do_transform && !self.in_type_annotation {
                    let is_obj_brace = self.scopes.last() == Some(&ScopeKind::Object);
                    let is_class_field = self.scopes.last() == Some(&ScopeKind::ClassBody);
                    let is_return = self.prev_tok == TokKind::RParen;
                    let is_var_or_param = (self.in_var_decl_lhs
                        || is_class_field
                        || matches!(
                            self.paren_stack.last(),
                            Some(&(ParenKind::Params | ParenKind::Normal, scope_depth))
                                if scope_depth == self.scopes.len()
                        ))
                        && !is_obj_brace
                        && matches!(
                            self.prev_tok,
                            TokKind::Ident
                                | TokKind::Question
                                | TokKind::RBracket
                                | TokKind::RBrace
                        );
                    if is_return || is_var_or_param {
                        self.in_type_annotation = true;
                        self.type_annot_depth = self.current_depth();
                        self.type_annot_mode = if is_return {
                            TypeAnnotMode::Return
                        } else {
                            TypeAnnotMode::Normal
                        };
                        self.type_annot_angle_depth = 0;
                    }
                }
                self.prev_tok = TokKind::Colon;
                self.prev_word = b"";
                self.regex_allowed = true;
                self.at_stmt_start = false;
                self.pending_ignore = false;
            }
            b';' => {
                if !self.in_type_annotation && self.at_class_header_depth() {
                    return Err(());
                }
                self.pos += 1;
                self.prev_tok = TokKind::Semi;
                self.prev_word = b"";
                self.regex_allowed = true;
                self.at_stmt_start = true;
                self.pending_ignore = false;
                self.stmt_has_ignore = false;
                self.in_var_decl_lhs = false;
                let depth = self.current_depth();
                while self.ternary_depths.last() == Some(&depth) {
                    self.ternary_depths.pop();
                }
            }
            b',' => {
                self.pos += 1;
                self.prev_tok = TokKind::Comma;
                self.prev_word = b"";
                self.regex_allowed = true;
                self.at_stmt_start = false;
                self.pending_ignore = false;
            }
            b'=' => {
                if self.pos + 1 < len && bytes[self.pos + 1] == b'>' {
                    self.pos += 2;
                    self.prev_tok = TokKind::Arrow;
                    self.in_var_decl_lhs = false;
                } else if self.pos + 1 < len && bytes[self.pos + 1] == b'=' {
                    self.pos += 2;
                    if self.pos < len && bytes[self.pos] == b'=' {
                        self.pos += 1;
                    }
                    self.prev_tok = TokKind::OtherPunct;
                } else {
                    self.pos += 1;
                    self.prev_tok = TokKind::Assign;
                    self.in_var_decl_lhs = false;
                }
                self.prev_word = b"";
                self.regex_allowed = true;
                self.at_stmt_start = false;
                self.pending_ignore = false;
            }
            b'+' | b'-' => {
                if self.pos + 1 < len && bytes[self.pos + 1] == b {
                    self.pos += 2;
                    self.prev_tok = TokKind::IncDec;
                    self.regex_allowed = false;
                } else {
                    self.pos += 1;
                    if self.pos < len && bytes[self.pos] == b'=' {
                        self.pos += 1;
                    }
                    self.prev_tok = TokKind::OtherPunct;
                    self.regex_allowed = true;
                }
                self.prev_word = b"";
                self.at_stmt_start = false;
                self.pending_ignore = false;
            }
            b'@' => {
                self.pos += 1;
                self.prev_tok = TokKind::At;
                self.prev_word = b"";
                self.regex_allowed = false;
                self.at_stmt_start = false;
                self.pending_ignore = false;
            }
            _ => {
                self.pos += 1;
                self.prev_tok = TokKind::OtherPunct;
                self.prev_word = b"";
                self.regex_allowed = true;
                self.at_stmt_start = false;
                self.pending_ignore = false;
            }
        }

        Ok(())
    }

    fn try_scan_jsx_open_tag(&mut self) -> Result<bool, ()> {
        let bytes = self.bytes;
        let len = bytes.len();
        let start = self.pos;
        if start + 1 >= len {
            return Ok(false);
        }

        let next = bytes[start + 1];
        if next == b'>' {
            self.pos = start + 2;
            self.scopes.push(ScopeKind::JsxElement);
            self.prev_tok = TokKind::Gt;
            self.prev_word = b"";
            self.regex_allowed = false;
            self.at_stmt_start = false;
            self.pending_ignore = false;
            return Ok(true);
        }

        if !is_ident_start(next) {
            return Ok(false);
        }

        let mut i = start + 1;
        let name_start = i;
        while i < len && is_ident_continue(bytes[i]) {
            i += 1;
        }
        let root_name = &bytes[name_start..i];
        let mut is_member_tag = false;
        while i < len && (bytes[i] == b'.' || bytes[i] == b'-' || bytes[i] == b':') {
            if bytes[i] == b'.' {
                is_member_tag = true;
            }
            i += 1;
            while i < len && is_ident_continue(bytes[i]) {
                i += 1;
            }
        }

        let ws_i = self.skip_ws_peek(i);
        if ws_i >= len {
            return Ok(false);
        }
        let after = bytes[ws_i];
        // Generic JSX `<Comp<T> ...>` -> fall back to SWC for 100% safety
        if after == b'<' {
            return Err(());
        }
        if after == b',' || after == b'=' {
            return Ok(false);
        }
        if bytes[ws_i..].starts_with(b"extends")
            && (ws_i + 7 == len || !is_ident_continue(bytes[ws_i + 7]))
        {
            return Ok(false);
        }
        if after != b'>' && after != b'/' && after != b'{' && !is_ident_start(after) {
            return Ok(false);
        }

        if self.do_transform && !self.bindings.is_empty() {
            let is_component = is_member_tag
                || root_name[0].is_ascii_uppercase()
                || root_name[0] == b'_'
                || root_name[0] == b'$';
            if is_component {
                if let Some(st) = self.bindings.get_mut(root_name) {
                    st.used_as_value = true;
                }
            }
        }

        self.pos = i;
        loop {
            self.skip_ws_and_comments()?;
            if self.pos >= len {
                return Err(());
            }
            let ch = bytes[self.pos];
            if ch == b'>' {
                self.pos += 1;
                self.scopes.push(ScopeKind::JsxElement);
                self.prev_tok = TokKind::Gt;
                self.prev_word = b"";
                self.regex_allowed = false;
                self.at_stmt_start = false;
                self.pending_ignore = false;
                return Ok(true);
            }
            if ch == b'/' && self.pos + 1 < len && bytes[self.pos + 1] == b'>' {
                self.pos += 2;
                self.finish_expr_tok(TokKind::Gt);
                return Ok(true);
            }
            if ch == b'\'' || ch == b'"' {
                self.skip_string(ch)?;
                continue;
            }
            if ch == b'{' {
                self.pos += 1;
                self.scan_jsx_embedded_expr()?;
                continue;
            }
            self.pos += 1;
        }
    }

    fn scan_jsx_children(&mut self) -> Result<(), ()> {
        let bytes = self.bytes;
        let len = bytes.len();
        while self.pos < len && self.scopes.last() == Some(&ScopeKind::JsxElement) {
            match memchr2(b'<', b'{', &bytes[self.pos..]) {
                Some(rel) => {
                    let idx = self.pos + rel;
                    self.pos = idx;
                    if bytes[idx] == b'{' {
                        self.pos += 1;
                        self.scopes.push(ScopeKind::JsxExpr);
                        self.prev_tok = TokKind::LBrace;
                        self.prev_word = b"";
                        self.regex_allowed = true;
                        self.at_stmt_start = false;
                        self.pending_ignore = false;
                        return Ok(());
                    } else if idx + 1 < len && bytes[idx + 1] == b'/' {
                        match memchr(b'>', &bytes[idx + 2..]) {
                            Some(gt) => {
                                self.pos = idx + 2 + gt + 1;
                                if self.scopes.pop() != Some(ScopeKind::JsxElement) {
                                    return Err(());
                                }
                                if self.scopes.last() != Some(&ScopeKind::JsxElement) {
                                    self.finish_expr_tok(TokKind::Gt);
                                    return Ok(());
                                }
                            }
                            None => return Err(()),
                        }
                    } else if !self.try_scan_jsx_open_tag()? {
                        return Err(());
                    }
                }
                None => return Err(()),
            }
        }
        Ok(())
    }

    fn scan_jsx_embedded_expr(&mut self) -> Result<(), ()> {
        let target_scope_len = self.scopes.len();
        self.scopes.push(ScopeKind::JsxExpr);
        self.prev_tok = TokKind::LBrace;
        self.prev_word = b"";
        self.regex_allowed = true;
        self.at_stmt_start = false;
        self.pending_ignore = false;

        while self.pos < self.bytes.len() && self.scopes.len() > target_scope_len {
            if self.scopes.last() == Some(&ScopeKind::JsxElement) {
                self.scan_jsx_children()?;
                continue;
            }
            self.skip_ws_and_comments()?;
            if self.pos >= self.bytes.len() {
                return Err(());
            }
            self.check_asi_after_newline()?;
            let b = self.bytes[self.pos];
            if b == b'\'' || b == b'"' {
                self.skip_string(b)?;
                self.finish_expr_tok(TokKind::String);
            } else if b == b'`' {
                self.pos += 1;
                self.scan_template_tail()?;
            } else if b.is_ascii_digit()
                || (b == b'.'
                    && self.pos + 1 < self.bytes.len()
                    && self.bytes[self.pos + 1].is_ascii_digit())
            {
                self.skip_number();
                self.finish_expr_tok(TokKind::Number);
            } else if is_ident_start(b) {
                let start = self.pos;
                self.pos += 1;
                while self.pos < self.bytes.len() && is_ident_continue(self.bytes[self.pos]) {
                    self.pos += 1;
                }
                let word = &self.bytes[start..self.pos];
                self.handle_word(word)?;
            } else {
                self.handle_punct(b)?;
            }
        }
        Ok(())
    }
}

fn unescape_simple_js_string(raw: &[u8]) -> Result<String, ()> {
    let mut out = String::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'\\' {
            if i + 1 >= raw.len() {
                return Err(());
            }
            match raw[i + 1] {
                b'\\' => out.push('\\'),
                b'\'' => out.push('\''),
                b'"' => out.push('"'),
                b'n' => out.push('\n'),
                b'r' => out.push('\r'),
                b't' => out.push('\t'),
                b'/' => out.push('/'),
                _ => return Err(()),
            }
            i += 2;
        } else if raw[i] < 0x80 {
            out.push(raw[i] as char);
            i += 1;
        } else {
            let s = std::str::from_utf8(&raw[i..]).map_err(|_| ())?;
            let ch = s.chars().next().ok_or(())?;
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scans_imports_exports_require_dynamic_and_ignores_fakes() {
        let code = r#"
// import 'fake-comment'
/* export * from 'fake-block' */
import './side';
import a, { b as c, type d } from './mod-a';
import type { OnlyType } from './types';
export * from './re1';
export { x as y } from './re2';
const s = "import 'fake-str'; require('fake-req')";
const r = /import 'fake-regex'\/g/gi;
const t = `tpl ${require('./in-tpl')} import 'fake-tpl'`;
const cjs = require('./cjs');
obj.require('./not-cjs');
export async function f() { return import('./dyn'); }
"#;
        let ScanOutcome::Deps(deps) = scan_dependencies(code, "a.ts", false, false, false) else {
            panic!("should not fallback");
        };
        let reqs: Vec<(&str, &DependencyKind)> = deps
            .iter()
            .map(|d| (d.request.as_ref(), &d.kind))
            .collect();
        assert_eq!(
            reqs,
            vec![
                ("./side", &DependencyKind::StaticImport),
                ("./mod-a", &DependencyKind::StaticImport),
                ("./types", &DependencyKind::StaticImport),
                ("./re1", &DependencyKind::StaticExport),
                ("./re2", &DependencyKind::StaticExport),
                ("./in-tpl", &DependencyKind::CommonJS),
                ("./cjs", &DependencyKind::CommonJS),
                ("./dyn", &DependencyKind::DynamicImport),
            ]
        );
    }

    #[test]
    fn transform_strips_explicit_and_implicit_type_imports() {
        let code = r#"
import './side-effect';
import type { OnlyType } from './types';
import { type InlineType, runtimeValue } from './mixed';
import { UnusedType } from './type-only-usage';

export const used: OnlyType | InlineType | UnusedType = runtimeValue;
"#;
        let ScanOutcome::Deps(deps) = scan_dependencies(code, "index.ts", true, false, false) else {
            panic!("should not fallback");
        };
        let reqs: Vec<&str> = deps.iter().map(|d| d.request.as_ref()).collect();
        assert_eq!(reqs, vec!["./side-effect", "./mixed"]);
    }

    #[test]
    fn handles_dpdm_ignore_comments() {
        let code = r#"
/* @dpdm-ignore */
import './cycle-b';

// @dpdm-ignore
const dep = require('../../shared/src/dep');

/* @dpdm-ignore */
export * from '../../ui/src';

export async function load() {
  // @dpdm-ignore
  return import('../../ui/src');
}
"#;
        let ScanOutcome::Deps(deps) = scan_dependencies(code, "index.ts", false, false, true) else {
            panic!("should not fallback");
        };
        assert!(deps.is_empty(), "got: {:?}", deps);

        let ScanOutcome::Deps(kept_deps) =
            scan_dependencies(code, "index.ts", false, false, false)
        else {
            panic!("should not fallback");
        };
        let kept_reqs: Vec<&str> = kept_deps.iter().map(|d| d.request.as_ref()).collect();
        assert_eq!(
            kept_reqs,
            vec![
                "./cycle-b",
                "../../shared/src/dep",
                "../../ui/src",
                "../../ui/src"
            ]
        );
    }

    #[test]
    fn handles_tsx_nested_objects_blocks_and_apostrophes() {
        let code = r#"
import { UsedComp } from './comp';
import { OnlyPropType } from './prop-type';

export function Page(props: OnlyPropType) {
  return (
    <div style={{ color: 'red', padding: 4 }}>
      <p>Don't break on apostrophe or / slash or import 'fake'</p>
      {(() => {
        const obj = { a: 1 };
        return <UsedComp title="It's fine" data={obj} />;
      })()}
    </div>
  );
}
"#;
        let ScanOutcome::Deps(deps) = scan_dependencies(code, "page.tsx", true, false, false) else {
            panic!("should not fallback");
        };
        let reqs: Vec<&str> = deps.iter().map(|d| d.request.as_ref()).collect();
        assert_eq!(reqs, vec!["./comp"]);
    }

    #[test]
    fn transform_keeps_value_import_in_jsx_attribute_object() {
        let code = r#"
import { cssVar } from './styles';
export const Example = () => (
    <div style={{ background: cssVar.colorBgLayout }} />
);
"#;
        let ScanOutcome::Deps(deps) = scan_dependencies(code, "example.tsx", true, false, false) else {
            panic!("should not fallback");
        };
        assert_eq!(deps.len(), 1);
        assert_eq!(deps[0].request, "./styles");
    }

    #[test]
    fn transform_keeps_value_import_in_conditional_with_object_branch() {
        let code = r#"
import { rulesToFieldProps, type Rule } from './rules';
export const Example = (ignore: boolean) => (
    <div>{(() => {
        const { required } = ignore
            ? { required: undefined }
            : rulesToFieldProps();
        return required;
    })()}</div>
);
"#;
        let ScanOutcome::Deps(deps) = scan_dependencies(code, "example.tsx", true, false, false) else {
            panic!("should not fallback");
        };
        assert_eq!(deps.len(), 1);
        assert_eq!(deps[0].request, "./rules");
    }

    #[test]
    fn transform_keeps_jsx_component_used_in_switch_case_inside_callback() {
        let code = r#"
import State from './state';

const Kind = { Auth: 'auth' };
const wrap = (fn: (s: string) => unknown) => fn;

export const guide = wrap((kind) => {
  switch (kind) {
    case Kind.Auth: {
      return <State />;
    }
    default:
      return null;
  }
});
"#;
        let ScanOutcome::Deps(deps) = scan_dependencies(code, "entry.tsx", true, false, false) else {
            panic!("should not fallback");
        };
        let reqs: Vec<(&str, &DependencyKind)> =
            deps.iter().map(|d| (d.request.as_ref(), &d.kind)).collect();
        assert_eq!(reqs, vec![("./state", &DependencyKind::StaticImport)]);
    }

    #[test]
    fn transform_defers_ambiguous_typeof_import_to_swc() {
        let ScanOutcome::Deps(type_deps) =
            scan_dependencies("type T = typeof import('./types');", "example.ts", true, false, false)
        else {
            panic!("type alias should be skipped directly without fallback");
        };
        assert!(type_deps.is_empty());

        assert!(matches!(
            scan_dependencies(
                "export const result = typeof import('./runtime');",
                "example.ts",
                true,
                false,
                false
            ),
            ScanOutcome::FallbackToSwc
        ));

        // Without -T, type-position `typeof import(...)` and `import(...)` queries in TS files
        // must also fall back to SWC instead of being misclassified as DynamicImport.
        assert!(matches!(
            scan_dependencies(
                "export interface Options { store?: typeof import('./store').store }\nexport const key = 1;",
                "handler.ts",
                false,
                false,
                false
            ),
            ScanOutcome::FallbackToSwc
        ));

        // Generic type arguments containing `import(...)` after a comma must defer to SWC
        // even under -T.
        assert!(matches!(
            scan_dependencies(
                "export const x = fn<string, import('./store').Store>();",
                "generic.ts",
                true,
                false,
                false
            ),
            ScanOutcome::FallbackToSwc
        ));
    }

    #[test]
    fn transform_keeps_runtime_imports_after_semicolonless_type_annotations() {
        // Repro 1: semicolon-less `let` type annotations followed by `export async function` (PicList)
        let code_let = r#"
import dbChecker from './dbChecker'
import { PicGo } from 'piclist'
import { executeBundledNpm } from './bundledNpm'
import { DesktopPluginHandler } from './pluginHandler'

let picgo: PicGo
let logger: PicGo['log']

export async function initPicGo(configFilePath: string): Promise<void> {
  dbChecker(configFilePath)
  const instance = await PicGo.create(configFilePath)
  instance.pluginHandler = new DesktopPluginHandler(instance, executeBundledNpm)
  picgo = instance
  logger = instance.log
}
"#;
        let ScanOutcome::Deps(deps) = scan_dependencies(code_let, "index.ts", true, false, false) else {
            panic!("should not fallback");
        };
        let reqs: Vec<&str> = deps.iter().map(|d| d.request.as_ref()).collect();
        assert_eq!(
            reqs,
            vec!["./dbChecker", "piclist", "./bundledNpm", "./pluginHandler"]
        );

        // Repro 2: semicolon-less `as const satisfies ...` followed by `export async function` (voidauth)
        let code_satisfies = r#"
import { TABLES } from './tables'
import { db } from './db'
import { PROTECTED_SCOPES, PROTECTED_CLAIMS_SET } from './constants'
import type { CustomClaim } from './types'

const defaultClaims = {
  groups: ['groups'],
} as const satisfies Partial<Record<typeof PROTECTED_SCOPES[number], string[]>>

export async function getCustomClaimsRecords(): Promise<CustomClaim[]> {
  return (await db().select().table<CustomClaim>(TABLES.CUSTOM_CLAIM))
    .filter(c => !PROTECTED_CLAIMS_SET.has(c.claim))
}
"#;
        let ScanOutcome::Deps(deps2) = scan_dependencies(code_satisfies, "claims.ts", true, false, false)
        else {
            panic!("should not fallback");
        };
        let reqs2: Vec<&str> = deps2.iter().map(|d| d.request.as_ref()).collect();
        assert_eq!(reqs2, vec!["./tables", "./db", "./constants"]);

        // Repro 3: semicolon-less class field type annotation & `as Type` before constructor/methods (voidauth / uniwind)
        let code_class = r#"
import { ColorScheme, StyleDependency } from './consts'
import { UniwindListener } from './listener'
import type { ThemeName } from './types'

export class Builder {
  payloadType: ThemeName
  #currentTheme = this.colorScheme as ThemeName

  constructor() {
    const c = ColorScheme.Light
    UniwindListener.notify([StyleDependency.Theme, c])
  }
}
"#;
        let ScanOutcome::Deps(deps3) = scan_dependencies(code_class, "builder.ts", true, false, false)
        else {
            panic!("should not fallback");
        };
        let reqs3: Vec<&str> = deps3.iter().map(|d| d.request.as_ref()).collect();
        assert_eq!(reqs3, vec!["./consts", "./listener"]);

        // Repro 4: semicolon-less `as string` followed by runtime call + `??` / `instanceof` / `{ as: Val }`
        let code_as = r#"
import { stringCompare } from './utils'
import { FallbackVal } from './fallback'
import { MyClass } from './myclass'
import { PropVal } from './propval'

export function check(a: unknown, b: unknown) {
  const x = a as string
  const y = (b as string ?? FallbackVal)
  const z = x as any instanceof MyClass
  const obj = { as: PropVal }
  return stringCompare(x, String(y)) && z && obj
}
"#;
        let ScanOutcome::Deps(deps4) = scan_dependencies(code_as, "url.ts", true, false, false) else {
            panic!("should not fallback");
        };
        let reqs4: Vec<&str> = deps4.iter().map(|d| d.request.as_ref()).collect();
        assert_eq!(reqs4, vec!["./utils", "./fallback", "./myclass", "./propval"]);
    }

    #[test]
    fn transform_keeps_multiline_union_type_only_elided() {
        let code = r#"
import { TypeA } from './type-a'
import { TypeB } from './type-b'
import { runtimeFn } from './runtime'

let value: TypeA
  | TypeB

export const out = runtimeFn()
"#;
        let ScanOutcome::Deps(deps) = scan_dependencies(code, "union.ts", true, false, false) else {
            panic!("should not fallback");
        };
        let reqs: Vec<&str> = deps.iter().map(|d| d.request.as_ref()).collect();
        assert_eq!(reqs, vec!["./runtime"]);
    }

    #[test]
    fn transform_strips_type_position_import_in_pure_type_files() {
        let code = r#"
export type HandleComboChatOptions = {
  scheduleTime?: number;
  endpointCapability?: import("../../config/comboEndpoints.ts").ComboEndpoint;
};

export interface ExtraOptions {
  nested?: import("./other.ts").Nested;
}

export type MultilineAlias =
  import("./multiline.ts").Target

export const marker = 1;
"#;
        let ScanOutcome::Deps(deps) = scan_dependencies(code, "types.ts", true, false, false) else {
            panic!("should not fallback");
        };
        assert!(deps.is_empty(), "expected no runtime deps, got: {:?}", deps);
    }

    #[test]
    fn transform_handles_comparison_lt_after_as_without_dropping_value() {
        let code = r#"
import { MAX_LIMIT } from './limits'
import { onOverflow } from './overflow'

export function guard(x: unknown) {
  if (x as number < MAX_LIMIT) {
    return onOverflow()
  }
}
"#;
        // Must either keep both imports directly or safely fall back to SWC
        match scan_dependencies(code, "guard.ts", true, false, false) {
            ScanOutcome::FallbackToSwc => {}
            ScanOutcome::Deps(deps) => {
                let reqs: Vec<&str> = deps.iter().map(|d| d.request.as_ref()).collect();
                assert_eq!(reqs, vec!["./limits", "./overflow"]);
            }
        }
    }

    #[test]
    fn transform_keeps_runtime_imports_in_class_extends_factory_arguments() {
        // Exact repro from issue #18: object literal with `:` passed to chained factory call in `extends`
        let repro = r#"
import { make } from './factory';
import { Value } from './b';
export class Result extends make()({ cause: Value }) {}
"#;
        let ScanOutcome::Deps(deps) = scan_dependencies(repro, "a.ts", true, false, false) else {
            panic!("should not fallback");
        };
        let reqs: Vec<&str> = deps.iter().map(|d| d.request.as_ref()).collect();
        assert_eq!(reqs, vec!["./factory", "./b"]);

        // Real-world Schema.TaggedError / Schema.Union pattern with generic + chained factory + class field type
        let effect_pattern = r#"
import { Schema } from 'effect';
import { ApexReportError } from './apexReportError';
import { UnusedFieldType } from './unusedFieldType';

export class FileOutputError extends Schema.TaggedError<FileOutputError>()(
  'FileOutputError',
  {
    cause: Schema.Union(ApexReportError),
    extra: Schema.optional(Schema.String),
  },
) {
  detail?: UnusedFieldType;
}
"#;
        let ScanOutcome::Deps(deps_effect) =
            scan_dependencies(effect_pattern, "fileOutput.ts", true, false, false)
        else {
            panic!("should not fallback");
        };
        let reqs_effect: Vec<&str> = deps_effect.iter().map(|d| d.request.as_ref()).collect();
        assert_eq!(reqs_effect, vec!["effect", "./apexReportError"]);

        // Heritage with class type params, generic factory type args, runtime value args,
        // `implements` (including inline object type arg), and typed class fields
        let combined = r#"
import { make } from './factory';
import { BoundType } from './bound-type';
import { TypeArgA } from './type-arg-a';
import { TypeArgB } from './type-arg-b';
import { InlineObjType } from './inline-obj-type';
import { Value } from './value';
import { ShorthandVal } from './shorthand';
import { NestedVal } from './nested';
import { IfaceA } from './iface-a';
import { IfaceArg } from './iface-arg';
import { IfaceB } from './iface-b';
import { FieldType } from './field-type';
import { BodyVal } from './body-val';

export class Result<T extends BoundType>
  extends make<TypeArgA, TypeArgB, { prop: InlineObjType }>()({
    cause: Value,
    ShorthandVal,
    nested: { inner: NestedVal },
  })
  implements IfaceA<{ item: IfaceArg }>, IfaceB
{
  field: FieldType;
  run() {
    return BodyVal;
  }
}
"#;
        let ScanOutcome::Deps(deps_combined) =
            scan_dependencies(combined, "combined.ts", true, false, false)
        else {
            panic!("should not fallback");
        };
        let reqs_combined: Vec<&str> = deps_combined.iter().map(|d| d.request.as_ref()).collect();
        assert_eq!(
            reqs_combined,
            vec!["./factory", "./value", "./shorthand", "./nested", "./body-val"]
        );

        // `extends Base<TypeOnly>` keeps `Base` and strips `TypeOnly`
        let generic_base = r#"
import { Base } from './base';
import { TypeOnly } from './type-only';
import { SecondTypeOnly } from './second-type-only';
export class Sub extends Base<TypeOnly, SecondTypeOnly> {}
"#;
        let ScanOutcome::Deps(deps_base) =
            scan_dependencies(generic_base, "sub.ts", true, false, false)
        else {
            panic!("should not fallback");
        };
        let reqs_base: Vec<&str> = deps_base.iter().map(|d| d.request.as_ref()).collect();
        assert_eq!(reqs_base, vec!["./base"]);

        // Nested class expression inside `extends` + anonymous class expression
        let nested_classes = r#"
import { mixin } from './mixin';
import { InnerFieldType } from './inner-type';
import { OuterFieldType } from './outer-type';
import { RuntimeVal } from './runtime-val';
import { make } from './factory';
import { ExprVal } from './expr-val';

export class Outer extends mixin(class Inner {
  innerProp: InnerFieldType;
}) {
  outerProp: OuterFieldType;
  run() {
    return RuntimeVal;
  }
}

export const Anon = class extends make()({ cause: ExprVal }) {};
"#;
        let ScanOutcome::Deps(deps_nested) =
            scan_dependencies(nested_classes, "nested.ts", true, false, false)
        else {
            panic!("should not fallback");
        };
        let reqs_nested: Vec<&str> = deps_nested.iter().map(|d| d.request.as_ref()).collect();
        assert_eq!(reqs_nested, vec!["./mixin", "./runtime-val", "./factory", "./expr-val"]);

        // Object property named `class` must not trigger class header tracking
        let class_key = r#"
import { Value } from './b';
export const config = {
  class: 'btn',
  nested: { cause: Value },
};
"#;
        let ScanOutcome::Deps(deps_key) = scan_dependencies(class_key, "obj.ts", true, false, false)
        else {
            panic!("should not fallback");
        };
        let reqs_key: Vec<&str> = deps_key.iter().map(|d| d.request.as_ref()).collect();
        assert_eq!(reqs_key, vec!["./b"]);
    }

    #[test]
    fn shadowed_binding_falls_back_to_swc() {
        let code = r#"
import { Foo } from './foo';
export function test(Foo: number) {
  return Foo;
}
"#;
        let outcome = scan_dependencies(code, "shadow.ts", true, false, false);
        assert!(matches!(outcome, ScanOutcome::FallbackToSwc));

        let code2 = r#"
import { Foo } from './foo';
export const fn = (Foo) => Foo;
"#;
        let outcome2 = scan_dependencies(code2, "arrow_shadow.ts", true, false, false);
        assert!(matches!(outcome2, ScanOutcome::FallbackToSwc));
    }
}

use std::path::{Component, Path, PathBuf};

#[inline]
pub fn normalize_slashes(input: &str) -> String {
    if input.as_bytes().contains(&b'\\') {
        input.replace('\\', "/")
    } else {
        input.to_string()
    }
}

/// Strip Windows extended-length verbatim path prefix (`\\?\` / `\\?\UNC\`) returned by `fs::canonicalize`.
/// Zero-cost no-op on non-Windows platforms.
#[inline]
pub fn strip_windows_verbatim(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(s) = path.to_str() {
            if let Some(unc) = s.strip_prefix(r"\\?\UNC\") {
                return PathBuf::from(format!(r"\\{}", unc));
            }
            if let Some(rest) = s.strip_prefix(r"\\?\") {
                return PathBuf::from(rest);
            }
        }
        path
    }
    #[cfg(not(windows))]
    {
        path
    }
}

#[inline]
pub fn canonicalize_clean(path: &Path) -> std::io::Result<PathBuf> {
    std::fs::canonicalize(path).map(strip_windows_verbatim)
}

/// Canonicalize the parent directory while preserving the leaf filename itself.
/// Used for `tsconfig.json` entry paths so symlinked leaf configs keep their lexical
/// directory for `${configDir}` (matching TypeScript) while resolving ancestor symlinks
/// such as `/tmp` -> `/private/tmp` and symlink + `..` traversal in OS filesystem order.
#[inline]
pub fn canonicalize_parent_preserve_leaf(path: &Path) -> PathBuf {
    if let (Some(parent), Some(file_name)) = (path.parent(), path.file_name()) {
        if !parent.as_os_str().is_empty() {
            if let Ok(canonical_parent) = canonicalize_clean(parent) {
                return canonical_parent.join(file_name);
            }
        } else if let Ok(canonical_cwd) = canonicalize_clean(Path::new(".")) {
            return canonical_cwd.join(file_name);
        }
    }
    if let Ok(canon) = canonicalize_clean(path) {
        return canon;
    }
    let joined = join_paths(&[path]);
    if let (Some(parent), Some(file_name)) = (joined.parent(), joined.file_name()) {
        if !parent.as_os_str().is_empty() {
            if let Ok(canonical_parent) = canonicalize_clean(parent) {
                return canonical_parent.join(file_name);
            }
        }
    }
    canonicalize_clean(&joined).unwrap_or(joined)
}

/// Fast lexical join of a normalized absolute Unix/slash path `base` and a relative/absolute `rel`.
/// Falls back to `join_paths` for Windows prefixes or unusual paths.
pub fn fast_join_path(base: &Path, rel: &str) -> PathBuf {
    let rel_path = Path::new(rel);
    if rel_path.is_absolute() {
        return join_paths(&[rel_path]);
    }
    if cfg!(unix) {
        if let Some(base_str) = base.to_str() {
            if base_str.starts_with('/') && !rel.as_bytes().contains(&b'\\') {
                // Fast lexical resolution directly on bytes
                let mut stack: Vec<&str> = Vec::with_capacity(16);
                for seg in base_str.split('/') {
                    if seg.is_empty() || seg == "." {
                        continue;
                    }
                    if seg == ".." {
                        stack.pop();
                    } else {
                        stack.push(seg);
                    }
                }
                for seg in rel.split('/') {
                    if seg.is_empty() || seg == "." {
                        continue;
                    }
                    if seg == ".." {
                        stack.pop();
                    } else {
                        stack.push(seg);
                    }
                }
                let mut out = String::with_capacity(base_str.len() + rel.len() + 2);
                out.push('/');
                for (i, seg) in stack.iter().enumerate() {
                    if i > 0 {
                        out.push('/');
                    }
                    out.push_str(seg);
                }
                if rel.ends_with('/') && !out.ends_with('/') {
                    out.push('/');
                }
                return PathBuf::from(out);
            }
        }
    }
    join_paths(&[base, rel_path])
}

/// Fast relative path when `from` and `to` are canonical Unix paths (no `.` / `..` / `\`).
#[inline]
pub fn fast_relative_canonical(from: &str, to: &str) -> Option<String> {
    if cfg!(unix)
        && from.starts_with('/')
        && to.starts_with('/')
        && !to.as_bytes().contains(&b'\\')
        && !from.as_bytes().contains(&b'\\')
    {
        let from_trimmed = from.trim_end_matches('/');
        if to == from_trimmed {
            return Some(String::new());
        }
        if let Some(rest) = to.strip_prefix(from_trimmed) {
            if let Some(sub) = rest.strip_prefix('/') {
                if !sub.contains("/../") && !sub.contains("/./") && !sub.ends_with("/..") && !sub.ends_with("/.") {
                    return Some(sub.to_string());
                }
            }
        }
    }
    None
}

pub fn relative_path<P: AsRef<Path>, Q: AsRef<Path>>(from: P, to: Q) -> String {
    if let (Some(f), Some(t)) = (from.as_ref().to_str(), to.as_ref().to_str()) {
        if let Some(fast) = fast_relative_canonical(f, t) {
            return fast;
        }
    }

    let from_norm = join_paths(&[from.as_ref()]);
    let to_norm = join_paths(&[to.as_ref()]);

    let from_comps: Vec<Component> = from_norm.components().collect();
    let to_comps: Vec<Component> = to_norm.components().collect();

    if from_comps.first() != to_comps.first() {
        return normalize_slashes(&to_norm.to_string_lossy());
    }

    let mut common = 0;
    while common < from_comps.len()
        && common < to_comps.len()
        && from_comps[common] == to_comps[common]
    {
        common += 1;
    }

    let mut parts: Vec<String> = Vec::with_capacity(
        (from_comps.len() - common) + (to_comps.len() - common),
    );
    for comp in &from_comps[common..] {
        if matches!(comp, Component::Normal(_)) {
            parts.push("..".to_string());
        }
    }
    for comp in &to_comps[common..] {
        match comp {
            Component::Normal(s) => parts.push(s.to_string_lossy().into_owned()),
            Component::ParentDir => parts.push("..".to_string()),
            _ => {}
        }
    }

    if parts.is_empty() {
        String::new()
    } else {
        parts.join("/")
    }
}

pub fn join_paths<P: AsRef<std::path::Path>>(paths: &[P]) -> PathBuf {
    let mut result = PathBuf::new();
    let mut last_had_slash = false;

    for path in paths {
        let path_ref = path.as_ref();

        // 检查路径是否有末尾的斜杠
        if let Some(path_str) = path_ref.to_str() {
            last_had_slash = path_str.ends_with('/');
        }

        // 处理绝对路径，重置结果
        if path_ref.is_absolute() {
            result = PathBuf::new();
        }

        result.push(path_ref);
    }

    // 规范化路径，处理 `.` 和 `..` 并生成正确的路径
    let mut normalized = PathBuf::new();
    for component in result.components() {
        match component {
            Component::ParentDir => {
                if normalized.file_name().is_some() {
                    normalized.pop();
                }
            }
            Component::CurDir => {} // 忽略当前目录 `.`
            _ => normalized.push(component),
        }
    }

    // 如果最后有斜杠，需要手动添加
    if last_had_slash && !normalized.ends_with("/") {
        normalized.push(""); // 保留末尾的斜杠
    }

    normalized
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_basic_path_join() {
        let paths = ["/users", "john", "documents"];
        let full_path = join_paths(&paths);
        assert_eq!(full_path, PathBuf::from("/users/john/documents"));
    }

    #[test]
    fn test_relative_path() {
        let relative_paths = ["/users/john", "../documents"];
        let relative_path = join_paths(&relative_paths);
        assert_eq!(relative_path, PathBuf::from("/users/documents"));
    }

    #[test]
    fn test_single_dot_is_ignored() {
        let paths = ["/users/john", ".", "documents"];
        let full_path = join_paths(&paths);
        assert_eq!(full_path, PathBuf::from("/users/john/documents"));
    }

    #[test]
    fn test_empty_paths() {
        let paths: [&str; 0] = [];
        let full_path = join_paths(&paths);
        assert_eq!(full_path, PathBuf::from(""));
    }

    #[test]
    fn test_double_dots_resolved() {
        let paths = ["/users/john", "../..", "documents"];
        let full_path = join_paths(&paths);
        assert_eq!(full_path, PathBuf::from("/documents"));
    }

    #[cfg(unix)]
    #[test]
    fn canonicalize_parent_preserve_leaf_resolves_symlink_before_parent_dir() {
        use std::os::unix::fs::symlink;
        use std::time::{SystemTime, UNIX_EPOCH};

        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "dpdm_path_symlink_dotdot_{}_{}",
            std::process::id(),
            ts
        ));
        let r1_app = root.join("releases/r1/app");
        let workspace = root.join("workspace");
        let configs = root.join("configs");
        std::fs::create_dir_all(&r1_app).unwrap();
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&configs).unwrap();

        let shared_cfg = configs.join("shared.json");
        std::fs::write(&shared_cfg, "{}").unwrap();
        let r1_ts = root.join("releases/r1/tsconfig.json");
        symlink(&shared_cfg, &r1_ts).unwrap();
        std::fs::write(workspace.join("tsconfig.json"), "{}").unwrap();
        symlink(&r1_app, workspace.join("current")).unwrap();

        // Raw path with symlink + `..`: OS follows `current` to `releases/r1/app` before `..`,
        // reaching `releases/r1/tsconfig.json`, and preserves the symlink leaf filename.
        let raw = PathBuf::from(format!(
            "{}/current/../tsconfig.json",
            workspace.to_string_lossy()
        ));
        let expected = canonicalize_clean(&root.join("releases/r1"))
            .unwrap()
            .join("tsconfig.json");
        assert_eq!(canonicalize_parent_preserve_leaf(&raw), expected);

        let _ = std::fs::remove_dir_all(&root);
    }
}

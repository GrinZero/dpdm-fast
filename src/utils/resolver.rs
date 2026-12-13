use std::fs;
use std::path::{Path, PathBuf};

use crate::node_resolve::lib::resolve_from;
use crate::utils::alias::match_alias_pattern;
use crate::utils::path::join_paths;
use crate::utils::tsconfig::TsConfigResolver;

fn nodenext_ts_fallbacks(request: &str) -> Option<Vec<String>> {
    if let Some(stem) = request.strip_suffix(".js") {
        Some(vec![format!("{}.ts", stem), format!("{}.tsx", stem)])
    } else if let Some(stem) = request.strip_suffix(".jsx") {
        Some(vec![format!("{}.tsx", stem), format!("{}.ts", stem)])
    } else if let Some(stem) = request.strip_suffix(".mjs") {
        Some(vec![format!("{}.mts", stem)])
    } else if let Some(stem) = request.strip_suffix(".cjs") {
        Some(vec![format!("{}.cts", stem)])
    } else {
        None
    }
}

pub async fn append_suffix(
    request: &str,
    extensions: &[String],
) -> Result<Option<String>, Box<dyn std::error::Error>> {
    for ext in extensions {
        let path_with_ext = format!("{}{}", request, ext);
        if let Ok(metadata) = fs::metadata(&path_with_ext) {
            if metadata.is_file() {
                return Ok(Some(path_with_ext));
            }
        }
    }

    // TypeScript NodeNext / ESM extension mapping (e.g. `./b.js` -> `./b.ts`)
    if let Some(candidates) = nodenext_ts_fallbacks(request) {
        for candidate in candidates {
            if let Ok(metadata) = fs::metadata(&candidate) {
                if metadata.is_file() {
                    return Ok(Some(candidate));
                }
            }
        }
    }

    // 如果 request 是一个目录，则尝试添加 index 后缀，递归调用
    if let Ok(metadata) = fs::metadata(request) {
        if metadata.is_dir() {
            return append_suffix_boxed(&format!("{}/index", request), extensions).await;
        }
    }

    Ok(None)
}

async fn append_suffix_boxed(
    request: &str,
    extensions: &[String],
) -> Result<Option<String>, Box<dyn std::error::Error>> {
    Box::pin(append_suffix(request, extensions)).await
}

pub async fn simple_resolver(
    context: &str,
    request: &str,
    extensions: &[String],
    tsconfig_resolver: Option<&TsConfigResolver>,
) -> Result<Option<String>, Box<dyn std::error::Error>> {
    // 1. Try tsconfig paths & baseUrl resolution for current file's context
    if let Some(ts_resolver) = tsconfig_resolver {
        let ctx_path = Path::new(context);
        if let Some(project) = ts_resolver.resolve_project_for_context(ctx_path) {
            let root_str = project.alias_root().to_string_lossy().to_string();
            for (pattern, targets) in &project.paths {
                for target in targets {
                    if let Some(mapped) = match_alias_pattern(request, &root_str, pattern, target) {
                        if let Some(resolved) = append_suffix(&mapped, extensions).await? {
                            return Ok(Some(resolved));
                        }
                    }
                }
            }

            if let Some(base_url) = &project.base_url {
                if !request.starts_with('.') && !Path::new(request).is_absolute() {
                    let root_joined = join_paths(&[base_url.as_path(), Path::new(request)]);
                    if let Some(resolved) =
                        append_suffix(&root_joined.to_string_lossy(), extensions).await?
                    {
                        return Ok(Some(resolved));
                    }
                }
            }
        }
    }

    // 2. Absolute path
    if Path::new(request).is_absolute() {
        return append_suffix(request, extensions).await;
    }

    // 3. Relative path
    if request.starts_with('.') {
        let new_path = join_paths(&[context, request]);
        return append_suffix(&new_path.to_string_lossy(), extensions).await;
    }

    // 4. Node package resolution (prefer `module` then `main`, matching upstream)
    let base_dir = PathBuf::from(context);
    let pkg_path = Path::new(request)
        .join("package.json")
        .to_string_lossy()
        .into_owned();
    if let Ok(resolved_path) = resolve_from(&pkg_path, base_dir.clone()) {
        if let Ok(raw) = fs::read_to_string(&resolved_path) {
            if let Ok(pkg_json) = serde_json::from_str::<serde_json::Value>(&raw) {
                if let Some(entry) = pkg_json
                    .get("module")
                    .or_else(|| pkg_json.get("main"))
                    .and_then(|v| v.as_str())
                {
                    let parent_path = resolved_path.parent().unwrap();
                    let id = join_paths(&[parent_path, Path::new(entry)]);
                    if let Some(found) = append_suffix(&id.to_string_lossy(), extensions).await? {
                        return Ok(Some(found));
                    }
                }
            }
        }
    }

    if let Ok(resolved_path) = resolve_from(request, base_dir) {
        return Ok(Some(resolved_path.to_string_lossy().into_owned()));
    }

    Ok(None)
}

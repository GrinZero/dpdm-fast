use regex::Regex;
use std::path::Path;

use super::path::fast_join_path;

/// Pre-compiled TypeScript `paths` alias pattern for zero-regex, zero-allocation matching.
#[derive(Debug, Clone)]
pub enum CompiledAliasPattern {
    /// Exact match (no `*` wildcard)
    Exact(String),
    /// Single `*` wildcard: `prefix` + wildcard + `suffix`
    PrefixSuffix { prefix: String, suffix: String },
    /// Rare fallback: 2+ `*` wildcards
    MultiWildcard(Regex),
}

#[derive(Debug, Clone)]
pub struct CompiledAliasTarget {
    /// Target split at the first `*` (if any)
    pub before: String,
    pub after: Option<String>,
}

impl CompiledAliasTarget {
    pub fn compile(target: &str) -> Self {
        if let Some(pos) = target.find('*') {
            Self {
                before: target[..pos].to_string(),
                after: Some(target[pos + 1..].to_string()),
            }
        } else {
            Self {
                before: target.to_string(),
                after: None,
            }
        }
    }

    #[inline]
    pub fn apply(&self, root: &Path, wildcard: &str) -> String {
        match &self.after {
            Some(after) => {
                let mut buf =
                    String::with_capacity(self.before.len() + wildcard.len() + after.len());
                buf.push_str(&self.before);
                buf.push_str(wildcard);
                buf.push_str(after);
                if after.contains('*') {
                    let replaced = buf.replace('*', wildcard);
                    fast_join_path(root, &replaced)
                        .to_string_lossy()
                        .into_owned()
                } else {
                    fast_join_path(root, &buf).to_string_lossy().into_owned()
                }
            }
            None => fast_join_path(root, &self.before)
                .to_string_lossy()
                .into_owned(),
        }
    }
}

impl CompiledAliasPattern {
    pub fn compile(pattern: &str) -> Self {
        match pattern.find('*') {
            None => CompiledAliasPattern::Exact(pattern.to_string()),
            Some(pos) => {
                let rest = &pattern[pos + 1..];
                if rest.contains('*') {
                    let alias_regex_str = regex::escape(pattern).replace(r"\*", r"(.*)");
                    CompiledAliasPattern::MultiWildcard(
                        Regex::new(&format!("^{}$", alias_regex_str)).unwrap(),
                    )
                } else {
                    CompiledAliasPattern::PrefixSuffix {
                        prefix: pattern[..pos].to_string(),
                        suffix: rest.to_string(),
                    }
                }
            }
        }
    }

    #[inline]
    pub fn match_wildcard<'a>(&self, source: &'a str) -> Option<&'a str> {
        match self {
            CompiledAliasPattern::Exact(exact) => {
                if source == exact {
                    Some("")
                } else {
                    None
                }
            }
            CompiledAliasPattern::PrefixSuffix { prefix, suffix } => {
                if source.len() >= prefix.len() + suffix.len()
                    && source.starts_with(prefix.as_str())
                    && source.ends_with(suffix.as_str())
                {
                    Some(&source[prefix.len()..source.len() - suffix.len()])
                } else {
                    None
                }
            }
            CompiledAliasPattern::MultiWildcard(re) => re
                .captures(source)
                .map(|c| c.get(1).map_or("", |m| m.as_str())),
        }
    }

    #[inline]
    pub fn can_match_dot_relative(&self) -> bool {
        match self {
            CompiledAliasPattern::Exact(s) => s.starts_with('.'),
            CompiledAliasPattern::PrefixSuffix { prefix, .. } => {
                prefix.is_empty() || prefix.starts_with('.')
            }
            CompiledAliasPattern::MultiWildcard(_) => true,
        }
    }
}

pub fn match_alias_pattern(source: &str, root: &str, alias: &str, path: &str) -> Option<String> {
    let wildcard_part = match alias.find('*') {
        None => {
            if source == alias {
                ""
            } else {
                return None;
            }
        }
        Some(pos) => {
            let prefix = &alias[..pos];
            let suffix = &alias[pos + 1..];
            if suffix.contains('*') {
                let alias_regex_str = regex::escape(alias).replace(r"\*", r"(.*)");
                let re = Regex::new(&format!("^{}$", alias_regex_str)).unwrap();
                let captures = re.captures(source)?;
                let wc = captures.get(1).map_or("", |m| m.as_str());
                let transformed = path.replace('*', wc);
                return Some(
                    fast_join_path(Path::new(root), &transformed)
                        .to_string_lossy()
                        .into_owned(),
                );
            }
            if source.len() >= prefix.len() + suffix.len()
                && source.starts_with(prefix)
                && source.ends_with(suffix)
            {
                &source[prefix.len()..source.len() - suffix.len()]
            } else {
                return None;
            }
        }
    };

    let transformed_path = if path.as_bytes().contains(&b'*') {
        path.replace('*', wildcard_part)
    } else {
        path.to_string()
    };

    Some(
        fast_join_path(Path::new(root), &transformed_path)
            .to_string_lossy()
            .into_owned(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn norm(v: Option<String>) -> Option<String> {
        v.map(|s| s.replace('\\', "/"))
    }

    #[test]
    fn test_match_alias_pattern_with_wildcard() {
        assert_eq!(
            norm(match_alias_pattern(
                "@/components/Button",
                "/User/App",
                "@/*",
                "./src/*"
            )),
            Some("/User/App/src/components/Button".to_string())
        );
    }

    #[test]
    fn test_match_alias_pattern_source_without_wildcard() {
        assert_eq!(
            norm(match_alias_pattern(
                "./components/Button",
                "/User/App",
                "@/*",
                "./src/*"
            )),
            None
        );
        assert_eq!(
            norm(match_alias_pattern("react", "/User/App", "@/*", "./src/*")),
            None
        );
    }

    #[test]
    fn test_match_alias_pattern_with_long_alias() {
        assert_eq!(
            norm(match_alias_pattern(
                "@/components/Button",
                "/User/App",
                "@/components/*",
                "./src/*"
            )),
            Some("/User/App/src/Button".to_string())
        );
    }

    #[test]
    fn test_match_alias_pattern_with_like_alias_in_path() {
        assert_eq!(
            norm(match_alias_pattern(
                "@/components/Button_@/A.js",
                "/User/App",
                "@/*",
                "./src/*"
            )),
            Some("/User/App/src/components/Button_@/A.js".to_string())
        );
    }

    #[test]
    fn test_match_alias_pattern_with_all_match_regex() {
        assert_eq!(
            norm(match_alias_pattern(
                "components/Button",
                "/User/App",
                "*",
                "./src/*"
            )),
            Some("/User/App/src/components/Button".to_string())
        );
    }
}

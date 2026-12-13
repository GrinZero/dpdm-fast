use colored::control::SHOULD_COLORIZE;
use colored::Colorize;
use rustc_hash::FxHashMap;
use std::fmt::Write as _;

use crate::{node_resolve::node_builtins::is_builtin, parser::types::DependencyTree};

pub fn pretty_circular(circulars: &[Vec<String>], prefix: &str) -> String {
    if circulars.is_empty() {
        return String::new();
    }
    let digits = (circulars.len() as f64).log10().ceil() as usize;
    let colorize = SHOULD_COLORIZE.should_colorize();

    let mut out = String::with_capacity(circulars.len() * 64);
    if !colorize {
        for (index, line) in circulars.iter().enumerate() {
            if index > 0 {
                out.push('\n');
            }
            let _ = write!(out, "{}{:0>width$}) ", prefix, index + 1, width = digits);
            for (i, item) in line.iter().enumerate() {
                if i > 0 {
                    out.push_str(" -> ");
                }
                out.push_str(item);
            }
        }
        return out;
    }

    let sep = " -> ".color("gray").to_string();
    let paren = ") ".color("gray").to_string();
    for (index, line) in circulars.iter().enumerate() {
        if index > 0 {
            out.push('\n');
        }
        out.push_str(prefix);
        let num = format!("{:0>width$}", index + 1, width = digits);
        let _ = write!(out, "{}{}", num.color("gray"), paren);
        for (i, item) in line.iter().enumerate() {
            if i > 0 {
                out.push_str(&sep);
            }
            let _ = write!(out, "{}", item.red());
        }
    }
    out
}

pub fn pretty_tree(tree: &DependencyTree, entries: &[String], prefix: &str) -> String {
    let mut out = String::with_capacity(tree.len() * 48);
    let mut id = 0usize;
    let mut id_map: FxHashMap<&str, usize> =
        FxHashMap::with_capacity_and_hasher(tree.len(), Default::default());
    let digits = (tree.len() as f64).log10().ceil() as usize;
    let colorize = SHOULD_COLORIZE.should_colorize();
    let mut first_line = true;

    #[allow(clippy::too_many_arguments)]
    fn visit<'a>(
        item: &'a str,
        prefix: &str,
        has_more: bool,
        out: &mut String,
        first_line: &mut bool,
        id_map: &mut FxHashMap<&'a str, usize>,
        id: &mut usize,
        tree: &'a DependencyTree,
        digits: usize,
        colorize: bool,
    ) {
        let (is_new, iid) = match id_map.get(item) {
            Some(&existing) => (false, existing),
            None => {
                let current_id = *id;
                *id += 1;
                id_map.insert(item, current_id);
                (true, current_id)
            }
        };

        if !*first_line {
            out.push('\n');
        }
        *first_line = false;

        let deps = tree.get(item);

        if !colorize {
            let _ = write!(out, "{}- {:0>width$}) {}", prefix, iid, item, width = digits);
            if is_builtin(item) || !is_new {
                return;
            }
            match deps {
                Some(d) if d.is_some() => {}
                _ => return,
            }
        } else {
            let line =
                format!("{}- {:0>width$}) ", prefix, iid, width = digits).truecolor(144, 144, 144);
            if is_builtin(item) {
                let _ = write!(out, "{}{}", line, item.color("blue"));
                return;
            } else if !is_new {
                let _ = write!(out, "{}{}", line, item.truecolor(144, 144, 144));
                return;
            } else {
                match deps {
                    Some(d) if d.is_some() => {
                        let _ = write!(out, "{}{}", line, item);
                    }
                    _ => {
                        let _ = write!(out, "{}{}", line, item.color("yellow"));
                        return;
                    }
                }
            }
        }

        let mut new_prefix = String::with_capacity(prefix.len() + 6);
        new_prefix.push_str(prefix);
        if has_more {
            new_prefix.push_str("·   ");
        } else {
            new_prefix.push_str("    ");
        }

        if let Some(deps) = deps {
            if let Some(deps) = deps.as_ref() {
                for (i, dep) in deps.iter().enumerate() {
                    visit(
                        dep.id.as_deref().unwrap_or(&dep.request),
                        &new_prefix,
                        i < deps.len() - 1,
                        out,
                        first_line,
                        id_map,
                        id,
                        tree,
                        digits,
                        colorize,
                    );
                }
            }
        }
    }

    for (i, entry) in entries.iter().enumerate() {
        visit(
            entry.as_str(),
            prefix,
            i < entries.len() - 1,
            &mut out,
            &mut first_line,
            &mut id_map,
            &mut id,
            tree,
            digits,
            colorize,
        );
    }

    out
}

pub fn pretty_warning(warnings: &[String], prefix: &str) -> String {
    if warnings.is_empty() {
        return String::new();
    }
    let digits = (warnings.len() as f64).log10().ceil() as usize;
    let colorize = SHOULD_COLORIZE.should_colorize();
    let mut out = String::with_capacity(warnings.len() * 64);

    if !colorize {
        for (index, line) in warnings.iter().enumerate() {
            if index > 0 {
                out.push('\n');
            }
            let _ = write!(
                out,
                "{}{:0>width$}) {}",
                prefix,
                index + 1,
                line,
                width = digits
            );
        }
        return out;
    }

    for (index, line) in warnings.iter().enumerate() {
        if index > 0 {
            out.push('\n');
        }
        out.push_str(prefix);
        let num = format!("{:0>width$}) ", index + 1, width = digits)
            .color("gray")
            .truecolor(144, 144, 144);
        let _ = write!(out, "{}{}", num, line.yellow());
    }
    out
}

use std::collections::{HashMap, HashSet};

use anyhow::{Result, bail};

use crate::config::EntryConfig;

/// Sort entries by depends order (topological sort).
pub(crate) fn sort_by_depends(entries: &mut [(String, EntryConfig)]) -> Result<()> {
    let count = entries.len();
    if count <= 1 {
        return Ok(());
    }

    let all_names: Vec<String> = entries.iter().map(|(n, _)| n.clone()).collect();

    for (name, entry) in entries.iter() {
        if let Some(deps) = &entry.depends {
            for dep in deps {
                if !all_names.contains(dep) {
                    bail!("Entry `{}` depends on non-existent entry `{}`", name, dep);
                }
            }
        }
    }

    let depends_map: HashMap<String, Vec<String>> = entries
        .iter()
        .map(|(n, e)| (n.clone(), e.depends.clone().unwrap_or_default()))
        .collect();

    let mut in_degree: HashMap<String, usize> =
        entries.iter().map(|(n, _)| (n.clone(), 0)).collect();

    for (name, deps) in &depends_map {
        if let Some(deg) = in_degree.get_mut(name) {
            *deg += deps.len();
        }
    }

    for (name, deps) in &depends_map {
        if detect_cycle(name, deps, &depends_map, &mut HashSet::new()) {
            bail!(
                "Circular dependency detected: {} depends on {:?}",
                name,
                deps
            );
        }
    }

    let empty_deps: Vec<String> = Vec::new();
    let names: Vec<String> = entries.iter().map(|(n, _)| n.clone()).collect();
    let mut queue: Vec<String> = names
        .iter()
        .filter(|n| in_degree[*n] == 0)
        .cloned()
        .collect();
    let mut sorted = Vec::with_capacity(count);

    while let Some(node) = queue.pop() {
        sorted.push(node.clone());
        for (name, deps) in entries.iter().map(|(n, e)| (n, &e.depends)) {
            let deps = deps.as_deref().unwrap_or(&empty_deps);
            if deps.contains(&node) {
                let deg = in_degree.get_mut(name).unwrap();
                *deg -= 1;
                if *deg == 0 {
                    queue.push(name.clone());
                }
            }
        }
    }

    if sorted.len() != count {
        bail!("Circular dependency detected in entries");
    }

    entries.sort_by_key(|(n, _)| sorted.iter().position(|s| s == n).unwrap());
    Ok(())
}

fn detect_cycle(
    name: &str,
    deps: &[String],
    depends_map: &HashMap<String, Vec<String>>,
    visited: &mut HashSet<String>,
) -> bool {
    for start in deps {
        let mut current = start.as_str();
        while let Some(next_deps) = depends_map.get(current) {
            if next_deps.iter().any(|d| d == name) {
                return true;
            }
            if visited.contains(current) {
                break;
            }
            visited.insert(current.to_string());
            if next_deps.is_empty() {
                break;
            }
            current = &next_deps[0];
        }
    }
    false
}

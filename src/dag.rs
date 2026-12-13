use std::collections::{BTreeMap, HashMap};

use anyhow::{Context, Result, bail};

#[derive(Clone, Copy, PartialEq, Eq)]
enum VisitState {
    Visiting,
    Visited,
}

/// Resolve reachable nodes from `roots` in topological order (dependencies before dependents),
/// rejecting missing dependencies and cycles with a clear path.
pub(crate) fn resolve_execution_order(
    deps_graph: &BTreeMap<&str, &[String]>,
    roots: &[String],
) -> Result<Vec<String>> {
    let mut state: HashMap<&str, VisitState> = HashMap::new();
    let mut stack: Vec<&str> = Vec::new();
    let mut ordered: Vec<String> = Vec::new();

    fn dfs<'a>(
        name: &'a str,
        deps_graph: &BTreeMap<&'a str, &'a [String]>,
        state: &mut HashMap<&'a str, VisitState>,
        stack: &mut Vec<&'a str>,
        ordered: &mut Vec<String>,
    ) -> Result<()> {
        if let Some(&s) = state.get(name) {
            if s == VisitState::Visited {
                return Ok(());
            }
            let start = stack.iter().position(|&n| n == name).unwrap_or(0);
            let mut cycle: Vec<&str> = stack[start..].to_vec();
            cycle.push(name);
            bail!("Circular dependency detected: {}", cycle.join(" -> "));
        }

        let deps = deps_graph[name];
        state.insert(name, VisitState::Visiting);
        stack.push(name);

        for dep in deps {
            let Some((&dep_key, _)) = deps_graph.get_key_value(dep.as_str()) else {
                bail!("Entry `{name}` depends on non-existent entry `{dep}`");
            };
            dfs(dep_key, deps_graph, state, stack, ordered)?;
        }

        stack.pop();
        state.insert(name, VisitState::Visited);
        ordered.push(name.to_string());
        Ok(())
    }

    for root in roots {
        let (&root_key, _) = deps_graph
            .get_key_value(root.as_str())
            .with_context(|| format!("Entry `{root}` not found in config file"))?;
        dfs(root_key, deps_graph, &mut state, &mut stack, &mut ordered)?;
    }

    Ok(ordered)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|v| (*v).to_string()).collect()
    }

    #[test]
    fn resolves_diamond_and_duplicate_deps() {
        let a_deps = s(&[]);
        let b_deps = s(&["a", "a"]);
        let c_deps = s(&["a"]);
        let d_deps = s(&["b", "c"]);

        let mut graph: BTreeMap<&str, &[String]> = BTreeMap::new();
        graph.insert("a", &a_deps);
        graph.insert("b", &b_deps);
        graph.insert("c", &c_deps);
        graph.insert("d", &d_deps);

        let ordered = resolve_execution_order(&graph, &s(&["a", "b", "c", "d"])).unwrap();
        let pos = |n: &str| ordered.iter().position(|x| x == n).unwrap();
        assert!(pos("a") < pos("b"));
        assert!(pos("a") < pos("c"));
        assert!(pos("b") < pos("d"));
        assert!(pos("c") < pos("d"));
    }

    #[test]
    fn rejects_single_entry_self_cycle_and_missing_dep() {
        let self_deps = s(&["a"]);
        let mut self_graph: BTreeMap<&str, &[String]> = BTreeMap::new();
        self_graph.insert("a", &self_deps);
        let err = resolve_execution_order(&self_graph, &s(&["a"])).unwrap_err();
        assert!(
            err.to_string()
                .contains("Circular dependency detected: a -> a")
        );

        let missing_deps = s(&["nonexistent"]);
        let mut missing_graph: BTreeMap<&str, &[String]> = BTreeMap::new();
        missing_graph.insert("a", &missing_deps);
        let err = resolve_execution_order(&missing_graph, &s(&["a"])).unwrap_err();
        assert!(
            err.to_string()
                .contains("depends on non-existent entry `nonexistent`")
        );
    }

    #[test]
    fn detects_multi_branch_cycle() {
        let a_deps = s(&["ok_leaf", "b"]);
        let leaf_deps = s(&[]);
        let b_deps = s(&["c"]);
        let c_deps = s(&["a"]);

        let mut graph: BTreeMap<&str, &[String]> = BTreeMap::new();
        graph.insert("a", &a_deps);
        graph.insert("ok_leaf", &leaf_deps);
        graph.insert("b", &b_deps);
        graph.insert("c", &c_deps);

        let err = resolve_execution_order(&graph, &s(&["a", "b", "c", "ok_leaf"])).unwrap_err();
        assert!(
            err.to_string()
                .contains("Circular dependency detected: a -> b -> c -> a")
        );
    }
}

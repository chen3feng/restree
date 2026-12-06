use std::collections::{HashMap, HashSet};

use crate::aggregate::{app_identity, process_info, sort_nodes};
use crate::metric::ResourceMetric;
use crate::model::{ProcessSample, ProcessSnapshot};
use crate::node::{NodeKind, ResourceNode};

/// Build the Process Tree View model from PPID relationships.
///
/// Guarantees:
/// - every process appears at most once (no double counting);
/// - cycles are broken and their nodes are placed under Orphans;
/// - processes with a missing parent are placed under Orphans;
/// - `value = own_value + sum(child.value)`.
pub fn build_process_tree(snapshot: &ProcessSnapshot, metric: ResourceMetric) -> ResourceNode {
    let mut by_pid: HashMap<u32, &ProcessSample> = HashMap::new();
    for process in &snapshot.processes {
        by_pid.entry(process.id.pid).or_insert(process);
    }

    let mut children_of: HashMap<u32, Vec<u32>> = HashMap::new();
    for process in &snapshot.processes {
        if let Some(parent) = process.parent_pid {
            if parent != 0 && parent != process.id.pid && by_pid.contains_key(&parent) {
                children_of.entry(parent).or_default().push(process.id.pid);
            }
        }
    }
    for children in children_of.values_mut() {
        children.sort_unstable();
        children.dedup();
    }

    let mut roots: Vec<u32> = Vec::new();
    for process in &snapshot.processes {
        if matches!(process.parent_pid, None | Some(0)) {
            roots.push(process.id.pid);
        }
    }

    let mut visited: HashSet<u32> = HashSet::new();
    let mut root_children: Vec<ResourceNode> = Vec::new();
    for pid in roots {
        if let Some(node) = build_node(
            pid,
            &by_pid,
            &children_of,
            snapshot,
            metric,
            &mut visited,
            &["root".to_string()],
        ) {
            root_children.push(node);
        }
    }

    // Anything not reached from a root is an orphan (missing parent, self-parent,
    // or part of a cycle).
    let mut orphan_children: Vec<ResourceNode> = Vec::new();
    for process in &snapshot.processes {
        if visited.contains(&process.id.pid) {
            continue;
        }
        if let Some(node) = build_node(
            process.id.pid,
            &by_pid,
            &children_of,
            snapshot,
            metric,
            &mut visited,
            &["root".to_string(), "orphans".to_string()],
        ) {
            orphan_children.push(node);
        }
    }

    if !orphan_children.is_empty() {
        sort_nodes(&mut orphan_children);
        let value: f64 = orphan_children.iter().map(|node| node.value).sum();
        root_children.push(ResourceNode {
            key: "orphans".to_string(),
            label: "Orphans".to_string(),
            kind: NodeKind::OrphanGroup,
            value,
            own_value: 0.0,
            children: orphan_children,
            path: vec!["root".to_string(), "orphans".to_string()],
            process: None,
            color_key: "orphans".to_string(),
        });
    }

    sort_nodes(&mut root_children);
    let value: f64 = root_children.iter().map(|node| node.value).sum();
    ResourceNode {
        key: "root".to_string(),
        label: "All Processes".to_string(),
        kind: NodeKind::Root,
        value,
        own_value: 0.0,
        children: root_children,
        path: vec!["root".to_string()],
        process: None,
        color_key: "root".to_string(),
    }
}

#[allow(clippy::too_many_arguments)]
fn build_node(
    pid: u32,
    by_pid: &HashMap<u32, &ProcessSample>,
    children_of: &HashMap<u32, Vec<u32>>,
    snapshot: &ProcessSnapshot,
    metric: ResourceMetric,
    visited: &mut HashSet<u32>,
    parent_path: &[String],
) -> Option<ResourceNode> {
    let process = *by_pid.get(&pid)?;
    if !visited.insert(pid) {
        return None;
    }

    let key = process.id.key();
    let mut path = parent_path.to_vec();
    path.push(key.clone());

    let own_value = metric.value(process, snapshot);
    let identity = app_identity(process);

    let mut children: Vec<ResourceNode> = Vec::new();
    if let Some(child_pids) = children_of.get(&pid) {
        for &child_pid in child_pids {
            if visited.contains(&child_pid) {
                continue;
            }
            if let Some(child) = build_node(
                child_pid,
                by_pid,
                children_of,
                snapshot,
                metric,
                visited,
                &path,
            ) {
                children.push(child);
            }
        }
    }

    sort_nodes(&mut children);
    let child_value: f64 = children.iter().map(|child| child.value).sum();

    Some(ResourceNode {
        key,
        label: if process.name.is_empty() {
            format!("PID {}", process.id.pid)
        } else {
            process.name.clone()
        },
        kind: NodeKind::Process,
        value: own_value + child_value,
        own_value,
        children,
        path,
        process: Some(process_info(process, snapshot.logical_cpus)),
        color_key: identity.key,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{sample, snapshot};

    fn sum_values(node: &ResourceNode) -> f64 {
        node.own_value + node.children.iter().map(sum_values).sum::<f64>()
    }

    #[test]
    fn parent_value_is_own_plus_children() {
        let snap = snapshot(vec![
            sample(1, None, "parent", 100, 0.0),
            sample(2, Some(1), "child-a", 50, 0.0),
            sample(3, Some(1), "child-b", 25, 0.0),
        ]);
        let tree = build_process_tree(&snap, ResourceMetric::MemoryResident);
        assert_eq!(tree.children.len(), 1);
        let parent = &tree.children[0];
        assert_eq!(parent.key, "p:1:1001");
        assert_eq!(parent.own_value, 100.0);
        assert_eq!(parent.value, 175.0);
        assert_eq!(parent.children.len(), 2);
        assert_eq!(sum_values(&tree), 175.0);
    }

    #[test]
    fn missing_parent_goes_to_orphans() {
        let snap = snapshot(vec![
            sample(1, None, "root", 10, 0.0),
            sample(2, Some(999), "orphan", 20, 0.0),
        ]);
        let tree = build_process_tree(&snap, ResourceMetric::MemoryResident);
        let orphans = tree
            .children
            .iter()
            .find(|node| node.key == "orphans")
            .expect("orphan group");
        assert_eq!(orphans.children.len(), 1);
        assert_eq!(orphans.children[0].label, "orphan");
    }

    #[test]
    fn cycle_does_not_loop_and_keeps_value() {
        let snap = snapshot(vec![
            sample(1, Some(2), "a", 10, 0.0),
            sample(2, Some(1), "b", 20, 0.0),
        ]);
        let tree = build_process_tree(&snap, ResourceMetric::MemoryResident);
        assert_eq!(tree.value, 30.0);
        assert_eq!(sum_values(&tree), 30.0);
    }

    #[test]
    fn no_double_counting_across_mixed_tree() {
        let snap = snapshot(vec![
            sample(1, None, "root", 10, 0.0),
            sample(2, Some(1), "child", 20, 0.0),
            sample(3, Some(2), "grandchild", 30, 0.0),
            sample(4, Some(404), "orphan", 40, 0.0),
            sample(5, Some(5), "self-parent", 50, 0.0),
        ]);
        let tree = build_process_tree(&snap, ResourceMetric::MemoryResident);
        assert_eq!(tree.value, 150.0);
        assert_eq!(sum_values(&tree), 150.0);
    }

    #[test]
    fn node_count_matches_process_count() {
        let snap = snapshot(vec![
            sample(1, None, "root", 10, 0.0),
            sample(2, Some(1), "child", 20, 0.0),
            sample(3, Some(404), "orphan", 40, 0.0),
        ]);
        let tree = build_process_tree(&snap, ResourceMetric::MemoryResident);
        // root + 3 processes + 1 orphan group
        assert_eq!(tree.node_count(), 5);
    }
}

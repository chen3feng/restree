use crate::model::{ProcessId, ProcessStatus};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NodeKind {
    Root,
    Application,
    Process,
    OrphanGroup,
    Uncategorized,
}

impl NodeKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Root => "Root",
            Self::Application => "Application",
            Self::Process => "Process",
            Self::OrphanGroup => "Orphan group",
            Self::Uncategorized => "Uncategorized",
        }
    }

    pub fn is_application(self) -> bool {
        matches!(self, Self::Application | Self::Uncategorized)
    }

    pub fn is_process(self) -> bool {
        matches!(self, Self::Process)
    }
}

/// Process fields copied out of a snapshot for the UI.
#[derive(Clone, Debug)]
pub struct ProcessInfo {
    pub id: ProcessId,
    pub parent_pid: Option<u32>,
    pub name: String,
    pub exe_path: Option<String>,
    pub cmdline: Option<String>,
    pub user: Option<String>,
    pub status: ProcessStatus,
    pub cpu_per_core: f32,
    pub cpu_normalized: f32,
    pub memory_resident: u64,
    pub memory_virtual: u64,
    /// Per-process GPU memory, `None` when the platform does not expose it.
    pub memory_gpu: Option<u64>,
    /// Bytes read and written per second, `None` until a previous sample exists.
    pub disk_bytes_per_sec: Option<f64>,
    pub thread_count: Option<u32>,
    pub accessible: bool,
}

/// A node in either the application model or the process tree.
///
/// `value` is the subtree total; `own_value` is the resource consumed directly
/// by this node. For process nodes, `value = own_value + sum(child.value)`.
#[derive(Clone, Debug)]
pub struct ResourceNode {
    pub key: String,
    pub label: String,
    pub kind: NodeKind,
    pub value: f64,
    pub own_value: f64,
    pub children: Vec<ResourceNode>,
    pub path: Vec<String>,
    pub process: Option<ProcessInfo>,
    pub color_key: String,
}

impl ResourceNode {
    pub fn find_by_key(&self, key: &str) -> Option<&ResourceNode> {
        if self.key == key {
            return Some(self);
        }
        for child in &self.children {
            if let Some(found) = child.find_by_key(key) {
                return Some(found);
            }
        }
        None
    }

    /// Resolve a path of keys. The path usually starts with this node's key.
    pub fn find_by_path(&self, path: &[String]) -> Option<&ResourceNode> {
        let mut node = self;
        for key in path {
            if node.key == *key {
                continue;
            }
            node = node.children.iter().find(|child| child.key == *key)?;
        }
        Some(node)
    }

    pub fn is_leaf(&self) -> bool {
        self.children.is_empty()
    }

    pub fn node_count(&self) -> usize {
        1 + self.children.iter().map(Self::node_count).sum::<usize>()
    }
}

/// Strip the treemap-only `#self` suffix from a selection key.
pub fn base_key(key: &str) -> &str {
    key.strip_suffix("#self").unwrap_or(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn leaf(key: &str, value: f64) -> ResourceNode {
        ResourceNode {
            key: key.to_string(),
            label: key.to_string(),
            kind: NodeKind::Process,
            value,
            own_value: value,
            children: Vec::new(),
            path: vec!["root".to_string(), key.to_string()],
            process: None,
            color_key: key.to_string(),
        }
    }

    #[test]
    fn finds_nodes_by_key_and_path() {
        let root = ResourceNode {
            key: "root".to_string(),
            label: "root".to_string(),
            kind: NodeKind::Root,
            value: 3.0,
            own_value: 0.0,
            children: vec![leaf("a", 1.0), leaf("b", 2.0)],
            path: vec!["root".to_string()],
            process: None,
            color_key: "root".to_string(),
        };
        assert!(root.find_by_key("b").is_some());
        assert!(root.find_by_key("missing").is_none());
        assert_eq!(
            root.find_by_path(&["root".to_string(), "b".to_string()])
                .map(|n| n.value),
            Some(2.0)
        );
        assert_eq!(root.node_count(), 3);
    }

    #[test]
    fn self_suffix_is_stripped() {
        assert_eq!(base_key("p:1:2#self"), "p:1:2");
        assert_eq!(base_key("p:1:2"), "p:1:2");
    }
}

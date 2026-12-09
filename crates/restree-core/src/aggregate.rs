use std::cmp::Ordering;
use std::collections::BTreeMap;

use crate::metric::ResourceMetric;
use crate::model::{ProcessSample, ProcessSnapshot};
use crate::node::{NodeKind, ProcessInfo, ResourceNode};

/// How a process maps to an application.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppIdentity {
    pub key: String,
    pub display: String,
}

/// Group key and display name for one process.
///
/// Rules (MVP):
/// - macOS: the outermost `.app` bundle wins, so helpers inside a bundle join
///   their parent application.
/// - Other platforms: the normalized executable path.
/// - No executable path: the Uncategorized group.
pub fn app_identity(process: &ProcessSample) -> AppIdentity {
    if let Some(exe) = &process.exe_path {
        let path = exe.to_string_lossy().replace('\\', "/");

        if let Some(index) = path.find(".app/Contents/") {
            let bundle = &path[..index + 4];
            let display = bundle
                .rsplit('/')
                .next()
                .unwrap_or(bundle)
                .trim_end_matches(".app")
                .to_string();
            return AppIdentity {
                key: format!("bundle:{}", normalize_path(bundle)),
                display,
            };
        }

        let stem = exe
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(&process.name)
            .to_string();
        let display = known_name(&stem).unwrap_or_else(|| stem.clone());
        return AppIdentity {
            key: format!("exe:{}", normalize_path(&path)),
            display,
        };
    }

    AppIdentity {
        key: "uncategorized".to_string(),
        display: "Uncategorized".to_string(),
    }
}

fn normalize_path(path: &str) -> String {
    let mut normalized = path.replace('\\', "/");
    while normalized.len() > 1 && normalized.ends_with('/') {
        normalized.pop();
    }
    if cfg!(windows) {
        normalized.to_lowercase()
    } else {
        normalized
    }
}

fn known_name(stem: &str) -> Option<String> {
    let lower = stem.to_lowercase();
    let name = match lower.as_str() {
        "chrome" => "Google Chrome",
        "msedge" => "Microsoft Edge",
        "firefox" => "Firefox",
        "code" => "Visual Studio Code",
        "svchost" => "Windows Services (svchost)",
        "explorer" => "Windows Explorer",
        "safari" => "Safari",
        "finder" => "Finder",
        "windowserver" => "WindowServer",
        "dock" => "Dock",
        "systemuiserver" => "SystemUIServer",
        "loginwindow" => "LoginWindow",
        "python" | "python3" => "Python",
        "node" => "Node.js",
        "java" => "Java",
        "docker" => "Docker",
        "spotify" => "Spotify",
        "slack" => "Slack",
        "discord" => "Discord",
        "steam" => "Steam",
        "powershell" | "pwsh" => "PowerShell",
        "windowsterminal" | "wt" => "Windows Terminal",
        "notepad" => "Notepad",
        "cmd" => "Command Prompt",
        "msmpeng" => "Microsoft Defender",
        "searchhost" => "Windows Search",
        "startmenuexperiencehost" => "Start Menu",
        _ => return None,
    };
    Some(name.to_string())
}

pub fn process_info(process: &ProcessSample, logical_cpus: usize) -> ProcessInfo {
    ProcessInfo {
        id: process.id,
        parent_pid: process.parent_pid,
        name: process.name.clone(),
        exe_path: process
            .exe_path
            .as_ref()
            .map(|path| path.to_string_lossy().into_owned()),
        cmdline: process.cmdline.clone(),
        user: process.user.clone(),
        status: process.status,
        cpu_per_core: process.cpu_per_core,
        cpu_normalized: process.cpu_normalized(logical_cpus),
        memory_resident: process.memory_resident,
        memory_virtual: process.memory_virtual,
        memory_gpu: process.memory_gpu,
        disk_bytes_per_sec: process.disk_bytes_per_sec,
        thread_count: process.thread_count,
        accessible: process.accessible,
    }
}

pub fn sort_nodes(nodes: &mut [ResourceNode]) {
    nodes.sort_by(|a, b| {
        b.value
            .partial_cmp(&a.value)
            .unwrap_or(Ordering::Equal)
            .then_with(|| a.key.cmp(&b.key))
    });
}

fn process_leaf(
    process: &ProcessSample,
    snapshot: &ProcessSnapshot,
    metric: ResourceMetric,
) -> ResourceNode {
    let value = metric.value(process, snapshot);
    ResourceNode {
        key: process.id.key(),
        label: if process.name.is_empty() {
            format!("PID {}", process.id.pid)
        } else {
            process.name.clone()
        },
        kind: NodeKind::Process,
        value,
        own_value: value,
        children: Vec::new(),
        path: Vec::new(),
        process: Some(process_info(process, snapshot.logical_cpus)),
        color_key: String::new(),
    }
}

/// Build the Application View model: one node per application, with its
/// processes as children.
pub fn build_application_model(snapshot: &ProcessSnapshot, metric: ResourceMetric) -> ResourceNode {
    let mut groups: BTreeMap<String, (String, Vec<&ProcessSample>)> = BTreeMap::new();
    for process in &snapshot.processes {
        let identity = app_identity(process);
        groups
            .entry(identity.key)
            .or_insert_with(|| (identity.display, Vec::new()))
            .1
            .push(process);
    }

    let mut apps: Vec<ResourceNode> = groups
        .into_iter()
        .map(|(group_key, (display, processes))| {
            let app_key = format!("app:{}", group_key);
            let mut children: Vec<ResourceNode> = processes
                .iter()
                .map(|process| {
                    let mut node = process_leaf(process, snapshot, metric);
                    node.path = vec!["root".to_string(), app_key.clone(), node.key.clone()];
                    node.color_key = group_key.clone();
                    node
                })
                .collect();
            sort_nodes(&mut children);
            let value: f64 = children.iter().map(|child| child.value).sum();
            ResourceNode {
                key: app_key.clone(),
                label: display,
                kind: if group_key == "uncategorized" {
                    NodeKind::Uncategorized
                } else {
                    NodeKind::Application
                },
                value,
                own_value: 0.0,
                children,
                path: vec!["root".to_string(), app_key],
                process: None,
                color_key: group_key,
            }
        })
        .collect();

    sort_nodes(&mut apps);
    let value: f64 = apps.iter().map(|app| app.value).sum();
    ResourceNode {
        key: "root".to_string(),
        label: "All Applications".to_string(),
        kind: NodeKind::Root,
        value,
        own_value: 0.0,
        children: apps,
        path: vec!["root".to_string()],
        process: None,
        color_key: "root".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{sample, snapshot};

    #[test]
    fn groups_by_executable_path() {
        let mut a = sample(1, None, "chrome", 100, 1.0);
        let mut b = sample(2, None, "chrome", 200, 2.0);
        a.exe_path = Some("/apps/chrome.exe".into());
        b.exe_path = Some("/apps/chrome.exe".into());

        let model = build_application_model(&snapshot(vec![a, b]), ResourceMetric::MemoryResident);

        assert_eq!(model.children.len(), 1);
        assert_eq!(model.children[0].label, "Google Chrome");
        assert_eq!(model.children[0].children.len(), 2);
        assert_eq!(model.children[0].value, 300.0);
    }

    #[test]
    fn different_paths_are_different_apps() {
        let mut a = sample(1, None, "app", 100, 0.0);
        let mut b = sample(2, None, "app", 100, 0.0);
        a.exe_path = Some("/apps/a/app.exe".into());
        b.exe_path = Some("/apps/b/app.exe".into());

        let model = build_application_model(&snapshot(vec![a, b]), ResourceMetric::MemoryResident);

        assert_eq!(model.children.len(), 2);
    }

    #[test]
    fn macos_bundle_groups_helpers_with_parent_app() {
        let mut main = sample(1, None, "Google Chrome", 100, 0.0);
        main.exe_path = Some("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome".into());
        let mut helper = sample(2, None, "Helper", 50, 0.0);
        helper.exe_path = Some(
            "/Applications/Google Chrome.app/Contents/Frameworks/Helper.app/Contents/MacOS/Helper"
                .into(),
        );

        let model = build_application_model(
            &snapshot(vec![main, helper]),
            ResourceMetric::MemoryResident,
        );

        assert_eq!(model.children.len(), 1);
        assert_eq!(model.children[0].label, "Google Chrome");
        assert_eq!(model.children[0].value, 150.0);
    }

    #[test]
    fn missing_executable_path_is_uncategorized() {
        let mut process = sample(1, None, "mystery", 10, 0.0);
        process.exe_path = None;

        let model =
            build_application_model(&snapshot(vec![process]), ResourceMetric::MemoryResident);

        assert_eq!(model.children.len(), 1);
        assert_eq!(model.children[0].kind, NodeKind::Uncategorized);
    }

    #[test]
    fn application_value_equals_sum_of_processes() {
        let mut a = sample(1, None, "a", 10, 1.0);
        let mut b = sample(2, None, "a", 20, 2.0);
        a.exe_path = Some("/apps/a.exe".into());
        b.exe_path = Some("/apps/a.exe".into());
        let snap = snapshot(vec![a, b]);
        let model = build_application_model(&snap, ResourceMetric::MemoryResident);
        assert_eq!(model.value, snap.total_memory_resident() as f64);
    }
}

use std::collections::HashSet;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;
use std::time::Duration;

use eframe::egui;
use restree_collector::{format_page_in_rate, Collector, KillMode, KillReport};
use restree_core::format::{format_bytes, format_bytes_per_sec, format_percent};
use restree_core::node::{base_key, NodeKind, ProcessInfo, ResourceNode};
use restree_core::treemap::{self, LayoutMode, Rect, TreemapLayout};
use restree_core::{
    build_application_model, build_process_tree, top_processes, GpuMemoryInfo, MemoryPressure,
    ProcessId, ProcessSnapshot, ResourceMetric, SwapInfo,
};
use serde::{Deserialize, Serialize};

const SETTINGS_KEY: &str = "restree_settings";
const MAX_DETAIL_CHILDREN: usize = 200;
/// How many rows the top-process list shows.
const MAX_TOP_ROWS: usize = 50;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ViewMode {
    Applications,
    ProcessTree,
}

impl ViewMode {
    fn index(self) -> usize {
        match self {
            Self::Applications => 0,
            Self::ProcessTree => 1,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Applications => "Applications",
            Self::ProcessTree => "Process Tree",
        }
    }

    fn as_u8(self) -> u8 {
        match self {
            Self::Applications => 0,
            Self::ProcessTree => 1,
        }
    }

    fn from_u8(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::Applications),
            1 => Some(Self::ProcessTree),
            _ => None,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Persisted {
    view: u8,
    metric: u8,
    dark: bool,
    interval_ms: u64,
    root_paths: [Vec<String>; 2],
    /// Settings saved before the top-process list existed omit this field.
    #[serde(default = "default_true")]
    show_top: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Clone, PartialEq)]
struct CacheKey {
    generation: u64,
    view: ViewMode,
    metric: ResourceMetric,
    root_path: Vec<String>,
    search: String,
    width: i32,
    height: i32,
}

struct Cache {
    key: CacheKey,
    model: ResourceNode,
    layout: TreemapLayout,
    matches: HashSet<String>,
    containers: HashSet<String>,
}

#[derive(Clone)]
struct ContextTarget {
    key: String,
    label: String,
    kind: NodeKind,
    is_self: bool,
    process_ids: Vec<ProcessId>,
    subtree_ids: Vec<ProcessId>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum KillScope {
    Process,
    Subtree,
}

struct PendingKill {
    label: String,
    scope_label: String,
    ids: Vec<ProcessId>,
    mode: KillMode,
}

pub struct ResTreeApp {
    collector: Collector,
    snapshot: Option<Arc<ProcessSnapshot>>,
    generation: u64,
    view: ViewMode,
    metric: ResourceMetric,
    root_paths: [Vec<String>; 2],
    selection: Option<String>,
    search: String,
    dark: bool,
    interval_ms: u64,
    paused: bool,
    show_info: bool,
    show_top: bool,
    cache: Option<Cache>,
    sized_to_monitor: bool,
    last_monitor_size: Option<egui::Vec2>,
    context_target: Option<ContextTarget>,
    pending_kill: Option<PendingKill>,
    kill_rx: Option<Receiver<KillReport>>,
    kill_result: Option<Result<KillReport, String>>,
}

impl ResTreeApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let wake_ctx = cc.egui_ctx.clone();
        let collector = Collector::spawn(Arc::new(move || wake_ctx.request_repaint()));

        let persisted: Option<Persisted> = cc
            .storage
            .and_then(|storage| eframe::get_value(storage, SETTINGS_KEY));

        let view = persisted
            .as_ref()
            .and_then(|p| ViewMode::from_u8(p.view))
            .unwrap_or(ViewMode::Applications);
        let metric = persisted
            .as_ref()
            .and_then(|p| ResourceMetric::from_u8(p.metric))
            .filter(|metric| metric.is_available())
            .unwrap_or(ResourceMetric::MemoryResident);
        let dark = persisted.as_ref().map(|p| p.dark).unwrap_or(true);
        let interval_ms = persisted
            .as_ref()
            .map(|p| p.interval_ms.clamp(250, 5000))
            .unwrap_or(1000);
        let root_paths = persisted
            .as_ref()
            .map(|p| p.root_paths.clone())
            .unwrap_or_else(|| [vec!["root".to_string()], vec!["root".to_string()]]);
        let show_top = persisted.as_ref().map(|p| p.show_top).unwrap_or(true);

        let app = Self {
            collector,
            snapshot: None,
            generation: 0,
            view,
            metric,
            root_paths,
            selection: None,
            search: String::new(),
            dark,
            interval_ms,
            paused: false,
            show_info: false,
            show_top,
            cache: None,
            sized_to_monitor: false,
            last_monitor_size: None,
            context_target: None,
            pending_kill: None,
            kill_rx: None,
            kill_result: None,
        };
        app.collector.set_interval_ms(app.interval_ms);
        app
    }

    fn poll(&mut self) {
        let generation = self.collector.generation();
        if generation != self.generation {
            self.snapshot = self.collector.latest();
            self.generation = generation;
        }
    }

    /// On high-DPI displays the requested default window size can exceed the
    /// logical monitor size, which pushes the right and bottom panels off-screen.
    /// Shrink once, on the first frame where the monitor size is known.
    fn ensure_window_fits(&mut self, ctx: &egui::Context) {
        if self.sized_to_monitor {
            return;
        }
        let Some(monitor) = ctx.input(|i| i.viewport().monitor_size) else {
            return;
        };
        // `monitor_size` can be computed with a stale pixels-per-point on the
        // first frame, so wait until two consecutive frames agree.
        if self.last_monitor_size != Some(monitor) {
            self.last_monitor_size = Some(monitor);
            return;
        }
        self.sized_to_monitor = true;
        if ctx.input(|i| i.viewport().maximized.unwrap_or(false))
            || ctx.input(|i| i.viewport().fullscreen.unwrap_or(false))
        {
            return;
        }
        if monitor.x <= 1.0 || monitor.y <= 1.0 {
            return;
        }
        let current = ctx.input(|i| i.content_rect().size());
        let max = egui::vec2(monitor.x * 0.92, monitor.y * 0.92);
        let target = egui::vec2(current.x.min(max.x), current.y.min(max.y));
        if (target - current).length() > 1.0 {
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(target));
        }
    }

    fn toolbar(&mut self, ui: &mut egui::Ui) {
        egui::Panel::top("toolbar").show(ui, |ui| {
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                ui.heading("ResTree");
                ui.separator();

                for view in [ViewMode::Applications, ViewMode::ProcessTree] {
                    if ui
                        .selectable_label(self.view == view, view.label())
                        .clicked()
                    {
                        self.view = view;
                    }
                }

                ui.separator();
                if ui
                    .selectable_label(self.show_top, "Top processes")
                    .clicked()
                {
                    self.show_top = !self.show_top;
                }

                ui.separator();
                let selector = egui::ComboBox::from_id_salt("metric_selector")
                    .selected_text(self.metric.short_name())
                    .show_ui(ui, |ui| {
                        for metric in ResourceMetric::ALL {
                            let available = metric.is_available();
                            let response = ui.add_enabled(
                                available,
                                egui::Button::selectable(
                                    self.metric == metric,
                                    metric.short_name(),
                                ),
                            );
                            if response.clicked() {
                                self.metric = metric;
                            }
                            if !available {
                                response.on_hover_text(
                                    metric
                                        .unavailability_hint()
                                        .unwrap_or("not available on this platform"),
                                );
                            }
                        }
                    });
                // A disabled combo box item cannot show a tooltip, so explain the
                // unavailable GPU metric on the selector itself as well.
                if let Some(hint) = ResourceMetric::MemoryGpu.unavailability_hint() {
                    selector.response.on_hover_text(hint);
                }

                ui.separator();
                ui.label("Search");
                ui.add(
                    egui::TextEdit::singleline(&mut self.search)
                        .hint_text("name or PID")
                        .desired_width(170.0),
                );
                if !self.search.is_empty() && ui.small_button("x").clicked() {
                    self.search.clear();
                }

                ui.separator();
                let pause_label = if self.paused { "Resume" } else { "Pause" };
                if ui.button(pause_label).clicked() {
                    self.paused = !self.paused;
                    self.collector.set_paused(self.paused);
                }
                if ui
                    .button(if self.dark { "Light" } else { "Dark" })
                    .clicked()
                {
                    self.dark = !self.dark;
                }
                if ui.button("Info").clicked() {
                    self.show_info = true;
                }
            });

            ui.add_space(2.0);
            ui.horizontal_wrapped(|ui| {
                self.breadcrumb(ui);
                ui.separator();
                ui.label("Refresh");
                let mut ms = self.interval_ms as f32;
                if ui
                    .add(
                        egui::Slider::new(&mut ms, 250.0..=5000.0)
                            .suffix(" ms")
                            .logarithmic(true),
                    )
                    .changed()
                {
                    self.interval_ms = ms.round() as u64;
                    self.collector.set_interval_ms(self.interval_ms);
                }
                if let Some(snapshot) = &self.snapshot {
                    ui.separator();
                    ui.label(format!("{} processes", snapshot.process_count()));
                }
            });
            ui.add_space(4.0);
        });
    }

    fn breadcrumb(&mut self, ui: &mut egui::Ui) {
        let path = self.root_paths[self.view.index()].clone();
        let labels: Vec<String> = if let Some(cache) = &self.cache {
            path.iter()
                .map(|key| {
                    cache
                        .model
                        .find_by_key(key)
                        .map(|node| node.label.clone())
                        .unwrap_or_else(|| key.clone())
                })
                .collect()
        } else {
            path.clone()
        };

        let mut navigate_to: Option<Vec<String>> = None;
        for (index, label) in labels.iter().enumerate() {
            if index > 0 {
                ui.label(">");
            }
            if ui.link(label.as_str()).clicked() {
                navigate_to = Some(path[..=index].to_vec());
            }
        }

        if let Some(target) = navigate_to {
            self.root_paths[self.view.index()] = target;
            self.selection = None;
        }
    }

    fn status_bar(&mut self, ui: &mut egui::Ui) {
        egui::Panel::bottom("status").show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                if let Some(snapshot) = &self.snapshot {
                    status_label(
                        ui,
                        format!(
                            "Represented resident: {}",
                            format_bytes(snapshot.total_memory_resident())
                        ),
                    );
                    ui.separator();
                    status_label(ui, format!("RAM: {}", format_bytes(snapshot.total_memory)));
                    ui.separator();
                    status_label(
                        ui,
                        format!(
                            "CPU core sum: {}",
                            format_percent(snapshot.total_cpu_per_core() as f64)
                        ),
                    );
                    ui.separator();
                    status_label(
                        ui,
                        format!(
                            "CPU normalized: {}",
                            format_percent(snapshot.total_cpu_normalized() as f64)
                        ),
                    );
                    ui.separator();
                    status_label(ui, format!("{} logical CPUs", snapshot.logical_cpus));
                    if let Some(gpu) = snapshot.gpu_memory {
                        ui.separator();
                        status_label(ui, device_gpu_label(gpu));
                    }
                    if let Some(pressure) = snapshot.memory_pressure {
                        ui.separator();
                        status_label(ui, pressure_label(pressure, self.dark));
                        if let Some(hint) = self.pressure_hint(pressure) {
                            status_label(
                                ui,
                                egui::RichText::new(hint)
                                    .color(pressure_color(pressure, self.dark)),
                            );
                        }
                    }
                    if let Some(swap) = snapshot.swap {
                        ui.separator();
                        status_label(ui, swap_label(swap));
                    }
                    ui.separator();
                    status_label(
                        ui,
                        format!(
                            "Page-ins: {}",
                            format_page_in_rate(snapshot.page_ins_per_sec)
                        ),
                    );
                } else {
                    status_label(ui, "Waiting for the first sample...");
                }
            });
        });
    }

    /// What to do about the current pressure level, when it is not normal.
    ///
    /// The status bar is the place where the diagnosis has to be actionable:
    /// "Warning" alone does not tell the user that their inference model is
    /// the thing that has to shrink.
    fn pressure_hint(&self, pressure: MemoryPressure) -> Option<&'static str> {
        match pressure {
            MemoryPressure::Normal => None,
            MemoryPressure::Warning => {
                Some("memory is being compressed or paged out; expect stalls")
            }
            MemoryPressure::Critical => Some("the system is thrashing; expect long stalls"),
        }
    }

    /// A ranked table of the processes using the most of the selected metric.
    ///
    /// The treemap cannot show small rectangles, and an inference workload is
    /// usually one large process plus a long tail. This list answers "who are
    /// the top offenders" directly and gives small rectangles a selection
    /// target. It ranks every process in the snapshot, not only the subtree the
    /// treemap is drilled into, so the answer does not depend on navigation.
    fn top_panel(&mut self, ui: &mut egui::Ui) {
        if !self.show_top {
            return;
        }
        let snapshot = self.snapshot.clone();
        let metric = self.metric;
        let selected = self.selection.clone();
        let mut clicked: Option<String> = None;
        let mut hide = false;

        egui::Panel::bottom("top_processes_list")
            .default_size(260.0)
            .min_size(160.0)
            .resizable(true)
            .show(ui, |ui| {
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.heading("Top processes");
                    ui.label(
                        egui::RichText::new(format!(
                            "All processes, ranked by {}",
                            metric.display_name()
                        ))
                        .small()
                        .weak(),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("Hide").clicked() {
                            hide = true;
                        }
                    });
                });
                ui.separator();

                // The scroll area is shown even before the first sample: a panel
                // whose content does not claim the available space collapses to
                // the content height on the first frame and keeps that size.
                egui::ScrollArea::both()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        let Some(snapshot) = &snapshot else {
                            ui.label("Waiting for process data...");
                            return;
                        };
                        let rows = top_processes(snapshot, metric, MAX_TOP_ROWS);
                        if rows.is_empty() {
                            ui.label("No process reports a value for this metric yet.");
                            return;
                        }

                        egui::Grid::new("top_processes_grid")
                            .num_columns(if cfg!(windows) { 8 } else { 7 })
                            .striped(true)
                            .spacing([10.0, 3.0])
                            .show(ui, |ui| {
                                ui.strong("Process");
                                ui.strong("PID");
                                ui.strong(metric.short_name());
                                ui.strong("CPU");
                                ui.strong("Resident");
                                ui.strong("Disk I/O");
                                ui.strong("GPU");
                                if cfg!(windows) {
                                    ui.strong("Commit");
                                }
                                ui.end_row();

                                for row in &rows {
                                    let is_selected = selected.as_deref() == Some(row.key.as_str());
                                    if ui
                                        .selectable_label(is_selected, shorten(&row.label, 28))
                                        .on_hover_text(row.label.as_str())
                                        .clicked()
                                    {
                                        clicked = Some(row.key.clone());
                                    }
                                    ui.label(row.pid.to_string());
                                    ui.label(metric.format_value(row.value));
                                    ui.label(format_percent(row.cpu_per_core as f64));
                                    ui.label(format_bytes(row.memory_resident));
                                    ui.label(
                                        row.disk_bytes_per_sec
                                            .map(format_bytes_per_sec)
                                            .unwrap_or_else(|| "n/a".to_string()),
                                    );
                                    ui.label(
                                        row.memory_gpu
                                            .map(format_bytes)
                                            .unwrap_or_else(|| "n/a".to_string()),
                                    );
                                    if cfg!(windows) {
                                        ui.label(format_bytes(row.memory_virtual));
                                    }
                                    ui.end_row();
                                }
                            });
                    });
            });

        if let Some(key) = clicked {
            self.selection = Some(key);
        }
        if hide {
            self.show_top = false;
        }
    }

    fn details_panel(&mut self, ui: &mut egui::Ui) {
        egui::Panel::right("details")
            .default_size(340.0)
            .resizable(true)
            .show(ui, |ui| {
                ui.add_space(6.0);
                ui.heading("Details");
                ui.separator();
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| match self.details_view() {
                        DetailsView::Empty => {
                            ui.label("No process data yet.");
                        }
                        DetailsView::Ended(key) => {
                            ui.label("The selected process has ended.");
                            ui.label(egui::RichText::new(key).monospace());
                        }
                        DetailsView::Node(data) => self.show_details(ui, data.as_ref()),
                    });
            });
    }

    fn details_view(&self) -> DetailsView {
        let Some(cache) = &self.cache else {
            return DetailsView::Empty;
        };
        if let Some(selection) = &self.selection {
            let key = base_key(selection);
            match cache.model.find_by_key(key) {
                Some(node) => DetailsView::Node(Box::new(NodeDetails::from_node(node))),
                None => DetailsView::Ended(selection.clone()),
            }
        } else {
            DetailsView::Node(Box::new(NodeDetails::from_node(&cache.model)))
        }
    }

    fn show_details(&mut self, ui: &mut egui::Ui, data: &NodeDetails) {
        ui.heading(data.label.as_str());
        ui.label(format!(
            "{} - {}",
            data.kind.label(),
            self.metric.format_value(data.value)
        ));
        ui.separator();

        if let Some(process) = &data.process {
            egui::Grid::new("process_details_grid")
                .num_columns(2)
                .spacing([10.0, 4.0])
                .show(ui, |ui| {
                    detail_row(ui, "PID", process.id.pid.to_string());
                    detail_row(
                        ui,
                        "PPID",
                        process
                            .parent_pid
                            .map(|pid| pid.to_string())
                            .unwrap_or_else(|| "-".to_string()),
                    );
                    detail_row(ui, "Start time", format_start_time(process.id.start_time));
                    detail_row(ui, "Status", format!("{:?}", process.status));
                    detail_row(
                        ui,
                        "User",
                        process
                            .user
                            .clone()
                            .unwrap_or_else(|| "unavailable".to_string()),
                    );
                    detail_row(
                        ui,
                        "CPU (core)",
                        format_percent(process.cpu_per_core as f64),
                    );
                    detail_row(
                        ui,
                        "CPU (norm)",
                        format_percent(process.cpu_normalized as f64),
                    );
                    detail_row(ui, "Resident", format_bytes(process.memory_resident));
                    detail_row(
                        ui,
                        restree_core::memory_virtual_label(),
                        format_bytes(process.memory_virtual),
                    );
                    detail_row(
                        ui,
                        "GPU memory",
                        process
                            .memory_gpu
                            .map(format_bytes)
                            .unwrap_or_else(|| "unavailable".to_string()),
                    );
                    detail_row(
                        ui,
                        "Disk I/O",
                        process
                            .disk_bytes_per_sec
                            .map(format_bytes_per_sec)
                            .unwrap_or_else(|| "n/a".to_string()),
                    );
                    detail_row(
                        ui,
                        "Threads",
                        process
                            .thread_count
                            .map(|count| count.to_string())
                            .unwrap_or_else(|| "unavailable".to_string()),
                    );
                    detail_row(
                        ui,
                        "Access",
                        if process.accessible { "ok" } else { "partial" }.to_string(),
                    );
                });

            ui.add_space(4.0);
            if let Some(path) = &process.exe_path {
                ui.label(egui::RichText::new("Executable").strong());
                ui.label(egui::RichText::new(path.as_str()).monospace());
            }
            if let Some(cmdline) = &process.cmdline {
                ui.label(egui::RichText::new("Command line").strong());
                ui.label(egui::RichText::new(cmdline.as_str()).monospace());
            }
        } else {
            ui.label(format!(
                "Aggregate: {}",
                self.metric.format_value(data.value)
            ));
            ui.label(format!("{} direct children", data.total_children));
        }

        if !data.children.is_empty() {
            ui.separator();
            ui.label(
                egui::RichText::new(if data.kind.is_application() {
                    "Processes"
                } else {
                    "Children"
                })
                .strong(),
            );

            let mut clicked: Option<String> = None;
            for child in &data.children {
                let label = format!("{}  {}", child.label, self.metric.format_value(child.value));
                let selected = self.selection.as_deref() == Some(child.key.as_str());
                if ui.selectable_label(selected, label).clicked() {
                    clicked = Some(child.key.clone());
                }
            }
            if data.total_children > data.children.len() {
                ui.label(format!(
                    "Showing {} of {} children.",
                    data.children.len(),
                    data.total_children
                ));
            }
            if let Some(key) = clicked {
                self.selection = Some(key);
            }
        }
    }

    fn central_panel(&mut self, ui: &mut egui::Ui) {
        egui::CentralPanel::default().show(ui, |ui| {
            let available = ui.available_size();
            let (response, painter) = ui.allocate_painter(available, egui::Sense::click_and_drag());
            let canvas = response.rect;
            painter.rect_filled(
                canvas,
                egui::CornerRadius::ZERO,
                ui.visuals().extreme_bg_color,
            );

            self.ensure_cache(canvas.width(), canvas.height());

            let mut selection_action: Option<Option<String>> = None;
            let mut drill_key: Option<String> = None;
            let mut secondary_click = false;
            let mut new_context: Option<ContextTarget> = None;
            let menu_target: Option<ContextTarget>;
            let mut menu_action: Option<(KillMode, KillScope)> = None;

            {
                let Some(cache) = &self.cache else {
                    painter.text(
                        canvas.center(),
                        egui::Align2::CENTER_CENTER,
                        "Waiting for process data...",
                        egui::FontId::proportional(16.0),
                        ui.visuals().text_color(),
                    );
                    return;
                };

                let hover_item = response.hover_pos().and_then(|pos| {
                    cache
                        .layout
                        .hit(pos.x - canvas.left(), pos.y - canvas.top())
                });

                // Fills and borders.
                for item in &cache.layout.items {
                    let rect = to_screen(canvas, item.rect);
                    let color = color_for(&item.color_key, self.dark, item.is_self);
                    let matched =
                        self.search.is_empty() || cache.matches.contains(base_key(&item.key));
                    let fill = if matched { color } else { dim_color(color) };
                    let is_container = cache.containers.contains(&item.key);
                    let inset = inset_for_depth(item.depth, is_container);
                    let fill_rect = rect.shrink(inset);
                    if fill_rect.is_positive() {
                        painter.rect_filled(fill_rect, egui::CornerRadius::ZERO, fill);
                    }

                    // Containers are outlined at a depth-dependent weight; leaves
                    // keep the thin separating line. This is what lets a parent
                    // frame read as containing its children rather than as a
                    // sibling of them.
                    if is_container {
                        // A stroke that wide on a tiny rectangle paints the whole
                        // block solid, so the width is capped by what the rect can
                        // actually show without swallowing its interior.
                        let width =
                            container_border_width(item.depth).min(max_workable_border(rect));
                        if width >= MIN_BORDER_WIDTH {
                            painter.rect_stroke(
                                rect,
                                egui::CornerRadius::ZERO,
                                egui::Stroke::new(width, border_color(self.dark)),
                                egui::StrokeKind::Inside,
                            );
                        } else if fill_rect.is_positive() {
                            // Too small for a frame: a hairline still separates it
                            // from its neighbours without hiding the fill.
                            painter.rect_stroke(
                                rect,
                                egui::CornerRadius::ZERO,
                                egui::Stroke::new(MIN_BORDER_WIDTH, border_color(self.dark)),
                                egui::StrokeKind::Inside,
                            );
                        }
                    } else {
                        painter.rect_stroke(
                            fill_rect,
                            egui::CornerRadius::ZERO,
                            egui::Stroke::new(1.0, border_color(self.dark)),
                            egui::StrokeKind::Inside,
                        );
                    }
                }

                // Container badges are drawn after leaf labels so they stay legible.
                // Nested containers can share a top-left corner; only the deepest badge
                // is drawn there, otherwise ancestor badges peek out from behind it.
                let badges = container_badges(
                    &painter,
                    &cache.layout,
                    &cache.containers,
                    canvas,
                    self.metric,
                );

                // Labels: leaves first, then container badges on top.
                for item in &cache.layout.items {
                    if cache.containers.contains(&item.key) {
                        continue;
                    }
                    let rect = to_screen(canvas, item.rect);
                    let fill = color_for(&item.color_key, self.dark, item.is_self);
                    let label_origin = rect.min + egui::vec2(3.0, 2.0);
                    // A leaf at its container's top-left corner would be covered by the
                    // container badge; move it just below the badge instead.
                    let y_offset = badges
                        .iter()
                        .filter(|badge| badge.rect.contains(label_origin))
                        .map(|badge| badge.rect.bottom())
                        .reduce(|a, b| a.max(b))
                        .map(|bottom| (bottom + 2.0 - label_origin.y).max(0.0))
                        .unwrap_or(0.0);
                    draw_leaf_label(
                        &painter,
                        rect,
                        &item.label,
                        item.value,
                        self.metric,
                        fill,
                        y_offset,
                    );
                }
                for badge in &badges {
                    badge.paint(&painter);
                }

                if let Some(item) = hover_item {
                    let rect = to_screen(canvas, item.rect);
                    painter.rect_stroke(
                        rect,
                        egui::CornerRadius::ZERO,
                        egui::Stroke::new(2.0, egui::Color32::from_rgb(255, 210, 80)),
                        egui::StrokeKind::Inside,
                    );
                }

                if let Some(selection) = &self.selection {
                    if let Some(item) = cache.layout.find(selection) {
                        let rect = to_screen(canvas, item.rect);
                        painter.rect_stroke(
                            rect,
                            egui::CornerRadius::ZERO,
                            egui::Stroke::new(2.0, ui.visuals().selection.stroke.color),
                            egui::StrokeKind::Inside,
                        );
                    }
                }

                // Hide the hover tooltip while the context menu is open: tooltips render
                // above popups, so otherwise the process info would cover the menu.
                let context_menu_active =
                    response.secondary_clicked() || self.context_target.is_some();
                if let Some(item) = hover_item {
                    if !context_menu_active {
                        if let Some(node) = cache.model.find_by_key(base_key(&item.key)) {
                            egui::Tooltip::for_widget(&response)
                                .at_pointer()
                                .show(|ui| {
                                    ui.strong(node.label.as_str());
                                    if let Some(process) = &node.process {
                                        ui.label(format!(
                                            "PID {}  PPID {}",
                                            process.id.pid,
                                            process
                                                .parent_pid
                                                .map(|pid| pid.to_string())
                                                .unwrap_or_else(|| "-".to_string())
                                        ));
                                        ui.label(format!(
                                            "CPU {} core / {} norm",
                                            format_percent(process.cpu_per_core as f64),
                                            format_percent(process.cpu_normalized as f64)
                                        ));
                                        ui.label(format!(
                                            "Resident {}",
                                            format_bytes(process.memory_resident)
                                        ));
                                        ui.label(format!(
                                            "Virtual {}",
                                            format_bytes(process.memory_virtual)
                                        ));
                                        if let Some(gpu) = process.memory_gpu {
                                            ui.label(format!("GPU {}", format_bytes(gpu)));
                                        }
                                        if let Some(rate) = process.disk_bytes_per_sec {
                                            ui.label(format!(
                                                "Disk I/O {}",
                                                format_bytes_per_sec(rate)
                                            ));
                                        }
                                        if let Some(path) = &process.exe_path {
                                            ui.label(
                                                egui::RichText::new(path.as_str()).monospace(),
                                            );
                                        }
                                    } else {
                                        ui.label(self.metric.format_value(node.value));
                                        ui.label(format!("{} processes", node.children.len()));
                                    }
                                    if cache.model.value > 0.0 {
                                        ui.label(format!(
                                            "{:.1}% of represented total",
                                            node.value / cache.model.value * 100.0
                                        ));
                                    }
                                });
                        }
                    }
                }

                if response.clicked() {
                    if let Some(pos) = response.interact_pointer_pos() {
                        let hit = cache
                            .layout
                            .hit(pos.x - canvas.left(), pos.y - canvas.top())
                            .map(|item| item.key.clone());
                        selection_action = Some(hit);
                    }
                }
                if response.double_clicked() {
                    if let Some(pos) = response.interact_pointer_pos() {
                        drill_key = cache
                            .layout
                            .hit(pos.x - canvas.left(), pos.y - canvas.top())
                            .map(|item| item.key.clone());
                    }
                }

                if response.secondary_clicked() {
                    secondary_click = true;
                    if let Some(pos) = response.interact_pointer_pos() {
                        let hit = cache
                            .layout
                            .hit(pos.x - canvas.left(), pos.y - canvas.top());
                        new_context = hit.and_then(|item| {
                            build_context_target(&cache.model, base_key(&item.key), item.is_self)
                        });
                    }
                }

                menu_target = if secondary_click {
                    new_context.clone()
                } else {
                    self.context_target.clone()
                };

                // Skip the popup entirely when the click landed on empty space, so no
                // "no process here" menu appears; an already-open menu still renders.
                if menu_target.is_some() || response.context_menu_opened() {
                    response.context_menu(|ui| {
                        let Some(target) = &menu_target else {
                            return;
                        };
                        ui.label(egui::RichText::new(target.label.as_str()).strong());
                        ui.separator();
                        match target.kind {
                            NodeKind::Root => {
                                ui.label("No kill action for the root.");
                            }
                            NodeKind::Application
                            | NodeKind::Uncategorized
                            | NodeKind::OrphanGroup => {
                                let noun = if target.kind == NodeKind::OrphanGroup {
                                    "orphan group"
                                } else {
                                    "application"
                                };
                                let count = target.subtree_ids.len();
                                let processes = format!(
                                    "{count} process{}",
                                    if count == 1 { "" } else { "es" }
                                );
                                if ui
                                    .button(format!("Terminate {noun} ({processes})"))
                                    .clicked()
                                {
                                    menu_action = Some((KillMode::Graceful, KillScope::Subtree));
                                    ui.close();
                                }
                                if ui
                                    .button(format!("Force kill {noun} ({processes})"))
                                    .clicked()
                                {
                                    menu_action = Some((KillMode::Force, KillScope::Subtree));
                                    ui.close();
                                }
                            }
                            NodeKind::Process => {
                                if ui.button("Terminate process").clicked() {
                                    menu_action = Some((KillMode::Graceful, KillScope::Process));
                                    ui.close();
                                }
                                if ui.button("Force kill process").clicked() {
                                    menu_action = Some((KillMode::Force, KillScope::Process));
                                    ui.close();
                                }
                                if !target.is_self && target.subtree_ids.len() > 1 {
                                    ui.separator();
                                    let count = target.subtree_ids.len();
                                    if ui
                                        .button(format!(
                                            "Terminate process tree ({count} processes)"
                                        ))
                                        .clicked()
                                    {
                                        menu_action =
                                            Some((KillMode::Graceful, KillScope::Subtree));
                                        ui.close();
                                    }
                                    if ui
                                        .button(format!(
                                            "Force kill process tree ({count} processes)"
                                        ))
                                        .clicked()
                                    {
                                        menu_action = Some((KillMode::Force, KillScope::Subtree));
                                        ui.close();
                                    }
                                }
                            }
                        }
                    });
                }
            }

            if secondary_click {
                self.context_target = new_context.clone();
                if let Some(target) = &new_context {
                    self.selection = Some(target.key.clone());
                }
            } else if !response.context_menu_opened() {
                self.context_target = None;
            }

            if let Some((mode, scope)) = menu_action {
                if let Some(target) = menu_target {
                    let ids = match scope {
                        KillScope::Process => target.process_ids.clone(),
                        KillScope::Subtree => target.subtree_ids.clone(),
                    };
                    if !ids.is_empty() {
                        let scope_label = match (target.kind, scope) {
                            (NodeKind::Process, KillScope::Process) => "process".to_string(),
                            (NodeKind::Process, KillScope::Subtree) => {
                                format!("process tree ({} processes)", ids.len())
                            }
                            (NodeKind::OrphanGroup, _) => {
                                format!("orphan group ({} processes)", ids.len())
                            }
                            _ => format!("application ({} processes)", ids.len()),
                        };
                        self.pending_kill = Some(PendingKill {
                            label: target.label.clone(),
                            scope_label,
                            ids,
                            mode,
                        });
                    }
                }
            }

            if let Some(action) = selection_action {
                self.selection = action;
            }
            if let Some(key) = drill_key {
                self.drill_down(&key);
            }
        });
    }

    fn drill_down(&mut self, key: &str) {
        let key = base_key(key);
        let path = self
            .cache
            .as_ref()
            .and_then(|cache| cache.model.find_by_key(key))
            .map(|node| node.path.clone());
        if let Some(path) = path {
            if path.len() > 1 {
                self.root_paths[self.view.index()] = path;
                self.selection = Some(key.to_string());
            }
        }
    }

    fn ensure_cache(&mut self, width: f32, height: f32) {
        let Some(snapshot) = self.snapshot.clone() else {
            self.cache = None;
            return;
        };

        let view = self.view;
        let metric = self.metric;
        let incoming_root_path = self.root_paths[view.index()].clone();
        let width_px = width.round().max(1.0) as i32;
        let height_px = height.round().max(1.0) as i32;

        let incoming_key = CacheKey {
            generation: self.generation,
            view,
            metric,
            root_path: incoming_root_path.clone(),
            search: self.search.clone(),
            width: width_px,
            height: height_px,
        };
        if self
            .cache
            .as_ref()
            .map(|cache| cache.key == incoming_key)
            .unwrap_or(false)
        {
            return;
        }

        let model = match view {
            ViewMode::Applications => build_application_model(&snapshot, metric),
            ViewMode::ProcessTree => build_process_tree(&snapshot, metric),
        };

        if let Some(selection) = &self.selection {
            if model.find_by_key(base_key(selection)).is_none() {
                self.selection = None;
            }
        }

        let mut root_path = incoming_root_path;
        let display_root = if root_path.len() <= 1 {
            model.clone()
        } else {
            match model.find_by_path(&root_path) {
                Some(node) => node.clone(),
                None => {
                    root_path = vec![model.key.clone()];
                    model.clone()
                }
            }
        };
        self.root_paths[view.index()] = root_path.clone();

        let mode = match view {
            ViewMode::Applications => LayoutMode::Flat,
            ViewMode::ProcessTree => LayoutMode::Nested,
        };
        let bounds = Rect::new(0.0, 0.0, width.max(1.0), height.max(1.0));
        let layout = treemap::layout(&display_root, bounds, mode);

        let containers: HashSet<String> = layout
            .items
            .iter()
            .filter_map(|item| item.parent_key.clone())
            .collect();
        let matches = if self.search.is_empty() {
            HashSet::new()
        } else {
            compute_matches(&model, &self.search)
        };

        self.cache = Some(Cache {
            key: CacheKey {
                generation: self.generation,
                view,
                metric,
                root_path,
                search: self.search.clone(),
                width: width_px,
                height: height_px,
            },
            model,
            layout,
            matches,
            containers,
        });
    }

    fn info_window(&mut self, ctx: &egui::Context) {
        if !self.show_info {
            return;
        }
        let mut open = self.show_info;
        egui::Window::new("About ResTree")
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_width(540.0)
            .show(ctx, |ui| {
                ui.heading("ResTree");
                ui.label("Real-time process resource treemap.");
                ui.separator();
                ui.label(egui::RichText::new("Metrics").strong());
                ui.label(ResourceMetric::MemoryResident.description());
                ui.label(ResourceMetric::CpuPerCore.description());
                ui.label(ResourceMetric::CpuNormalized.description());
                ui.label(ResourceMetric::DiskIo.description());
                ui.label(ResourceMetric::MemoryGpu.description());
                ui.separator();
                ui.label(egui::RichText::new("Accounting").strong());
                ui.label(
                    "The treemap root is the sum of represented process values, not total \
                     physical RAM. Shared pages may be counted in more than one process.",
                );
                ui.label(
                    "Process Tree View: a parent rectangle equals its own value plus all child \
                     subtrees. The (self) rectangle is the parent's own share.",
                );
                ui.separator();
                ui.label(egui::RichText::new("Top processes").strong());
                ui.label(
                    "The Top processes panel ranks every process by the selected metric, largest \
                     first, and lists the figures the treemap cannot show at a glance. Click a \
                     row to select that process in the details panel. Processes with no value \
                     for the metric (no GPU figure, or no disk sample yet) are left out, and the \
                     list is machine-wide even when the treemap is drilled into a subtree.",
                );
                ui.separator();
                ui.label(egui::RichText::new("Memory pressure and swap").strong());
                ui.label(
                    "Memory pressure is the machine-wide signal that the system is short of \
                     RAM. A running process can then be slow with no high CPU and no resident \
                     memory near total RAM, because the system is compressing memory or reading \
                     pages back from the SSD.",
                );
                ui.label(
                    "- macOS reports Normal, Warning and Critical (kern.memorystatus_vm_pressure_level).",
                );
                ui.label(
                    "- Windows exposes only a low-memory condition, shown as Warning; it has no \
                     graded level.",
                );
                ui.label(
                    "- Swap is the macOS swap file (vm.swapusage) and, on Windows, commit charge \
                     beyond physical RAM.",
                );
                ui.label(
                    "- Page-ins per second is the rate pages are read back from storage. On macOS \
                     it is the change in the cumulative host_statistics64 counter over the real \
                     sampling interval; on Windows it is the PDH Pages Input/sec counter. The \
                     first sample reports n/a because there is nothing to measure against.",
                );
                ui.label(
                    "- There is no per-process swap figure on macOS, and the Windows commit \
                     figure is the process's private commit (Task Manager's \"Commit size\"), \
                     labelled \"Commit (pagefile)\" in the details panel.",
                );
                ui.separator();
                ui.label(egui::RichText::new("Killing").strong());
                ui.label(
                    "Right-click a rectangle to terminate or force-kill a process, application \
                     or process tree. Windows graceful termination uses WM_CLOSE for GUI windows \
                     or Ctrl-C for console processes.",
                );
                ui.separator();
                ui.label(egui::RichText::new("Limitations").strong());
                ui.label("- Runs non-elevated; protected processes may show missing fields.");
                ui.label(
                    "- Windows reports Working Set; macOS reports Resident Memory. Private and \
                     footprint metrics are not included in this MVP.",
                );
                ui.label(
                    "- Application grouping uses normalized executable paths and a small \
                     known-name table; all svchost.exe processes are grouped together.",
                );
                ui.label("- Thread and handle counts are not available in this MVP.");
            });
        self.show_info = open;
    }

    fn poll_kill(&mut self, ctx: &egui::Context) {
        let Some(receiver) = &self.kill_rx else {
            return;
        };
        match receiver.try_recv() {
            Ok(report) => {
                self.kill_result = Some(Ok(report));
                self.kill_rx = None;
            }
            Err(TryRecvError::Empty) => {
                ctx.request_repaint_after(Duration::from_millis(100));
            }
            Err(TryRecvError::Disconnected) => {
                self.kill_rx = None;
                self.kill_result = Some(Err("the kill worker stopped unexpectedly".to_string()));
            }
        }
    }

    fn start_kill(&mut self, pending: PendingKill) {
        let (sender, receiver) = mpsc::channel();
        let ids = pending.ids;
        let mode = pending.mode;
        std::thread::spawn(move || {
            let report = restree_collector::kill_processes(&ids, mode);
            let _ = sender.send(report);
        });
        self.kill_rx = Some(receiver);
    }

    fn kill_dialogs(&mut self, ctx: &egui::Context) {
        if let Some(pending) = self.pending_kill.take() {
            let mut confirm = false;
            let mut cancel = false;
            let modal = egui::Modal::new(egui::Id::unique("kill_confirm")).show(ctx, |ui| {
                ui.set_width(420.0);
                let verb = match pending.mode {
                    KillMode::Graceful => "Terminate",
                    KillMode::Force => "Force kill",
                };
                ui.heading(format!("{verb} {}?", pending.scope_label));
                ui.add_space(4.0);
                ui.label(egui::RichText::new(pending.label.as_str()).strong());
                if pending.ids.len() == 1 {
                    ui.label(format!("PID {}", pending.ids[0].pid));
                } else {
                    ui.label(format!("{} processes", pending.ids.len()));
                    let pids: Vec<String> = pending
                        .ids
                        .iter()
                        .take(8)
                        .map(|id| id.pid.to_string())
                        .collect();
                    ui.label(format!(
                        "PIDs: {}{}",
                        pids.join(", "),
                        if pending.ids.len() > pids.len() {
                            ", ..."
                        } else {
                            ""
                        }
                    ));
                }
                ui.add_space(6.0);
                match pending.mode {
                    KillMode::Graceful => {
                        ui.label("The process is asked to exit and may ignore the request.");
                    }
                    KillMode::Force => {
                        ui.label("This cannot be undone. Unsaved work will be lost.");
                    }
                }
                if cfg!(windows) && pending.mode == KillMode::Graceful {
                    ui.label(
                        "Windows: GUI apps receive WM_CLOSE; console apps receive Ctrl-C, \
                         which is also delivered to other processes sharing the console.",
                    );
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    let confirm_label = match pending.mode {
                        KillMode::Graceful => "Terminate",
                        KillMode::Force => "Force kill",
                    };
                    if ui.button(confirm_label).clicked() {
                        confirm = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                });
            });
            if confirm {
                self.start_kill(pending);
            } else if !cancel && !modal.should_close() {
                self.pending_kill = Some(pending);
            }
        }

        if self.kill_rx.is_some() {
            egui::Modal::new(egui::Id::unique("kill_progress")).show(ctx, |ui| {
                ui.set_width(280.0);
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Killing processes...");
                });
            });
        }

        if let Some(result) = self.kill_result.take() {
            let mut close = false;
            let modal = egui::Modal::new(egui::Id::unique("kill_result")).show(ctx, |ui| {
                ui.set_width(460.0);
                match &result {
                    Ok(report) => {
                        let verb = match report.mode {
                            KillMode::Graceful => "Terminated",
                            KillMode::Force => "Force-killed",
                        };
                        if report.all_succeeded() {
                            ui.heading(format!(
                                "{verb} {} process{}.",
                                report.requested,
                                if report.requested == 1 { "" } else { "es" }
                            ));
                        } else {
                            ui.heading(format!(
                                "{verb} {} of {} processes.",
                                report.succeeded, report.requested
                            ));
                            ui.separator();
                            ui.label("Failures:");
                            egui::ScrollArea::vertical()
                                .max_height(180.0)
                                .show(ui, |ui| {
                                    for failure in &report.failures {
                                        ui.label(format!(
                                            "PID {}: {}",
                                            failure.id.pid, failure.error
                                        ));
                                    }
                                });
                        }
                    }
                    Err(error) => {
                        ui.heading("Kill failed");
                        ui.label(error.as_str());
                    }
                }
                ui.add_space(8.0);
                if ui.button("OK").clicked() {
                    close = true;
                }
            });
            if !close && !modal.should_close() {
                self.kill_result = Some(result);
            }
        }
    }
}

impl eframe::App for ResTreeApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.ensure_window_fits(ui.ctx());
        self.poll();
        self.poll_kill(ui.ctx());
        ui.ctx().set_theme(if self.dark {
            egui::ThemePreference::Dark
        } else {
            egui::ThemePreference::Light
        });

        self.toolbar(ui);
        self.status_bar(ui);
        self.details_panel(ui);
        self.top_panel(ui);
        self.central_panel(ui);
        self.info_window(ui.ctx());
        self.kill_dialogs(ui.ctx());
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        let persisted = Persisted {
            view: self.view.as_u8(),
            metric: self.metric.as_u8(),
            dark: self.dark,
            interval_ms: self.interval_ms,
            root_paths: self.root_paths.clone(),
            show_top: self.show_top,
        };
        eframe::set_value(storage, SETTINGS_KEY, &persisted);
    }
}

enum DetailsView {
    Empty,
    Ended(String),
    Node(Box<NodeDetails>),
}

struct NodeDetails {
    label: String,
    kind: NodeKind,
    value: f64,
    process: Option<ProcessInfo>,
    children: Vec<ChildDetails>,
    total_children: usize,
}

struct ChildDetails {
    key: String,
    label: String,
    value: f64,
}

impl NodeDetails {
    fn from_node(node: &ResourceNode) -> Self {
        let total_children = node.children.len();
        let children = node
            .children
            .iter()
            .take(MAX_DETAIL_CHILDREN)
            .map(|child| ChildDetails {
                key: child.key.clone(),
                label: child.label.clone(),
                value: child.value,
            })
            .collect();
        Self {
            label: node.label.clone(),
            kind: node.kind,
            value: node.value,
            process: node.process.clone(),
            children,
            total_children,
        }
    }
}

fn detail_row(ui: &mut egui::Ui, key: &str, value: String) {
    ui.label(key);
    ui.label(value);
    ui.end_row();
}

/// One status-bar item, kept on a single line.
///
/// The status row wraps between items; without this a value such as
/// `Page-ins: 22.2/s` is split at the space and the number lands alone on the
/// next line.
fn status_label(ui: &mut egui::Ui, text: impl Into<egui::WidgetText>) -> egui::Response {
    ui.add(egui::Label::new(text).wrap_mode(egui::TextWrapMode::Extend))
}

/// Truncate a name for a fixed-width table column.
///
/// Process names can be long enough to push every other column out of the
/// panel; the full name is still available in the row's tooltip and the details
/// panel.
fn shorten(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_none() {
        return head;
    }
    let mut shortened: String = head.chars().take(max_chars.saturating_sub(1)).collect();
    shortened.push('…');
    shortened
}

/// Status-bar text for device-level GPU memory.
fn device_gpu_label(gpu: GpuMemoryInfo) -> String {
    match gpu.total {
        Some(total) => format!("GPU: {} / {}", format_bytes(gpu.used), format_bytes(total)),
        None => format!("GPU: {} in use", format_bytes(gpu.used)),
    }
}

/// Status-bar text for the machine-wide memory pressure level.
fn pressure_label(pressure: MemoryPressure, dark: bool) -> egui::RichText {
    egui::RichText::new(format!("Memory pressure: {}", pressure.label()))
        .color(pressure_color(pressure, dark))
}

fn pressure_color(pressure: MemoryPressure, dark: bool) -> egui::Color32 {
    match pressure {
        MemoryPressure::Normal => {
            if dark {
                egui::Color32::from_rgb(150, 200, 150)
            } else {
                egui::Color32::from_rgb(40, 110, 40)
            }
        }
        MemoryPressure::Warning => {
            if dark {
                egui::Color32::from_rgb(230, 180, 90)
            } else {
                egui::Color32::from_rgb(150, 95, 0)
            }
        }
        MemoryPressure::Critical => {
            if dark {
                egui::Color32::from_rgb(240, 120, 120)
            } else {
                egui::Color32::from_rgb(170, 30, 30)
            }
        }
    }
}

/// Status-bar text for swap.
///
/// `SwapInfo::new` rejects a zero total, so this normally divides by a real
/// capacity; the guard remains because the fields are public.
fn swap_label(swap: SwapInfo) -> String {
    let percent = if swap.total == 0 {
        0.0
    } else {
        swap.used as f64 / swap.total as f64 * 100.0
    };
    format!(
        "Swap: {} / {} ({})",
        format_bytes(swap.used),
        format_bytes(swap.total),
        format_percent(percent)
    )
}

fn format_start_time(seconds: u64) -> String {
    if seconds == 0 {
        "unavailable".to_string()
    } else {
        format!("{} s since epoch", seconds)
    }
}

fn build_context_target(model: &ResourceNode, key: &str, is_self: bool) -> Option<ContextTarget> {
    let node = model.find_by_key(key)?;
    if node.kind == NodeKind::Root {
        return None;
    }

    let mut process_ids = Vec::new();
    if let Some(process) = &node.process {
        process_ids.push(process.id);
    }
    let mut subtree_ids = Vec::new();
    collect_process_ids_postorder(node, &mut subtree_ids);
    if process_ids.is_empty() && subtree_ids.is_empty() {
        return None;
    }

    Some(ContextTarget {
        key: key.to_string(),
        label: node.label.clone(),
        kind: node.kind,
        is_self,
        process_ids,
        subtree_ids,
    })
}

fn collect_process_ids_postorder(node: &ResourceNode, out: &mut Vec<ProcessId>) {
    for child in &node.children {
        collect_process_ids_postorder(child, out);
    }
    if let Some(process) = &node.process {
        out.push(process.id);
    }
}

fn compute_matches(root: &ResourceNode, query: &str) -> HashSet<String> {
    fn visit(node: &ResourceNode, query: &str, out: &mut HashSet<String>) -> bool {
        let self_match = node.label.to_lowercase().contains(query)
            || node
                .process
                .as_ref()
                .map(|process| process.id.pid.to_string().contains(query))
                .unwrap_or(false);
        let mut child_match = false;
        for child in &node.children {
            if visit(child, query, out) {
                child_match = true;
            }
        }
        if self_match || child_match {
            out.insert(node.key.clone());
            true
        } else {
            false
        }
    }

    let mut out = HashSet::new();
    visit(root, &query.to_lowercase(), &mut out);
    out
}

fn to_screen(canvas: egui::Rect, rect: Rect) -> egui::Rect {
    egui::Rect::from_min_size(
        canvas.min + egui::vec2(rect.x, rect.y),
        egui::vec2(rect.w, rect.h),
    )
}

fn border_color(dark: bool) -> egui::Color32 {
    if dark {
        egui::Color32::from_black_alpha(130)
    } else {
        egui::Color32::from_white_alpha(170)
    }
}

/// Outline width for a nested container at `depth`.
///
/// Depth has to be readable at a glance, so outer containers get a heavier line
/// and the weight falls off with depth. The 1 px that used to be drawn at every
/// level made a parent's border indistinguishable from a child's.
fn container_border_width(depth: usize) -> f32 {
    match depth {
        0 | 1 => 3.0,
        2 => 2.5,
        _ => 2.0,
    }
}

/// Thinnest outline worth drawing, in points.
const MIN_BORDER_WIDTH: f32 = 1.0;

/// The widest stroke a rectangle can carry without swallowing its interior.
///
/// An inside stroke covers `width` points on each of the four edges, so a border
/// thicker than half the shorter side turns the whole block into a solid outline
/// and the fill and children behind it disappear. Half is the hard limit; a small
/// margin keeps a visible interior.
fn max_workable_border(rect: egui::Rect) -> f32 {
    let short_side = rect.width().min(rect.height());
    (short_side * 0.25).max(0.0)
}

/// How far a node's fill is inset from its rectangle, in points.
///
/// The gap is what makes containment visible: a child no longer touches its
/// parent's edge, so the parent shows through as a frame instead of the two
/// merging into one block. Only nested levels inset; top-level siblings already
/// have separate rectangles.
fn inset_for_depth(depth: usize, is_container: bool) -> f32 {
    if is_container {
        // Containers inset their own fill so their children have a frame to sit in.
        1.5
    } else {
        match depth {
            0 => 0.0,
            1 => 1.0,
            _ => 1.5,
        }
    }
}

const BADGE_PADDING: egui::Vec2 = egui::Vec2::new(4.0, 2.0);

fn draw_leaf_label(
    painter: &egui::Painter,
    rect: egui::Rect,
    label: &str,
    value: f64,
    metric: ResourceMetric,
    fill: egui::Color32,
    y_offset: f32,
) {
    if rect.width() < 40.0 || rect.height() < 16.0 {
        return;
    }
    let area = rect.width() * rect.height();
    let size = (area.sqrt() * 0.075).clamp(9.0, 17.0);
    let font = egui::FontId::proportional(size);
    let text = if rect.height() >= 34.0 {
        format!("{}\n{}", label, metric.format_value(value))
    } else {
        label.to_string()
    };
    let text_color = if luminance(fill) > 0.55 {
        egui::Color32::BLACK
    } else {
        egui::Color32::WHITE
    };
    let clipped = painter.with_clip_rect(rect.shrink(3.0));
    let galley = clipped.layout(text, font, text_color, (rect.width() - 6.0).max(1.0));
    clipped.galley(
        rect.min + egui::vec2(3.0, 2.0 + y_offset),
        galley,
        text_color,
    );
}

struct ContainerBadge {
    rect: egui::Rect,
    galley: Arc<egui::Galley>,
    depth: usize,
    origin: (i32, i32),
}

impl ContainerBadge {
    fn paint(&self, painter: &egui::Painter) {
        painter.rect_filled(
            self.rect,
            egui::CornerRadius::ZERO,
            egui::Color32::from_black_alpha(165),
        );
        painter.galley(
            self.rect.min + BADGE_PADDING,
            self.galley.clone(),
            egui::Color32::WHITE,
        );
    }
}

/// Badges for containers that are large enough to show one.
///
/// When nested containers share a top-left corner, only the deepest (most
/// specific) badge is kept so ancestor badges cannot peek out from behind it.
fn container_badges(
    painter: &egui::Painter,
    layout: &TreemapLayout,
    containers: &HashSet<String>,
    canvas: egui::Rect,
    metric: ResourceMetric,
) -> Vec<ContainerBadge> {
    let mut badges: Vec<ContainerBadge> = Vec::new();
    for item in &layout.items {
        if !containers.contains(&item.key) {
            continue;
        }
        let rect = to_screen(canvas, item.rect);
        let Some((badge_rect, galley)) =
            container_badge(painter, rect, &item.label, item.value, metric)
        else {
            continue;
        };
        let origin = (
            badge_rect.min.x.round() as i32,
            badge_rect.min.y.round() as i32,
        );
        let badge = ContainerBadge {
            rect: badge_rect,
            galley,
            depth: item.depth,
            origin,
        };
        match badges.iter_mut().find(|existing| existing.origin == origin) {
            Some(existing) if badge.depth > existing.depth => *existing = badge,
            Some(_) => {}
            None => badges.push(badge),
        }
    }
    badges
}

fn container_badge(
    painter: &egui::Painter,
    rect: egui::Rect,
    label: &str,
    value: f64,
    metric: ResourceMetric,
) -> Option<(egui::Rect, Arc<egui::Galley>)> {
    if rect.width() < 70.0 || rect.height() < 22.0 {
        return None;
    }
    let text = format!("{}  {}", label, metric.format_value(value));
    let font = egui::FontId::proportional(11.0);
    let galley = painter.layout_no_wrap(text, font, egui::Color32::WHITE);
    let badge_size = galley.size() + BADGE_PADDING * 2.0;
    let badge = egui::Rect::from_min_size(
        rect.min + egui::vec2(1.0, 1.0),
        badge_size.min(egui::vec2(
            (rect.width() - 2.0).max(1.0),
            (rect.height() - 2.0).max(1.0),
        )),
    );
    Some((badge, galley))
}

fn luminance(color: egui::Color32) -> f32 {
    let r = color.r() as f32 / 255.0;
    let g = color.g() as f32 / 255.0;
    let b = color.b() as f32 / 255.0;
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

fn color_for(key: &str, dark: bool, is_self: bool) -> egui::Color32 {
    if key == "root" || key == "orphans" {
        return if dark {
            egui::Color32::from_gray(70)
        } else {
            egui::Color32::from_gray(190)
        };
    }
    let hue = (fnv1a(key) % 360) as f32 / 360.0;
    let (saturation, value) = if dark { (0.55, 0.78) } else { (0.42, 0.86) };
    let color = hsv_to_rgb(hue, saturation, value);
    if is_self {
        scale_color(color, 0.72)
    } else {
        color
    }
}

fn dim_color(color: egui::Color32) -> egui::Color32 {
    let gray = ((color.r() as u16 + color.g() as u16 + color.b() as u16) / 3) as u8;
    egui::Color32::from_rgb(gray / 2, gray / 2, gray / 2)
}

fn scale_color(color: egui::Color32, factor: f32) -> egui::Color32 {
    let scale = |channel: u8| (channel as f32 * factor).clamp(0.0, 255.0) as u8;
    egui::Color32::from_rgb(scale(color.r()), scale(color.g()), scale(color.b()))
}

fn hsv_to_rgb(h: f32, s: f32, v: f32) -> egui::Color32 {
    let h = h.rem_euclid(1.0);
    let sector = (h * 6.0).floor();
    let fraction = h * 6.0 - sector;
    let p = v * (1.0 - s);
    let q = v * (1.0 - fraction * s);
    let t = v * (1.0 - (1.0 - fraction) * s);
    let (r, g, b) = match sector as i32 % 6 {
        0 => (v, t, p),
        1 => (q, v, p),
        2 => (p, v, t),
        3 => (p, q, v),
        4 => (t, p, v),
        _ => (v, p, q),
    };
    egui::Color32::from_rgb((r * 255.0) as u8, (g * 255.0) as u8, (b * 255.0) as u8)
}

fn fnv1a(text: &str) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in text.bytes() {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_names_are_shortened_for_the_table() {
        assert_eq!(shorten("chrome", 10), "chrome");
        assert_eq!(shorten("abcdef", 6), "abcdef");
        assert_eq!(shorten("abcdef", 4), "abc…");
        // The result never exceeds the column budget, even at one character.
        assert_eq!(shorten("abcdef", 1), "…");
    }

    #[test]
    fn hsv_colors_are_opaque_and_distinct() {
        let a = color_for("exe:/apps/a.exe", true, false);
        let b = color_for("exe:/apps/b.exe", true, false);
        assert_eq!(a.a(), 255);
        assert_ne!(a, b);
    }

    #[test]
    fn match_collects_ancestors() {
        let root = ResourceNode {
            key: "root".to_string(),
            label: "All".to_string(),
            kind: NodeKind::Root,
            value: 10.0,
            own_value: 0.0,
            children: vec![ResourceNode {
                key: "app:a".to_string(),
                label: "Alpha".to_string(),
                kind: NodeKind::Application,
                value: 10.0,
                own_value: 0.0,
                children: vec![ResourceNode {
                    key: "p:1:2".to_string(),
                    label: "child".to_string(),
                    kind: NodeKind::Process,
                    value: 10.0,
                    own_value: 10.0,
                    children: vec![],
                    path: vec![],
                    process: None,
                    color_key: "a".to_string(),
                }],
                path: vec![],
                process: None,
                color_key: "a".to_string(),
            }],
            path: vec![],
            process: None,
            color_key: "root".to_string(),
        };

        let matches = compute_matches(&root, "alpha");
        assert!(matches.contains("root"));
        assert!(matches.contains("app:a"));
        assert!(!matches.contains("p:1:2"));
    }

    fn process_node(pid: u32, start_time: u64) -> ResourceNode {
        ResourceNode {
            key: ProcessId::new(pid, start_time).key(),
            label: format!("proc{pid}"),
            kind: NodeKind::Process,
            value: 1.0,
            own_value: 1.0,
            children: vec![],
            path: vec![],
            process: Some(ProcessInfo {
                id: ProcessId::new(pid, start_time),
                parent_pid: None,
                name: format!("proc{pid}"),
                exe_path: None,
                cmdline: None,
                user: None,
                status: restree_core::ProcessStatus::Running,
                cpu_per_core: 0.0,
                cpu_normalized: 0.0,
                memory_resident: 1,
                memory_virtual: 1,
                memory_gpu: Some(0),
                disk_bytes_per_sec: Some(0.0),
                thread_count: None,
                accessible: true,
            }),
            color_key: format!("p{pid}"),
        }
    }

    fn sample_model() -> ResourceNode {
        let mut parent = process_node(1, 100);
        parent.children = vec![process_node(2, 200), process_node(3, 300)];
        ResourceNode {
            key: "root".to_string(),
            label: "All".to_string(),
            kind: NodeKind::Root,
            value: 3.0,
            own_value: 0.0,
            children: vec![ResourceNode {
                key: "app:a".to_string(),
                label: "Alpha".to_string(),
                kind: NodeKind::Application,
                value: 3.0,
                own_value: 0.0,
                children: vec![parent],
                path: vec![],
                process: None,
                color_key: "a".to_string(),
            }],
            path: vec![],
            process: None,
            color_key: "root".to_string(),
        }
    }

    #[test]
    fn context_target_rejects_the_root() {
        assert!(build_context_target(&sample_model(), "root", false).is_none());
    }

    #[test]
    fn context_target_for_application_collects_every_process() {
        let target = build_context_target(&sample_model(), "app:a", false).expect("app target");
        assert_eq!(target.kind, NodeKind::Application);
        assert!(target.process_ids.is_empty());
        let pids: Vec<u32> = target.subtree_ids.iter().map(|id| id.pid).collect();
        assert_eq!(pids, vec![2, 3, 1]);
    }

    #[test]
    fn context_target_for_process_separates_self_from_subtree() {
        let key = ProcessId::new(1, 100).key();
        let target = build_context_target(&sample_model(), &key, false).expect("process target");
        assert_eq!(target.kind, NodeKind::Process);
        assert_eq!(target.process_ids, vec![ProcessId::new(1, 100)]);
        assert_eq!(target.subtree_ids.len(), 3);
    }

    #[test]
    fn border_width_shrinks_with_depth_but_stays_visible() {
        let outer = container_border_width(1);
        let middle = container_border_width(2);
        let inner = container_border_width(5);
        assert!(
            outer > middle && middle > inner,
            "weight must fall off with depth"
        );
        assert!(
            inner >= MIN_BORDER_WIDTH,
            "deep containers must stay visible"
        );
    }

    #[test]
    fn tiny_rectangles_cap_their_border_instead_of_going_solid() {
        // A 4x4 container cannot carry a 3px inside stroke: it would paint the
        // whole block. The cap leaves a visible interior.
        let tiny = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(4.0, 4.0));
        assert!(max_workable_border(tiny) < container_border_width(1));

        // A normal rectangle is unaffected by the cap.
        let normal = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(200.0, 120.0));
        assert!(max_workable_border(normal) > container_border_width(1));
    }

    #[test]
    fn border_cap_leaves_room_for_fill() {
        // The capped stroke covers at most a quarter of the short side per edge,
        // so half the short side remains as interior.
        for side in [4.0f32, 8.0, 16.0, 64.0] {
            let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(side, side));
            let width = max_workable_border(rect).min(container_border_width(1));
            let interior = side - 2.0 * width;
            assert!(
                interior > 0.0,
                "side {side} would be fully covered by a {width}px border"
            );
        }
    }

    #[test]
    fn device_gpu_label_shows_used_only_when_capacity_is_unknown() {
        let gpu = GpuMemoryInfo {
            used: 1024 * 1024 * 1024,
            total: None,
        };
        assert_eq!(device_gpu_label(gpu), "GPU: 1.0 GB in use");

        let gpu = GpuMemoryInfo {
            used: 512 * 1024 * 1024,
            total: Some(2 * 1024 * 1024 * 1024),
        };
        assert_eq!(device_gpu_label(gpu), "GPU: 512.0 MB / 2.0 GB");
    }

    #[test]
    fn swap_label_shows_used_and_total_with_a_percentage() {
        // Known answer: 2 GB of 8 GB is 25.0%.
        let swap = SwapInfo {
            used: 2 * 1024 * 1024 * 1024,
            total: 8 * 1024 * 1024 * 1024,
        };
        assert_eq!(swap_label(swap), "Swap: 2.0 GB / 8.0 GB (25.0%)");
    }

    #[test]
    fn swap_label_handles_a_fully_used_swap_file() {
        let swap = SwapInfo {
            used: 1024,
            total: 1024,
        };
        assert_eq!(swap_label(swap), "Swap: 1.0 KB / 1.0 KB (100.0%)");
    }

    #[test]
    fn pressure_labels_name_the_level_and_its_meaning() {
        assert_eq!(MemoryPressure::Normal.label(), "Normal");
        assert_eq!(MemoryPressure::Warning.label(), "Warning");
        assert_eq!(MemoryPressure::Critical.label(), "Critical");

        // The status bar renders the level text, not just a colour, so the
        // meaning survives a monochrome or high-contrast theme.
        assert_eq!(
            pressure_label(MemoryPressure::Warning, true).text(),
            "Memory pressure: Warning"
        );
    }

    #[test]
    fn pressure_colours_are_distinct_per_level() {
        let colours: Vec<_> = [
            MemoryPressure::Normal,
            MemoryPressure::Warning,
            MemoryPressure::Critical,
        ]
        .iter()
        .map(|level| pressure_color(*level, true))
        .collect();
        assert_ne!(colours[0], colours[1]);
        assert_ne!(colours[1], colours[2]);
        assert_ne!(colours[0], colours[2]);
    }
}

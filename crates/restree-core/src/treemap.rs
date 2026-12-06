use std::cmp::Ordering;

use crate::node::{NodeKind, ResourceNode};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LayoutMode {
    /// Lay out only the current root's direct children. Used by Application View.
    Flat,
    /// Lay out the full subtree, including `(self)` pseudo-nodes. Used by Process Tree View.
    Nested,
}

/// GUI-independent rectangle in treemap-local coordinates.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    pub fn area(&self) -> f64 {
        (self.w.max(0.0) as f64) * (self.h.max(0.0) as f64)
    }

    pub fn is_positive(&self) -> bool {
        self.w > 0.0 && self.h > 0.0
    }

    pub fn right(&self) -> f32 {
        self.x + self.w
    }

    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }

    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && y >= self.y && x <= self.right() && y <= self.bottom()
    }

    pub fn contains_rect(&self, other: &Rect, eps: f32) -> bool {
        other.x >= self.x - eps
            && other.y >= self.y - eps
            && other.right() <= self.right() + eps
            && other.bottom() <= self.bottom() + eps
    }
}

#[derive(Clone, Debug)]
pub struct TreemapItem {
    pub key: String,
    pub label: String,
    pub rect: Rect,
    pub depth: usize,
    pub is_self: bool,
    pub parent_key: Option<String>,
    pub kind: NodeKind,
    pub value: f64,
    pub color_key: String,
}

#[derive(Clone, Debug)]
pub struct TreemapLayout {
    pub items: Vec<TreemapItem>,
    pub bounds: Rect,
}

impl TreemapLayout {
    /// Deepest rectangle containing the point wins.
    pub fn hit(&self, x: f32, y: f32) -> Option<&TreemapItem> {
        self.items
            .iter()
            .rev()
            .find(|item| item.rect.contains(x, y))
    }

    pub fn find(&self, key: &str) -> Option<&TreemapItem> {
        self.items.iter().find(|item| item.key == key)
    }

    pub fn has_children(&self, key: &str) -> bool {
        self.items
            .iter()
            .any(|item| item.parent_key.as_deref() == Some(key))
    }
}

pub fn layout(root: &ResourceNode, bounds: Rect, mode: LayoutMode) -> TreemapLayout {
    let mut items = Vec::new();

    if root.children.is_empty() {
        if root.value > 0.0 && bounds.is_positive() {
            items.push(item_for(root, bounds, 0, false, None));
        }
    } else {
        match mode {
            LayoutMode::Flat => layout_flat(root, bounds, 0, None, &mut items),
            LayoutMode::Nested => layout_nested(root, bounds, 0, None, &mut items),
        }
    }

    TreemapLayout { items, bounds }
}

fn item_for(
    node: &ResourceNode,
    rect: Rect,
    depth: usize,
    is_self: bool,
    parent_key: Option<&str>,
) -> TreemapItem {
    TreemapItem {
        key: node.key.clone(),
        label: node.label.clone(),
        rect,
        depth,
        is_self,
        parent_key: parent_key.map(str::to_string),
        kind: node.kind,
        value: node.value,
        color_key: node.color_key.clone(),
    }
}

fn layout_flat(
    node: &ResourceNode,
    rect: Rect,
    depth: usize,
    parent_key: Option<&str>,
    out: &mut Vec<TreemapItem>,
) {
    let mut entries: Vec<&ResourceNode> = node
        .children
        .iter()
        .filter(|child| child.value > 0.0)
        .collect();
    entries.sort_by(|a, b| {
        b.value
            .partial_cmp(&a.value)
            .unwrap_or(Ordering::Equal)
            .then_with(|| a.key.cmp(&b.key))
    });

    let values: Vec<f64> = entries.iter().map(|child| child.value).collect();
    let rects = squarify(&values, rect);
    for (child, child_rect) in entries.iter().zip(rects) {
        if child_rect.is_positive() {
            out.push(item_for(child, child_rect, depth, false, parent_key));
        }
    }
}

struct Entry<'a> {
    key: String,
    label: String,
    value: f64,
    child: Option<&'a ResourceNode>,
    is_self: bool,
    color_key: String,
}

fn layout_nested<'a>(
    node: &'a ResourceNode,
    rect: Rect,
    depth: usize,
    parent_key: Option<&str>,
    out: &mut Vec<TreemapItem>,
) {
    let mut entries: Vec<Entry<'a>> = Vec::new();

    for child in &node.children {
        if child.value > 0.0 {
            entries.push(Entry {
                key: child.key.clone(),
                label: child.label.clone(),
                value: child.value,
                child: Some(child),
                is_self: false,
                color_key: child.color_key.clone(),
            });
        }
    }

    // The parent's own share is a pseudo-child so that
    // parent value = own value + sum(children) remains visible and proportional.
    if !node.children.is_empty() && node.own_value > 0.0 {
        entries.push(Entry {
            key: format!("{}#self", node.key),
            label: "(self)".to_string(),
            value: node.own_value,
            child: None,
            is_self: true,
            color_key: node.color_key.clone(),
        });
    }

    entries.sort_by(|a, b| {
        b.value
            .partial_cmp(&a.value)
            .unwrap_or(Ordering::Equal)
            .then_with(|| a.key.cmp(&b.key))
    });

    let values: Vec<f64> = entries.iter().map(|entry| entry.value).collect();
    let rects = squarify(&values, rect);

    for (entry, child_rect) in entries.iter().zip(rects) {
        if !child_rect.is_positive() {
            continue;
        }
        out.push(TreemapItem {
            key: entry.key.clone(),
            label: entry.label.clone(),
            rect: child_rect,
            depth,
            is_self: entry.is_self,
            parent_key: parent_key.map(str::to_string),
            kind: entry.child.map(|child| child.kind).unwrap_or(node.kind),
            value: entry.value,
            color_key: entry.color_key.clone(),
        });

        if let Some(child) = entry.child {
            if !child.children.is_empty() {
                layout_nested(child, child_rect, depth + 1, Some(&child.key), out);
            }
        }
    }
}

/// Squarified treemap (Bruls et al.) over positive values.
///
/// Values are laid out in the given order; callers sort by value descending for
/// stable, approximately square rectangles. Zero values receive an empty rect.
fn squarify(values: &[f64], rect: Rect) -> Vec<Rect> {
    let n = values.len();
    let mut result = vec![Rect::new(0.0, 0.0, 0.0, 0.0); n];
    let total: f64 = values.iter().copied().filter(|value| *value > 0.0).sum();
    if n == 0 || total <= 0.0 || !rect.is_positive() {
        return result;
    }

    let scale = rect.area() / total;
    let mut remaining = rect;
    let mut i = 0;

    while i < n {
        if values[i] <= 0.0 {
            i += 1;
            continue;
        }

        let mut j = i + 1;
        let mut row_sum = values[i];
        let mut best = worst_ratio(&values[i..j], row_sum, remaining, scale);

        while j < n {
            if values[j] <= 0.0 {
                j += 1;
                continue;
            }
            let new_sum = row_sum + values[j];
            let ratio = worst_ratio(&values[i..=j], new_sum, remaining, scale);
            if ratio <= best {
                best = ratio;
                row_sum = new_sum;
                j += 1;
            } else {
                break;
            }
        }

        let row_area = row_sum * scale;
        let vertical_strip = remaining.w >= remaining.h;

        let (row_rect, rest) = if vertical_strip {
            let width = ((row_area / remaining.h as f64) as f32).min(remaining.w);
            (
                Rect::new(remaining.x, remaining.y, width, remaining.h),
                Rect::new(
                    remaining.x + width,
                    remaining.y,
                    (remaining.w - width).max(0.0),
                    remaining.h,
                ),
            )
        } else {
            let height = ((row_area / remaining.w as f64) as f32).min(remaining.h);
            (
                Rect::new(remaining.x, remaining.y, remaining.w, height),
                Rect::new(
                    remaining.x,
                    remaining.y + height,
                    remaining.w,
                    (remaining.h - height).max(0.0),
                ),
            )
        };

        let mut accumulated = 0.0f64;
        for idx in i..j {
            if values[idx] <= 0.0 {
                continue;
            }
            let start_fraction = accumulated;
            accumulated += values[idx] / row_sum;
            let end_fraction = if idx + 1 == j { 1.0 } else { accumulated };
            let start = start_fraction as f32;
            let end = end_fraction as f32;

            result[idx] = if vertical_strip {
                Rect::new(
                    row_rect.x,
                    row_rect.y + row_rect.h * start,
                    row_rect.w,
                    row_rect.h * (end - start),
                )
            } else {
                Rect::new(
                    row_rect.x + row_rect.w * start,
                    row_rect.y,
                    row_rect.w * (end - start),
                    row_rect.h,
                )
            };
        }

        remaining = rest;
        i = j;
    }

    result
}

fn worst_ratio(values: &[f64], sum: f64, rect: Rect, scale: f64) -> f64 {
    let side = rect.w.min(rect.h) as f64;
    if values.is_empty() || sum <= 0.0 || side <= 0.0 {
        return f64::INFINITY;
    }
    let thickness = (sum * scale) / side;
    if thickness <= 0.0 {
        return f64::INFINITY;
    }
    values
        .iter()
        .filter(|value| **value > 0.0)
        .map(|value| {
            let length = (value * scale) / thickness;
            if length <= 0.0 {
                f64::INFINITY
            } else {
                (length / thickness).max(thickness / length)
            }
        })
        .fold(0.0, f64::max)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn bounds() -> Rect {
        Rect::new(0.0, 0.0, 1000.0, 600.0)
    }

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

    fn group(key: &str, own_value: f64, children: Vec<ResourceNode>) -> ResourceNode {
        let value = own_value + children.iter().map(|child| child.value).sum::<f64>();
        ResourceNode {
            key: key.to_string(),
            label: key.to_string(),
            kind: NodeKind::Process,
            value,
            own_value,
            children,
            path: vec!["root".to_string(), key.to_string()],
            process: None,
            color_key: key.to_string(),
        }
    }

    fn assert_contained(layout: &TreemapLayout) {
        for item in &layout.items {
            if let Some(parent_key) = &item.parent_key {
                let parent = layout.find(parent_key).expect("parent item");
                assert!(
                    parent.rect.contains_rect(&item.rect, 0.5),
                    "{} is not inside {}",
                    item.key,
                    parent_key
                );
            } else {
                assert!(
                    layout.bounds.contains_rect(&item.rect, 0.5),
                    "{} is outside the bounds",
                    item.key
                );
            }
        }
    }

    fn assert_no_sibling_overlap(layout: &TreemapLayout) {
        for i in 0..layout.items.len() {
            for j in (i + 1)..layout.items.len() {
                if layout.items[i].parent_key != layout.items[j].parent_key {
                    continue;
                }
                let a = layout.items[i].rect;
                let b = layout.items[j].rect;
                let overlap_w = (a.right().min(b.right()) - a.x.max(b.x)).max(0.0);
                let overlap_h = (a.bottom().min(b.bottom()) - a.y.max(b.y)).max(0.0);
                assert!(
                    overlap_w * overlap_h < 1.0,
                    "siblings {} and {} overlap by {}x{}",
                    layout.items[i].key,
                    layout.items[j].key,
                    overlap_w,
                    overlap_h
                );
            }
        }
    }

    fn assert_proportional(layout: &TreemapLayout) {
        let mut sums: HashMap<Option<String>, f64> = HashMap::new();
        for item in &layout.items {
            *sums.entry(item.parent_key.clone()).or_default() += item.rect.area();
        }
        for (parent_key, area) in sums {
            let expected = match &parent_key {
                Some(key) => layout.find(key).expect("parent item").rect.area(),
                None => layout.bounds.area(),
            };
            assert!(
                (area - expected).abs() / expected < 0.02,
                "group {:?} covers {} but expected {}",
                parent_key,
                area,
                expected
            );
        }
    }

    #[test]
    fn flat_layout_is_proportional() {
        let root = group(
            "root",
            0.0,
            vec![leaf("a", 60.0), leaf("b", 30.0), leaf("c", 10.0)],
        );
        let layout = layout(&root, bounds(), LayoutMode::Flat);
        assert_eq!(layout.items.len(), 3);
        let total = bounds().area();
        for item in &layout.items {
            let expected = item.value / 100.0 * total;
            assert!((item.rect.area() - expected).abs() / expected < 0.01);
        }
        assert_contained(&layout);
        assert_no_sibling_overlap(&layout);
        assert_proportional(&layout);
    }

    #[test]
    fn nested_layout_contains_children_and_self() {
        let root = group(
            "root",
            0.0,
            vec![group("p", 40.0, vec![leaf("c1", 30.0), leaf("c2", 30.0)])],
        );
        let layout = layout(&root, bounds(), LayoutMode::Nested);
        assert!(layout.find("p").is_some());
        let self_item = layout.find("p#self").expect("self pseudo-node");
        assert_eq!(self_item.value, 40.0);
        assert_eq!(self_item.parent_key.as_deref(), Some("p"));
        assert_contained(&layout);
        assert_no_sibling_overlap(&layout);
        assert_proportional(&layout);
    }

    #[test]
    fn zero_value_nodes_do_not_break_layout() {
        let root = group("root", 0.0, vec![leaf("a", 100.0), leaf("zero", 0.0)]);
        let layout = layout(&root, bounds(), LayoutMode::Flat);
        assert_eq!(layout.items.len(), 1);
        assert!(layout.items[0].rect.area().is_finite());
        assert_contained(&layout);
    }

    #[test]
    fn all_zero_layout_is_empty() {
        let root = group("root", 0.0, vec![leaf("a", 0.0), leaf("b", 0.0)]);
        let layout = layout(&root, bounds(), LayoutMode::Flat);
        assert!(layout.items.is_empty());
    }

    #[test]
    fn leaf_root_fills_bounds() {
        let root = leaf("only", 5.0);
        let layout = layout(&root, bounds(), LayoutMode::Nested);
        assert_eq!(layout.items.len(), 1);
        assert_eq!(layout.items[0].rect, bounds());
    }

    #[test]
    fn thousand_nodes_layout_without_overlap() {
        let children: Vec<ResourceNode> = (0..1000)
            .map(|i| leaf(&format!("p{:04}", i), ((i % 97) + 1) as f64))
            .collect();
        let root = group("root", 0.0, children);
        let layout = layout(&root, bounds(), LayoutMode::Flat);
        assert_eq!(layout.items.len(), 1000);
        assert_contained(&layout);
        assert_no_sibling_overlap(&layout);
        assert_proportional(&layout);
    }

    #[test]
    fn hit_test_finds_deepest_item() {
        let root = group("root", 0.0, vec![group("p", 10.0, vec![leaf("c", 90.0)])]);
        let layout = layout(&root, bounds(), LayoutMode::Nested);
        let child = layout.find("c").expect("child");
        let pos = (
            child.rect.x + child.rect.w / 2.0,
            child.rect.y + child.rect.h / 2.0,
        );
        let hit = layout.hit(pos.0, pos.1).expect("hit");
        assert_eq!(hit.key, "c");
    }
}

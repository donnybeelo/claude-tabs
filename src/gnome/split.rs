use crate::view::View;
use adw::prelude::*;
use claude_tabs::store::Layout;
use gtk::glib;
use std::cell::Cell;

const UNSIZED: f64 = 1_000_000.0;
const MIN_RATIO: f64 = 0.05;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Side {
    Left,
    Right,
    Top,
    Bottom,
}

impl Side {
    pub fn at(x: f64, y: f64, width: f64, height: f64) -> Side {
        let (x, y) = (x / width.max(1.0), y / height.max(1.0));
        let edges = [(x, Side::Left), (1.0 - x, Side::Right), (y, Side::Top), (1.0 - y, Side::Bottom)];
        edges.into_iter().min_by(|a, b| a.0.total_cmp(&b.0)).map_or(Side::Right, |(_, side)| side)
    }

    pub fn is_vertical(self) -> bool {
        matches!(self, Side::Top | Side::Bottom)
    }
}

enum Slot {
    Page(adw::Bin),
    Start(gtk::Paned),
    End(gtk::Paned),
}

impl Slot {
    fn of(widget: &gtk::Widget) -> Option<Slot> {
        let parent = widget.parent()?;
        match parent.downcast::<gtk::Paned>() {
            Ok(paned) if paned.start_child().as_ref() == Some(widget) => Some(Slot::Start(paned)),
            Ok(paned) => Some(Slot::End(paned)),
            Err(parent) => parent.downcast().ok().map(Slot::Page),
        }
    }

    fn set(&self, child: Option<&gtk::Widget>) {
        match self {
            Slot::Page(bin) => bin.set_child(child),
            Slot::Start(paned) => paned.set_start_child(child),
            Slot::End(paned) => paned.set_end_child(child),
        }
    }
}

fn new_paned(vertical: bool) -> gtk::Paned {
    let orientation = if vertical { gtk::Orientation::Vertical } else { gtk::Orientation::Horizontal };
    gtk::Paned::builder().orientation(orientation).shrink_start_child(false).shrink_end_child(false).build()
}

fn pane_of(view: &View) -> Option<gtk::Widget> {
    view.parent()
}

/// Lists the terminals inside a tab, in reading order
pub fn views(root: &gtk::Widget) -> Vec<View> {
    if let Some(view) = root.downcast_ref::<View>() {
        return vec![view.clone()];
    }
    let mut found = Vec::new();
    let mut child = root.first_child();
    while let Some(widget) = child {
        found.extend(views(&widget));
        child = widget.next_sibling();
    }
    found
}

/// Finds the terminal in a tab that was focused last
pub fn active(root: &gtk::Widget) -> Option<View> {
    views(root).into_iter().rev().max_by_key(View::focused_at)
}

/// Finds the pane under a point and the side of it that is nearest
pub fn pane_at(tabs: &adw::TabView, area: &gtk::Widget, x: f64, y: f64) -> Option<(View, Side, gtk::graphene::Rect)> {
    let point = gtk::graphene::Point::new(x as f32, y as f32);
    views(&tabs.selected_page()?.child()).into_iter().find_map(|view| {
        let bounds = pane_of(&view)?.compute_bounds(area)?;
        let (left, top) = (x - bounds.x() as f64, y - bounds.y() as f64);
        let side = Side::at(left, top, bounds.width() as f64, bounds.height() as f64);
        bounds.contains_point(&point).then_some((view, side, bounds))
    })
}

/// Puts content next to a terminal, sharing its space equally
pub fn split(target: &View, content: &gtk::Widget, side: Side) -> bool {
    let Some(pane) = pane_of(target) else { return false };
    let Some(slot) = Slot::of(&pane) else { return false };
    drop_focus(&pane);
    let paned = new_paned(side.is_vertical());
    paned.set_position(if side.is_vertical() { pane.height() } else { pane.width() } / 2);
    slot.set(None);
    let (start, end) = if matches!(side, Side::Left | Side::Top) { (content, &pane) } else { (&pane, content) };
    paned.set_start_child(Some(start));
    paned.set_end_child(Some(end));
    slot.set(Some(paned.upcast_ref()));
    true
}

/// Removes a terminal's pane from its tab, giving its space to its neighbour
pub fn take(view: &View) -> Option<gtk::Widget> {
    let pane = pane_of(view)?;
    drop_focus(&pane);
    match Slot::of(&pane)? {
        slot @ Slot::Page(_) => slot.set(None),
        Slot::Start(paned) | Slot::End(paned) => {
            let slot = Slot::of(paned.upcast_ref())?;
            let children = [paned.start_child(), paned.end_child()];
            paned.set_start_child(gtk::Widget::NONE);
            paned.set_end_child(gtk::Widget::NONE);
            slot.set(children.into_iter().flatten().find(|child| *child != pane).as_ref());
        },
    }
    Some(pane)
}

fn extent(paned: &gtk::Paned) -> f64 {
    let vertical = paned.orientation() == gtk::Orientation::Vertical;
    (if vertical { paned.height() } else { paned.width() }) as f64
}

fn ratio(paned: &gtk::Paned) -> f64 {
    let position = paned.position() as f64;
    match extent(paned) {
        0.0 if position < UNSIZED * MIN_RATIO => 0.5,
        0.0 => position / UNSIZED,
        extent => position / extent,
    }
}

fn drop_focus(widget: &gtk::Widget) {
    if let Some(window) = widget.root().and_downcast::<gtk::Window>() {
        gtk::prelude::GtkWindowExt::set_focus(&window, gtk::Widget::NONE);
    }
}

/// Describes a tab's panes, numbering its terminals from `next`
pub fn layout(root: &gtk::Widget, next: &mut usize) -> Option<Layout> {
    if let Some(bin) = root.downcast_ref::<adw::Bin>() {
        return layout(&bin.child()?, next);
    }
    let Some(paned) = root.downcast_ref::<gtk::Paned>() else {
        *next += 1;
        return Some(Layout::Pane(*next - 1));
    };
    Some(Layout::Split {
        vertical: paned.orientation() == gtk::Orientation::Vertical,
        ratio: ratio(paned),
        start: Box::new(layout(&paned.start_child()?, next)?),
        end: Box::new(layout(&paned.end_child()?, next)?),
    })
}

/// Rebuilds a saved layout from the panes it refers to
pub fn build(layout: &Layout, panes: &mut [Option<gtk::Widget>]) -> Option<gtk::Widget> {
    let (vertical, ratio, start, end) = match layout {
        Layout::Pane(index) => return panes.get_mut(*index)?.take(),
        Layout::Split { vertical, ratio, start, end } => (*vertical, ratio.clamp(MIN_RATIO, 1.0 - MIN_RATIO), start, end),
    };
    let (start, end) = match (build(start, panes), build(end, panes)) {
        (Some(start), Some(end)) => (start, end),
        (start, end) => return start.or(end),
    };
    let paned = new_paned(vertical);
    paned.set_start_child(Some(&start));
    paned.set_end_child(Some(&end));
    paned.set_position((ratio * UNSIZED) as i32);
    let placed = Cell::new(false);
    paned.connect_max_position_notify(move |paned| {
        if placed.replace(true) {
            return;
        }
        let paned = paned.clone();
        glib::idle_add_local_full(glib::Priority::HIGH, move || {
            paned.set_position((ratio * extent(&paned)).round() as i32);
            glib::ControlFlow::Break
        });
    });
    Some(paned.upcast())
}

#[cfg(test)]
mod tests {
    use super::Side;

    #[test]
    fn nearest_edge_picks_the_side() {
        assert_eq!(Side::at(10.0, 200.0, 800.0, 400.0), Side::Left);
        assert_eq!(Side::at(790.0, 200.0, 800.0, 400.0), Side::Right);
        assert_eq!(Side::at(400.0, 10.0, 800.0, 400.0), Side::Top);
        assert_eq!(Side::at(400.0, 390.0, 800.0, 400.0), Side::Bottom);
    }
}

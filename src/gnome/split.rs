use crate::view::View;
use adw::prelude::*;
use claude_tabs::store::{Layout, Place};
use gtk::{gdk, glib};
use std::cell::Cell;

const UNSIZED: f64 = 1_000_000.0;
const MIN_RATIO: f64 = 0.05;
const DIVIDER_REACH: f32 = 6.0;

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
    let paned = gtk::Paned::builder().orientation(orientation).shrink_start_child(false).shrink_end_child(false).build();
    let presses = gtk::EventControllerLegacy::new();
    presses.set_propagation_phase(gtk::PropagationPhase::Capture);
    let last = Cell::new(None);
    presses.connect_event(move |presses, event| {
        let Some(paned) = presses.widget().and_downcast::<gtk::Paned>() else { return glib::Propagation::Proceed };
        let is_press = event.downcast_ref::<gdk::ButtonEvent>().is_some_and(|press| press.event_type() == gdk::EventType::ButtonPress && press.button() == 1);
        if !is_press {
            return glib::Propagation::Proceed;
        }
        if !on_divider(&paned, event) {
            last.set(None);
            return glib::Propagation::Proceed;
        }
        let limit = paned.settings().gtk_double_click_time() as u32;
        if last.replace(Some(event.time())).is_some_and(|time: u32| event.time().wrapping_sub(time) <= limit) {
            last.set(None);
            paned.set_position((extent(&paned) / 2.0) as i32);
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    });
    paned.add_controller(presses);
    paned
}

fn on_divider(paned: &gtk::Paned, event: &gdk::Event) -> bool {
    let (Some((x, y)), Some(native)) = (event.position(), paned.native()) else { return false };
    let (left, top) = native.surface_transform();
    let point = gtk::graphene::Point::new((x - left) as f32, (y - top) as f32);
    let Some(point) = native.compute_point(paned, &point) else { return false };
    let along = if paned.orientation() == gtk::Orientation::Vertical { point.y() } else { point.x() };
    (along - paned.position() as f32).abs() <= DIVIDER_REACH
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

/// Lists the terminals inside a tab, leaving out one that is being dragged
pub fn shown(root: &gtk::Widget) -> Vec<View> {
    views(root).into_iter().filter(|view| pane_of(view).is_some_and(|pane| pane.get_visible())).collect()
}

/// Shows or hides a terminal's pane, letting its neighbour fill the space
pub fn set_shown(view: &View, shown: bool) {
    if let Some(pane) = pane_of(view) {
        pane.set_visible(shown);
    }
}

pub fn set_opacity(view: &View, opacity: f64) {
    if let Some(pane) = pane_of(view) {
        pane.set_opacity(opacity);
    }
}

/// Moves a terminal to another place in its tab, keeping the shape of the split
pub fn reorder(root: &gtk::Widget, view: &View, index: usize) {
    let mut panes: Vec<gtk::Widget> = views(root).iter().filter_map(pane_of).collect();
    let slots: Vec<Slot> = panes.iter().filter_map(Slot::of).collect();
    let Some(from) = pane_of(view).and_then(|pane| panes.iter().position(|p| *p == pane)) else { return };
    if slots.len() != panes.len() {
        return;
    }
    drop_focus(root);
    let pane = panes.remove(from);
    panes.insert(index.min(panes.len()), pane);
    for slot in &slots {
        slot.set(None);
    }
    for (slot, pane) in slots.iter().zip(&panes) {
        slot.set(Some(pane));
    }
}

/// Finds the terminal in a tab that was focused last
pub fn active(root: &gtk::Widget) -> Option<View> {
    shown(root).into_iter().rev().max_by_key(View::focused_at)
}

/// Finds the pane under a point and the side of it that is nearest
pub fn pane_at(tabs: &adw::TabView, area: &gtk::Widget, x: f64, y: f64) -> Option<(View, Side, gtk::graphene::Rect)> {
    let point = gtk::graphene::Point::new(x as f32, y as f32);
    shown(&tabs.selected_page()?.child()).into_iter().find_map(|view| {
        let bounds = pane_of(&view)?.compute_bounds(area)?;
        let (left, top) = (x - bounds.x() as f64, y - bounds.y() as f64);
        let side = Side::at(left, top, bounds.width() as f64, bounds.height() as f64);
        bounds.contains_point(&point).then_some((view, side, bounds))
    })
}

/// Puts content next to a terminal, sharing its space equally
pub fn split(target: &View, content: &gtk::Widget, side: Side, space: i32) -> bool {
    let Some(pane) = pane_of(target) else { return false };
    let Some(slot) = Slot::of(&pane) else { return false };
    drop_focus(&pane);
    slot.set(None);
    let (start, end) = if matches!(side, Side::Left | Side::Top) { (content, &pane) } else { (&pane, content) };
    let paned = new_paned(side.is_vertical());
    paned.set_position(space / 2);
    paned.set_start_child(Some(start));
    paned.set_end_child(Some(end));
    slot.set(Some(paned.upcast_ref()));
    true
}

/// Removes a terminal's pane from its tab, giving its space to its neighbour
pub fn take(view: &View) -> Option<gtk::Widget> {
    let pane = pane_of(view)?;
    drop_focus(&pane);
    pane.set_visible(true);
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
    set_ratio(&paned, ratio);
    Some(paned.upcast())
}

/// Divides a split by a ratio once its size is known
fn set_ratio(paned: &gtk::Paned, ratio: f64) {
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
}

/// Describes where a terminal sits in its split tab
pub fn place(view: &View) -> Option<Place> {
    let (paned, first) = match Slot::of(&pane_of(view)?)? {
        Slot::Page(_) => return None,
        Slot::Start(paned) => (paned, true),
        Slot::End(paned) => (paned, false),
    };
    let neighbour = if first { paned.end_child() } else { paned.start_child() }?;
    Some(Place {
        neighbours: views(&neighbour).iter().map(|view| view.tab().session.clone()).collect(),
        vertical: paned.orientation() == gtk::Orientation::Vertical,
        first,
        ratio: ratio(&paned),
    })
}

/// Finds the smallest part of a tab holding every open terminal with one of these sessions
pub fn find_neighbour(open: &[View], sessions: &[String]) -> Option<gtk::Widget> {
    let mut found = open.iter().filter(|view| sessions.contains(&view.tab().session));
    let mut part = pane_of(found.next()?)?;
    for view in found {
        let mut wider = part.clone();
        while !view.is_ancestor(&wider) {
            match wider.parent().and_downcast::<gtk::Paned>() {
                Some(paned) => wider = paned.upcast(),
                None => break,
            }
        }
        if view.is_ancestor(&wider) {
            part = wider;
        }
    }
    Some(part)
}

/// Puts content back where it sat next to part of a tab
pub fn insert(neighbour: &gtk::Widget, content: &gtk::Widget, place: &Place) {
    let Some(slot) = Slot::of(neighbour) else { return };
    let space = if place.vertical { neighbour.height() } else { neighbour.width() };
    let ratio = place.ratio.clamp(MIN_RATIO, 1.0 - MIN_RATIO);
    let paned = new_paned(place.vertical);
    if neighbour.is_mapped() {
        paned.set_position((ratio * space as f64).round() as i32);
    } else {
        set_ratio(&paned, ratio);
    }
    drop_focus(neighbour);
    slot.set(None);
    let (start, end) = if place.first { (content, neighbour) } else { (neighbour, content) };
    paned.set_start_child(Some(start));
    paned.set_end_child(Some(end));
    slot.set(Some(paned.upcast_ref()));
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

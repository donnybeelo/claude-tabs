use crate::split;
use crate::view::View;
use adw::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{gdk, glib, graphene, gsk, pango};
use std::cell::{Cell, OnceCell, RefCell};

const GAP: f32 = 3.0;
const PADDING: f32 = 8.0;
const CLOSE_SIZE: f32 = 24.0;
const CLOSE_MARGIN: f32 = 5.0;
const ICON_SIZE: f32 = 16.0;
const FADE_WIDTH: f32 = 14.0;
const SWEEP_SECONDS: f32 = 2.03;
const SWEEP_WIDTH: f32 = 0.45;
const SWEEP_TRAVEL: f32 = 1.054;
const FLASH_SECONDS: f32 = 1.2;
const GLOW_WIDTH: f32 = 140.0;
const CLOSE_SECONDS: f32 = 0.25;
const MAX_STEP: f32 = 1.0 / 50.0;
const ACCENT: gdk::RGBA = gdk::RGBA::new(0xd9 as f32 / 255.0, 0x77 as f32 / 255.0, 0x57 as f32 / 255.0, 1.0);
const RADIUS: f32 = 9.0;
const INNER_RADIUS: f32 = 3.0;

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct Strip {
        pub bar: OnceCell<adw::TabBar>,
        pub pointer: Cell<Option<(f64, f64)>>,
        pub ticking: Cell<bool>,
        pub preview: RefCell<Option<(View, usize)>>,
        pub closing: RefCell<Vec<Closing>>,
        pub opening: RefCell<Vec<(View, f32)>>,
        pub last_tick: Cell<i64>,
        pub settled: OnceCell<Box<dyn Fn()>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Strip {
        const NAME: &'static str = "ClaudeTabsStrip";
        type Type = super::Strip;
        type ParentType = gtk::Widget;

        fn class_init(class: &mut Self::Class) {
            class.set_layout_manager_type::<gtk::BinLayout>();
        }
    }

    impl ObjectImpl for Strip {
        fn dispose(&self) {
            if let Some(bar) = self.bar.get() {
                bar.unparent();
            }
        }
    }

    impl WidgetImpl for Strip {
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let strip = self.obj();
            let Some(bar) = self.bar.get() else { return };
            let segments = strip.segments();
            let clip = graphene::Rect::new(0.0, 0.0, strip.width() as f32, strip.height() as f32);
            snapshot.push_clip(&clip);
            for segment in &segments {
                strip.draw_background(snapshot, segment);
            }
            strip.snapshot_child(bar, snapshot);
            for segment in &segments {
                strip.draw_title(snapshot, segment);
                if segment.hovered {
                    strip.draw_close(snapshot, segment);
                }
            }
            snapshot.pop();
        }
    }
}

glib::wrapper! {
    pub struct Strip(ObjectSubclass<imp::Strip>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

pub struct Closing {
    page: adw::TabPage,
    view: View,
    index: usize,
    progress: f32,
}

fn ease_out(progress: f32) -> f32 {
    1.0 - (1.0 - progress).clamp(0.0, 1.0).powi(3)
}

/// Finds the progress at which `ease_out` gives a value
fn ease_out_inverse(value: f32) -> f32 {
    1.0 - (1.0 - value).clamp(0.0, 1.0).cbrt()
}

struct Segment {
    view: View,
    bounds: graphene::Rect,
    full_width: f32,
    weight: f32,
    left_edge: f32,
    right_edge: f32,
    selected: bool,
    active: bool,
    hovered: bool,
}

impl Segment {
    fn close_bounds(&self) -> graphene::Rect {
        let x = self.bounds.x() + self.bounds.width() - CLOSE_MARGIN - CLOSE_SIZE;
        let y = self.bounds.y() + (self.bounds.height() - CLOSE_SIZE) / 2.0;
        graphene::Rect::new(x, y, CLOSE_SIZE, CLOSE_SIZE)
    }
}

fn point((x, y): (f64, f64)) -> graphene::Point {
    graphene::Point::new(x as f32, y as f32)
}

fn seconds_since(start: i64) -> f32 {
    (glib::monotonic_time() - start) as f32 / 1_000_000.0
}

/// Finds libadwaita's own close button in a tab widget
pub fn close_button(tab: &gtk::Widget) -> Option<gtk::Widget> {
    let mut child = tab.first_child();
    while let Some(widget) = child {
        if widget.has_css_class("tab-close-button") {
            return Some(widget);
        }
        child = widget.next_sibling();
    }
    None
}

/// Lists the tab widgets in a tab bar with the pages they stand for
pub fn tab_widgets(bar: &adw::TabBar) -> Vec<(gtk::Widget, adw::TabPage)> {
    let mut found = Vec::new();
    let mut stack: Vec<gtk::Widget> = vec![bar.clone().upcast()];
    while let Some(widget) = stack.pop() {
        if widget.css_name() == "tab" && widget.find_property("page").is_some() {
            if let Some(page) = widget.property::<Option<adw::TabPage>>("page") {
                found.push((widget, page));
            }
            continue;
        }
        let mut child = widget.first_child();
        while let Some(next) = child {
            child = next.next_sibling();
            stack.push(next);
        }
    }
    found
}

impl Strip {
    pub fn new(bar: &adw::TabBar) -> Self {
        let strip: Self = glib::Object::new();
        bar.set_parent(&strip);
        let _ = strip.imp().bar.set(bar.clone());
        strip.set_hexpand(true);
        let motion = gtk::EventControllerMotion::new();
        motion.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = strip.downgrade();
        motion.connect_enter(move |_, x, y| {
            if let Some(strip) = weak.upgrade() {
                strip.set_pointer(Some((x, y)));
            }
        });
        let weak = strip.downgrade();
        motion.connect_motion(move |_, x, y| {
            if let Some(strip) = weak.upgrade() {
                strip.set_pointer(Some((x, y)));
            }
        });
        let weak = strip.downgrade();
        motion.connect_leave(move |_| {
            if let Some(strip) = weak.upgrade() {
                strip.set_pointer(None);
            }
        });
        strip.add_controller(motion);
        strip
    }

    fn set_pointer(&self, pointer: Option<(f64, f64)>) {
        if self.imp().pointer.replace(pointer) != pointer {
            self.queue_draw();
        }
    }

    /// Finds the pane whose part of a split tab is under a point
    pub fn view_at(&self, x: f64, y: f64) -> Option<View> {
        self.segments().into_iter().find(|segment| segment.bounds.contains_point(&point((x, y)))).map(|segment| segment.view)
    }

    /// Finds the pane whose cross is under a point
    pub fn close_at(&self, x: f64, y: f64) -> Option<View> {
        self.segments().into_iter().find(|segment| segment.close_bounds().contains_point(&point((x, y)))).map(|segment| segment.view)
    }

    /// Lists the panes a tab should show, placing a dragged one where it would land
    pub fn shown(&self, page: &adw::TabPage) -> Vec<View> {
        let child = page.child();
        let mut shown = split::shown(&child);
        if let Some((view, index)) = &*self.imp().preview.borrow() {
            if split::views(&child).contains(view) {
                shown.retain(|v| v != view);
                shown.insert((*index).min(shown.len()), view.clone());
            }
        }
        shown
    }

    /// Sets what to call once a pane's part of a tab has finished closing
    pub fn connect_settled(&self, settled: impl Fn() + 'static) {
        let _ = self.imp().settled.set(Box::new(settled));
    }

    /// Starts shrinking a pane's part of its tab
    pub fn start_closing(&self, page: &adw::TabPage, view: &View) {
        let index = self.shown(page).iter().position(|v| v == view);
        let Some(index) = index.filter(|_| self.settings().is_gtk_enable_animations()) else { return };
        let progress = ease_out_inverse(1.0 - self.opening_weight(view));
        self.imp().opening.borrow_mut().retain(|(v, _)| v != view);
        split::set_opacity(view, 1.0);
        self.imp().closing.borrow_mut().push(Closing { page: page.clone(), view: view.clone(), index, progress });
    }

    /// Starts growing a pane's part of its tab while the pane fades in
    pub fn start_opening(&self, view: &View) {
        let mut closing = self.imp().closing.borrow_mut();
        let weight = closing.iter().find(|closing| closing.view == *view).map_or(0.0, |closing| 1.0 - ease_out(closing.progress));
        closing.retain(|closing| closing.view != *view);
        let mut opening = self.imp().opening.borrow_mut();
        opening.retain(|(v, _)| v != view);
        if self.settings().is_gtk_enable_animations() {
            split::set_opacity(view, weight as f64);
            opening.push((view.clone(), ease_out_inverse(weight)));
        }
    }

    /// Hides a pane that is being dragged out of its tab
    pub fn lift(&self, page: &adw::TabPage, view: &View) {
        if !self.is_previewing(view) {
            self.start_closing(page, view);
        }
        split::set_shown(view, false);
    }

    /// Shows a dragged pane in its tab again
    pub fn put_back(&self, view: &View) {
        if !self.is_previewing(view) {
            self.start_opening(view);
        }
        split::set_shown(view, true);
    }

    fn is_previewing(&self, view: &View) -> bool {
        self.imp().preview.borrow().as_ref().is_some_and(|(v, _)| v == view)
    }

    fn opening_weight(&self, view: &View) -> f32 {
        self.imp().opening.borrow().iter().find(|(v, _)| v == view).map_or(1.0, |(_, progress)| ease_out(*progress))
    }

    fn is_moving(&self) -> bool {
        !self.imp().opening.borrow().is_empty() || !self.imp().closing.borrow().is_empty()
    }

    /// Moves opening and closing panes on by one frame
    fn step(&self, now: i64) {
        let elapsed = (now - self.imp().last_tick.replace(now)) as f32 / 1_000_000.0;
        let step = elapsed.clamp(0.0, MAX_STEP) / CLOSE_SECONDS;
        self.imp().opening.borrow_mut().retain_mut(|(view, progress)| {
            *progress += step;
            split::set_opacity(view, ease_out(*progress) as f64);
            *progress < 1.0
        });
        let before = self.imp().closing.borrow().len();
        self.imp().closing.borrow_mut().retain_mut(|closing| {
            closing.progress += step;
            closing.progress < 1.0
        });
        if self.imp().closing.borrow().len() < before {
            if let Some(settled) = self.imp().settled.get() {
                settled();
            }
        }
    }

    pub fn is_closing(&self, page: &adw::TabPage) -> bool {
        self.imp().closing.borrow().iter().any(|closing| closing.page == *page)
    }

    /// Sets where a dragged pane would land in its own tab, returning whether that changed
    pub fn set_preview(&self, preview: Option<(View, usize)>) -> bool {
        let previous = self.imp().preview.borrow().clone();
        if previous == preview {
            return false;
        }
        let pages = || self.imp().bar.get().into_iter().flat_map(tab_widgets).map(|(_, page)| page);
        let lifted = |view: &View| pages().find(|page| split::views(&page.child()).contains(view) && !split::shown(&page.child()).contains(view));
        let changed = previous.as_ref().map(|(view, _)| view) != preview.as_ref().map(|(view, _)| view);
        if let Some((view, _)) = previous.filter(|_| changed) {
            if let Some(page) = lifted(&view) {
                self.start_closing(&page, &view);
            }
        }
        if let Some((view, _)) = preview.as_ref().filter(|(view, _)| changed && lifted(view).is_some()) {
            self.start_opening(view);
        }
        self.imp().preview.replace(preview);
        true
    }

    /// Finds the place in a pane's own tab that a point falls on
    pub fn slot_at(&self, view: &View, x: f64, y: f64) -> Option<usize> {
        tab_widgets(self.imp().bar.get()?).into_iter().find_map(|(tab, page)| {
            let views = split::views(&page.child());
            let bounds = tab.compute_bounds(self)?;
            if !views.contains(view) || !bounds.contains_point(&point((x, y))) {
                return None;
            }
            let along = (x as f32 - bounds.x()) / bounds.width().max(1.0);
            Some(((along * views.len() as f32) as usize).min(views.len() - 1))
        })
    }

    /// Finds the tab position a point falls on
    pub fn position_at(&self, x: f64) -> usize {
        let Some(bar) = self.imp().bar.get() else { return 0 };
        let centers = tab_widgets(bar).into_iter().filter_map(|(tab, _)| tab.compute_bounds(self)).map(|bounds| bounds.center().x());
        centers.filter(|center| *center < x as f32).count()
    }

    fn is_animating(&self) -> bool {
        self.is_moving() || self.settings().is_gtk_enable_animations()
            && self.segments().iter().any(|segment| {
                segment.view.busy_since().is_some() || segment.view.done_since().is_some_and(|start| seconds_since(start) < FLASH_SECONDS)
            })
    }

    /// Keeps redrawing for as long as a split tab has a moving effect
    pub fn animate(&self) {
        self.queue_draw();
        if !self.is_animating() || self.imp().ticking.replace(true) {
            return;
        }
        self.imp().last_tick.set(i64::MAX);
        self.add_tick_callback(|strip, clock| {
            strip.step(clock.frame_time());
            strip.queue_draw();
            if strip.is_animating() {
                return glib::ControlFlow::Continue;
            }
            strip.imp().ticking.set(false);
            glib::ControlFlow::Break
        });
    }

    fn segments(&self) -> Vec<Segment> {
        let Some(bar) = self.imp().bar.get() else { return Vec::new() };
        let mut segments = Vec::new();
        for (tab, page) in tab_widgets(bar) {
            let child = page.child();
            let mut views: Vec<(View, f32)> = self
                .shown(&page)
                .into_iter()
                .map(|view| {
                    let weight = self.opening_weight(&view);
                    (view, weight)
                })
                .collect();
            for closing in self.imp().closing.borrow().iter().rev().filter(|closing| closing.page == page) {
                views.insert(closing.index.min(views.len()), (closing.view.clone(), 1.0 - ease_out(closing.progress)));
            }
            if views.len() < 2 || !tab.is_mapped() || tab.opacity() == 0.0 {
                continue;
            }
            let Some(bounds) = tab.compute_bounds(self) else { continue };
            let active = split::active(&child);
            let edge = |others: &[(View, f32)]| others.iter().map(|(_, weight)| 1.0 - weight).product::<f32>();
            let total: f32 = views.iter().map(|(_, weight)| weight).sum();
            let step = (bounds.width() + GAP) / total.max(1.0);
            let width = (step - GAP).max(0.0);
            let mut x = bounds.x();
            for (i, (view, weight)) in views.iter().enumerate() {
                let bounds = graphene::Rect::new(x, bounds.y(), width * weight, bounds.height());
                x += step * weight;
                segments.push(Segment {
                    active: active.as_ref() == Some(view),
                    view: view.clone(),
                    hovered: *weight == 1.0 && self.imp().pointer.get().is_some_and(|pointer| bounds.contains_point(&point(pointer))),
                    bounds,
                    full_width: width,
                    weight: *weight,
                    left_edge: edge(&views[..i]),
                    right_edge: edge(&views[i + 1..]),
                    selected: page.is_selected(),
                });
            }
        }
        segments
    }

    fn color_with(&self, alpha: f32) -> gdk::RGBA {
        let color = self.color();
        color.with_alpha(color.alpha() * alpha)
    }

    fn draw_background(&self, snapshot: &gtk::Snapshot, segment: &Segment) {
        let corner = |edge: f32| {
            let radius = INNER_RADIUS + (RADIUS - INNER_RADIUS) * edge;
            graphene::Size::new(radius, radius)
        };
        let (left, right) = (corner(segment.left_edge), corner(segment.right_edge));
        let (alpha, whole) = match (segment.selected, segment.active) {
            (true, true) => (0.16, 0.1),
            (true, false) => (0.08, 0.1),
            _ => (0.05, 0.0),
        };
        let merged = segment.left_edge * segment.right_edge;
        let alpha = (alpha + (whole - alpha) * merged) * segment.weight;
        snapshot.push_rounded_clip(&gsk::RoundedRect::new(segment.bounds, left, right, right, left));
        let hover = if segment.hovered { 0.04 } else { 0.0 };
        snapshot.append_color(&self.color_with(alpha + hover), &segment.bounds);
        if let Some(start) = segment.view.busy_since().filter(|_| segment.weight == 1.0 && self.settings().is_gtk_enable_animations()) {
            self.draw_sweep(snapshot, &segment.bounds, seconds_since(start));
        }
        if let Some(start) = segment.view.done_since() {
            draw_glow(snapshot, &segment.bounds, seconds_since(start));
        }
        snapshot.pop();
    }

    fn draw_sweep(&self, snapshot: &gtk::Snapshot, bounds: &graphene::Rect, elapsed: f32) {
        let width = bounds.width() * SWEEP_WIDTH;
        let cycles = elapsed / SWEEP_SECONDS;
        let stops = [(0.0, 0.0), (0.7, 0.2), (0.88, 0.32), (1.0, 0.0)].map(|(at, alpha)| gsk::ColorStop::new(at, self.color_with(alpha)));
        let previous = (cycles >= 1.0).then_some(1.0);
        for offset in [Some(0.0), previous].into_iter().flatten() {
            let x = bounds.x() - width + (cycles.fract() + offset) * SWEEP_TRAVEL * bounds.width();
            let band = graphene::Rect::new(x, bounds.y(), width, bounds.height());
            snapshot.append_linear_gradient(&band, &graphene::Point::new(x, 0.0), &graphene::Point::new(x + width, 0.0), &stops);
        }
    }

    fn draw_close(&self, snapshot: &gtk::Snapshot, segment: &Segment) {
        let bounds = segment.close_bounds();
        if self.imp().pointer.get().is_some_and(|pointer| bounds.contains_point(&point(pointer))) {
            snapshot.push_rounded_clip(&gsk::RoundedRect::from_rect(bounds, CLOSE_SIZE / 2.0));
            snapshot.append_color(&self.color_with(0.12), &bounds);
            snapshot.pop();
        }
        let icon = gtk::IconTheme::for_display(&self.display()).lookup_icon(
            "window-close-symbolic",
            &[],
            ICON_SIZE as i32,
            self.scale_factor(),
            self.direction(),
            gtk::IconLookupFlags::empty(),
        );
        let inset = (CLOSE_SIZE - ICON_SIZE) / 2.0;
        snapshot.save();
        snapshot.translate(&graphene::Point::new((bounds.x() + inset).round(), (bounds.y() + inset).round()));
        icon.snapshot_symbolic(snapshot, ICON_SIZE as f64, ICON_SIZE as f64, &[self.color()]);
        snapshot.restore();
    }

    fn draw_title(&self, snapshot: &gtk::Snapshot, segment: &Segment) {
        let width = segment.full_width - 2.0 * PADDING;
        if width <= 0.0 || segment.weight == 0.0 {
            return;
        }
        let title = segment.view.tab().title.clone();
        let layout = self.create_pango_layout(Some(&title));
        layout.set_single_paragraph_mode(true);
        layout.set_ellipsize(pango::EllipsizeMode::End);
        layout.set_alignment(pango::Alignment::Center);
        layout.set_width(width as i32 * pango::SCALE);
        let y = segment.bounds.y() + (segment.bounds.height() - layout.pixel_size().1 as f32) / 2.0;
        if segment.hovered {
            let end = segment.close_bounds().x();
            let stops = [gsk::ColorStop::new(0.0, gdk::RGBA::BLACK), gsk::ColorStop::new(1.0, gdk::RGBA::TRANSPARENT)];
            snapshot.push_mask(gsk::MaskMode::Alpha);
            snapshot.append_linear_gradient(&segment.bounds, &graphene::Point::new(end - FADE_WIDTH, 0.0), &graphene::Point::new(end, 0.0), &stops);
            snapshot.pop();
        }
        snapshot.push_clip(&segment.bounds);
        snapshot.save();
        snapshot.translate(&graphene::Point::new(segment.bounds.center().x() - width / 2.0, y.round()));
        snapshot.append_layout(&layout, &self.color_with(if segment.active { 1.0 } else { 0.6 } * segment.weight));
        snapshot.restore();
        snapshot.pop();
        if segment.hovered {
            snapshot.pop();
        }
    }
}

fn draw_glow(snapshot: &gtk::Snapshot, bounds: &graphene::Rect, elapsed: f32) {
    let x = bounds.x();
    let stops = [gsk::ColorStop::new(0.0, ACCENT.with_alpha(0.55)), gsk::ColorStop::new(1.0, ACCENT.with_alpha(0.0))];
    let progress = elapsed / FLASH_SECONDS;
    if progress < 1.0 {
        let flash = if progress < 0.1 { progress / 0.1 } else { (1.0 - progress) / 0.9 };
        snapshot.append_color(&ACCENT.with_alpha(0.7 * flash), bounds);
    }
    snapshot.append_linear_gradient(bounds, &graphene::Point::new(x, 0.0), &graphene::Point::new(x + GLOW_WIDTH.min(bounds.width()), 0.0), &stops);
}

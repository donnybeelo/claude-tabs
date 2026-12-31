use crate::split;
use crate::view::View;
use adw::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{gdk, glib, graphene, gsk, pango};
use std::cell::OnceCell;

const GAP: f32 = 3.0;
const PADDING: f32 = 8.0;
const CLOSE_WIDTH: f32 = 30.0;
const RADIUS: f32 = 9.0;
const INNER_RADIUS: f32 = 3.0;

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct Strip {
        pub bar: OnceCell<adw::TabBar>,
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

struct Segment {
    view: View,
    bounds: graphene::Rect,
    first: bool,
    last: bool,
    selected: bool,
    active: bool,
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
        strip
    }

    /// Finds the pane whose part of a split tab is under a point
    pub fn view_at(&self, x: f64, y: f64) -> Option<View> {
        if self.pick(x, y, gtk::PickFlags::DEFAULT)?.ancestor(gtk::Button::static_type()).is_some() {
            return None;
        }
        let point = graphene::Point::new(x as f32, y as f32);
        self.segments().into_iter().find(|segment| segment.bounds.contains_point(&point)).map(|segment| segment.view)
    }

    fn segments(&self) -> Vec<Segment> {
        let Some(bar) = self.imp().bar.get() else { return Vec::new() };
        let mut segments = Vec::new();
        for (tab, page) in tab_widgets(bar) {
            let child = page.child();
            let views = split::views(&child);
            if views.len() < 2 || !tab.is_mapped() || tab.opacity() == 0.0 {
                continue;
            }
            let Some(bounds) = tab.compute_bounds(self) else { continue };
            let active = split::active(&child);
            let count = views.len();
            let width = (bounds.width() - GAP * (count - 1) as f32) / count as f32;
            for (i, view) in views.into_iter().enumerate() {
                let x = bounds.x() + i as f32 * (width + GAP);
                segments.push(Segment {
                    active: active.as_ref() == Some(&view),
                    view,
                    bounds: graphene::Rect::new(x, bounds.y(), width.max(0.0), bounds.height()),
                    first: i == 0,
                    last: i + 1 == count,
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
        let corner = |outer: bool| {
            let radius = if outer { RADIUS } else { INNER_RADIUS };
            graphene::Size::new(radius, radius)
        };
        let (left, right) = (corner(segment.first), corner(segment.last));
        let alpha = match (segment.selected, segment.active) {
            (true, true) => 0.16,
            (true, false) => 0.08,
            _ => 0.05,
        };
        snapshot.push_rounded_clip(&gsk::RoundedRect::new(segment.bounds, left, right, right, left));
        snapshot.append_color(&self.color_with(alpha), &segment.bounds);
        snapshot.pop();
    }

    fn draw_title(&self, snapshot: &gtk::Snapshot, segment: &Segment) {
        let end = if segment.last { CLOSE_WIDTH } else { PADDING };
        let width = segment.bounds.width() - PADDING - end;
        if width <= 0.0 {
            return;
        }
        let title = segment.view.tab().title.clone();
        let layout = self.create_pango_layout(Some(&title));
        layout.set_single_paragraph_mode(true);
        layout.set_ellipsize(pango::EllipsizeMode::End);
        layout.set_alignment(pango::Alignment::Center);
        layout.set_width(width as i32 * pango::SCALE);
        let y = segment.bounds.y() + (segment.bounds.height() - layout.pixel_size().1 as f32) / 2.0;
        snapshot.save();
        snapshot.translate(&graphene::Point::new(segment.bounds.x() + PADDING, y.round()));
        snapshot.append_layout(&layout, &self.color_with(if segment.active { 1.0 } else { 0.6 }));
        snapshot.restore();
    }
}

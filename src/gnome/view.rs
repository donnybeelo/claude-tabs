use adw::prelude::*;
use claude_tabs::surface::{snap_rect, Placement, Rect, RgbColor, Run, Surface, Underline};
use claude_tabs::tab::Tab;
use claude_tabs::AppEvent;
use gtk::glib::translate::IntoGlib;
use gtk::subclass::prelude::*;
use gtk::{gdk, gio, glib, graphene, pango};
use libghostty_vt::key::{self, Key, Mods};
use libghostty_vt::mouse::Button;
use std::cell::{Cell, RefCell, RefMut};
use std::collections::HashMap;
use std::sync::mpsc::Sender;

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct View {
        pub surface: RefCell<Option<Surface>>,
        pub font: RefCell<Option<pango::FontDescription>>,
        pub textures: RefCell<HashMap<u32, (u64, gdk::MemoryTexture)>>,
        pub im: gtk::IMMulticontext,
        pub island: gtk::Box,
        pub focused_at: Cell<i64>,
        pub busy_since: Cell<Option<i64>>,
        pub done_since: Cell<Option<i64>>,
        pub known_session: RefCell<String>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for View {
        const NAME: &'static str = "ClaudeTabsView";
        type Type = super::View;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for View {}

    impl WidgetImpl for View {
        fn realize(&self) {
            self.parent_realize();
            self.im.set_client_widget(Some(&*self.obj()));
        }

        fn unrealize(&self) {
            self.im.set_client_widget(gtk::Widget::NONE);
            self.parent_unrealize();
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            self.obj().draw(snapshot);
        }

        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            self.parent_size_allocate(width, height, baseline);
            let view = self.obj();
            let scale = view.device_scale();
            let mut surface = view.surface();
            surface.scale = scale;
            surface.resize(width as f64, height as f64);
        }
    }
}

glib::wrapper! {
    pub struct View(ObjectSubclass<imp::View>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

fn rgba(c: RgbColor, alpha: f32) -> gdk::RGBA {
    gdk::RGBA::new(c.r as f32 / 255.0, c.g as f32 / 255.0, c.b as f32 / 255.0, alpha)
}

fn rect(r: Rect) -> graphene::Rect {
    graphene::Rect::new(r.x as f32, r.y as f32, r.w as f32, r.h as f32)
}

fn monospace_font() -> pango::FontDescription {
    const SCHEMA: &str = "org.gnome.desktop.interface";
    let name = gio::SettingsSchemaSource::default()
        .and_then(|source| source.lookup(SCHEMA, true))
        .map(|_| gio::Settings::new(SCHEMA).string("monospace-font-name").to_string())
        .unwrap_or_else(|| "Monospace 11".into());
    pango::FontDescription::from_string(&name)
}

fn mods(state: gdk::ModifierType) -> Mods {
    let mut out = Mods::empty();
    for (from, to) in [
        (gdk::ModifierType::SHIFT_MASK, Mods::SHIFT),
        (gdk::ModifierType::ALT_MASK, Mods::ALT),
        (gdk::ModifierType::CONTROL_MASK, Mods::CTRL),
        (gdk::ModifierType::SUPER_MASK, Mods::SUPER),
    ] {
        if state.contains(from) {
            out |= to;
        }
    }
    out
}

fn named_key(keyval: gdk::Key) -> Option<Key> {
    use gdk::Key as K;
    let f1 = K::F1.into_glib();
    let raw = keyval.into_glib();
    if (f1..f1 + 25).contains(&raw) {
        return Key::try_from(Key::F1 as u32 + (raw - f1)).ok();
    }
    Some(match keyval {
        K::Return | K::KP_Enter | K::ISO_Enter => Key::Enter,
        K::Tab | K::ISO_Left_Tab | K::KP_Tab => Key::Tab,
        K::BackSpace => Key::Backspace,
        K::Escape => Key::Escape,
        K::Up | K::KP_Up => Key::ArrowUp,
        K::Down | K::KP_Down => Key::ArrowDown,
        K::Left | K::KP_Left => Key::ArrowLeft,
        K::Right | K::KP_Right => Key::ArrowRight,
        K::Home | K::KP_Home => Key::Home,
        K::End | K::KP_End => Key::End,
        K::Insert | K::KP_Insert => Key::Insert,
        K::Delete | K::KP_Delete => Key::Delete,
        K::Page_Up | K::KP_Page_Up => Key::PageUp,
        K::Page_Down | K::KP_Page_Down => Key::PageDown,
        _ => return None,
    })
}

fn mouse_button(button: u32) -> Option<Button> {
    match button {
        1 => Some(Button::Left),
        2 => Some(Button::Middle),
        3 => Some(Button::Right),
        8 => Some(Button::Eight),
        9 => Some(Button::Nine),
        _ => None,
    }
}

impl View {
    pub fn new(tab: Tab) -> Self {
        let view: Self = glib::Object::new();
        view.set_focusable(true);
        view.set_hexpand(true);
        view.set_vexpand(true);
        view.set_cursor_from_name(Some("text"));
        let font = monospace_font();
        let layout = view.create_pango_layout(Some("M"));
        layout.set_font_description(Some(&font));
        let (_, logical) = layout.extents();
        let scale = pango::SCALE as f64;
        let cell = (logical.width() as f64 / scale, logical.height() as f64 / scale);
        view.replace_known_session(&tab.session);
        *view.imp().surface.borrow_mut() = Some(Surface::new(tab, cell));
        *view.imp().font.borrow_mut() = Some(font);
        view.setup_input();
        view
    }

    pub fn island(&self) -> &gtk::Box {
        &self.imp().island
    }

    /// Records the session last seen in this terminal, returning the one before
    pub fn replace_known_session(&self, session: &str) -> String {
        self.imp().known_session.replace(session.to_string())
    }

    pub fn focused_at(&self) -> i64 {
        self.imp().focused_at.get()
    }

    pub fn mark_focused(&self) {
        self.imp().focused_at.set(glib::monotonic_time());
    }

    pub fn busy_since(&self) -> Option<i64> {
        self.imp().busy_since.get()
    }

    pub fn done_since(&self) -> Option<i64> {
        self.imp().done_since.get()
    }

    pub fn mark_busy(&self) {
        self.imp().busy_since.set(Some(glib::monotonic_time()));
        self.imp().done_since.set(None);
    }

    pub fn mark_idle(&self, unseen: bool) {
        self.imp().busy_since.set(None);
        self.imp().done_since.set(unseen.then(glib::monotonic_time));
    }

    pub fn mark_seen(&self) {
        self.imp().done_since.set(None);
    }

    fn device_scale(&self) -> f64 {
        self.native().and_then(|native| native.surface()).map_or(self.scale_factor() as f64, |surface| surface.scale())
    }

    fn surface(&self) -> RefMut<'_, Surface> {
        RefMut::map(self.imp().surface.borrow_mut(), |surface| surface.as_mut().expect("view always holds a surface"))
    }

    pub fn tab(&self) -> RefMut<'_, Tab> {
        RefMut::map(self.surface(), |surface| &mut surface.tab)
    }

    pub fn start(&self, tx: &Sender<AppEvent>, light: bool) {
        let mut surface = self.surface();
        surface.scale = self.device_scale();
        let size = surface.grid();
        surface.start(size, tx, light);
    }

    pub fn feed(&self, bytes: &[u8]) {
        self.surface().feed(bytes);
        self.queue_draw();
    }

    pub fn write(&self, bytes: Vec<u8>) {
        self.tab().write(bytes);
    }

    pub fn copy(&self, clipboard: &gdk::Clipboard) {
        let text = self.surface().selection_text();
        if let Some(text) = text {
            clipboard.set_text(&text);
        }
    }

    pub fn paste(&self, clipboard: &gdk::Clipboard) {
        let view = self.clone();
        let clipboard = clipboard.clone();
        glib::spawn_future_local(async move {
            if let Ok(Some(text)) = clipboard.read_text_future().await {
                view.surface().paste(&text);
            }
        });
    }

    fn setup_input(&self) {
        let keys = gtk::EventControllerKey::new();
        let view = self.downgrade();
        keys.connect_key_pressed(move |controller, keyval, keycode, state| {
            let Some(view) = view.upgrade() else { return glib::Propagation::Proceed };
            if view.key(key::Action::Press, controller, keyval, keycode, state) {
                glib::Propagation::Stop
            } else {
                glib::Propagation::Proceed
            }
        });
        let view = self.downgrade();
        keys.connect_key_released(move |controller, keyval, keycode, state| {
            if let Some(view) = view.upgrade() {
                view.key(key::Action::Release, controller, keyval, keycode, state);
            }
        });
        self.add_controller(keys);

        let im = &self.imp().im;
        im.set_use_preedit(false);
        let view = self.downgrade();
        im.connect_commit(move |_, text| {
            if let Some(view) = view.upgrade() {
                view.write(text.as_bytes().to_vec());
            }
        });

        let focus = gtk::EventControllerFocus::new();
        let view = self.downgrade();
        focus.connect_enter(move |_| {
            if let Some(view) = view.upgrade() {
                view.surface().focus(true);
                view.imp().im.focus_in();
                view.queue_draw();
            }
        });
        let view = self.downgrade();
        focus.connect_leave(move |_| {
            if let Some(view) = view.upgrade() {
                view.surface().focus(false);
                view.imp().im.focus_out();
                view.queue_draw();
            }
        });
        self.add_controller(focus);

        let click = gtk::GestureClick::new();
        click.set_button(0);
        let view = self.downgrade();
        click.connect_pressed(move |gesture, _, x, y| {
            let Some(view) = view.upgrade() else { return };
            view.grab_focus();
            let paste = view.surface().press(mouse_button(gesture.current_button()), x, y, mods(gesture.current_event_state()));
            if paste {
                view.paste(&view.primary_clipboard());
            }
            view.queue_draw();
        });
        let view = self.downgrade();
        click.connect_released(move |gesture, _, x, y| {
            let Some(view) = view.upgrade() else { return };
            let selected = view.surface().release(mouse_button(gesture.current_button()), x, y, mods(gesture.current_event_state()));
            if let Some(text) = selected {
                view.primary_clipboard().set_text(&text);
            }
        });
        self.add_controller(click);

        let motion = gtk::EventControllerMotion::new();
        let view = self.downgrade();
        motion.connect_motion(move |controller, x, y| {
            if let Some(view) = view.upgrade() {
                view.surface().motion(x, y, mods(controller.current_event_state()));
                view.queue_draw();
            }
        });
        self.add_controller(motion);

        let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
        let view = self.downgrade();
        scroll.connect_scroll(move |controller, _, dy| {
            if let Some(view) = view.upgrade() {
                let (_, ch) = view.surface().cell;
                let lines = if controller.unit() == gdk::ScrollUnit::Wheel { dy * 3.0 } else { dy / ch };
                view.surface().scroll(lines, mods(controller.current_event_state()));
                view.queue_draw();
            }
            glib::Propagation::Stop
        });
        self.add_controller(scroll);
    }

    fn key(&self, action: key::Action, controller: &gtk::EventControllerKey, keyval: gdk::Key, keycode: u32, state: gdk::ModifierType) -> bool {
        let base = self
            .display()
            .translate_key(keycode, gdk::ModifierType::empty(), controller.group() as i32)
            .map_or(keyval, |(base, ..)| base);
        let typed = keyval.to_unicode().map(String::from);
        let handled = self.surface().key(action, named_key(keyval), base.to_unicode(), typed, mods(state));
        if handled {
            self.queue_draw();
        }
        handled
    }

    fn texture(&self, placement: &Placement) -> Option<gdk::MemoryTexture> {
        if let Some((generation, texture)) = self.imp().textures.borrow().get(&placement.id) {
            if *generation == placement.generation {
                return Some(texture.clone());
            }
        }
        let bitmap = self.surface().image(placement.id)?;
        let bytes = glib::Bytes::from_owned(bitmap.rgba);
        let texture = gdk::MemoryTexture::new(bitmap.width as i32, bitmap.height as i32, gdk::MemoryFormat::R8g8b8a8, &bytes, bitmap.width as usize * 4);
        self.imp().textures.borrow_mut().insert(placement.id, (placement.generation, texture.clone()));
        Some(texture)
    }

    fn pixel_grid(&self) -> (f64, (f64, f64)) {
        let origin = self
            .native()
            .and_then(|native| {
                let point = self.compute_point(&native, &gtk::graphene::Point::new(0.0, 0.0))?;
                let (sx, sy) = native.surface_transform();
                Some((point.x() as f64 + sx, point.y() as f64 + sy))
            })
            .unwrap_or_default();
        (self.device_scale(), origin)
    }

    fn draw_images(&self, snapshot: &gtk::Snapshot, placements: &[Placement]) {
        let (scale, origin) = self.pixel_grid();
        let cell = self.surface().cell;
        for placement in placements {
            if let Some(texture) = self.texture(placement) {
                snapshot.push_clip(&rect(snap_rect(placement.clip, scale, origin, cell)));
                snapshot.append_texture(&texture, &rect(placement.dest));
                snapshot.pop();
            }
        }
    }

    fn draw_run(&self, snapshot: &gtk::Snapshot, font: &pango::FontDescription, run: &Run) {
        let layout = self.create_pango_layout(Some(&run.text));
        let mut desc = font.clone();
        if run.bold {
            desc.set_weight(pango::Weight::Bold);
        }
        if run.italic {
            desc.set_style(pango::Style::Italic);
        }
        layout.set_font_description(Some(&desc));
        let attrs = pango::AttrList::new();
        let underline = match run.underline {
            Underline::None => pango::Underline::None,
            Underline::Double => pango::Underline::Double,
            Underline::Curly => pango::Underline::Error,
            _ => pango::Underline::Single,
        };
        attrs.insert(pango::AttrInt::new_underline(underline));
        attrs.insert(pango::AttrInt::new_strikethrough(run.strike));
        layout.set_attributes(Some(&attrs));
        snapshot.save();
        snapshot.translate(&graphene::Point::new(run.x as f32, run.y as f32));
        snapshot.append_layout(&layout, &rgba(run.fg, if run.faint { 0.5 } else { 1.0 }));
        snapshot.restore();
    }

    fn draw(&self, snapshot: &gtk::Snapshot) {
        let font = self.imp().font.borrow().clone().unwrap_or_else(monospace_font);
        let (scale, origin) = self.pixel_grid();
        let frame = {
            let mut surface = self.surface();
            surface.scale = scale;
            surface.origin = origin;
            surface.frame(self.has_focus())
        };
        let Some(frame) = frame else { return };
        let all = Rect { x: 0.0, y: 0.0, w: self.width() as f64, h: self.height() as f64 };
        snapshot.append_color(&rgba(frame.background, 1.0), &rect(all));
        self.draw_images(snapshot, &frame.below_bg);
        for (r, color) in &frame.fills {
            snapshot.append_color(&rgba(*color, 1.0), &rect(*r));
        }
        self.draw_images(snapshot, &frame.below_text);
        for run in &frame.runs {
            self.draw_run(snapshot, &font, run);
        }
        for (r, color) in &frame.glyphs {
            snapshot.append_color(&rgba(*color, 1.0), &rect(*r));
        }
        if let Some(cursor) = &frame.cursor {
            if let Some(r) = cursor.rects.first().filter(|_| self.has_focus()) {
                let height = self.surface().cell.1;
                self.imp().im.set_cursor_location(&gdk::Rectangle::new(r.x as i32, r.y as i32, r.w as i32, height as i32));
            }
            for r in &cursor.rects {
                snapshot.append_color(&rgba(cursor.color, 1.0), &rect(*r));
            }
            if let Some(run) = &cursor.text {
                self.draw_run(snapshot, &font, run);
            }
        }
        self.draw_images(snapshot, &frame.above_text);
        let used: Vec<u32> = [&frame.below_bg, &frame.below_text, &frame.above_text].iter().flat_map(|p| p.iter().map(|p| p.id)).collect();
        self.imp().textures.borrow_mut().retain(|id, _| used.contains(id));
    }
}

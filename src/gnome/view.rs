use adw::prelude::*;
use claude_tabs::keys;
use claude_tabs::tab::{Running, Size, Tab};
use claude_tabs::AppEvent;
use gtk::glib::translate::IntoGlib;
use gtk::subclass::prelude::*;
use gtk::{gdk, gio, glib, graphene, pango};
use libghostty_vt::fmt::Format;
use libghostty_vt::key::{self, Key, Mods};
use libghostty_vt::kitty::graphics::{Image, ImageFormat, Layer, PlacementIterator};
use libghostty_vt::mouse::{self, Button, EncoderSize, Position};
use libghostty_vt::render::CursorVisualStyle;
use libghostty_vt::selection::gesture::{DragEvent, Geometry, Gesture, PressEvent, ReleaseEvent};
use libghostty_vt::selection::FormatOptions;
use libghostty_vt::style::{RgbColor, Underline};
use libghostty_vt::terminal::{Mode, Point, PointCoordinate, ScrollViewport};
use libghostty_vt::Terminal;
use std::cell::{Cell, RefCell, RefMut};
use std::collections::HashMap;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

const PAD: f64 = 6.0;

pub struct Selecting {
    gesture: Gesture<'static>,
    press: PressEvent<'static>,
    drag: DragEvent<'static>,
    release: ReleaseEvent<'static>,
    start: Instant,
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct View {
        pub tab: RefCell<Option<Tab>>,
        pub font: RefCell<Option<pango::FontDescription>>,
        pub cell: Cell<(f64, f64)>,
        pub selecting: RefCell<Option<Selecting>>,
        pub dragging: Cell<bool>,
        pub pressed: Cell<Option<Button>>,
        pub pointer: Cell<(f64, f64)>,
        pub scroll: Cell<f64>,
        pub textures: RefCell<HashMap<u32, (u64, gdk::MemoryTexture)>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for View {
        const NAME: &'static str = "ClaudeTabsView";
        type Type = super::View;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for View {}

    impl WidgetImpl for View {
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            self.obj().draw(snapshot);
        }

        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            self.parent_size_allocate(width, height, baseline);
            let view = self.obj();
            let size = view.grid();
            if let Some(tab) = self.tab.borrow_mut().as_mut() {
                tab.resize(size);
            }
        }
    }
}

glib::wrapper! {
    pub struct View(ObjectSubclass<imp::View>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

struct Run {
    x: usize,
    y: usize,
    text: String,
    fg: RgbColor,
    bold: bool,
    italic: bool,
    faint: bool,
    underline: Underline,
    strike: bool,
}

fn rgba(c: RgbColor, alpha: f32) -> gdk::RGBA {
    gdk::RGBA::new(c.r as f32 / 255.0, c.g as f32 / 255.0, c.b as f32 / 255.0, alpha)
}

fn rect(x: f64, y: f64, w: f64, h: f64) -> graphene::Rect {
    graphene::Rect::new(x as f32, y as f32, w as f32, h as f32)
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
        *view.imp().tab.borrow_mut() = Some(tab);
        view.set_font(monospace_font());
        view.setup_input();
        view
    }

    pub fn tab(&self) -> RefMut<'_, Tab> {
        RefMut::map(self.imp().tab.borrow_mut(), |tab| tab.as_mut().expect("view always holds a tab"))
    }

    fn set_font(&self, font: pango::FontDescription) {
        let layout = self.create_pango_layout(Some("M"));
        layout.set_font_description(Some(&font));
        let (_, logical) = layout.extents();
        let scale = pango::SCALE as f64;
        self.imp().cell.set((logical.width() as f64 / scale, logical.height() as f64 / scale));
        *self.imp().font.borrow_mut() = Some(font);
    }

    pub fn grid(&self) -> Size {
        let (cw, ch) = self.imp().cell.get();
        let scale = self.scale_factor() as f64;
        let (width, height) = if self.width() > 0 { (self.width() as f64, self.height() as f64) } else { (80.0 * cw + 2.0 * PAD, 24.0 * ch + 2.0 * PAD) };
        Size {
            cols: ((width - 2.0 * PAD) / cw).floor().max(2.0) as u16,
            rows: ((height - 2.0 * PAD) / ch).floor().max(1.0) as u16,
            cell_width: (cw * scale).round() as u32,
            cell_height: (ch * scale).round() as u32,
        }
    }

    pub fn start(&self, tx: &Sender<AppEvent>, light: bool) {
        let size = self.grid();
        let mut tab = self.tab();
        if tab.running.is_some() || tab.start(size, tx, light).is_err() {
            return;
        }
        if let Some(running) = &mut tab.running {
            let _ = running
                .term
                .set_kitty_image_storage_limit(256 << 20)
                .and_then(|t| t.set_kitty_image_from_file_allowed(true))
                .and_then(|t| t.set_kitty_image_from_temp_file_allowed(true))
                .and_then(|t| t.set_kitty_image_from_shared_mem_allowed(true));
        }
    }

    pub fn feed(&self, bytes: &[u8]) {
        if let Some(running) = &mut self.tab().running {
            running.term.vt_write(bytes);
        }
        self.queue_draw();
    }

    fn with_term<T>(&self, f: impl FnOnce(&mut Running) -> T) -> Option<T> {
        self.tab().running.as_mut().map(f)
    }

    pub fn write(&self, bytes: Vec<u8>) {
        self.tab().write(bytes);
    }

    pub fn copy(&self, clipboard: &gdk::Clipboard) {
        let text = self.with_term(|running| {
            let options = FormatOptions::new().with_emit_format(Format::Plain).with_unwrap(true).with_trim(true);
            let bytes = running.term.format_selection_alloc(None, options).ok().flatten()?;
            Some(String::from_utf8_lossy(&bytes).into_owned())
        });
        if let Some(text) = text.flatten().filter(|t| !t.is_empty()) {
            clipboard.set_text(&text);
        }
    }

    pub fn paste(&self, clipboard: &gdk::Clipboard) {
        let view = self.clone();
        let clipboard = clipboard.clone();
        glib::spawn_future_local(async move {
            if let Ok(Some(text)) = clipboard.read_text_future().await {
                if let Some(bytes) = view.with_term(|running| keys::encode_paste(&running.term, &text)) {
                    view.write(bytes);
                }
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

        let focus = gtk::EventControllerFocus::new();
        let view = self.downgrade();
        focus.connect_enter(move |_| {
            if let Some(view) = view.upgrade() {
                view.focus_changed(true);
            }
        });
        let view = self.downgrade();
        focus.connect_leave(move |_| {
            if let Some(view) = view.upgrade() {
                view.focus_changed(false);
            }
        });
        self.add_controller(focus);

        let click = gtk::GestureClick::new();
        click.set_button(0);
        let view = self.downgrade();
        click.connect_pressed(move |gesture, _, x, y| {
            if let Some(view) = view.upgrade() {
                view.press(gesture.current_button(), x, y, gesture.current_event_state());
            }
        });
        let view = self.downgrade();
        click.connect_released(move |gesture, _, x, y| {
            if let Some(view) = view.upgrade() {
                view.release(gesture.current_button(), x, y, gesture.current_event_state());
            }
        });
        self.add_controller(click);

        let motion = gtk::EventControllerMotion::new();
        let view = self.downgrade();
        motion.connect_motion(move |controller, x, y| {
            if let Some(view) = view.upgrade() {
                view.motion(x, y, controller.current_event_state());
            }
        });
        self.add_controller(motion);

        let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
        let view = self.downgrade();
        scroll.connect_scroll(move |controller, _, dy| {
            if let Some(view) = view.upgrade() {
                view.scroll(controller.unit(), dy, controller.current_event_state());
            }
            glib::Propagation::Stop
        });
        self.add_controller(scroll);
    }

    fn key(&self, action: key::Action, controller: &gtk::EventControllerKey, keyval: gdk::Key, keycode: u32, state: gdk::ModifierType) -> bool {
        let mods = mods(state);
        let base = self
            .display()
            .translate_key(keycode, gdk::ModifierType::empty(), controller.group() as i32)
            .map_or(keyval, |(base, ..)| base);
        let key = named_key(keyval).unwrap_or_else(|| base.to_unicode().map_or(Key::Unidentified, |c| keys::char_key(c.to_ascii_lowercase())));
        let typed = action != key::Action::Release && !mods.intersects(Mods::CTRL | Mods::SUPER);
        let text = typed.then(|| keyval.to_unicode()).flatten().filter(|c| !c.is_control()).map(String::from);
        if key == Key::Unidentified && text.is_none() {
            return false;
        }
        let unshifted = match key {
            Key::Enter => '\r',
            Key::Tab => '\t',
            Key::Backspace => '\x7f',
            Key::Escape => '\x1b',
            _ => base.to_unicode().map_or('\0', |c| c.to_ascii_lowercase()),
        };
        let encoded = self.with_term(|running| {
            let bytes = keys::encode(&running.term, action, key, mods, text, unshifted);
            if bytes.is_some() && action != key::Action::Release {
                let _ = running.term.set_selection(None);
                running.term.scroll_viewport(ScrollViewport::Bottom);
            }
            bytes
        });
        let Some(Some(bytes)) = encoded else {
            return action != key::Action::Release && key != Key::Unidentified;
        };
        self.write(bytes);
        self.queue_draw();
        true
    }

    fn focus_changed(&self, focused: bool) {
        let report = self.with_term(|running| running.term.mode(Mode::FOCUS_EVENT).unwrap_or(false));
        if report == Some(true) {
            self.write(if focused { b"\x1b[I".to_vec() } else { b"\x1b[O".to_vec() });
        }
        self.queue_draw();
    }

    fn tracking(&self) -> bool {
        self.with_term(|running| running.term.is_mouse_tracking().unwrap_or(false)).unwrap_or(false)
    }

    fn send_mouse(&self, action: mouse::Action, button: Option<Button>, x: f64, y: f64, state: gdk::ModifierType) {
        let (cw, ch) = self.imp().cell.get();
        let any_pressed = self.imp().pressed.get().is_some();
        let bytes = self.with_term(|running| {
            let size = EncoderSize {
                screen_width: running.term.cols().ok()? as u32,
                screen_height: running.term.rows().ok()? as u32,
                cell_width: 1,
                cell_height: 1,
                padding_top: 0,
                padding_bottom: 0,
                padding_right: 0,
                padding_left: 0,
            };
            let position = Position { x: ((x - PAD) / cw).max(0.0) as f32, y: ((y - PAD) / ch).max(0.0) as f32 };
            keys::encode_mouse_at(&running.term, action, button, mods(state), position, size, any_pressed)
        });
        if let Some(Some(bytes)) = bytes {
            self.write(bytes);
        }
    }

    fn point(&self, term: &Terminal, x: f64, y: f64) -> Point {
        let (cw, ch) = self.imp().cell.get();
        let cols = term.cols().unwrap_or(1).max(1);
        let rows = term.rows().unwrap_or(1).max(1);
        let col = ((x - PAD) / cw).clamp(0.0, (cols - 1) as f64) as u16;
        let row = ((y - PAD) / ch).clamp(0.0, (rows - 1) as f64) as u32;
        Point::Viewport(PointCoordinate { x: col, y: row })
    }

    fn selecting(&self) -> RefMut<'_, Selecting> {
        let mut slot = self.imp().selecting.borrow_mut();
        if slot.is_none() {
            let mut press = PressEvent::new().expect("selection press event");
            let _ = press.set_repeat_interval(Duration::from_millis(500));
            *slot = Some(Selecting {
                gesture: Gesture::new().expect("selection gesture"),
                press,
                drag: DragEvent::new().expect("selection drag event"),
                release: ReleaseEvent::new().expect("selection release event"),
                start: Instant::now(),
            });
        }
        RefMut::map(slot, |s| s.as_mut().expect("selection state was just created"))
    }

    fn press(&self, button: u32, x: f64, y: f64, state: gdk::ModifierType) {
        self.grab_focus();
        let shift = state.contains(gdk::ModifierType::SHIFT_MASK);
        let tracking = self.tracking();
        if button == 1 && (!tracking || shift) {
            let (cw, _) = self.imp().cell.get();
            let mut selecting = self.selecting();
            let Selecting { gesture, press, start, .. } = &mut *selecting;
            self.with_term(|running| {
                let point = self.point(&running.term, x, y);
                let Ok(grid_ref) = running.term.grid_ref(point) else { return };
                let _ = press.set_repeat_distance(cw).and_then(|p| p.set_time(start.elapsed())).and_then(|p| p.set_position(x, y));
                if let Ok(selection) = press.apply(gesture, &running.term, grid_ref) {
                    let _ = running.term.set_selection(selection.as_ref());
                }
            });
            self.imp().dragging.set(true);
            self.queue_draw();
            return;
        }
        if button == 2 && !tracking {
            self.paste(&self.primary_clipboard());
            return;
        }
        if tracking {
            let pressed = mouse_button(button);
            self.imp().pressed.set(pressed);
            self.send_mouse(mouse::Action::Press, pressed, x, y, state);
        }
    }

    fn release(&self, button: u32, x: f64, y: f64, state: gdk::ModifierType) {
        if self.imp().dragging.replace(false) {
            let mut selecting = self.selecting();
            let Selecting { gesture, release, .. } = &mut *selecting;
            self.with_term(|running| {
                let point = self.point(&running.term, x, y);
                let _ = release.apply(gesture, &running.term, running.term.grid_ref(point).ok());
            });
            drop(selecting);
            self.copy(&self.primary_clipboard());
            return;
        }
        if self.imp().pressed.take().is_some() {
            self.send_mouse(mouse::Action::Release, mouse_button(button), x, y, state);
        }
    }

    fn motion(&self, x: f64, y: f64, state: gdk::ModifierType) {
        self.imp().pointer.set((x, y));
        if self.imp().dragging.get() {
            let (cw, _) = self.imp().cell.get();
            let height = self.height() as u32;
            let mut selecting = self.selecting();
            let Selecting { gesture, drag, .. } = &mut *selecting;
            self.with_term(|running| {
                let point = self.point(&running.term, x, y);
                let Ok(grid_ref) = running.term.grid_ref(point) else { return };
                let geometry = Geometry {
                    columns: running.term.cols().unwrap_or(1).into(),
                    cell_width: cw as u32,
                    padding_left: PAD as u32,
                    screen_height: height,
                };
                let _ = drag.set_position(x, y);
                if let Ok(selection) = drag.apply(gesture, &running.term, grid_ref, geometry) {
                    let _ = running.term.set_selection(selection.as_ref());
                }
            });
            self.queue_draw();
            return;
        }
        if self.tracking() {
            self.send_mouse(mouse::Action::Motion, self.imp().pressed.get(), x, y, state);
        }
    }

    fn scroll(&self, unit: gdk::ScrollUnit, dy: f64, state: gdk::ModifierType) {
        let (_, ch) = self.imp().cell.get();
        let lines = if unit == gdk::ScrollUnit::Wheel { dy * 3.0 } else { dy / ch };
        let total = self.imp().scroll.get() + lines;
        let steps = total.trunc();
        self.imp().scroll.set(total - steps);
        if steps == 0.0 {
            return;
        }
        if self.tracking() {
            let (x, y) = self.imp().pointer.get();
            let button = if steps < 0.0 { Button::Four } else { Button::Five };
            for _ in 0..steps.abs() as usize {
                self.send_mouse(mouse::Action::Press, Some(button), x, y, state);
            }
            return;
        }
        self.with_term(|running| running.term.scroll_viewport(ScrollViewport::Delta(steps as isize)));
        self.queue_draw();
    }

    fn texture(&self, id: u32, image: &Image) -> Option<gdk::MemoryTexture> {
        let generation = image.generation().ok()?;
        let mut textures = self.imp().textures.borrow_mut();
        if let Some((seen, texture)) = textures.get(&id) {
            if *seen == generation {
                return Some(texture.clone());
            }
        }
        let (width, height) = (image.width().ok()?, image.height().ok()?);
        let (format, channels) = match image.format().ok()? {
            ImageFormat::Rgba => (gdk::MemoryFormat::R8g8b8a8, 4),
            ImageFormat::Rgb => (gdk::MemoryFormat::R8g8b8, 3),
            ImageFormat::GrayAlpha => (gdk::MemoryFormat::G8a8, 2),
            ImageFormat::Gray => (gdk::MemoryFormat::G8, 1),
            _ => return None,
        };
        let data = image.data().ok()?;
        let stride = width as usize * channels;
        if data.len() < stride * height as usize {
            return None;
        }
        let texture = gdk::MemoryTexture::new(width as i32, height as i32, format, &glib::Bytes::from(data), stride);
        textures.insert(id, (generation, texture.clone()));
        Some(texture)
    }

    fn draw_images(&self, snapshot: &gtk::Snapshot, term: &Terminal, layer: Layer, used: &mut Vec<u32>) {
        let (cw, ch) = self.imp().cell.get();
        let scale = self.scale_factor() as f64;
        let Ok(graphics) = term.kitty_graphics() else { return };
        let Ok(mut iterator) = PlacementIterator::new() else { return };
        let Ok(mut placements) = iterator.update(&graphics) else { return };
        if placements.set_layer(layer).is_err() {
            return;
        }
        while let Some(placement) = placements.next() {
            let Ok(id) = placement.image_id() else { continue };
            let Some(image) = graphics.image(id) else { continue };
            let Ok(info) = placement.placement_render_info(&image, term) else { continue };
            if !info.viewport_visible || info.pixel_width == 0 || info.pixel_height == 0 || info.source_width == 0 || info.source_height == 0 {
                continue;
            }
            let Some(texture) = self.texture(id, &image) else { continue };
            used.push(id);
            let x = PAD + info.viewport_col as f64 * cw + placement.x_offset().unwrap_or(0) as f64 / scale;
            let y = PAD + info.viewport_row as f64 * ch + placement.y_offset().unwrap_or(0) as f64 / scale;
            let (w, h) = (info.pixel_width as f64 / scale, info.pixel_height as f64 / scale);
            let (sx, sy) = (w / info.source_width as f64, h / info.source_height as f64);
            let (iw, ih) = (texture.width() as f64, texture.height() as f64);
            snapshot.push_clip(&rect(x, y, w, h));
            snapshot.append_texture(&texture, &rect(x - info.source_x as f64 * sx, y - info.source_y as f64 * sy, iw * sx, ih * sy));
            snapshot.pop();
        }
    }

    fn draw_run(&self, snapshot: &gtk::Snapshot, font: &pango::FontDescription, run: &Run, fg: Option<RgbColor>) {
        let (cw, ch) = self.imp().cell.get();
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
        snapshot.translate(&graphene::Point::new((PAD + run.x as f64 * cw) as f32, (PAD + run.y as f64 * ch) as f32));
        snapshot.append_layout(&layout, &rgba(fg.unwrap_or(run.fg), if run.faint { 0.5 } else { 1.0 }));
        snapshot.restore();
    }

    fn draw(&self, snapshot: &gtk::Snapshot) {
        let (cw, ch) = self.imp().cell.get();
        let font = self.imp().font.borrow().clone().unwrap_or_else(monospace_font);
        let focused = self.has_focus();
        let mut tab = self.tab();
        let Some(Running { term, render, rows, cells, .. }) = tab.running.as_mut() else { return };
        let Ok(frame) = render.update(term) else { return };
        let Ok(colors) = frame.colors() else { return };
        snapshot.append_color(&rgba(colors.background, 1.0), &rect(0.0, 0.0, self.width() as f64, self.height() as f64));
        let mut used = Vec::new();
        self.draw_images(snapshot, term, Layer::BelowBg, &mut used);

        let cursor = frame.cursor_viewport().ok().flatten().filter(|_| frame.cursor_visible().unwrap_or(false));
        let mut backgrounds: Vec<(usize, usize, usize, RgbColor)> = Vec::new();
        let mut runs: Vec<Run> = Vec::new();
        let mut under_cursor: Option<Run> = None;
        let mut text = String::new();
        if let Ok(mut row_it) = rows.update(&frame) {
            let mut y = 0;
            while let Some(row) = row_it.next() {
                let Ok(mut cell_it) = cells.update(row) else {
                    y += 1;
                    continue;
                };
                let mut x = 0;
                while let Some(cell) = cell_it.next() {
                    let style = cell.has_styling().unwrap_or(false).then(|| cell.style().ok()).flatten();
                    let mut fg = cell.fg_color().ok().flatten().unwrap_or(colors.foreground);
                    let mut bg = cell.bg_color().ok().flatten();
                    if style.is_some_and(|s| s.inverse) != cell.is_selected().unwrap_or(false) {
                        let old = bg.unwrap_or(colors.background);
                        bg = Some(fg);
                        fg = old;
                    }
                    if let Some(bg) = bg {
                        match backgrounds.last_mut() {
                            Some((by, bx, bw, color)) if *by == y && *bx + *bw == x && *color == bg => *bw += 1,
                            _ => backgrounds.push((y, x, 1, bg)),
                        }
                    }
                    text.clear();
                    if cell.graphemes_len().unwrap_or(0) > 0 && cell.graphemes_utf8(&mut text).is_ok() && !style.is_some_and(|s| s.invisible) {
                        let run = Run {
                            x,
                            y,
                            text: text.clone(),
                            fg,
                            bold: style.is_some_and(|s| s.bold),
                            italic: style.is_some_and(|s| s.italic),
                            faint: style.is_some_and(|s| s.faint),
                            underline: style.map_or(Underline::None, |s| s.underline),
                            strike: style.is_some_and(|s| s.strikethrough),
                        };
                        if cursor.is_some_and(|c| c.x as usize == x && c.y as usize == y) {
                            under_cursor = Some(Run { text: run.text.clone(), ..run });
                        }
                        let simple = text.len() == 1 && text.is_ascii();
                        match runs.last_mut() {
                            Some(last)
                                if simple
                                    && last.y == y
                                    && last.x + last.text.len() == x
                                    && last.text.is_ascii()
                                    && (last.fg, last.bold, last.italic, last.faint, last.underline, last.strike)
                                        == (run.fg, run.bold, run.italic, run.faint, run.underline, run.strike) =>
                            {
                                last.text.push_str(&text)
                            },
                            _ => runs.push(run),
                        }
                    }
                    x += 1;
                }
                y += 1;
            }
        }

        for (y, x, w, color) in backgrounds {
            snapshot.append_color(&rgba(color, 1.0), &rect(PAD + x as f64 * cw, PAD + y as f64 * ch, w as f64 * cw, ch));
        }
        self.draw_images(snapshot, term, Layer::BelowText, &mut used);
        for run in &runs {
            self.draw_run(snapshot, &font, run, None);
        }
        if let Some(cursor) = cursor {
            let color = frame.cursor_color().ok().flatten().unwrap_or(colors.foreground);
            let (x, y) = (PAD + cursor.x as f64 * cw, PAD + cursor.y as f64 * ch);
            let style = frame.cursor_visual_style().unwrap_or(CursorVisualStyle::Block);
            match style {
                CursorVisualStyle::Bar => snapshot.append_color(&rgba(color, 1.0), &rect(x, y, 2.0, ch)),
                CursorVisualStyle::Underline => snapshot.append_color(&rgba(color, 1.0), &rect(x, y + ch - 2.0, cw, 2.0)),
                _ if !focused || style == CursorVisualStyle::BlockHollow => {
                    for edge in [rect(x, y, cw, 1.0), rect(x, y + ch - 1.0, cw, 1.0), rect(x, y, 1.0, ch), rect(x + cw - 1.0, y, 1.0, ch)] {
                        snapshot.append_color(&rgba(color, 1.0), &edge);
                    }
                },
                _ => {
                    snapshot.append_color(&rgba(color, 1.0), &rect(x, y, cw, ch));
                    if let Some(run) = &under_cursor {
                        self.draw_run(snapshot, &font, run, Some(colors.background));
                    }
                },
            }
        }
        self.draw_images(snapshot, term, Layer::AboveText, &mut used);
        self.imp().textures.borrow_mut().retain(|id, _| used.contains(id));
    }
}

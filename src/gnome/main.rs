mod view;

use adw::prelude::*;
use claude_tabs::fx::Fx;
use claude_tabs::store::{self, SavedTab, SavedWindow, Store};
use claude_tabs::tab::{new_session_id, Tab};
use claude_tabs::{platform, AppEvent};
use gtk::glib::translate::IntoGlib;
use gtk::{gdk, gio, glib};
use libghostty_vt::alloc::{Allocator, Bytes};
use libghostty_vt::kitty::graphics::{self, DecodePng, DecodedImage};
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::{self, Sender};
use std::time::Duration;
use view::View;

const APP_ID: &str = "io.github.donnybeelo.ClaudeTabs";
const NEW_TAB_TITLE: &str = "Claude Code";

struct Png;

impl DecodePng for Png {
    fn decode_png<'alloc>(&mut self, alloc: &'alloc Allocator<'_>, data: &[u8]) -> Option<DecodedImage<'alloc>> {
        let mut decoder = png::Decoder::new(std::io::Cursor::new(data));
        decoder.set_transformations(png::Transformations::normalize_to_color8());
        let mut reader = decoder.read_info().ok()?;
        let mut buf = vec![0; reader.output_buffer_size()?];
        let info = reader.next_frame(&mut buf).ok()?;
        let pixels = &buf[..info.buffer_size()];
        let rgba: Vec<u8> = match info.color_type {
            png::ColorType::Rgba => pixels.to_vec(),
            png::ColorType::Rgb => pixels.chunks_exact(3).flat_map(|p| [p[0], p[1], p[2], 255]).collect(),
            png::ColorType::GrayscaleAlpha => pixels.chunks_exact(2).flat_map(|p| [p[0], p[0], p[0], p[1]]).collect(),
            png::ColorType::Grayscale => pixels.iter().flat_map(|&g| [g, g, g, 255]).collect(),
            png::ColorType::Indexed => return None,
        };
        let mut bytes = Bytes::new_with_alloc(alloc, rgba.len()).ok()?;
        bytes.copy_from_slice(&rgba);
        Some(DecodedImage { width: info.width, height: info.height, data: bytes })
    }
}

struct App {
    window: adw::ApplicationWindow,
    tabs: adw::TabView,
    store: Store,
    closed: RefCell<Vec<(usize, SavedTab)>>,
    cleanups: RefCell<Vec<std::thread::JoinHandle<()>>>,
    next_id: Cell<u64>,
    tx: Sender<AppEvent>,
    light: Cell<bool>,
}

impl App {
    fn views(&self) -> Vec<(adw::TabPage, View)> {
        (0..self.tabs.n_pages())
            .map(|i| self.tabs.nth_page(i))
            .filter_map(|page| page.child().downcast::<View>().ok().map(|view| (page, view)))
            .collect()
    }

    fn find(&self, id: u64) -> Option<(adw::TabPage, View)> {
        self.views().into_iter().find(|(_, view)| view.tab().id == id)
    }

    fn selected(&self) -> Option<View> {
        self.tabs.selected_page().and_then(|page| page.child().downcast::<View>().ok())
    }

    fn add_tab(&self, session: String, cwd: PathBuf, title: String, position: Option<usize>) -> adw::TabPage {
        self.next_id.set(self.next_id.get() + 1);
        let tab = Tab { id: self.next_id.get(), session, cwd, title: title.clone(), running: None, busy: false, fx: Fx::default() };
        let view = View::new(tab);
        let page = match position {
            Some(position) => self.tabs.insert(&view, position.min(self.tabs.n_pages() as usize) as i32),
            None => self.tabs.append(&view),
        };
        page.set_title(&title);
        page
    }

    fn new_tab(&self, copy_cwd: bool) {
        let cwd = if copy_cwd { self.selected().map(|view| view.tab().cwd.clone()) } else { None };
        let page = self.add_tab(new_session_id(), cwd.unwrap_or_else(store::home), NEW_TAB_TITLE.into(), None);
        self.tabs.set_selected_page(&page);
    }

    fn activate(&self) {
        let Some(page) = self.tabs.selected_page() else { return };
        let Ok(view) = page.child().downcast::<View>() else { return };
        view.start(&self.tx, self.light.get());
        page.set_needs_attention(false);
        self.window.set_title(Some(&page.title()));
        view.grab_focus();
        self.save();
    }

    fn save(&self) {
        let views = self.views();
        let tabs = views
            .iter()
            .map(|(_, view)| {
                let tab = view.tab();
                SavedTab { session: tab.session.clone(), cwd: tab.cwd.clone(), title: tab.title.clone() }
            })
            .collect();
        let active = self.tabs.selected_page().map_or(0, |page| self.tabs.page_position(&page).max(0) as usize);
        self.store.save(&SavedWindow { tabs, active, closed: self.closed.borrow().clone() });
    }

    fn close(&self, page: &adw::TabPage) {
        let Ok(view) = page.child().downcast::<View>() else {
            self.tabs.close_page_finish(page, true);
            return;
        };
        let index = self.tabs.page_position(page).max(0) as usize;
        let (saved, child) = {
            let mut tab = view.tab();
            tab.sync_session();
            tab.kill();
            let child = tab.running.take().map(|running| running.child);
            (SavedTab { session: tab.session.clone(), cwd: tab.cwd.clone(), title: tab.title.clone() }, child)
        };
        let session = saved.session.clone();
        self.cleanups.borrow_mut().push(std::thread::spawn(move || {
            let mut child = child;
            for _ in 0..100 {
                if child.as_mut().is_none_or(|c| !matches!(c.try_wait(), Ok(None))) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            store::drop_if_boring(&session);
        }));
        {
            let mut closed = self.closed.borrow_mut();
            closed.push((index, saved));
            if closed.len() > 50 {
                closed.remove(0);
            }
        }
        self.tabs.close_page_finish(page, true);
        self.save();
        if self.tabs.n_pages() == 0 {
            self.exit();
        }
    }

    fn restore_tab(&self) {
        let Some((index, tab)) = self.closed.borrow_mut().pop() else { return };
        let page = self.add_tab(tab.session, tab.cwd, tab.title, Some(index));
        self.tabs.set_selected_page(&page);
    }

    fn select(&self, index: i32) {
        let count = self.tabs.n_pages();
        if count > 0 {
            self.tabs.set_selected_page(&self.tabs.nth_page(index.rem_euclid(count)));
        }
    }

    fn step(&self, by: i32) {
        let current = self.tabs.selected_page().map_or(0, |page| self.tabs.page_position(&page));
        self.select(current + by);
    }

    fn sync_sessions(&self) {
        let mut changed = false;
        for (page, view) in self.views() {
            let mut tab = view.tab();
            let was_busy = tab.busy;
            changed |= tab.sync_session();
            page.set_loading(tab.busy);
            if was_busy && !tab.busy && !page.is_selected() {
                page.set_needs_attention(true);
            }
        }
        if changed {
            self.save();
        }
    }

    fn set_light(&self, light: bool) {
        if self.light.replace(light) == light {
            return;
        }
        let push = if light { b"\x1b[?997;2n" } else { b"\x1b[?997;1n" };
        for (_, view) in self.views() {
            view.tab().set_light(light);
            view.write(push.to_vec());
            view.queue_draw();
        }
    }

    fn exit(&self) {
        self.sync_sessions();
        self.save();
        for (_, view) in self.views() {
            view.tab().kill();
        }
        self.store.touch();
        for cleanup in self.cleanups.take() {
            let _ = cleanup.join();
        }
        std::process::exit(0);
    }

    fn handle(&self, event: AppEvent) {
        match event {
            AppEvent::Output(id, bytes) => {
                if let Some((_, view)) = self.find(id) {
                    view.feed(&bytes);
                }
            },
            AppEvent::Title(id, title) => {
                let Some((page, view)) = self.find(id) else { return };
                let title = if title.is_empty() { NEW_TAB_TITLE.to_string() } else { title };
                {
                    let mut tab = view.tab();
                    tab.title = title.clone();
                    tab.sync_session();
                }
                page.set_title(&title);
                if page.is_selected() {
                    self.window.set_title(Some(&title));
                }
                self.save();
            },
            AppEvent::Exited(id) => {
                if let Some((page, _)) = self.find(id) {
                    self.tabs.close_page(&page);
                }
            },
            AppEvent::Bell => self.window.error_bell(),
            AppEvent::Clipboard(text) => self.window.clipboard().set_text(&text),
            AppEvent::NewTab => self.new_tab(true),
            AppEvent::ColorScheme(_) | AppEvent::Input(_) => {},
            AppEvent::InputClosed => self.exit(),
        }
    }

    fn shortcut(&self, keyval: gdk::Key, state: gdk::ModifierType) -> bool {
        use gdk::Key as K;
        let m = state & (gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::SHIFT_MASK | gdk::ModifierType::ALT_MASK | gdk::ModifierType::SUPER_MASK);
        let ctrl = m == gdk::ModifierType::CONTROL_MASK;
        let ctrl_shift = m == gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::SHIFT_MASK;
        let key = keyval.to_lower();
        match key {
            K::t if ctrl => self.new_tab(false),
            K::t if ctrl_shift => self.restore_tab(),
            K::w if ctrl => {
                if let Some(page) = self.tabs.selected_page() {
                    self.tabs.close_page(&page);
                }
            },
            K::c if ctrl_shift => {
                if let Some(view) = self.selected() {
                    view.copy(&self.window.clipboard());
                }
            },
            K::v if ctrl_shift => {
                if let Some(view) = self.selected() {
                    view.paste(&self.window.clipboard());
                }
            },
            K::Page_Down | K::Tab if ctrl => self.step(1),
            K::Page_Up if ctrl => self.step(-1),
            K::ISO_Left_Tab | K::Tab if ctrl_shift => self.step(-1),
            K::_9 if ctrl => self.select(-1),
            _ if ctrl && (K::_1.into_glib()..=K::_8.into_glib()).contains(&key.into_glib()) => {
                self.select((key.into_glib() - K::_1.into_glib()) as i32)
            },
            _ => return false,
        }
        true
    }
}

fn build(application: &adw::Application) {
    let (store, saved) = Store::open();
    let (tx, rx) = mpsc::channel();
    let (forward, events) = async_channel::unbounded();
    std::thread::spawn(move || {
        for event in rx {
            if forward.send_blocking(event).is_err() {
                break;
            }
        }
    });
    platform::watch_hangup(tx.clone());

    let tabs = adw::TabView::new();
    tabs.set_shortcuts(adw::TabViewShortcuts::NONE);
    let bar = adw::TabBar::builder().view(&tabs).autohide(false).expand_tabs(true).build();
    let header = adw::HeaderBar::new();
    bar.set_hexpand(true);
    header.set_show_start_title_buttons(false);
    header.set_show_end_title_buttons(false);
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    row.set_hexpand(true);
    header.set_title_widget(Some(&row));
    let new_tab = gtk::Button::from_icon_name("tab-new-symbolic");
    new_tab.set_tooltip_text(Some("New Tab"));
    let css = gtk::CssProvider::new();
    css.load_from_string(
        "tabbar tabbox.single-tab tab { background-color: color-mix(in srgb, currentColor 10%, transparent); }
         tabbar tabbox.single-tab tab:hover { background-color: color-mix(in srgb, currentColor 13%, transparent); }
         tabbar tabbox.single-tab tab:active { background-color: color-mix(in srgb, currentColor 19%, transparent); }",
    );
    if let Some(display) = gdk::Display::default() {
        gtk::style_context_add_provider_for_display(&display, &css, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
    }
    let logo = gtk::Image::from_paintable(gdk::Texture::from_bytes(&glib::Bytes::from_static(include_bytes!("claude.svg"))).ok().as_ref());
    logo.set_pixel_size(22);
    logo.set_margin_start(6);
    let start_controls = gtk::WindowControls::new(gtk::PackType::Start);
    let end_controls = gtk::WindowControls::new(gtk::PackType::End);
    for controls in [&start_controls, &end_controls] {
        controls.bind_property("empty", controls, "visible").invert_boolean().sync_create().build();
    }
    for widget in [start_controls.upcast_ref::<gtk::Widget>(), logo.upcast_ref(), bar.upcast_ref(), new_tab.upcast_ref(), end_controls.upcast_ref()] {
        row.append(widget);
    }
    let move_window = gtk::GestureDrag::new();
    move_window.set_propagation_phase(gtk::PropagationPhase::Capture);
    let single = tabs.clone();
    move_window.connect_drag_update(move |gesture, dx, dy| {
        if single.n_pages() != 1 || dx.hypot(dy) < 8.0 {
            return;
        }
        let bar = gesture.widget().expect("gesture is attached");
        let (Some(native), Some((x, y)), Some(device)) = (bar.native(), gesture.start_point(), gesture.device()) else { return };
        let Some(point) = bar.compute_point(&native, &gtk::graphene::Point::new(x as f32, y as f32)) else { return };
        let (ox, oy) = native.surface_transform();
        if let Some(toplevel) = native.surface().and_downcast::<gdk::Toplevel>() {
            let button = gesture.current_button() as i32;
            toplevel.begin_move(&device, button, point.x() as f64 + ox, point.y() as f64 + oy, gesture.current_event_time());
        }
        gesture.reset();
    });
    bar.add_controller(move_window);
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&tabs));
    let window = adw::ApplicationWindow::builder()
        .application(application)
        .default_width(1000)
        .default_height(700)
        .title(NEW_TAB_TITLE)
        .content(&toolbar)
        .build();

    let style = adw::StyleManager::default();
    let app = Rc::new(App {
        window: window.clone(),
        tabs: tabs.clone(),
        store,
        closed: RefCell::new(saved.closed),
        cleanups: RefCell::new(Vec::new()),
        next_id: Cell::new(0),
        tx,
        light: Cell::new(!style.is_dark()),
    });

    for tab in saved.tabs {
        app.add_tab(tab.session, tab.cwd, tab.title, None);
    }
    if tabs.n_pages() == 0 {
        app.new_tab(false);
    } else {
        app.select(saved.active as i32);
    }

    let weak = Rc::downgrade(&app);
    tabs.connect_selected_page_notify(move |_| {
        if let Some(app) = weak.upgrade() {
            app.activate();
        }
    });
    let weak = Rc::downgrade(&app);
    tabs.connect_close_page(move |_, page| {
        if let Some(app) = weak.upgrade() {
            app.close(page);
        }
        glib::Propagation::Stop
    });
    let weak = Rc::downgrade(&app);
    tabs.connect_page_reordered(move |_, _, _| {
        if let Some(app) = weak.upgrade() {
            app.save();
        }
    });
    let weak = Rc::downgrade(&app);
    new_tab.connect_clicked(move |_| {
        if let Some(app) = weak.upgrade() {
            app.new_tab(false);
        }
    });
    let weak = Rc::downgrade(&app);
    style.connect_dark_notify(move |style| {
        if let Some(app) = weak.upgrade() {
            app.set_light(!style.is_dark());
        }
    });
    let weak = Rc::downgrade(&app);
    window.connect_close_request(move |_| {
        if let Some(app) = weak.upgrade() {
            app.exit();
        }
        glib::Propagation::Proceed
    });

    let shortcuts = gtk::EventControllerKey::new();
    shortcuts.set_propagation_phase(gtk::PropagationPhase::Capture);
    let weak = Rc::downgrade(&app);
    shortcuts.connect_key_pressed(move |_, keyval, _, state| match weak.upgrade() {
        Some(app) if app.shortcut(keyval, state) => glib::Propagation::Stop,
        _ => glib::Propagation::Proceed,
    });
    window.add_controller(shortcuts);

    let weak = Rc::downgrade(&app);
    glib::timeout_add_seconds_local(1, move || match weak.upgrade() {
        Some(app) => {
            app.sync_sessions();
            glib::ControlFlow::Continue
        },
        None => glib::ControlFlow::Break,
    });

    let handler = app.clone();
    glib::spawn_future_local(async move {
        while let Ok(event) = events.recv().await {
            handler.handle(event);
        }
    });

    window.present();
    app.activate();
}

fn main() -> glib::ExitCode {
    let _ = graphics::set_png_decoder(Some(Box::new(Png)));
    let application = adw::Application::builder().application_id(APP_ID).flags(gio::ApplicationFlags::NON_UNIQUE).build();
    application.connect_activate(build);
    application.run()
}

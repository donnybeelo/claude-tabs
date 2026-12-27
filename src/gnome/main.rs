mod view;

use adw::prelude::*;
use claude_tabs::fx::Fx;
use claude_tabs::store::{self, SavedTab, SavedWindow, Store};
use claude_tabs::tab::{new_session_id, Tab};
use claude_tabs::{platform, AppEvent};
use gtk::glib::translate::IntoGlib;
use gtk::{gdk, gio, glib};
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::{self, Sender};
use std::time::{Duration, Instant};
use view::View;

const APP_ID: &str = "io.github.donnybeelo.ClaudeTabs";
const NEW_TAB_TITLE: &str = "Claude Code";

const CSS: &str = "
tabbar tabbox.single-tab tab { background-color: color-mix(in srgb, currentColor 10%, transparent); }
tabbar tabbox.single-tab tab:hover { background-color: color-mix(in srgb, currentColor 13%, transparent); }
tabbar tabbox.single-tab tab:active { background-color: color-mix(in srgb, currentColor 19%, transparent); }
tabbar tab { transition: background-color 150ms ease-in-out, background-image 900ms ease-out; }
tabbar tab.claude-busy {
    background-image: linear-gradient(90deg, transparent, color-mix(in srgb, currentColor 20%, transparent) 70%, color-mix(in srgb, currentColor 32%, transparent) 88%, transparent);
    background-size: 45% 100%;
    background-repeat: no-repeat;
    animation: claude-sweep 2.8s linear infinite;
}
tabbar tab.claude-done {
    background-image: linear-gradient(90deg, color-mix(in srgb, #d97757 55%, transparent), transparent 140px);
    animation: claude-flash 1.2s ease-out;
}
@keyframes claude-sweep { from { background-position: -82% 0; } to { background-position: 182% 0; } }
@keyframes claude-flash {
    0% { background-color: transparent; }
    10% { background-color: color-mix(in srgb, #d97757 70%, transparent); }
    100% { background-color: transparent; }
}
";

#[derive(Clone)]
struct Win {
    window: adw::ApplicationWindow,
    tabs: adw::TabView,
    bar: adw::TabBar,
}

struct App {
    application: adw::Application,
    wins: RefCell<Vec<Win>>,
    store: Store,
    closed: RefCell<Vec<(usize, SavedTab)>>,
    cleanups: RefCell<Vec<std::thread::JoinHandle<()>>>,
    next_id: Cell<u64>,
    tx: Sender<AppEvent>,
    light: Cell<bool>,
}

fn pages(tabs: &adw::TabView) -> Vec<(adw::TabPage, View)> {
    (0..tabs.n_pages())
        .map(|i| tabs.nth_page(i))
        .filter_map(|page| page.child().downcast::<View>().ok().map(|view| (page, view)))
        .collect()
}

fn selected(tabs: &adw::TabView) -> Option<View> {
    tabs.selected_page().and_then(|page| page.child().downcast::<View>().ok())
}

impl App {
    fn wins(&self) -> Vec<Win> {
        self.wins.borrow().clone()
    }

    fn views(&self) -> Vec<(Win, adw::TabPage, View)> {
        self.wins().into_iter().flat_map(|win| pages(&win.tabs).into_iter().map(move |(page, view)| (win.clone(), page, view))).collect()
    }

    fn find(&self, id: u64) -> Option<(Win, adw::TabPage, View)> {
        self.views().into_iter().find(|(_, _, view)| view.tab().id == id)
    }

    fn current(&self) -> Option<Win> {
        let wins = self.wins();
        let active = self.application.active_window();
        wins.iter().find(|win| active.as_ref() == Some(win.window.upcast_ref())).or(wins.first()).cloned()
    }

    fn add_tab(&self, tabs: &adw::TabView, session: String, cwd: PathBuf, title: String, position: Option<usize>) -> adw::TabPage {
        self.next_id.set(self.next_id.get() + 1);
        let tab = Tab { id: self.next_id.get(), session, cwd, title: title.clone(), running: None, busy: false, fx: Fx::default() };
        let view = View::new(tab);
        let page = match position {
            Some(position) => tabs.insert(&view, position.min(tabs.n_pages() as usize) as i32),
            None => tabs.append(&view),
        };
        page.set_title(&title);
        page
    }

    fn new_tab(&self, win: &Win, copy_cwd: bool) {
        let cwd = if copy_cwd { selected(&win.tabs).map(|view| view.tab().cwd.clone()) } else { None };
        let page = self.add_tab(&win.tabs, new_session_id(), cwd.unwrap_or_else(store::home), NEW_TAB_TITLE.into(), None);
        win.tabs.set_selected_page(&page);
    }

    fn activate(&self, win: &Win) {
        let Some(page) = win.tabs.selected_page() else { return };
        let Ok(view) = page.child().downcast::<View>() else { return };
        view.start(&self.tx, self.light.get());
        page.set_needs_attention(false);
        self.style_tabs();
        win.window.set_title(Some(&page.title()));
        view.grab_focus();
        self.save();
    }

    fn save(&self) {
        let views = self.views();
        let tabs = views
            .iter()
            .map(|(_, _, view)| {
                let tab = view.tab();
                SavedTab { session: tab.session.clone(), cwd: tab.cwd.clone(), title: tab.title.clone() }
            })
            .collect();
        let current = self.current();
        let active = views
            .iter()
            .position(|(win, page, _)| page.is_selected() && current.as_ref().is_some_and(|c| c.tabs == win.tabs))
            .unwrap_or(0);
        self.store.save(&SavedWindow { tabs, active, closed: self.closed.borrow().clone() });
    }

    fn close(&self, tabs: &adw::TabView, page: &adw::TabPage) {
        let Ok(view) = page.child().downcast::<View>() else {
            tabs.close_page_finish(page, true);
            return;
        };
        let index = self.views().iter().position(|(_, p, _)| p == page).unwrap_or(0);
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
        tabs.close_page_finish(page, true);
        self.save();
    }

    fn emptied(&self, tabs: &adw::TabView) {
        if tabs.n_pages() > 0 {
            return;
        }
        let Some(win) = self.wins().into_iter().find(|win| &win.tabs == tabs) else { return };
        if self.wins.borrow().len() == 1 {
            self.exit();
        }
        self.wins.borrow_mut().retain(|w| &w.tabs != tabs);
        glib::idle_add_local_once(move || win.window.destroy());
        self.save();
    }

    fn restore_tab(&self, win: &Win) {
        let Some((index, tab)) = self.closed.borrow_mut().pop() else { return };
        let before: usize = {
            let wins = self.wins();
            wins.iter().take_while(|w| w.tabs != win.tabs).map(|w| w.tabs.n_pages() as usize).sum()
        };
        let page = self.add_tab(&win.tabs, tab.session, tab.cwd, tab.title, Some(index.saturating_sub(before)));
        win.tabs.set_selected_page(&page);
    }

    fn select(&self, win: &Win, index: i32) {
        let count = win.tabs.n_pages();
        if count > 0 {
            win.tabs.set_selected_page(&win.tabs.nth_page(index.rem_euclid(count)));
        }
    }

    fn step(&self, win: &Win, by: i32) {
        let current = win.tabs.selected_page().map_or(0, |page| win.tabs.page_position(&page));
        self.select(win, current + by);
    }

    fn sync_sessions(&self) {
        let mut changed = false;
        for (win, page, view) in self.views() {
            let mut tab = view.tab();
            changed |= tab.sync_session();
            let busy = tab.busy;
            let foreground = page.is_selected() && win.window.is_active();
            if tab.fx.set_busy(busy, foreground, Instant::now()) && !busy && !foreground {
                page.set_needs_attention(true);
            }
        }
        self.style_tabs();
        if changed {
            self.save();
        }
    }

    fn style_tabs(&self) {
        let mut stack: Vec<gtk::Widget> = self.wins().into_iter().map(|win| win.bar.upcast()).collect();
        while let Some(widget) = stack.pop() {
            let mut child = widget.first_child();
            while let Some(next) = child {
                child = next.next_sibling();
                stack.push(next);
            }
            if widget.css_name() != "tab" || widget.find_property("page").is_none() {
                continue;
            }
            let Some(page) = widget.property::<Option<adw::TabPage>>("page") else { continue };
            let Ok(view) = page.child().downcast::<View>() else { continue };
            let busy = view.tab().busy;
            for (class, on) in [("claude-busy", busy), ("claude-done", page.needs_attention())] {
                if on != widget.has_css_class(class) {
                    if on {
                        widget.add_css_class(class);
                    } else {
                        widget.remove_css_class(class);
                    }
                }
            }
        }
    }

    fn set_light(&self, light: bool) {
        if self.light.replace(light) == light {
            return;
        }
        let push = if light { b"\x1b[?997;2n" } else { b"\x1b[?997;1n" };
        for (_, _, view) in self.views() {
            view.tab().set_light(light);
            view.write(push.to_vec());
            view.queue_draw();
        }
    }

    fn exit(&self) {
        self.sync_sessions();
        self.save();
        for (_, _, view) in self.views() {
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
                if let Some((_, _, view)) = self.find(id) {
                    view.feed(&bytes);
                }
            },
            AppEvent::Title(id, title) => {
                let Some((win, page, view)) = self.find(id) else { return };
                let title = if title.is_empty() { NEW_TAB_TITLE.to_string() } else { title };
                {
                    let mut tab = view.tab();
                    tab.title = title.clone();
                    tab.sync_session();
                }
                page.set_title(&title);
                if page.is_selected() {
                    win.window.set_title(Some(&title));
                }
                self.save();
            },
            AppEvent::Exited(id) => {
                if let Some((win, page, _)) = self.find(id) {
                    win.tabs.close_page(&page);
                }
            },
            AppEvent::Bell => {
                if let Some(win) = self.current() {
                    win.window.error_bell();
                }
            },
            AppEvent::Clipboard(text) => {
                if let Some(display) = gdk::Display::default() {
                    display.clipboard().set_text(&text);
                }
            },
            AppEvent::NewTab => {
                if let Some(win) = self.current() {
                    self.new_tab(&win, true);
                }
            },
            AppEvent::ColorScheme(_) | AppEvent::Input(_) => {},
            AppEvent::InputClosed => self.exit(),
        }
    }

    fn shortcut(&self, win: &Win, keyval: gdk::Key, state: gdk::ModifierType) -> bool {
        use gdk::Key as K;
        let m = state & (gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::SHIFT_MASK | gdk::ModifierType::ALT_MASK | gdk::ModifierType::SUPER_MASK);
        let ctrl = m == gdk::ModifierType::CONTROL_MASK;
        let ctrl_shift = m == gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::SHIFT_MASK;
        let key = keyval.to_lower();
        match key {
            K::t if ctrl => self.new_tab(win, false),
            K::t if ctrl_shift => self.restore_tab(win),
            K::w if ctrl => {
                if let Some(page) = win.tabs.selected_page() {
                    win.tabs.close_page(&page);
                }
            },
            K::c if ctrl_shift => {
                if let Some(view) = selected(&win.tabs) {
                    view.copy(&win.window.clipboard());
                }
            },
            K::v if ctrl_shift => {
                if let Some(view) = selected(&win.tabs) {
                    view.paste(&win.window.clipboard());
                }
            },
            K::Page_Down | K::Tab if ctrl => self.step(win, 1),
            K::Page_Up if ctrl => self.step(win, -1),
            K::ISO_Left_Tab | K::Tab if ctrl_shift => self.step(win, -1),
            K::_9 if ctrl => self.select(win, -1),
            _ if ctrl && (K::_1.into_glib()..=K::_8.into_glib()).contains(&key.into_glib()) => {
                self.select(win, (key.into_glib() - K::_1.into_glib()) as i32)
            },
            _ => return false,
        }
        true
    }

    fn make_window(self: &Rc<Self>) -> Win {
        let tabs = adw::TabView::new();
        tabs.set_shortcuts(adw::TabViewShortcuts::NONE);
        let bar = adw::TabBar::builder().view(&tabs).autohide(false).expand_tabs(false).build();
        let header = adw::HeaderBar::new();
        bar.set_hexpand(true);
        header.set_show_start_title_buttons(false);
        header.set_show_end_title_buttons(false);
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        row.set_hexpand(true);
        header.set_title_widget(Some(&row));
        let new_tab = gtk::Button::from_icon_name("tab-new-symbolic");
        new_tab.set_tooltip_text(Some("New Tab"));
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
            let bar = gesture.widget().expect("gesture is attached");
            if single.n_pages() != 1 || dx.hypot(dy) < 8.0 {
                return;
            }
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
            .application(&self.application)
            .default_width(1000)
            .default_height(700)
            .title(NEW_TAB_TITLE)
            .content(&toolbar)
            .build();
        let win = Win { window: window.clone(), tabs: tabs.clone(), bar };
        self.wins.borrow_mut().push(win.clone());

        let weak = Rc::downgrade(self);
        let w = win.clone();
        tabs.connect_selected_page_notify(move |_| {
            if let Some(app) = weak.upgrade() {
                app.activate(&w);
            }
        });
        let weak = Rc::downgrade(self);
        tabs.connect_close_page(move |tabs, page| {
            if let Some(app) = weak.upgrade() {
                app.close(tabs, page);
            }
            glib::Propagation::Stop
        });
        let weak = Rc::downgrade(self);
        tabs.connect_page_detached(move |tabs, _, _| {
            if let Some(app) = weak.upgrade() {
                app.emptied(tabs);
            }
        });
        let weak = Rc::downgrade(self);
        tabs.connect_page_attached(move |_, _, _| {
            if let Some(app) = weak.upgrade() {
                app.save();
            }
        });
        let weak = Rc::downgrade(self);
        tabs.connect_page_reordered(move |_, _, _| {
            if let Some(app) = weak.upgrade() {
                app.save();
            }
        });
        let weak = Rc::downgrade(self);
        tabs.connect_create_window(move |_| {
            let app = weak.upgrade()?;
            let win = app.make_window();
            win.window.present();
            Some(win.tabs)
        });
        let weak = Rc::downgrade(self);
        let w = win.clone();
        new_tab.connect_clicked(move |_| {
            if let Some(app) = weak.upgrade() {
                app.new_tab(&w, false);
            }
        });
        let weak = Rc::downgrade(self);
        let w = win.clone();
        window.connect_is_active_notify(move |window| {
            if let Some(app) = weak.upgrade().filter(|_| window.is_active()) {
                app.activate(&w);
            }
        });
        let weak = Rc::downgrade(self);
        let w = win.clone();
        window.connect_close_request(move |_| {
            let Some(app) = weak.upgrade() else { return glib::Propagation::Proceed };
            if app.wins.borrow().len() == 1 {
                app.exit();
            }
            for (page, _) in pages(&w.tabs) {
                w.tabs.close_page(&page);
            }
            glib::Propagation::Stop
        });

        let shortcuts = gtk::EventControllerKey::new();
        shortcuts.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(self);
        let w = win.clone();
        shortcuts.connect_key_pressed(move |_, keyval, _, state| match weak.upgrade() {
            Some(app) if app.shortcut(&w, keyval, state) => glib::Propagation::Stop,
            _ => glib::Propagation::Proceed,
        });
        window.add_controller(shortcuts);
        win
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

    let css = gtk::CssProvider::new();
    css.load_from_string(CSS);
    if let Some(display) = gdk::Display::default() {
        gtk::style_context_add_provider_for_display(&display, &css, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
    }

    let style = adw::StyleManager::default();
    let app = Rc::new(App {
        application: application.clone(),
        wins: RefCell::new(Vec::new()),
        store,
        closed: RefCell::new(saved.closed),
        cleanups: RefCell::new(Vec::new()),
        next_id: Cell::new(0),
        tx,
        light: Cell::new(!style.is_dark()),
    });

    let win = app.make_window();
    for tab in saved.tabs {
        app.add_tab(&win.tabs, tab.session, tab.cwd, tab.title, None);
    }
    if win.tabs.n_pages() == 0 {
        app.new_tab(&win, false);
    } else {
        app.select(&win, saved.active as i32);
    }

    let weak = Rc::downgrade(&app);
    style.connect_dark_notify(move |style| {
        if let Some(app) = weak.upgrade() {
            app.set_light(!style.is_dark());
        }
    });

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

    win.window.present();
    app.activate(&win);
}

fn main() -> glib::ExitCode {
    claude_tabs::surface::add_user_paths();
    glib::set_prgname(Some(APP_ID));
    claude_tabs::surface::install_png_decoder();
    let application = adw::Application::builder().application_id(APP_ID).flags(gio::ApplicationFlags::NON_UNIQUE).build();
    application.connect_activate(build);
    application.run()
}

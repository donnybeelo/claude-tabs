mod split;
mod strip;
mod view;

use adw::prelude::*;
use claude_tabs::fx::Fx;
use claude_tabs::store::{self, Layout, SavedTab, SavedWindow, Store};
use claude_tabs::tab::{new_session_id, Tab};
use claude_tabs::{platform, AppEvent};
use gtk::glib::translate::IntoGlib;
use gtk::{gdk, gio, glib};
use split::Side;
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::mpsc::{self, Sender};
use std::time::{Duration, Instant};
use strip::{close_button, tab_widgets, Strip};
use view::View;

const APP_ID: &str = "io.github.donnybeelo.ClaudeTabs";
const NEW_TAB_TITLE: &str = "Claude Code";

const CSS: &str = "
tabbar tabbox.single-tab tab { background-color: color-mix(in srgb, currentColor 10%, transparent); }
tabbar tabbox.single-tab tab:hover { background-color: color-mix(in srgb, currentColor 13%, transparent); }
tabbar tabbox.single-tab tab:active { background-color: color-mix(in srgb, currentColor 19%, transparent); }
headerbar tabbar .box { padding: 0; }
headerbar tabbar tabbox { padding-top: 0; padding-bottom: 0; }
tabbar tab { transition: background-color 150ms ease-in-out, background-image 900ms ease-out; }
tabbar tab.claude-settling { transition: none; }
tabbar tab.claude-busy {
    background-image: linear-gradient(90deg, transparent, color-mix(in srgb, currentColor 20%, transparent) 70%, color-mix(in srgb, currentColor 32%, transparent) 88%, transparent), linear-gradient(90deg, transparent, color-mix(in srgb, currentColor 20%, transparent) 70%, color-mix(in srgb, currentColor 32%, transparent) 88%, transparent);
    background-size: 45% 100%;
    background-repeat: no-repeat;
    animation: claude-sweep 2.03s linear infinite;
}
tabbar tab.claude-done {
    background-image: linear-gradient(90deg, color-mix(in srgb, #d97757 55%, transparent), transparent 140px);
    animation: claude-flash 1.2s ease-out;
}
@keyframes claude-sweep { from { background-position: -81.82% 0, 109.82% 0; } to { background-position: 109.82% 0, 301.45% 0; } }
@keyframes claude-flash {
    0% { background-color: transparent; }
    10% { background-color: color-mix(in srgb, #d97757 70%, transparent); }
    100% { background-color: transparent; }
}
.island-area { padding: 2px 14px 10px; }
.island { min-width: 36px; min-height: 4px; border-radius: 99px; background-color: alpha(currentColor, 0.25); transition: background-color 150ms ease-out; }
.pane:focus-within .island { background-color: #d97757; }
.pane .island-area:hover .island { background-color: var(--popover-bg-color); color: var(--popover-fg-color); box-shadow: 0 1px 5px 1px rgb(0 0 0 / 18%), 0 0 0 1px rgb(0 0 0 / 8%); }
.island-tools { padding: 2px 2px 2px 10px; }
.island-tools button { min-width: 24px; min-height: 24px; padding: 0; }
.drag-chip { padding: 6px 14px; border-radius: 99px; background-color: var(--popover-bg-color); color: var(--popover-fg-color); }
tabbar tabbox tab.claude-split, tabbar tabbox tab.claude-split:hover, tabbar tabbox tab.claude-split:active, tabbar tabbox tab.claude-split:selected { background-color: transparent; }
tabbar tab.claude-split .tab-title, tabbar tab.claude-split .tab-close-button, tabbar tab.claude-split indicator { opacity: 0; }
.split-preview { margin: 6px; border-radius: 9px; background-color: color-mix(in srgb, #d97757 30%, transparent); }
";

#[derive(Clone)]
struct Win {
    window: adw::ApplicationWindow,
    tabs: adw::TabView,
    bar: adw::TabBar,
    strip: Strip,
    recent: Rc<RefCell<Vec<adw::TabPage>>>,
    cycling: Rc<Cell<Option<usize>>>,
}

struct App {
    me: Weak<App>,
    absorbed: RefCell<Option<View>>,
    dragging: RefCell<Option<View>>,
    application: adw::Application,
    wins: RefCell<Vec<Win>>,
    store: Store,
    closed: RefCell<Vec<(usize, SavedTab)>>,
    cleanups: RefCell<Vec<std::thread::JoinHandle<()>>>,
    next_id: Cell<u64>,
    tx: Sender<AppEvent>,
    light: Cell<bool>,
}

fn touch_recent(win: &Win) {
    if let Some(page) = win.tabs.selected_page() {
        let mut recent = win.recent.borrow_mut();
        recent.retain(|p| *p != page);
        recent.insert(0, page);
    }
}

fn pages(tabs: &adw::TabView) -> Vec<(adw::TabPage, View)> {
    tab_pages(tabs).into_iter().flat_map(|page| split::views(&page.child()).into_iter().map(move |view| (page.clone(), view))).collect()
}

fn tab_pages(tabs: &adw::TabView) -> Vec<adw::TabPage> {
    (0..tabs.n_pages()).map(|i| tabs.nth_page(i)).collect()
}

fn selected(tabs: &adw::TabView) -> Option<View> {
    tabs.selected_page().and_then(|page| split::active(&page.child()))
}

fn add_page(tabs: &adw::TabView, content: &gtk::Widget, position: Option<usize>) -> adw::TabPage {
    let bin = adw::Bin::builder().child(content).build();
    match position {
        Some(position) => tabs.insert(&bin, position.min(tabs.n_pages() as usize) as i32),
        None => tabs.append(&bin),
    }
}

fn show_preview(preview: &gtk::Box, side: Side, bounds: &gtk::graphene::Rect) {
    let (mut x, mut y, mut width, mut height) = (bounds.x(), bounds.y(), bounds.width(), bounds.height());
    if side.is_vertical() {
        height /= 2.0;
    } else {
        width /= 2.0;
    }
    match side {
        Side::Right => x += width,
        Side::Bottom => y += height,
        _ => {},
    }
    preview.set_margin_start(x as i32 + 6);
    preview.set_margin_top(y as i32 + 6);
    preview.set_size_request(width as i32 - 12, height as i32 - 12);
    preview.set_visible(true);
}

fn show_drag_chip(drag: &gdk::Drag, title: &str) {
    let chip = gtk::Label::builder().label(title).css_classes(["drag-chip"]).build();
    gtk::DragIcon::for_drag(drag).set_child(Some(&chip));
}

fn dragged_view(drop: &gtk::DropTarget) -> Option<View> {
    drop.value().and_then(|value| value.get::<View>().ok())
}

fn tab_at(bar: &adw::TabBar, x: f64, y: f64) -> Option<gtk::Widget> {
    let mut widget = bar.pick(x, y, gtk::PickFlags::DEFAULT);
    while let Some(w) = widget {
        if w.css_name() == "tab" {
            return Some(w);
        }
        widget = w.parent();
    }
    None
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
        let pane = self.make_pane(session, cwd, title.clone());
        let page = add_page(tabs, pane.upcast_ref(), position);
        page.set_title(&title);
        page
    }

    fn make_pane(&self, session: String, cwd: PathBuf, title: String) -> gtk::Overlay {
        self.next_id.set(self.next_id.get() + 1);
        let tab = Tab { id: self.next_id.get(), session, cwd, title, running: None, busy: false, fx: Fx::default() };
        let view = View::new(tab);
        let weak = self.me.clone();
        view.connect_has_focus_notify(move |view| {
            if view.has_focus() {
                view.mark_focused();
                if let Some(app) = weak.upgrade() {
                    app.refresh();
                }
            }
        });

        let close = gtk::Button::from_icon_name("window-close-symbolic");
        close.set_tooltip_text(Some("Close Pane"));
        close.set_focus_on_click(false);
        close.add_css_class("flat");
        close.add_css_class("circular");
        let (weak, target) = (self.me.clone(), view.downgrade());
        close.connect_clicked(move |_| {
            if let (Some(app), Some(view)) = (weak.upgrade(), target.upgrade()) {
                app.close_pane(&view);
            }
        });
        let tools = gtk::Box::builder().spacing(6).css_classes(["island-tools"]).build();
        tools.append(&gtk::Image::from_icon_name("list-drag-handle-symbolic"));
        tools.append(&close);
        let revealer = gtk::Revealer::builder().transition_type(gtk::RevealerTransitionType::SlideDown).transition_duration(150).child(&tools).build();
        let pill = gtk::Box::builder().css_classes(["island"]).build();
        pill.append(&revealer);
        let island = view.island();
        island.add_css_class("island-area");
        island.set_halign(gtk::Align::Center);
        island.set_valign(gtk::Align::Start);
        island.set_cursor_from_name(Some("grab"));
        island.set_visible(false);
        island.append(&pill);
        let hover = gtk::EventControllerMotion::new();
        hover.connect_contains_pointer_notify(move |hover| revealer.set_reveal_child(hover.contains_pointer()));
        island.add_controller(hover);
        let click = gtk::GestureClick::new();
        let target = view.downgrade();
        click.connect_pressed(move |_, _, _, _| {
            if let Some(view) = target.upgrade() {
                view.grab_focus();
            }
        });
        island.add_controller(click);
        let drag = gtk::DragSource::builder().actions(gdk::DragAction::MOVE).build();
        let target = view.downgrade();
        self.drag_panes(&drag, move |_, _| target.upgrade());
        island.add_controller(drag);

        let pane = gtk::Overlay::builder().css_classes(["pane"]).child(&view).width_request(160).height_request(100).build();
        pane.add_overlay(island);
        pane
    }

    /// Lets a drag pull a single pane out of its split tab
    fn drag_panes(&self, drag: &gtk::DragSource, find: impl Fn(f64, f64) -> Option<View> + 'static) {
        let weak = self.me.clone();
        drag.connect_prepare(move |_, x, y| {
            let view = find(x, y)?;
            weak.upgrade()?.dragging.replace(Some(view.clone()));
            let mut contents = vec![gdk::ContentProvider::for_value(&view.to_value())];
            if view.display().backend().is_wayland() {
                contents.push(gdk::ContentProvider::for_bytes("application/x-rootwindow-drop", &glib::Bytes::from_static(b"")));
            }
            Some(gdk::ContentProvider::new_union(&contents))
        });
        let weak = self.me.clone();
        drag.connect_drag_begin(move |_, drag| {
            let Some(app) = weak.upgrade() else { return };
            let Some(view) = app.dragging.borrow().clone() else { return };
            show_drag_chip(drag, &view.tab().title);
            glib::idle_add_local_once(move || {
                if app.dragging.borrow().as_ref() == Some(&view) {
                    if let Some((win, page, _)) = app.views().into_iter().find(|(_, _, v)| *v == view) {
                        win.strip.lift(&page, &view);
                    }
                    app.refresh();
                }
            });
        });
        let weak = self.me.clone();
        drag.connect_drag_cancel(move |_, _, reason| {
            if reason == gdk::DragCancelReason::NoTarget {
                return true;
            }
            let Some(app) = weak.upgrade() else { return false };
            if let Some(view) = app.dragging.take() {
                if let Some((win, _, _)) = app.views().into_iter().find(|(_, _, v)| *v == view) {
                    win.strip.put_back(&view);
                }
                view.mark_focused();
                app.show(&view);
            }
            false
        });
        let weak = self.me.clone();
        drag.connect_drag_end(move |_, _, _| {
            let Some(app) = weak.upgrade() else { return };
            for win in app.wins() {
                win.strip.set_preview(None);
            }
            if let Some(view) = app.dragging.take() {
                let win = app.make_window();
                app.unsplit(&view, &win.tabs, None);
                win.window.present();
            }
        });
    }

    /// Wraps a window's tabs so that tabs and panes can be dropped on their edges
    fn split_area(&self, tabs: &adw::TabView) -> gtk::Overlay {
        let preview = gtk::Box::builder()
            .css_classes(["split-preview"])
            .halign(gtk::Align::Start)
            .valign(gtk::Align::Start)
            .can_target(false)
            .visible(false)
            .build();
        let area = gtk::Overlay::builder().child(tabs).build();
        area.add_overlay(&preview);
        let drop = gtk::DropTarget::new(glib::Type::INVALID, gdk::DragAction::MOVE);
        drop.set_types(&[adw::TabPage::static_type(), adw::Bin::static_type(), View::static_type()]);
        drop.set_propagation_phase(gtk::PropagationPhase::Capture);
        drop.set_preload(true);
        let (shown, target) = (preview.clone(), tabs.clone());
        drop.connect_motion(move |drop, x, y| {
            let found = drop.widget().and_then(|area| split::pane_at(&target, &area, x, y));
            let Some((_, side, bounds)) = found.filter(|(view, ..)| dragged_view(drop).as_ref() != Some(view)) else {
                shown.set_visible(false);
                return gdk::DragAction::empty();
            };
            show_preview(&shown, side, &bounds);
            gdk::DragAction::MOVE
        });
        let shown = preview.clone();
        drop.connect_leave(move |_| shown.set_visible(false));
        let (weak, target) = (self.me.clone(), tabs.clone());
        drop.connect_drop(move |drop, value, x, y| {
            preview.set_visible(false);
            let found = drop.widget().and_then(|area| split::pane_at(&target, &area, x, y));
            let (Some(app), Some((view, side, _))) = (weak.upgrade(), found) else { return false };
            app.split(value, &view, side)
        });
        area.add_controller(drop);
        area
    }

    fn split(&self, dragged: &glib::Value, target: &View, side: Side) -> bool {
        let mut emptied = None;
        let space = if side.is_vertical() { target.height() } else { target.width() };
        let content = if let Ok(view) = dragged.get::<View>() {
            if view == *target {
                return false;
            }
            self.dragging.take();
            split::take(&view)
        } else {
            let page = dragged.get::<adw::TabPage>().ok();
            let bin = match &page {
                Some(page) => page.child().downcast::<adw::Bin>().ok(),
                None => dragged.get::<adw::Bin>().ok(),
            };
            let Some(bin) = bin.filter(|bin| !split::views(bin.upcast_ref()).contains(target)) else { return false };
            let content = bin.child();
            bin.set_child(gtk::Widget::NONE);
            if page.is_some() {
                self.absorbed.replace(Some(target.clone()));
            } else {
                emptied = Some(bin);
            }
            content
        };
        let Some(content) = content else { return false };
        let moved = split::active(&content);
        split::split(target, &content, side, space);
        if let Some((win, _, _)) = self.views().into_iter().find(|(_, _, view)| view == target) {
            for view in split::views(&content) {
                win.strip.start_opening(&view);
            }
        }
        if let Some(view) = moved {
            view.mark_focused();
        }
        if emptied.is_some() {
            self.close_empty_pages();
        }
        self.show(target);
        true
    }

    fn unsplit(&self, view: &View, target: &adw::TabView, position: Option<usize>) -> bool {
        let Some(pane) = split::take(view) else { return false };
        add_page(target, &pane, position);
        view.mark_focused();
        self.show(view);
        true
    }

    /// Selects the tab holding a terminal and focuses the pane used last
    fn show(&self, view: &View) {
        self.refresh();
        let Some((win, page, _)) = self.views().into_iter().find(|(_, _, v)| v == view) else { return };
        let active = split::active(&page.child());
        win.tabs.set_selected_page(&page);
        if let Some(active) = active {
            active.mark_focused();
        }
        touch_recent(&win);
        self.activate(&win);
    }

    fn close_empty_pages(&self) {
        for win in self.wins() {
            for page in tab_pages(&win.tabs) {
                if split::views(&page.child()).is_empty() {
                    win.tabs.close_page(&page);
                }
            }
        }
    }

    fn refresh(&self) {
        for win in self.wins() {
            for page in tab_pages(&win.tabs) {
                let child = page.child();
                let views = win.strip.shown(&page);
                for view in &views {
                    view.island().set_visible(views.len() > 1);
                }
                let Some(active) = split::active(&child) else { continue };
                let titles: Vec<String> = views.iter().map(|view| view.tab().title.clone()).collect();
                page.set_title(&titles.join(" | "));
                if page.is_selected() {
                    win.window.set_title(Some(&active.tab().title));
                }
            }
            win.strip.queue_draw();
        }
        self.style_tabs();
    }

    fn new_tab(&self, win: &Win, copy_cwd: bool) {
        let cwd = if copy_cwd { selected(&win.tabs).map(|view| view.tab().cwd.clone()) } else { None };
        let page = self.add_tab(&win.tabs, new_session_id(), cwd.unwrap_or_else(store::home), NEW_TAB_TITLE.into(), None);
        win.tabs.set_selected_page(&page);
    }

    fn activate(&self, win: &Win) {
        let Some(page) = win.tabs.selected_page() else { return };
        let Some(view) = split::active(&page.child()) else { return };
        for view in split::views(&page.child()) {
            view.start(&self.tx, self.light.get());
            view.mark_seen();
        }
        page.set_needs_attention(false);
        self.style_tabs();
        win.window.set_title(Some(&view.tab().title));
        view.grab_focus();
        self.save();
    }

    fn save(&self) {
        let views = self.views();
        self.follow_sessions();
        let tabs = views
            .iter()
            .map(|(_, _, view)| {
                let tab = view.tab();
                SavedTab { session: tab.session.clone(), cwd: tab.cwd.clone(), title: tab.title.clone(), place: None }
            })
            .collect();
        let current = self.current();
        let active = views
            .iter()
            .position(|(win, _, view)| current.as_ref().is_some_and(|c| c.tabs == win.tabs) && selected(&win.tabs).as_ref() == Some(view))
            .unwrap_or(0);
        let mut next = 0;
        let splits = self
            .wins()
            .iter()
            .flat_map(|win| tab_pages(&win.tabs))
            .filter_map(|page| split::layout(&page.child(), &mut next))
            .filter(|layout| matches!(layout, Layout::Split { .. }))
            .collect();
        self.store.save(&SavedWindow { tabs, active, closed: self.closed.borrow().clone(), splits });
    }

    fn close(&self, tabs: &adw::TabView, page: &adw::TabPage) {
        for view in split::views(&page.child()) {
            self.retire(&view, self.page_index(page));
        }
        tabs.close_page_finish(page, true);
        self.save();
    }

    fn close_pane(&self, view: &View) {
        let Some((win, page, _)) = self.views().into_iter().find(|(_, _, v)| v == view) else { return };
        if split::views(&page.child()).len() == 1 {
            win.tabs.close_page(&page);
            return;
        }
        self.retire(view, self.page_index(&page) + 1);
        win.strip.start_closing(&page, view);
        split::take(view);
        self.refresh();
        self.save();
        if page.is_selected() {
            self.activate(&win);
        }
    }

    fn page_index(&self, page: &adw::TabPage) -> usize {
        self.wins().iter().flat_map(|win| tab_pages(&win.tabs)).position(|p| p == *page).unwrap_or(0)
    }

    /// Keeps closed panes pointing at neighbours whose sessions have changed
    fn follow_sessions(&self) {
        for (_, _, view) in self.views() {
            let current = view.tab().session.clone();
            let previous = view.replace_known_session(&current);
            if previous == current {
                continue;
            }
            for place in self.closed.borrow_mut().iter_mut().filter_map(|(_, closed)| closed.place.as_mut()) {
                for neighbour in place.neighbours.iter_mut().filter(|neighbour| **neighbour == previous) {
                    neighbour.clone_from(&current);
                }
            }
        }
    }

    /// Ends a terminal's Claude and remembers it for reopening
    fn retire(&self, view: &View, index: usize) {
        view.tab().sync_session();
        self.follow_sessions();
        let place = split::place(view);
        let (saved, child) = {
            let mut tab = view.tab();
            tab.kill();
            let child = tab.running.take().map(|running| running.child);
            (SavedTab { session: tab.session.clone(), cwd: tab.cwd.clone(), title: tab.title.clone(), place }, child)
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
        self.follow_sessions();
        let Some((index, tab)) = self.closed.borrow_mut().pop() else { return };
        if let Some(place) = &tab.place {
            let open: Vec<View> = self.views().into_iter().map(|(_, _, view)| view).collect();
            if let Some(neighbour) = split::find_neighbour(&open, &place.neighbours) {
                let pane = self.make_pane(tab.session, tab.cwd, tab.title);
                split::insert(&neighbour, pane.upcast_ref(), place);
                let Some(view) = split::views(pane.upcast_ref()).pop() else { return };
                if let Some((win, _, _)) = self.views().into_iter().find(|(_, _, v)| *v == view) {
                    win.strip.start_opening(&view);
                    win.window.present();
                }
                view.mark_focused();
                self.show(&view);
                return;
            }
        }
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

    fn close_window(&self, win: &Win) {
        if self.wins.borrow().len() == 1 {
            self.exit();
        }
        for page in tab_pages(&win.tabs) {
            win.tabs.close_page(&page);
        }
    }

    fn cycle(&self, win: &Win, by: isize) {
        let open = tab_pages(&win.tabs);
        let mut recent = win.recent.borrow_mut();
        recent.retain(|page| open.contains(page));
        for page in open {
            if !recent.contains(&page) {
                recent.push(page);
            }
        }
        if recent.len() < 2 {
            return;
        }
        let position = (win.cycling.get().unwrap_or(0) as isize + by).rem_euclid(recent.len() as isize) as usize;
        win.cycling.set(Some(position));
        let page = recent[position].clone();
        drop(recent);
        win.tabs.set_selected_page(&page);
    }

    fn end_cycle(&self, win: &Win) {
        if win.cycling.take().is_some() {
            touch_recent(win);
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
            if !tab.fx.set_busy(busy, foreground, Instant::now()) {
                continue;
            }
            if busy {
                view.mark_busy();
                continue;
            }
            view.mark_idle(!foreground);
            if !foreground {
                page.set_needs_attention(true);
            }
        }
        self.style_tabs();
        if changed {
            self.save();
        }
    }

    fn style_tabs(&self) {
        let wins = self.wins();
        let shown = |win: &Win| tab_widgets(&win.bar).into_iter().map(|(widget, page)| (widget, win.strip.shown(&page), win.strip.is_closing(&page), page)).collect::<Vec<_>>();
        for (widget, views, closing, page) in wins.iter().flat_map(shown) {
            let split = views.len() > 1 || closing;
            if split != widget.has_css_class("claude-split") {
                widget.add_css_class("claude-settling");
                let widget = widget.clone();
                glib::timeout_add_local_once(Duration::from_millis(50), move || widget.remove_css_class("claude-settling"));
            }
            let busy = views.iter().any(|view| view.tab().busy);
            if let Some(close) = close_button(&widget) {
                close.set_can_target(!split);
            }
            for (class, on) in [("claude-busy", busy && !split), ("claude-done", page.needs_attention() && !split), ("claude-split", split)] {
                if on != widget.has_css_class(class) {
                    if on {
                        widget.add_css_class(class);
                    } else {
                        widget.remove_css_class(class);
                    }
                }
            }
        }
        for win in wins {
            win.strip.animate();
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
        for win in self.wins() {
            win.window.set_visible(false);
        }
        if let Some(display) = gdk::Display::default() {
            display.flush();
        }
        self.sync_sessions();
        self.save();
        for (_, _, view) in self.views() {
            view.tab().kill();
        }
        self.store.touch();
        self.store.release();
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
                let Some((_, _, view)) = self.find(id) else { return };
                let title = if title.is_empty() { NEW_TAB_TITLE.to_string() } else { title };
                {
                    let mut tab = view.tab();
                    tab.title = title;
                    tab.sync_session();
                }
                self.refresh();
                self.save();
            },
            AppEvent::Exited(id) => {
                if let Some((_, _, view)) = self.find(id) {
                    self.close_pane(&view);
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
                if let Some(view) = selected(&win.tabs) {
                    self.close_pane(&view);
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
            K::Tab if ctrl => self.cycle(win, 1),
            K::ISO_Left_Tab | K::Tab if ctrl_shift => self.cycle(win, -1),
            K::Page_Down if ctrl => self.step(win, 1),
            K::Page_Up if ctrl => self.step(win, -1),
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
        new_tab.set_valign(gtk::Align::Center);
        let logo = gtk::DrawingArea::builder().content_width(22).content_height(22).valign(gtk::Align::Center).build();
        logo.set_draw_func(|_, cr, width, _| draw_logo(cr, width as f64));
        logo.set_margin_start(6);
        let start_controls = gtk::WindowControls::new(gtk::PackType::Start);
        let end_controls = gtk::WindowControls::new(gtk::PackType::End);
        for controls in [&start_controls, &end_controls] {
            controls.bind_property("empty", controls, "visible").invert_boolean().sync_create().build();
        }
        let strip = Strip::new(&bar);
        let weak = Rc::downgrade(self);
        strip.connect_settled(move || {
            if let Some(app) = weak.upgrade() {
                app.style_tabs();
            }
        });
        for widget in [start_controls.upcast_ref::<gtk::Widget>(), logo.upcast_ref(), strip.upcast_ref(), new_tab.upcast_ref(), end_controls.upcast_ref()] {
            row.append(widget);
        }
        let move_window = gtk::GestureDrag::new();
        move_window.set_propagation_phase(gtk::PropagationPhase::Capture);
        let single = tabs.clone();
        let weak = Rc::downgrade(self);
        let tab_bar = bar.clone();
        move_window.connect_drag_update(move |gesture, dx, dy| {
            let bar = gesture.widget().expect("gesture is attached");
            if single.n_pages() != 1 || dx.hypot(dy) < 8.0 {
                return;
            }
            let (Some(native), Some((x, y)), Some(device)) = (bar.native(), gesture.start_point(), gesture.device()) else { return };
            let several = weak.upgrade().is_some_and(|app| app.wins.borrow().len() > 1);
            if tab_at(&tab_bar, x, y).is_some_and(|tab| several || tab.has_css_class("claude-split")) {
                return;
            }
            let Some(point) = bar.compute_point(&native, &gtk::graphene::Point::new(x as f32, y as f32)) else { return };
            let (ox, oy) = native.surface_transform();
            if let Some(toplevel) = native.surface().and_downcast::<gdk::Toplevel>() {
                let button = gesture.current_button() as i32;
                toplevel.begin_move(&device, button, point.x() as f64 + ox, point.y() as f64 + oy, gesture.current_event_time());
            }
            gesture.reset();
        });
        bar.add_controller(move_window);
        let drag = gtk::DragSource::builder().actions(gdk::DragAction::MOVE).propagation_phase(gtk::PropagationPhase::Capture).build();
        let weak = Rc::downgrade(self);
        let (source, tab_bar) = (tabs.clone(), bar.clone());
        drag.connect_prepare(move |drag, x, y| {
            let app = weak.upgrade()?;
            if source.n_pages() != 1 || app.wins.borrow().len() < 2 {
                return None;
            }
            let tab = tab_at(&tab_bar, x, y).filter(|tab| !tab.has_css_class("claude-split"))?;
            drag.set_icon(Some(&gtk::WidgetPaintable::new(Some(&tab))), 0, 0);
            Some(gdk::ContentProvider::for_value(&source.selected_page()?.child().downcast::<adw::Bin>().ok()?.to_value()))
        });
        bar.add_controller(drag);
        let drag = gtk::DragSource::builder().actions(gdk::DragAction::MOVE).propagation_phase(gtk::PropagationPhase::Capture).build();
        let segments = strip.downgrade();
        self.drag_panes(&drag, move |x, y| segments.upgrade()?.view_at(x, y).filter(|view| view.root().is_some()));
        let click = gtk::GestureClick::builder().propagation_phase(gtk::PropagationPhase::Capture).build();
        click.group_with(&drag);
        strip.add_controller(drag);
        let pressed: Rc<RefCell<Option<View>>> = Rc::default();
        let closing = pressed.clone();
        let weak = Rc::downgrade(self);
        click.connect_pressed(move |click, _, x, y| {
            let Some(strip) = click.widget().and_downcast::<Strip>() else { return };
            closing.replace(strip.close_at(x, y));
            if closing.borrow().is_some() {
                click.set_state(gtk::EventSequenceState::Claimed);
                return;
            }
            let Some(view) = strip.view_at(x, y) else { return };
            click.set_state(gtk::EventSequenceState::Claimed);
            view.mark_focused();
            let weak = weak.clone();
            glib::idle_add_local_once(move || {
                if let Some(app) = weak.upgrade() {
                    app.show(&view);
                }
            });
        });
        let weak = Rc::downgrade(self);
        click.connect_released(move |click, _, x, y| {
            let pressed = pressed.take();
            let released = click.widget().and_downcast::<Strip>().and_then(|strip| strip.close_at(x, y));
            if let (Some(app), Some(view)) = (weak.upgrade(), pressed.filter(|view| released.as_ref() == Some(view))) {
                app.close_pane(&view);
            }
        });
        strip.add_controller(click);
        let middle = gtk::GestureClick::builder().button(gdk::BUTTON_MIDDLE).propagation_phase(gtk::PropagationPhase::Capture).build();
        let pressed: Rc<RefCell<Option<View>>> = Rc::default();
        let closing = pressed.clone();
        middle.connect_pressed(move |middle, _, x, y| {
            closing.replace(middle.widget().and_downcast::<Strip>().and_then(|strip| strip.view_at(x, y)));
            if closing.borrow().is_some() {
                middle.set_state(gtk::EventSequenceState::Claimed);
            }
        });
        let weak = Rc::downgrade(self);
        middle.connect_released(move |middle, _, x, y| {
            let pressed = pressed.take();
            let released = middle.widget().and_downcast::<Strip>().and_then(|strip| strip.view_at(x, y));
            if let (Some(app), Some(view)) = (weak.upgrade(), pressed.filter(|view| released.as_ref() == Some(view))) {
                app.close_pane(&view);
            }
        });
        strip.add_controller(middle);
        let drop = gtk::DropTarget::new(glib::Type::INVALID, gdk::DragAction::MOVE);
        drop.set_types(&[adw::Bin::static_type(), View::static_type()]);
        drop.set_preload(true);
        let on_strip = |drop: &gtk::DropTarget, strip: &Strip, x: f64, y: f64| {
            let point = drop.widget().and_then(|header| header.compute_point(strip, &gtk::graphene::Point::new(x as f32, y as f32)));
            point.map_or((x, y), |point| (point.x() as f64, point.y() as f64))
        };
        let (weak, bar_strip) = (Rc::downgrade(self), strip.clone());
        drop.connect_motion(move |drop, x, y| {
            let (x, y) = on_strip(drop, &bar_strip, x, y);
            let preview = dragged_view(drop).and_then(|view| bar_strip.slot_at(&view, x, y).map(|index| (view, index)));
            if let Some(app) = weak.upgrade().filter(|_| bar_strip.set_preview(preview)) {
                app.refresh();
            }
            gdk::DragAction::MOVE
        });
        let (weak, bar_strip) = (Rc::downgrade(self), strip.clone());
        drop.connect_leave(move |_| {
            if let Some(app) = weak.upgrade().filter(|_| bar_strip.set_preview(None)) {
                app.refresh();
            }
        });
        let weak = Rc::downgrade(self);
        let (target, bar_strip) = (tabs.clone(), strip.clone());
        drop.connect_drop(move |drop, value, x, y| {
            let Some(app) = weak.upgrade() else { return false };
            if let Ok(view) = value.get::<View>() {
                app.dragging.take();
                let (x, y) = on_strip(drop, &bar_strip, x, y);
                let Some(index) = bar_strip.slot_at(&view, x, y) else {
                    return app.unsplit(&view, &target, Some(bar_strip.position_at(x)));
                };
                if let Some((_, page, _)) = app.views().into_iter().find(|(_, _, v)| *v == view) {
                    bar_strip.put_back(&view);
                    split::reorder(&page.child(), &view, index);
                    view.mark_focused();
                    app.show(&view);
                }
                return true;
            }
            let Ok(bin) = value.get::<adw::Bin>() else { return false };
            let found = app.views().into_iter().find(|(_, page, _)| page.child() == bin);
            let Some((from, page, _)) = found.filter(|(from, _, _)| from.tabs != target) else { return false };
            from.tabs.transfer_page(&page, &target, target.n_pages());
            target.set_selected_page(&page);
            true
        });
        header.add_controller(drop);
        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&header);
        toolbar.set_content(Some(&self.split_area(&tabs)));
        let window = adw::ApplicationWindow::builder()
            .application(&self.application)
            .default_width(1000)
            .default_height(700)
            .title(NEW_TAB_TITLE)
            .content(&toolbar)
            .build();
        let win = Win { window: window.clone(), tabs: tabs.clone(), bar, strip, recent: Rc::default(), cycling: Rc::default() };
        self.wins.borrow_mut().push(win.clone());

        let weak = Rc::downgrade(self);
        let w = win.clone();
        tabs.connect_selected_page_notify(move |tabs| {
            if w.cycling.get().is_none() && !tabs.is_transferring_page() {
                touch_recent(&w);
            }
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
        let recent = win.recent.clone();
        tabs.connect_page_detached(move |tabs, page, _| {
            if tabs.is_transferring_page() {
                let open = tab_pages(tabs);
                let previous = recent.borrow().iter().find(|p| *p != page && open.contains(p)).cloned();
                if let Some(previous) = previous {
                    tabs.set_selected_page(&previous);
                }
            }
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
            if let Some(target) = app.absorbed.take() {
                let discarded = adw::TabView::new();
                let holder = discarded.clone();
                glib::idle_add_local_full(glib::Priority::HIGH, move || {
                    for page in tab_pages(&holder) {
                        holder.close_page(&page);
                    }
                    app.show(&target);
                    glib::ControlFlow::Break
                });
                return Some(discarded);
            }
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
        window.connect_close_request(move |window| {
            let Some(app) = weak.upgrade() else { return glib::Propagation::Proceed };
            let working = tab_pages(&w.tabs).iter().filter(|page| split::views(&page.child()).iter().any(|view| view.tab().is_working())).count();
            if working == 0 {
                app.close_window(&w);
                return glib::Propagation::Stop;
            }
            let body = if working == 1 {
                "A tab still has something running. Closing the window will stop it.".to_string()
            } else {
                format!("{working} tabs still have something running. Closing the window will stop them.")
            };
            let dialog = adw::MessageDialog::new(Some(window), Some("Close this window?"), Some(&body));
            dialog.add_responses(&[("cancel", "_Cancel"), ("close", "_Close")]);
            dialog.set_response_appearance("close", adw::ResponseAppearance::Destructive);
            dialog.set_default_response(Some("cancel"));
            dialog.set_close_response("cancel");
            let weak = Rc::downgrade(&app);
            let w = w.clone();
            dialog.connect_response(None, move |_, response| {
                if let (Some(app), "close") = (weak.upgrade(), response) {
                    app.close_window(&w);
                }
            });
            dialog.present();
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
        let weak = Rc::downgrade(self);
        let w = win.clone();
        shortcuts.connect_key_released(move |_, keyval, _, _| {
            if let (Some(app), gdk::Key::Control_L | gdk::Key::Control_R) = (weak.upgrade(), keyval) {
                app.end_cycle(&w);
            }
        });
        window.add_controller(shortcuts);
        win
    }
}

const LOGO: &str = "m7.09 14.3.2-.87.22-1.12.18-.9.17-1.11.1-.36v-.03l-.08.01-.84 1.15-1.27 1.72-1.01 1.06-.24.1-.42-.21.04-.39.24-.34 1.39-1.78.84-1.11.55-.63v-.08h-.04l-3.7 2.41-.66.08-.29-.27.04-.43.14-.14 1.11-.77 2.76-1.54.04-.14-.04-.07h-.14l-.46-.03-1.57-.04-1.36-.06-1.33-.07-.34-.07-.31-.42.03-.21.28-.18.41.03.88.07 1.33.08.97.06 1.43.15h.22l.03-.1-.07-.06-.06-.06-1.39-.92-1.48-.98-.78-.57-.42-.29-.21-.27-.08-.59.38-.42.52.04.13.03.52.41 1.11.85L6.22 6l.21.17.1-.06v-.04l-.1-.15-.78-1.43-.84-1.46-.38-.6-.1-.36c-.04-.13-.06-.27-.06-.42l.43-.59.24-.08.59.08.24.21.36.83.57 1.3.91 1.76.27.53.14.48.06.15h.1v-.08l.07-1.01.14-1.22.14-1.57.04-.45.22-.53.43-.28.34.15.28.41-.04.25-.15 1.08-.34 1.69-.21 1.15h.13l.14-.15.57-.76.97-1.2.42-.48.5-.53.32-.25h.6l.43.66-.2.69-.62.78-.52.66-.74.99-.45.8.04.06h.1l1.67-.36.91-.15 1.06-.18.49.22.06.22-.2.48-1.15.28-1.34.27-2 .48h-.03l.03.06.9.08.39.03h.95l1.76.13.46.31.27.36-.04.29-.71.35-.95-.22-2.24-.53-.76-.18h-.11v.06l.64.63 1.16 1.05 1.47 1.36.07.34-.18.28-.2-.03-1.29-.98-.5-.43-1.12-.94h-.07v.1l.25.38L11.81 13l.07.63-.1.2-.36.13-.38-.07-.81-1.12-.83-1.27-.67-1.13-.07.06-.41 4.23-.18.21-.42.17-.35-.27-.2-.43-.01-.04Z";

fn path_tokens(path: &str) -> Vec<Result<char, f64>> {
    let bytes = path.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if c.is_ascii_alphabetic() {
            tokens.push(Ok(c as char));
            i += 1;
        } else if c.is_ascii_digit() || c == b'.' || c == b'-' {
            let start = i;
            i += 1;
            let mut dot = c == b'.';
            while i < bytes.len() && (bytes[i].is_ascii_digit() || (bytes[i] == b'.' && !dot)) {
                dot |= bytes[i] == b'.';
                i += 1;
            }
            tokens.push(Err(path[start..i].parse().unwrap_or(0.0)));
        } else {
            i += 1;
        }
    }
    tokens
}

fn draw_logo(cr: &gtk::cairo::Context, size: f64) {
    cr.scale(size / 16.0, size / 16.0);
    let tokens = path_tokens(LOGO);
    let (mut x, mut y, mut start) = (0.0, 0.0, (0.0, 0.0));
    let mut command = 'm';
    let mut i = 0;
    while i < tokens.len() {
        if let Ok(c) = tokens[i] {
            command = c;
            i += 1;
            if c.eq_ignore_ascii_case(&'z') {
                cr.close_path();
                (x, y) = start;
            }
            continue;
        }
        let count = match command.to_ascii_lowercase() {
            'h' | 'v' => 1,
            'c' => 6,
            _ => 2,
        };
        let n: Vec<f64> = tokens[i..].iter().take(count).map(|t| t.err().unwrap_or(0.0)).collect();
        i += count;
        if n.len() < count {
            break;
        }
        let relative = command.is_ascii_lowercase();
        let (ox, oy) = if relative { (x, y) } else { (0.0, 0.0) };
        match command.to_ascii_lowercase() {
            'm' => {
                (x, y) = (ox + n[0], oy + n[1]);
                cr.move_to(x, y);
                start = (x, y);
                command = if relative { 'l' } else { 'L' };
            },
            'l' => {
                (x, y) = (ox + n[0], oy + n[1]);
                cr.line_to(x, y);
            },
            'h' => {
                x = ox + n[0];
                cr.line_to(x, y);
            },
            'v' => {
                y = oy + n[0];
                cr.line_to(x, y);
            },
            'c' => {
                cr.curve_to(ox + n[0], oy + n[1], ox + n[2], oy + n[3], ox + n[4], oy + n[5]);
                (x, y) = (ox + n[4], oy + n[5]);
            },
            _ => {},
        }
    }
    cr.set_source_rgb(0xd9 as f64 / 255.0, 0x77 as f64 / 255.0, 0x57 as f64 / 255.0);
    let _ = cr.fill();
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
    let app = Rc::new_cyclic(|me| App {
        me: me.clone(),
        absorbed: RefCell::default(),
        dragging: RefCell::default(),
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
    let mut panes: Vec<Option<gtk::Widget>> =
        saved.tabs.into_iter().map(|tab| Some(app.make_pane(tab.session, tab.cwd, tab.title).upcast())).collect();
    let active = panes.get(saved.active).and_then(|pane| split::active(pane.as_ref()?));
    for index in 0..panes.len() {
        let layout = saved.splits.iter().find(|layout| layout.first() == index).cloned().unwrap_or(Layout::Pane(index));
        if let Some(content) = split::build(&layout, &mut panes) {
            add_page(&win.tabs, &content, None);
        }
    }
    match active {
        Some(view) => {
            view.mark_focused();
            app.show(&view);
        },
        None => app.new_tab(&win, false),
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

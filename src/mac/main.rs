mod tabfx;
mod view;

use claude_tabs::fx::Fx;
use claude_tabs::store::{self, SavedTab, SavedWindow, Store};
use claude_tabs::tab::{new_session_id, Tab};
use claude_tabs::{platform, AppEvent};
use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject, Sel};
use objc2::{define_class, msg_send, sel, DefinedClass, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate, NSBackingStoreType, NSBeep, NSMenu, NSMenuItem,
    NSPasteboard, NSPasteboardTypeString, NSTextField, NSView, NSWindow, NSWindowDelegate,
    NSWindowOrderingMode, NSWindowStyleMask, NSWindowTabbingMode,
};
use objc2_foundation::{ns_string, MainThreadMarker, NSNotification, NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString};
use std::cell::{Cell, OnceCell, RefCell};
use std::path::PathBuf;
use std::sync::mpsc::{self, Sender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use view::TermView;

const NEW_TAB_TITLE: &str = "Claude Code";

struct Page {
    window: Retained<NSWindow>,
    view: Retained<TermView>,
}

struct State {
    store: Store,
    closed: Vec<(usize, SavedTab)>,
    cleanups: Vec<JoinHandle<()>>,
    next_id: u64,
    light: bool,
}

struct Ivars {
    tx: Sender<AppEvent>,
    state: RefCell<Option<State>>,
    pages: RefCell<Vec<Page>>,
    animating: Cell<bool>,
}

thread_local! {
    static APP: OnceCell<Retained<Delegate>> = const { OnceCell::new() };
}

fn with_app(f: impl FnOnce(&Delegate)) {
    APP.with(|app| {
        if let Some(app) = app.get() {
            f(app);
        }
    });
}

fn on_main(f: impl FnOnce(&Delegate) + Send + 'static) {
    DispatchQueue::main().exec_async(move || with_app(f));
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Ivars]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl NSApplicationDelegate for Delegate {
        #[unsafe(method(applicationDidFinishLaunching:))]
        fn did_finish_launching(&self, _notification: &NSNotification) {
            self.launch();
        }

        #[unsafe(method(applicationShouldTerminateAfterLastWindowClosed:))]
        fn terminate_after_last_window(&self, _app: &NSApplication) -> bool {
            true
        }

        #[unsafe(method(applicationWillTerminate:))]
        fn will_terminate(&self, _notification: &NSNotification) {
            self.shutdown();
        }
    }

    unsafe impl NSWindowDelegate for Delegate {
        #[unsafe(method(windowDidBecomeKey:))]
        fn window_did_become_key(&self, notification: &NSNotification) {
            if let Some(index) = self.index_of(notification) {
                self.activate(index);
            }
        }

        #[unsafe(method(windowDidResignKey:))]
        fn window_did_resign_key(&self, notification: &NSNotification) {
            if let Some(index) = self.index_of(notification) {
                let view = self.ivars().pages.borrow()[index].view.clone();
                view.focus(false);
            }
        }

        #[unsafe(method(windowWillClose:))]
        fn window_will_close(&self, notification: &NSNotification) {
            if let Some(index) = self.index_of(notification) {
                self.close(index);
            }
        }
    }

    impl Delegate {
        #[unsafe(method(newTab:))]
        fn new_tab_action(&self, _sender: Option<&AnyObject>) {
            self.new_tab(false);
        }

        #[unsafe(method(reopenTab:))]
        fn reopen_tab_action(&self, _sender: Option<&AnyObject>) {
            self.reopen_tab();
        }

        #[unsafe(method(selectTabNumber:))]
        fn select_tab_action(&self, sender: Option<&NSMenuItem>) {
            if let Some(item) = sender {
                self.select(item.tag());
            }
        }
    }
);

impl Delegate {
    fn new(mtm: MainThreadMarker, tx: Sender<AppEvent>) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Ivars { tx, state: RefCell::new(None), pages: RefCell::new(Vec::new()), animating: Cell::new(false) });
        unsafe { msg_send![super(this), init] }
    }

    fn state<T>(&self, f: impl FnOnce(&mut State) -> T) -> T {
        f(self.ivars().state.borrow_mut().as_mut().expect("state is set at launch"))
    }

    fn index_of(&self, notification: &NSNotification) -> Option<usize> {
        let object = notification.object()?;
        let pages = self.ivars().pages.borrow();
        pages.iter().position(|page| std::ptr::eq(Retained::as_ptr(&page.window).cast::<AnyObject>(), &*object))
    }

    fn find(&self, id: u64) -> Option<usize> {
        self.ivars().pages.borrow().iter().position(|page| page.view.surface().tab.id == id)
    }

    fn ordered(&self) -> Vec<usize> {
        let pages = self.ivars().pages.borrow();
        let mut order: Vec<usize> = Vec::new();
        for page in pages.iter() {
            let group = page.window.tabbedWindows().map(|windows| windows.to_vec()).unwrap_or_else(|| vec![page.window.clone()]);
            for window in group {
                if let Some(index) = pages.iter().position(|p| std::ptr::eq(&*p.window, &*window)) {
                    if !order.contains(&index) {
                        order.push(index);
                    }
                }
            }
        }
        order
    }

    fn key_index(&self) -> Option<usize> {
        self.ivars().pages.borrow().iter().position(|page| page.window.isKeyWindow())
    }

    fn launch(&self) {
        let mtm = self.mtm();
        let app = NSApplication::sharedApplication(mtm);
        self.build_menu(&app);
        let (store, saved) = Store::open();
        let light = !is_dark(&app);
        *self.ivars().state.borrow_mut() = Some(State { store, closed: saved.closed, cleanups: Vec::new(), next_id: 0, light });

        for tab in saved.tabs {
            self.add_page(tab.session, tab.cwd, tab.title, None);
        }
        if self.ivars().pages.borrow().is_empty() {
            self.add_page(new_session_id(), store::home(), NEW_TAB_TITLE.into(), None);
        }
        let ordered = self.ordered();
        let active = ordered.get(saved.active).or(ordered.first()).copied().unwrap_or(0);
        let window = self.ivars().pages.borrow()[active].window.clone();
        window.makeKeyAndOrderFront(None);

        app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
        #[allow(deprecated)]
        app.activateIgnoringOtherApps(true);

        std::thread::spawn(|| loop {
            std::thread::sleep(Duration::from_secs(1));
            on_main(|app| app.tick());
        });
        std::thread::spawn(|| loop {
            std::thread::sleep(Duration::from_millis(16));
            on_main(|app| app.animate(false));
        });
    }

    fn add_page(&self, session: String, cwd: PathBuf, title: String, position: Option<usize>) -> Retained<NSWindow> {
        let mtm = self.mtm();
        let id = self.state(|state| {
            state.next_id += 1;
            state.next_id
        });
        let tab = Tab { id, session, cwd, title: title.clone(), running: None, busy: false, fx: Fx::default() };
        let view = TermView::new(mtm, tab);

        let ordered = self.ordered();
        let anchor = {
            let pages = self.ivars().pages.borrow();
            let at = |i: usize| ordered.get(i).map(|&index| pages[index].window.clone());
            match position {
                Some(0) => at(0).map(|window| (window, NSWindowOrderingMode::Below)),
                Some(position) => at(position - 1).or_else(|| ordered.last().map(|&i| pages[i].window.clone())).map(|window| (window, NSWindowOrderingMode::Above)),
                None => ordered.last().map(|&i| (pages[i].window.clone(), NSWindowOrderingMode::Above)),
            }
        };
        let frame = anchor.as_ref().map_or(NSRect::new(NSPoint::new(200.0, 200.0), NSSize::new(1000.0, 680.0)), |(window, _)| window.frame());

        let style = NSWindowStyleMask::Titled | NSWindowStyleMask::Closable | NSWindowStyleMask::Miniaturizable | NSWindowStyleMask::Resizable;
        let window = unsafe { NSWindow::initWithContentRect_styleMask_backing_defer(NSWindow::alloc(mtm), frame, style, NSBackingStoreType::Buffered, false) };
        unsafe { window.setReleasedWhenClosed(false) };
        window.setFrame_display(frame, false);
        window.setTabbingMode(NSWindowTabbingMode::Preferred);
        window.setTabbingIdentifier(ns_string!("claude-tabs"));
        window.setTitle(&NSString::from_str(&title));
        window.setContentView(Some(&view));
        window.makeFirstResponder(Some(&view));
        window.setAcceptsMouseMovedEvents(true);
        window.setDelegate(Some(ProtocolObject::from_ref(self)));
        self.ivars().pages.borrow_mut().push(Page { window: window.clone(), view });
        if let Some((anchor, ordering)) = anchor {
            anchor.addTabbedWindow_ordered(&window, ordering);
        }
        window
    }

    fn new_tab(&self, copy_cwd: bool) {
        let cwd = copy_cwd.then(|| self.key_index().map(|i| self.ivars().pages.borrow()[i].view.surface().tab.cwd.clone())).flatten();
        let window = self.add_page(new_session_id(), cwd.unwrap_or_else(store::home), NEW_TAB_TITLE.into(), None);
        window.makeKeyAndOrderFront(None);
    }

    fn reopen_tab(&self) {
        let Some((index, tab)) = self.state(|state| state.closed.pop()) else { return };
        let window = self.add_page(tab.session, tab.cwd, tab.title, Some(index));
        window.makeKeyAndOrderFront(None);
    }

    fn select(&self, number: isize) {
        let ordered = self.ordered();
        let index = if number >= 9 { ordered.last() } else { ordered.get(number.max(1) as usize - 1) };
        if let Some(&index) = index {
            let window = self.ivars().pages.borrow()[index].window.clone();
            window.makeKeyAndOrderFront(None);
        }
    }

    fn activate(&self, index: usize) {
        let (window, view) = {
            let pages = self.ivars().pages.borrow();
            (pages[index].window.clone(), pages[index].view.clone())
        };
        let light = self.state(|state| state.light);
        view.start(&self.ivars().tx, light);
        window.tab().setAccessoryView(None);
        view.surface().tab.fx.seen(Instant::now());
        view.focus(true);
        self.save();
        self.animate(true);
    }

    fn animate(&self, force: bool) {
        let now = Instant::now();
        let pages: Vec<(Retained<NSWindow>, Retained<TermView>)> = self.ivars().pages.borrow().iter().map(|p| (p.window.clone(), p.view.clone())).collect();
        let any = pages.iter().any(|(_, view)| view.surface().tab.fx.animating(now));
        if !self.ivars().animating.replace(any) && !any && !force {
            return;
        }
        let mtm = self.mtm();
        for (window, _) in &pages {
            let buttons = tabfx::tab_buttons(window);
            let group = window.tabbedWindows().map(|windows| windows.to_vec()).unwrap_or_default();
            if buttons.len() != group.len() {
                continue;
            }
            for (button, tabbed) in buttons.iter().zip(group) {
                let Some((_, view)) = pages.iter().find(|(w, _)| std::ptr::eq(&**w, &*tabbed)) else { continue };
                let cells = view.surface().tab.fx.cells(tabfx::cell_count(button), now);
                tabfx::paint(mtm, button, &cells);
            }
        }
    }

    fn save(&self) {
        let ordered = self.ordered();
        let (tabs, active) = {
            let pages = self.ivars().pages.borrow();
            let tabs = ordered
                .iter()
                .map(|&i| {
                    let surface = pages[i].view.surface();
                    SavedTab { session: surface.tab.session.clone(), cwd: surface.tab.cwd.clone(), title: surface.tab.title.clone(), place: None }
                })
                .collect();
            (tabs, ordered.iter().position(|&i| pages[i].window.isKeyWindow()).unwrap_or(0))
        };
        self.state(|state| {
            let saved = SavedWindow { tabs, active, closed: state.closed.clone(), splits: Vec::new() };
            state.store.save(&saved);
        });
    }

    fn close(&self, index: usize) {
        let position = self.ordered().iter().position(|&i| i == index).unwrap_or(0);
        let page = self.ivars().pages.borrow_mut().remove(index);
        page.window.setDelegate(None);
        let (saved, child) = {
            let mut surface = page.view.surface();
            let tab = &mut surface.tab;
            tab.sync_session();
            tab.kill();
            let child = tab.running.take().map(|running| running.child);
            (SavedTab { session: tab.session.clone(), cwd: tab.cwd.clone(), title: tab.title.clone(), place: None }, child)
        };
        let session = saved.session.clone();
        let cleanup = std::thread::spawn(move || {
            let mut child = child;
            for _ in 0..100 {
                if child.as_mut().is_none_or(|c| !matches!(c.try_wait(), Ok(None))) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            store::drop_if_boring(&session);
        });
        self.state(|state| {
            state.cleanups.push(cleanup);
            state.closed.push((position, saved));
            if state.closed.len() > 50 {
                state.closed.remove(0);
            }
        });
        self.save();
    }

    fn tick(&self) {
        let mtm = self.mtm();
        let light = !is_dark(&NSApplication::sharedApplication(mtm));
        if self.state(|state| std::mem::replace(&mut state.light, light)) != light {
            let push = if light { b"\x1b[?997;2n" } else { b"\x1b[?997;1n" };
            for page in self.ivars().pages.borrow().iter() {
                let mut surface = page.view.surface();
                surface.tab.set_light(light);
                surface.tab.write(push.to_vec());
                drop(surface);
                page.view.setNeedsDisplay(true);
            }
        }

        let mut changed = false;
        let pages: Vec<(Retained<NSWindow>, Retained<TermView>)> = self.ivars().pages.borrow().iter().map(|p| (p.window.clone(), p.view.clone())).collect();
        for (window, view) in pages {
            let (flipped, busy) = {
                let mut surface = view.surface();
                changed |= surface.tab.sync_session();
                let busy = surface.tab.busy;
                (surface.tab.fx.set_busy(busy, window.isKeyWindow(), Instant::now()), busy)
            };
            if !flipped {
                continue;
            }
            let accessory: Option<Retained<NSView>> = if !busy && !window.isKeyWindow() {
                Some(Retained::into_super(Retained::into_super(NSTextField::labelWithString(ns_string!("●"), mtm))))
            } else {
                None
            };
            window.tab().setAccessoryView(accessory.as_deref());
        }
        if changed {
            self.save();
        }
    }

    fn shutdown(&self) {
        let pages: Vec<Retained<TermView>> = self.ivars().pages.borrow().iter().map(|p| p.view.clone()).collect();
        for view in &pages {
            view.surface().tab.sync_session();
        }
        self.save();
        for view in &pages {
            view.surface().tab.kill();
        }
        let cleanups = self.state(|state| {
            state.store.touch();
            std::mem::take(&mut state.cleanups)
        });
        for cleanup in cleanups {
            let _ = cleanup.join();
        }
    }

    fn handle(&self, event: AppEvent) {
        match event {
            AppEvent::Output(id, bytes) => {
                if let Some(index) = self.find(id) {
                    let view = self.ivars().pages.borrow()[index].view.clone();
                    view.feed(&bytes);
                }
            },
            AppEvent::Title(id, title) => {
                let Some(index) = self.find(id) else { return };
                let title = if title.is_empty() { NEW_TAB_TITLE.to_string() } else { title };
                let (window, view) = {
                    let pages = self.ivars().pages.borrow();
                    (pages[index].window.clone(), pages[index].view.clone())
                };
                {
                    let mut surface = view.surface();
                    surface.tab.title = title.clone();
                    surface.tab.sync_session();
                }
                window.setTitle(&NSString::from_str(&title));
                self.save();
            },
            AppEvent::Exited(id) => {
                if let Some(index) = self.find(id) {
                    let window = self.ivars().pages.borrow()[index].window.clone();
                    window.close();
                }
            },
            AppEvent::Bell => NSBeep(),
            AppEvent::Clipboard(text) => {
                let pasteboard = NSPasteboard::generalPasteboard();
                pasteboard.clearContents();
                pasteboard.setString_forType(&NSString::from_str(&text), unsafe { NSPasteboardTypeString });
            },
            AppEvent::NewTab => self.new_tab(true),
            AppEvent::InputClosed => NSApplication::sharedApplication(self.mtm()).terminate(None),
            AppEvent::ColorScheme(_) | AppEvent::Input(_) => {},
        }
    }

    fn build_menu(&self, app: &NSApplication) {
        let mtm = self.mtm();
        let target: &AnyObject = self;
        let item = |title: &str, action: Option<Sel>, key: &str, mine: bool| {
            let item = unsafe { NSMenuItem::initWithTitle_action_keyEquivalent(NSMenuItem::alloc(mtm), &NSString::from_str(title), action, &NSString::from_str(key)) };
            if mine {
                unsafe { item.setTarget(Some(target)) };
            }
            item
        };
        let submenu = |title: &str, items: Vec<Retained<NSMenuItem>>| {
            let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str(title));
            for entry in &items {
                menu.addItem(entry);
            }
            let holder = item(title, None, "", false);
            holder.setSubmenu(Some(&menu));
            (holder, menu)
        };

        let (app_item, _) = submenu("Claude Tabs", vec![item("Hide Claude Tabs", Some(sel!(hide:)), "h", false), item("Quit Claude Tabs", Some(sel!(terminate:)), "q", false)]);
        let (file_item, _) = submenu(
            "File",
            vec![
                item("New Tab", Some(sel!(newTab:)), "t", true),
                item("Reopen Closed Tab", Some(sel!(reopenTab:)), "T", true),
                item("Close Tab", Some(sel!(performClose:)), "w", false),
            ],
        );
        let (edit_item, _) = submenu("Edit", vec![item("Copy", Some(sel!(copy:)), "c", false), item("Paste", Some(sel!(paste:)), "v", false)]);
        let mut window_items = vec![
            item("Minimize", Some(sel!(performMiniaturize:)), "m", false),
            item("Show Previous Tab", Some(sel!(selectPreviousTab:)), "{", false),
            item("Show Next Tab", Some(sel!(selectNextTab:)), "}", false),
            NSMenuItem::separatorItem(mtm),
        ];
        for number in 1..=9 {
            let entry = item(&format!("Select Tab {number}"), Some(sel!(selectTabNumber:)), &number.to_string(), true);
            entry.setTag(number);
            window_items.push(entry);
        }
        let (window_item, window_menu) = submenu("Window", window_items);

        let main = NSMenu::new(mtm);
        for entry in [&app_item, &file_item, &edit_item, &window_item] {
            main.addItem(entry);
        }
        app.setMainMenu(Some(&main));
        app.setWindowsMenu(Some(&window_menu));
    }
}

fn is_dark(app: &NSApplication) -> bool {
    app.effectiveAppearance().name().to_string().contains("Dark")
}

fn main() {
    let mtm = MainThreadMarker::new().expect("runs on the main thread");
    claude_tabs::surface::add_user_paths();
    claude_tabs::surface::install_png_decoder();
    let (tx, rx) = mpsc::channel();
    platform::watch_hangup(tx.clone());
    std::thread::spawn(move || {
        for event in rx {
            on_main(move |app| app.handle(event));
        }
    });

    let app = NSApplication::sharedApplication(mtm);
    let delegate = Delegate::new(mtm, tx);
    APP.with(|cell| {
        let _ = cell.set(delegate.clone());
    });
    app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    app.run();
}

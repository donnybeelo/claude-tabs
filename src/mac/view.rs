use claude_tabs::surface::{snap_rect, Placement, Rect, RgbColor, Run, Surface, Underline};
use claude_tabs::tab::Tab;
use claude_tabs::AppEvent;
use libghostty_vt::key::{self, Key, Mods};
use libghostty_vt::mouse::Button;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{define_class, msg_send, AnyThread, DefinedClass, MainThreadOnly};
use objc2_app_kit::{
    NSAttributedStringNSStringDrawing, NSBezierPath, NSBitmapFormat, NSBitmapImageRep, NSColor, NSCompositingOperation, NSCursor,
    NSDeviceRGBColorSpace, NSEvent, NSEventModifierFlags, NSFont, NSFontAttributeName, NSFontManager, NSFontTraitMask, NSFontWeightBold,
    NSFontWeightRegular, NSForegroundColorAttributeName, NSGraphicsContext, NSImage, NSPasteboard, NSPasteboardTypeString, NSRectFill,
    NSStrikethroughStyleAttributeName, NSUnderlineStyleAttributeName, NSView,
};
use objc2_foundation::{MainThreadMarker, NSAttributedString, NSDictionary, NSNumber, NSPoint, NSRect, NSSize, NSString};
use std::cell::{RefCell, RefMut};
use std::collections::HashMap;
use std::sync::mpsc::Sender;

const FONT_SIZE: f64 = 13.0;

pub struct Ivars {
    surface: RefCell<Surface>,
    fonts: [Retained<NSFont>; 4],
    images: RefCell<HashMap<u32, (u64, Retained<NSImage>)>>,
}

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Ivars]
    pub struct TermView;

    impl TermView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            self.draw();
        }

        #[unsafe(method(setFrameSize:))]
        fn set_frame_size(&self, size: NSSize) {
            let _: () = unsafe { msg_send![super(self), setFrameSize: size] };
            self.layout_grid();
        }

        #[unsafe(method(viewDidChangeBackingProperties))]
        fn backing_changed(&self) {
            self.layout_grid();
            self.ivars().images.borrow_mut().clear();
        }

        #[unsafe(method(resetCursorRects))]
        fn reset_cursor_rects(&self) {
            self.addCursorRect_cursor(self.bounds(), &NSCursor::IBeamCursor());
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            self.key(event, key::Action::Press);
        }

        #[unsafe(method(keyUp:))]
        fn key_up(&self, event: &NSEvent) {
            self.key(event, key::Action::Release);
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            self.press(event);
        }

        #[unsafe(method(rightMouseDown:))]
        fn right_mouse_down(&self, event: &NSEvent) {
            self.press(event);
        }

        #[unsafe(method(otherMouseDown:))]
        fn other_mouse_down(&self, event: &NSEvent) {
            self.press(event);
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, event: &NSEvent) {
            self.release(event);
        }

        #[unsafe(method(rightMouseUp:))]
        fn right_mouse_up(&self, event: &NSEvent) {
            self.release(event);
        }

        #[unsafe(method(otherMouseUp:))]
        fn other_mouse_up(&self, event: &NSEvent) {
            self.release(event);
        }

        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, event: &NSEvent) {
            self.motion(event);
        }

        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, event: &NSEvent) {
            self.motion(event);
        }

        #[unsafe(method(rightMouseDragged:))]
        fn right_mouse_dragged(&self, event: &NSEvent) {
            self.motion(event);
        }

        #[unsafe(method(otherMouseDragged:))]
        fn other_mouse_dragged(&self, event: &NSEvent) {
            self.motion(event);
        }

        #[unsafe(method(scrollWheel:))]
        fn scroll_wheel(&self, event: &NSEvent) {
            let (_, ch) = self.surface().cell;
            let dy = event.scrollingDeltaY();
            let lines = if event.hasPreciseScrollingDeltas() { -dy / ch } else { -dy };
            self.surface().scroll(lines, mods(event.modifierFlags()));
            self.setNeedsDisplay(true);
        }

        #[unsafe(method(copy:))]
        fn copy_selection(&self, _sender: Option<&AnyObject>) {
            let text = self.surface().selection_text();
            if let Some(text) = text {
                let pasteboard = NSPasteboard::generalPasteboard();
                pasteboard.clearContents();
                pasteboard.setString_forType(&NSString::from_str(&text), unsafe { NSPasteboardTypeString });
            }
        }

        #[unsafe(method(paste:))]
        fn paste(&self, _sender: Option<&AnyObject>) {
            let text = NSPasteboard::generalPasteboard().stringForType(unsafe { NSPasteboardTypeString });
            if let Some(text) = text {
                self.surface().paste(&text.to_string());
            }
        }
    }
);

fn mods(flags: NSEventModifierFlags) -> Mods {
    let mut out = Mods::empty();
    for (from, to) in [
        (NSEventModifierFlags::Shift, Mods::SHIFT),
        (NSEventModifierFlags::Option, Mods::ALT),
        (NSEventModifierFlags::Control, Mods::CTRL),
        (NSEventModifierFlags::Command, Mods::SUPER),
    ] {
        if flags.contains(from) {
            out |= to;
        }
    }
    out
}

fn named_key(code: u16) -> Option<Key> {
    Some(match code {
        36 | 76 => Key::Enter,
        48 => Key::Tab,
        51 => Key::Backspace,
        53 => Key::Escape,
        117 => Key::Delete,
        114 => Key::Insert,
        115 => Key::Home,
        119 => Key::End,
        116 => Key::PageUp,
        121 => Key::PageDown,
        123 => Key::ArrowLeft,
        124 => Key::ArrowRight,
        125 => Key::ArrowDown,
        126 => Key::ArrowUp,
        122 => Key::F1,
        120 => Key::F2,
        99 => Key::F3,
        118 => Key::F4,
        96 => Key::F5,
        97 => Key::F6,
        98 => Key::F7,
        100 => Key::F8,
        101 => Key::F9,
        109 => Key::F10,
        103 => Key::F11,
        111 => Key::F12,
        _ => return None,
    })
}

fn mouse_button(event: &NSEvent) -> Option<Button> {
    match event.buttonNumber() {
        0 => Some(Button::Left),
        1 => Some(Button::Right),
        2 => Some(Button::Middle),
        3 => Some(Button::Eight),
        4 => Some(Button::Nine),
        _ => None,
    }
}

fn color(c: RgbColor, alpha: f64) -> Retained<NSColor> {
    NSColor::colorWithSRGBRed_green_blue_alpha(c.r as f64 / 255.0, c.g as f64 / 255.0, c.b as f64 / 255.0, alpha)
}

fn ns_rect(r: Rect) -> NSRect {
    NSRect::new(NSPoint::new(r.x, r.y), NSSize::new(r.w, r.h))
}

fn fill(r: Rect, c: RgbColor) {
    color(c, 1.0).set();
    NSRectFill(ns_rect(r));
}

fn attributed(text: &str, attrs: &NSDictionary<NSString, AnyObject>) -> Retained<NSAttributedString> {
    unsafe { NSAttributedString::initWithString_attributes(NSAttributedString::alloc(), &NSString::from_str(text), Some(attrs)) }
}

impl TermView {
    pub fn new(mtm: MainThreadMarker, tab: Tab) -> Retained<Self> {
        let regular = unsafe { NSFont::monospacedSystemFontOfSize_weight(FONT_SIZE, NSFontWeightRegular) };
        let bold = unsafe { NSFont::monospacedSystemFontOfSize_weight(FONT_SIZE, NSFontWeightBold) };
        let manager = NSFontManager::sharedFontManager(mtm);
        let italic = manager.convertFont_toHaveTrait(&regular, NSFontTraitMask::ItalicFontMask);
        let bold_italic = manager.convertFont_toHaveTrait(&bold, NSFontTraitMask::ItalicFontMask);
        let attrs = NSDictionary::<NSString, AnyObject>::from_slices(&[unsafe { NSFontAttributeName }], &[&*regular as &AnyObject]);
        let size = attributed("M", &attrs).size();
        let ivars = Ivars {
            surface: RefCell::new(Surface::new(tab, (size.width, size.height.ceil()))),
            fonts: [regular, bold, italic, bold_italic],
            images: RefCell::new(HashMap::new()),
        };
        let this = Self::alloc(mtm).set_ivars(ivars);
        unsafe { msg_send![super(this), init] }
    }

    pub fn surface(&self) -> RefMut<'_, Surface> {
        self.ivars().surface.borrow_mut()
    }

    fn layout_grid(&self) {
        let scale = self.window().map_or(2.0, |window| window.backingScaleFactor());
        let size = self.bounds().size;
        let mut surface = self.surface();
        surface.scale = scale;
        surface.resize(size.width, size.height);
    }

    pub fn start(&self, tx: &Sender<AppEvent>, light: bool) {
        self.layout_grid();
        let mut surface = self.surface();
        let size = surface.grid();
        surface.start(size, tx, light);
    }

    pub fn feed(&self, bytes: &[u8]) {
        self.surface().feed(bytes);
        self.setNeedsDisplay(true);
    }

    pub fn focus(&self, focused: bool) {
        self.surface().focus(focused);
        self.setNeedsDisplay(true);
    }

    fn key(&self, event: &NSEvent, action: key::Action) {
        let typed = event.characters().map(|s| s.to_string());
        let base = event.charactersByApplyingModifiers(NSEventModifierFlags::empty()).and_then(|s| s.to_string().chars().next());
        let handled = self.surface().key(action, named_key(event.keyCode()), base, typed, mods(event.modifierFlags()));
        if handled {
            self.setNeedsDisplay(true);
        }
    }

    fn location(&self, event: &NSEvent) -> (f64, f64) {
        let point = self.convertPoint_fromView(event.locationInWindow(), None);
        (point.x, point.y)
    }

    fn press(&self, event: &NSEvent) {
        if let Some(window) = self.window() {
            window.makeFirstResponder(Some(self));
        }
        let (x, y) = self.location(event);
        self.surface().press(mouse_button(event), x, y, mods(event.modifierFlags()));
        self.setNeedsDisplay(true);
    }

    fn release(&self, event: &NSEvent) {
        let (x, y) = self.location(event);
        self.surface().release(mouse_button(event), x, y, mods(event.modifierFlags()));
        self.setNeedsDisplay(true);
    }

    fn motion(&self, event: &NSEvent) {
        let (x, y) = self.location(event);
        self.surface().motion(x, y, mods(event.modifierFlags()));
        self.setNeedsDisplay(true);
    }

    fn image(&self, placement: &Placement) -> Option<Retained<NSImage>> {
        if let Some((generation, image)) = self.ivars().images.borrow().get(&placement.id) {
            if *generation == placement.generation {
                return Some(image.clone());
            }
        }
        let bitmap = self.surface().image(placement.id)?;
        let (w, h) = (bitmap.width as isize, bitmap.height as isize);
        let rep = unsafe {
            NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bitmapFormat_bytesPerRow_bitsPerPixel(
                NSBitmapImageRep::alloc(),
                std::ptr::null_mut(),
                w,
                h,
                8,
                4,
                true,
                false,
                NSDeviceRGBColorSpace,
                NSBitmapFormat::AlphaNonpremultiplied,
                w * 4,
                32,
            )
        }?;
        let data = rep.bitmapData();
        if data.is_null() {
            return None;
        }
        unsafe { std::ptr::copy_nonoverlapping(bitmap.rgba.as_ptr(), data, bitmap.rgba.len()) };
        let image = NSImage::initWithSize(NSImage::alloc(), NSSize::new(w as f64, h as f64));
        image.addRepresentation(&rep);
        self.ivars().images.borrow_mut().insert(placement.id, (placement.generation, image.clone()));
        Some(image)
    }

    fn draw_images(&self, placements: &[Placement]) {
        let (scale, cell) = {
            let surface = self.ivars().surface.borrow();
            (surface.scale, surface.cell)
        };
        for placement in placements {
            let Some(image) = self.image(placement) else { continue };
            NSGraphicsContext::saveGraphicsState_class();
            NSBezierPath::clipRect(ns_rect(snap_rect(placement.clip, scale, (0.0, 0.0), cell)));
            unsafe {
                image.drawInRect_fromRect_operation_fraction_respectFlipped_hints(
                    ns_rect(placement.dest),
                    NSRect::ZERO,
                    NSCompositingOperation::SourceOver,
                    1.0,
                    true,
                    None,
                )
            };
            NSGraphicsContext::restoreGraphicsState_class();
        }
    }

    fn draw_run(&self, run: &Run) {
        let font = &self.ivars().fonts[run.bold as usize + 2 * run.italic as usize];
        let fg = color(run.fg, if run.faint { 0.5 } else { 1.0 });
        let underline = NSNumber::new_isize(match run.underline {
            Underline::None => 0,
            Underline::Double => 0x9,
            _ => 0x1,
        });
        let strike = NSNumber::new_isize(run.strike as isize);
        let keys = unsafe { [NSFontAttributeName, NSForegroundColorAttributeName, NSUnderlineStyleAttributeName, NSStrikethroughStyleAttributeName] };
        let values: [&AnyObject; 4] = [font, &fg, &underline, &strike];
        let attrs = NSDictionary::<NSString, AnyObject>::from_slices(&keys, &values);
        attributed(&run.text, &attrs).drawAtPoint(NSPoint::new(run.x, run.y));
    }

    fn draw(&self) {
        let focused = self.window().is_some_and(|window| window.isKeyWindow());
        let frame = self.surface().frame(focused);
        let Some(frame) = frame else { return };
        let size = self.bounds().size;
        fill(Rect { x: 0.0, y: 0.0, w: size.width, h: size.height }, frame.background);
        self.draw_images(&frame.below_bg);
        for (r, c) in &frame.fills {
            fill(*r, *c);
        }
        self.draw_images(&frame.below_text);
        for run in &frame.runs {
            self.draw_run(run);
        }
        for (r, c) in &frame.glyphs {
            fill(*r, *c);
        }
        if let Some(cursor) = &frame.cursor {
            for r in &cursor.rects {
                fill(*r, cursor.color);
            }
            if let Some(run) = &cursor.text {
                self.draw_run(run);
            }
        }
        self.draw_images(&frame.above_text);
        let used: Vec<u32> = [&frame.below_bg, &frame.below_text, &frame.above_text].iter().flat_map(|p| p.iter().map(|p| p.id)).collect();
        self.ivars().images.borrow_mut().retain(|id, _| used.contains(id));
    }
}

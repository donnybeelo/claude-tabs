use claude_tabs::fx::CellFx;
use objc2::rc::Retained;
use objc2::{define_class, msg_send, ClassType, DefinedClass, MainThreadOnly};
use objc2_app_kit::{NSAutoresizingMaskOptions, NSBezierPath, NSColor, NSCompositingOperation, NSRectFillUsingOperation, NSView, NSWindow, NSWindowOrderingMode};
use objc2_foundation::{MainThreadMarker, NSObjectProtocol, NSPoint, NSProcessInfo, NSRect, NSSize};
use std::cell::RefCell;

const CELL: f64 = 8.0;
const STEP: f64 = 2.0;

pub struct Ivars {
    cells: RefCell<Vec<(f64, f64)>>,
}

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Ivars]
    pub struct TabFx;

    impl TabFx {
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            self.draw();
        }

        #[unsafe(method(hitTest:))]
        fn hit_test(&self, _point: NSPoint) -> *mut NSView {
            std::ptr::null_mut()
        }
    }
);

impl TabFx {
    fn new(mtm: MainThreadMarker, frame: NSRect) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Ivars { cells: RefCell::new(Vec::new()) });
        unsafe { msg_send![super(this), initWithFrame: frame] }
    }

    fn draw(&self) {
        let cells = self.ivars().cells.borrow();
        if cells.is_empty() {
            return;
        }
        let bounds = self.bounds();
        let (width, height) = (bounds.size.width, bounds.size.height);
        let radius = if NSProcessInfo::processInfo().operatingSystemVersion().majorVersion >= 26 { height / 2.0 } else { 0.0 };
        NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(bounds, radius, radius).addClip();
        let accent = NSColor::colorWithSRGBRed_green_blue_alpha(0xd9 as f64 / 255.0, 0x77 as f64 / 255.0, 0x57 as f64 / 255.0, 1.0);
        let sweep = NSColor::labelColor();
        let cell = width / cells.len() as f64;
        let mut x = 0.0;
        while x < width {
            let at = x / cell;
            let i = (at.floor() as usize).min(cells.len() - 1);
            let j = (i + 1).min(cells.len() - 1);
            let t = at - i as f64;
            let (s, a) = (cells[i].0 + (cells[j].0 - cells[i].0) * t, cells[i].1 + (cells[j].1 - cells[i].1) * t);
            let slice = NSRect::new(NSPoint::new(x, 0.0), NSSize::new(STEP, height));
            for (color, alpha) in [(&accent, a), (&sweep, s)] {
                if alpha > 0.001 {
                    color.colorWithAlphaComponent(alpha).set();
                    NSRectFillUsingOperation(slice, NSCompositingOperation::SourceOver);
                }
            }
            x += STEP;
        }
    }
}

fn class_name(view: &NSView) -> String {
    view.class().name().to_string_lossy().into_owned()
}

pub fn tab_buttons(window: &NSWindow) -> Vec<Retained<NSView>> {
    let Some(root) = window.contentView().and_then(|view| unsafe { view.superview() }) else { return Vec::new() };
    let mut stack = vec![root];
    let mut buttons = Vec::new();
    while let Some(view) = stack.pop() {
        if class_name(&view).contains("TabButton") {
            buttons.push(view);
            continue;
        }
        stack.extend(view.subviews().to_vec());
    }
    buttons.sort_by(|a, b| a.convertPoint_toView(NSPoint::ZERO, None).x.total_cmp(&b.convertPoint_toView(NSPoint::ZERO, None).x));
    buttons
}

pub fn cell_count(button: &NSView) -> usize {
    (button.bounds().size.width / CELL).max(1.0) as usize
}

pub fn paint(mtm: MainThreadMarker, button: &NSView, cells: &[CellFx]) {
    let existing = button.subviews().to_vec().into_iter().find(|view| view.isKindOfClass(TabFx::class()));
    let overlay = match existing {
        Some(view) => view.downcast::<TabFx>().ok(),
        None => {
            let overlay = TabFx::new(mtm, button.bounds());
            overlay.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable);
            button.addSubview_positioned_relativeTo(&overlay, NSWindowOrderingMode::Below, None);
            Some(overlay)
        },
    };
    if let Some(overlay) = overlay {
        *overlay.ivars().cells.borrow_mut() = cells.iter().map(|c| (c.sweep as f64, c.accent as f64)).collect();
        overlay.setNeedsDisplay(true);
    }
}

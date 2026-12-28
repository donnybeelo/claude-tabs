use crate::keys;
use crate::tab::{Running, Size, Tab};
use crate::AppEvent;
use libghostty_vt::fmt::Format;
use libghostty_vt::key::{self, Key, Mods};
use libghostty_vt::alloc::{Allocator, Bytes};
use libghostty_vt::kitty::graphics::{self, DecodePng, DecodedImage, ImageFormat, Layer, PlacementIterator};
use libghostty_vt::mouse::{self, Button, EncoderSize, Position};
use libghostty_vt::render::CursorVisualStyle;
use libghostty_vt::selection::gesture::{DragEvent, Geometry, Gesture, PressEvent, ReleaseEvent};
use libghostty_vt::selection::FormatOptions;
use libghostty_vt::terminal::{Mode, Point, PointCoordinate, ScrollViewport};
use libghostty_vt::Terminal;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

pub use libghostty_vt::style::{RgbColor, Underline};

pub const PAD: f64 = 6.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

#[derive(Clone, Debug)]
pub struct Run {
    pub col: usize,
    pub row: usize,
    pub x: f64,
    pub y: f64,
    pub text: String,
    pub fg: RgbColor,
    pub bold: bool,
    pub italic: bool,
    pub faint: bool,
    pub underline: Underline,
    pub strike: bool,
}

pub struct Placement {
    pub id: u32,
    pub generation: u64,
    pub clip: Rect,
    pub dest: Rect,
}

pub struct Cursor {
    pub color: RgbColor,
    pub rects: Vec<Rect>,
    pub text: Option<Run>,
}

pub struct Frame {
    pub background: RgbColor,
    pub fills: Vec<(Rect, RgbColor)>,
    pub runs: Vec<Run>,
    pub glyphs: Vec<(Rect, RgbColor)>,
    pub cursor: Option<Cursor>,
    pub below_bg: Vec<Placement>,
    pub below_text: Vec<Placement>,
    pub above_text: Vec<Placement>,
}

pub struct Bitmap {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

struct Selecting {
    gesture: Gesture<'static>,
    press: PressEvent<'static>,
    drag: DragEvent<'static>,
    release: ReleaseEvent<'static>,
    start: Instant,
}

pub struct Surface {
    pub tab: Tab,
    pub cell: (f64, f64),
    pub scale: f64,
    pub origin: (f64, f64),
    pub pointer: (f64, f64),
    view: (f64, f64),
    selecting: Option<Selecting>,
    dragging: bool,
    pressed: Option<Button>,
    scroll: f64,
}

impl Surface {
    pub fn new(tab: Tab, cell: (f64, f64)) -> Self {
        Self { tab, cell, scale: 1.0, origin: (0.0, 0.0), pointer: (0.0, 0.0), view: (0.0, 0.0), selecting: None, dragging: false, pressed: None, scroll: 0.0 }
    }

    pub fn resize(&mut self, width: f64, height: f64) {
        self.view = (width, height);
        let size = self.grid();
        self.tab.resize(size);
    }

    pub fn grid(&self) -> Size {
        let (cw, ch) = self.cell;
        let (width, height) = if self.view.0 > 0.0 { self.view } else { (80.0 * cw + 2.0 * PAD, 24.0 * ch + 2.0 * PAD) };
        Size {
            cols: ((width - 2.0 * PAD) / cw).floor().max(2.0) as u16,
            rows: ((height - 2.0 * PAD) / ch).floor().max(1.0) as u16,
            cell_width: (cw * self.scale).round() as u32,
            cell_height: (ch * self.scale).round() as u32,
        }
    }

    pub fn start(&mut self, size: Size, tx: &Sender<AppEvent>, light: bool) {
        let (term, terminfo) = terminal_type();
        let mut env = vec![("TERM", term.as_ref()), ("CLAUDE_CODE_FORCE_TERMINAL_IMAGES", "1".as_ref())];
        if let Some(dir) = &terminfo {
            env.push(("TERMINFO", dir.as_os_str()));
        }
        if self.tab.running.is_some() || self.tab.start(size, tx, light, &env).is_err() {
            return;
        }
        if let Some(running) = &mut self.tab.running {
            let _ = running
                .term
                .set_kitty_image_storage_limit(256 << 20)
                .and_then(|t| t.set_kitty_image_from_file_allowed(true))
                .and_then(|t| t.set_kitty_image_from_temp_file_allowed(true))
                .and_then(|t| t.set_kitty_image_from_shared_mem_allowed(true));
        }
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        if let Some(running) = &mut self.tab.running {
            running.term.vt_write(bytes);
        }
    }

    fn running(&mut self) -> Option<&mut Running> {
        self.tab.running.as_mut()
    }

    pub fn selection_text(&mut self) -> Option<String> {
        let running = self.running()?;
        let options = FormatOptions::new().with_emit_format(Format::Plain).with_unwrap(true).with_trim(true);
        let bytes = running.term.format_selection_alloc(None, options).ok().flatten()?;
        Some(String::from_utf8_lossy(&bytes).into_owned()).filter(|t| !t.is_empty())
    }

    pub fn paste(&mut self, text: &str) {
        if let Some(bytes) = self.running().map(|running| keys::encode_paste(&running.term, text)) {
            self.tab.write(bytes);
        }
    }

    pub fn key(&mut self, action: key::Action, named: Option<Key>, base: Option<char>, typed: Option<String>, mods: Mods) -> bool {
        let base = base.map(|c| c.to_ascii_lowercase());
        let key = named.unwrap_or_else(|| base.map_or(Key::Unidentified, keys::char_key));
        let typing = action != key::Action::Release && !mods.intersects(Mods::CTRL | Mods::SUPER);
        let text = typed.filter(|t| typing && !t.is_empty() && !t.chars().any(char::is_control));
        if key == Key::Unidentified && text.is_none() {
            return false;
        }
        let unshifted = match key {
            Key::Enter => '\r',
            Key::Tab => '\t',
            Key::Backspace => '\x7f',
            Key::Escape => '\x1b',
            _ => base.unwrap_or('\0'),
        };
        let Some(running) = self.running() else { return false };
        let Some(bytes) = keys::encode(&running.term, action, key, mods, text, unshifted) else {
            return action != key::Action::Release && key != Key::Unidentified;
        };
        if action != key::Action::Release {
            let _ = running.term.set_selection(None);
            running.term.scroll_viewport(ScrollViewport::Bottom);
        }
        self.tab.write(bytes);
        true
    }

    pub fn focus(&mut self, focused: bool) {
        let report = self.running().is_some_and(|running| running.term.mode(Mode::FOCUS_EVENT).unwrap_or(false));
        if report {
            self.tab.write(if focused { b"\x1b[I".to_vec() } else { b"\x1b[O".to_vec() });
        }
    }

    pub fn tracking(&mut self) -> bool {
        self.running().is_some_and(|running| running.term.is_mouse_tracking().unwrap_or(false))
    }

    fn send_mouse(&mut self, action: mouse::Action, button: Option<Button>, x: f64, y: f64, mods: Mods) {
        let (cw, ch) = self.cell;
        let any_pressed = self.pressed.is_some();
        let Some(running) = self.running() else { return };
        let (Ok(cols), Ok(rows)) = (running.term.cols(), running.term.rows()) else { return };
        let size = EncoderSize {
            screen_width: cols as u32,
            screen_height: rows as u32,
            cell_width: 1,
            cell_height: 1,
            padding_top: 0,
            padding_bottom: 0,
            padding_right: 0,
            padding_left: 0,
        };
        let position = Position { x: ((x - PAD) / cw).max(0.0) as f32, y: ((y - PAD) / ch).max(0.0) as f32 };
        if let Some(bytes) = keys::encode_mouse_at(&running.term, action, button, mods, position, size, any_pressed) {
            self.tab.write(bytes);
        }
    }

    fn point(cell: (f64, f64), term: &Terminal, x: f64, y: f64) -> Point {
        let cols = term.cols().unwrap_or(1).max(1);
        let rows = term.rows().unwrap_or(1).max(1);
        let col = ((x - PAD) / cell.0).clamp(0.0, (cols - 1) as f64) as u16;
        let row = ((y - PAD) / cell.1).clamp(0.0, (rows - 1) as f64) as u32;
        Point::Viewport(PointCoordinate { x: col, y: row })
    }


    pub fn press(&mut self, button: Option<Button>, x: f64, y: f64, mods: Mods) -> bool {
        let tracking = self.tracking();
        if button == Some(Button::Left) && (!tracking || mods.contains(Mods::SHIFT)) {
            if self.selecting.is_none() {
                self.selecting = new_selecting();
            }
            let Self { tab, selecting, cell, .. } = self;
            if let (Some(running), Some(Selecting { gesture, press, start, .. })) = (tab.running.as_mut(), selecting.as_mut()) {
                let point = Self::point(*cell, &running.term, x, y);
                if let Ok(grid_ref) = running.term.grid_ref(point) {
                    let _ = press.set_repeat_distance(cell.0).and_then(|p| p.set_time(start.elapsed())).and_then(|p| p.set_position(x, y));
                    if let Ok(selection) = press.apply(gesture, &running.term, grid_ref) {
                        let _ = running.term.set_selection(selection.as_ref());
                    }
                }
            }
            self.dragging = true;
            return false;
        }
        if button == Some(Button::Middle) && !tracking {
            return true;
        }
        if tracking {
            self.pressed = button;
            self.send_mouse(mouse::Action::Press, button, x, y, mods);
        }
        false
    }

    pub fn release(&mut self, button: Option<Button>, x: f64, y: f64, mods: Mods) -> Option<String> {
        if std::mem::take(&mut self.dragging) {
            let Self { tab, selecting, cell, .. } = self;
            if let (Some(running), Some(Selecting { gesture, release, .. })) = (tab.running.as_mut(), selecting.as_mut()) {
                let point = Self::point(*cell, &running.term, x, y);
                let _ = release.apply(gesture, &running.term, running.term.grid_ref(point).ok());
            }
            return self.selection_text();
        }
        if self.pressed.take().is_some() {
            self.send_mouse(mouse::Action::Release, button, x, y, mods);
        }
        None
    }

    pub fn motion(&mut self, x: f64, y: f64, mods: Mods) {
        self.pointer = (x, y);
        if self.dragging {
            let Self { tab, selecting, cell, view, .. } = self;
            if let (Some(running), Some(Selecting { gesture, drag, .. })) = (tab.running.as_mut(), selecting.as_mut()) {
                let point = Self::point(*cell, &running.term, x, y);
                if let Ok(grid_ref) = running.term.grid_ref(point) {
                    let geometry = Geometry {
                        columns: running.term.cols().unwrap_or(1).into(),
                        cell_width: cell.0 as u32,
                        padding_left: PAD as u32,
                        screen_height: view.1 as u32,
                    };
                    let _ = drag.set_position(x, y);
                    if let Ok(selection) = drag.apply(gesture, &running.term, grid_ref, geometry) {
                        let _ = running.term.set_selection(selection.as_ref());
                    }
                }
            }
            return;
        }
        if self.tracking() {
            self.send_mouse(mouse::Action::Motion, self.pressed, x, y, mods);
        }
    }

    pub fn scroll(&mut self, lines: f64, mods: Mods) {
        let total = self.scroll + lines;
        let steps = total.trunc();
        self.scroll = total - steps;
        if steps == 0.0 {
            return;
        }
        if self.tracking() {
            let (x, y) = self.pointer;
            let button = if steps < 0.0 { Button::Four } else { Button::Five };
            for _ in 0..steps.abs() as usize {
                self.send_mouse(mouse::Action::Press, Some(button), x, y, mods);
            }
            return;
        }
        if let Some(running) = self.running() {
            running.term.scroll_viewport(ScrollViewport::Delta(steps as isize));
        }
    }

    pub fn image(&mut self, id: u32) -> Option<Bitmap> {
        let running = self.running()?;
        let graphics = running.term.kitty_graphics().ok()?;
        let image = graphics.image(id)?;
        let (width, height) = (image.width().ok()?, image.height().ok()?);
        let data = image.data().ok()?;
        let pixels = width as usize * height as usize;
        let rgba: Vec<u8> = match image.format().ok()? {
            ImageFormat::Rgba => data.get(..pixels * 4)?.to_vec(),
            ImageFormat::Rgb => data.get(..pixels * 3)?.chunks_exact(3).flat_map(|p| [p[0], p[1], p[2], 255]).collect(),
            ImageFormat::GrayAlpha => data.get(..pixels * 2)?.chunks_exact(2).flat_map(|p| [p[0], p[0], p[0], p[1]]).collect(),
            ImageFormat::Gray => data.get(..pixels)?.iter().flat_map(|&g| [g, g, g, 255]).collect(),
            _ => return None,
        };
        Some(Bitmap { width, height, rgba })
    }

    fn placements(&self, term: &Terminal, layer: Layer) -> Vec<Placement> {
        let (cw, ch) = self.cell;
        let mut out = Vec::new();
        let Ok(graphics) = term.kitty_graphics() else { return out };
        let Ok(mut iterator) = PlacementIterator::new() else { return out };
        let Ok(mut placements) = iterator.update(&graphics) else { return out };
        if placements.set_layer(layer).is_err() {
            return out;
        }
        while let Some(placement) = placements.next() {
            let Ok(id) = placement.image_id() else { continue };
            let Some(image) = graphics.image(id) else { continue };
            let Ok(info) = placement.placement_render_info(&image, term) else { continue };
            let (Ok(generation), Ok(iw), Ok(ih)) = (image.generation(), image.width(), image.height()) else { continue };
            if !info.viewport_visible || info.pixel_width == 0 || info.pixel_height == 0 || info.source_width == 0 || info.source_height == 0 {
                continue;
            }
            let x = PAD + info.viewport_col as f64 * cw + placement.x_offset().unwrap_or(0) as f64 / self.scale;
            let y = PAD + info.viewport_row as f64 * ch + placement.y_offset().unwrap_or(0) as f64 / self.scale;
            let (w, h) = (info.pixel_width as f64 / self.scale, info.pixel_height as f64 / self.scale);
            let (sx, sy) = (w / info.source_width as f64, h / info.source_height as f64);
            out.push(Placement {
                id,
                generation,
                clip: Rect { x, y, w, h },
                dest: Rect { x: x - info.source_x as f64 * sx, y: y - info.source_y as f64 * sy, w: iw as f64 * sx, h: ih as f64 * sy },
            });
        }
        out
    }

    fn virtual_placements(&self, term: &Terminal, holders: &[Holder]) -> Vec<Placement> {
        let (cw, ch) = self.cell;
        let mut out = Vec::new();
        if holders.is_empty() {
            return out;
        }
        let Ok(graphics) = term.kitty_graphics() else { return out };
        let Ok(mut iterator) = PlacementIterator::new() else { return out };
        let Ok(mut placements) = iterator.update(&graphics) else { return out };
        let mut grids: Vec<(u32, u32, u32, u32)> = Vec::new();
        while let Some(placement) = placements.next() {
            if placement.is_virtual().unwrap_or(false) {
                if let (Ok(image), Ok(id)) = (placement.image_id(), placement.placement_id()) {
                    grids.push((image, id, placement.columns().unwrap_or(0), placement.rows().unwrap_or(0)));
                }
            }
        }
        for holder in holders {
            let id = holder.image | (holder.high.unwrap_or(0) << 24);
            let Some(&(_, _, cols, rows)) = grids.iter().find(|g| g.0 == id && (holder.placement == 0 || g.1 == holder.placement)) else { continue };
            let Some(image) = graphics.image(id) else { continue };
            let (Ok(generation), Ok(iw), Ok(ih)) = (image.generation(), image.width(), image.height()) else { continue };
            if iw == 0 || ih == 0 {
                continue;
            }
            let (iw, ih) = (iw as f64, ih as f64);
            let cols = if cols == 0 { (iw / (cw * self.scale)).ceil() } else { cols as f64 };
            let rows = if rows == 0 { (ih / (ch * self.scale)).ceil() } else { rows as f64 };
            let (bw, bh) = (cols * cw, rows * ch);
            let fit = (bw / iw).min(bh / ih);
            let (dw, dh) = (iw * fit, ih * fit);
            let bx = PAD + (holder.x as f64 - holder.col.unwrap_or(0) as f64) * cw;
            let by = PAD + (holder.y as f64 - holder.row.unwrap_or(0) as f64) * ch;
            out.push(Placement {
                id,
                generation,
                clip: Rect { x: PAD + holder.x as f64 * cw, y: PAD + holder.y as f64 * ch, w: holder.width as f64 * cw, h: ch },
                dest: Rect { x: bx + (bw - dw) / 2.0, y: by + (bh - dh) / 2.0, w: dw, h: dh },
            });
        }
        out
    }

    pub fn frame(&mut self, focused: bool) -> Option<Frame> {
        let (cw, ch) = self.cell;
        let running = self.tab.running.as_mut()?;
        let Running { term, render, rows, cells, .. } = running;
        let frame = render.update(term).ok()?;
        let colors = frame.colors().ok()?;
        let cursor_at = frame.cursor_viewport().ok().flatten().filter(|_| frame.cursor_visible().unwrap_or(false));
        let mut fills: Vec<(Rect, RgbColor)> = Vec::new();
        let mut runs: Vec<Run> = Vec::new();
        let mut glyphs: Vec<(Rect, RgbColor)> = Vec::new();
        let scale = self.scale;
        let (ox, oy) = self.origin;
        let light = ((ch / 16.0).round().max(1.0) * scale).round().max(1.0);
        let mut under_cursor: Option<Run> = None;
        let mut text = String::new();
        let mut holders: Vec<Holder> = Vec::new();
        if let Ok(mut row_it) = rows.update(&frame) {
            let mut y = 0;
            while let Some(row) = row_it.next() {
                let Ok(mut cell_it) = cells.update(row) else {
                    y += 1;
                    continue;
                };
                let mut x = 0;
                let mut run: Option<Holder> = None;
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
                        let rect = Rect { x: PAD + x as f64 * cw, y: PAD + y as f64 * ch, w: cw, h: ch };
                        match fills.last_mut() {
                            Some((last, color)) if *color == bg && last.y == rect.y && (last.x + last.w - rect.x).abs() < 0.01 => last.w += cw,
                            _ => fills.push((rect, bg)),
                        }
                    }
                    text.clear();
                    let visible = cell.graphemes_len().unwrap_or(0) > 0 && cell.graphemes_utf8(&mut text).is_ok() && !style.is_some_and(|s| s.invisible);
                    if visible && text.starts_with(PLACEHOLDER) {
                        let mut marks = text.chars().skip(1).map(diacritic_index);
                        let cell = Holder {
                            x,
                            y,
                            width: 1,
                            image: style.map_or(0, |s| color_id(s.fg_color)),
                            high: None,
                            placement: style.map_or(0, |s| color_id(s.underline_color)),
                            row: marks.next().flatten(),
                            col: marks.next().flatten(),
                        };
                        let high = marks.next().flatten().filter(|&h| h < 256);
                        let cell = Holder { high, ..cell };
                        match run.as_mut() {
                            Some(last) if last.continues(&cell) => last.width += 1,
                            _ => {
                                holders.extend(run.take());
                                run = Some(Holder { row: Some(cell.row.unwrap_or(0)), col: Some(cell.col.unwrap_or(0)), ..cell });
                            },
                        }
                        x += 1;
                        continue;
                    }
                    holders.extend(run.take());
                    let mut chars = text.chars();
                    let single = match (chars.next(), chars.next()) {
                        (Some(c), None) if visible => Some(c),
                        _ => None,
                    };
                    let edge = |v: f64, o: f64| ((v + o) * scale).round();
                    let (dx, dy) = (edge(PAD + x as f64 * cw, ox), edge(PAD + y as f64 * ch, oy));
                    let (dw, dh) = (edge(PAD + (x + 1) as f64 * cw, ox) - dx, edge(PAD + (y + 1) as f64 * ch, oy) - dy);
                    let logical = |[x0, y0, x1, y1]: [f64; 4]| Rect { x: (dx + x0) / scale - ox, y: (dy + y0) / scale - oy, w: (x1 - x0) / scale, h: (y1 - y0) / scale };
                    if let Some(pixels) = single.and_then(|c| curve_pixels(c, dw, dh, light)) {
                        let back = bg.unwrap_or(colors.background);
                        for (px, py, alpha) in pixels {
                            let rect = logical([px, py, px + 1.0, py + 1.0]);
                            let color = mix(fg, back, alpha);
                            match glyphs.last_mut() {
                                Some((last, c)) if *c == color && last.y == rect.y && (last.x + last.w - rect.x).abs() < 1e-6 => last.w += rect.w,
                                _ => glyphs.push((rect, color)),
                            }
                        }
                        x += 1;
                        continue;
                    }
                    if let Some((parts, alpha)) = single.and_then(|c| block_shape(c, dw, dh, light)) {
                        let color = mix(fg, bg.unwrap_or(colors.background), alpha);
                        for part in parts {
                            let rect = logical(part);
                            match glyphs.last_mut() {
                                Some((last, c)) if *c == color && last.y == rect.y && last.h == rect.h && rect.x >= last.x - 1e-6 && rect.x <= last.x + last.w + 1e-6 => {
                                    last.w = (rect.x + rect.w).max(last.x + last.w) - last.x
                                },
                                _ => glyphs.push((rect, color)),
                            }
                        }
                    } else if visible {
                        let run = Run {
                            col: x,
                            row: y,
                            x: PAD + x as f64 * cw,
                            y: PAD + y as f64 * ch,
                            text: text.clone(),
                            fg,
                            bold: style.is_some_and(|s| s.bold),
                            italic: style.is_some_and(|s| s.italic),
                            faint: style.is_some_and(|s| s.faint),
                            underline: style.map_or(Underline::None, |s| s.underline),
                            strike: style.is_some_and(|s| s.strikethrough),
                        };
                        if cursor_at.is_some_and(|c| c.x as usize == x && c.y as usize == y) {
                            under_cursor = Some(run.clone());
                        }
                        let simple = text.len() == 1 && text.is_ascii();
                        match runs.last_mut() {
                            Some(last)
                                if simple
                                    && last.row == y
                                    && last.col + last.text.len() == x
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
                holders.extend(run.take());
                y += 1;
            }
        }

        let cursor = cursor_at.map(|at| {
            let color = frame.cursor_color().ok().flatten().unwrap_or(colors.foreground);
            let (x, y) = (PAD + at.x as f64 * cw, PAD + at.y as f64 * ch);
            let style = frame.cursor_visual_style().unwrap_or(CursorVisualStyle::Block);
            let rect = |x, y, w, h| Rect { x, y, w, h };
            match style {
                CursorVisualStyle::Bar => Cursor { color, rects: vec![rect(x, y, 2.0, ch)], text: None },
                CursorVisualStyle::Underline => Cursor { color, rects: vec![rect(x, y + ch - 2.0, cw, 2.0)], text: None },
                _ if !focused || style == CursorVisualStyle::BlockHollow => Cursor {
                    color,
                    rects: vec![rect(x, y, cw, 1.0), rect(x, y + ch - 1.0, cw, 1.0), rect(x, y, 1.0, ch), rect(x + cw - 1.0, y, 1.0, ch)],
                    text: None,
                },
                _ => Cursor {
                    color,
                    rects: vec![rect(x, y, cw, ch)],
                    text: under_cursor.map(|run| Run { fg: colors.background, ..run }),
                },
            }
        });
        let background = colors.background;
        drop(frame);
        let term = &self.tab.running.as_ref()?.term;
        let mut below_text = self.placements(term, Layer::BelowText);
        below_text.extend(self.virtual_placements(term, &holders));
        Some(Frame {
            background,
            fills,
            runs,
            glyphs,
            cursor,
            below_bg: self.placements(term, Layer::BelowBg),
            below_text,
            above_text: self.placements(term, Layer::AboveText),
        })
    }
}

const PLACEHOLDER: char = '\u{10EEEE}';

struct Holder {
    x: usize,
    y: usize,
    width: usize,
    image: u32,
    high: Option<u32>,
    placement: u32,
    row: Option<u32>,
    col: Option<u32>,
}

impl Holder {
    fn continues(&self, next: &Holder) -> bool {
        self.image == next.image
            && self.placement == next.placement
            && next.row.is_none_or(|row| Some(row) == self.row)
            && next.col.is_none_or(|col| Some(col) == self.col.map(|c| c + self.width as u32))
            && next.high.is_none_or(|high| Some(high) == self.high)
    }
}

fn color_id(color: libghostty_vt::style::StyleColor) -> u32 {
    use libghostty_vt::style::StyleColor;
    match color {
        StyleColor::None => 0,
        StyleColor::Palette(index) => index.0 as u32,
        StyleColor::Rgb(c) => (c.r as u32) << 16 | (c.g as u32) << 8 | c.b as u32,
    }
}

fn diacritic_index(c: char) -> Option<u32> {
    DIACRITICS.binary_search(&c).ok().map(|i| i as u32)
}

fn terminal_type() -> (&'static str, Option<std::path::PathBuf>) {
    use std::path::{Path, PathBuf};
    let has = |dir: &Path| dir.join("x/xterm-ghostty").exists() || dir.join("78/xterm-ghostty").exists();
    let home = crate::store::home();
    let mut dirs: Vec<PathBuf> = std::env::var_os("TERMINFO").map(PathBuf::from).into_iter().collect();
    dirs.push(home.join(".terminfo"));
    if let Some(list) = std::env::var_os("TERMINFO_DIRS") {
        dirs.extend(std::env::split_paths(&list));
    }
    for dir in ["/etc/terminfo", "/lib/terminfo", "/usr/share/terminfo", "/usr/lib/terminfo", "/usr/local/share/terminfo", "/opt/homebrew/share/terminfo"] {
        dirs.push(dir.into());
    }
    if dirs.iter().any(|dir| has(dir)) {
        return ("xterm-ghostty", None);
    }
    let bundled = [PathBuf::from("/Applications/Ghostty.app/Contents/Resources/terminfo"), home.join("Applications/Ghostty.app/Contents/Resources/terminfo")];
    match bundled.into_iter().find(|dir| has(dir)) {
        Some(dir) => ("xterm-ghostty", Some(dir)),
        None => ("xterm-256color", None),
    }
}

const DIACRITICS: [char; 297] = [
    '\u{0305}', '\u{030d}', '\u{030e}', '\u{0310}', '\u{0312}', '\u{033d}', '\u{033e}', '\u{033f}', '\u{0346}', '\u{034a}', '\u{034b}', '\u{034c}',
    '\u{0350}', '\u{0351}', '\u{0352}', '\u{0357}', '\u{035b}', '\u{0363}', '\u{0364}', '\u{0365}', '\u{0366}', '\u{0367}', '\u{0368}', '\u{0369}',
    '\u{036a}', '\u{036b}', '\u{036c}', '\u{036d}', '\u{036e}', '\u{036f}', '\u{0483}', '\u{0484}', '\u{0485}', '\u{0486}', '\u{0487}', '\u{0592}',
    '\u{0593}', '\u{0594}', '\u{0595}', '\u{0597}', '\u{0598}', '\u{0599}', '\u{059c}', '\u{059d}', '\u{059e}', '\u{059f}', '\u{05a0}', '\u{05a1}',
    '\u{05a8}', '\u{05a9}', '\u{05ab}', '\u{05ac}', '\u{05af}', '\u{05c4}', '\u{0610}', '\u{0611}', '\u{0612}', '\u{0613}', '\u{0614}', '\u{0615}',
    '\u{0616}', '\u{0617}', '\u{0657}', '\u{0658}', '\u{0659}', '\u{065a}', '\u{065b}', '\u{065d}', '\u{065e}', '\u{06d6}', '\u{06d7}', '\u{06d8}',
    '\u{06d9}', '\u{06da}', '\u{06db}', '\u{06dc}', '\u{06df}', '\u{06e0}', '\u{06e1}', '\u{06e2}', '\u{06e4}', '\u{06e7}', '\u{06e8}', '\u{06eb}',
    '\u{06ec}', '\u{0730}', '\u{0732}', '\u{0733}', '\u{0735}', '\u{0736}', '\u{073a}', '\u{073d}', '\u{073f}', '\u{0740}', '\u{0741}', '\u{0743}',
    '\u{0745}', '\u{0747}', '\u{0749}', '\u{074a}', '\u{07eb}', '\u{07ec}', '\u{07ed}', '\u{07ee}', '\u{07ef}', '\u{07f0}', '\u{07f1}', '\u{07f3}',
    '\u{0816}', '\u{0817}', '\u{0818}', '\u{0819}', '\u{081b}', '\u{081c}', '\u{081d}', '\u{081e}', '\u{081f}', '\u{0820}', '\u{0821}', '\u{0822}',
    '\u{0823}', '\u{0825}', '\u{0826}', '\u{0827}', '\u{0829}', '\u{082a}', '\u{082b}', '\u{082c}', '\u{082d}', '\u{0951}', '\u{0953}', '\u{0954}',
    '\u{0f82}', '\u{0f83}', '\u{0f86}', '\u{0f87}', '\u{135d}', '\u{135e}', '\u{135f}', '\u{17dd}', '\u{193a}', '\u{1a17}', '\u{1a75}', '\u{1a76}',
    '\u{1a77}', '\u{1a78}', '\u{1a79}', '\u{1a7a}', '\u{1a7b}', '\u{1a7c}', '\u{1b6b}', '\u{1b6d}', '\u{1b6e}', '\u{1b6f}', '\u{1b70}', '\u{1b71}',
    '\u{1b72}', '\u{1b73}', '\u{1cd0}', '\u{1cd1}', '\u{1cd2}', '\u{1cda}', '\u{1cdb}', '\u{1ce0}', '\u{1dc0}', '\u{1dc1}', '\u{1dc3}', '\u{1dc4}',
    '\u{1dc5}', '\u{1dc6}', '\u{1dc7}', '\u{1dc8}', '\u{1dc9}', '\u{1dcb}', '\u{1dcc}', '\u{1dd1}', '\u{1dd2}', '\u{1dd3}', '\u{1dd4}', '\u{1dd5}',
    '\u{1dd6}', '\u{1dd7}', '\u{1dd8}', '\u{1dd9}', '\u{1dda}', '\u{1ddb}', '\u{1ddc}', '\u{1ddd}', '\u{1dde}', '\u{1ddf}', '\u{1de0}', '\u{1de1}',
    '\u{1de2}', '\u{1de3}', '\u{1de4}', '\u{1de5}', '\u{1de6}', '\u{1dfe}', '\u{20d0}', '\u{20d1}', '\u{20d4}', '\u{20d5}', '\u{20d6}', '\u{20d7}',
    '\u{20db}', '\u{20dc}', '\u{20e1}', '\u{20e7}', '\u{20e9}', '\u{20f0}', '\u{2cef}', '\u{2cf0}', '\u{2cf1}', '\u{2de0}', '\u{2de1}', '\u{2de2}',
    '\u{2de3}', '\u{2de4}', '\u{2de5}', '\u{2de6}', '\u{2de7}', '\u{2de8}', '\u{2de9}', '\u{2dea}', '\u{2deb}', '\u{2dec}', '\u{2ded}', '\u{2dee}',
    '\u{2def}', '\u{2df0}', '\u{2df1}', '\u{2df2}', '\u{2df3}', '\u{2df4}', '\u{2df5}', '\u{2df6}', '\u{2df7}', '\u{2df8}', '\u{2df9}', '\u{2dfa}',
    '\u{2dfb}', '\u{2dfc}', '\u{2dfd}', '\u{2dfe}', '\u{2dff}', '\u{a66f}', '\u{a67c}', '\u{a67d}', '\u{a6f0}', '\u{a6f1}', '\u{a8e0}', '\u{a8e1}',
    '\u{a8e2}', '\u{a8e3}', '\u{a8e4}', '\u{a8e5}', '\u{a8e6}', '\u{a8e7}', '\u{a8e8}', '\u{a8e9}', '\u{a8ea}', '\u{a8eb}', '\u{a8ec}', '\u{a8ed}',
    '\u{a8ee}', '\u{a8ef}', '\u{a8f0}', '\u{a8f1}', '\u{aab0}', '\u{aab2}', '\u{aab3}', '\u{aab7}', '\u{aab8}', '\u{aabe}', '\u{aabf}', '\u{aac1}',
    '\u{fe20}', '\u{fe21}', '\u{fe22}', '\u{fe23}', '\u{fe24}', '\u{fe25}', '\u{fe26}', '\u{10a0f}', '\u{10a38}', '\u{1d185}', '\u{1d186}', '\u{1d187}',
    '\u{1d188}', '\u{1d189}', '\u{1d1aa}', '\u{1d1ab}', '\u{1d1ac}', '\u{1d1ad}', '\u{1d242}', '\u{1d243}', '\u{1d244}',
];

pub fn snap_rect(r: Rect, scale: f64, origin: (f64, f64), cell: (f64, f64)) -> Rect {
    let axis = |start: f64, len: f64, origin: f64, cell: f64| {
        let begin = ((start + origin) * scale).round() / scale - origin;
        if len < cell * 0.3 {
            (begin, (len * scale).round().max(1.0) / scale)
        } else {
            (begin, ((start + len + origin) * scale).round() / scale - origin - begin)
        }
    };
    let (x, w) = axis(r.x, r.w, origin.0, cell.0);
    let (y, h) = axis(r.y, r.h, origin.1, cell.1);
    Rect { x, y, w, h }
}

fn mix(fg: RgbColor, bg: RgbColor, alpha: f64) -> RgbColor {
    let blend = |f: u8, b: u8| (b as f64 + (f as f64 - b as f64) * alpha).round() as u8;
    RgbColor { r: blend(fg.r, bg.r), g: blend(fg.g, bg.g), b: blend(fg.b, bg.b) }
}

const BOX_LINES: [(char, &str); 109] = [
    ('\u{2500}', "0101"), ('\u{2501}', "0202"), ('\u{2502}', "1010"), ('\u{2503}', "2020"), ('\u{250c}', "0110"), ('\u{250d}', "0210"),
    ('\u{250e}', "0120"), ('\u{250f}', "0220"), ('\u{2510}', "0011"), ('\u{2511}', "0012"), ('\u{2512}', "0021"), ('\u{2513}', "0022"),
    ('\u{2514}', "1100"), ('\u{2515}', "1200"), ('\u{2516}', "2100"), ('\u{2517}', "2200"), ('\u{2518}', "1001"), ('\u{2519}', "1002"),
    ('\u{251a}', "2001"), ('\u{251b}', "2002"), ('\u{251c}', "1110"), ('\u{251d}', "1210"), ('\u{251e}', "2110"), ('\u{251f}', "1120"),
    ('\u{2520}', "2120"), ('\u{2521}', "2210"), ('\u{2522}', "1220"), ('\u{2523}', "2220"), ('\u{2524}', "1011"), ('\u{2525}', "1012"),
    ('\u{2526}', "2011"), ('\u{2527}', "1021"), ('\u{2528}', "2021"), ('\u{2529}', "2012"), ('\u{252a}', "1022"), ('\u{252b}', "2022"),
    ('\u{252c}', "0111"), ('\u{252d}', "0112"), ('\u{252e}', "0211"), ('\u{252f}', "0212"), ('\u{2530}', "0121"), ('\u{2531}', "0122"),
    ('\u{2532}', "0221"), ('\u{2533}', "0222"), ('\u{2534}', "1101"), ('\u{2535}', "1102"), ('\u{2536}', "1201"), ('\u{2537}', "1202"),
    ('\u{2538}', "2101"), ('\u{2539}', "2102"), ('\u{253a}', "2201"), ('\u{253b}', "2202"), ('\u{253c}', "1111"), ('\u{253d}', "1112"),
    ('\u{253e}', "1211"), ('\u{253f}', "1212"), ('\u{2540}', "2111"), ('\u{2541}', "1121"), ('\u{2542}', "2121"), ('\u{2543}', "2112"),
    ('\u{2544}', "2211"), ('\u{2545}', "1122"), ('\u{2546}', "1221"), ('\u{2547}', "2212"), ('\u{2548}', "1222"), ('\u{2549}', "2122"),
    ('\u{254a}', "2221"), ('\u{254b}', "2222"), ('\u{2550}', "0303"), ('\u{2551}', "3030"), ('\u{2552}', "0310"), ('\u{2553}', "0130"),
    ('\u{2554}', "0330"), ('\u{2555}', "0013"), ('\u{2556}', "0031"), ('\u{2557}', "0033"), ('\u{2558}', "1300"), ('\u{2559}', "3100"),
    ('\u{255a}', "3300"), ('\u{255b}', "1003"), ('\u{255c}', "3001"), ('\u{255d}', "3003"), ('\u{255e}', "1310"), ('\u{255f}', "3130"),
    ('\u{2560}', "3330"), ('\u{2561}', "1013"), ('\u{2562}', "3031"), ('\u{2563}', "3033"), ('\u{2564}', "0313"), ('\u{2565}', "0131"),
    ('\u{2566}', "0333"), ('\u{2567}', "1303"), ('\u{2568}', "3101"), ('\u{2569}', "3303"), ('\u{256a}', "1313"), ('\u{256b}', "3131"),
    ('\u{256c}', "3333"), ('\u{2574}', "0001"), ('\u{2575}', "1000"), ('\u{2576}', "0100"), ('\u{2577}', "0010"), ('\u{2578}', "0002"),
    ('\u{2579}', "2000"), ('\u{257a}', "0200"), ('\u{257b}', "0020"), ('\u{257c}', "0201"), ('\u{257d}', "1020"), ('\u{257e}', "0102"),
    ('\u{257f}', "2010"),
];

fn box_arms(n: u32) -> Option<[u8; 4]> {
    let c = char::from_u32(n)?;
    let (_, arms) = BOX_LINES[BOX_LINES.binary_search_by_key(&c, |(c, _)| *c).ok()?];
    let arms = arms.as_bytes();
    Some([arms[0] - b'0', arms[1] - b'0', arms[2] - b'0', arms[3] - b'0'])
}

fn box_lines([up, right, down, left]: [u8; 4], w: f64, h: f64, light: f64) -> Vec<[f64; 4]> {
    let heavy = light * 2.0;
    let (h_light_top, h_heavy_top) = (((h - light) / 2.0).floor(), ((h - heavy) / 2.0).floor());
    let (h_light_bottom, h_heavy_bottom) = (h_light_top + light, h_heavy_top + heavy);
    let (h_double_top, h_double_bottom) = (h_light_top - light, h_light_bottom + light);
    let (v_light_left, v_heavy_left) = (((w - light) / 2.0).floor(), ((w - heavy) / 2.0).floor());
    let (v_light_right, v_heavy_right) = (v_light_left + light, v_heavy_left + heavy);
    let (v_double_left, v_double_right) = (v_light_left - light, v_light_right + light);
    let (heavy_across, double_across) = (left == 2 || right == 2, left == 3 || right == 3);
    let (heavy_upright, double_upright) = (up == 2 || down == 2, up == 3 || down == 3);
    let up_bottom = if heavy_across {
        h_heavy_bottom
    } else if left != right || down == up {
        if double_across { h_double_bottom } else { h_light_bottom }
    } else if left == 0 && right == 0 {
        h_light_bottom
    } else {
        h_light_top
    };
    let down_top = if heavy_across {
        h_heavy_top
    } else if left != right || up == down {
        if double_across { h_double_top } else { h_light_top }
    } else if left == 0 && right == 0 {
        h_light_top
    } else {
        h_light_bottom
    };
    let left_right = if heavy_upright {
        v_heavy_right
    } else if up != down || left == right {
        if double_upright { v_double_right } else { v_light_right }
    } else if up == 0 && down == 0 {
        v_light_right
    } else {
        v_light_left
    };
    let right_left = if heavy_upright {
        v_heavy_left
    } else if up != down || right == left {
        if double_upright { v_double_left } else { v_light_left }
    } else if up == 0 && down == 0 {
        v_light_left
    } else {
        v_light_right
    };
    let mut parts = Vec::new();
    match up {
        1 => parts.push([v_light_left, 0.0, v_light_right, up_bottom]),
        2 => parts.push([v_heavy_left, 0.0, v_heavy_right, up_bottom]),
        3 => {
            parts.push([v_double_left, 0.0, v_light_left, if left == 3 { h_light_top } else { up_bottom }]);
            parts.push([v_light_right, 0.0, v_double_right, if right == 3 { h_light_top } else { up_bottom }]);
        },
        _ => {},
    }
    match right {
        1 => parts.push([right_left, h_light_top, w, h_light_bottom]),
        2 => parts.push([right_left, h_heavy_top, w, h_heavy_bottom]),
        3 => {
            parts.push([if up == 3 { v_light_right } else { right_left }, h_double_top, w, h_light_top]);
            parts.push([if down == 3 { v_light_right } else { right_left }, h_light_bottom, w, h_double_bottom]);
        },
        _ => {},
    }
    match down {
        1 => parts.push([v_light_left, down_top, v_light_right, h]),
        2 => parts.push([v_heavy_left, down_top, v_heavy_right, h]),
        3 => {
            parts.push([v_double_left, if left == 3 { h_light_bottom } else { down_top }, v_light_left, h]);
            parts.push([v_light_right, if right == 3 { h_light_bottom } else { down_top }, v_double_right, h]);
        },
        _ => {},
    }
    match left {
        1 => parts.push([0.0, h_light_top, left_right, h_light_bottom]),
        2 => parts.push([0.0, h_heavy_top, left_right, h_heavy_bottom]),
        3 => {
            parts.push([0.0, h_double_top, if up == 3 { v_light_left } else { left_right }, h_light_top]);
            parts.push([0.0, h_light_bottom, if down == 3 { v_light_left } else { left_right }, h_double_bottom]);
        },
        _ => {},
    }
    parts
}

fn dashes(count: f64, across: bool, w: f64, h: f64, thick: f64, gap: f64, light: f64) -> Vec<[f64; 4]> {
    let length = if across { w } else { h };
    if length < count * 2.0 {
        return box_lines(if across { [0, 1, 0, 1] } else { [1, 0, 1, 0] }, w, h, light);
    }
    let gap = gap.min((length / (2.0 * count)).floor());
    let total = length - count * gap;
    let (dash, mut extra) = ((total / count).floor(), total % count);
    let middle = (((if across { h } else { w }) - thick) / 2.0).floor();
    let mut at = if across { (gap / 2.0).floor() } else { 0.0 };
    let mut parts = Vec::new();
    for _ in 0..count as usize {
        let mut end = at + dash;
        if extra > 0.0 {
            extra -= 1.0;
            end += 1.0;
        }
        parts.push(if across { [at, middle, end, middle + thick] } else { [middle, at, middle + thick, end] });
        at = end + gap;
    }
    parts
}

fn curve_pixels(c: char, w: f64, h: f64, light: f64) -> Option<Vec<(f64, f64, f64)>> {
    let (x, y) = (((w - light) / 2.0).floor() + light / 2.0, ((h - light) / 2.0).floor() + light / 2.0);
    let corner = |sx: f64, sy: f64| {
        let (edge_x, edge_y) = (if sx > 0.0 { w } else { 0.0 }, if sy > 0.0 { h } else { 0.0 });
        let r = (edge_x - x).abs().min((edge_y - y).abs());
        let (cx, cy) = (x + sx * r, y + sy * r);
        let arc = (0..=16).map(|i| {
            let a = i as f64 / 16.0 * std::f64::consts::FRAC_PI_2;
            (cx - sx * r * a.sin(), cy - sy * r * a.cos())
        });
        vec![std::iter::once((edge_x, y)).chain(arc).chain(std::iter::once((x, edge_y))).collect::<Vec<_>>()]
    };
    let (over_x, over_y) = ((w / h).min(1.0) * 0.5, (h / w).min(1.0) * 0.5);
    let rising = vec![(w + over_x, -over_y), (-over_x, h + over_y)];
    let falling = vec![(-over_x, -over_y), (w + over_x, h + over_y)];
    let lines = match c {
        '╭' => corner(1.0, 1.0),
        '╮' => corner(-1.0, 1.0),
        '╯' => corner(-1.0, -1.0),
        '╰' => corner(1.0, -1.0),
        '╱' => vec![rising],
        '╲' => vec![falling],
        '╳' => vec![rising, falling],
        _ => return None,
    };
    let distance = |(px, py): (f64, f64), (ax, ay): (f64, f64), (bx, by): (f64, f64)| {
        let (dx, dy) = (bx - ax, by - ay);
        let t = (((px - ax) * dx + (py - ay) * dy) / (dx * dx + dy * dy).max(1e-9)).clamp(0.0, 1.0);
        ((px - ax - t * dx).powi(2) + (py - ay - t * dy).powi(2)).sqrt()
    };
    let mut pixels = Vec::new();
    for py in 0..h as usize {
        for px in 0..w as usize {
            let centre = (px as f64 + 0.5, py as f64 + 0.5);
            let nearest = lines.iter().flat_map(|line| line.windows(2)).map(|pair| distance(centre, pair[0], pair[1])).fold(f64::MAX, f64::min);
            let alpha = (light / 2.0 + 0.5 - nearest).clamp(0.0, 1.0);
            if alpha > 0.0 {
                pixels.push((px as f64, py as f64, alpha));
            }
        }
    }
    Some(pixels)
}

fn block_shape(c: char, w: f64, h: f64, light: f64) -> Option<(Vec<[f64; 4]>, f64)> {
    let n = c as u32;
    if let Some(arms) = box_arms(n) {
        return Some((box_lines(arms, w, h, light), 1.0));
    }
    let heavy = light * 2.0;
    let small = light.max(4.0);
    let dashed = match n {
        0x2504 => Some((3.0, true, light, small)),
        0x2505 => Some((3.0, true, heavy, small)),
        0x2506 => Some((3.0, false, light, small)),
        0x2507 => Some((3.0, false, heavy, small)),
        0x2508 => Some((4.0, true, light, small)),
        0x2509 => Some((4.0, true, heavy, small)),
        0x250A => Some((4.0, false, light, small)),
        0x250B => Some((4.0, false, heavy, small)),
        0x254C => Some((2.0, true, light, light)),
        0x254D => Some((2.0, true, heavy, heavy)),
        0x254E => Some((2.0, false, light, heavy)),
        0x254F => Some((2.0, false, heavy, heavy)),
        _ => None,
    };
    if let Some((count, across, thick, gap)) = dashed {
        return Some((dashes(count, across, w, h, thick, gap, light), 1.0));
    }
    let eighth = |n: u32| n as f64 / 8.0;
    let full = [0.0, 0.0, 1.0, 1.0];
    let quadrants = [[0.0, 0.0, 0.5, 0.5], [0.5, 0.0, 1.0, 0.5], [0.0, 0.5, 0.5, 1.0], [0.5, 0.5, 1.0, 1.0]];
    let (parts, alpha): (Vec<[f64; 4]>, f64) = match n {
        0x2580 => (vec![[0.0, 0.0, 1.0, 0.5]], 1.0),
        0x2581..=0x2588 => (vec![[0.0, 1.0 - eighth(n - 0x2580), 1.0, 1.0]], 1.0),
        0x2589..=0x258F => (vec![[0.0, 0.0, eighth(0x2590 - n), 1.0]], 1.0),
        0x2590 => (vec![[0.5, 0.0, 1.0, 1.0]], 1.0),
        0x2591 => (vec![full], 0.25),
        0x2592 => (vec![full], 0.5),
        0x2593 => (vec![full], 0.75),
        0x2594 => (vec![[0.0, 0.0, 1.0, eighth(1)]], 1.0),
        0x2595 => (vec![[eighth(7), 0.0, 1.0, 1.0]], 1.0),
        0x2596..=0x259F => {
            let mask = [4, 8, 1, 13, 9, 7, 11, 2, 6, 14][(n - 0x2596) as usize];
            ((0..4).filter(|bit| mask & (1 << bit) != 0).map(|bit| quadrants[bit]).collect(), 1.0)
        },
        _ => return None,
    };
    Some((parts.into_iter().map(|[x0, y0, x1, y1]| [(x0 * w).round(), (y0 * h).round(), (x1 * w).round(), (y1 * h).round()]).collect(), alpha))
}

fn new_selecting() -> Option<Selecting> {
    let mut press = PressEvent::new().ok()?;
    let _ = press.set_repeat_interval(Duration::from_millis(500));
    Some(Selecting {
        gesture: Gesture::new().ok()?,
        press,
        drag: DragEvent::new().ok()?,
        release: ReleaseEvent::new().ok()?,
        start: Instant::now(),
    })
}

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

pub fn install_png_decoder() {
    let _ = graphics::set_png_decoder(Some(Box::new(Png)));
}

pub fn add_user_paths() {
    let home = crate::store::home();
    let mut paths: Vec<std::path::PathBuf> = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
    for extra in [home.join(".local/bin"), home.join(".claude/local"), "/opt/homebrew/bin".into(), "/usr/local/bin".into()] {
        if !paths.contains(&extra) {
            paths.push(extra);
        }
    }
    if let Ok(joined) = std::env::join_paths(paths) {
        unsafe { std::env::set_var("PATH", joined) };
    }
}

#[cfg(test)]
mod tests {
    use super::{block_shape, box_arms, curve_pixels, diacritic_index, snap_rect, Holder, Rect, BOX_LINES, DIACRITICS};

    #[test]
    fn rounded_corners_meet_straight_lines_exactly() {
        for (w, h, light) in [(17.0, 37.0, 2.0), (10.0, 21.0, 1.0), (13.0, 28.0, 2.0)] {
            let (across, _) = block_shape('─', w, h, light).unwrap();
            let (upright, _) = block_shape('│', w, h, light).unwrap();
            let solid = |pixels: &[(f64, f64, f64)], at_x: Option<f64>, at_y: Option<f64>| {
                let mut found: Vec<f64> = pixels.iter().filter(|p| p.2 > 0.9 && at_x.map_or(true, |x| p.0 == x) && at_y.map_or(true, |y| p.1 == y)).map(|p| if at_x.is_some() { p.1 } else { p.0 }).collect();
                found.sort_by(f64::total_cmp);
                found
            };
            for (c, side_x, side_y) in [('╭', w - 1.0, h - 1.0), ('╮', 0.0, h - 1.0), ('╯', 0.0, 0.0), ('╰', w - 1.0, 0.0)] {
                let pixels = curve_pixels(c, w, h, light).unwrap();
                assert_eq!(solid(&pixels, Some(side_x), None), (across[0][1] as usize..across[0][3] as usize).map(|v| v as f64).collect::<Vec<_>>(), "{c} {w}x{h}");
                assert_eq!(solid(&pixels, None, Some(side_y)), (upright[0][0] as usize..upright[0][2] as usize).map(|v| v as f64).collect::<Vec<_>>(), "{c} {w}x{h}");
            }
        }
    }

    #[test]
    fn line_characters_stay_on_whole_pixels_inside_the_cell() {
        let dashes = ['┄', '┅', '┆', '┇', '┈', '┉', '┊', '┋', '╌', '╍', '╎', '╏'];
        for (w, h, light) in [(12.0, 25.0, 1.0), (13.0, 28.0, 2.0), (9.0, 18.0, 1.0)] {
            for c in BOX_LINES.iter().map(|(c, _)| *c).chain(dashes) {
                let (parts, _) = block_shape(c, w, h, light).expect("drawn");
                assert!(!parts.is_empty(), "{c}");
                for [x0, y0, x1, y1] in parts {
                    assert!([x0, y0, x1, y1].iter().all(|v| v.fract() == 0.0), "{c} {x0} {y0} {x1} {y1}");
                    assert!(0.0 <= x0 && x0 < x1 && x1 <= w && 0.0 <= y0 && y0 < y1 && y1 <= h, "{c} {x0} {y0} {x1} {y1}");
                }
            }
        }
    }

    #[test]
    fn placeholder_marks_and_runs_follow_the_kitty_rules() {
        assert_eq!(diacritic_index('\u{0305}'), Some(0));
        assert_eq!(diacritic_index(DIACRITICS[296]), Some(296));
        assert_eq!(diacritic_index('a'), None);
        let cell = |row, col| Holder { x: 0, y: 0, width: 1, image: 42, high: None, placement: 0, row, col };
        let run = Holder { width: 3, ..cell(Some(2), Some(5)) };
        assert!(run.continues(&cell(None, None)));
        assert!(run.continues(&cell(Some(2), Some(8))));
        assert!(!run.continues(&cell(Some(2), Some(7))));
        assert!(!run.continues(&cell(Some(3), None)));
        assert!(!run.continues(&Holder { image: 43, ..cell(None, None) }));
    }

    #[test]
    fn thin_lines_keep_one_thickness_and_blocks_tile() {
        let (scale, cell) = (1.25, (9.6, 20.4));
        let mut thickness = Vec::new();
        for row in 0..40 {
            let y = 6.0 + row as f64 * cell.1 + cell.1 / 2.0 - 0.5;
            let line = snap_rect(Rect { x: 6.0, y, w: cell.0, h: 1.0 }, scale, (0.0, 47.3), cell);
            thickness.push((line.h * scale).round() as i64);
            let a = snap_rect(Rect { x: 6.0, y: 6.0 + row as f64 * cell.1, w: cell.0, h: cell.1 }, scale, (0.0, 47.3), cell);
            let b = snap_rect(Rect { x: 6.0, y: 6.0 + (row + 1) as f64 * cell.1, w: cell.0, h: cell.1 }, scale, (0.0, 47.3), cell);
            assert!((a.y + a.h - b.y).abs() < 1e-9);
        }
        assert!(thickness.iter().all(|&t| t == 1), "{thickness:?}");
    }

    #[test]
    fn box_arms_match_their_characters() {
        let arm = |c: char| box_arms(c as u32);
        assert_eq!(arm('─'), Some([0, 1, 0, 1]));
        assert_eq!(arm('┌'), Some([0, 1, 1, 0]));
        assert_eq!(arm('┤'), Some([1, 0, 1, 1]));
        assert_eq!(arm('┴'), Some([1, 1, 0, 1]));
        assert_eq!(arm('┼'), Some([1, 1, 1, 1]));
        assert_eq!(arm('┩'), Some([2, 0, 1, 2]));
        assert_eq!(arm('╋'), Some([2, 2, 2, 2]));
        assert_eq!(arm('╿'), Some([2, 0, 1, 0]));
        assert_eq!(arm('┄'), None);
        assert_eq!(arm('╭'), None);
    }
}

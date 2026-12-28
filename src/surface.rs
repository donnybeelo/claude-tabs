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
    pub pointer: (f64, f64),
    view: (f64, f64),
    selecting: Option<Selecting>,
    dragging: bool,
    pressed: Option<Button>,
    scroll: f64,
}

impl Surface {
    pub fn new(tab: Tab, cell: (f64, f64)) -> Self {
        Self { tab, cell, scale: 1.0, pointer: (0.0, 0.0), view: (0.0, 0.0), selecting: None, dragging: false, pressed: None, scroll: 0.0 }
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
        if self.tab.running.is_some() || self.tab.start(size, tx, light).is_err() {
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
                        let rect = Rect { x: PAD + x as f64 * cw, y: PAD + y as f64 * ch, w: cw, h: ch };
                        match fills.last_mut() {
                            Some((last, color)) if *color == bg && last.y == rect.y && (last.x + last.w - rect.x).abs() < 0.01 => last.w += cw,
                            _ => fills.push((rect, bg)),
                        }
                    }
                    text.clear();
                    let visible = cell.graphemes_len().unwrap_or(0) > 0 && cell.graphemes_utf8(&mut text).is_ok() && !style.is_some_and(|s| s.invisible);
                    let mut chars = text.chars();
                    let shape = match (chars.next(), chars.next()) {
                        (Some(c), None) if visible => block_shape(c, cw, ch),
                        _ => None,
                    };
                    if let Some((parts, alpha)) = shape {
                        let color = mix(fg, bg.unwrap_or(colors.background), alpha);
                        for [x0, y0, x1, y1] in parts {
                            let (left, top) = (PAD + (x as f64 + x0) * cw, PAD + (y as f64 + y0) * ch);
                            let exact = Rect { x: left, y: top, w: (x1 - x0) * cw, h: (y1 - y0) * ch };
                            let rect = snap_rect(exact, scale, (0.0, 0.0), (cw, ch));
                            match glyphs.last_mut() {
                                Some((last, c)) if *c == color && last.y == rect.y && last.h == rect.h && (last.x + last.w - rect.x).abs() < 1e-6 => last.w = rect.x + rect.w - last.x,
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
        Some(Frame {
            background,
            fills,
            runs,
            glyphs,
            cursor,
            below_bg: self.placements(term, Layer::BelowBg),
            below_text: self.placements(term, Layer::BelowText),
            above_text: self.placements(term, Layer::AboveText),
        })
    }
}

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

const BOX_ARMS: &str = "0101 0202 1010 2020 - - - - - - - - \
0110 0210 0120 0220 0011 0012 0021 0022 1100 1200 2100 2200 1001 1002 2001 2002 \
1110 1210 2110 1120 2120 2210 1220 2220 1011 1012 2011 1021 2021 2012 1022 2022 \
0111 0112 0211 0212 0121 0122 0221 0222 1101 1102 1201 1202 2101 2102 2201 2202 \
1111 1112 1211 1212 2111 1121 2121 2112 2211 1122 1221 2212 1222 2122 2221 2222 \
0001 1000 0100 0010 0002 2000 0200 0020 0201 1020 0102 2010";

fn box_arms(n: u32) -> Option<[u8; 4]> {
    let index = match n {
        0x2500..=0x254B => n - 0x2500,
        0x2574..=0x257F => n - 0x2574 + 76,
        _ => return None,
    };
    let arms = BOX_ARMS.split_whitespace().nth(index as usize)?.as_bytes();
    (arms.len() == 4).then(|| [arms[0] - b'0', arms[1] - b'0', arms[2] - b'0', arms[3] - b'0'])
}

fn box_lines([up, right, down, left]: [f64; 4], cw: f64, ch: f64) -> Vec<[f64; 4]> {
    let across_x = up.max(down) / cw / 2.0;
    let across_y = left.max(right) / ch / 2.0;
    let mut parts = Vec::new();
    if left > 0.0 {
        parts.push([0.0, 0.5 - left / ch / 2.0, 0.5 + across_x, 0.5 + left / ch / 2.0]);
    }
    if right > 0.0 {
        parts.push([0.5 - across_x, 0.5 - right / ch / 2.0, 1.0, 0.5 + right / ch / 2.0]);
    }
    if up > 0.0 {
        parts.push([0.5 - up / cw / 2.0, 0.0, 0.5 + up / cw / 2.0, 0.5 + across_y]);
    }
    if down > 0.0 {
        parts.push([0.5 - down / cw / 2.0, 0.5 - across_y, 0.5 + down / cw / 2.0, 1.0]);
    }
    parts
}

fn block_shape(c: char, cw: f64, ch: f64) -> Option<(Vec<[f64; 4]>, f64)> {
    let eighth = |n: u32| n as f64 / 8.0;
    let thin = (ch / 16.0).round().max(1.0);
    let full = [0.0, 0.0, 1.0, 1.0];
    let quadrants = [[0.0, 0.0, 0.5, 0.5], [0.5, 0.0, 1.0, 0.5], [0.0, 0.5, 0.5, 1.0], [0.5, 0.5, 1.0, 1.0]];
    let n = c as u32;
    if let Some(arms) = box_arms(n) {
        return Some((box_lines(arms.map(|w| w as f64 * thin), cw, ch), 1.0));
    }
    Some(match n {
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
    })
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
    use super::{box_arms, snap_rect, Rect};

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

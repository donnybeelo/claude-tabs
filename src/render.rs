use libghostty_vt::render::CellIteration;
use libghostty_vt::screen::{CellContentTag, CellWide};
use libghostty_vt::style::{StyleColor, Underline};
use libghostty_vt::terminal::{Point, PointCoordinate};
use libghostty_vt::Terminal;
use std::fmt::Write as _;
use std::sync::Arc;
use std::time::Instant;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::fx::{Fx, MARQUEE_DELAY, MARQUEE_STEP, WIDTH_SPRING_FREQUENCY};
use crate::tab::Running;

#[derive(Clone, Copy, PartialEq, Default)]
pub enum Col {
    #[default]
    Default,
    Idx(u8),
    Rgb(u8, u8, u8),
}

const BOLD: u16 = 1;
const DIM: u16 = 2;
const ITALIC: u16 = 4;
const UNDERLINE: u16 = 8;
const INVERSE: u16 = 16;
const HIDDEN: u16 = 32;
const STRIKE: u16 = 64;
const SPACER: u16 = 128;
const WIDE: u16 = 256;
const DOUBLE_UNDERLINE: u16 = 512;
const CURLY_UNDERLINE: u16 = 1024;

const ACTIVE: Col = Col::Rgb(0xd9, 0x77, 0x57);
const INACTIVE: Col = Col::Rgb(0x8a, 0x8a, 0x8a);
const HOVERED: Col = Col::Rgb(0xee, 0xee, 0xee);
const INACTIVE_LIGHT: Col = Col::Rgb(0xd4, 0xd4, 0xd8);
const HOVERED_LIGHT: Col = Col::Rgb(0xbd, 0xbd, 0xc2);
const BLACK: Col = Col::Rgb(0, 0, 0);
const WHITE: Col = Col::Rgb(0xff, 0xff, 0xff);

#[derive(Clone, PartialEq, Default)]
pub struct Cell {
    ch: char,
    extra: Option<Box<[char]>>,
    fg: Col,
    bg: Col,
    attrs: u16,
    link: Option<Arc<str>>,
}

pub enum Target {
    Tab(usize),
    Close(usize),
    New,
}

pub struct Region {
    pub start: u16,
    pub end: u16,
    pub target: Target,
}

pub struct Screen {
    cols: u16,
    rows: u16,
    front: Vec<Cell>,
    back: Vec<Cell>,
    out: Vec<u8>,
    last_frame: Option<Instant>,
    hover_tab: Option<(usize, Instant)>,
    closing: Vec<(usize, String, Fx)>,
    pub light: bool,
}

#[derive(Clone, Copy)]
enum Slot {
    Live(usize),
    Closing(usize),
}

fn blank() -> Cell {
    Cell { ch: ' ', ..Default::default() }
}

fn convert_color(color: StyleColor) -> Col {
    match color {
        StyleColor::None => Col::Default,
        StyleColor::Palette(i) => Col::Idx(i.0),
        StyleColor::Rgb(c) => Col::Rgb(c.r, c.g, c.b),
    }
}

fn convert_cell(term: &Terminal, cell: &CellIteration, x: u16, y: u16) -> Option<Cell> {
    let raw = cell.raw_cell().ok()?;
    let mut out = blank();
    match raw.content_tag().ok()? {
        CellContentTag::BgColorPalette => out.bg = Col::Idx(raw.bg_color_palette().ok()?.0),
        CellContentTag::BgColorRgb => {
            let c = raw.bg_color_rgb().ok()?;
            out.bg = Col::Rgb(c.r, c.g, c.b);
        },
        _ => {
            let chars = cell.graphemes().ok()?;
            if let Some((&first, rest)) = chars.split_first() {
                out.ch = first;
                out.extra = (!rest.is_empty()).then(|| rest.into());
            }
        },
    }
    if cell.has_styling().ok()? {
        let style = cell.style().ok()?;
        out.fg = convert_color(style.fg_color);
        if style.bg_color != StyleColor::None {
            out.bg = convert_color(style.bg_color);
        }
        for (on, bit) in [
            (style.bold, BOLD),
            (style.faint, DIM),
            (style.italic, ITALIC),
            (matches!(style.underline, Underline::Single | Underline::Dotted | Underline::Dashed), UNDERLINE),
            (style.underline == Underline::Double, DOUBLE_UNDERLINE),
            (style.underline == Underline::Curly, CURLY_UNDERLINE),
            (style.inverse, INVERSE),
            (style.invisible, HIDDEN),
            (style.strikethrough, STRIKE),
        ] {
            if on {
                out.attrs |= bit;
            }
        }
    }
    match raw.wide().ok()? {
        CellWide::Wide => out.attrs |= WIDE,
        CellWide::SpacerTail | CellWide::SpacerHead => out.attrs |= SPACER,
        CellWide::Narrow => {},
    }
    if raw.has_hyperlink().ok()? {
        let target = term.grid_ref(Point::Viewport(PointCoordinate { x, y: y as u32 })).ok()?;
        let mut buf = vec![0; 4096];
        let len = target.hyperlink_uri(&mut buf).ok()?;
        out.link = std::str::from_utf8(&buf[..len]).ok().map(Arc::from);
    }
    Some(out)
}

fn push_color(out: &mut String, color: Col, base: u8) {
    match color {
        Col::Default => {
            let _ = write!(out, ";{}", base + 9);
        },
        Col::Idx(i) => {
            let _ = write!(out, ";{};5;{i}", base + 8);
        },
        Col::Rgb(r, g, b) => {
            let _ = write!(out, ";{};2;{r};{g};{b}", base + 8);
        },
    }
}

fn sgr(cell: &Cell) -> String {
    let mut s = String::from("\x1b[0");
    for (bit, code) in [
        (BOLD, "1"),
        (DIM, "2"),
        (ITALIC, "3"),
        (UNDERLINE, "4"),
        (DOUBLE_UNDERLINE, "4:2"),
        (CURLY_UNDERLINE, "4:3"),
        (INVERSE, "7"),
        (HIDDEN, "8"),
        (STRIKE, "9"),
    ] {
        if cell.attrs & bit != 0 {
            s.push(';');
            s.push_str(code);
        }
    }
    push_color(&mut s, cell.fg, 30);
    push_color(&mut s, cell.bg, 40);
    s.push('m');
    s
}

fn mix(a: Col, b: Col, t: f32) -> Col {
    match (a, b) {
        (Col::Rgb(r1, g1, b1), Col::Rgb(r2, g2, b2)) => {
            let lerp = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t.clamp(0.0, 1.0)).round() as u8;
            Col::Rgb(lerp(r1, r2), lerp(g1, g2), lerp(b1, b2))
        },
        _ => a,
    }
}

/// Scrolls a long title through a window of the given width
fn marquee(title: &str, width: usize, steps: usize) -> String {
    let looped: Vec<char> = format!("{title} · ").chars().collect();
    let mut out = String::new();
    let mut used = 0;
    for k in 0..looped.len() {
        let c = looped[(steps + k) % looped.len()];
        let w = c.width().unwrap_or(0);
        if used + w > width {
            break;
        }
        out.push(c);
        used += w;
    }
    out.extend(std::iter::repeat_n(' ', width - used));
    out
}

fn truncate(text: &str, max: usize) -> String {
    if text.width() <= max {
        return text.to_string();
    }
    let mut out = String::new();
    let mut width = 0;
    for c in text.chars() {
        let w = c.width().unwrap_or(0);
        if width + w + 1 > max {
            break;
        }
        width += w;
        out.push(c);
    }
    out.push('…');
    out
}

impl Screen {
    pub fn new(cols: u16, rows: u16) -> Screen {
        let cells = cols as usize * rows as usize;
        Screen {
            cols,
            rows,
            front: vec![Cell::default(); cells],
            back: vec![blank(); cells],
            out: Vec::new(),
            last_frame: None,
            hover_tab: None,
            closing: Vec::new(),
            light: false,
        }
    }

    pub fn invalidate(&mut self) {
        self.front.fill(Cell::default());
    }

    fn put_str(&mut self, x: u16, y: u16, text: &str, fg: Col, bg: Col, attrs: u16) -> u16 {
        self.put_str_until(x, self.cols, y, text, fg, bg, attrs)
    }

    fn put_str_until(&mut self, mut x: u16, limit: u16, y: u16, text: &str, fg: Col, bg: Col, attrs: u16) -> u16 {
        for ch in text.chars() {
            let w = ch.width().unwrap_or(0) as u16;
            if w == 0 || x + w > limit.min(self.cols) {
                continue;
            }
            let i = y as usize * self.cols as usize + x as usize;
            self.back[i] = Cell { ch, fg, bg, attrs: attrs | if w == 2 { WIDE } else { 0 }, ..blank() };
            if w == 2 {
                self.back[i + 1] = Cell { fg, bg, attrs: SPACER, ..blank() };
            }
            x += w;
        }
        x
    }

    /// Keeps a closed tab on screen while it shrinks away
    pub fn close_tab(&mut self, index: usize, title: String, mut fx: Fx) {
        if fx.placed {
            fx.opening = false;
            self.closing.push((index, title, fx));
        }
    }

    /// Draws the tab bar with its animations, returning click regions and whether anything is still moving
    pub fn draw_tabbar(
        &mut self,
        tabs: &mut [(&str, &mut Fx)],
        active: usize,
        hover: Option<u16>,
        now: Instant,
    ) -> (Vec<Region>, bool) {
        let (inactive, hovered_bg) = if self.light { (INACTIVE_LIGHT, HOVERED_LIGHT) } else { (INACTIVE, HOVERED) };
        let dt = self.last_frame.map_or(0.0, |t| now.saturating_duration_since(t).as_secs_f32().min(0.05));
        self.last_frame = Some(now);
        self.back[..self.cols as usize].fill(blank());
        let mut closing = std::mem::take(&mut self.closing);
        let mut order: Vec<Slot> = (0..tabs.len()).map(Slot::Live).collect();
        for (c, (index, _, _)) in closing.iter().enumerate() {
            let at = order.iter().position(|slot| matches!(slot, Slot::Live(i) if i >= index)).unwrap_or(order.len());
            order.insert(at, Slot::Closing(c));
        }
        let count = tabs.len().max(1);
        let available = self.cols.saturating_sub(3);
        let title_max = (available as usize / count).saturating_sub(4).clamp(1, 32);
        let title_of = |slot: Slot| match slot {
            Slot::Live(i) => tabs[i].0.to_string(),
            Slot::Closing(c) => closing[c].1.clone(),
        };
        let titles: Vec<String> = order.iter().map(|&slot| title_of(slot)).collect();

        let mut animating = !closing.is_empty();
        let mut layout = Vec::new();
        let mut target_x = 0.0f32;
        let mut base = 0.0f32;
        for (&slot, title) in order.iter().zip(&titles) {
            let text = truncate(title, title_max);
            let width = text.width() as u16 + 4;
            let fx: &mut Fx = match slot {
                Slot::Live(i) => tabs[i].1,
                Slot::Closing(c) => &mut closing[c].2,
            };
            let (target_width, selected) = match slot {
                Slot::Live(i) => {
                    let waiting = fx.appear_at.is_some_and(|t| now < t);
                    animating |= waiting;
                    (if waiting { 0.0 } else { width as f32 }, if i == active { 1.0 } else { 0.0 })
                },
                Slot::Closing(_) => (0.0, fx.selected.value),
            };
            if !fx.placed {
                fx.placed = true;
                fx.width.value = if fx.opening { 0.0 } else { target_width };
                fx.selected.value = selected;
            }
            animating |= fx.shift.step(0.0, dt);
            animating |= fx.width.step_at(target_width, dt, WIDTH_SPRING_FREQUENCY);
            fx.x.value = base + fx.shift.value;
            base += fx.width.value;
            animating |= fx.selected.step(selected, dt);
            animating |= fx.animating(now);
            let fits = target_x + width as f32 <= available as f32;
            target_x += match slot {
                Slot::Live(_) => target_width,
                Slot::Closing(_) => fx.width.value,
            };
            layout.push((text, width, fits));
        }

        let fx_of = |slot: Slot| -> &Fx {
            match slot {
                Slot::Live(i) => tabs[i].1,
                Slot::Closing(c) => &closing[c].2,
            }
        };
        let span = |fx: &Fx, _width: u16| {
            let start = fx.x.value.round().max(0.0);
            let end = (fx.x.value + fx.width.value).round().max(start);
            (start as u16, (end - start) as u16)
        };
        let hovered_tab = hover.and_then(|h| {
            order.iter().zip(&layout).find_map(|(&slot, (_, width, _))| {
                let (x, w) = span(fx_of(slot), *width);
                match slot {
                    Slot::Live(i) if h >= x && h < x + w => Some(i),
                    _ => None,
                }
            })
        });
        if hovered_tab != self.hover_tab.map(|(i, _)| i) {
            self.hover_tab = hovered_tab.map(|i| (i, now));
        }

        let mut regions = Vec::new();
        let mut bar_end = 0u16;
        for ((&slot, title), (text, width, fits)) in order.iter().zip(&titles).zip(&layout) {
            if !fits {
                continue;
            }
            let fx = fx_of(slot);
            let (x, w) = span(fx, *width);
            if w == 0 {
                continue;
            }
            let live = match slot {
                Slot::Live(i) => Some(i),
                Slot::Closing(_) => None,
            };
            let end = x + w;
            let full = live.is_some() && w >= *width;
            let hovered = live.is_some() && hovered_tab == live;
            let close_col = x + text.width() as u16 + 2;
            let close_hovered = full && hover == Some(close_col);
            let base = if hovered && live != Some(active) { hovered_bg } else { inactive };
            let bg = mix(base, ACTIVE, fx.selected.value);
            let mut shown = text.clone();
            if let Some((_, since)) = self.hover_tab.filter(|_| hovered && text != title) {
                let elapsed = now.saturating_duration_since(since);
                if elapsed >= MARQUEE_DELAY {
                    let steps = ((elapsed - MARQUEE_DELAY).as_millis() / MARQUEE_STEP.as_millis()) as usize;
                    shown = marquee(title, text.width(), steps);
                }
                animating = true;
            }
            self.put_str_until(x, end, 0, &" ".repeat(w as usize), BLACK, bg, BOLD);
            let after_title = self.put_str_until(x, end, 0, &format!(" {shown}"), BLACK, bg, BOLD);
            let close_attrs = if close_hovered { BOLD } else { 0 };
            self.put_str_until(after_title, end, 0, " ×", BLACK, bg, close_attrs);
            if full {
                self.put_str(end - 1, 0, "▕", BLACK, bg, 0);
            }
            for (j, effect) in fx.cells(w.max(*width) as usize, now).iter().take(w.min(self.cols.saturating_sub(x)) as usize).enumerate() {
                let cell = &mut self.back[x as usize + j];
                cell.bg = mix(mix(cell.bg, ACTIVE, effect.accent), WHITE, effect.sweep);
            }
            match live {
                Some(i) if full => {
                    regions.push(Region { start: x, end: close_col, target: Target::Tab(i) });
                    regions.push(Region { start: close_col, end: close_col + 1, target: Target::Close(i) });
                    regions.push(Region { start: close_col + 1, end, target: Target::Tab(i) });
                },
                Some(i) => regions.push(Region { start: x, end, target: Target::Tab(i) }),
                None => {},
            }
            bar_end = bar_end.max(end);
        }
        if bar_end + 3 <= self.cols {
            let hovered = hover.is_some_and(|h| h >= bar_end && h < bar_end + 3);
            self.put_str(bar_end, 0, " + ", BLACK, if hovered { hovered_bg } else { inactive }, BOLD);
            regions.push(Region { start: bar_end, end: bar_end + 3, target: Target::New });
        }
        closing.retain(|(_, _, fx)| fx.width.value >= 0.5);
        self.closing = closing;
        (regions, animating)
    }

    /// Copies the visible part of a tab's terminal below the tab bar, returning where the cursor is
    pub fn draw_term(&mut self, running: &mut Running) -> Option<(u16, u16)> {
        let cols = self.cols as usize;
        let rows = self.rows as usize - 1;
        self.back[cols..].fill(blank());
        let Running { term, render, rows: row_iter, cells: cell_iter, .. } = running;
        let snapshot = render.update(term).ok()?;
        if let Ok(mut row_it) = row_iter.update(&snapshot) {
            let mut y = 0;
            while let Some(row) = row_it.next() {
                if y >= rows {
                    break;
                }
                if let Ok(mut cell_it) = cell_iter.update(row) {
                    let mut x = 0;
                    while let Some(cell) = cell_it.next() {
                        if x < cols {
                            if let Some(converted) = convert_cell(term, cell, x as u16, y as u16) {
                                self.back[(y + 1) * cols + x] = converted;
                            }
                        }
                        x += 1;
                    }
                }
                y += 1;
            }
        }
        if !snapshot.cursor_visible().ok()? {
            return None;
        }
        let cursor = snapshot.cursor_viewport().ok()??;
        ((cursor.y as usize) < rows).then_some((cursor.x, cursor.y + 1))
    }

    pub fn draw_message(&mut self, text: &str) {
        let cols = self.cols as usize;
        self.back[cols..].fill(blank());
        self.put_str(1, 1, text, Col::Default, Col::Default, 0);
    }

    /// Emits only the cells that changed since the last frame
    pub fn flush(&mut self, cursor: Option<(u16, u16)>) -> &[u8] {
        self.out.clear();
        self.out.extend_from_slice(b"\x1b[?2026h\x1b[?25l");
        let cols = self.cols as usize;
        let mut position: Option<(usize, usize)> = None;
        let mut style: Option<String> = None;
        let mut link: Option<Arc<str>> = None;
        for i in 0..self.back.len() {
            let cell = &self.back[i];
            if *cell == self.front[i] || cell.attrs & SPACER != 0 {
                continue;
            }
            let (x, y) = (i % cols, i / cols);
            if position != Some((x, y)) {
                self.out.extend_from_slice(format!("\x1b[{};{}H", y + 1, x + 1).as_bytes());
            }
            let s = sgr(cell);
            if style.as_ref() != Some(&s) {
                self.out.extend_from_slice(s.as_bytes());
                style = Some(s);
            }
            if cell.link != link {
                let uri = cell.link.as_deref().unwrap_or("");
                self.out.extend_from_slice(format!("\x1b]8;;{uri}\x1b\\").as_bytes());
                link = cell.link.clone();
            }
            let mut buf = [0; 4];
            self.out.extend_from_slice(cell.ch.encode_utf8(&mut buf).as_bytes());
            for c in cell.extra.iter().flat_map(|e| e.iter()) {
                self.out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            }
            let width = if cell.attrs & WIDE != 0 { 2 } else { 1 };
            position = Some((x + width, y));
        }
        if link.is_some() {
            self.out.extend_from_slice(b"\x1b]8;;\x1b\\");
        }
        self.out.extend_from_slice(b"\x1b[0m");
        if let Some((x, y)) = cursor {
            self.out.extend_from_slice(format!("\x1b[{};{}H\x1b[?25h", y + 1, x + 1).as_bytes());
        }
        self.out.extend_from_slice(b"\x1b[?2026l");
        self.front.clone_from(&self.back);
        &self.out
    }
}

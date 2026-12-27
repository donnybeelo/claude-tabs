use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use libghostty_vt::key::{self, Key, Mods};
use libghostty_vt::mouse::{self, Button, EncoderSize, Position};
use libghostty_vt::terminal::Mode;
use libghostty_vt::Terminal;

fn mods(m: KeyModifiers) -> Mods {
    let mut out = Mods::empty();
    for (from, to) in [
        (KeyModifiers::SHIFT, Mods::SHIFT),
        (KeyModifiers::ALT, Mods::ALT),
        (KeyModifiers::CONTROL, Mods::CTRL),
        (KeyModifiers::SUPER, Mods::SUPER),
    ] {
        if m.contains(from) {
            out |= to;
        }
    }
    out
}

pub fn char_key(c: char) -> Key {
    let offset = |base: Key, from: char| Key::try_from(base as u32 + (c as u32 - from as u32)).unwrap_or(Key::Unidentified);
    match c {
        'a'..='z' => offset(Key::A, 'a'),
        '0'..='9' => offset(Key::Digit0, '0'),
        '`' => Key::Backquote,
        '\\' => Key::Backslash,
        '[' => Key::BracketLeft,
        ']' => Key::BracketRight,
        ',' => Key::Comma,
        '=' => Key::Equal,
        '-' => Key::Minus,
        '.' => Key::Period,
        '\'' => Key::Quote,
        ';' => Key::Semicolon,
        '/' => Key::Slash,
        ' ' => Key::Space,
        _ => Key::Unidentified,
    }
}

/// Encodes a key press the way the program inside the tab asked for
pub fn encode_key(event: &KeyEvent, term: &Terminal) -> Option<Vec<u8>> {
    let m = event.modifiers;
    let (key, text) = match event.code {
        KeyCode::Char(c) => {
            let lower = c.to_ascii_lowercase();
            let typed = !m.intersects(KeyModifiers::CONTROL | KeyModifiers::SUPER);
            (char_key(lower), typed.then(|| c.to_string()))
        },
        KeyCode::Enter => (Key::Enter, None),
        KeyCode::Tab | KeyCode::BackTab => (Key::Tab, None),
        KeyCode::Backspace => (Key::Backspace, None),
        KeyCode::Esc => (Key::Escape, None),
        KeyCode::Up => (Key::ArrowUp, None),
        KeyCode::Down => (Key::ArrowDown, None),
        KeyCode::Right => (Key::ArrowRight, None),
        KeyCode::Left => (Key::ArrowLeft, None),
        KeyCode::Home => (Key::Home, None),
        KeyCode::End => (Key::End, None),
        KeyCode::Insert => (Key::Insert, None),
        KeyCode::Delete => (Key::Delete, None),
        KeyCode::PageUp => (Key::PageUp, None),
        KeyCode::PageDown => (Key::PageDown, None),
        KeyCode::F(n @ 1..=25) => (Key::try_from(Key::F1 as u32 + n as u32 - 1).ok()?, None),
        _ => return None,
    };
    let mut mods = mods(m);
    if event.code == KeyCode::BackTab {
        mods |= Mods::SHIFT;
    }
    let unshifted = match event.code {
        KeyCode::Char(c) => c.to_ascii_lowercase(),
        KeyCode::Enter => '\r',
        KeyCode::Tab | KeyCode::BackTab => '\t',
        KeyCode::Backspace => '\x7f',
        KeyCode::Esc => '\x1b',
        _ => '\0',
    };
    let action = match event.kind {
        KeyEventKind::Press => key::Action::Press,
        KeyEventKind::Repeat => key::Action::Repeat,
        KeyEventKind::Release => key::Action::Release,
    };
    encode(term, action, key, mods, text, unshifted)
}

/// Encodes a key for the program inside the tab, given the key, its modifiers and the text it typed
pub fn encode(term: &Terminal, action: key::Action, key: Key, mods: Mods, text: Option<String>, unshifted: char) -> Option<Vec<u8>> {
    let consumed = if text.is_some() && mods.contains(Mods::SHIFT) { Mods::SHIFT } else { Mods::empty() };
    let mut key_event = key::Event::new().ok()?;
    key_event
        .set_action(action)
        .set_key(key)
        .set_mods(mods)
        .set_consumed_mods(consumed)
        .set_unshifted_codepoint(unshifted)
        .set_utf8(if action == key::Action::Release { None } else { text });
    let mut out = Vec::new();
    key::Encoder::new().ok()?.set_options_from_terminal(term).encode_to_vec(&key_event, &mut out).ok()?;
    (!out.is_empty()).then_some(out)
}

/// Encodes a mouse event for the program inside the tab, if it asked for mouse input
pub fn encode_mouse(event: &MouseEvent, term: &Terminal, row: u16) -> Option<Vec<u8>> {
    if !term.is_mouse_tracking().unwrap_or(false) {
        return None;
    }
    let button = |b: MouseButton| match b {
        MouseButton::Left => Button::Left,
        MouseButton::Middle => Button::Middle,
        MouseButton::Right => Button::Right,
    };
    let (action, pressed) = match event.kind {
        MouseEventKind::Down(b) => (mouse::Action::Press, Some(button(b))),
        MouseEventKind::Up(b) => (mouse::Action::Release, Some(button(b))),
        MouseEventKind::Drag(b) => (mouse::Action::Motion, Some(button(b))),
        MouseEventKind::Moved => (mouse::Action::Motion, None),
        MouseEventKind::ScrollUp => (mouse::Action::Press, Some(Button::Four)),
        MouseEventKind::ScrollDown => (mouse::Action::Press, Some(Button::Five)),
        MouseEventKind::ScrollLeft => (mouse::Action::Press, Some(Button::Six)),
        MouseEventKind::ScrollRight => (mouse::Action::Press, Some(Button::Seven)),
    };
    let size = EncoderSize {
        screen_width: term.cols().ok()? as u32,
        screen_height: term.rows().ok()? as u32,
        cell_width: 1,
        cell_height: 1,
        padding_top: 0,
        padding_bottom: 0,
        padding_right: 0,
        padding_left: 0,
    };
    let position = Position { x: event.column as f32, y: row as f32 };
    let dragging = matches!(event.kind, MouseEventKind::Drag(_));
    encode_mouse_at(term, action, pressed, mods(event.modifiers), position, size, dragging)
}

/// Encodes a mouse event at a position measured in the same units as the encoder size
pub fn encode_mouse_at(
    term: &Terminal,
    action: mouse::Action,
    button: Option<Button>,
    mods: Mods,
    position: Position,
    size: EncoderSize,
    any_pressed: bool,
) -> Option<Vec<u8>> {
    let mut mouse_event = mouse::Event::new().ok()?;
    mouse_event.set_action(action).set_button(button).set_mods(mods).set_position(position);
    let mut out = Vec::new();
    mouse::Encoder::new()
        .ok()?
        .set_options_from_terminal(term)
        .set_size(size)
        .set_any_button_pressed(any_pressed)
        .encode_to_vec(&mouse_event, &mut out)
        .ok()?;
    (!out.is_empty()).then_some(out)
}

pub fn encode_paste(term: &Terminal, text: &str) -> Vec<u8> {
    if term.mode(Mode::BRACKETED_PASTE).unwrap_or(false) {
        format!("\x1b[200~{}\x1b[201~", text.replace('\x1b', "")).into_bytes()
    } else {
        text.replace("\r\n", "\r").replace('\n', "\r").into_bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::encode_key;
    use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
    use libghostty_vt::terminal::Options;
    use libghostty_vt::Terminal;

    #[test]
    fn keys_follow_the_mode_claude_asked_for() {
        let mut term = Terminal::new(Options { cols: 80, rows: 24, max_scrollback: 0 }).unwrap();
        let press = |code, m| KeyEvent::new(code, m);
        let enc = |term: &Terminal, key: KeyEvent| encode_key(&key, term).unwrap_or_default();
        assert_eq!(enc(&term, press(KeyCode::Char('a'), KeyModifiers::NONE)), b"a");
        assert_eq!(enc(&term, press(KeyCode::Char('A'), KeyModifiers::SHIFT)), b"A");
        assert_eq!(enc(&term, press(KeyCode::Char('c'), KeyModifiers::CONTROL)), b"\x03");
        assert_eq!(enc(&term, press(KeyCode::Char('b'), KeyModifiers::ALT)), b"\x1bb");
        assert_eq!(enc(&term, press(KeyCode::Enter, KeyModifiers::NONE)), b"\r");
        assert_eq!(enc(&term, press(KeyCode::Up, KeyModifiers::NONE)), b"\x1b[A");
        assert_eq!(enc(&term, press(KeyCode::BackTab, KeyModifiers::SHIFT)), b"\x1b[Z");
        term.vt_write(b"\x1b[>1u");
        assert_eq!(enc(&term, press(KeyCode::Enter, KeyModifiers::SHIFT)), b"\x1b[13;2u");
        assert_eq!(enc(&term, press(KeyCode::Esc, KeyModifiers::NONE)), b"\x1b[27u");
        assert_eq!(enc(&term, press(KeyCode::Char('c'), KeyModifiers::CONTROL)), b"\x1b[99;5u");
        let mut release = press(KeyCode::Char('a'), KeyModifiers::NONE);
        release.kind = KeyEventKind::Release;
        assert_eq!(enc(&term, release), b"");
    }
}

use libghostty_vt::render::{CellIterator, RenderState, RowIterator};
use libghostty_vt::style::RgbColor;
use libghostty_vt::terminal::{ColorScheme, Options, SizeReportSize};
use libghostty_vt::Terminal;
use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};
use std::cell::Cell;
use std::io::{ErrorKind, Read, Write};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::{self, Sender};

use crate::fx::Fx;
use crate::store::{find_conversation, home};
use crate::AppEvent;

#[derive(Clone, Copy)]
pub struct Size {
    pub cols: u16,
    pub rows: u16,
    pub cell_width: u32,
    pub cell_height: u32,
}

impl Size {
    fn pty(self) -> PtySize {
        let pixels = |cells: u16, cell: u32| (cells as u32 * cell).min(u16::MAX as u32) as u16;
        PtySize {
            rows: self.rows,
            cols: self.cols,
            pixel_width: pixels(self.cols, self.cell_width),
            pixel_height: pixels(self.rows, self.cell_height),
        }
    }
}

pub struct Running {
    pub term: Terminal<'static, 'static>,
    pub render: RenderState<'static>,
    pub rows: RowIterator<'static>,
    pub cells: CellIterator<'static>,
    master: Box<dyn MasterPty + Send>,
    pub child: Box<dyn Child + Send + Sync>,
    input: Sender<Vec<u8>>,
    light: Rc<Cell<bool>>,
    size: Rc<Cell<Size>>,
    pub pid: u32,
}

pub struct Tab {
    pub id: u64,
    pub session: String,
    pub cwd: PathBuf,
    pub title: String,
    pub running: Option<Running>,
    pub busy: bool,
    pub fx: Fx,
}

pub fn new_session_id() -> String {
    let mut b = [0u8; 16];
    let _ = getrandom::fill(&mut b);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32])
}

fn colors(light: bool) -> (RgbColor, RgbColor) {
    if light {
        (RgbColor { r: 0x22, g: 0x22, b: 0x26 }, RgbColor { r: 0xfa, g: 0xfa, b: 0xfb })
    } else {
        (RgbColor { r: 0xd8, g: 0xd8, b: 0xd8 }, RgbColor { r: 0x18, g: 0x18, b: 0x18 })
    }
}

impl Tab {
    pub fn start(&mut self, size: Size, tx: &Sender<AppEvent>, light: bool, env: &[(&str, &std::ffi::OsStr)]) -> Result<(), Box<dyn std::error::Error>> {
        let flag = match find_conversation(&self.session) {
            Some(cwd) => {
                if !cwd.as_os_str().is_empty() {
                    self.cwd = cwd;
                }
                "--resume"
            },
            None => {
                self.session = new_session_id();
                "--session-id"
            },
        };
        let pty = native_pty_system().openpty(size.pty())?;
        let mut command = CommandBuilder::new("claude");
        command.args([flag, self.session.as_str()]);
        command.cwd(&self.cwd);
        for (key, value) in env {
            command.env(key, value);
        }
        command.env("COLORTERM", "truecolor");
        command.env("CLAUDE_TABS_PID", std::process::id().to_string());
        command.env("COLORFGBG", if light { "0;15" } else { "15;0" });
        let child = pty.slave.spawn_command(command)?;
        drop(pty.slave);
        let pid = child.process_id().unwrap_or(0);

        let id = self.id;
        let mut reader = pty.master.try_clone_reader()?;
        let output = tx.clone();
        std::thread::spawn(move || {
            let mut buf = vec![0; 1 << 16];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if output.send(AppEvent::Output(id, buf[..n].to_vec())).is_err() {
                            return;
                        }
                    },
                    Err(e) if e.kind() == ErrorKind::Interrupted => {},
                    Err(_) => break,
                }
            }
            let _ = output.send(AppEvent::Exited(id));
        });

        let mut writer = pty.master.take_writer()?;
        let (input, queue) = mpsc::channel::<Vec<u8>>();
        std::thread::spawn(move || {
            for bytes in queue {
                if writer.write_all(&bytes).and_then(|_| writer.flush()).is_err() {
                    break;
                }
            }
        });

        let light = Rc::new(Cell::new(light));
        let (fg, bg) = colors(light.get());
        let mut term = Terminal::new(Options { cols: size.cols, rows: size.rows, max_scrollback: 10_000 })?;
        term.resize(size.cols, size.rows, size.cell_width, size.cell_height)?;
        term.set_default_fg_color(Some(fg))?.set_default_bg_color(Some(bg))?;
        let replies = input.clone();
        let events = tx.clone();
        let bell = tx.clone();
        let clipboard = tx.clone();
        let scheme = light.clone();
        let size = Rc::new(Cell::new(size));
        let reported = size.clone();
        term.on_pty_write(move |_, data| {
            let _ = replies.send(data.to_vec());
        })?
        .on_xtversion(|_| Some(concat!("claude-tabs ", env!("CARGO_PKG_VERSION"))))?
        .on_title_changed(move |term| {
            let _ = events.send(AppEvent::Title(id, term.title().unwrap_or_default().to_string()));
        })?
        .on_bell(move |_| {
            let _ = bell.send(AppEvent::Bell);
        })?
        .on_size(move |term| {
            let Size { cell_width, cell_height, .. } = reported.get();
            Some(SizeReportSize { rows: term.rows().ok()?, columns: term.cols().ok()?, cell_width, cell_height })
        })?
        .on_color_scheme(move |_| Some(if scheme.get() { ColorScheme::Light } else { ColorScheme::Dark }))?
        .on_clipboard_write(move |_, write| {
            if let Some(content) = write.contents().next() {
                let _ = clipboard.send(AppEvent::Clipboard(content.data.to_string()));
            }
            Ok(())
        })?;

        self.running = Some(Running {
            term,
            render: RenderState::new()?,
            rows: RowIterator::new()?,
            cells: CellIterator::new()?,
            master: pty.master,
            child,
            input,
            light,
            size,
            pid,
        });
        Ok(())
    }

    pub fn write(&self, bytes: Vec<u8>) {
        if let Some(running) = &self.running {
            let _ = running.input.send(bytes);
        }
    }

    pub fn resize(&mut self, size: Size) {
        if let Some(running) = &mut self.running {
            running.size.set(size);
            let _ = running.master.resize(size.pty());
            let _ = running.term.resize(size.cols, size.rows, size.cell_width, size.cell_height);
        }
    }

    pub fn set_light(&mut self, light: bool) {
        if let Some(running) = &mut self.running {
            running.light.set(light);
            let (fg, bg) = colors(light);
            let _ = running.term.set_default_fg_color(Some(fg)).and_then(|t| t.set_default_bg_color(Some(bg)));
        }
    }

    pub fn kill(&mut self) {
        if let Some(running) = &mut self.running {
            #[cfg(unix)]
            unsafe {
                libc::kill(running.pid as i32, libc::SIGHUP);
            }
            #[cfg(windows)]
            let _ = running.child.kill();
        }
    }

    /// Reports whether Claude is working or still has shell commands running
    pub fn is_working(&mut self) -> bool {
        self.sync_session();
        self.busy || self.running.as_ref().is_some_and(|running| has_shell(running.pid))
    }

    /// Picks up conversation changes made inside Claude, such as /resume or /clear
    pub fn sync_session(&mut self) -> bool {
        let Some(running) = &self.running else {
            return false;
        };
        let path = home().join(format!(".claude/sessions/{}.json", running.pid));
        let Some(info) = std::fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        else {
            return false;
        };
        self.busy = info["status"] == "busy";
        let Some(session) = info["sessionId"].as_str() else {
            return false;
        };
        let cwd = info["cwd"].as_str().map(PathBuf::from).unwrap_or_else(|| self.cwd.clone());
        if session == self.session && cwd == self.cwd {
            return false;
        }
        self.session = session.to_string();
        self.cwd = cwd;
        true
    }
}

fn has_shell(pid: u32) -> bool {
    let Ok(output) = std::process::Command::new("ps").args(["-A", "-o", "pid=,ppid=,args="]).output() else {
        return false;
    };
    let text = String::from_utf8_lossy(&output.stdout);
    let processes: Vec<(u32, u32, &str)> = text
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            Some((fields.next()?.parse().ok()?, fields.next()?.parse().ok()?, line))
        })
        .collect();
    let mut family = vec![pid];
    let mut next = 0;
    while let Some(&parent) = family.get(next) {
        for &(child, ppid, line) in &processes {
            if ppid == parent {
                if line.contains("/.claude/shell-snapshots/") {
                    return true;
                }
                family.push(child);
            }
        }
        next += 1;
    }
    false
}

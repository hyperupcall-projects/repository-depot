//! The PTY and its terminal screen for an interactive, single-clone run.

mod ghostty;

use std::collections::VecDeque;
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::process::Stdio;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use nix::fcntl::{OFlag, open};
use nix::libc;
use nix::pty::{Winsize, grantpt, posix_openpt, ptsname_r, unlockpt};
use nix::sys::stat::Mode;
use nix::unistd::{read, write};
use tokio::io::{Interest, unix::AsyncFd};
use tokio::process::Command;
use tokio::sync::{mpsc, watch};

use super::{OnChange, Run, lock, output};
pub use ghostty::Frame;

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Size {
    pub cols: u16,
    pub rows: u16,
    pub cell_width: u16,
    pub cell_height: u16,
}

impl Size {
    fn winsize(self) -> Winsize {
        Winsize {
            ws_row: self.rows,
            ws_col: self.cols,
            ws_xpixel: self.cols.saturating_mul(self.cell_width),
            ws_ypixel: self.rows.saturating_mul(self.cell_height),
        }
    }
}

pub struct Session {
    input: mpsc::Sender<Vec<u8>>,
    input_reader: Mutex<Option<mpsc::Receiver<Vec<u8>>>>,
    size: watch::Sender<Size>,
    screen: Mutex<Screen>,
}

#[derive(Default)]
struct Screen {
    emulator: Option<ghostty::Emulator>,
    frame: Option<Arc<Frame>>,
}

pub(super) struct Pty {
    pub(super) master: Arc<AsyncFd<OwnedFd>>,
    input: mpsc::Receiver<Vec<u8>>,
    size: watch::Receiver<Size>,
}

impl Session {
    pub(super) fn new() -> Self {
        let (input, input_reader) = mpsc::channel(128);
        let (size, _) = watch::channel(Size {
            cols: 80,
            rows: 24,
            cell_width: 8,
            cell_height: 16,
        });
        Self {
            input,
            input_reader: Mutex::new(Some(input_reader)),
            size,
            screen: Mutex::default(),
        }
    }

    pub(super) fn attach(&self, command: &mut Command) -> Result<Pty> {
        let size = self.size.subscribe();
        let initial = *size.borrow();
        let emulator = ghostty::Emulator::new(initial)?;
        let input = lock(&self.input_reader)
            .take()
            .context("terminal already attached")?;
        let flags = OFlag::O_RDWR | OFlag::O_NOCTTY | OFlag::O_CLOEXEC;
        let master = posix_openpt(flags | OFlag::O_NONBLOCK).context("open pseudo-terminal")?;
        grantpt(&master)?;
        unlockpt(&master)?;
        let slave = open(ptsname_r(&master)?.as_str(), flags, Mode::empty())?;
        set_size(&master, initial)?;
        command
            .stdin(Stdio::from(slave.try_clone()?))
            .stdout(Stdio::from(slave.try_clone()?))
            .stderr(Stdio::from(slave))
            .env("TERM", "xterm-256color");
        super::in_new_session(command);
        // SAFETY: stdin is already connected to the slave before pre_exec runs.
        // The child owns a new session, so this gives it the controlling terminal.
        unsafe {
            command.pre_exec(|| {
                if libc::ioctl(libc::STDIN_FILENO, libc::TIOCSCTTY, 0) == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        // SAFETY: the descriptor is owned, stable for the registration lifetime and nonblocking.
        let master = Arc::new(
            unsafe { AsyncFd::register(OwnedFd::from(master)) }
                .map_err(|error| error.into_parts().1)?,
        );
        lock(&self.screen).emulator = Some(emulator);
        Ok(Pty {
            master,
            input,
            size,
        })
    }

    pub fn resize(&self, size: Size) {
        self.size.send_if_modified(|old| {
            let changed = *old != size;
            *old = size;
            changed
        });
    }

    pub fn scroll(&self, lines: isize) {
        self.update_screen(|term| term.scroll(lines));
    }

    pub fn frame(&self) -> Option<Arc<Frame>> {
        let mut screen = lock(&self.screen);
        if screen.frame.is_none() {
            screen.frame = screen.emulator.as_mut()?.frame().map(Arc::new);
        }
        screen.frame.clone()
    }

    pub fn clear(&self) {
        self.update_screen(|term| {
            // Clear the visible screen and saved lines without changing terminal modes.
            term.feed(b"\x1b[2J\x1b[3J");
        });
    }

    pub fn text(&self, text: &str) {
        self.send(text.as_bytes().to_vec());
    }

    pub fn key(&self, key: i32, codepoint: u32, mods: u16, repeat: bool) {
        if let Some(term) = &mut lock(&self.screen).emulator {
            self.send(term.key(key, codepoint, mods, repeat));
        }
    }

    pub fn paste(&self, text: &str) {
        if let Some(term) = &mut lock(&self.screen).emulator {
            self.send(term.paste(text));
        }
    }

    fn send(&self, bytes: Vec<u8>) {
        if !bytes.is_empty() {
            let _ = self.input.try_send(bytes);
        }
    }

    fn update_screen<T>(&self, f: impl FnOnce(&mut ghostty::Emulator) -> T) -> Option<T> {
        let mut screen = lock(&self.screen);
        screen.frame = None;
        screen.emulator.as_mut().map(f)
    }
}

pub(super) async fn drive(mut pty: Pty, run: Arc<Run>, on_change: OnChange) {
    let terminal = run
        .terminal
        .as_ref()
        .expect("only terminal runs have a PTY");
    if let Err(error) = exchange(&mut pty, terminal, &on_change).await {
        run.slot(0).output.push(
            output::Stream::Stderr,
            output::plain(format!("terminal I/O: {error}")),
        );
        on_change();
        run.cancel();
    }
}

async fn exchange(pty: &mut Pty, terminal: &Session, on_change: &OnChange) -> io::Result<()> {
    let mut bytes = [0; 8192];
    let mut pending = VecDeque::new();
    let initial = *pty.size.borrow();
    pending.extend(
        terminal
            .update_screen(|term| term.resize(initial))
            .unwrap_or_default(),
    );
    loop {
        tokio::select! {
            result = pty.master.async_io(Interest::READABLE, |fd| Ok(read(fd, &mut bytes)?)) => {
                match result {
                    Ok(0) => return Ok(()),
                    // Linux reports EIO on the master after the last slave closes.
                    Err(error) if error.raw_os_error() == Some(libc::EIO) => return Ok(()),
                    Err(error) => return Err(error),
                    Ok(count) => {
                        pending.extend(terminal.update_screen(|term| term.feed(&bytes[..count])).unwrap_or_default());
                        on_change();
                    }
                }
            }
            Some(input) = pty.input.recv(), if pending.len() < 8192 => pending.extend(input),
            result = pty.master.async_io(Interest::WRITABLE, |fd| Ok(write(fd, pending.as_slices().0)?)), if !pending.is_empty() => {
                match result {
                    Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                    Ok(count) => { pending.drain(..count); }
                    // Let the read side drain any final output from the closed slave.
                    Err(error) if error.raw_os_error() == Some(libc::EIO) => pending.clear(),
                    Err(error) => return Err(error),
                }
            }
            Ok(()) = pty.size.changed() => {
                let size = *pty.size.borrow_and_update();
                set_size(pty.master.get_ref(), size)?;
                pending.extend(terminal.update_screen(|term| term.resize(size)).unwrap_or_default());
                on_change();
            }
        }
    }
}

fn set_size(master: &impl AsRawFd, size: Size) -> io::Result<()> {
    let winsize = size.winsize();
    // SAFETY: winsize has the platform TIOCSWINSZ layout and the master is live.
    if unsafe { libc::ioctl(master.as_raw_fd(), libc::TIOCSWINSZ, &winsize) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

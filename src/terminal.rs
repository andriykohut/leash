//! The user's terminal while the picker is open.
//!
//! [`Terminal`] talks to `/dev/tty`, so it works whatever `leash`'s own input
//! and output are connected to. It draws on the alternate screen, which leaves
//! the command's output as it was, and gives the terminal back when dropped.
//! Leftovers may write to the same terminal at any time, so what is on the
//! screen lasts only until the next [`Terminal::draw`].

use std::env;
use std::fs::{File, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::mem::zeroed;
use std::os::fd::AsRawFd;

/// Switches to the alternate screen, hides the cursor and turns line wrapping
/// off, so that a character wider than one column cannot push the end of a
/// line onto the next.
const TAKE: &str = "\x1b[?1049h\x1b[?25l\x1b[?7l";

/// Undoes [`TAKE`].
const GIVE_BACK: &str = "\x1b[?7h\x1b[?25h\x1b[?1049l";

/// Used when the terminal does not know its size.
const DEFAULT_SIZE: (usize, usize) = (80, 24);

pub struct Terminal {
    tty: File,
    /// The settings to give back.
    before: libc::termios,
}

impl Terminal {
    /// Takes over the terminal and throws away keys typed before. `None`, with
    /// the terminal left as it was, when there is none to ask on: `leash` has
    /// no controlling terminal or runs in the background, or `TERM` is unset,
    /// empty or `dumb`.
    pub fn open() -> Option<Terminal> {
        env::var_os("TERM").filter(|term| !term.is_empty() && term != "dumb")?;
        let tty = OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/tty")
            .ok()?;
        let fd = tty.as_raw_fd();
        // SAFETY: an all-zero termios is a valid value for tcgetattr to overwrite.
        let mut before: libc::termios = unsafe { zeroed() };
        // SAFETY: `fd` is open, and `before` is writable for the call.
        unsafe {
            // A background process that changes the settings is stopped.
            if libc::tcgetpgrp(fd) != libc::getpgrp() || libc::tcgetattr(fd, &mut before) != 0 {
                return None;
            }
        }
        let mut settings = before;
        // Without ISIG, Ctrl-C arrives as a key. As a signal it would also
        // reach the leftovers in the foreground process group.
        settings.c_lflag &= !(libc::ICANON | libc::ECHO | libc::ISIG | libc::IEXTEN);
        settings.c_iflag &= !libc::IXON;
        // A read returns what there is, after at most a tenth of a second.
        settings.c_cc[libc::VMIN] = 0;
        settings.c_cc[libc::VTIME] = 1;
        // SAFETY: `fd` is open, and `settings` is valid for the call.
        if unsafe { libc::tcsetattr(fd, libc::TCSAFLUSH, &settings) } != 0 {
            return None;
        }
        let mut terminal = Terminal { tty, before };
        terminal.tty.write_all(TAKE.as_bytes()).ok()?;
        Some(terminal)
    }

    /// The width and height in characters.
    pub fn size(&self) -> (usize, usize) {
        // SAFETY: an all-zero winsize is a valid value for ioctl to overwrite.
        let mut size: libc::winsize = unsafe { zeroed() };
        // SAFETY: the descriptor is open, and `size` is writable for the call.
        unsafe { libc::ioctl(self.tty.as_raw_fd(), libc::TIOCGWINSZ, &mut size) };
        match (size.ws_col, size.ws_row) {
            (0, _) | (_, 0) => DEFAULT_SIZE,
            (columns, rows) => (columns.into(), rows.into()),
        }
    }

    /// Shows `lines` from the top of the screen and blanks the rest. Lines that
    /// do not fit are left out. Fails when the terminal is gone.
    pub fn draw(&mut self, lines: &[String]) -> io::Result<()> {
        let (_, height) = self.size();
        let lines = lines
            .iter()
            .map(String::as_str)
            .chain(std::iter::repeat(""));
        let mut frame = String::new();
        for (row, line) in (1..=height).zip(lines) {
            // Erasing comes first: after a line as wide as the screen it would
            // take away the last character.
            frame += &format!("\x1b[{row};1H\x1b[K{line}");
        }
        self.tty.write_all(frame.as_bytes())
    }

    /// The bytes typed since the last call, waiting up to a tenth of a second
    /// for some. Empty if there were none or a signal arrived.
    pub fn read(&mut self) -> io::Result<Vec<u8>> {
        let mut bytes = [0; 256];
        match self.tty.read(&mut bytes) {
            Ok(n) => Ok(bytes[..n].to_vec()),
            Err(err) if err.kind() == ErrorKind::Interrupted => Ok(Vec::new()),
            Err(err) => Err(err),
        }
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        // Nothing can be done for a terminal that is gone.
        let _ = self.tty.write_all(GIVE_BACK.as_bytes());
        // SAFETY: the descriptor is open, and `before` is valid for the call.
        unsafe { libc::tcsetattr(self.tty.as_raw_fd(), libc::TCSAFLUSH, &self.before) };
    }
}

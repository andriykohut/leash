//! The user's terminal while the picker is open.
//!
//! [`Terminal`] talks to `/dev/tty`, so it works whatever `leash`'s own input
//! and output are connected to. It draws on the alternate screen, which leaves
//! the command's output as it was, and gives the terminal back when dropped.
//!
//! The leftovers share the terminal and may do anything to it at any time:
//! write to it, or change its settings, as a program does that restores on exit
//! what it found at its start. So the screen lasts only until the next
//! [`Terminal::draw`], and every read sets the terminal up again. No call waits
//! for the terminal without a limit, because one that is stalled, such as a lost
//! ssh connection, must not keep `leash` from cleaning up.

use std::env;
use std::fs::{File, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::mem::zeroed;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::ptr::null_mut;
use std::time::Duration;

/// Switches to the alternate screen, hides the cursor and turns line wrapping
/// off, so that a character wider than one column cannot push the end of a
/// line onto the next.
const TAKE_SCREEN: &str = "\x1b[?1049h\x1b[?25l\x1b[?7l";

/// Undoes [`TAKE_SCREEN`].
const GIVE_SCREEN_BACK: &str = "\x1b[?7h\x1b[?25h\x1b[?1049l";

/// How long a stalled terminal gets to take more of a frame. The next frame
/// replaces one that is cut short.
const FRAME_PATIENCE: Duration = Duration::from_millis(100);

/// How long a stalled terminal gets to take [`GIVE_SCREEN_BACK`], which nothing
/// makes up for if it is lost.
const RESTORE_PATIENCE: Duration = Duration::from_secs(1);

/// Used when the terminal does not know its size.
const DEFAULT_SIZE: (usize, usize) = (80, 24);

const CTRL_C: u8 = 0x03;

const CTRL_BACKSLASH: u8 = 0x1c;

pub struct Terminal {
    tty: File,
    /// The settings to give back.
    before: libc::termios,
    /// The settings while the terminal is taken.
    taken: libc::termios,
    /// Whether the alternate screen is on.
    on_screen: bool,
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
            // Applies to this descriptor only, not to others' of the terminal.
            .custom_flags(libc::O_NONBLOCK)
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
        let mut taken = before;
        // Without ISIG, Ctrl-C arrives as a key. As a signal it would also
        // reach the leftovers in the foreground process group.
        taken.c_lflag &= !(libc::ICANON | libc::ECHO | libc::ISIG | libc::IEXTEN);
        taken.c_iflag &= !libc::IXON;
        taken.c_cc[libc::VMIN] = 1;
        taken.c_cc[libc::VTIME] = 0;
        let mut terminal = Terminal {
            tty,
            before,
            taken,
            on_screen: true,
        };
        terminal.apply(&taken);
        terminal.discard_input();
        if terminal.write(TAKE_SCREEN, FRAME_PATIENCE).is_err() {
            terminal.on_screen = false;
            return None;
        }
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
    /// do not fit are left out, and so is what a stalled terminal does not
    /// take. Fails when the terminal is gone.
    pub fn draw(&self, lines: &[String]) -> io::Result<()> {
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
        self.write(&frame, FRAME_PATIENCE)
    }

    /// The bytes typed since the last call, waiting up to `limit` for some.
    /// Empty if there were none or a signal arrived.
    pub fn read(&self, limit: Duration) -> io::Result<Vec<u8>> {
        self.apply(&self.taken);
        if !self.ready(Direction::Read, limit) {
            return Ok(Vec::new());
        }
        let mut bytes = [0; 256];
        match (&self.tty).read(&mut bytes) {
            Ok(n) => Ok(bytes[..n].to_vec()),
            Err(err) if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {
                Ok(Vec::new())
            }
            Err(err) => Err(err),
        }
    }

    /// Brings the command's output back on the screen but keeps the keyboard,
    /// so that Ctrl-C reaches only `leash`, through [`Terminal::interrupted`].
    pub fn leave_screen(&mut self) {
        if self.on_screen {
            self.on_screen = false;
            // Nothing can be done for a terminal that is gone.
            let _ = self.write(GIVE_SCREEN_BACK, RESTORE_PATIENCE);
        }
    }

    /// Whether Ctrl-C or Ctrl-\ was typed since the last call. Drops other keys.
    pub fn interrupted(&self) -> bool {
        self.read(Duration::ZERO)
            .is_ok_and(|typed| typed.contains(&CTRL_C) || typed.contains(&CTRL_BACKSLASH))
    }

    /// Writes `text`. Gives up on the rest, without an error, once the terminal
    /// takes nothing for as long as `patience` or a signal arrives meanwhile.
    fn write(&self, text: &str, patience: Duration) -> io::Result<()> {
        let mut rest = text.as_bytes();
        while !rest.is_empty() {
            match (&self.tty).write(rest) {
                Ok(n) => rest = &rest[n..],
                Err(err) if err.kind() == ErrorKind::Interrupted => {}
                Err(err) if err.kind() == ErrorKind::WouldBlock => {
                    if !self.ready(Direction::Write, patience) {
                        break;
                    }
                }
                Err(err) => return Err(err),
            }
        }
        Ok(())
    }

    /// Waits up to `limit` until the terminal has input or takes output. False
    /// if it does not, or if a signal arrived first.
    fn ready(&self, direction: Direction, limit: Duration) -> bool {
        let fd = self.tty.as_raw_fd();
        if fd as usize >= libc::FD_SETSIZE {
            return false;
        }
        let mut timeout = libc::timeval {
            tv_sec: limit.as_secs() as libc::time_t,
            tv_usec: limit.subsec_micros() as libc::suseconds_t,
        };
        // SAFETY: an all-zero fd_set is an empty one, `fd` is below FD_SETSIZE,
        // and every pointer is null or valid for the call. This is select
        // because poll on macOS does not support /dev/tty.
        unsafe {
            let mut set: libc::fd_set = zeroed();
            libc::FD_SET(fd, &mut set);
            let (read, write) = match direction {
                Direction::Read => (&raw mut set, null_mut()),
                Direction::Write => (null_mut(), &raw mut set),
            };
            libc::select(fd + 1, read, write, null_mut(), &mut timeout) > 0
        }
    }

    /// Changes the settings at once. Waiting for output to drain could take
    /// forever on a stalled terminal.
    fn apply(&self, settings: &libc::termios) {
        // SAFETY: the descriptor is open, and `settings` is valid for the call.
        unsafe { libc::tcsetattr(self.tty.as_raw_fd(), libc::TCSANOW, settings) };
    }

    fn discard_input(&self) {
        // SAFETY: tcflush takes no pointers.
        unsafe { libc::tcflush(self.tty.as_raw_fd(), libc::TCIFLUSH) };
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        self.leave_screen();
        self.discard_input();
        self.apply(&self.before);
    }
}

#[derive(Clone, Copy)]
enum Direction {
    Read,
    Write,
}

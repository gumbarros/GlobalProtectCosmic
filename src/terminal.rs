//! Small, line-oriented Linux terminal for interactive gpclient commands.
use cosmic::iced::keyboard::{Event, Key, key::Named};
use nix::{
    fcntl::{FcntlArg, FdFlag, OFlag, fcntl},
    libc,
    pty::{Winsize, openpty},
    unistd::setsid,
};
use std::{
    fmt,
    fs::File,
    io::{self, Read, Write},
    os::unix::process::CommandExt,
    process::{Child, Command, ExitStatus},
};

// Messages can appear in Iced diagnostics. Never format typed characters.
#[derive(Clone)]
pub struct Input(String);
impl fmt::Debug for Input {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Terminal input")
    }
}
impl Input {
    #[cfg(test)]
    pub fn test(value: &str) -> Self {
        Self(value.into())
    }
    pub fn key(event: Event) -> Option<Self> {
        let Event::KeyPressed {
            key,
            text,
            modifiers,
            ..
        } = event
        else {
            return None;
        };
        if modifiers.logo() {
            return None;
        }
        let bytes = match key {
            Key::Named(Named::Tab | Named::F6) => return None,
            Key::Named(Named::Enter) => "\r",
            Key::Named(Named::Backspace) => "\x7f",
            Key::Named(Named::Escape) => "\x1b",
            Key::Named(Named::ArrowUp) => "\x1b[A",
            Key::Named(Named::ArrowDown) => "\x1b[B",
            Key::Named(Named::ArrowRight) => "\x1b[C",
            Key::Named(Named::ArrowLeft) => "\x1b[D",
            Key::Character(ref c) if modifiers.control() && !modifiers.alt() => match c.as_str() {
                "c" => "\x03",
                "d" => "\x04",
                "u" => "\x15",
                _ => return None,
            },
            _ => text.as_deref()?,
        };
        Some(Self(bytes.to_owned()))
    }
}

pub struct Terminal {
    master: File,
    child: Child,
    output: Vec<u8>,
    // Keep earlier output for the console while parsing only the latest menu frame.
    frame_start: usize,
    pub menu: Option<crate::gateway::Menu>,
    paging: bool,
    submitted: bool,
}
impl Terminal {
    pub fn spawn(command: &mut Command) -> io::Result<Self> {
        let pair = openpty(
            Some(&Winsize {
                ws_row: 24,
                ws_col: 80,
                ws_xpixel: 0,
                ws_ypixel: 0,
            }),
            None,
        )?;
        for fd in [&pair.master, &pair.slave] {
            fcntl(fd, FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC))?;
        }
        fcntl(&pair.master, FcntlArg::F_SETFL(OFlag::O_NONBLOCK))?;
        command
            .env("TERM", "dumb")
            .env("NO_COLOR", "1")
            .stdin(pair.slave.try_clone()?)
            .stdout(pair.slave.try_clone()?)
            .stderr(pair.slave);
        // SAFETY: after fork only async-signal-safe system calls are used.
        // stdin is already the slave. sudo opens /dev/tty on this session.
        unsafe {
            command.pre_exec(|| {
                setsid()?;
                if libc::ioctl(0, libc::TIOCSCTTY, 0) < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        Ok(Self {
            master: pair.master.into(),
            child: command.spawn()?,
            output: Vec::new(),
            frame_start: 0,
            menu: None,
            paging: false,
            submitted: false,
        })
    }
    pub fn read_menu(&mut self) {
        if self.submitted || self.menu.is_some() {
            return;
        }
        if self.paging && !self.output.ends_with(b"\x1b[?25h") {
            return;
        }
        let frame = self.plain_text(false);
        if let Some(menu) = crate::gateway::Menu::parse(&frame, self.paging) {
            self.menu = Some(menu);
            self.paging = false;
        }
    }
    pub fn page(&mut self, next: bool) -> io::Result<()> {
        let Some(menu) = &self.menu else {
            return Ok(());
        };
        if (next && !menu.next) || (!next && !menu.previous) {
            return Ok(());
        }
        self.master
            .write_all(if next { b"\x1b[6~" } else { b"\x1b[5~" })?;
        self.menu = None;
        self.frame_start = self.output.len();
        self.paging = true;
        Ok(())
    }
    pub fn choose(&mut self, index: usize) -> io::Result<()> {
        if let Some(keys) = self.menu.as_ref().and_then(|m| m.selection(index)) {
            self.master.write_all(keys.as_bytes())?;
            self.menu = None;
            self.submitted = true;
            self.frame_start = self.output.len();
        }
        Ok(())
    }
    pub fn send(&mut self, input: Input) -> io::Result<()> {
        // Do not send type-ahead before the first prompt is displayed.
        if self.output.len() == self.frame_start || self.menu.is_some() || self.paging {
            return Ok(());
        }
        self.master.write_all(input.0.as_bytes())
    }
    pub fn cancel(self) -> std::thread::JoinHandle<io::Result<ExitStatus>> {
        let Self {
            mut master,
            mut child,
            ..
        } = self;
        let _ = master.write_all(b"\x03");
        drop(master); // hang up the foreground session
        std::thread::spawn(move || child.wait())
    }
    pub fn poll(&mut self) -> io::Result<Option<ExitStatus>> {
        let status = self.child.try_wait()?;
        let mut buf = [0; 4096];
        // Bound work per frame, even while a command is noisy.
        for _ in 0..16 {
            match self.master.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => self.output.extend_from_slice(&buf[..n]),
                Err(e)
                    if e.kind() == io::ErrorKind::WouldBlock
                        || e.raw_os_error() == Some(libc::EIO) =>
                {
                    break;
                }
                Err(e) => return Err(e),
            }
        }
        if self.output.len() > 16384 {
            let removed = self.output.len() - 16384;
            self.frame_start = self.frame_start.saturating_sub(removed);
            self.output.drain(..removed);
        }
        Ok(status)
    }
    pub fn transcript(&self) -> String {
        self.plain_text(true)
    }
    fn plain_text(&self, overwrite: bool) -> String {
        let mut out = String::new();
        let start = if overwrite { 0 } else { self.frame_start };
        let data = String::from_utf8_lossy(&self.output[start..]);
        let mut chars = data.chars().peekable();
        let mut line = 0;
        while let Some(c) = chars.next() {
            match c {
                '\x1b' if chars.next() == Some('[') => {
                    for code in chars.by_ref() {
                        if ('@'..='~').contains(&code) {
                            break;
                        }
                    }
                }
                '\r' if overwrite && chars.peek().is_some_and(|c| *c != '\n') => out.truncate(line),
                '\n' => {
                    out.push(c);
                    line = out.len();
                }
                '\x08' if out.len() > line => {
                    out.pop();
                }
                '\t' => out.push_str("    "),
                _ if !c.is_control() => out.push(c),
                _ => {}
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn gateway_prompt_round_trip() {
        let mut term=Terminal::spawn(Command::new("/bin/sh").args(["-c",r#"
            stty raw -echo
            printf '\033[?25l? Which gateway do you want to connect to? \r\n\033[36m>\033[0m London (lon.example)\r\nv Paris (par.example)\r\n↑↓ to move, enter to select, type to filter\r\033[?25h'
            test "$(dd bs=1 count=4 2>/dev/null)" = "$(printf '\033[6~')" || exit 1
            printf '\033[?25l\r\n^ Paris (par.example)\033[K\r\n> Tokyo (tyo.example)\033[K\r\n\r\033[?25h'
            test "$(dd bs=1 count=2 2>/dev/null)" = "$(printf 'k\r')"
        "#])).unwrap();
        let mut pages = 0;
        for _ in 0..200 {
            if let Some(status) = term.poll().unwrap() {
                assert!(status.success());
                assert_eq!(pages, 2);
                assert!(term.transcript().contains("London"));
                return;
            }
            term.read_menu();
            if let Some(menu) = &term.menu {
                if pages == 0 {
                    assert_eq!(menu.entries[0].address, "lon.example");
                    term.page(true).unwrap();
                } else {
                    assert_eq!(menu.entries[0].address, "par.example");
                    term.choose(0).unwrap();
                }
                pages += 1;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        term.cancel();
        panic!("timed out waiting for gateway selection");
    }
    #[test]
    fn cancel_hangs_up_a_waiting_prompt() {
        let mut term =
            Terminal::spawn(Command::new("/bin/sh").args(["-c", "printf Ready; read -r reply"]))
                .unwrap();
        for _ in 0..200 {
            assert!(term.poll().unwrap().is_none());
            if term.transcript() == "Ready" {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(term.transcript(), "Ready");
        let waiter = term.cancel();
        for _ in 0..200 {
            if waiter.is_finished() {
                assert!(!waiter.join().unwrap().unwrap().success());
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("child kept running after cancellation");
    }

    #[test]
    fn interactive_tty_hides_secret_and_streams_output() {
        let mut term=Terminal::spawn(Command::new("/bin/sh").args(["-c",
            r#"test -t 0 && test -t 1 && stty -echo && printf 'Password: ' >/dev/tty && read -r answer </dev/tty && test "$answer" = example && printf '\n\033[32mAccepted\033[0m\n'"#])).unwrap();
        let mut sent = false;
        for _ in 0..200 {
            let status = term.poll().unwrap();
            let output = term.transcript();
            assert!(!output.contains("example"));
            if !sent && output.contains("Password:") {
                term.send(Input("example\r".into())).unwrap();
                sent = true;
            }
            if let Some(status) = status {
                assert!(status.success(), "{output}");
                assert_eq!(output, "Password: \nAccepted\n");
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        term.cancel();
        panic!("prompt timed out");
    }
}

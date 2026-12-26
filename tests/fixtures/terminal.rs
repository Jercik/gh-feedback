use anyhow::{Result, bail};
use nix::errno::Errno;
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use nix::pty::{Winsize, openpty};
use rustix::io::{FdFlags, fcntl_setfd};
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::AsFd;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

pub struct Edit {
    pub keys: &'static [u8],
    pub text: &'static str,
}

pub const EDIT_REPLY: Edit = Edit {
    keys: b"noed\x1b[D\x1b[Dt\x1b[H\x1b[3~N\x1b[F!\x0c\r\x04",
    text: "Noted!",
};

fn terminal_transcript(mut master: File, keys: &[u8]) -> Result<String> {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut data = Vec::new();
    let mut sent = false;
    let mut buf = [0; 1024];
    // Rustyline enables bracketed paste after entering raw mode.
    let ready = b"\x1b[?2004h";
    loop {
        let mut fds = [PollFd::new(master.as_fd(), PollFlags::POLLIN)];
        let timeout = PollTimeout::try_from(deadline.saturating_duration_since(Instant::now()))?;
        match poll(&mut fds, timeout) {
            Ok(0) => bail!("terminal timed out: {:?}", String::from_utf8_lossy(&data)),
            Err(Errno::EINTR) => continue,
            Err(e) => return Err(e.into()),
            Ok(_) => {}
        }
        // On macOS, unread redraws can block terminal restoration in TCSADRAIN.
        match master.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => data.extend_from_slice(&buf[..n]),
            Err(e) if e.raw_os_error() == Some(Errno::EIO as i32) => break,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        }
        if !sent && data.windows(ready.len()).any(|bytes| bytes == ready) {
            master.write_all(keys)?;
            sent = true;
        }
    }
    Ok(String::from_utf8(data)?)
}

pub fn run(mut command: Command, keys: &[u8]) -> Result<(Output, String)> {
    let size = Winsize {
        ws_row: 24,
        ws_col: 80,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    let pty = openpty(&size, None)?;
    fcntl_setfd(&pty.master, FdFlags::CLOEXEC)?;
    fcntl_setfd(&pty.slave, FdFlags::CLOEXEC)?;
    let mut child = command
        .env("TERM", "xterm-256color")
        .stdin(pty.slave.try_clone()?)
        .stdout(Stdio::piped())
        .stderr(pty.slave)
        .spawn()?;
    drop(command);
    let transcript = terminal_transcript(pty.master.into(), keys);
    if transcript.is_err() {
        child.kill()?;
    }
    let output = super::finish(child)?;
    Ok((output, transcript?))
}

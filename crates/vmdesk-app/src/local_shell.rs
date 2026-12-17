//! A shell on this computer, on a local pty, for the built-in terminal.

use std::ffi::OsStr;
use std::path::Path;
use std::time::Duration;

use anyhow::Context as _;
use pty_process::{OwnedReadPty, OwnedWritePty, Size};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::process::Child;

/// How long to wait for output still on its way once the shell itself has exited.
const DRAIN: Duration = Duration::from_millis(50);

/// Starts `shell` in `dir` on a pty of `cols` × `rows` cells. Dropping both halves hangs the
/// pty up, which ends the shell as closing a terminal window does.
pub fn open(
    shell: &OsStr,
    dir: Option<&Path>,
    cols: u16,
    rows: u16,
) -> anyhow::Result<(LocalReader, LocalWriter)> {
    let (pty, pts) = pty_process::open().context("opening a pty")?;
    pty.resize(Size::new(rows, cols))?;
    let mut cmd = pty_process::Command::new(shell)
        .env("TERM", "xterm-256color")
        .env("COLORTERM", "truecolor")
        .env("TERM_PROGRAM", "vmdesk");
    for name in crate::gpu::added_env() {
        cmd = cmd.env_remove(name);
    }
    if let Some(dir) = dir {
        cmd = cmd.current_dir(dir);
    }
    let child = cmd
        .spawn(pts)
        .with_context(|| format!("starting {}", shell.display()))?;
    let (reader, writer) = pty.into_split();
    Ok((
        LocalReader {
            pty: reader,
            child,
            exited: false,
        },
        LocalWriter { pty: writer },
    ))
}

/// The shell's output.
pub struct LocalReader {
    pty: OwnedReadPty,
    child: Child,
    exited: bool,
}

impl LocalReader {
    /// Reads output. `0` means the shell exited, even if a job it left behind still holds
    /// the pty open.
    pub async fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if !self.exited {
            tokio::select! {
                biased;
                read = self.pty.read(buf) => return end_of_output(read),
                _ = self.child.wait() => self.exited = true,
            }
        }
        tokio::time::timeout(DRAIN, self.pty.read(buf))
            .await
            .map_or(Ok(0), end_of_output)
    }
}

/// Linux reports a pty whose last user has gone as `EIO`, not as end of file.
fn end_of_output(read: std::io::Result<usize>) -> std::io::Result<usize> {
    const EIO: i32 = 5;
    match read {
        Err(e) if e.raw_os_error() == Some(EIO) => Ok(0),
        read => read,
    }
}

/// The shell's input and window size.
pub struct LocalWriter {
    pty: OwnedWritePty,
}

impl LocalWriter {
    pub async fn write(&mut self, data: &[u8]) -> std::io::Result<()> {
        self.pty.write_all(data).await
    }

    pub fn resize(&self, cols: u16, rows: u16) -> anyhow::Result<()> {
        Ok(self.pty.resize(Size::new(rows, cols))?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMIT: Duration = Duration::from_secs(10);

    async fn read_to_end(reader: &mut LocalReader) -> String {
        let (mut out, mut buf) = (Vec::new(), vec![0; 4096]);
        loop {
            let n = tokio::time::timeout(LIMIT, reader.read(&mut buf))
                .await
                .expect("the shell to end")
                .unwrap();
            if n == 0 {
                return String::from_utf8_lossy(&out).into_owned();
            }
            out.extend_from_slice(&buf[..n]);
        }
    }

    #[tokio::test]
    async fn a_shell_runs_on_a_terminal_of_the_asked_size() {
        let (mut reader, mut writer) =
            open(OsStr::new("/bin/sh"), Some(Path::new("/")), 101, 37).unwrap();
        writer
            .write(b"stty size; pwd; echo term=$TERM; exit\n")
            .await
            .unwrap();
        let out = read_to_end(&mut reader).await;
        assert!(out.contains("37 101"), "{out}");
        assert!(out.contains("term=xterm-256color"), "{out}");
    }

    #[tokio::test]
    async fn exit_ends_the_shell_though_a_job_still_holds_the_terminal() {
        let (mut reader, mut writer) = open(OsStr::new("/bin/sh"), None, 80, 24).unwrap();
        writer
            .write(b"(trap '' HUP; sleep 15) & echo started; exit\n")
            .await
            .unwrap();
        assert!(read_to_end(&mut reader).await.contains("started"));
    }

    /// Closing one pane ends its shell, though another shell was started while it was open.
    #[tokio::test]
    async fn closing_the_pty_ends_the_shell() {
        let first = open(OsStr::new("/bin/sh"), None, 80, 24).unwrap();
        let _second = open(OsStr::new("/bin/sh"), None, 80, 24).unwrap();
        let pid = first.0.child.id().unwrap();
        let running = || {
            std::fs::read_to_string(format!("/proc/{pid}/stat"))
                .is_ok_and(|stat| !stat.contains(") Z "))
        };
        assert!(running());
        drop(first);
        let start = std::time::Instant::now();
        while running() {
            assert!(start.elapsed() < LIMIT, "the shell is still running");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// The same terminal core as a VM's shells: libghostty-vt parses the output.
    #[tokio::test]
    async fn output_is_drawn_by_libghostty() {
        let (mut reader, mut writer) = open(OsStr::new("/bin/sh"), None, 80, 24).unwrap();
        writer
            .write(b"printf '\\033[2J\\033[5;1H\\033[31mred\\033[0m\\n'; exit\n")
            .await
            .unwrap();
        let out = read_to_end(&mut reader).await;
        let mut terminal = vmdesk_terminal::Terminal::new(80, 24).unwrap();
        terminal.write(out.as_bytes());
        let mut state = vmdesk_terminal::RenderState::new().unwrap();
        state.update(&terminal);
        let frame = state.frame();
        let text: String = frame.rows[4][..3].iter().map(|c| c.text.as_str()).collect();
        assert_eq!(text, "red", "the cursor was moved to row 5");
        assert!(frame.rows[4][0].fg.is_some(), "and the colour applied");
    }

    #[test]
    fn a_missing_shell_says_so() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let err = rt.block_on(async { open(OsStr::new("/no/such/shell"), None, 80, 24).err() });
        assert!(format!("{:#}", err.unwrap()).contains("/no/such/shell"));
    }
}

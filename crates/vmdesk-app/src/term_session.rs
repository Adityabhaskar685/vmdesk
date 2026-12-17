//! The live terminal behind one embedded terminal tab.
//!
//! A task on the tokio runtime owns the pty, over SSH or local. It reads output into a libghostty-vt
//! [`Terminal`] that the GPUI view locks to draw, and writes the bytes the view encodes
//! back to the pty. Parsing a flood of output can take a whole core, so it never runs on
//! the UI thread.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use vmdesk_terminal::Terminal;
use vmdesk_transport::{ShellReader, ShellWriter, Transport};

use crate::backend::{Backend, Place};
use crate::local_shell::{self, LocalReader, LocalWriter};

/// The terminal a view and its pump share. The view locks it briefly to draw and to apply
/// input; the pump locks it while it parses output.
pub type SharedTerm = Arc<Mutex<Terminal>>;

/// What the view needs to hear about. Output itself goes straight into the shared grid.
pub enum TermEvent {
    /// The grid changed. Sent at most once until the view takes it.
    Redraw,
    /// `None` once the shell is live; otherwise what's happening, such as "Connecting…".
    Status(Option<String>),
    /// The session is over.
    Closed(Ended),
}

/// How a session ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ended {
    /// The shell exited on its own, as after `exit` or Ctrl+D: its pane closes.
    Exited,
    /// The connection failed or dropped; the string is why, for the user.
    Lost(String),
}

/// What the view sends to the pty.
pub enum Input {
    Bytes(Vec<u8>),
    Resize {
        cols: u16,
        rows: u16,
        cell_width: u16,
        cell_height: u16,
    },
}

/// A running shell. Dropping it stops the pump and closes the pty.
pub struct TerminalSession {
    pub events: async_channel::Receiver<TermEvent>,
    /// Cleared by the view once it has redrawn, so the next change sends `Redraw` again.
    pub dirty: Arc<AtomicBool>,
    input: async_channel::Sender<Input>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for TerminalSession {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl TerminalSession {
    /// Starts connecting in the background. `term` must be the terminal the view draws.
    pub fn start(backend: &Backend, place: Place, term: &SharedTerm) -> Self {
        let (events_tx, events) = async_channel::unbounded();
        let (input, input_rx) = async_channel::unbounded();
        let dirty = Arc::new(AtomicBool::new(false));
        let task = backend.handle().spawn(run(
            backend.clone(),
            place,
            term.clone(),
            events_tx,
            input_rx,
            dirty.clone(),
        ));
        Self {
            events,
            dirty,
            input,
            task,
        }
    }

    /// Sends already-encoded input bytes to the pty.
    pub fn send(&self, bytes: Vec<u8>) {
        if !bytes.is_empty() {
            let _ = self.input.try_send(Input::Bytes(bytes));
        }
    }

    /// Tells the pty its new size, and resizes the local grid to match.
    pub fn resize(&self, cols: u16, rows: u16, cell_width: u16, cell_height: u16) {
        let _ = self.input.try_send(Input::Resize {
            cols,
            rows,
            cell_width,
            cell_height,
        });
    }
}

/// The shell's output, over SSH or from a local pty.
enum Reader {
    Ssh(ShellReader),
    Local(LocalReader),
}

impl Reader {
    /// `0` means the shell closed.
    async fn read(&mut self, buf: &mut [u8]) -> anyhow::Result<usize> {
        Ok(match self {
            Self::Ssh(reader) => reader.read(buf).await?,
            Self::Local(reader) => reader.read(buf).await?,
        })
    }
}

/// The shell's input and window size.
enum Writer {
    Ssh(ShellWriter),
    Local(LocalWriter),
}

impl Writer {
    async fn write(&mut self, bytes: &[u8]) -> anyhow::Result<()> {
        match self {
            Self::Ssh(writer) => writer.write(bytes).await?,
            // This fails only once the shell has gone, which the reader reports as its exit.
            Self::Local(writer) => {
                if let Err(e) = writer.write(bytes).await {
                    tracing::debug!(error = %e, "writing to a local shell");
                }
            }
        }
        Ok(())
    }

    async fn resize(&self, cols: u16, rows: u16) -> anyhow::Result<()> {
        match self {
            Self::Ssh(writer) => writer.resize(cols, rows, 0, 0).await?,
            Self::Local(writer) => writer.resize(cols, rows)?,
        }
        Ok(())
    }
}

/// A live shell, and for one on a VM the connection it runs over.
struct Opened {
    name: String,
    reader: Reader,
    writer: Writer,
    transport: Option<Transport>,
}

impl Opened {
    async fn close(self) {
        if let Writer::Ssh(writer) = &self.writer {
            writer.close().await;
        }
        if let Some(transport) = &self.transport {
            transport.close_all().await;
        }
    }
}

async fn open(backend: &Backend, place: Place, cols: u16, rows: u16) -> anyhow::Result<Opened> {
    let vm = match place {
        Place::Local => {
            let home = dirs::home_dir();
            let (reader, writer) =
                local_shell::open(&backend.local_shell, home.as_deref(), cols, rows)?;
            return Ok(Opened {
                name: "this computer".to_owned(),
                reader: Reader::Local(reader),
                writer: Writer::Local(writer),
                transport: None,
            });
        }
        Place::Vm(vm) => vm,
    };
    let (target, transport, session) = crate::backend::connect(&backend.db, vm).await?;
    match session.open_shell(cols, rows).await {
        Ok(shell) => {
            let (reader, writer) = shell.split();
            Ok(Opened {
                name: target.name,
                reader: Reader::Ssh(reader),
                writer: Writer::Ssh(writer),
                transport: Some(transport),
            })
        }
        Err(e) => {
            transport.close_all().await;
            Err(e.into())
        }
    }
}

async fn run(
    backend: Backend,
    place: Place,
    term: SharedTerm,
    events: async_channel::Sender<TermEvent>,
    input: async_channel::Receiver<Input>,
    dirty: Arc<AtomicBool>,
) {
    let _ = events.try_send(TermEvent::Status(Some("Connecting…".into())));
    let (cols, rows) = {
        let terminal = term.lock().unwrap();
        (terminal.cols(), terminal.rows())
    };
    let mut shell = match open(&backend, place, cols, rows).await {
        Ok(shell) => shell,
        Err(e) => {
            let _ = events.try_send(TermEvent::Status(Some("Not connected".into())));
            let _ = events.try_send(TermEvent::Closed(Ended::Lost(format!("{e:#}"))));
            return;
        }
    };
    // The pty is live; the view can stop showing "Connecting…".
    if events.try_send(TermEvent::Status(None)).is_err() {
        shell.close().await;
        return;
    }
    tracing::info!(on = %shell.name, "terminal shell opened");

    // Side by side, so a write waiting for the shell to read never stops its output being
    // read: the shell may be waiting for that before it reads on.
    let ended = tokio::select! {
        ended = pump_output(&mut shell.reader, &term, &dirty, &events) => ended,
        ended = pump_input(&mut shell.writer, &term, &input) => ended,
    };
    let ended = ended.unwrap_or_else(|| Ended::Lost("disconnected".to_owned()));
    tracing::info!(on = %shell.name, ?ended, "terminal shell ended");
    shell.close().await;
    let _ = events.try_send(TermEvent::Closed(ended));
}

/// Feeds the shell's output to the terminal until it ends. `None` when the view went away.
async fn pump_output(
    reader: &mut Reader,
    term: &SharedTerm,
    dirty: &AtomicBool,
    events: &async_channel::Sender<TermEvent>,
) -> Option<Ended> {
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        match reader.read(&mut buf).await {
            Ok(0) => return Some(Ended::Exited),
            Ok(n) => {
                term.lock().unwrap().write(&buf[..n]);
                if !changed(dirty, events) {
                    return None;
                }
            }
            Err(e) => return Some(Ended::Lost(format!("{e:#}"))),
        }
    }
}

/// Sends the view's input to the shell until that fails. `None` when the view went away.
async fn pump_input(
    writer: &mut Writer,
    term: &SharedTerm,
    input: &async_channel::Receiver<Input>,
) -> Option<Ended> {
    while let Ok(message) = input.recv().await {
        let sent = match message {
            Input::Bytes(bytes) => writer.write(&bytes).await,
            Input::Resize {
                cols,
                rows,
                cell_width,
                cell_height,
            } => {
                term.lock().unwrap().resize(
                    cols,
                    rows,
                    u32::from(cell_width),
                    u32::from(cell_height),
                );
                writer.resize(cols, rows).await
            }
        };
        if let Err(e) = sent {
            return Some(Ended::Lost(format!("{e:#}")));
        }
    }
    None
}

/// Tells the view to redraw, at most once until it takes the previous request.
fn changed(dirty: &AtomicBool, events: &async_channel::Sender<TermEvent>) -> bool {
    if dirty.swap(true, Ordering::AcqRel) {
        return !events.is_closed();
    }
    events.try_send(TermEvent::Redraw).is_ok()
}

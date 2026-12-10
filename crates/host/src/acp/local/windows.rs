//! The adapter's ends on Windows: its tool's named pipe, the console's events that end it, and
//! the job that ends the agent's processes with it.

#![expect(
    unsafe_code,
    reason = "a job that ends the agent's processes with the adapter is Windows' API alone"
)]

use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle};
use std::path::PathBuf;

use tokio::io::{ReadHalf, WriteHalf};
use tokio::net::windows::named_pipe::NamedPipeServer;
use tokio::signal::windows::{CtrlBreak, CtrlC, CtrlClose, CtrlShutdown};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectExtendedLimitInformation, SetInformationJobObject,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

use super::super::{Agent, Error};
use crate::ipc::{Instance, private_pipe, users_client};

/// Where the adapter reads one of the tool's calls, and answers it.
pub(in crate::acp) type ToolRead = ReadHalf<NamedPipeServer>;
pub(in crate::acp) type ToolWrite = WriteHalf<NamedPipeServer>;

/// Random bytes in the tool's pipe's name, so that no other program guesses it first.
const NAME_BYTES: usize = 16;

/// The name of the tool's pipe: `\\.\pipe\LOCAL\edualc-<agent>-<pid>-<32 hex>`, in this logon
/// session's namespace.
#[derive(Debug)]
pub(in crate::acp) struct Own {
    tool: PathBuf,
}

impl Own {
    pub(in crate::acp) fn make(agent: Agent) -> Result<Self, Error> {
        let mut random = [0u8; NAME_BYTES];
        getrandom::fill(&mut random).map_err(|error| Error::Folder(error.into()))?;
        let hex: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
        let tool = PathBuf::from(format!(
            r"\\.\pipe\LOCAL\edualc-{agent}-{}-{hex}",
            std::process::id()
        ));
        Ok(Self { tool })
    }

    /// Returns where the tool reaches the adapter.
    pub(in crate::acp) fn tool(&self) -> PathBuf {
        self.tool.clone()
    }
}

/// Where the tool's calls come in.
#[derive(Debug)]
pub(in crate::acp) struct ToolListener(PrivatePipe);

impl ToolListener {
    /// Opens the tool's pipe.
    ///
    /// # Panics
    ///
    /// Outside a tokio runtime.
    pub(in crate::acp) fn bind(own: &Own) -> Result<Self, Error> {
        let pipe = own.tool.to_string_lossy().into_owned();
        PrivatePipe::open(pipe).map(Self).map_err(Error::ToolPipe)
    }

    /// Waits for the tool's next call, from a process of yours. Cancelled, it loses no call.
    pub(in crate::acp) async fn accept(&self) -> std::io::Result<(ToolRead, ToolWrite)> {
        let (connected, _pid) = self.0.accept().await?;
        Ok(tokio::io::split(connected))
    }
}

/// Connections a pipe took and hasn't handed on yet.
const TAKEN: usize = 8;

/// A pipe only you may open, and that refuses other machines, taking connections in a task of
/// its own: the next instance is made before one is handed on, so that a process coming
/// meanwhile finds the pipe busy for a moment, never gone. Dropped, it stops taking them.
#[derive(Debug)]
pub(in crate::acp) struct PrivatePipe {
    taken: async_channel::Receiver<std::io::Result<(NamedPipeServer, u32)>>,
    _stop: tokio::sync::oneshot::Sender<()>,
}

impl PrivatePipe {
    /// Makes the pipe named `pipe` (`\\.\pipe\…`) and starts taking connections.
    ///
    /// # Errors
    ///
    /// Where another process made the pipe first.
    ///
    /// # Panics
    ///
    /// Outside a tokio runtime.
    pub(in crate::acp) fn open(pipe: String) -> Result<Self, crate::ipc::Error> {
        let first = private_pipe(&pipe, Instance::First)?;
        let (taking, taken) = async_channel::bounded(TAKEN);
        let (stop, stopped) = tokio::sync::oneshot::channel();
        tokio::spawn(take(pipe, first, taking, stopped));
        Ok(Self { taken, _stop: stop })
    }

    /// Waits for the next connection from a process of yours, and returns it with that
    /// process's pid. Cancelled, it loses no connection.
    ///
    /// # Errors
    ///
    /// The connection's, or [`std::io::ErrorKind::Other`] wrapping why a process wasn't let in
    /// or the pipe's next instance wasn't made.
    pub(in crate::acp) async fn accept(&self) -> std::io::Result<(NamedPipeServer, u32)> {
        self.taken
            .recv()
            .await
            .map_err(|_stopped| std::io::Error::from(std::io::ErrorKind::BrokenPipe))?
    }
}

/// Takes each connection on `waiting`, and hands it on with the pid of the process of yours
/// that made it, until the pipe is dropped or its next instance can't be made.
async fn take(
    pipe: String,
    mut waiting: NamedPipeServer,
    taking: async_channel::Sender<std::io::Result<(NamedPipeServer, u32)>>,
    mut stopped: tokio::sync::oneshot::Receiver<()>,
) {
    loop {
        let connected = tokio::select! {
            _ = &mut stopped => return,
            connected = waiting.connect() => connected,
        };
        let next = match private_pipe(&pipe, Instance::Next) {
            Ok(next) => next,
            Err(error) => {
                if taking
                    .send(Err(std::io::Error::other(error)))
                    .await
                    .is_err()
                {
                    tracing::debug!("a pipe's listener went before its error");
                }
                return;
            }
        };
        let peer = std::mem::replace(&mut waiting, next);
        let taken = connected.and_then(|()| {
            users_client(&peer)
                .map(|pid| (peer, pid))
                .map_err(std::io::Error::other)
        });
        if taking.send(taken).await.is_err() {
            return;
        }
    }
}

/// The console's events that end the adapter: Ctrl+C or Ctrl+Break, its console closing, the
/// system shutting down.
#[derive(Debug)]
pub(in crate::acp) struct Ending {
    interrupt: CtrlC,
    stop: CtrlBreak,
    close: CtrlClose,
    shutdown: CtrlShutdown,
}

impl Ending {
    pub(in crate::acp) fn listen() -> std::io::Result<Self> {
        Ok(Self {
            interrupt: tokio::signal::windows::ctrl_c()?,
            stop: tokio::signal::windows::ctrl_break()?,
            close: tokio::signal::windows::ctrl_close()?,
            shutdown: tokio::signal::windows::ctrl_shutdown()?,
        })
    }

    pub(in crate::acp) async fn told(&mut self) {
        tokio::select! {
            _ = self.interrupt.recv() => {}
            _ = self.stop.recv() => {}
            _ = self.close.recv() => {}
            _ = self.shutdown.recv() => {}
        }
    }
}

/// The job the adapter runs in, with every process the agent starts: until it is released,
/// the adapter's end, killed or not, ends them all. An agent such as opencode or Cursor's CLI
/// runs as a script that starts Node, which killing the script alone would leave running.
#[derive(Debug)]
pub(in crate::acp) struct Contained {
    job: OwnedHandle,
}

impl Contained {
    /// Puts the adapter in a job of its own, before it starts the agent, which then starts in it.
    pub(in crate::acp) fn agents() -> std::io::Result<Self> {
        // SAFETY: no attributes and no name are asked for.
        let raw = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if raw.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: CreateJobObjectW opened it for us, and nothing else owns it.
        let job = Self {
            job: unsafe { OwnedHandle::from_raw_handle(raw) },
        };
        job.limit(JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE)?;
        // SAFETY: both handles are open: the job's, and this process's pseudo-handle.
        if unsafe { AssignProcessToJobObject(job.job.as_raw_handle(), GetCurrentProcess()) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(job)
    }

    /// Lets what the agent started outlive the adapter, for an agent that ended by itself: a
    /// server it left running on purpose stays, as it would after a terminal's session.
    pub(in crate::acp) fn release(self) -> std::io::Result<()> {
        self.limit(0)
    }

    fn limit(&self, flags: JOB_OBJECT_LIMIT) -> std::io::Result<()> {
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = flags;
        let size = u32::try_from(size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>())
            .map_err(std::io::Error::other)?;
        // SAFETY: `limits` is the structure JobObjectExtendedLimitInformation asks for, of the
        // size given.
        let set = unsafe {
            SetInformationJobObject(
                self.job.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size,
            )
        };
        if set == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::io::BufRead as _;
    use std::time::Duration;

    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, TerminateProcess, WaitForSingleObject,
    };

    use super::*;

    const CHILD: &str = "EDUALC_CONTAINED_CHILD";
    const TEST: &str =
        "acp::local::windows::tests::what_the_agent_starts_ends_with_the_adapter_unless_released";

    /// Returns whether process `pid` ends within `wait`, and ends it if it doesn't.
    fn ends_within(pid: u32, wait: Duration) -> bool {
        // SAFETY: no handle is inherited; a null handle is checked before use.
        let process = unsafe { OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_TERMINATE, 0, pid) };
        if process.is_null() {
            // Gone already.
            return true;
        }
        let milliseconds = u32::try_from(wait.as_millis()).expect("a short wait");
        // SAFETY: `process` is open for SYNCHRONIZE.
        let ended = unsafe { WaitForSingleObject(process, milliseconds) } == WAIT_OBJECT_0;
        // SAFETY: `process` is open for PROCESS_TERMINATE, and closed once.
        unsafe {
            if !ended {
                TerminateProcess(process, 1);
            }
            CloseHandle(process);
        }
        ended
    }

    /// Runs this test's child, which puts itself in a job, starts a long `ping`, tells its pid,
    /// and ends, releasing the job first if `released`; returns that pid.
    fn ping_left_by_a_child(released: bool) -> u32 {
        let role = if released { "release" } else { "keep" };
        let mut child = std::process::Command::new(std::env::current_exe().expect("this test"))
            .args(["--exact", TEST, "--test-threads=1", "--nocapture"])
            .env(CHILD, role)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("the child starts");
        // The ping holds the child's output too, so it ends only with the ping: read up to the
        // pid, and wait for the child itself.
        let output = child.stdout.take().expect("its output");
        let pid = std::io::BufReader::new(output)
            .lines()
            .map_while(Result::ok)
            // libtest prints the test's name first, on the same line.
            .find_map(|line| line.rsplit_once("ping ").map(|(_, pid)| pid.to_owned()))
            .and_then(|pid| pid.parse().ok())
            .expect("the ping's pid");
        let status = child.wait().expect("the child ended");
        assert!(status.success(), "{status}");
        pid
    }

    #[test]
    fn what_the_agent_starts_ends_with_the_adapter_unless_released() {
        if let Some(role) = std::env::var_os(CHILD) {
            let contained = Contained::agents().expect("in a job");
            let system32 =
                PathBuf::from(std::env::var_os("SystemRoot").expect("SystemRoot")).join("System32");
            let ping = std::process::Command::new(system32.join("PING.EXE"))
                .args(["-n", "60", "127.0.0.1"])
                .stdout(std::process::Stdio::null())
                .spawn()
                .expect("ping starts");
            println!("ping {}", ping.id());
            if role == "release" {
                contained.release().expect("released");
            }
            std::process::exit(0);
        }
        assert!(
            ends_within(ping_left_by_a_child(false), Duration::from_secs(10)),
            "the job ends what the agent left as the adapter ends"
        );
        assert!(
            !ends_within(ping_left_by_a_child(true), Duration::from_secs(1)),
            "released, it stays"
        );
    }
}

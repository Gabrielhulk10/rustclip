//! The connection between engine and window: a named pipe on Windows. Commands go one way, events the other.
//!
//! [`PipeServer`] and [`PipeClient`] carry any two kinds of message, for other programs of the app that stay open.
//! Each uses its own pipe name. Only programs of the same Windows user can connect.

use std::collections::HashMap;
use std::marker::PhantomData;
use std::sync::mpsc::{sync_channel, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use clip_core::{Command, Error, Event, Result};
use serde::{de::DeserializeOwned, Serialize};

use crate::wire::{encode, Lines};
use os::Stream;

/// Events waiting for a slow window before it is disconnected.
const QUEUE: usize = 64;

pub type ClientId = u64;

/// The engine's side.
pub type Server = PipeServer<Command, Event>;
/// The window's side.
pub type Client = PipeClient<Command, Event>;
/// What a window did.
pub type Received = PipeReceived<Command>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PipeReceived<C> {
    Connected(ClientId),
    Command(ClientId, C),
    Disconnected(ClientId),
}

type Clients = Arc<Mutex<HashMap<ClientId, SyncSender<Arc<[u8]>>>>>;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Receives `C` and sends `E`. Lives as long as the program.
pub struct PipeServer<C, E> {
    clients: Clients,
    messages: PhantomData<fn(C) -> E>,
}

impl<C: DeserializeOwned + 'static, E: Serialize> PipeServer<C, E> {
    /// Starts listening. Fails with `Unsupported` when another program already does, so it also keeps the engine single.
    pub fn start(name: &str, on_receive: impl Fn(PipeReceived<C>) + Send + Sync + 'static) -> Result<Self> {
        let mut listener = os::Listener::bind(name)?;
        let clients = Clients::default();
        let server = Self { clients: clients.clone(), messages: PhantomData };
        let on_receive = Arc::new(on_receive);
        spawn("pipe", move || {
            let mut id = 0;
            loop {
                let Ok(stream) = listener.accept() else {
                    std::thread::sleep(Duration::from_millis(500));
                    continue;
                };
                id += 1;
                let clients = clients.clone();
                let on_receive = on_receive.clone();
                let _ = spawn("pipe-client", move || serve(id, stream, &clients, &*on_receive));
            }
        })?;
        Ok(server)
    }

    /// Sends to every open window. Never waits: a window that stopped reading is disconnected.
    pub fn broadcast(&self, event: &E) {
        let mut clients = lock(&self.clients);
        if clients.is_empty() {
            return;
        }
        let Ok(line) = encode(event) else { return };
        let line: Arc<[u8]> = line.into();
        clients.retain(|_, tx| {
            !matches!(tx.try_send(line.clone()), Err(TrySendError::Full(_) | TrySendError::Disconnected(_)))
        });
    }

    pub fn has_clients(&self) -> bool {
        !lock(&self.clients).is_empty()
    }
}

fn spawn(name: &str, f: impl FnOnce() + Send + 'static) -> Result<()> {
    // These threads only move small messages.
    std::thread::Builder::new().name(name.into()).stack_size(128 * 1024).spawn(f)?;
    Ok(())
}

fn serve<C: DeserializeOwned>(id: ClientId, stream: Stream, clients: &Clients, on_receive: &impl Fn(PipeReceived<C>)) {
    let stream = Arc::new(stream);
    let (tx, rx) = sync_channel::<Arc<[u8]>>(QUEUE);
    lock(clients).insert(id, tx);
    let out = stream.clone();
    let writer = spawn("pipe-writer", move || {
        while let Ok(line) = rx.recv() {
            if out.write_all(&line).is_err() {
                break;
            }
        }
        // Also reached when `broadcast` gives up on this window: the read below ends too.
        out.close();
    });
    if writer.is_ok() {
        on_receive(PipeReceived::Connected(id));
        let _ = read_messages(&stream, |c| on_receive(PipeReceived::Command(id, c)));
        on_receive(PipeReceived::Disconnected(id));
    }
    lock(clients).remove(&id);
}

fn read_messages<T: DeserializeOwned>(stream: &Stream, mut on: impl FnMut(T)) -> Result<()> {
    let mut lines = Lines::default();
    let mut buf = [0; 4096];
    loop {
        let n = stream.read(&mut buf)?;
        if n == 0 {
            return Ok(());
        }
        lines.feed(&buf[..n])?;
        while let Some(message) = lines.next() {
            on(message);
        }
    }
}

/// Sends `C` and receives `E`.
pub struct PipeClient<C, E> {
    stream: Arc<Stream>,
    messages: PhantomData<fn(C) -> E>,
}

impl<C: Serialize, E: DeserializeOwned + 'static> PipeClient<C, E> {
    /// Connects to a running server. `on_event` runs on another thread; `None` means that the server is gone.
    pub fn connect(name: &str, on_event: impl Fn(Option<E>) + Send + 'static) -> Result<Self> {
        let stream = Arc::new(Stream::connect(name)?);
        let input = stream.clone();
        spawn("pipe-reader", move || {
            let _ = read_messages(&input, |e| on_event(Some(e)));
            on_event(None);
        })?;
        Ok(Self { stream, messages: PhantomData })
    }

    pub fn send(&self, command: &C) -> Result<()> {
        self.stream.write_all(&encode(command)?)
    }

    /// The program at the other end. Ask while it is there: it can still be waited for when it is gone.
    pub fn server(&self) -> Option<ServerProcess> {
        self.stream.server().map(ServerProcess)
    }
}

/// Tells an engine that was closed from one that crashed: the pipe ends in the same way.
pub struct ServerProcess(os::Process);

impl ServerProcess {
    /// True if the program ended by its own choice. Waits up to `limit` for its end.
    pub fn quit(&self, limit: Duration) -> bool {
        self.0.exit_code(limit) == Some(0)
    }

    /// True if the program is no longer running, even after a crash. Waits up to `limit` for its end.
    pub fn ended(&self, limit: Duration) -> bool {
        self.0.exit_code(limit).is_some()
    }
}

impl<C, E> Drop for PipeClient<C, E> {
    fn drop(&mut self) {
        self.stream.close();
    }
}

fn gone(e: impl std::fmt::Display) -> Error {
    Error::Io(format!("pipe: {e}"))
}

/// Overlapped I/O, because Windows makes reads and writes on an ordinary pipe handle wait for each other.
/// Security and overlapped calls adapted from Rewind's `ipc.rs` (GPL-3.0-only).
#[cfg(windows)]
mod os {
    use super::{gone, Result};
    use clip_core::Error;
    use std::time::{Duration, Instant};
    use windows::core::{HSTRING, PCWSTR, PWSTR};
    use windows::Win32::Foundation::{
        CloseHandle, LocalFree, ERROR_ACCESS_DENIED, ERROR_BROKEN_PIPE, ERROR_IO_PENDING, ERROR_NO_DATA,
        ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, HANDLE, HLOCAL, WAIT_OBJECT_0,
    };
    use windows::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    };
    use windows::Win32::Security::{
        GetTokenInformation, TokenUser, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER,
    };
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, ReadFile, WriteFile, FILE_FLAGS_AND_ATTRIBUTES, FILE_FLAG_FIRST_PIPE_INSTANCE,
        FILE_FLAG_OVERLAPPED, FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_SHARE_NONE, OPEN_EXISTING,
        PIPE_ACCESS_DUPLEX, SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT,
    };
    use windows::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeServerProcessId, WaitNamedPipeW, PIPE_READMODE_BYTE,
        PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
    };
    use windows::Win32::System::Threading::{
        CreateEventW, GetCurrentProcess, GetExitCodeProcess, OpenProcess, OpenProcessToken, SetEvent,
        WaitForMultipleObjects, WaitForSingleObject, INFINITE, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    };
    use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

    fn full_name(name: &str) -> HSTRING {
        HSTRING::from(format!(r"\\.\pipe\{name}"))
    }

    struct Owned(HANDLE);
    // SAFETY: kernel handles can be used and closed from any thread.
    unsafe impl Send for Owned {}
    unsafe impl Sync for Owned {}
    impl Drop for Owned {
        fn drop(&mut self) {
            // SAFETY: this value owns the handle and closes it once.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    fn event() -> Result<Owned> {
        // SAFETY: plain call; the handle is owned at once. Manual reset, as overlapped I/O wants.
        unsafe { CreateEventW(None, true, false, None) }.map(Owned).map_err(gone)
    }

    pub struct Stream {
        pipe: Owned,
        closed: Owned,
    }

    impl Stream {
        fn new(pipe: Owned) -> Result<Self> {
            Ok(Self { pipe, closed: event()? })
        }

        pub fn connect(name: &str) -> Result<Self> {
            let name = full_name(name);
            // Not a number of attempts: another window can take the free place right after each wait.
            let end = Instant::now() + Duration::from_secs(2);
            while Instant::now() < end {
                // SAFETY: `name` outlives the call; the handle is owned at once.
                let opened = unsafe {
                    CreateFileW(
                        &name,
                        (FILE_GENERIC_READ | FILE_GENERIC_WRITE).0,
                        FILE_SHARE_NONE,
                        None,
                        OPEN_EXISTING,
                        FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                        None,
                    )
                };
                match opened {
                    Ok(h) => return Self::new(Owned(h)),
                    Err(e) if e.code() == ERROR_PIPE_BUSY.to_hresult() => {
                        // SAFETY: `name` outlives the call.
                        unsafe {
                            let _ = WaitNamedPipeW(&name, 100);
                        }
                    }
                    Err(e) => return Err(gone(e)),
                }
            }
            Err(gone("busy"))
        }

        /// Starts one operation and waits until it ends or the stream is closed.
        fn run(&self, start: impl FnOnce(*mut OVERLAPPED) -> windows::core::Result<()>) -> Result<usize> {
            let done = event()?;
            let mut ov = OVERLAPPED { hEvent: done.0, ..Default::default() };
            let mut n = 0;
            if let Err(e) = start(&mut ov) {
                // `ERROR_NO_DATA`: the other side already left. For a new window it means that it came and went before
                // `accept` looked. As an error it would leave the engine without a pipe for a moment.
                if [ERROR_PIPE_CONNECTED, ERROR_BROKEN_PIPE, ERROR_NO_DATA].iter().any(|k| e.code() == k.to_hresult()) {
                    return Ok(0);
                }
                if e.code() != ERROR_IO_PENDING.to_hresult() {
                    return Err(gone(e));
                }
            }
            // SAFETY: `ov` and the caller's buffer stay alive until GetOverlappedResult says that the operation ended.
            unsafe {
                if WaitForMultipleObjects(&[done.0, self.closed.0], false, INFINITE) != WAIT_OBJECT_0 {
                    let _ = CancelIoEx(self.pipe.0, Some(&ov));
                }
                match GetOverlappedResult(self.pipe.0, &ov, &mut n, true) {
                    Ok(()) => Ok(n as usize),
                    Err(e) if e.code() == ERROR_BROKEN_PIPE.to_hresult() => Ok(0),
                    Err(e) => Err(gone(e)),
                }
            }
        }

        /// `Ok(0)` when the other side is gone.
        pub fn read(&self, buf: &mut [u8]) -> Result<usize> {
            // SAFETY: `run` does not return before Windows is done with `buf`.
            self.run(|ov| unsafe { ReadFile(self.pipe.0, Some(buf), None, Some(ov)) })
        }

        pub fn write_all(&self, mut data: &[u8]) -> Result<()> {
            while !data.is_empty() {
                // SAFETY: `run` does not return before Windows is done with `data`.
                let n = self.run(|ov| unsafe { WriteFile(self.pipe.0, Some(data), None, Some(ov)) })?;
                if n == 0 {
                    return Err(gone("closed"));
                }
                data = &data[n..];
            }
            Ok(())
        }

        pub fn server(&self) -> Option<Process> {
            let mut id = 0;
            // SAFETY: the pipe is alive as long as `self`.
            unsafe { GetNamedPipeServerProcessId(self.pipe.0, &mut id) }.ok()?;
            Process::open(id)
        }

        /// Ends any read or write in progress on another thread.
        pub fn close(&self) {
            // SAFETY: the event is alive as long as `self`.
            unsafe {
                let _ = SetEvent(self.closed.0);
            }
        }
    }

    pub struct Process(Owned);

    impl Process {
        pub fn open(id: u32) -> Option<Self> {
            // SAFETY: plain call; the handle is owned at once.
            let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE, false, id) };
            h.ok().map(|h| Self(Owned(h)))
        }

        /// `None` if it is still running after `limit`.
        pub fn exit_code(&self, limit: Duration) -> Option<u32> {
            let mut code = 0;
            // SAFETY: the handle is alive as long as `self`.
            unsafe {
                if WaitForSingleObject(self.0 .0, limit.as_millis() as u32) != WAIT_OBJECT_0 {
                    return None;
                }
                GetExitCodeProcess(self.0 .0, &mut code).ok()?;
            }
            Some(code)
        }
    }

    pub struct Listener {
        name: HSTRING,
        security: Security,
        next: Option<Stream>,
    }

    impl Listener {
        pub fn bind(name: &str) -> Result<Self> {
            let mut l = Self { name: full_name(name), security: Security::current_user()?, next: None };
            l.next = Some(l.instance(FILE_FLAG_FIRST_PIPE_INSTANCE)?);
            Ok(l)
        }

        fn instance(&self, extra: FILE_FLAGS_AND_ATTRIBUTES) -> Result<Stream> {
            let attributes = SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: self.security.0 .0,
                bInheritHandle: false.into(),
            };
            // SAFETY: name and attributes outlive the call; the handle is checked before it is owned.
            let h = unsafe {
                CreateNamedPipeW(
                    &self.name,
                    PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | extra,
                    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                    PIPE_UNLIMITED_INSTANCES,
                    16 * 1024,
                    4 * 1024,
                    0,
                    Some(&attributes),
                )
            };
            if h.is_invalid() {
                let e = windows::core::Error::from_win32();
                return Err(if e.code() == ERROR_ACCESS_DENIED.to_hresult() {
                    Error::Unsupported("another engine is running".into())
                } else {
                    gone(e)
                });
            }
            Stream::new(Owned(h))
        }

        /// Waits for a window. The next instance is ready before this one is handed out, so none finds the pipe missing.
        pub fn accept(&mut self) -> Result<Stream> {
            let stream = match self.next.take() {
                Some(s) => s,
                None => self.instance(FILE_FLAGS_AND_ATTRIBUTES(0))?,
            };
            // SAFETY: `run` keeps the OVERLAPPED alive until the operation ends.
            stream.run(|ov| unsafe { ConnectNamedPipe(stream.pipe.0, Some(ov)) })?;
            self.next = self.instance(FILE_FLAGS_AND_ATTRIBUTES(0)).ok();
            Ok(stream)
        }
    }

    /// Lets in only this user and Windows itself, and no program that runs with less trust.
    struct Security(PSECURITY_DESCRIPTOR);
    // SAFETY: read-only memory owned by this value.
    unsafe impl Send for Security {}

    impl Security {
        fn current_user() -> Result<Self> {
            // SAFETY: each buffer has the size Windows asked for and outlives its use; strings are freed once.
            unsafe {
                let mut token = HANDLE::default();
                OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).map_err(gone)?;
                let token = Owned(token);
                let mut size = 0;
                let _ = GetTokenInformation(token.0, TokenUser, None, 0, &mut size);
                // u64 for the alignment of TOKEN_USER
                let mut buf = vec![0_u64; (size as usize).div_ceil(8).max(1)];
                GetTokenInformation(token.0, TokenUser, Some(buf.as_mut_ptr().cast()), size, &mut size)
                    .map_err(gone)?;
                let user = &*buf.as_ptr().cast::<TOKEN_USER>();
                let mut sid = PWSTR::null();
                ConvertSidToStringSidW(user.User.Sid, &mut sid).map_err(gone)?;
                let text = sid.to_string();
                let _ = LocalFree(HLOCAL(sid.0.cast()));
                let sddl = HSTRING::from(format!("D:(A;;GA;;;SY)(A;;GA;;;{})S:(ML;;NW;;;ME)", text.map_err(gone)?));
                let mut sd = PSECURITY_DESCRIPTOR::default();
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    PCWSTR(sddl.as_ptr()),
                    SDDL_REVISION_1,
                    &mut sd,
                    None,
                )
                .map_err(gone)?;
                Ok(Self(sd))
            }
        }
    }

    impl Drop for Security {
        fn drop(&mut self) {
            // SAFETY: allocated by Windows for this value and freed once.
            unsafe {
                let _ = LocalFree(HLOCAL(self.0 .0));
            }
        }
    }
}

/// A Unix socket, so the logic above can be tested away from Windows.
#[cfg(not(windows))]
mod os {
    use super::{gone, Result};
    use clip_core::Error;
    use std::io::{Read, Write};
    use std::os::unix::net::{UnixListener, UnixStream};

    fn path(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("{name}.sock"))
    }

    pub struct Stream(UnixStream);

    pub struct Process;

    impl Process {
        pub fn exit_code(&self, _: std::time::Duration) -> Option<u32> {
            None
        }
    }

    impl Stream {
        pub fn connect(name: &str) -> Result<Self> {
            UnixStream::connect(path(name)).map(Self).map_err(gone)
        }
        pub fn read(&self, buf: &mut [u8]) -> Result<usize> {
            (&self.0).read(buf).map_err(gone)
        }
        pub fn write_all(&self, data: &[u8]) -> Result<()> {
            (&self.0).write_all(data).map_err(gone)
        }
        pub fn server(&self) -> Option<Process> {
            None
        }
        pub fn close(&self) {
            let _ = self.0.shutdown(std::net::Shutdown::Both);
        }
    }

    pub struct Listener(UnixListener);

    impl Listener {
        pub fn bind(name: &str) -> Result<Self> {
            if UnixStream::connect(path(name)).is_ok() {
                return Err(Error::Unsupported("another engine is running".into()));
            }
            let _ = std::fs::remove_file(path(name));
            UnixListener::bind(path(name)).map(Self).map_err(gone)
        }
        pub fn accept(&mut self) -> Result<Stream> {
            self.0.accept().map(|(s, _)| Stream(s)).map_err(gone)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clip_core::Status;
    use std::sync::mpsc::channel;

    const WAIT: Duration = Duration::from_secs(5);

    fn name(test: &str) -> String {
        format!("ciak-test-{test}-{}", std::process::id())
    }

    #[test]
    fn commands_and_events_cross() {
        let name = name("cross");
        let (tx, received) = channel();
        let server = Server::start(&name, move |r| drop(tx.send(r))).unwrap();
        let (tx, events) = channel();
        let client = Client::connect(&name, move |e| drop(tx.send(e))).unwrap();
        assert_eq!(received.recv_timeout(WAIT).unwrap(), Received::Connected(1));

        // Both directions while the other one is waiting to read.
        for _ in 0..50 {
            client.send(&Command::GetStatus).unwrap();
            assert_eq!(received.recv_timeout(WAIT).unwrap(), Received::Command(1, Command::GetStatus));
            server.broadcast(&Event::Status(Status::default()));
            assert_eq!(events.recv_timeout(WAIT).unwrap(), Some(Event::Status(Status::default())));
        }

        drop(client);
        assert_eq!(received.recv_timeout(WAIT).unwrap(), Received::Disconnected(1));
        assert_eq!(events.recv_timeout(WAIT).unwrap(), None);
    }

    #[test]
    #[cfg_attr(windows, ignore = "Wine 9 lets a second engine in; on a real PC run it with --ignored")]
    fn only_one_engine_can_listen() {
        let name = name("single");
        let _first = Server::start(&name, |_| {}).unwrap();
        let second = Server::start(&name, |_| {}).err();
        assert!(matches!(second, Some(Error::Unsupported(_))), "{second:?}");
    }

    #[test]
    fn the_engine_survives_windows_that_vanish() {
        let name = name("vanish");
        let (tx, received) = channel();
        let server = Server::start(&name, move |r| drop(tx.send(r))).unwrap();
        // Several at a time: some leave at once, some in the middle of a message, some send nonsense.
        let windows: Vec<_> = (0..4)
            .map(|n| {
                let name = name.clone();
                std::thread::spawn(move || {
                    for i in 0..50 {
                        let window = Client::connect(&name, |_| {}).unwrap();
                        let rest: &[u8] = match (n + i) % 4 {
                            0 => continue,
                            1 => b"\"GetSt",
                            2 => b"{\"Unknown\":[1,2]}\n\xff\xfe\n",
                            _ => b"\"GetStatus\"\n\"GetSt",
                        };
                        let _ = window.stream.write_all(rest);
                    }
                })
            })
            .collect();
        while windows.iter().any(|w| !w.is_finished()) {
            server.broadcast(&Event::Status(Status::default()));
            std::thread::sleep(Duration::from_micros(200));
        }
        for window in windows {
            window.join().unwrap();
        }
        // It still answers, and forgot the others.
        let (tx, events) = channel();
        let client = Client::connect(&name, move |e| drop(tx.send(e))).unwrap();
        client.send(&Command::CopyLastClip).unwrap();
        while !matches!(received.recv_timeout(WAIT).unwrap(), Received::Command(_, Command::CopyLastClip)) {}
        server.broadcast(&Event::Copying);
        while events.recv_timeout(WAIT).unwrap() != Some(Event::Copying) {}
        drop(client);
        let end = std::time::Instant::now() + WAIT;
        while server.has_clients() {
            assert!(std::time::Instant::now() < end, "a window that left is still listed");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_program_that_quits_is_not_one_that_crashes() {
        let ends = |code: &str| {
            let mut child = std::process::Command::new("cmd").args(["/c", "exit", code]).spawn().unwrap();
            let process = ServerProcess(os::Process::open(child.id()).unwrap());
            child.wait().unwrap();
            process.quit(WAIT)
        };
        assert!(ends("0"));
        assert!(!ends("101"));
        // The one behind a pipe, here this same program, is still running.
        let name = name("server");
        let _server = Server::start(&name, |_| {}).unwrap();
        let client = Client::connect(&name, |_| {}).unwrap();
        assert!(!client.server().unwrap().quit(Duration::from_millis(20)));
    }

    #[test]
    fn a_window_can_come_back() {
        let name = name("again");
        let (tx, received) = channel();
        let _server = Server::start(&name, move |r| drop(tx.send(r))).unwrap();
        for id in 1..=5 {
            let client = Client::connect(&name, |_| {}).unwrap();
            assert_eq!(received.recv_timeout(WAIT).unwrap(), Received::Connected(id));
            drop(client);
            assert_eq!(received.recv_timeout(WAIT).unwrap(), Received::Disconnected(id));
        }
    }
}

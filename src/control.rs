//! Optional, editor-independent control socket for the terminal viewer.
//!
//! The protocol is newline-delimited JSON over a Unix domain socket. It is
//! deliberately independent of PDF consumers: it exposes page coordinates,
//! navigation, and the loaded document generation only.

use std::collections::VecDeque;
use std::fs;
use std::io::{self, ErrorKind, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

const MAX_BUFFER: usize = 1 << 20;
const MAX_COMMANDS: usize = 64;
const MAX_PATH_BYTES: usize = 100;

pub struct ControlServer {
    listener: UnixListener,
    path: PathBuf,
    identity: (u64, u64),
    client: Option<Client>,
    commands: VecDeque<Value>,
}

struct Client {
    stream: UnixStream,
    read_buf: Vec<u8>,
    write_buf: Vec<u8>,
    closed: bool,
}

impl ControlServer {
    pub fn bind(path: &Path) -> io::Result<Self> {
        if path.as_os_str().as_bytes().len() > MAX_PATH_BYTES {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                format!(
                    "control socket path is too long ({} bytes, max {MAX_PATH_BYTES})",
                    path.as_os_str().as_bytes().len()
                ),
            ));
        }
        validate_parent(path)?;

        if let Ok(metadata) = fs::symlink_metadata(path) {
            if !metadata.file_type().is_socket() {
                return Err(io::Error::new(
                    ErrorKind::AlreadyExists,
                    "control socket path exists and is not a socket",
                ));
            }
            if metadata.uid() != current_uid() {
                return Err(io::Error::new(
                    ErrorKind::PermissionDenied,
                    "control socket is owned by another user",
                ));
            }
            match UnixStream::connect(path) {
                Ok(_) => {
                    return Err(io::Error::new(
                        ErrorKind::AddrInUse,
                        "control socket is already in use",
                    ));
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        ErrorKind::ConnectionRefused
                            | ErrorKind::NotFound
                            | ErrorKind::ConnectionReset
                            | ErrorKind::AddrNotAvailable
                    ) =>
                {
                    fs::remove_file(path)?;
                }
                Err(error) => return Err(error),
            }
        }

        let listener = UnixListener::bind(path)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;
        let metadata = fs::symlink_metadata(path)?;
        Ok(Self {
            listener,
            path: path.to_path_buf(),
            identity: (metadata.dev(), metadata.ino()),
            client: None,
            commands: VecDeque::new(),
        })
    }

    /// Accept a client if idle and collect complete command lines.
    pub fn poll(&mut self) -> io::Result<Vec<Value>> {
        self.accept();

        let mut lines = Vec::new();
        if let Some(client) = self.client.as_mut() {
            client.read_available()?;
            client.flush();
            lines = client.take_lines();
            if client.closed {
                self.client = None;
            }
        }

        for line in lines {
            if self.commands.len() >= MAX_COMMANDS {
                self.send(&json!({
                    "event": "error",
                    "schema": "termpdf.control.v1",
                    "message": "too many queued control messages",
                }));
                self.client = None;
                self.commands.clear();
                break;
            }
            match serde_json::from_slice::<Value>(&line) {
                Ok(value) => self.commands.push_back(value),
                Err(error) => self.send(&json!({
                    "event": "error",
                    "message": format!("invalid json: {error}"),
                })),
            }
        }

        Ok(self.commands.drain(..).collect())
    }

    pub fn send(&mut self, event: &Value) {
        if let Some(client) = self.client.as_mut() {
            client.queue_event(event);
            if client.closed {
                self.client = None;
            }
        }
    }

    pub fn is_connected(&self) -> bool {
        self.client.is_some()
    }

    fn accept(&mut self) {
        loop {
            let Ok((stream, _)) = self.listener.accept() else {
                return;
            };
            if self.client.is_some() {
                let _ = stream.set_nonblocking(true);
                let mut stream = stream;
                let _ = stream.write_all(
                    b"{\"event\":\"error\",\"schema\":\"termpdf.control.v1\",\"message\":\"control socket busy\"}\n",
                );
                continue;
            }
            if stream.set_nonblocking(true).is_err() {
                continue;
            }
            self.client = Some(Client {
                stream,
                read_buf: Vec::new(),
                write_buf: Vec::new(),
                closed: false,
            });
        }
    }
}

impl Drop for ControlServer {
    fn drop(&mut self) {
        if let Ok(metadata) = fs::symlink_metadata(&self.path)
            && metadata.file_type().is_socket()
            && (metadata.dev(), metadata.ino()) == self.identity
        {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn current_uid() -> u32 {
    unsafe { libc::geteuid() }
}

fn validate_parent(path: &Path) -> io::Result<()> {
    let parent = path.parent().ok_or_else(|| {
        io::Error::new(ErrorKind::InvalidInput, "control socket path has no parent")
    })?;
    let parent = fs::canonicalize(parent)?;
    let metadata = fs::metadata(&parent)?;
    if !metadata.is_dir() {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "control socket parent is not a directory",
        ));
    }
    let mode = metadata.permissions().mode();
    let sticky = mode & 0o1000 != 0;
    if metadata.uid() != current_uid() && !sticky {
        return Err(io::Error::new(
            ErrorKind::PermissionDenied,
            "control socket parent is owned by another user",
        ));
    }
    if mode & 0o022 != 0 && !sticky {
        return Err(io::Error::new(
            ErrorKind::PermissionDenied,
            "control socket parent is group- or world-writable",
        ));
    }
    Ok(())
}

impl Client {
    fn read_available(&mut self) -> io::Result<()> {
        let mut buffer = [0u8; 4096];
        loop {
            match self.stream.read(&mut buffer) {
                Ok(0) => {
                    self.closed = true;
                    return Ok(());
                }
                Ok(count) => {
                    if self.read_buf.len() + count > MAX_BUFFER {
                        self.closed = true;
                        return Ok(());
                    }
                    self.read_buf.extend_from_slice(&buffer[..count]);
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => return Ok(()),
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(_) => {
                    self.closed = true;
                    return Ok(());
                }
            }
        }
    }

    fn take_lines(&mut self) -> Vec<Vec<u8>> {
        let mut lines = Vec::new();
        let mut start = 0;
        for index in 0..self.read_buf.len() {
            if self.read_buf[index] != b'\n' {
                continue;
            }
            let mut line = self.read_buf[start..index].to_vec();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            if !line.is_empty() {
                lines.push(line);
            }
            start = index + 1;
        }
        if start > 0 {
            self.read_buf.drain(..start);
        }
        lines
    }

    fn queue_event(&mut self, event: &Value) {
        let Ok(mut line) = serde_json::to_vec(event) else {
            self.closed = true;
            return;
        };
        line.push(b'\n');
        if self.write_buf.len() + line.len() > MAX_BUFFER {
            self.closed = true;
            self.write_buf.clear();
            return;
        }
        self.write_buf.extend_from_slice(&line);
        self.flush();
    }

    fn flush(&mut self) {
        while !self.write_buf.is_empty() {
            match self.stream.write(&self.write_buf) {
                Ok(0) => {
                    self.closed = true;
                    break;
                }
                Ok(count) => {
                    self.write_buf.drain(..count);
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(_) => {
                    self.closed = true;
                    break;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    use tempfile::TempDir;

    fn private_dir() -> TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).expect("chmod");
        dir
    }

    fn connect(path: &Path) -> UnixStream {
        let stream = UnixStream::connect(path).expect("connect");
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .expect("timeout");
        stream
    }

    fn read_line(stream: &mut UnixStream) -> Value {
        let mut line = Vec::new();
        let mut byte = [0u8; 1];
        loop {
            stream.read_exact(&mut byte).expect("read");
            if byte[0] == b'\n' {
                break;
            }
            line.push(byte[0]);
        }
        serde_json::from_slice(&line).expect("json")
    }

    #[test]
    fn bind_creates_private_socket_and_drop_removes_it() {
        let dir = private_dir();
        let path = dir.path().join("control.sock");
        let server = ControlServer::bind(&path).expect("bind");

        let metadata = fs::symlink_metadata(&path).expect("metadata");
        assert!(metadata.file_type().is_socket());
        assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
        assert!(!server.is_connected());

        drop(server);
        assert!(!path.exists());
    }

    #[test]
    fn bind_refuses_to_unlink_a_regular_file() {
        let dir = private_dir();
        let path = dir.path().join("control.sock");
        fs::write(&path, b"keep me").expect("write");

        let error = match ControlServer::bind(&path) {
            Ok(_) => panic!("must reject a regular file"),
            Err(error) => error,
        };
        assert_eq!(error.kind(), ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&path).expect("read"), b"keep me");
    }

    #[test]
    fn bind_requires_a_private_parent_directory() {
        let dir = private_dir();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o777)).expect("chmod");
        let path = dir.path().join("control.sock");

        let error = match ControlServer::bind(&path) {
            Ok(_) => panic!("must reject an insecure parent"),
            Err(error) => error,
        };
        assert_eq!(error.kind(), ErrorKind::PermissionDenied);
        assert!(!path.exists());
    }

    #[test]
    fn bind_follows_symlinked_parent_directories() {
        let dir = private_dir();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(dir.path(), &link).expect("symlink");
        let path = link.join("control.sock");

        let server = ControlServer::bind(&path).expect("bind through symlink");
        assert_eq!(
            fs::symlink_metadata(&path)
                .expect("metadata")
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        drop(server);
        assert!(!path.exists());
    }

    #[test]
    fn bind_rejects_overlong_paths_before_touching_the_filesystem() {
        let path = PathBuf::from("/tmp").join("a".repeat(120));
        let error = match ControlServer::bind(&path) {
            Ok(_) => panic!("must reject an overlong path"),
            Err(error) => error,
        };
        assert_eq!(error.kind(), ErrorKind::InvalidInput);
    }

    #[test]
    fn bind_recovers_a_stale_socket() {
        let dir = private_dir();
        let path = dir.path().join("control.sock");
        drop(UnixListener::bind(&path).expect("stale listener"));
        assert!(path.exists());

        let server = ControlServer::bind(&path).expect("recover");
        assert!(!server.is_connected());
        drop(server);
        assert!(!path.exists());
    }

    #[test]
    fn only_one_client_is_accepted_and_the_second_is_told_it_is_busy() {
        let dir = private_dir();
        let path = dir.path().join("control.sock");
        let mut server = ControlServer::bind(&path).expect("bind");

        let mut first = connect(&path);
        server.poll().expect("accept first");
        server.send(&json!({"event": "hello"}));
        assert_eq!(read_line(&mut first), json!({"event": "hello"}));

        let mut second = connect(&path);
        let messages = server.poll().expect("reject second");
        assert!(messages.is_empty());
        assert_eq!(
            read_line(&mut second),
            json!({"event": "error", "schema": "termpdf.control.v1", "message": "control socket busy"})
        );

        server.send(&json!({"event": "still here"}));
        assert_eq!(read_line(&mut first), json!({"event": "still here"}));
    }

    #[test]
    fn partial_lines_are_buffered_until_the_newline_arrives() {
        let dir = private_dir();
        let path = dir.path().join("control.sock");
        let mut server = ControlServer::bind(&path).expect("bind");
        let mut client = connect(&path);
        server.poll().expect("accept");

        client.write_all(b"{\"command\":\"ping\"}").expect("write");
        assert!(server.poll().expect("no newline").is_empty());

        client.write_all(b"\n").expect("newline");
        let messages = server.poll().expect("complete line");
        assert_eq!(messages, vec![json!({"command": "ping"})]);
    }

    #[test]
    fn malformed_json_reports_an_error_and_keeps_the_client() {
        let dir = private_dir();
        let path = dir.path().join("control.sock");
        let mut server = ControlServer::bind(&path).expect("bind");
        let mut client = connect(&path);
        server.poll().expect("accept");

        client.write_all(b"not json\n").expect("write");
        assert!(server.poll().expect("poll").is_empty());
        let error = read_line(&mut client);
        assert_eq!(error["event"], "error");
        assert!(
            error["message"]
                .as_str()
                .unwrap()
                .starts_with("invalid json")
        );

        client
            .write_all(b"{\"command\":\"ping\"}\n")
            .expect("write");
        let messages = server.poll().expect("still connected");
        assert_eq!(messages, vec![json!({"command": "ping"})]);
    }

    #[test]
    fn a_disconnected_client_can_reconnect() {
        let dir = private_dir();
        let path = dir.path().join("control.sock");
        let mut server = ControlServer::bind(&path).expect("bind");

        let client = connect(&path);
        server.poll().expect("accept");
        drop(client);
        server.poll().expect("notice disconnect");
        assert!(!server.is_connected());

        let mut client = connect(&path);
        server.poll().expect("accept again");
        client
            .write_all(b"{\"command\":\"ping\"}\n")
            .expect("write");
        assert_eq!(
            server.poll().expect("poll"),
            vec![json!({"command": "ping"})]
        );
    }

    #[test]
    fn oversized_line_closes_the_client_without_unbounded_growth() {
        let dir = private_dir();
        let path = dir.path().join("control.sock");
        let mut server = ControlServer::bind(&path).expect("bind");
        let mut client = connect(&path);
        server.poll().expect("accept");

        let writer = std::thread::spawn(move || {
            let _ = client.write_all(&vec![b'a'; MAX_BUFFER + 1]);
        });
        for _ in 0..10_000 {
            let messages = server.poll().expect("poll");
            assert!(messages.is_empty());
            if !server.is_connected() {
                break;
            }
            std::thread::yield_now();
        }
        writer.join().expect("writer");
        assert!(!server.is_connected());
    }

    #[test]
    fn command_queue_is_bounded() {
        let dir = private_dir();
        let path = dir.path().join("control.sock");
        let mut server = ControlServer::bind(&path).expect("bind");
        let mut client = connect(&path);
        server.poll().expect("accept");

        for _ in 0..MAX_COMMANDS {
            server.commands.push_back(json!({"command": "ping"}));
        }
        client
            .write_all(b"{\"command\":\"ping\"}\n")
            .expect("write");
        assert!(server.poll().expect("poll").is_empty());
        assert!(!server.is_connected());
        assert_eq!(
            read_line(&mut client),
            json!({"event": "error", "schema": "termpdf.control.v1", "message": "too many queued control messages"})
        );
    }

    #[test]
    fn drop_does_not_remove_a_replaced_path() {
        let dir = private_dir();
        let path = dir.path().join("control.sock");
        let server = ControlServer::bind(&path).expect("bind");

        fs::remove_file(&path).expect("remove socket");
        fs::write(&path, b"replacement").expect("write replacement");
        drop(server);

        assert_eq!(fs::read(&path).expect("read"), b"replacement");
    }

    #[test]
    fn events_are_dropped_when_no_client_is_connected() {
        let dir = private_dir();
        let path = dir.path().join("control.sock");
        let mut server = ControlServer::bind(&path).expect("bind");
        server.send(&json!({"event": "ignored"}));
        assert!(!server.is_connected());
    }
}

#![cfg(target_os = "linux")]
#![allow(clippy::unwrap_used)]

use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    os::{fd::OwnedFd, unix::net::UnixDatagram},
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::Duration,
};

/// Plays systemd: its notify socket, and optionally a listener it held.
struct Systemd {
    path: PathBuf,
    socket: UnixDatagram,
}

impl Systemd {
    fn new(test: &str) -> Self {
        let path = std::env::temp_dir().join(format!("overtick-{test}-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let socket = UnixDatagram::bind(&path).unwrap();
        socket.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        Self { path, socket }
    }

    fn start(&self, held: TcpListener, bind: SocketAddr) -> Server {
        let script = "exec 3<&0 </dev/null; LISTEN_FDS=1 LISTEN_PID=$$ exec \"$@\"";
        let mut server = Command::new("sh");
        server.args(["-c", script, "sh", env!("CARGO_BIN_EXE_overtick"), "serve", "--bind"]);
        server.arg(bind.to_string()).env("NOTIFY_SOCKET", &self.path);
        server.stdin(OwnedFd::from(held)).stdout(Stdio::null());
        Server(server.spawn().unwrap())
    }

    fn told(&self) -> String {
        let mut buf = [0; 256];
        let n = self.socket.recv(&mut buf).unwrap();
        String::from_utf8_lossy(&buf[..n]).into_owned()
    }
}

impl Drop for Systemd {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn answer(mut stream: TcpStream) -> String {
    stream.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();
    answer
}

fn request(addr: SocketAddr) -> TcpStream {
    let mut stream = TcpStream::connect(addr).unwrap();
    stream.write_all(b"GET /api/version HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").unwrap();
    stream
}

#[test]
fn requests_made_during_a_restart_wait_for_it() {
    let systemd = Systemd::new("held");
    let held = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = held.local_addr().unwrap();
    let first = request(addr);
    let mut server = systemd.start(held.try_clone().unwrap(), addr);
    assert!(answer(first).starts_with("HTTP/1.1 200"));
    let kill = Command::new("kill").args(["-TERM", &server.0.id().to_string()]).status();
    assert!(kill.unwrap().success());
    // One comes while the server saves, and one after it is gone.
    std::thread::sleep(Duration::from_millis(20));
    let saving = request(addr);
    assert!(server.0.wait().unwrap().success());
    let gone = request(addr);
    let _server = systemd.start(held, addr);
    assert!(answer(saving).starts_with("HTTP/1.1 200"));
    assert!(answer(gone).starts_with("HTTP/1.1 200"));
    systemd.socket.set_nonblocking(true).unwrap();
    assert!(systemd.socket.recv(&mut [0; 8]).is_err(), "systemd already holds this port");
}

#[test]
fn a_new_address_replaces_the_port_that_was_held() {
    let systemd = Systemd::new("moved");
    let held = TcpListener::bind("127.0.0.1:0").unwrap();
    let old = held.local_addr().unwrap();
    let new = TcpListener::bind("127.0.0.1:0").and_then(|l| l.local_addr()).unwrap();
    let _server = systemd.start(held, new);
    assert_eq!(systemd.told().trim(), "FDSTOREREMOVE=1\nFDNAME=http");
    assert_eq!(systemd.told().trim(), "FDSTORE=1\nFDNAME=http");
    assert!(answer(request(new)).starts_with("HTTP/1.1 200"));
    assert!(TcpStream::connect(old).is_err());
}

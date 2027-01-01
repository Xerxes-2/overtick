use std::{
    fs::File,
    io::{self, ErrorKind, Read, Write},
    net::{TcpListener, UdpSocket},
    os::fd::OwnedFd,
    process::Command,
    ptr,
    sync::mpsc,
    thread,
};

use rustix::process::{Signal, getpid};

use crate::jail::lock;

/// Not a test: `a_locked_process_can_only_compute` runs it, as it locks its whole process.
#[test]
#[ignore = "locks its process"]
#[allow(unsafe_code)] // The calls that `std` never makes.
fn locked() {
    let exe = std::env::current_exe().unwrap();
    let (go, wait) = mpsc::channel();
    let older_thread = thread::spawn(move || {
        wait.recv().unwrap();
        File::open("/etc/passwd").unwrap_err().kind()
    });
    let mut open_file = File::open("/etc/passwd").unwrap();
    let (connection, mut server) = io::pipe().unwrap();
    let mut connection = File::from(OwnedFd::from(connection));
    server.write_all(b"tick").unwrap();
    lock(1 << 20, &connection).unwrap();
    go.send(()).unwrap();
    let refused = ErrorKind::PermissionDenied;
    assert_eq!(connection.read(&mut [0; 4]).unwrap(), 4);
    assert_eq!(open_file.read(&mut [0; 4]).unwrap_err().kind(), refused);
    assert_eq!(server.write(b"tock").unwrap_err().kind(), refused);
    assert_eq!(older_thread.join().unwrap(), refused);
    assert_eq!(File::open("/etc/passwd").unwrap_err().kind(), refused);
    assert_eq!(TcpListener::bind("127.0.0.1:0").unwrap_err().kind(), refused);
    assert_eq!(UdpSocket::bind("127.0.0.1:0").unwrap_err().kind(), refused);
    assert_eq!(Command::new(exe).spawn().unwrap_err().kind(), refused);
    assert_eq!(thread::Builder::new().spawn(|| ()).unwrap_err().kind(), refused);
    assert!(rustix::process::kill_process(getpid(), Signal::KILL).is_err());
    // Not through `malloc`: the one that may come with V8 ends the process instead of failing.
    // `Resource::Data` does not count the last two.
    for (mapping, len, error) in [
        (libc::MAP_PRIVATE, 3 << 30, ErrorKind::OutOfMemory),
        (libc::MAP_SHARED, 4096, refused),
        (libc::MAP_PRIVATE | libc::MAP_GROWSDOWN, 4096, refused),
    ] {
        let flags = mapping | libc::MAP_ANONYMOUS;
        // SAFETY: the kernel picks an address that nothing uses.
        let memory = unsafe { libc::mmap(ptr::null_mut(), len, 3, flags, -1, 0) };
        assert_eq!(memory, libc::MAP_FAILED);
        assert_eq!(io::Error::last_os_error().kind(), error);
    }
    // SAFETY: refused, and there is no memory at zero.
    assert_eq!(unsafe { libc::madvise(ptr::null_mut(), 4096, libc::MADV_HWPOISON) }, -1);
    assert_eq!(io::Error::last_os_error().kind(), refused);
    // SAFETY: neither changes what is in memory, and nothing is mapped at zero.
    let prctl = |option| unsafe { libc::prctl(option, 0, 0, 4096, c"v8".as_ptr()) };
    assert_eq!(prctl(libc::PR_SET_VMA), -1);
    // From the kernel, not from the filter: there is no memory to name.
    assert_ne!(io::Error::last_os_error().kind(), refused);
    assert_eq!(prctl(libc::PR_SET_DUMPABLE), -1);
    assert_eq!(io::Error::last_os_error().kind(), refused);
    let sum: u64 = vec![1; 1 << 20].iter().sum();
    assert_eq!(sum, 1 << 20);
    println!("still computes");
}

#[test]
fn a_locked_process_can_only_compute() {
    let args = ["--exact", "jail_tests::locked", "--ignored", "--nocapture"];
    let run = Command::new(std::env::current_exe().unwrap()).args(args).output().unwrap();
    let text = String::from_utf8_lossy(&run.stdout) + String::from_utf8_lossy(&run.stderr);
    assert!(run.status.success() && text.contains("still computes"), "{text}");
}

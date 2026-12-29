use std::{
    io,
    net::{SocketAddr, TcpListener},
};

use listenfd::ListenFd;

/// The listener on `addr` that systemd held since the last run, or a new one for it to hold. The
/// official client signs its player out when a request is refused, but waits for a slow answer.
pub(crate) fn listen(addr: SocketAddr, mut held: ListenFd) -> io::Result<TcpListener> {
    let taken = (0..held.len()).filter_map(|i| held.take_tcp_listener(i).ok().flatten());
    let mut taken: Vec<_> = taken.collect();
    if let Some(i) = taken.iter().position(|l| l.local_addr().is_ok_and(|a| a == addr)) {
        return Ok(taken.swap_remove(i));
    }
    #[cfg(target_os = "linux")]
    if !taken.is_empty() {
        tell_systemd(sd_notify::NotifyState::FdStoreRemove, &[]);
    }
    drop(taken);
    let listener = TcpListener::bind(addr)?;
    #[cfg(target_os = "linux")]
    tell_systemd(sd_notify::NotifyState::FdStore, &[std::os::fd::AsFd::as_fd(&listener)]);
    Ok(listener)
}

#[cfg(target_os = "linux")]
fn tell_systemd(what: sd_notify::NotifyState<'_>, fds: &[std::os::fd::BorrowedFd<'_>]) {
    let name = sd_notify::NotifyState::FdName("http");
    if let Err(e) = sd_notify::notify_with_fds(&[what, name], fds) {
        eprintln!("systemd will not hold the port during a restart: {e}");
    }
}

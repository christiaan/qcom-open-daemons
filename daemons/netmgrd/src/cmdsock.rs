// SPDX-License-Identifier: Apache-2.0

//! The netmgr command socket `/dev/socket/netmgr/netmgr_connect_socket`:
//! `AF_UNIX`, `SOCK_STREAM`, mode 0660, backlog 20, stale file unlinked
//! first (layer-2 doc, "Interfaces it provides", 2). Init creates the
//! directory (`/dev/socket/netmgr`, 0750 radio radio).
//!
//! TODO(doc open question 1): the wire format of the client's ping and
//! user commands (`netmgr_client_send_ping_msg`,
//! `netmgr_client_send_user_cmd`) is unknown. This milestone accepts
//! connections, logs what clients send (hex, so a phone test can capture
//! it) and never answers.

use std::io::{self, Read};
use std::os::unix::net::{UnixListener, UnixStream};

/// Hex dump of at most `max` bytes, for the log.
pub fn hex(b: &[u8], max: usize) -> String {
    let mut s: String = b
        .iter()
        .take(max)
        .map(|x| format!("{x:02x}"))
        .collect::<Vec<_>>()
        .join(" ");
    if b.len() > max {
        s.push_str(" ...");
    }
    s
}

#[cfg(any(target_os = "linux", target_os = "android"))]
pub fn listen(path: &str) -> io::Result<UnixListener> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::fs::PermissionsExt;

    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    // SAFETY: sockaddr_un is plain data; zero is a valid value.
    let mut sa: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    sa.sun_family = libc::AF_UNIX as libc::sa_family_t;
    let p = path.as_bytes();
    if p.len() >= sa.sun_path.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "socket path too long",
        ));
    }
    for (d, s) in sa.sun_path.iter_mut().zip(p) {
        *d = *s as libc::c_char;
    }
    // SAFETY: plain socket(2); the fd is owned below.
    let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fresh descriptor, owned from here on.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    // SAFETY: sa is a valid sockaddr_un of the given length.
    let r = unsafe {
        libc::bind(
            fd.as_raw_fd(),
            &sa as *const libc::sockaddr_un as *const libc::sockaddr,
            std::mem::size_of::<libc::sockaddr_un>() as libc::socklen_t,
        )
    };
    if r < 0 {
        return Err(io::Error::last_os_error());
    }
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o660))?;
    // SAFETY: fd is a bound stream socket.
    if unsafe { libc::listen(fd.as_raw_fd(), 20) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(UnixListener::from(fd))
}

/// Accepts clients on a thread of its own; each gets a thread that logs
/// what it sends until it disconnects.
pub fn serve(listener: UnixListener) {
    std::thread::spawn(move || {
        for (n, conn) in listener.incoming().enumerate() {
            match conn {
                Ok(s) => {
                    std::thread::spawn(move || client(n, s));
                }
                Err(e) => warn!("netmgr socket accept: {e}"),
            }
        }
    });
}

fn client(n: usize, mut s: UnixStream) {
    let cred = peer(&s);
    info!("netmgr client {n} connected ({cred}); protocol not implemented");
    let mut buf = [0u8; 1024];
    loop {
        match s.read(&mut buf) {
            Ok(0) => break,
            Ok(len) => info!(
                "netmgr client {n} sent {len} bytes: {}",
                hex(&buf[..len], 256)
            ),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => {
                warn!("netmgr client {n}: {e}");
                break;
            }
        }
    }
    info!("netmgr client {n} disconnected");
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn peer(s: &UnixStream) -> String {
    use std::os::fd::AsRawFd;
    // SAFETY: ucred is plain data; getsockopt fills it for SO_PEERCRED.
    let mut c: libc::ucred = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: c and len are valid for writing.
    let r = unsafe {
        libc::getsockopt(
            s.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            &mut c as *mut libc::ucred as *mut libc::c_void,
            &mut len,
        )
    };
    if r < 0 {
        return "peer unknown".into();
    }
    format!("pid {} uid {}", c.pid, c.uid)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn hex_dump() {
        assert_eq!(hex(&[1, 0xab, 0], 8), "01 ab 00");
        assert_eq!(hex(&[1, 2, 3], 2), "01 02 ...");
    }

    #[test]
    fn socket_mode_and_stale_file() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("netmgrd-open-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("netmgr_connect_socket");
        std::fs::write(&path, b"stale").unwrap();
        let p = path.to_str().unwrap();
        let l = listen(p).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o660);
        let mut c = UnixStream::connect(&path).unwrap();
        c.write_all(b"hi").unwrap();
        let (mut s, _) = l.accept().unwrap();
        let mut b = [0u8; 2];
        s.read_exact(&mut b).unwrap();
        assert_eq!(&b, b"hi");
        assert!(peer(&s).starts_with("pid "));
        drop(l);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

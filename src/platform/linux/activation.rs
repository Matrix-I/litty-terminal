//! Linux primitives of the activation sockets in `platform::activation`.
use super::native::wayland_activation;
use crate::platform::activation::uid;
use std::{io, os::{fd::{AsRawFd, FromRawFd}, unix::net::UnixStream}, path::{Path, PathBuf}};

pub(crate) use super::activation_wire::{decode, encode};
#[cfg(test)]
pub(crate) use wayland_activation::{take_external_token, tests::TOKEN_TESTS};

pub(crate) fn nonce() -> io::Result<[u8; 16]> {
    let mut bytes = [0; 16];
    let mut filled = 0;
    while filled < bytes.len() {
        let rest = &mut bytes[filled..];
        // SAFETY: getrandom writes at most `rest.len()` bytes into `rest`.
        let read = unsafe { libc::getrandom(rest.as_mut_ptr().cast(), rest.len(), 0) };
        if read < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        filled += read as usize;
    }
    Ok(bytes)
}
pub(crate) fn default_root() -> PathBuf {
    root_in(std::env::var_os("XDG_RUNTIME_DIR"))
}
/// `$XDG_RUNTIME_DIR/litty-a1` (per user, 0700, cleared at logout), else a
/// fixed per-user name in /tmp.
pub(crate) fn root_in(runtime: Option<std::ffi::OsString>) -> PathBuf {
    match runtime.filter(|dir| Path::new(dir).is_absolute()) {
        Some(dir) => Path::new(&dir).join("litty-a1"),
        None => PathBuf::from(format!("/tmp/litty-a1-{}", uid())),
    }
}
/// An unconnected socket, close-on-exec from the moment it exists: a process
/// started meanwhile on another thread must not inherit it.
pub(crate) fn stream_socket() -> io::Result<UnixStream> {
    // SAFETY: no pointers; returns a newly owned descriptor on success.
    let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd` is fresh, and nothing else owns it.
    Ok(unsafe { UnixStream::from_raw_fd(fd) })
}
/// The user at the other end of a connected socket.
pub(crate) fn peer_uid(stream: &UnixStream) -> io::Result<u32> {
    let mut cred = libc::ucred { pid: 0, uid: 0, gid: 0 };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: SO_PEERCRED writes at most `len` bytes of one ucred for the connected socket.
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut cred as *mut libc::ucred).cast(),
            &mut len,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    if len as usize != std::mem::size_of::<libc::ucred>() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "activation peer owner mismatch",
        ));
    }
    Ok(cred.uid)
}
/// The token the launcher gave this process, which stays usable here.
pub(crate) fn startup_token() -> Option<String> {
    wayland_activation::startup_token_peek()
}
/// Keep a token another process sent for the next explicit focus.
pub(crate) fn offer_token(token: &str) {
    wayland_activation::offer_activation_token(token);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_registry_is_in_the_runtime_dir() {
        assert_eq!(root_in(Some("/run/user/1000".into())), PathBuf::from("/run/user/1000/litty-a1"));
        let fallback = PathBuf::from(format!("/tmp/litty-a1-{}", uid()));
        assert_eq!(root_in(Some("relative".into())), fallback);
        assert_eq!(root_in(Some("".into())), fallback);
        assert_eq!(root_in(None), fallback);
    }
}

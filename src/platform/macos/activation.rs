//! macOS primitives of the activation sockets in `platform::activation`.
use crate::platform::activation::{self as wire, ActivationRequest, uid};
use std::{io, os::{fd::AsRawFd, unix::net::UnixStream}, path::PathBuf};

pub(crate) fn nonce() -> io::Result<[u8; 16]> {
    let mut bytes = [0; 16];
    // SAFETY: arc4random_buf fills exactly the writable bytes passed here.
    unsafe { libc::arc4random_buf(bytes.as_mut_ptr().cast(), bytes.len()) };
    Ok(bytes)
}
/// A fixed per-user name in /tmp.
pub(crate) fn default_root() -> PathBuf {
    PathBuf::from(format!("/tmp/litty-a1-{}", uid()))
}
/// The user at the other end of a connected socket.
pub(crate) fn peer_uid(stream: &UnixStream) -> io::Result<u32> {
    let (mut user, mut group) = (0, 0);
    // SAFETY: getpeereid writes the uid/gid for the connected Unix socket.
    if unsafe { libc::getpeereid(stream.as_raw_fd(), &mut user, &mut group) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(user)
}
/// `request` as a frame. Launcher tokens exist only on Wayland, so one here is
/// an error instead of being lost.
pub(crate) fn encode(request: &ActivationRequest, token: Option<&str>) -> io::Result<Vec<u8>> {
    if token.is_some() {
        return Err(wire::invalid());
    }
    request.encode()
}
pub(crate) fn decode(bytes: &[u8]) -> io::Result<(ActivationRequest, Option<String>)> {
    Ok((ActivationRequest::decode(bytes)?, None))
}
pub(crate) fn startup_token() -> Option<String> { None }
pub(crate) fn offer_token(_token: &str) {}

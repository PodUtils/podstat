// SPDX-License-Identifier: 0BSD
//! Raw Linux `AF_NETLINK` `NETLINK_ROUTE` socket dump transport.

#[cfg(target_os = "linux")]
use super::{align4, read_i32_ne, read_u16_ne, read_u32_ne};
use std::io;

#[cfg(target_os = "linux")]
struct FdGuard(libc::c_int);

#[cfg(target_os = "linux")]
impl Drop for FdGuard {
    fn drop(&mut self) {
        // SAFETY: `self.0` is an owned file descriptor returned by `libc::socket`.
        unsafe {
            libc::close(self.0);
        }
    }
}

/// Send one `NLM_F_REQUEST | NLM_F_DUMP` message over `NETLINK_ROUTE` and collect replies.
#[cfg(target_os = "linux")]
pub(crate) fn netlink_dump(msg_type: u16, req_body: &[u8]) -> io::Result<Vec<(u16, Vec<u8>)>> {
    const NLMSG_NOOP: u16 = 1;
    const NLMSG_ERROR: u16 = 2;
    const NLMSG_DONE: u16 = 3;
    const NLM_F_REQUEST: u16 = 0x0001;
    const NLM_F_MULTI: u16 = 0x0002;
    const NLM_F_DUMP: u16 = 0x0300;

    // SAFETY: Standard Linux `AF_NETLINK` socket creation.
    let fd = unsafe { libc::socket(libc::AF_NETLINK, libc::SOCK_RAW | libc::SOCK_CLOEXEC, libc::NETLINK_ROUTE) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let _guard = FdGuard(fd);

    // SAFETY: Zeroed `timeval` and `sockaddr_nl` initialized per Linux ABI.
    unsafe {
        let mut tv: libc::timeval = std::mem::zeroed();
        tv.tv_sec = 2;
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_RCVTIMEO,
            (&raw const tv).cast(),
            std::mem::size_of::<libc::timeval>() as libc::socklen_t,
        );
        let mut local: libc::sockaddr_nl = std::mem::zeroed();
        local.nl_family = libc::AF_NETLINK as libc::sa_family_t;
        if libc::bind(fd, (&raw const local).cast(), std::mem::size_of::<libc::sockaddr_nl>() as libc::socklen_t) < 0 {
            return Err(io::Error::last_os_error());
        }
    }

    let total_len = 16 + req_body.len();
    let mut req = Vec::with_capacity(align4(total_len));
    req.extend_from_slice(&(total_len as u32).to_ne_bytes());
    req.extend_from_slice(&msg_type.to_ne_bytes());
    req.extend_from_slice(&(NLM_F_REQUEST | NLM_F_DUMP).to_ne_bytes());
    req.extend_from_slice(&1u32.to_ne_bytes());
    req.extend_from_slice(&0u32.to_ne_bytes());
    req.extend_from_slice(req_body);
    req.resize(align4(total_len), 0);

    // SAFETY: Sending bounded request buffer to kernel netlink address (`nl_pid = 0`).
    let sent = unsafe {
        let mut kernel: libc::sockaddr_nl = std::mem::zeroed();
        kernel.nl_family = libc::AF_NETLINK as libc::sa_family_t;
        libc::sendto(
            fd,
            req.as_ptr().cast(),
            req.len(),
            0,
            (&raw const kernel).cast(),
            std::mem::size_of::<libc::sockaddr_nl>() as libc::socklen_t,
        )
    };
    if sent < 0 {
        return Err(io::Error::last_os_error());
    }

    const MAX_RECV_BUF: usize = 1024 * 1024;
    let mut out = Vec::new();
    let mut buf = vec![0u8; 32768];
    loop {
        // Peek full datagram size so large netlink dumps do not truncate NLMSG_DONE.
        // SAFETY: Zero-length peek with MSG_PEEK | MSG_TRUNC does not write into `buf`.
        let peek = unsafe { libc::recv(fd, buf.as_mut_ptr().cast(), 0, libc::MSG_PEEK | libc::MSG_TRUNC) };
        if peek < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        if peek == 0 {
            break;
        }
        let needed = (peek as usize).min(MAX_RECV_BUF);
        if needed > buf.len() {
            buf.resize(needed, 0);
        }

        // SAFETY: Receiving into valid mutable buffer `buf`.
        let n = unsafe { libc::recv(fd, buf.as_mut_ptr().cast(), buf.len(), 0) };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        let n = n as usize;
        if n == 0 {
            break;
        }
        let mut off = 0usize;
        let mut done = false;
        while n.saturating_sub(off) >= 16 {
            let nl_len = read_u32_ne(&buf, off).unwrap_or(0) as usize;
            let nl_type = read_u16_ne(&buf, off + 4).unwrap_or(0);
            let nl_flags = read_u16_ne(&buf, off + 6).unwrap_or(0);
            if nl_len < 16 || nl_len > n - off {
                break;
            }
            let msg = &buf[off..off + nl_len];
            if nl_type == NLMSG_DONE {
                done = true;
                break;
            }
            if nl_type == NLMSG_ERROR {
                if let Some(code) = read_i32_ne(msg, 16)
                    && code != 0
                {
                    return Err(io::Error::from_raw_os_error(code.saturating_neg()));
                }
            } else if nl_type != NLMSG_NOOP {
                out.push((nl_type, msg[16..].to_vec()));
            }
            if (nl_flags & NLM_F_MULTI) == 0 {
                done = true;
            }
            let step = align4(nl_len);
            if step == 0 || step > n - off {
                break;
            }
            off += step;
        }
        if done {
            break;
        }
    }
    Ok(out)
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn netlink_dump(_msg_type: u16, _req_body: &[u8]) -> io::Result<Vec<(u16, Vec<u8>)>> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "netlink requires linux"))
}

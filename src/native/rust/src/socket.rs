// SPDX-License-Identifier: Apache-2.0
//! Blocking Linux sockets. There is deliberately no read timeout on long polls.
use alloc::{ffi::CString, vec::Vec};
use core::{ffi::CStr, ptr};

pub struct Socket(i32);

impl Drop for Socket {
    fn drop(&mut self) {
        unsafe { libc::close(self.0) };
    }
}

fn errno() -> i32 {
    unsafe { *libc::__errno_location() }
}

impl Socket {
    pub fn open(host: &CStr, port: &CStr) -> Option<Self> {
        // getaddrinfo owns the linked list until freeaddrinfo. The socket
        // does not retain any of the addresses passed to connect.
        unsafe {
            let mut hints: libc::addrinfo = core::mem::zeroed();
            hints.ai_socktype = libc::SOCK_STREAM;
            hints.ai_flags = libc::AI_NUMERICSERV;
            let mut list = ptr::null_mut();
            if libc::getaddrinfo(host.as_ptr(), port.as_ptr(), &hints, &mut list) != 0 {
                return None;
            }
            let mut p = list;
            let mut result = None;
            while let Some(addr) = p.as_ref() {
                p = addr.ai_next;
                let fd = libc::socket(addr.ai_family, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0);
                if fd < 0 {
                    continue;
                }
                let s = Self(fd);
                let mut timeout = libc::timeval {
                    tv_sec: 1,
                    tv_usec: 0,
                };
                if !s.option(libc::SOL_SOCKET, libc::SO_SNDTIMEO, &timeout)
                    || libc::connect(fd, addr.ai_addr, addr.ai_addrlen) != 0
                {
                    continue;
                }
                timeout.tv_sec = 0;
                if s.option(libc::SOL_SOCKET, libc::SO_SNDTIMEO, &timeout)
                    && s.option(libc::IPPROTO_TCP, libc::TCP_NODELAY, &1i32)
                {
                    result = Some(s);
                    break;
                }
            }
            libc::freeaddrinfo(list);
            result
        }
    }

    fn option<T>(&self, level: i32, name: i32, v: &T) -> bool {
        unsafe {
            libc::setsockopt(
                self.0,
                level,
                name,
                ptr::from_ref(v).cast(),
                size_of::<T>() as _,
            ) == 0
        }
    }

    // Reconnect on idle FIN/RST or unexpected data. Never replay a request
    // after a failed exchange: the Runtime API may already have consumed it.
    pub fn idle(&self) -> bool {
        let mut b = 0u8;
        unsafe {
            libc::recv(
                self.0,
                ptr::from_mut(&mut b).cast(),
                1,
                libc::MSG_DONTWAIT | libc::MSG_PEEK,
            ) < 0
                && errno() == libc::EAGAIN
        }
    }

    pub fn send(&self, mut data: &[u8]) -> Option<()> {
        while !data.is_empty() {
            let n =
                unsafe { libc::send(self.0, data.as_ptr().cast(), data.len(), libc::MSG_NOSIGNAL) };
            if n < 0 && errno() == libc::EINTR {
                continue;
            }
            if n <= 0 {
                return None;
            }
            data = &data[n as usize..];
        }
        Some(())
    }

    /// Read directly into uninitialized spare capacity. Only expose the bytes
    /// that recv actually wrote. A zero return is EOF.
    pub fn read(&self, buf: &mut Vec<u8>, limit: usize) -> Option<usize> {
        let room = limit.checked_sub(buf.len())?;
        if room == 0 {
            return None;
        }
        if buf.len() == buf.capacity() {
            buf.try_reserve_exact(room.min(buf.len().max(8192))).ok()?;
        }
        loop {
            let tail = buf.spare_capacity_mut();
            let n =
                unsafe { libc::recv(self.0, tail.as_mut_ptr().cast(), tail.len().min(room), 0) };
            if n < 0 && errno() == libc::EINTR {
                continue;
            }
            let n = usize::try_from(n).ok()?;
            unsafe { buf.set_len(buf.len() + n) };
            return Some(n);
        }
    }
}

pub struct Endpoint {
    host: CString,
    port: CString,
    pub common: Vec<u8>,
    pub next: Vec<u8>,
}

impl Endpoint {
    pub fn parse(authority: &str) -> Option<Self> {
        let (host, port) = authority.rsplit_once(':')?;
        let host = host
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .unwrap_or(host);
        if host.is_empty()
            || !host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-_:".contains(&b))
            || !port.bytes().all(|b| b.is_ascii_digit())
            || port.parse::<u16>().ok()? == 0
        {
            return None;
        }
        let common = [
            b" HTTP/1.1\r\nHost: ".as_slice(),
            authority.as_bytes(),
            b"\r\nUser-Agent: aws-lambda-ric-rust/0.1\r\nAccept: */*\r\n",
        ]
        .concat();
        let next = [
            b"GET /2018-06-01/runtime/invocation/next".as_slice(),
            &common,
            b"\r\n",
        ]
        .concat();
        Some(Self {
            host: CString::new(host).ok()?,
            port: CString::new(port).ok()?,
            common,
            next,
        })
    }

    pub fn connect(&self) -> Option<Socket> {
        Socket::open(&self.host, &self.port)
    }
}

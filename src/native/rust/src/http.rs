// SPDX-License-Identifier: Apache-2.0
//! Parse in the receive buffer. Offsets survive reallocation and the handoff
//! from a libuv worker to the JS thread.
use crate::socket::Socket;
use alloc::vec::Vec;
use core::{ffi::CStr, ops::Range};
use httparse::Status;

const MAX_HEAD: usize = 128 * 1024;
const MAX_WIRE: usize = 32 * 1024 * 1024;

pub const KEYS: [&CStr; 7] = [
    c"lambda-runtime-deadline-ms",
    c"lambda-runtime-aws-request-id",
    c"lambda-runtime-trace-id",
    c"lambda-runtime-invoked-function-arn",
    c"lambda-runtime-client-context",
    c"lambda-runtime-cognito-identity",
    c"lambda-runtime-aws-tenant-id",
];

#[derive(Default)]
pub struct Response {
    pub code: u16,
    pub reusable: bool,
    pub body: usize,
    pub fields: [Option<Range<usize>>; KEYS.len()],
}

fn more(s: &Socket, buf: &mut Vec<u8>, limit: usize) -> Option<()> {
    (s.read(buf, limit)? > 0).then_some(())
}

fn fill(s: &Socket, buf: &mut Vec<u8>, end: usize) -> Option<()> {
    if end > MAX_WIRE {
        return None;
    }
    if end > buf.len() {
        buf.try_reserve_exact(end - buf.len()).ok()?;
        while buf.len() < end {
            more(s, buf, end)?;
        }
    }
    Some(())
}

pub fn receive(s: &Socket, buf: &mut Vec<u8>, poll: bool) -> Option<Response> {
    buf.clear();
    more(s, buf, MAX_HEAD)?;
    let mut start = 0;
    loop {
        let mut headers = [httparse::EMPTY_HEADER; 128];
        let mut head = httparse::Response::new(&mut headers);
        let Status::Complete(n) = head.parse(&buf[start..]).ok()? else {
            more(s, buf, MAX_HEAD)?;
            continue;
        };
        start += n;
        let code = head.code?;
        if code == 101 {
            return None;
        }
        if (100..200).contains(&code) {
            continue;
        }
        let mut r = Response {
            code,
            reusable: head.version == Some(1),
            body: start,
            ..Response::default()
        };
        let mut len = None;
        let mut chunked = false;
        for h in head.headers {
            let name = h.name.as_bytes();
            if name.eq_ignore_ascii_case(b"content-length") {
                if len.is_some() || !h.value.iter().all(u8::is_ascii_digit) {
                    return None;
                }
                len = Some(core::str::from_utf8(h.value).ok()?.parse::<usize>().ok()?);
            } else if name.eq_ignore_ascii_case(b"transfer-encoding") {
                if chunked || !h.value.eq_ignore_ascii_case(b"chunked") {
                    return None;
                }
                chunked = true;
            } else if name.eq_ignore_ascii_case(b"connection") {
                if h.value
                    .split(|&b| b == b',')
                    .any(|v| v.trim_ascii().eq_ignore_ascii_case(b"close"))
                {
                    r.reusable = false;
                }
            } else if poll {
                if let Some(i) = KEYS
                    .iter()
                    .position(|k| name.eq_ignore_ascii_case(k.to_bytes()))
                {
                    let pos = if h.value.is_empty() {
                        0
                    } else {
                        h.value.as_ptr() as usize - buf.as_ptr() as usize
                    };
                    r.fields[i].get_or_insert(pos..pos + h.value.len());
                }
            }
        }
        if chunked && len.is_some() {
            return None;
        }
        if code == 204 || code == 304 {
            if buf.len() != start {
                return None;
            }
        } else if chunked {
            chunks(s, buf, start)?;
        } else if let Some(len) = len {
            let end = start.checked_add(len)?;
            fill(s, buf, end)?;
            if buf.len() != end {
                return None;
            }
        } else {
            r.reusable = false;
            while s.read(buf, MAX_WIRE + 1)? != 0 {}
        }
        return Some(r);
    }
}

// Decode in place. The read cursor includes chunk framing, so MAX_WIRE
// bounds total input even for many tiny chunks.
fn chunks(s: &Socket, buf: &mut Vec<u8>, mut pos: usize) -> Option<()> {
    let mut out = pos;
    loop {
        let (n, size) = match httparse::parse_chunk_size(&buf[pos..]).ok()? {
            Status::Complete(pair) => pair,
            Status::Partial => {
                if buf.len() - pos > MAX_HEAD {
                    return None;
                }
                more(s, buf, MAX_WIRE)?;
                continue;
            }
        };
        pos += n;
        if size == 0 {
            break;
        }
        let end = pos.checked_add(usize::try_from(size).ok()?)?;
        let next = end.checked_add(2)?;
        // Let capacity grow geometrically across chunks.
        if next > MAX_WIRE {
            return None;
        }
        while buf.len() < next {
            more(s, buf, MAX_WIRE)?;
        }
        if &buf[end..next] != b"\r\n" {
            return None;
        }
        buf.copy_within(pos..end, out);
        out += end - pos;
        pos = next;
    }
    loop {
        let mut trailers = [httparse::EMPTY_HEADER; 128];
        match httparse::parse_headers(&buf[pos..], &mut trailers).ok()? {
            Status::Complete((n, _)) if pos + n == buf.len() && n <= MAX_HEAD => {
                buf.truncate(out);
                return Some(());
            }
            Status::Partial if buf.len() - pos < MAX_HEAD => more(s, buf, MAX_WIRE)?,
            _ => return None,
        }
    }
}

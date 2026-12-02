// SPDX-License-Identifier: Apache-2.0
use crate::{
    http::{self, Response},
    napi::*,
    socket::{Endpoint, Socket},
};
use alloc::{boxed::Box, sync::Arc, vec::Vec};
use core::ptr::null_mut;

// One pool per Node environment. Only the owning JS thread touches it.
// Each async work item borrows nothing from the pool and owns its socket.
struct Pool {
    endpoint: Arc<Endpoint>,
    #[allow(clippy::vec_box)] // reuse the stable addresses passed to Node
    idle: Vec<Box<Session>>,
}

struct Session {
    endpoint: Arc<Endpoint>,
    socket: Option<Socket>,
    bytes: Vec<u8>,
    response: Option<Response>,
    work: Handle,
    deferred: Handle,
}

unsafe extern "C" fn finalize(_: Env, data: Handle, _: Handle) {
    drop(unsafe { Box::from_raw(data.cast::<Pool>()) });
}

fn pool(env: Env) -> Result<*mut Pool> {
    let mut data = null_mut();
    check(unsafe { napi_get_instance_data(env, &mut data) })?;
    if data.is_null() {
        return Err(());
    }
    Ok(data.cast())
}

fn take(env: Env) -> Result<Box<Session>> {
    // No Node calls while this exclusive borrow is live.
    let pool = unsafe { &mut *pool(env)? };
    Ok(pool.idle.pop().unwrap_or_else(|| {
        Box::new(Session {
            endpoint: pool.endpoint.clone(),
            socket: None,
            bytes: Vec::with_capacity(8192),
            response: None,
            work: null_mut(),
            deferred: null_mut(),
        })
    }))
}

fn put(env: Env, mut session: Box<Session>) {
    if let Ok(p) = pool(env) {
        let pool = unsafe { &mut *p };
        if pool.idle.len() < 4 {
            session.work = null_mut();
            session.deferred = null_mut();
            session.response = None;
            session.bytes.clear();
            if session.bytes.capacity() > 8 * 1024 * 1024 {
                session.bytes = Vec::with_capacity(8192);
            }
            pool.idle.push(session);
        }
    }
}

impl Session {
    fn exchange(&mut self, poll: bool) -> Option<Response> {
        let socket = self
            .socket
            .take()
            .filter(Socket::idle)
            .or_else(|| self.endpoint.connect())?;
        socket.send(if poll {
            &self.endpoint.next
        } else {
            &self.bytes
        })?;
        let response = http::receive(&socket, &mut self.bytes, poll)?;
        if response.reusable {
            self.socket = Some(socket);
        }
        Some(response)
    }

    fn invocation(&self, env: Env, r: &Response) -> Result<Handle> {
        let headers = env.object()?;
        for (i, key) in http::KEYS.iter().enumerate() {
            let bytes = &self.bytes[r.fields[i].clone().unwrap_or_default()];
            if i >= 4 && bytes.is_empty() {
                continue;
            }
            let v = if i == 0 {
                let ms = core::str::from_utf8(bytes)
                    .ok()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0);
                env.number(ms)?
            } else {
                env.string(bytes)?
            };
            env.set(headers, key, v)?;
        }
        let obj = env.object()?;
        env.set(obj, c"bodyJson", env.string(&self.bytes[r.body..])?)?;
        env.set(obj, c"headers", headers)?;
        Ok(obj)
    }

    fn prepare(&mut self, env: Env, args: [Handle; 3], error: bool) -> Result<()> {
        let buf = &mut self.bytes;
        buf.extend_from_slice(b"POST /2018-06-01/runtime/invocation/");
        let start = buf.len();
        env.append(buf, args[0])?;
        // The TS wrapper already ran encodeURIComponent. Preserve % escapes.
        if !buf[start..]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.!~*'()%".contains(b))
        {
            return Err(());
        }
        buf.extend_from_slice(if error { b"/error" } else { b"/response" });
        buf.extend_from_slice(&self.endpoint.common);
        if error {
            let start = buf.len();
            buf.extend_from_slice(b"Lambda-Runtime-Function-XRay-Error-Cause: ");
            let val = buf.len();
            env.append(buf, args[2])?;
            if buf.len() == val {
                buf.truncate(start);
            } else {
                if buf[val..]
                    .iter()
                    .any(|b| b.is_ascii_control() && *b != b'\t')
                {
                    return Err(());
                }
                buf.extend_from_slice(b"\r\n");
            }
        }
        // Backfill the length into HTTP optional whitespace. The V8 string
        // is encoded straight into the final packet, with no staging copy.
        buf.extend_from_slice(
            b"Content-Type: application/json\r\nContent-Length:                     \r\n\r\n",
        );
        let body = buf.len();
        env.append(buf, args[1])?;
        let mut n = buf.len() - body;
        let mut pos = body - 4;
        loop {
            pos -= 1;
            buf[pos] = b'0' + (n % 10) as u8;
            n /= 10;
            if n == 0 {
                break;
            }
        }
        Ok(())
    }
}

fn post(env: Env, info: Handle, error: bool) -> Result<Handle> {
    let args = env.args(info, if error { 3 } else { 2 })?;
    let mut session = take(env)?;
    if session.prepare(env, args, error).is_err() {
        put(env, session);
        return env.invalid(c"Wrong arguments");
    }
    // Upstream's synchronous methods return null even when the POST fails.
    if !session
        .exchange(false)
        .is_some_and(|r| (200..300).contains(&r.code))
    {
        let msg = b"Failed to post invocation result to the Lambda Runtime API\n";
        unsafe { libc::write(2, msg.as_ptr().cast(), msg.len()) };
    }
    put(env, session);
    env.null()
}

unsafe extern "C" fn done(env: Env, info: Handle) -> Handle {
    env.finish(post(env, info, false))
}
unsafe extern "C" fn error(env: Env, info: Handle) -> Handle {
    env.finish(post(env, info, true))
}

unsafe extern "C" fn execute(_: Env, data: Handle) {
    // Node runs complete after execute. The JS thread cannot touch the
    // session while queued. No Node handles are used on this thread.
    let s = unsafe { &mut *data.cast::<Session>() };
    s.response = s.exchange(true);
}

unsafe extern "C" fn complete(env: Env, status: i32, data: Handle) {
    let s = unsafe { Box::from_raw(data.cast::<Session>()) };
    unsafe { napi_delete_async_work(env, s.work) };
    let deferred = s.deferred;
    let result = match &s.response {
        Some(r) if !(200..300).contains(&r.code) => Err(i32::from(r.code)),
        Some(r) if status == 0 && r.fields[1].is_some() => s.invocation(env, r).map_err(|()| -1),
        _ => Err(-1),
    };
    put(env, s);
    match result {
        Ok(v) => {
            unsafe { napi_resolve_deferred(env, deferred, v) };
        }
        Err(code) => {
            let _ = env.reject(deferred, code);
        }
    }
}

fn queue(env: Env) -> Result<Handle> {
    let mut s = take(env)?;
    let name = env.string(b"Lambda.next")?;
    let mut promise = null_mut();
    check(unsafe { napi_create_promise(env, &mut s.deferred, &mut promise) })?;
    // Transfer the box to complete only if the work was successfully queued.
    // On either setup failure we still own it and must settle the promise.
    let data = Box::into_raw(s);
    unsafe {
        let mut work = null_mut();
        if napi_create_async_work(
            env,
            null_mut(),
            name,
            execute,
            complete,
            data.cast(),
            &mut work,
        ) == 0
        {
            (*data).work = work;
            if napi_queue_async_work(env, work) == 0 {
                return Ok(promise);
            }
            napi_delete_async_work(env, work);
        }
        let s = Box::from_raw(data);
        env.reject(s.deferred, -1)?;
    }
    Ok(promise)
}

unsafe extern "C" fn next(env: Env, _: Handle) -> Handle {
    env.finish(queue(env))
}

fn register(env: Env, exports: Handle) -> Result<Handle> {
    let endpoint = env
        .endpoint()
        .ok()
        .and_then(|s| Endpoint::parse(core::str::from_utf8(&s).ok()?));
    let Some(endpoint) = endpoint else {
        return env.invalid(c"Expected AWS_LAMBDA_RUNTIME_API=host:port");
    };
    let data = Box::into_raw(Box::new(Pool {
        endpoint: Arc::new(endpoint),
        idle: Vec::new(),
    }));
    if unsafe { napi_set_instance_data(env, data.cast(), finalize, null_mut()) } != 0 {
        drop(unsafe { Box::from_raw(data) });
        return Err(());
    }
    env.register(exports, c"next", next)?;
    env.register(exports, c"done", done)?;
    env.register(exports, c"error", error)?;
    Ok(exports)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn napi_register_module_v1(env: Env, exports: Handle) -> Handle {
    env.finish(register(env, exports))
}

// SPDX-License-Identifier: Apache-2.0
//! Small subset of the stable Node-API C ABI. Handles are scoped to the
//! current JS callback, except for deferreds and async work handles.
use alloc::vec::Vec;
use core::{
    ffi::{CStr, c_char, c_void},
    ptr::{null, null_mut},
};

pub type Handle = *mut c_void;
pub type Result<T> = core::result::Result<T, ()>;
type Callback = unsafe extern "C" fn(Env, Handle) -> Handle;
#[derive(Clone, Copy)]
#[repr(transparent)]
pub struct Env(Handle);

unsafe extern "C" {
    fn napi_create_function(
        e: Env,
        name: *const c_char,
        len: usize,
        cb: Callback,
        data: Handle,
        out: *mut Handle,
    ) -> i32;
    fn napi_get_cb_info(
        e: Env,
        info: Handle,
        argc: *mut usize,
        argv: *mut Handle,
        this: *mut Handle,
        data: *mut Handle,
    ) -> i32;
    fn napi_create_string_utf8(e: Env, bytes: *const u8, len: usize, out: *mut Handle) -> i32;
    fn napi_get_value_string_utf8(
        e: Env,
        value: Handle,
        buf: *mut u8,
        len: usize,
        written: *mut usize,
    ) -> i32;
    fn napi_create_object(e: Env, out: *mut Handle) -> i32;
    fn napi_create_double(e: Env, n: f64, out: *mut Handle) -> i32;
    fn napi_set_named_property(e: Env, obj: Handle, key: *const c_char, value: Handle) -> i32;
    fn napi_get_named_property(e: Env, obj: Handle, key: *const c_char, out: *mut Handle) -> i32;
    fn napi_get_null(e: Env, out: *mut Handle) -> i32;
    fn napi_get_global(e: Env, out: *mut Handle) -> i32;
    fn napi_throw_type_error(e: Env, code: *const c_char, msg: *const c_char) -> i32;
    fn napi_throw_error(e: Env, code: *const c_char, msg: *const c_char) -> i32;
    fn napi_create_error(e: Env, code: Handle, msg: Handle, out: *mut Handle) -> i32;
    fn napi_is_exception_pending(e: Env, out: *mut bool) -> i32;
    fn napi_get_and_clear_last_exception(e: Env, out: *mut Handle) -> i32;
    pub fn napi_set_instance_data(
        e: Env,
        data: Handle,
        finalize: unsafe extern "C" fn(Env, Handle, Handle),
        hint: Handle,
    ) -> i32;
    pub fn napi_get_instance_data(e: Env, out: *mut Handle) -> i32;
    pub fn napi_create_promise(e: Env, deferred: *mut Handle, out: *mut Handle) -> i32;
    pub fn napi_resolve_deferred(e: Env, deferred: Handle, value: Handle) -> i32;
    pub fn napi_reject_deferred(e: Env, deferred: Handle, value: Handle) -> i32;
    pub fn napi_create_async_work(
        e: Env,
        resource: Handle,
        name: Handle,
        execute: unsafe extern "C" fn(Env, Handle),
        complete: unsafe extern "C" fn(Env, i32, Handle),
        data: Handle,
        work: *mut Handle,
    ) -> i32;
    pub fn napi_queue_async_work(e: Env, work: Handle) -> i32;
    pub fn napi_delete_async_work(e: Env, work: Handle) -> i32;
}

pub fn check(status: i32) -> Result<()> {
    if status == 0 { Ok(()) } else { Err(()) }
}

fn value(f: impl FnOnce(*mut Handle) -> i32) -> Result<Handle> {
    let mut out = null_mut();
    check(f(&mut out))?;
    Ok(out)
}

impl Env {
    pub fn register(self, exports: Handle, name: &CStr, cb: Callback) -> Result<()> {
        let f = value(|out| unsafe {
            napi_create_function(
                self,
                name.as_ptr(),
                name.to_bytes().len(),
                cb,
                null_mut(),
                out,
            )
        })?;
        self.set(exports, name, f)
    }

    pub fn endpoint(self) -> Result<Vec<u8>> {
        let mut v = value(|out| unsafe { napi_get_global(self, out) })?;
        for key in [c"process", c"env", c"AWS_LAMBDA_RUNTIME_API"] {
            v = value(|out| unsafe { napi_get_named_property(self, v, key.as_ptr(), out) })?;
        }
        let mut bytes = Vec::new();
        self.append(&mut bytes, v)?;
        Ok(bytes)
    }

    pub fn args(self, info: Handle, n: usize) -> Result<[Handle; 3]> {
        let mut args = [null_mut(); 3];
        let mut argc = args.len();
        check(unsafe {
            napi_get_cb_info(
                self,
                info,
                &mut argc,
                args.as_mut_ptr(),
                null_mut(),
                null_mut(),
            )
        })?;
        if argc < n {
            let msg = if n == 2 {
                c"Wrong number of arguments, expected 2"
            } else {
                c"Wrong number of arguments, expected 3"
            };
            return self.invalid(msg);
        }
        Ok(args)
    }

    // Write UTF-8 directly to the send buffer. On a warm connection the
    // existing capacity usually saves a full V8 UTF-8 length scan. V8 can
    // stop up to 3 bytes early at a code point boundary, plus the NUL.
    pub fn append(self, buf: &mut Vec<u8>, v: Handle) -> Result<()> {
        let mut n = 0;
        unsafe {
            let tail = buf.spare_capacity_mut();
            if tail.len() > 4 {
                check(napi_get_value_string_utf8(
                    self,
                    v,
                    tail.as_mut_ptr().cast(),
                    tail.len(),
                    &mut n,
                ))?;
                if n < tail.len() - 4 {
                    buf.set_len(buf.len() + n);
                    return Ok(());
                }
            }
            check(napi_get_value_string_utf8(self, v, null_mut(), 0, &mut n))?;
            buf.try_reserve(n + 5).map_err(|_| ())?;
            let tail = buf.spare_capacity_mut();
            check(napi_get_value_string_utf8(
                self,
                v,
                tail.as_mut_ptr().cast(),
                n + 1,
                &mut n,
            ))?;
            buf.set_len(buf.len() + n);
        }
        Ok(())
    }

    pub fn object(self) -> Result<Handle> {
        value(|out| unsafe { napi_create_object(self, out) })
    }
    pub fn string(self, bytes: &[u8]) -> Result<Handle> {
        value(|out| unsafe { napi_create_string_utf8(self, bytes.as_ptr(), bytes.len(), out) })
    }
    pub fn number(self, n: u64) -> Result<Handle> {
        value(|out| unsafe { napi_create_double(self, n as f64, out) })
    }
    pub fn null(self) -> Result<Handle> {
        value(|out| unsafe { napi_get_null(self, out) })
    }
    pub fn set(self, obj: Handle, key: &CStr, v: Handle) -> Result<()> {
        check(unsafe { napi_set_named_property(self, obj, key.as_ptr(), v) })
    }
    pub fn invalid<T>(self, msg: &CStr) -> Result<T> {
        unsafe { napi_throw_type_error(self, null(), msg.as_ptr()) };
        Err(())
    }
    fn pending(self) -> bool {
        let mut pending = false;
        unsafe { napi_is_exception_pending(self, &mut pending) };
        pending
    }
    pub fn finish(self, result: Result<Handle>) -> Handle {
        result.unwrap_or_else(|()| {
            if !self.pending() {
                unsafe {
                    napi_throw_error(self, null(), c"Runtime client Node-API failure".as_ptr())
                };
            }
            null_mut()
        })
    }
    pub fn reject(self, deferred: Handle, code: i32) -> Result<()> {
        let err = if self.pending() {
            value(|out| unsafe { napi_get_and_clear_last_exception(self, out) })?
        } else {
            let msg = self.string(
                &[
                    b"Failed to get next invocation, error ".as_slice(),
                    alloc::string::ToString::to_string(&code).as_bytes(),
                ]
                .concat(),
            )?;
            value(|out| unsafe { napi_create_error(self, null_mut(), msg, out) })?
        };
        check(unsafe { napi_reject_deferred(self, deferred, err) })
    }
}

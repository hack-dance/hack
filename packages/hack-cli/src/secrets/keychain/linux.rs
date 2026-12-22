//! Load the system Secret Service client on demand. Keep the schema and both
//! attributes identical to the existing store so a service/account pair
//! cannot accidentally match a different application.
use super::{Operation, Reply};
use libloading::Library;
use std::{
    ffi::{CStr, CString, c_char, c_int, c_void},
    ptr::{null, null_mut},
    sync::OnceLock,
};
use zeroize::Zeroizing;

type StringPtr = *const c_char;
type Handle = *mut c_void;
type SchemaNew = unsafe extern "C" fn(StringPtr, c_int, ...) -> Handle;
type Release = unsafe extern "C" fn(Handle);
type Lookup = unsafe extern "C" fn(Handle, Handle, *mut Handle, ...) -> *mut c_char;
type Store = unsafe extern "C" fn(
    Handle,
    StringPtr,
    StringPtr,
    StringPtr,
    Handle,
    *mut Handle,
    ...
) -> c_int;
type Clear = unsafe extern "C" fn(Handle, Handle, *mut Handle, ...) -> c_int;
type PasswordFree = unsafe extern "C" fn(*mut c_char);

struct Api {
    new_schema: SchemaNew,
    unref: Release,
    lookup: Lookup,
    store: Store,
    clear: Clear,
    password_free: PasswordFree,
    error_free: Release,
    _library: Library,
}
impl Api {
    fn load() -> Option<Self> {
        // SAFETY: the system libsecret-1 ABI provides these exact C entry
        // points, including g_error_free via GLib. Keep the module loaded
        // while any pointer or GLib worker could still use it.
        unsafe {
            let library = Library::new("libsecret-1.so.0").ok()?;
            Some(Self {
                new_schema: *library.get::<SchemaNew>(c"secret_schema_new").ok()?,
                unref: *library.get::<Release>(c"secret_schema_unref").ok()?,
                lookup: *library.get::<Lookup>(c"secret_password_lookup_sync").ok()?,
                store: *library.get::<Store>(c"secret_password_store_sync").ok()?,
                clear: *library.get::<Clear>(c"secret_password_clear_sync").ok()?,
                password_free: *library.get::<PasswordFree>(c"secret_password_free").ok()?,
                error_free: *library.get::<Release>(c"g_error_free").ok()?,
                _library: library,
            })
        }
    }
}

pub(super) fn platform(service: &str, name: &str, operation: Operation) -> Option<Reply> {
    static API: OnceLock<Option<Api>> = OnceLock::new();
    let api = API.get_or_init(Api::load).as_ref()?;
    let label = CString::new(format!("{service}/{name}")).ok()?;
    let service = CString::new(service).ok()?;
    let name = CString::new(name).ok()?;
    let service_attr = c"service".as_ptr();
    let account_attr = c"account".as_ptr();
    let mut error = null_mut();
    // SAFETY: libsecret takes alternating attribute names and promoted
    // integer types terminated by a null pointer. Both string type and
    // default schema flags have value zero. No wildcard schema lookup.
    let schema = unsafe {
        (api.new_schema)(
            c"com.oven-sh.bun.Secret".as_ptr(),
            0,
            service_attr,
            0_i32,
            account_attr,
            0_i32,
            null::<c_char>(),
        )
    };
    if schema.is_null() {
        return None;
    }
    // SAFETY: all strings are NUL terminated and alive across the synchronous
    // calls. The attribute list is complete and sentinel terminated. Each
    // returned password, schema and GError is released by its owning library.
    unsafe {
        let reply = match operation {
            Operation::Get => {
                let data = (api.lookup)(
                    schema,
                    null_mut(),
                    &mut error,
                    service_attr,
                    service.as_ptr(),
                    account_attr,
                    name.as_ptr(),
                    null::<c_char>(),
                );
                if data.is_null() {
                    Some(Reply::Missing)
                } else {
                    let bytes = Zeroizing::new(CStr::from_ptr(data).to_bytes().to_vec());
                    (api.password_free)(data);
                    Some(Reply::Value(bytes))
                }
            }
            Operation::Set(value) => {
                if value.contains('\0') {
                    None
                } else {
                    let mut bytes = Zeroizing::new(Vec::with_capacity(value.len() + 1));
                    bytes.extend_from_slice(value.as_bytes());
                    bytes.push(0);
                    let ok = (api.store)(
                        schema,
                        null(),
                        label.as_ptr(),
                        bytes.as_ptr().cast(),
                        null_mut(),
                        &mut error,
                        service_attr,
                        service.as_ptr(),
                        account_attr,
                        name.as_ptr(),
                        null::<c_char>(),
                    );
                    (ok != 0).then_some(Reply::Stored)
                }
            }
            Operation::Delete => {
                let removed = (api.clear)(
                    schema,
                    null_mut(),
                    &mut error,
                    service_attr,
                    service.as_ptr(),
                    account_attr,
                    name.as_ptr(),
                    null::<c_char>(),
                );
                Some(if removed != 0 {
                    Reply::Deleted
                } else {
                    Reply::Missing
                })
            }
        };
        (api.unref)(schema);
        if !error.is_null() {
            (api.error_free)(error);
            None
        } else {
            reply
        }
    }
}

//! API keys stored outside TOML in the current user's Windows Credential Manager.

use anyhow::Result;

const TARGET: &str = "timf/translation/api_key";
const ASR_TARGET: &str = "timf/asr/api_key";
/// Keys saved by the earlier per-protocol fields remain valid until the next
/// save migrates them to `ASR_TARGET`.
const ASR_LEGACY_TARGETS: [&str; 2] = ["timf/ant-ling/api_key", "timf/asr/gemini_api_key"];

pub fn read_asr_api_key() -> Result<Option<String>> {
    if let Some(key) = platform::read(ASR_TARGET)? {
        return Ok(Some(key));
    }
    for target in ASR_LEGACY_TARGETS {
        if let Some(key) = platform::read(target)? {
            return Ok(Some(key));
        }
    }
    Ok(None)
}

/// Save the custom recognition key, or clear every slot (legacy included).
pub fn write_asr_api_key(key: &str) -> Result<()> {
    let key = key.trim();
    platform::write(ASR_TARGET, (!key.is_empty()).then_some(key))?;
    for target in ASR_LEGACY_TARGETS {
        platform::write(target, None)?;
    }
    Ok(())
}

/// Read the saved key. A missing credential is not an error.
pub fn read_api_key() -> Result<Option<String>> {
    platform::read(TARGET)
}

/// Save a key, or delete the saved credential when `key` is `None` or blank.
pub fn write_api_key(key: Option<&str>) -> Result<()> {
    platform::write(TARGET, key.filter(|key| !key.trim().is_empty()))
}

#[cfg(windows)]
mod platform {
    use std::ffi::c_void;
    use std::ptr;

    use anyhow::{Context as _, Result, bail};

    const GENERIC: u32 = 1;
    const PERSIST_LOCAL_MACHINE: u32 = 2;
    const NOT_FOUND: u32 = 1168;
    const MAX_BLOB_BYTES: usize = 2560;

    #[repr(C)]
    struct Credential {
        flags: u32,
        kind: u32,
        target_name: *mut u16,
        comment: *mut u16,
        last_written: [u32; 2],
        blob_size: u32,
        blob: *mut u8,
        persist: u32,
        attribute_count: u32,
        attributes: *mut c_void,
        target_alias: *mut u16,
        user_name: *mut u16,
    }

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn CredReadW(target: *const u16, kind: u32, flags: u32, out: *mut *mut Credential) -> i32;
        fn CredWriteW(credential: *const Credential, flags: u32) -> i32;
        fn CredDeleteW(target: *const u16, kind: u32, flags: u32) -> i32;
        fn CredFree(buffer: *mut c_void);
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetLastError() -> u32;
    }

    fn wide(value: &str) -> Vec<u16> {
        value.encode_utf16().chain(Some(0)).collect()
    }

    struct OwnedCredential(*mut Credential);

    impl Drop for OwnedCredential {
        fn drop(&mut self) {
            // CredReadW owns this allocation; CredFree releases it on every return path.
            unsafe { CredFree(self.0.cast()) };
        }
    }

    pub fn read(target: &str) -> Result<Option<String>> {
        let target = wide(target);
        let mut raw = ptr::null_mut();
        // All inputs live through the call; Windows initializes `raw` on success.
        if unsafe { CredReadW(target.as_ptr(), GENERIC, 0, &mut raw) } == 0 {
            let code = unsafe { GetLastError() };
            if code == NOT_FOUND {
                return Ok(None);
            }
            bail!("read translation credential failed (Windows error {code})");
        }
        anyhow::ensure!(!raw.is_null(), "credential manager returned no credential");
        let owned = OwnedCredential(raw);
        let credential = unsafe { &*owned.0 };
        let len = credential.blob_size as usize;
        anyhow::ensure!(len <= MAX_BLOB_BYTES, "translation credential is too large");
        if len == 0 {
            return Ok(None);
        }
        anyhow::ensure!(
            !credential.blob.is_null(),
            "translation credential is invalid"
        );
        // The blob is valid until `owned` is dropped. Only store our own UTF-8 format.
        let bytes = unsafe { std::slice::from_raw_parts(credential.blob, len) };
        let key = std::str::from_utf8(bytes).context("translation credential is not UTF-8")?;
        Ok(Some(key.to_owned()))
    }

    pub fn write(target: &str, key: Option<&str>) -> Result<()> {
        let target = wide(target);
        let Some(key) = key else {
            if unsafe { CredDeleteW(target.as_ptr(), GENERIC, 0) } == 0 {
                let code = unsafe { GetLastError() };
                if code != NOT_FOUND {
                    bail!("delete translation credential failed (Windows error {code})");
                }
            }
            return Ok(());
        };
        anyhow::ensure!(
            key.len() <= MAX_BLOB_BYTES,
            "translation API key is too large"
        );
        let mut user = wide("timf");
        let credential = Credential {
            flags: 0,
            kind: GENERIC,
            target_name: target.as_ptr().cast_mut(),
            comment: ptr::null_mut(),
            last_written: [0; 2],
            blob_size: key.len() as u32,
            blob: key.as_ptr().cast_mut(),
            persist: PERSIST_LOCAL_MACHINE,
            attribute_count: 0,
            attributes: ptr::null_mut(),
            target_alias: ptr::null_mut(),
            user_name: user.as_mut_ptr(),
        };
        // CredWriteW copies the key; it does not retain these pointers.
        if unsafe { CredWriteW(&credential, 0) } == 0 {
            let code = unsafe { GetLastError() };
            bail!("save translation credential failed (Windows error {code})");
        }
        Ok(())
    }
}

#[cfg(not(windows))]
mod platform {
    use anyhow::{Result, bail};

    pub fn read(_: &str) -> Result<Option<String>> {
        Ok(None)
    }

    pub fn write(_: &str, key: Option<&str>) -> Result<()> {
        if key.is_some() {
            bail!("API key storage requires Windows Credential Manager");
        }
        Ok(())
    }
}

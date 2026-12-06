//! API keys for summaries, one per provider: in the Keychain on the Mac,
//! in Credential Manager on Windows, never in `local.json`. Like the
//! session, each data directory (test instances) has keys of its own.

#[cfg(any(target_os = "macos", windows))]
const SERVICE: &str = "com.cubiecall.llm";

#[cfg(target_os = "macos")]
fn account(provider: &str) -> String {
    format!(
        "{provider}:{}",
        crate::store::data_override().unwrap_or_default().display()
    )
}

/// `com.cubiecall.llm/<provider>/<data dir>`, the parts in hex as for the
/// session (Credential Manager ignores case).
#[cfg(windows)]
fn target(provider: &str) -> String {
    let hex = |s: &str| s.bytes().map(|b| format!("{b:02x}")).collect::<String>();
    let data = crate::store::data_override().unwrap_or_default();
    format!(
        "{SERVICE}/{}/{}",
        hex(provider),
        hex(&data.to_string_lossy())
    )
}

pub fn load(provider: &str) -> Option<String> {
    #[cfg(target_os = "macos")]
    let key = security_framework::passwords::get_generic_password(SERVICE, &account(provider))
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok());
    #[cfg(windows)]
    let key = crate::auth::vault::read_named(&target(provider));
    #[cfg(not(any(target_os = "macos", windows)))]
    let key = {
        let _ = provider;
        None::<String>
    };
    key.filter(|k| !k.is_empty())
}

pub fn save(provider: &str, key: &str) -> anyhow::Result<()> {
    #[cfg(target_os = "macos")]
    security_framework::passwords::set_generic_password(
        SERVICE,
        &account(provider),
        key.as_bytes(),
    )?;
    #[cfg(windows)]
    crate::auth::vault::write_named(&target(provider), key)?;
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = (provider, key);
        anyhow::bail!("Secure credential storage is not implemented on this platform");
    }
    #[allow(unreachable_code)]
    Ok(())
}

pub fn remove(provider: &str) {
    #[cfg(target_os = "macos")]
    let _ = security_framework::passwords::delete_generic_password(SERVICE, &account(provider));
    #[cfg(windows)]
    crate::auth::vault::delete_named(&target(provider));
    #[cfg(not(any(target_os = "macos", windows)))]
    let _ = provider;
}

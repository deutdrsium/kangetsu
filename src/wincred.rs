//! Store only session tokens in Windows Credential Manager.
use crate::client::Account;
use anyhow::{
    Context,
    Result,
    ensure,
};
use gtk::glib::{
    self,
    variant::ToVariant,
};
use std::{
    fs,
    io::Write,
    path::Path,
};
use windows::{
    Win32::{
        Foundation::ERROR_NOT_FOUND,
        Security::Credentials::*,
    },
    core::{
        HSTRING,
        PWSTR,
    },
};

// Bind tokens to the actual endpoint too. Editing the server address in the
// keyfile must never send the original server's token to a different host.
fn target(a: &Account) -> HSTRING {
    let key = serde_json::to_vec(&[&a.server, &a.port, &a.servername, &a.user_id, &a.username])
        .expect("serialize account identity");
    let digest = glib::compute_checksum_for_data(glib::ChecksumType::Sha256, &key)
        .expect("SHA-256 unavailable");
    HSTRING::from(format!("Kangetsu/{digest}"))
}

pub fn same_target(a: &Account, b: &Account) -> bool {
    target(a) == target(b)
}

pub fn save(a: &Account) -> Result<()> {
    let name = target(a);
    let token = a.access_token.as_bytes();
    ensure!(!token.is_empty(), "Missing server token");
    let entry = CREDENTIALW {
        Type: CRED_TYPE_GENERIC,
        TargetName: PWSTR(name.as_ptr().cast_mut()),
        CredentialBlobSize: token.len().try_into()?,
        CredentialBlob: token.as_ptr().cast_mut(),
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        ..Default::default()
    };
    // CredWriteW copies both borrowed buffers during the call.
    unsafe { CredWriteW(&entry, 0)? };
    ensure!(read(a)? == a.access_token, "Credential verification failed");
    Ok(())
}

pub fn read(a: &Account) -> Result<String> {
    let mut ptr = std::ptr::null_mut();
    // One WinCred allocation owns the entry and blob until CredFree.
    unsafe {
        CredReadW(&target(a), CRED_TYPE_GENERIC, None, &mut ptr)?;
        let entry = &*ptr;
        let token = if entry.CredentialBlobSize == 0 {
            None
        } else {
            let bytes =
                std::slice::from_raw_parts(entry.CredentialBlob, entry.CredentialBlobSize as usize);
            std::str::from_utf8(bytes).ok().map(str::to_owned)
        };
        CredFree(ptr.cast());
        token.context("Invalid saved credential")
    }
}

pub fn delete(a: &Account) -> Result<()> {
    match unsafe { CredDeleteW(&target(a), CRED_TYPE_GENERIC, None) } {
        Err(e) if e.code() == ERROR_NOT_FOUND.to_hresult() => Ok(()),
        result => Ok(result?),
    }
}

pub fn migrate() -> Result<()> {
    migrate_file(&glib::user_config_dir().join("glib-2.0/settings/keyfile"))
}

// Run before GSettings caches the keyfile. Only stage sanitized metadata in
// the same directory. A failed migration can safely repeat the vault writes.
fn migrate_file(path: &Path) -> Result<()> {
    const GROUP: &str = "io/github/deutdrsium/kangetsu";
    if !path.try_exists()? {
        return Ok(());
    }
    let file = glib::KeyFile::new();
    file.load_from_file(
        path,
        glib::KeyFileFlags::KEEP_COMMENTS | glib::KeyFileFlags::KEEP_TRANSLATIONS,
    )?;
    if !file.has_group(GROUP) || !file.has_key(GROUP, "accounts")? {
        return Ok(());
    }
    let raw = file.value(GROUP, "accounts")?;
    let value = glib::Variant::parse(Some(glib::VariantTy::STRING), &raw)?;
    let json = value.str().context("Invalid account list")?;
    let mut accounts: Vec<Account> = serde_json::from_str(json)?;
    for account in &mut accounts {
        // Old versions also accepted arbitrary server URLs. Keep the base
        // path, but never persist URL credentials, query strings or fragments.
        if let Ok(mut url) = url::Url::parse(&account.server)
            && (!url.username().is_empty()
                || url.password().is_some()
                || url.query().is_some()
                || url.fragment().is_some())
        {
            url.set_username("").ok();
            url.set_password(None).ok();
            url.set_query(None);
            url.set_fragment(None);
            account.server = url.into();
        }
    }
    let metadata = serde_json::to_string(&accounts)?;
    if metadata == json {
        return Ok(());
    }
    for account in &accounts {
        if !account.access_token.is_empty() {
            save(account)?;
        }
    }
    file.set_value(GROUP, "accounts", &metadata.to_variant().print(false));
    let tmp = path.with_extension(uuid::Uuid::new_v4().to_string());
    let mut output = fs::File::create_new(&tmp)?;
    let result = (|| -> Result<()> {
        output.write_all(file.to_data().as_bytes())?;
        output.sync_all()?;
        drop(output);
        fs::rename(&tmp, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_vault_write_leaves_original_intact() -> Result<()> {
        let id = uuid::Uuid::new_v4().to_string();
        let path = std::env::temp_dir().join(&id);
        let account = Account {
            servername: id,
            ..Account::default()
        };
        let mut legacy = serde_json::to_value(&account)?;
        // Exceed CRED_MAX_CREDENTIAL_BLOB_SIZE without using a real secret.
        legacy["access_token"] = "x".repeat(4096).into();
        let json = serde_json::to_string(&[legacy])?;
        let original = format!(
            "[io/github/deutdrsium/kangetsu]\naccounts={}\n",
            json.to_variant().print(false)
        );
        fs::write(&path, &original)?;
        assert!(migrate_file(&path).is_err());
        assert!(fs::read_to_string(&path)? == original);
        fs::remove_file(path)?;
        Ok(())
    }

    #[test]
    fn migrates_once_and_deletes() -> Result<()> {
        let id = uuid::Uuid::new_v4().to_string();
        let path = std::env::temp_dir().join(&id);
        let account = Account {
            servername: id,
            access_token: "synthetic".into(),
            ..Account::default()
        };
        let mut legacy = serde_json::to_value(&account)?;
        legacy["password"] = "dummy".into();
        legacy["access_token"] = account.access_token.clone().into();
        let json = serde_json::to_string(&[legacy])?;
        fs::write(
            &path,
            format!(
                "[io/github/deutdrsium/kangetsu]\nthreads=4\naccounts={}\n",
                json.to_variant().print(false)
            ),
        )?;
        migrate_file(&path)?;
        assert!(read(&account)? == account.access_token);
        let data = fs::read_to_string(&path)?;
        assert!(data.contains("threads=4"));
        for field in ["password", "access_token", "dummy", "synthetic"] {
            assert!(!data.contains(field));
        }
        delete(&account)?;
        migrate_file(&path)?;
        assert!(read(&account).is_err());
        fs::remove_file(path)?;
        Ok(())
    }
}

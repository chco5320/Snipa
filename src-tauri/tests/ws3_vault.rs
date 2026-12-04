//! WS-3: the vault against the real Windows Credential Manager. Everything is written under
//! the `SnipaTest/` prefix with names unique to this run, and removed again.

use std::ffi::c_void;

use parking_lot::{Mutex, MutexGuard};
use snipa_lib::inference::KeySource;
use snipa_lib::storage::vault::Vault;
use windows::core::HSTRING;
use windows::Win32::Foundation::ERROR_NOT_FOUND;
use windows::Win32::Security::Credentials::{
    CredEnumerateW, CredFree, CredReadW, CREDENTIALW, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC,
};

const PREFIX: &str = "SnipaTest/";
/// Every credential these tests create matches this filter.
const OURS: &str = "SnipaTest/ws3_*";

/// The tests share one credential store and each ends by checking it is clean, so they run
/// one at a time.
static SERIAL: Mutex<()> = Mutex::new(());

/// Target names in Credential Manager that match `filter` (a trailing `*` is a wildcard).
fn stored(filter: &str) -> Vec<String> {
    let filter = HSTRING::from(filter);
    let mut count = 0u32;
    let mut list: *mut *mut CREDENTIALW = std::ptr::null_mut();
    // SAFETY: on success Windows returns one allocation holding `count` credential pointers,
    // which is read and then released with `CredFree`.
    unsafe {
        match CredEnumerateW(&filter, None, &mut count, &mut list) {
            Ok(()) => {}
            Err(error) if error.code() == ERROR_NOT_FOUND.to_hresult() => return Vec::new(),
            Err(error) => panic!("CredEnumerateW failed: {error}"),
        }
        let names = (0..count as usize)
            .map(|index| (**list.add(index)).TargetName.to_string().expect("a UTF-16 target name"))
            .collect();
        CredFree(list as *const c_void);
        names
    }
}

/// What Windows actually holds for `target`: (blob bytes, persistence, user name).
fn raw(target: &str) -> Option<(Vec<u8>, u32, String)> {
    let target = HSTRING::from(target);
    let mut credential: *mut CREDENTIALW = std::ptr::null_mut();
    // SAFETY: as in `stored`; the credential is copied out of before it is freed.
    unsafe {
        CredReadW(&target, CRED_TYPE_GENERIC, None, &mut credential).ok()?;
        let blob = std::slice::from_raw_parts((*credential).CredentialBlob, (*credential).CredentialBlobSize as usize);
        let found = (blob.to_vec(), (*credential).Persist.0, (*credential).UserName.to_string().unwrap_or_default());
        CredFree(credential as *const c_void);
        Some(found)
    }
}

/// A vault plus the names a test used, deleted again even when the test fails half way.
struct Scratch {
    vault: Vault,
    names: Vec<String>,
    _serial: MutexGuard<'static, ()>,
}

impl Scratch {
    fn new() -> Self {
        let serial = SERIAL.lock();
        assert_eq!(stored(OURS), Vec::<String>::new(), "an earlier run left test credentials behind");
        Self { vault: Vault::with_prefix(PREFIX), names: Vec::new(), _serial: serial }
    }

    fn name(&mut self, tag: &str) -> String {
        let name = format!("ws3_{tag}_{}", uuid::Uuid::new_v4().simple());
        self.names.push(name.clone());
        name
    }

    fn assert_nothing_left(&self) {
        assert_eq!(stored(OURS), Vec::<String>::new(), "test credentials were left in Credential Manager");
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        for name in &self.names {
            let _ = self.vault.delete(name);
            let _ = Vault::with_prefix("SnipaTest/ws3_other_").delete(name);
        }
    }
}

#[test]
fn set_get_has_delete_round_trip() {
    let mut scratch = Scratch::new();
    let name = scratch.name("round_trip");
    let vault = &scratch.vault;

    assert!(!vault.has(&name));
    assert_eq!(vault.get_secret(&name), None);

    vault.set(&name, "sk-test-0123456789").expect("store");
    assert!(vault.has(&name));
    assert_eq!(vault.get_secret(&name).as_deref(), Some("sk-test-0123456789"));
    assert_eq!(KeySource::get(vault, &name).as_deref(), Some("sk-test-0123456789"), "the router reads keys this way");
    assert_eq!(stored(OURS), vec![format!("{PREFIX}{name}")], "stored as a credential named prefix + name");

    // A second handle (a restart of the app) sees the same secret.
    assert_eq!(Vault::with_prefix(PREFIX).get_secret(&name).as_deref(), Some("sk-test-0123456789"));

    vault.delete(&name).expect("delete");
    assert!(!vault.has(&name));
    assert_eq!(vault.get_secret(&name), None);
    scratch.assert_nothing_left();
}

#[test]
fn secrets_are_stored_as_utf8_generic_credentials_and_unicode_survives() {
    let mut scratch = Scratch::new();
    let name = scratch.name("unicode");
    let vault = &scratch.vault;
    let secret = "ключ 🔑 密钥 = / + \"quoted\"\nsecond line\ttab";

    vault.set(&name, secret).expect("store");
    assert_eq!(vault.get_secret(&name).as_deref(), Some(secret));

    let (blob, persist, user) = raw(&format!("{PREFIX}{name}")).expect("the credential exists");
    assert_eq!(blob, secret.as_bytes(), "the blob is the secret's UTF-8 bytes");
    assert_eq!(persist, CRED_PERSIST_LOCAL_MACHINE.0, "kept across sign-ins, never roamed to other machines");
    assert_eq!(user, "Snipa");

    let longest = "k".repeat(2560);
    vault.set(&name, &longest).expect("the largest secret Windows accepts");
    assert_eq!(vault.get_secret(&name), Some(longest));
    assert!(vault.set(&name, &"k".repeat(2561)).is_err());

    vault.delete(&name).expect("delete");
    scratch.assert_nothing_left();
}

#[test]
fn overwriting_replaces_the_secret() {
    let mut scratch = Scratch::new();
    let name = scratch.name("overwrite");
    let vault = &scratch.vault;

    vault.set(&name, "first-value-that-is-longer").expect("store");
    vault.set(&name, "second").expect("overwrite");
    assert_eq!(vault.get_secret(&name).as_deref(), Some("second"));
    assert_eq!(stored(OURS).len(), 1, "an overwrite does not create a second credential");

    vault.delete(&name).expect("delete");
    scratch.assert_nothing_left();
}

#[test]
fn deleting_a_missing_name_and_storing_an_empty_secret() {
    let mut scratch = Scratch::new();
    let missing = scratch.name("missing");
    let name = scratch.name("emptied");
    let vault = &scratch.vault;

    vault.delete(&missing).expect("deleting a name that was never stored is not an error");
    vault.delete(&missing).expect("and stays that way");
    vault.set(&missing, "").expect("an empty secret for a missing name is a no-op");
    assert!(!vault.has(&missing));

    vault.set(&name, "soon gone").expect("store");
    vault.set(&name, "").expect("an empty secret deletes");
    assert!(!vault.has(&name));
    scratch.assert_nothing_left();
}

#[test]
fn prefixes_and_names_keep_secrets_apart() {
    let mut scratch = Scratch::new();
    let first = scratch.name("apart");
    let second = scratch.name("apart");
    let vault = &scratch.vault;
    let other = Vault::with_prefix("SnipaTest/ws3_other_");

    vault.set(&first, "one").expect("store");
    vault.set(&second, "two").expect("store");
    other.set(&first, "three").expect("store");
    assert_eq!(vault.get_secret(&first).as_deref(), Some("one"));
    assert_eq!(vault.get_secret(&second).as_deref(), Some("two"));
    assert_eq!(other.get_secret(&first).as_deref(), Some("three"));
    assert_eq!(other.get_secret(&second), None);
    assert_eq!(Vault::new().get_secret(&first), None, "the production prefix never sees test secrets");

    other.delete(&first).expect("delete");
    assert_eq!(vault.get_secret(&first).as_deref(), Some("one"), "deleting under one prefix leaves the other");
    vault.delete(&first).expect("delete");
    vault.delete(&second).expect("delete");
    scratch.assert_nothing_left();
}

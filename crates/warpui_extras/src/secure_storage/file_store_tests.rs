use std::fs;
use std::os::unix::fs::PermissionsExt as _;

use super::{FileSecureStorage, MASTER_KEY_FILE};
use crate::secure_storage::{Error, SecureStorage as _};

#[test]
fn round_trip_write_read_overwrite_and_remove() {
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let storage_dir = temp_dir.path().join("secure-storage");
    let storage = FileSecureStorage::new("dev.warp.WarpOss", storage_dir.clone());

    assert!(matches!(storage.read_value("User"), Err(Error::NotFound)));
    assert!(
        !storage_dir.exists(),
        "reading a missing key should not create the storage directory"
    );

    storage
        .write_value("User", r#"{"token":"secret-1"}"#)
        .expect("initial write");
    assert_eq!(
        storage.read_value("User").expect("read initial"),
        r#"{"token":"secret-1"}"#
    );

    storage
        .write_value("User", r#"{"token":"secret-2"}"#)
        .expect("overwrite");
    assert_eq!(
        storage.read_value("User").expect("read overwritten"),
        r#"{"token":"secret-2"}"#
    );

    // Empty values should encrypt and decrypt cleanly.
    storage.write_value("Empty", "").expect("write empty");
    assert_eq!(storage.read_value("Empty").expect("read empty"), "");

    storage.remove_value("User").expect("remove");
    assert!(matches!(storage.read_value("User"), Err(Error::NotFound)));
    assert!(matches!(storage.remove_value("User"), Err(Error::NotFound)));
}

#[test]
fn permissions_are_owner_only_and_plaintext_is_not_on_disk() {
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let storage_dir = temp_dir.path().join("secure-storage");
    let storage = FileSecureStorage::new("dev.warp.WarpOss", storage_dir.clone());

    let secret = "super-sensitive-api-key-value";
    storage
        .write_value("AiApiKeys", secret)
        .expect("write secret");

    let dir_mode = fs::metadata(&storage_dir)
        .expect("dir metadata")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(dir_mode, 0o700);

    let key_mode = fs::metadata(storage_dir.join(MASTER_KEY_FILE))
        .expect("key metadata")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(key_mode, 0o600);

    let entry_path = storage.entry_path("AiApiKeys");
    let entry_mode = fs::metadata(&entry_path)
        .expect("entry metadata")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(entry_mode, 0o600);

    let raw_bytes = fs::read(&entry_path).expect("read raw entry");
    assert!(
        !raw_bytes
            .windows(secret.len())
            .any(|window| window == secret.as_bytes()),
        "secret plaintext must not appear in the stored file"
    );
}

#[test]
fn isolates_services_and_handles_special_key_characters() {
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let storage_dir = temp_dir.path().join("secure-storage");
    let gui = FileSecureStorage::new("dev.warp.WarpOss", storage_dir.clone());
    let tui = FileSecureStorage::new("dev.warp.WarpOss.tui", storage_dir.clone());

    let tricky_key = "../nested/key:with/slashes?and=chars";
    gui.write_value(tricky_key, "gui-secret")
        .expect("gui write");
    tui.write_value(tricky_key, "tui-secret")
        .expect("tui write");

    assert_eq!(gui.read_value(tricky_key).expect("gui read"), "gui-secret");
    assert_eq!(tui.read_value(tricky_key).expect("tui read"), "tui-secret");

    // Re-open with a fresh instance to verify persistence across launches.
    let gui_reopened = FileSecureStorage::new("dev.warp.WarpOss", storage_dir);
    assert_eq!(
        gui_reopened.read_value(tricky_key).expect("reopened read"),
        "gui-secret"
    );
}

#[test]
fn detects_tampering_and_cross_key_substitution() {
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let storage_dir = temp_dir.path().join("secure-storage");
    let storage = FileSecureStorage::new("dev.warp.WarpOss", storage_dir);

    storage.write_value("key-a", "value-a").expect("write a");
    storage.write_value("key-b", "value-b").expect("write b");

    let path_a = storage.entry_path("key-a");
    let path_b = storage.entry_path("key-b");

    // Swapping encrypted files between keys must fail AAD authentication.
    let bytes_a = fs::read(&path_a).expect("read a");
    fs::write(&path_b, &bytes_a).expect("overwrite b with a");
    assert!(matches!(
        storage.read_value("key-b"),
        Err(Error::Unknown(_))
    ));

    // Corrupting ciphertext must fail GCM tag verification.
    let mut corrupted = bytes_a;
    let last = corrupted.last_mut().expect("non-empty payload");
    *last ^= 0xff;
    fs::write(&path_a, corrupted).expect("write corrupted");
    assert!(matches!(
        storage.read_value("key-a"),
        Err(Error::Unknown(_))
    ));
}

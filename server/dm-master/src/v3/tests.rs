use super::{Key, Kind, Object, storage::ObjectStore};
use uuid::Uuid;

#[test]
fn reader_does_not_recreate_deleted_host() {
    let root = std::env::temp_dir().join(Uuid::now_v7().to_string());
    let reader = ObjectStore::reader(&root);
    let object = Object::of(b"nonempty").unwrap();
    assert!(!reader.exists(Key(Kind::Raw, object)).unwrap());
    assert!(!root.exists());
}

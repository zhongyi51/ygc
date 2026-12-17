#![cfg(feature = "serde")]

use serde_json::json;
use std::collections::HashMap;
use ygc::Gc;

type Example = Gc<HashMap<String, Gc<Vec<i32>>>>;

#[test]
fn serde_tests() {
    let value = json!({
        "hello": [104, 101, 108, 108, 111],
        "world": [119, 111, 114, 108, 100],
    });

    let mut expected = HashMap::new();
    expected.insert("hello".to_string(), Gc::new(vec![104, 101, 108, 108, 111]));
    expected.insert("world".to_string(), Gc::new(vec![119, 111, 114, 108, 100]));
    let expected = Gc::new(expected);

    assert_eq!(serde_json::to_value(&expected).unwrap(), value);
    assert_eq!(serde_json::from_value::<Example>(value).unwrap(), expected);
}

#[test]
fn cell_roundtrip_and_conflicting_borrow() {
    use ygc::{force_collect, GcCell};
    let graph = Gc::new(GcCell::new(vec![Gc::new(7u32)]));
    let encoded = serde_json::to_string(&graph).unwrap();
    assert_eq!(encoded, "[7]");
    let other: Gc<GcCell<Vec<Gc<u32>>>> = serde_json::from_str(&encoded).unwrap();
    force_collect();
    assert_eq!(*other.borrow()[0], 7);
    let _write = graph.borrow_mut();
    assert!(serde_json::to_string(&graph).is_err());
}

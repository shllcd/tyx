use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, PartialEq, tyx::Type)]
struct Nested {
    n: u8,
    label: String,
}

#[derive(Debug, Clone, PartialEq, tyx::Type)]
struct Record {
    id: u64,
    flag: bool,
    name: String,
    data: Vec<u8>,
    tags: Vec<String>,
    opt: Option<Nested>,
    arr: [u8; 4],
    pair: (i16, i16),
}

#[derive(Debug, Clone, PartialEq, tyx::Type)]
struct Blob {
    s: String,
}

#[derive(Debug, Clone, PartialEq, tyx::Type)]
enum Event {
    Unit,
    Newtype(String),
    Tuple(u16, bool),
    Fields {
        x: i32,
        y: Option<String>,
    },
    #[tyx(other)]
    Unknown,
}

fn sample() -> Record {
    Record {
        id: u64::MAX,
        flag: true,
        name: "hello, tyx".into(),
        data: (0..=255).collect(),
        tags: vec!["a".into(), "bb".into(), "".into()],
        opt: Some(Nested { n: 7, label: "nested".into() }),
        arr: [1, 2, 3, 255],
        pair: (-2, 300),
    }
}

macro_rules! cases {
    ($($name:literal : $ty:ty = $value:expr),+ $(,)?) => {{
        let mut out: Vec<(&'static str, Vec<u8>)> = Vec::new();
        $({
            let value: $ty = $value;
            let bytes = tyx::to_vec(&value);
            assert_eq!(tyx::to_vec_with_capacity(&value, 0), bytes, "{}: to_vec_with_capacity", $name);
            let mut reused = Vec::new();
            tyx::encode_into(&value, &mut reused);
            assert_eq!(bytes, reused, "{}: encode_into", $name);
            let decoded: $ty = tyx::from_slice(&bytes).unwrap();
            assert_eq!(decoded, value, "{}: round trip", $name);
            out.push(($name, bytes));
        })+
        out
    }};
}

fn corpus() -> Vec<(&'static str, Vec<u8>)> {
    let mut cases = cases![
        "unit": () = (),
        "bool false": bool = false,
        "bool true": bool = true,
        "u8": u8 = 0xab,
        "i8": i8 = -5,
        "u16": u16 = 300,
        "u32": u32 = 70_000,
        "u64": u64 = u64::MAX,
        "usize": usize = 123_456,
        "i16": i16 = -300,
        "i32": i32 = -70_000,
        "i64": i64 = i64::MIN,
        "isize": isize = -123_456,
        "f32": f32 = 1.5,
        "f64": f64 = -2.25,
        "str": String = "hello, tyx".to_string(),
        "empty string": String = String::new(),
        "bytes": Vec<u8> = (0..=255).collect(),
        "empty bytes": Vec<u8> = Vec::new(),
        "array u8": [u8; 4] = [1, 2, 3, 255],
        "array u32": [u32; 3] = [1, 300, 70_000],
        "option none": Option<u32> = None,
        "option some": Option<u32> = Some(70_000),
        "tuple": (u8, String, i32) = (1, "two".to_string(), -3),
        "vec string": Vec<String> = vec!["a".to_string(), "bb".to_string()],
        "btree set": BTreeSet<u32> = BTreeSet::from([3, 1, 2]),
        "btree map": BTreeMap<String, u32> = BTreeMap::from([("a".to_string(), 1), ("b".to_string(), 2)]),
        "nested": Nested = Nested { n: 7, label: "nested".into() },
        "record": Record = sample(),
        "blob 0": Blob = Blob { s: String::new() },
        "blob 63": Blob = Blob { s: "x".repeat(63) },
        "blob 64": Blob = Blob { s: "x".repeat(64) },
        "blob 200": Blob = Blob { s: "x".repeat(200) },
        "enum unit": Event = Event::Unit,
        "enum newtype": Event = Event::Newtype("payload".into()),
        "enum tuple": Event = Event::Tuple(300, true),
        "enum fields": Event = Event::Fields { x: -7, y: Some("yes".into()) },
        "enum fields none": Event = Event::Fields { x: 7, y: None },
        "enum other": Event = Event::Unknown,
    ];

    {
        let value: Cow<'_, str> = Cow::Owned("cow".into());
        let bytes = tyx::to_vec(&value);
        let mut reused = Vec::new();
        tyx::encode_into(&value, &mut reused);
        assert_eq!(bytes, reused, "cow str: encode_into");
        let decoded: Cow<'_, str> = tyx::from_slice(&bytes).unwrap();
        assert_eq!(decoded, value, "cow str: round trip");
        cases.push(("cow str", bytes));
    }

    {
        let value: Cow<'_, [u8]> = Cow::Owned(vec![1, 2, 3]);
        let bytes = tyx::to_vec(&value);
        let mut reused = Vec::new();
        tyx::encode_into(&value, &mut reused);
        assert_eq!(bytes, reused, "cow bytes: encode_into");
        let decoded: Cow<'_, [u8]> = tyx::from_slice(&bytes).unwrap();
        assert_eq!(decoded, value, "cow bytes: round trip");
        cases.push(("cow bytes", bytes));
    }

    let borrowed = "borrowed";
    let borrowed_bytes = tyx::to_vec(borrowed);
    assert_eq!(tyx::from_slice::<&str>(&borrowed_bytes).unwrap(), borrowed);
    cases.push(("borrowed str", borrowed_bytes));

    let borrowed: &[u8] = &[1, 2, 3];
    let borrowed_bytes = tyx::to_vec(borrowed);
    assert_eq!(tyx::from_slice::<&[u8]>(&borrowed_bytes).unwrap(), borrowed);
    cases.push(("borrowed bytes", borrowed_bytes));

    let cow = Cow::<'_, str>::Borrowed("borrowed cow");
    let borrowed_bytes = tyx::to_vec(&cow);
    assert_eq!(tyx::from_slice::<Cow<'_, str>>(&borrowed_bytes).unwrap(), cow);
    cases.push(("borrowed cow", borrowed_bytes));

    cases
}

const GOLDEN: &[(&str, &str)] = &[
    ("unit", ""),
    ("bool false", "00"),
    ("bool true", "01"),
    ("u8", "ab"),
    ("i8", "fb"),
    ("u16", "ac02"),
    ("u32", "f0a204"),
    ("u64", "ffffffffffffffffff01"),
    ("usize", "c0c407"),
    ("i16", "d704"),
    ("i32", "dfc508"),
    ("i64", "ffffffffffffffffff01"),
    ("isize", "ff880f"),
    ("f32", "0000c03f"),
    ("f64", "00000000000002c0"),
    ("str", "0a68656c6c6f2c20747978"),
    ("empty string", "00"),
    (
        "bytes",
        "8002000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f202122232425262728292a2b2c2d2e2f303132333435363738393a3b3c3d3e3f404142434445464748494a4b4c4d4e4f505152535455565758595a5b5c5d5e5f606162636465666768696a6b6c6d6e6f707172737475767778797a7b7c7d7e7f808182838485868788898a8b8c8d8e8f909192939495969798999a9b9c9d9e9fa0a1a2a3a4a5a6a7a8a9aaabacadaeafb0b1b2b3b4b5b6b7b8b9babbbcbdbebfc0c1c2c3c4c5c6c7c8c9cacbcccdcecfd0d1d2d3d4d5d6d7d8d9dadbdcdddedfe0e1e2e3e4e5e6e7e8e9eaebecedeeeff0f1f2f3f4f5f6f7f8f9fafbfcfdfeff",
    ),
    ("empty bytes", "00"),
    ("array u8", "010203ff"),
    ("array u32", "01ac02f0a204"),
    ("option none", "00"),
    ("option some", "01f0a204"),
    ("tuple", "010374776f05"),
    ("vec string", "020161026262"),
    ("btree set", "03010203"),
    ("btree map", "02016101016202"),
    ("nested", "1007066e6573746564"),
    (
        "record",
        "e10401ffffffffffffffffff01010a68656c6c6f2c207479788002000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f202122232425262728292a2b2c2d2e2f303132333435363738393a3b3c3d3e3f404142434445464748494a4b4c4d4e4f505152535455565758595a5b5c5d5e5f606162636465666768696a6b6c6d6e6f707172737475767778797a7b7c7d7e7f808182838485868788898a8b8c8d8e8f909192939495969798999a9b9c9d9e9fa0a1a2a3a4a5a6a7a8a9aaabacadaeafb0b1b2b3b4b5b6b7b8b9babbbcbdbebfc0c1c2c3c4c5c6c7c8c9cacbcccdcecfd0d1d2d3d4d5d6d7d8d9dadbdcdddedfe0e1e2e3e4e5e6e7e8e9eaebecedeeeff0f1f2f3f4f5f6f7f8f9fafbfcfdfeff030161026262001007066e6573746564010203ff03d804",
    ),
    ("blob 0", "0200"),
    (
        "blob 63",
        "80013f787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878",
    ),
    (
        "blob 64",
        "82014078787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878",
    ),
    (
        "blob 200",
        "9403c8017878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878",
    ),
    ("enum unit", "00"),
    ("enum newtype", "0310077061796c6f6164"),
    ("enum tuple", "0506ac0201"),
    ("enum fields", "070d010d03796573"),
    ("enum fields none", "07020e"),
    ("enum other", "08"),
    ("cow str", "03636f77"),
    ("cow bytes", "03010203"),
    ("borrowed str", "08626f72726f776564"),
    ("borrowed bytes", "03010203"),
    ("borrowed cow", "0c626f72726f77656420636f77"),
];

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[test]
fn wire_bytes_stay_stable() {
    let cases = corpus();
    assert_eq!(cases.len(), GOLDEN.len());
    for ((name, bytes), (golden_name, golden_hex)) in cases.iter().zip(GOLDEN) {
        assert_eq!(name, golden_name);
        assert_eq!(hex(bytes), *golden_hex, "{name}");
    }
}

#[test]
fn size_hints_match_the_encoding() {
    use tyx::Encode;

    let text = "hello".to_string();
    assert_eq!(text.size_hint(), Some("hello".len() + 1));
    assert_eq!(text.as_str().size_hint(), Some("hello".len() + 1));

    let bytes = vec![1u8, 2, 3];
    assert_eq!(bytes.size_hint(), Some(bytes.len() + 1));
    assert_eq!(bytes.as_slice().size_hint(), Some(bytes.len() + 1));

    let array = [1u8, 2, 3, 255];
    assert_eq!(array.size_hint(), Some(array.len()));

    let cow = Cow::<'_, str>::Borrowed("cow");
    assert_eq!(cow.size_hint(), Some(4));

    let value = sample();
    assert_eq!(value.size_hint(), Some(tyx::to_vec(&value).len()));
    let event = Event::Fields { x: -7, y: Some("yes".into()) };
    assert_eq!(event.size_hint(), Some(tyx::to_vec(&event).len()));
}

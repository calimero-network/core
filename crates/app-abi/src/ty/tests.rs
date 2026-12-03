use super::*;

fn named(n: &str) -> Type {
    Type::Named(n.to_owned())
}

#[test]
fn sdk_spellings() {
    assert_eq!(Type::parse("string"), Type::String);
    assert_eq!(Type::parse("bytes"), Type::Bytes);
    assert_eq!(Type::parse("unit"), Type::Unit);
    assert_eq!(Type::parse("u64"), Type::Int(Int::U64));
    assert_eq!(
        Type::parse("option<u64>"),
        Type::Option(Box::new(Type::Int(Int::U64)))
    );
    assert_eq!(
        Type::parse("list<Booking>"),
        Type::List(Box::new(named("Booking")))
    );
    assert_eq!(
        Type::parse("tuple<u32, bool>"),
        Type::Tuple(vec![Type::Int(Int::U32), Type::Bool])
    );
}

#[test]
fn plain_serde_spellings() {
    assert_eq!(Type::parse("u64_number"), Type::Int(Int::U64Number));
    assert_eq!(Type::parse("i64_number"), Type::Int(Int::I64Number));
    assert!(!Int::U64Number.is_string() && Int::I64Number.signed());
    assert_eq!(Int::U64Number.range(), Int::U64.range());
    assert_eq!(
        Type::parse("option<byte_list>"),
        Type::Option(Box::new(Type::List(Box::new(Type::Int(Int::U8)))))
    );
    // `bytes`, `list<u8>` and `Vec<u8>` keep meaning base64url.
    assert_eq!(Type::parse("list<u8>"), Type::Bytes);
    assert_eq!(Type::parse("Vec<u8>"), Type::Bytes);
    assert_eq!(
        Type::parse("list<u16>"),
        Type::List(Box::new(Type::Int(Int::U16)))
    );
    // A generic list of `u8` (serde writes numbers) is spelled so it reads back the same.
    let params = ["T".to_owned()];
    let list = Type::parse("list<T>").substitute(&params, &[Type::Int(Int::U8)]);
    assert_eq!(list.to_string(), "byte_list");
    assert_eq!(Type::parse(&list.to_string()), list);
}

#[test]
fn rust_spellings() {
    assert_eq!(
        Type::parse("BTreeMap<String,String>"),
        Type::Map(Box::new(Type::String), Box::new(Type::String))
    );
    assert_eq!(
        Type::parse("std::collections::HashMap<String,Vec<Item>>"),
        Type::Map(
            Box::new(Type::String),
            Box::new(Type::List(Box::new(named("Item"))))
        )
    );
    assert_eq!(
        Type::parse("[u8;32]"),
        Type::Array(Box::new(Type::Int(Int::U8)), 32)
    );
    assert_eq!(Type::parse("Vec<u8>"), Type::Bytes);
    assert_eq!(Type::parse("Box<str>"), Type::String);
    assert_eq!(Type::parse("Cow<'a,str>"), Type::String);
    assert_eq!(
        Type::parse("BTreeSet<u32>"),
        Type::Set(Box::new(Type::Int(Int::U32)))
    );
    assert_eq!(Type::parse("()"), Type::Unit);
}

#[test]
fn app_types_keep_their_names() {
    assert_eq!(Type::parse("Page<Booking>"), named("Page<Booking>"));
    assert_eq!(
        Type::parse("crate::types::Room"),
        named("crate::types::Room")
    );
    assert_eq!(Type::parse("Either<u8,String>"), named("Either<u8,String>"));
}

#[test]
fn what_does_not_parse_is_a_name() {
    assert_eq!(Type::parse("option<"), named("option<"));
    assert_eq!(Type::parse("fn(u8)"), named("fn(u8)"));
    let deep = format!("{}u8{}", "list<".repeat(40), ">".repeat(40));
    assert!(matches!(Type::parse(&deep), Type::Named(_)));
}

#[test]
fn named_types_split_into_their_entry_and_arguments() {
    assert_eq!(
        Type::parse("Page<Booking>").named_parts(),
        Some(("Page".to_owned(), vec![named("Booking")]))
    );
    assert_eq!(
        Type::parse("crate::types::Room").named_parts(),
        Some(("Room".to_owned(), vec![]))
    );
    assert_eq!(
        Type::parse("Either<u8,Vec<String>>").named_parts(),
        Some((
            "Either".to_owned(),
            vec![Type::Int(Int::U8), Type::List(Box::new(Type::String))]
        ))
    );
    assert_eq!(Type::String.named_parts(), None);
    let params = ["T".to_owned()];
    assert_eq!(
        Type::parse("list<T>").substitute(&params, &[named("Item")]),
        Type::List(Box::new(named("Item")))
    );
    assert_eq!(
        Type::parse("Wrap<T>").substitute(&params, &[Type::String]),
        named("Wrap<string>")
    );
}

#[test]
fn display_round_trips_sdk_spellings() {
    for t in [
        "option<list<string>>",
        "tuple<u32, bool>",
        "bytes",
        "byte_list",
        "list<u64_number>",
        "option<i64_number>",
        "Booking",
    ] {
        assert_eq!(Type::parse(t).to_string(), t);
    }
}

use super::*;

#[test]
fn type_names() {
    assert_eq!(pascal("getOrInsert"), "GetOrInsert");
    assert_eq!(pascal("not_found"), "NotFound");
    assert_eq!(type_name("Page<Booking>"), "Page_Booking");
    assert_eq!(type_name("crate::types::Room"), "Room");
    assert_eq!(type_name("Either<u8,String>"), "Either_u8_String");
}

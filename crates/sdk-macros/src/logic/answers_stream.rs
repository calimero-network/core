use super::*;
use syn::parse_quote;

fn expanded(item: ItemImpl) -> String {
    expand(item).unwrap().to_string().replace(r#"\""#, "\"")
}

fn refused(item: ItemImpl) -> String {
    expand(item)
        .expect_err("expected a compile error")
        .to_string()
}

#[test]
fn a_stream_view_reaches_the_abi_and_a_plain_view_does_not() {
    let out = expanded(parse_quote! {
        impl S {
            #[app::view]
            #[app::answers_stream]
            pub fn get(&self, id: String) -> Result<()> { Ok(()) }
            #[app::view]
            pub fn size(&self) -> Result<u32> { Ok(1) }
        }
    });
    assert!(out.contains(r#""answersStream":true"#), "{out}");
    assert_eq!(out.matches("answersStream").count(), 1, "{out}");
}

#[test]
fn a_public_stream_view_carries_both_flags() {
    let out = expanded(parse_quote! {
        impl S {
            #[app::view]
            #[app::public_view]
            #[app::answers_stream]
            pub fn get_public(&self) -> Result<()> { Ok(()) }
        }
    });
    assert!(out.contains(r#""answersStream":true"#), "{out}");
    assert!(out.contains(r#""publicView":true"#), "{out}");
}

#[test]
fn answers_stream_goes_on_unit_views_only() {
    for (name, item) in [
        (
            "call",
            parse_quote! { impl S { #[app::answers_stream] pub fn m(&mut self) -> Result<()> { Ok(()) } } },
        ),
        (
            "timer",
            parse_quote! { impl S { #[app::every("1h")] #[app::answers_stream] pub fn m(&mut self) -> Result<()> { Ok(()) } } },
        ),
        (
            "value",
            parse_quote! { impl S { #[app::view] #[app::answers_stream] pub fn m(&self) -> Result<u32> { Ok(1) } } },
        ),
        (
            "private",
            parse_quote! { impl S { #[app::view] #[app::answers_stream] fn m(&self) -> Result<()> { Ok(()) } } },
        ),
    ] {
        let msg = refused(item);
        assert!(
            msg.contains("answers_stream") || msg.contains("pub"),
            "{name}: {msg}"
        );
    }
}

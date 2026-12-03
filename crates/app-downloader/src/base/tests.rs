use url::Url;

use super::check;

fn checked(base: &str) -> eyre::Result<()> {
    check(&base.parse::<Url>().expect("valid url"))
}

#[test]
fn accepts_https_anywhere_and_http_only_on_local_or_private_hosts() {
    for accepted in [
        "https://apps.calimero.network/",
        "http://localhost:8080/",
        "http://LOCALHOST/",
        "http://127.0.0.1:8080/",
        "http://[::1]:8080/",
        "http://[::ffff:10.0.0.1]/",
        "http://10.1.2.3/",
        "http://172.17.0.1:8080/",
        "http://192.168.1.10/",
        "http://169.254.1.1/",
        "http://[fd00::1]/",
        "http://[fe80::1]/",
    ] {
        checked(accepted).unwrap_or_else(|e| panic!("{accepted} should be accepted: {e}"));
    }
}

/// A bundle must not cross the internet in the clear.
#[test]
fn refuses_plain_http_to_a_public_host() {
    for refused in [
        "http://apps.calimero.network/",
        "http://8.8.8.8:8080/",
        "http://172.32.0.1/",
        "http://[2001:db8::1]/",
        "http://[::ffff:8.8.8.8]/",
        "http://localhost.example.com/",
    ] {
        let err = checked(refused).expect_err(refused);
        assert!(err.to_string().contains("https"), "{refused}: {err}");
    }
}

#[test]
fn refuses_any_other_scheme_by_name() {
    let err = checked("mailto:ops@example.com").expect_err("mailto is no registry");
    assert!(err.to_string().contains("mailto"), "got: {err}");
}

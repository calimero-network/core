use serde_json::json;

use super::NodeRelease;

/// A 48-byte measurement of `c` repeated.
fn hex(c: char) -> String {
    std::iter::repeat_n(c, 96).collect()
}

/// A `published-mrtds.json` for `tag` with three profiles:
/// - `locked-read-only`: lists in every non-canonical form (uppercase, `0x`,
///   an empty list next to a single value);
/// - `debug`: single values only, with its own RTMR3;
/// - `no-rtmr3`: does not pin the image, so it is dropped.
fn published(tag: &str) -> String {
    json!({
        "role": "node",
        "tag": tag,
        "profiles": {
            "locked-read-only": {
                "mrtd": hex('a'), "rtmr0": hex('0'), "rtmr1": hex('1'), "rtmr2": hex('2'), "rtmr3": hex('3'),
                "allowed_mrtd": [hex('a').to_uppercase()], "allowed_rtmr0": [], "allowed_rtmr1": [hex('1')],
                "allowed_rtmr2": [hex('2')], "allowed_rtmr3": [format!("0x{}", hex('3'))]
            },
            "debug": { "mrtd": hex('a'), "rtmr1": hex('1'), "rtmr2": hex('2'), "rtmr3": hex('d') },
            "no-rtmr3": { "mrtd": hex('a'), "rtmr1": hex('1'), "rtmr2": hex('2') }
        }
    })
    .to_string()
}

fn release() -> NodeRelease {
    NodeRelease::from_published_mrtds(&published("2.3.72"), "2.3.72").expect("the file parses")
}

fn profiles(names: &[&str]) -> Vec<String> {
    names.iter().map(|&n| n.to_owned()).collect()
}

/// The profile a quote with the locked image's registers, except RTMR1 and
/// RTMR3, matches among `allowed`.
fn matched(allowed: &[String], rtmr1: char, rtmr3: char) -> Option<&str> {
    release().matching_profile(
        allowed,
        &hex('a'),
        &hex('0'),
        &hex(rtmr1),
        &hex('2'),
        &hex(rtmr3),
    )
}

#[test]
fn profiles_parse_to_normalised_lists_and_unpinned_ones_are_dropped() {
    let release = release();
    let locked = &release.profiles["locked-read-only"];
    assert_eq!(locked.allowed_mrtd, vec![hex('a')], "uppercase is lowered");
    assert_eq!(locked.allowed_rtmr3, vec![hex('3')], "0x is stripped");
    assert_eq!(
        locked.allowed_rtmr0,
        vec![hex('0')],
        "an empty list falls back to the single value"
    );
    assert_eq!(release.profiles["debug"].allowed_rtmr3, vec![hex('d')]);
    assert!(
        !release.profiles.contains_key("no-rtmr3"),
        "a profile without RTMR3 is not admitted on"
    );
}

#[test]
fn a_file_for_another_release_is_refused() {
    let err = NodeRelease::from_published_mrtds(&published("2.3.71"), "2.3.72").unwrap_err();
    assert!(err.to_string().contains("2.3.71"), "{err}");
    assert!(NodeRelease::from_published_mrtds(&published("mero-tee-v2.3.72"), "2.3.72").is_ok());
}

#[test]
fn a_quote_matches_only_an_allowed_profile() {
    let locked = profiles(&["locked-read-only"]);
    let both = profiles(&["locked-read-only", "debug"]);

    assert_eq!(matched(&locked, '1', '3'), Some("locked-read-only"));
    // The debug image's RTMR3 is in the release, but debug is not allowed.
    assert_eq!(matched(&locked, '1', 'd'), None);
    assert_eq!(matched(&both, '1', 'd'), Some("debug"));
    // A different kernel (RTMR1) fails even with the right RTMR3.
    assert_eq!(matched(&locked, '9', '3'), None);
}

#[test]
fn a_measurement_that_is_not_48_bytes_fails_the_parse() {
    let json = json!({
        "tag": "2.3.72",
        "profiles": {
            "locked-read-only": { "mrtd": "abcd", "rtmr1": hex('1'), "rtmr2": hex('2'), "rtmr3": hex('3') }
        }
    })
    .to_string();
    assert!(NodeRelease::from_published_mrtds(&json, "2.3.72").is_err());
}

#[test]
fn a_profile_keeps_the_tcb_list_it_signs_and_a_missing_one_stays_empty() {
    let json = json!({
        "tag": "2.3.72",
        "profiles": {
            "gcp": {
                "mrtd": hex('a'), "rtmr1": hex('1'), "rtmr2": hex('2'), "rtmr3": hex('3'),
                "allowed_tcb_statuses": ["uptodate", "outofdate"]
            },
            "plain": { "mrtd": hex('a'), "rtmr1": hex('1'), "rtmr2": hex('2'), "rtmr3": hex('4') }
        }
    })
    .to_string();
    let release = NodeRelease::from_published_mrtds(&json, "2.3.72").unwrap();
    assert_eq!(
        release.profiles["gcp"].allowed_tcb_statuses,
        ["uptodate", "outofdate"]
    );
    assert!(release.profiles["plain"].allowed_tcb_statuses.is_empty());
}

#[test]
fn only_uptodate_with_or_without_outofdate_is_an_accepted_tcb_list() {
    let list = |s: &[&str]| s.iter().map(|x| (*x).to_owned()).collect::<Vec<_>>();
    assert!(super::is_accepted_tcb_list(&list(&["uptodate"])));
    assert!(super::is_accepted_tcb_list(&list(&[
        "uptodate",
        "outofdate"
    ])));
    for bad in [
        &["outofdate"][..],
        &["uptodate", "revoked"],
        &["UpToDate"],
        &[],
    ] {
        assert!(!super::is_accepted_tcb_list(&list(bad)), "{bad:?}");
    }
}

/// A file whose only profile lists `pairs` next to the legacy lists.
fn with_pairs(pairs: serde_json::Value) -> String {
    json!({
        "tag": "2.3.72",
        "profiles": {
            "p": {
                "mrtd": hex('a'), "rtmr0": hex('0'),
                "allowed_mrtd": [hex('a')], "allowed_rtmr0": [hex('0')],
                "allowed_firmware": pairs,
                "rtmr1": hex('1'), "rtmr2": hex('2'), "rtmr3": hex('3')
            }
        }
    })
    .to_string()
}

fn admits(release: &NodeRelease, mrtd: char, rtmr0: char) -> bool {
    release
        .matching_profile(
            &profiles(&["p"]),
            &hex(mrtd),
            &hex(rtmr0),
            &hex('1'),
            &hex('2'),
            &hex('3'),
        )
        .is_some()
}

#[test]
fn legacy_lists_still_admit_without_pairs() {
    let release = release();
    assert!(release.profiles["locked-read-only"]
        .allowed_firmware
        .is_empty());
    assert_eq!(
        matched(&profiles(&["locked-read-only"]), '1', '3'),
        Some("locked-read-only")
    );
}

#[test]
fn two_pairs_admit_either_firmware_and_refuse_a_mixed_pair() {
    let json = with_pairs(json!([
        { "mrtd": hex('a'), "rtmr0": hex('0') },
        { "mrtd": hex('b').to_uppercase(), "rtmr0": hex('9') }
    ]));
    let release = NodeRelease::from_published_mrtds(&json, "2.3.72").unwrap();
    assert!(admits(&release, 'a', '0'));
    assert!(admits(&release, 'b', '9'));
    assert!(
        !admits(&release, 'a', '9'),
        "mrtd of one, rtmr0 of the other"
    );
    assert!(!admits(&release, 'b', '0'));
    assert!(!admits(&release, 'c', '0'));
}

#[test]
fn legacy_lists_are_ignored_when_pairs_are_present() {
    let json = with_pairs(json!([{ "mrtd": hex('b'), "rtmr0": hex('9') }]));
    let release = NodeRelease::from_published_mrtds(&json, "2.3.72").unwrap();
    assert!(admits(&release, 'b', '9'));
    assert!(!admits(&release, 'a', '0'), "legacy values no longer admit");
    let p = &release.profiles["p"];
    assert_eq!(p.allowed_mrtd, vec![hex('b')]);
    assert_eq!(p.allowed_rtmr0, vec![hex('9')]);
}

#[test]
fn a_pairs_only_profile_pins_the_image() {
    let json = json!({
        "tag": "2.3.72",
        "profiles": { "p": {
            "allowed_firmware": [{ "mrtd": hex('a'), "rtmr0": hex('0') }],
            "rtmr1": hex('1'), "rtmr2": hex('2'), "rtmr3": hex('3')
        } }
    })
    .to_string();
    let release = NodeRelease::from_published_mrtds(&json, "2.3.72").unwrap();
    assert!(admits(&release, 'a', '0'));
}

#[test]
fn a_malformed_pair_list_is_refused_not_ignored() {
    let too_many: Vec<_> = (0..33)
        .map(|_| json!({ "mrtd": hex('a'), "rtmr0": hex('0') }))
        .collect();
    for bad in [
        json!([]),
        json!([{ "mrtd": hex('a') }]),
        json!([{ "mrtd": hex('a'), "rtmr0": "abcd" }]),
        json!([{ "mrtd": "z".repeat(96), "rtmr0": hex('0') }]),
        json!([{ "mrtd": hex('a'), "rtmr0": hex('0'), "extra": 1 }]),
        json!("not a list"),
        json!([[hex('a'), hex('0')]]),
        json!(null),
        json!([{ "mrtd": format!("0x{}", &hex('a')[2..]), "rtmr0": hex('0') }]),
        json!([{ "mrtd": format!(" {} ", hex('a')), "rtmr0": hex('0') }]),
        json!(too_many),
    ] {
        assert!(
            NodeRelease::from_published_mrtds(&with_pairs(bad.clone()), "2.3.72").is_err(),
            "{bad}"
        );
    }
}

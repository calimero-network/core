//! `files` against the in-memory host.

use std::io::{Read, Write};

use calimero_sdk::files;
use calimero_sdk::BlobRef;
use sha2::{Digest, Sha256};

#[test]
fn a_file_round_trips_through_writer_and_reader() {
    let mut w = files::create().unwrap();
    w.write_all(b"hello ").unwrap();
    w.write_all(b"world").unwrap();
    w.flush().unwrap();
    let id = w.finish().unwrap();

    let mut text = String::new();
    files::open(&id).unwrap().read_to_string(&mut text).unwrap();
    assert_eq!(text, "hello world");

    let info = files::info(&id).unwrap();
    assert_eq!(info.size, 11);
    assert_eq!(info.sha256, Sha256::digest(b"hello world").to_vec());
}

#[test]
fn reads_come_in_the_size_of_the_buffer_and_end_with_zero() {
    let mut w = files::create().unwrap();
    w.write_all(b"abcde").unwrap();
    let id = w.finish().unwrap();
    let mut r = files::open(&id).unwrap();
    let mut buf = [0u8; 3];
    assert_eq!(r.read(&mut buf).unwrap(), 3);
    assert_eq!(&buf, b"abc");
    assert_eq!(r.read(&mut buf).unwrap(), 2);
    assert_eq!(&buf[..2], b"de");
    assert_eq!(r.read(&mut buf).unwrap(), 0);
}

#[test]
fn reading_into_an_empty_buffer_loses_no_byte() {
    let mut w = files::create().unwrap();
    w.write_all(b"abcde").unwrap();
    let id = w.finish().unwrap();
    let mut r = files::open(&id).unwrap();
    assert_eq!(r.read(&mut []).unwrap(), 0);
    let mut rest = Vec::new();
    r.read_to_end(&mut rest).unwrap();
    assert_eq!(rest, b"abcde");
}

#[test]
fn an_unfinished_writer_leaves_no_file() {
    let mut w = files::create().unwrap();
    w.write_all(b"lost").unwrap();
    drop(w);
    let empty = files::create().unwrap().finish().unwrap();
    assert_eq!(files::info(&empty).unwrap().size, 0);
    let lost = BlobRef::from_sha256(Sha256::digest(b"lost").into());
    assert!(files::info(&lost).is_none());
}

#[test]
fn an_unknown_file_has_no_info_and_cannot_be_opened() {
    let ghost = BlobRef::from_sha256([9; 32]);
    assert!(files::info(&ghost).is_none());
    assert_eq!(files::open(&ghost).err().unwrap().code, "Files");
}

#[test]
fn finish_returns_the_blob_ref_of_the_content() {
    let mut w = files::create().unwrap();
    w.write_all(b"x").unwrap();
    let id = w.finish().unwrap();
    assert_eq!(id, BlobRef::from_sha256(Sha256::digest(b"x").into()));
}

#[test]
fn a_join_concatenates_the_parts_in_order_and_consumes_them() {
    let make = |bytes: &[u8]| {
        let mut w = files::create().unwrap();
        w.write_all(bytes).unwrap();
        w.finish().unwrap()
    };
    let (a, b) = (make(b"join-a"), make(b"join-b"));
    let joined = files::join(&[b, a]).unwrap();
    let mut text = String::new();
    files::open(&joined)
        .unwrap()
        .read_to_string(&mut text)
        .unwrap();
    assert_eq!(text, "join-bjoin-a");
    assert!(files::info(&a).is_none() && files::info(&b).is_none());
    assert_eq!(files::join(&[]).err().unwrap().code, "Files");
    assert_eq!(files::join(&[joined, joined]).err().unwrap().code, "Files");
}

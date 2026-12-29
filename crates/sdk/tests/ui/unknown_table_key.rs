use calimero_sdk::prelude::*;

#[derive(Record)]
#[table(key = "id", bogus = ["title"])]
pub struct Note {
    pub id: String,
    pub title: String,
}

fn main() {}

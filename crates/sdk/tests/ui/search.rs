use calimero_sdk::prelude::*;

#[derive(Record)]
#[table(key = "id", search = ["title"])]
pub struct Note {
    pub id: String,
    pub title: String,
}

fn main() {}

//! Prints JSON records of the storage benches' generator, one a line: records KIND FIRST COUNT
#[allow(dead_code)]
#[path = "../benches/realistic.rs"]
mod realistic;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let (kind, first, count) = (&args[1], args[2].parse::<u64>().unwrap(), args[3].parse::<u64>().unwrap());
    for i in first..first + count {
        println!("{}", realistic::Records::new(kind, 7 ^ i).json(i));
    }
}

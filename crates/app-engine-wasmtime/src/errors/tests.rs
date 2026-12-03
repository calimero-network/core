use super::*;

fn kind(err: Error, phase: Phase) -> (TrapKind, String) {
    classify(&err, phase)
}

#[test]
fn node_side_failures_are_unavailable_and_the_guests_own_are_not() {
    assert_eq!(
        kind(Error::new(GrowFailed), Phase::Call),
        (TrapKind::Unavailable, MEMORY_UNAVAILABLE.to_owned())
    );
    assert_eq!(
        kind(Error::new(GrowRefused), Phase::Call),
        (TrapKind::OutOfMemory, GrowRefused.to_string())
    );
    let io = Error::new(std::io::Error::other("mmap"));
    assert_eq!(
        kind(io, Phase::Instantiate),
        (TrapKind::Unavailable, ALLOCATION_FAILED.to_owned())
    );
}

#[test]
fn cancel_and_wall_clock_are_distinct() {
    assert_eq!(
        kind(Error::new(Cancelled), Phase::Call),
        (TrapKind::Cancelled, CANCELLED.to_owned())
    );
    assert_eq!(
        kind(Error::new(Trap::Interrupt), Phase::Call),
        (TrapKind::Timeout, WALL_CLOCK_EXCEEDED.to_owned())
    );
}

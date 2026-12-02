//! Files of component apps: the segments a file is stored as (`calimero_sealed::file`,
//! re-exported here), export grants (`grants`), and a compute run's secrets derived from the
//! app's compute key with the wrap of its noise seed to a job node (`wrap`). A file is not
//! encrypted on its own: it lives on the TD's encrypted disk and moves over sealed channels
//! ([Files of component apps](https://calimero-network.github.io/core/protocol/blobs/#files-of-component-apps)).

use zeroize::Zeroizing;

use crate::backup::tag;

mod grants;
pub mod legacy;
mod wrap;

pub use calimero_sealed::file::{
    file_id, FileOpener, FileSealer, Sealed, Segment, SegmentReader, SegmentWriter, SegmentedFile,
    CHUNK_BYTES, PART_BYTES, SEGMENT_BYTES, TAG_BYTES,
};
pub use grants::{export_grant, export_grant_holds, export_grant_key, MAX_EXPORT_GRANT_BYTES};
pub use wrap::{unwrap_for_job, wrap_for_job, wrap_for_job_derived, JobWrap, WrapKind};

/// The noise seed of a run: the same for every attempt, so a retry draws the same noise.
#[must_use]
pub fn noise_seed(file_key: &[u8; 32], run_id: &str) -> Zeroizing<[u8; 32]> {
    Zeroizing::new(tag(file_key, format!("calimero.compute.seed.v1|{run_id}")))
}

/// The capability a job presents for one attempt of a run; any replica can derive it.
#[must_use]
pub fn run_token(file_key: &[u8; 32], run_id: &str, attempt: u32) -> [u8; 32] {
    tag(
        file_key,
        format!("calimero.compute.token.v1|{run_id}|{attempt}"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_noise_seed_is_fixed_per_run() {
        let key = [1u8; 32];
        assert_eq!(noise_seed(&key, "run-1"), noise_seed(&key, "run-1"));
        assert_ne!(noise_seed(&key, "run-1"), noise_seed(&key, "run-2"));
        assert_ne!(noise_seed(&key, "run-1"), noise_seed(&[2u8; 32], "run-1"));
    }

    #[test]
    fn the_noise_seed_is_wiped_when_dropped() {
        let _wiped_on_drop: Zeroizing<[u8; 32]> = noise_seed(&[1u8; 32], "run-1");
    }

    #[test]
    fn the_derivations_match_their_known_answers() {
        let key = [1u8; 32];
        assert_eq!(
            hex::encode(noise_seed(&key, "run-1")),
            "1a0d77269a1f690cdc7374b7a0cdf36d82eef519df822eb8c21438061af0405c"
        );
        assert_eq!(
            hex::encode(run_token(&key, "run-1", 2)),
            "d1bdcadf164c9ea0c919f86f637e464de4a01bf9ea4f25fd81ee2a6154ebe874"
        );
    }

    #[test]
    fn the_run_token_is_fixed_per_attempt() {
        let key = [1u8; 32];
        assert_eq!(run_token(&key, "run-1", 0), run_token(&key, "run-1", 0));
        assert_ne!(run_token(&key, "run-1", 0), run_token(&key, "run-1", 1));
        assert_ne!(run_token(&key, "run-1", 0), run_token(&key, "run-2", 0));
    }
}

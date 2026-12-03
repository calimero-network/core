//! `names_compute_world`: which ABI `world` names the engine takes for a compute component.

use calimero_app_wit::{names_compute_world, COMPUTE_WORLD, WORLD};

#[test]
fn the_current_and_every_older_patch_name_the_compute_world() {
    assert!(names_compute_world(COMPUTE_WORLD));
    assert!(names_compute_world("calimero:app/compute@0.5.1"));
    assert!(names_compute_world("calimero:app/compute@0.5.0"));
}

#[test]
fn a_newer_patch_another_minor_or_another_world_does_not() {
    assert!(!names_compute_world("calimero:app/compute@0.5.99"));
    assert!(!names_compute_world("calimero:app/compute@0.6.0"));
    assert!(!names_compute_world("calimero:app/compute@0.5"));
    assert!(!names_compute_world("calimero:app/compute"));
    assert!(!names_compute_world("calimero:app/app@0.5.1"));
    assert!(!names_compute_world(WORLD));
}

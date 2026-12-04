//! `names_compute_world`: which ABI `world` names the engine takes for a compute component.

use calimero_app_wit::{names_compute_world, COMPUTE_WORLD, WORLD};

#[test]
fn this_minor_up_to_this_patch_is_the_compute_world() {
    assert!(names_compute_world(COMPUTE_WORLD));
    assert!(names_compute_world("calimero:app/compute@0.10.0"));
    assert!(!names_compute_world("calimero:app/compute@0.9.0"));
    assert!(!names_compute_world("calimero:app/compute@0.8.0"));
    assert!(!names_compute_world("calimero:app/compute@0.7.2"));
}

#[test]
fn a_newer_patch_another_minor_or_another_world_does_not() {
    assert!(!names_compute_world("calimero:app/compute@0.10.99"));
    assert!(!names_compute_world("calimero:app/compute@0.9.99"));
    assert!(!names_compute_world("calimero:app/compute@0.10"));
    assert!(!names_compute_world("calimero:app/compute"));
    assert!(!names_compute_world("calimero:app/app@0.10.0"));
    assert!(!names_compute_world(WORLD));
}

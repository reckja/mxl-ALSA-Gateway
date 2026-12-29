//! Deterministic ids from `NMOS_SEED`: the formula of `mxl-nmos`, shared with the
//! audio player and the mixer.

pub use mxl_nmos::ids::derive_id;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_stable_and_differ_by_key() {
        assert_eq!(derive_id("a", "x"), derive_id("a", "x"));
        assert_ne!(derive_id("a", "x"), derive_id("a", "y"));
        assert_ne!(derive_id("a", "x"), derive_id("b", "x"));
    }
}

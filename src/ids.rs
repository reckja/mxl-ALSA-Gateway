//! Deterministic ids from `NMOS_SEED`, the same formula as `mxl-nmos` (`ids::derive_id`),
//! so the gateway's ids follow the platform's scheme. Replaced by the crate in M2.

use uuid::Uuid;

/// `UUIDv5(NAMESPACE_OID, "leeo86.strom.nmos.v1")`, the namespace of the platform.
pub const NAMESPACE: Uuid = Uuid::from_u128(0x8c76aff5_a8f9_53ce_97d0_766f1074b699);

/// A stable id for `key` under `seed`: `UUIDv5(NAMESPACE, "{seed}/{key}")`.
pub fn derive_id(seed: &str, key: &str) -> Uuid {
    Uuid::new_v5(&NAMESPACE, format!("{seed}/{key}").as_bytes())
}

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

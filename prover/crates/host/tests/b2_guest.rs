//! B=2 batch relation tests (M4). The guest relation is batch-shaped; these
//! assert a two-burn batch executes and that the order-coupled invariants
//! (accumulator witness order, sorted-unique lock refs, batch size, value
//! conservation) are enforced — the most bug-prone part of the return relation
//! (ZK_BACK3 §7.4).
use bridge_return_guest::{execute, BridgeBurnWitness, BurnVerification};
use bridge_return_host::fixture::{build_b2_direct_bridge_fixture, build_b2_shared_anchor_fixture};

fn anchor_cbor(burn: &BridgeBurnWitness) -> Vec<u8> {
    match &burn.verification {
        BurnVerification::Anchored(anchor) => anchor.to_cbor(),
        BurnVerification::Certified => panic!("expected anchored burn"),
    }
}

fn clear_anchor_signatures(burn: &mut BridgeBurnWitness) {
    match &mut burn.verification {
        BurnVerification::Anchored(anchor) => anchor.unicity_seal.signatures.clear(),
        BurnVerification::Certified => panic!("expected anchored burn"),
    }
}

#[test]
fn guest_executes_b2_batch() {
    let input = build_b2_direct_bridge_fixture();
    if std::env::var_os("BRIDGE_PRINT_B2_TOKEN_VECTOR").is_some() {
        let vector = bridge_return_host::fixture::b2_fixture_json(&input);
        println!("{}", serde_json::to_string_pretty(&vector).unwrap());
    }
    assert_eq!(input.public_values.batch_size, 2);
    assert_eq!(input.return_leaves.len(), 2);
    assert_eq!(input.sorted_lock_refs.len(), 2);
    // the two nullifiers are distinct (independent tokens)
    assert_ne!(
        input.return_leaves[0].nullifier,
        input.return_leaves[1].nullifier
    );
    assert_eq!(execute(&input), Ok(input.public_values));
}

#[test]
fn b2_rejects_damaged_accumulator_proof() {
    // witness[1] is valid only against the root AFTER inserting nullifier[0];
    // swapping them must fail (the order-coupling in ZK_BACK3 §6/§7.4).
    let mut input = build_b2_direct_bridge_fixture();
    input.witness.accumulator_proof[0] = 0xff;
    assert!(execute(&input).is_err());
}

#[test]
fn b2_rejects_unsorted_lock_refs() {
    let mut input = build_b2_direct_bridge_fixture();
    input.sorted_lock_refs.swap(0, 1); // now nonce-descending
    assert!(execute(&input).is_err());
}

#[test]
fn b2_rejects_wrong_batch_size() {
    let mut input = build_b2_direct_bridge_fixture();
    input.public_values.batch_size = 1;
    assert!(execute(&input).is_err());
}

#[test]
fn b2_rejects_swapped_leaves() {
    // Swapping the settlement leaves (without re-deriving the public roots)
    // breaks both the return-root commitment and the per-burn nullifier binding.
    let mut input = build_b2_direct_bridge_fixture();
    input.return_leaves.swap(0, 1);
    assert!(execute(&input).is_err());
}

#[test]
fn b2_rejects_dropped_burn_witness() {
    let mut input = build_b2_direct_bridge_fixture();
    input.witness.bridge_burns.pop();
    assert!(execute(&input).is_err());
}

#[test]
fn b2_shared_anchor_executes() {
    // The §11 one-quorum-check shape: all four transitions of the two tokens are
    // leaves of a single SMT, so one shared UC* anchors the whole batch.
    let input = build_b2_shared_anchor_fixture();
    assert_eq!(input.public_values.batch_size, 2);
    assert_eq!(execute(&input), Ok(input.public_values));
}

#[test]
fn b2_shared_anchor_uses_one_anchor() {
    // Both burns reference the byte-identical anchor certificate — one BFT-quorum
    // certificate covers the batch (vs distinct per-token anchors otherwise).
    let shared = build_b2_shared_anchor_fixture();
    let a0 = anchor_cbor(&shared.witness.bridge_burns[0]);
    let a1 = anchor_cbor(&shared.witness.bridge_burns[1]);
    assert_eq!(a0, a1, "shared-anchor batch must carry one UC*");

    // Sanity: the per-anchor batch instead carries two distinct anchors.
    let per_burn = build_b2_direct_bridge_fixture();
    assert_ne!(
        anchor_cbor(&per_burn.witness.bridge_burns[0]),
        anchor_cbor(&per_burn.witness.bridge_burns[1]),
    );
}

#[test]
fn b2_shared_anchor_rejects_unsigned_anchor() {
    // The dedup amortizes the quorum check to one per distinct anchor — but it
    // must still *run* it: stripping the seal signatures from the shared anchor
    // makes the single quorum check fail, so the batch rejects.
    let mut input = build_b2_shared_anchor_fixture();
    for burn in &mut input.witness.bridge_burns {
        clear_anchor_signatures(burn);
    }
    assert!(execute(&input).is_err());
}

#[test]
fn b2_per_anchor_rejects_unsigned_second_anchor() {
    // Distinct anchors are each verified: unsigning only the second one (which
    // the dedup never folds into the first) must still be caught.
    let mut input = build_b2_direct_bridge_fixture();
    clear_anchor_signatures(&mut input.witness.bridge_burns[1]);
    assert!(execute(&input).is_err());
}

#[test]
fn b2_shared_anchor_matches_per_anchor_public_values() {
    // Anchoring shape is a witness detail; the committed public values (the x the
    // vault verifies) are identical to the per-anchor batch.
    assert_eq!(
        build_b2_shared_anchor_fixture().public_values,
        build_b2_direct_bridge_fixture().public_values,
    );
}

#[test]
fn grouped_split_siblings_share_one_wide_nonce_and_two_nullifiers() {
    use bridge_return_core::{lock_ref_root, u256_from_u64};
    use bridge_return_guest::{execute_wire, wire};
    use bridge_return_host::fixture::{split_siblings_batch, split_siblings_fixture_json};

    let input = split_siblings_batch();
    assert_eq!(input.return_leaves.len(), 2);
    assert_ne!(
        input.return_leaves[0].nullifier,
        input.return_leaves[1].nullifier
    );
    assert_eq!(input.sorted_lock_refs.len(), 1);
    assert_eq!(input.sorted_lock_refs[0].nonce[23], 1);
    assert_eq!(
        input.sorted_lock_refs[0].gross_amount,
        u256_from_u64(1_000_000)
    );
    assert_eq!(
        execute_wire(&wire::encode_guest_input(&input))
            .unwrap()
            .public_values,
        input.public_values
    );
    if std::env::var_os("BRIDGE_PRINT_SIBLING_TOKEN_VECTOR").is_some() {
        println!(
            "{}",
            serde_json::to_string_pretty(&split_siblings_fixture_json(&input)).unwrap()
        );
    }

    let mut wrong_gross = input.clone();
    wrong_gross.sorted_lock_refs[0].gross_amount = u256_from_u64(999_999);
    wrong_gross.public_values.lock_ref_root = lock_ref_root(&wrong_gross.sorted_lock_refs).unwrap();
    assert!(matches!(
        execute(&wrong_gross),
        Err(bridge_return_core::BridgeCoreError::WrongLockObligation)
    ));

    let mut wrong_digest = input.clone();
    wrong_digest.sorted_lock_refs[0].digest[0] ^= 1;
    wrong_digest.public_values.lock_ref_root =
        lock_ref_root(&wrong_digest.sorted_lock_refs).unwrap();
    assert!(matches!(
        execute(&wrong_digest),
        Err(bridge_return_core::BridgeCoreError::WrongLockObligation)
    ));

    let mut repeated_burn = input;
    let smaller =
        usize::from(repeated_burn.return_leaves[1].amount < repeated_burn.return_leaves[0].amount);
    repeated_burn.return_leaves[1 - smaller] = repeated_burn.return_leaves[smaller];
    repeated_burn.witness.bridge_burns[1 - smaller] =
        repeated_burn.witness.bridge_burns[smaller].clone();
    repeated_burn.public_values.return_root =
        bridge_return_core::return_root(&repeated_burn.return_leaves);
    repeated_burn.public_values.total_amount =
        bridge_return_core::sum_amounts(&repeated_burn.return_leaves);
    repeated_burn.sorted_lock_refs[0].gross_amount = repeated_burn.public_values.total_amount;
    repeated_burn.public_values.lock_ref_root =
        lock_ref_root(&repeated_burn.sorted_lock_refs).unwrap();
    assert!(matches!(
        execute(&repeated_burn),
        Err(bridge_return_core::BridgeCoreError::WrongAccumulatorWitness)
    ));
}

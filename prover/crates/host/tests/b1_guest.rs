use bridge_return_core::{public_values_abi, public_values_digest};
use bridge_return_guest::{execute, execute_public_output, execute_wire, wire};
use bridge_return_host::fixture::{
    b1_fixture_json, build_b1_direct_bridge_fixture, build_split_bridge_fixture, split_fixture_json,
};

#[test]
fn guest_executes_direct_bridge_burn_b1() {
    let fixture = build_b1_direct_bridge_fixture();

    if std::env::var_os("BRIDGE_PRINT_B1_TOKEN_VECTOR").is_some() {
        println!(
            "{}",
            serde_json::to_string_pretty(&b1_fixture_json(&fixture)).unwrap()
        );
    }

    assert_eq!(execute(&fixture.input), Ok(fixture.input.public_values));
    let output = execute_public_output(&fixture.input).unwrap();
    assert_eq!(output.public_values, fixture.input.public_values);
    assert_eq!(
        output.public_values_abi,
        public_values_abi(&fixture.input.public_values)
    );
    assert_eq!(
        output.public_values_digest,
        public_values_digest(&fixture.input.public_values)
    );
    assert_wire_executes(&fixture.input);
}

#[test]
fn guest_executes_split_bridge_burn_b1() {
    let fixture = build_split_bridge_fixture();

    if std::env::var_os("BRIDGE_PRINT_SPLIT_TOKEN_VECTOR").is_some() {
        println!(
            "{}",
            serde_json::to_string_pretty(&split_fixture_json(&fixture)).unwrap()
        );
    }

    assert_eq!(execute(&fixture.input), Ok(fixture.input.public_values));
    let output = execute_public_output(&fixture.input).unwrap();
    assert_eq!(output.public_values, fixture.input.public_values);
    assert_eq!(
        output.public_values_abi,
        public_values_abi(&fixture.input.public_values)
    );
    assert_eq!(
        output.public_values_digest,
        public_values_digest(&fixture.input.public_values)
    );
    assert_wire_executes(&fixture.input);
}

fn assert_wire_executes(input: &bridge_return_guest::GuestInput) {
    let bytes = wire::encode_guest_input(input);
    assert_eq!(wire::decode_guest_input(&bytes), Ok(input.clone()));
    let output = execute_wire(&bytes).unwrap();
    assert_eq!(output.public_values, input.public_values);
    assert_eq!(
        output.public_values_abi,
        public_values_abi(&input.public_values)
    );
    assert_eq!(
        output.public_values_digest,
        public_values_digest(&input.public_values)
    );
}

#[test]
fn v5_wire_bounds_release_group_burn_and_nested_node_counts() {
    let input = build_b1_direct_bridge_fixture().input;
    let wire = wire::encode_guest_input(&input);
    let public_batch = 4 + 184 + 7 * 32;
    let release_count = 4 + 184 + 7 * 32 + 4 + 32;
    let group_count = release_count + 4 + 144;
    let proof_len = group_count + 4 + 96;
    let burn_count = proof_len + 4 + input.witness.accumulator_proof.len();
    let token_len = burn_count + 4;
    let token_bytes =
        u32::from_be_bytes(wire[token_len..token_len + 4].try_into().unwrap()) as usize;
    let nodes = token_len + 4 + token_bytes + 8 + 2 + 8 + 8;
    for (offset, value) in [
        (public_batch, 0),
        (release_count, u32::MAX),
        (group_count, 0),
        (group_count, 2),
        (proof_len, u32::MAX),
        (burn_count, u32::MAX),
        (nodes, u32::MAX),
    ] {
        let mut bad = wire.clone();
        bad[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
        assert_eq!(
            wire::decode_guest_input(&bad),
            Err(bridge_return_core::BridgeCoreError::WireDecodeFailed)
        );
    }
    let mut huge = wire;
    huge[public_batch..public_batch + 4].copy_from_slice(&u32::MAX.to_be_bytes());
    huge[release_count..release_count + 4].copy_from_slice(&u32::MAX.to_be_bytes());
    assert!(wire::decode_guest_input(&huge).is_err());
}

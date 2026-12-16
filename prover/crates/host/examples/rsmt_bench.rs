use std::{error::Error, fs, time::Instant};

use bridge_return_guest::{execute_wire, wire::encode_guest_input};
use bridge_return_host::fixture::{benchmark_burns, split_siblings_batch};
use bridge_return_sdk_ext::accumulator::{ordered_insert_witnesses, NullifierTree};
use serde_json::json;
use unicity_token::crypto::hash::sha256;

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [cmd, history, shape, output] if cmd == "fixture" => {
            fixture(history.parse()?, shape, output)
        }
        #[cfg(feature = "sp1")]
        [cmd, elf, input] if cmd == "execute" => {
            let result = bridge_return_host::sp1::execute_elf(elf.as_ref(), fs::read(input)?)?;
            println!("{}", json!({"cycles": result.cycles}));
            Ok(())
        }
        _ => Err("usage: rsmt_bench fixture <history size> <batch size|siblings> <wire file>\n       rsmt_bench execute <elf> <wire file> (--features sp1)".into()),
    }
}

fn fixture(history: u64, shape: &str, output: &str) -> Result<(), Box<dyn Error>> {
    let mut input = if shape == "siblings" {
        split_siblings_batch()
    } else {
        let batch = shape.parse()?;
        if !(1..=64).contains(&batch) {
            return Err("batch size must be in 1..=64".into());
        }
        benchmark_burns(batch)
    };
    let nullifiers: Vec<_> = input
        .return_leaves
        .iter()
        .map(|leaf| leaf.nullifier)
        .collect();

    let started = Instant::now();
    let history_keys = (0..history)
        .map(|index| sha256(&index.to_be_bytes()).data().try_into().unwrap())
        .collect();
    let tree = NullifierTree::from_benchmark_history(history_keys)
        .map_err(|error| format!("invalid synthetic history: {error:?}"))?;
    let history_seconds = started.elapsed().as_secs_f64();

    let started = Instant::now();
    let old_root = tree.root();
    let (witnesses, new_root) = ordered_insert_witnesses(&tree, &nullifiers)
        .map_err(|error| format!("cannot build accumulator witnesses: {error:?}"))?;
    let host_witness_seconds = started.elapsed().as_secs_f64();
    let steps: usize = witnesses.iter().map(|proof| proof.steps().len()).sum();
    input.public_values.spent_root_old = old_root;
    input.public_values.spent_root_new = new_root;
    input.witness.accumulator_witnesses = witnesses;

    let wire = encode_guest_input(&input);
    execute_wire(&wire).map_err(|error| format!("native relation rejected fixture: {error:?}"))?;
    fs::write(output, &wire)?;
    let batch = nullifiers.len();
    println!(
        "{}",
        json!({
            "history": history,
            "batch": batch,
            "lock_groups": input.sorted_lock_refs.len(),
            "history_seconds": history_seconds,
            "host_witness_seconds": host_witness_seconds,
            "wire_bytes": wire.len(),
            "accumulator_witness_bytes": 4 + 5 * batch + 33 * steps,
            "accumulator_sha_calls": 513 * batch + steps,
        })
    );
    Ok(())
}

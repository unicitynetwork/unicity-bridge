use std::{error::Error, fs, time::Instant};

use bridge_return_guest::{execute_wire, wire::encode_guest_input};
use bridge_return_host::fixture::{benchmark_burns, split_siblings_batch};
use bridge_return_host::s2::{rebuild, SettledBatch};
use bridge_return_sdk_ext::rsmt::NullifierTree;
use serde_json::json;
use unicity_token::crypto::hash::sha256;

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [cmd, history, shape, output] if cmd == "fixture" => {
            fixture(history.parse()?, shape, output)
        }
        [cmd, history] if cmd == "replay" => replay(history.parse()?),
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
    let (proof, next) = tree
        .prove_batch(&nullifiers)
        .map_err(|error| format!("cannot build accumulator witnesses: {error:?}"))?;
    let host_witness_seconds = started.elapsed().as_secs_f64();
    let proof_bytes = proof.len();
    let sha_calls = accumulator_sha_calls(&proof);
    input.public_values.spent_root_old = old_root;
    input.public_values.spent_root_new = next.root();
    input.witness.accumulator_proof = proof;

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
            "accumulator_witness_bytes": 4 + proof_bytes,
            "accumulator_sha_calls": sha_calls,
        })
    );
    Ok(())
}

fn replay(history: u64) -> Result<(), Box<dyn Error>> {
    let mut tree = NullifierTree::new();
    let mut batches = Vec::new();
    for index in 0..history {
        let key = sha256(&index.to_be_bytes()).data().try_into().unwrap();
        let spent_root_old = tree.root();
        tree.insert(key)
            .map_err(|error| format!("history key: {error:?}"))?;
        batches.push(SettledBatch {
            nullifiers: vec![key],
            spent_root_old,
            spent_root_new: tree.root(),
            txid: None,
        });
    }
    let started = Instant::now();
    let acc = rebuild(&batches)?;
    println!(
        "{}",
        json!({
            "history": history, "batches": acc.batches.len(),
            "replay_seconds": started.elapsed().as_secs_f64(),
        })
    );
    Ok(())
}

fn accumulator_sha_calls(mut proof: &[u8]) -> usize {
    let mut old = Vec::new();
    let mut calls = 0;
    while let Some((&opcode, bytes)) = proof.split_first() {
        let size = match opcode {
            0 => {
                old.push(true);
                32
            }
            1 => {
                old.push(false);
                calls += 1;
                0
            }
            2 => {
                let right = old.pop().unwrap();
                let left = old.pop().unwrap();
                calls += 1 + usize::from(left && right);
                old.push(left || right);
                1
            }
            3 => {
                old.push(true);
                calls += 1;
                97
            }
            4 => {
                old.push(true);
                calls += 1;
                32
            }
            _ => unreachable!("unknown generated opcode"),
        };
        proof = &bytes[size..];
    }
    calls
}

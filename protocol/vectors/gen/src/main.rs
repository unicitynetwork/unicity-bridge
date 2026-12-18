//! Reference generator for the Unicity bridge cross-stack conformance vectors.
//! `BRIDGE_PROTO_VERSION = 5`. See ../../interop.md.
//!
//! The standalone generator covers hash, ABI, CBOR and accumulator derivations.
//! The prover host generates the token fixtures, which require the SDK.
//!
//! Run: `cargo run` (in this directory). Writes one coherent example per group
//! into ../<group>/*.json, all threaded through a single example deployment.

mod abi;
mod accumulator;
mod cbor;
mod derive;
mod hash;
mod json;

use derive::{Config, LockRecord, LockRef, PublicValues, ReasonParams, ReturnLeaf};
use json::{hex, Obj};
use std::fs;
use std::path::Path;

fn main() {
    hash::self_test();

    let base = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf();
    let version = fs::read_to_string(base.join("VERSION")).unwrap_or_default();
    println!(
        "bridge-vectors generator — BRIDGE_PROTO_VERSION={}",
        version.trim()
    );

    // ---- one example deployment, threaded through every group ----------------
    let chain_id_str = "11155111"; // Ethereum Sepolia
    let asset_evm_hex = "1c7d4b196cb0c7b01d743fbc6116a902379c7238"; // Sepolia USDC
    let cfg = Config {
        source_chain_id: 11155111,
        vault: h20("00000000000000000000000000000000000000a1"),
        asset: h20(asset_evm_hex),
        token_type: derive::token_type("eip155", chain_id_str, asset_evm_hex),
        coin_id: derive::coin_id("eip155", chain_id_str, asset_evm_hex),
        reason_tag: 39048,
        lock_domain: hash::sha256(b"UNICITY_BR_LOCK"),
        nullifier_domain: hash::sha256(b"UNICITY_BR_NUL"),
    };
    let cfg_hash = derive::config_hash(&cfg);

    // ---- config --------------------------------------------------------------
    write(&base, "config", "config-00.json", Obj::new()
        .str("description", "config -> tokenType/coinId + configHash (00 §2); configHash = keccak256(abi.encode(...))")
        .obj("in", Obj::new()
            .num("source_chain_id", cfg.source_chain_id)
            .str("chain_family", "eip155")
            .str("chain_id_str", chain_id_str)
            .str("asset_evm_hex", asset_evm_hex)
            .hex("vault", &cfg.vault)
            .hex("asset", &cfg.asset)
            .num("reason_tag", cfg.reason_tag)
            .hex("lock_domain", &cfg.lock_domain)
            .hex("nullifier_domain", &cfg.nullifier_domain))
        .obj("out", Obj::new()
            .hex("token_type", &cfg.token_type)
            .hex("coin_id", &cfg.coin_id)
            .hex("config_hash", &cfg_hash))
        .render());

    // ---- lock ----------------------------------------------------------------
    let recipient_cbor = vec![0xa2u8, 0x01, 0x58, 0x21, 0x03]; // placeholder predicate CBOR
    let lock = LockRecord {
        nonce: u256(7),
        amount: u256(1_000_000), // 1 USDT (6 decimals)
        unicity_token_id: hash::sha256(b"example-unicity-token-id"),
        recipient_commitment: derive::recipient_commitment(&recipient_cbor),
    };
    let lock_digest = derive::lock_digest(&cfg, &lock);
    write(&base, "lock", "lock-00.json", Obj::new()
        .str("description", "LockRecord -> recipientCommitment + lockDigest (00 §3); lockDigest = keccak256(abi.encode(...))")
        .obj("in", Obj::new()
            .num("nonce", 7)
            .hex("amount", &lock.amount)
            .hex("unicity_token_id", &lock.unicity_token_id)
            .hex("recipient_cbor", &recipient_cbor)
            .hex("config_hash", &cfg_hash))
        .obj("out", Obj::new()
            .hex("recipient_commitment", &lock.recipient_commitment)
            .hex("lock_digest", &lock_digest))
        .render());

    let mut first_wide_nonce = [0; 32];
    first_wide_nonce[23] = 1;
    let txid = [0x77; 32];
    for (index, nonce) in [u256(u64::MAX.into()), first_wide_nonce, [0xff; 32]].into_iter().enumerate() {
        let amount = u64::MAX;
        let wide = LockRecord { nonce, amount: u256(amount.into()), ..lock };
        let digest = derive::lock_digest(&cfg, &wide);
        let lock_ref_root = derive::lock_ref_root(&[LockRef { nonce, digest, gross_amount: wide.amount }]);
        let mut reason = cbor::tag(1_330_002);
        reason.extend(cbor::array_header(8));
        reason.extend(cbor::uint(1));
        reason.extend(cbor::uint(cfg.source_chain_id));
        reason.extend(cbor::bytes(&cfg.vault));
        reason.extend(cbor::bytes(&cfg.asset));
        reason.extend(cbor::bytes(&txid));
        reason.extend(cbor::uint(3));
        reason.extend(cbor::uint(amount));
        reason.extend(cbor::uint256(&nonce));
        write(&base, "lock", &format!("lock-{:02}.json", index + 1), Obj::new()
            .str("description", "Maximum admitted lock amount with a boundary uint256 nonce")
            .obj("in", Obj::new()
                .hex("nonce", &nonce)
                .hex("amount", &wide.amount)
                .hex("txid", &txid)
                .num("log_index", 3)
                .hex("unicity_token_id", &lock.unicity_token_id)
                .hex("recipient_cbor", &recipient_cbor)
                .hex("config_hash", &cfg_hash))
            .obj("out", Obj::new()
                .hex("recipient_commitment", &lock.recipient_commitment)
                .hex("lock_digest", &digest)
                .hex("lock_ref_root", &lock_ref_root)
                .hex("justification_cbor", &reason))
            .render());
    }

    // ---- reason --------------------------------------------------------------
    let reason = ReasonParams {
        version: 1,
        recipient: h20("00000000000000000000000000000000000000b2"),
        amount: u256(1_000_000),
        fee_recipient: h20("00000000000000000000000000000000000000c3"),
        fee_amount: u256(2_000),
        deadline: 1_900_000_000,
    };
    let reason_cbor = derive::reason_cbor(&cfg, &reason);
    let reason_hash = hash::sha256(&reason_cbor); // = H(reasonBytes), bound by BurnPredicate(H(reasonBytes)) (00 §4)
    write(&base, "reason", "reason-00.json", Obj::new()
        .str("description", "BridgeBackReason fields -> canonical CBOR (reasonBytes, in burn aux data) + reasonHash bound by BurnPredicate(H(reasonBytes)) (00 §4); PROVISIONAL, confirm vs SDK at M0")
        .obj("in", Obj::new()
            .num("version", reason.version)
            .num("source_chain_id", cfg.source_chain_id)
            .hex("vault", &cfg.vault)
            .hex("asset", &cfg.asset)
            .hex("token_type", &cfg.token_type)
            .hex("coin_id", &cfg.coin_id)
            .hex("recipient", &reason.recipient)
            .hex("amount", &reason.amount)
            .hex("fee_recipient", &reason.fee_recipient)
            .hex("fee_amount", &reason.fee_amount)
            .num("deadline", reason.deadline)
            .num("reason_tag", cfg.reason_tag))
        .obj("out", Obj::new()
            .hex("reason_cbor", &reason_cbor)
            .hex("reason_hash", &reason_hash))
        .render());

    // ---- nullifier -----------------------------------------------------------
    let state_id = hash::sha256(b"example-burn-state-id");
    let tx_hash = hash::sha256(b"example-burn-tx-hash");
    let bt_id = derive::burn_transition_id(&state_id, &tx_hash);
    let nullifier_a = derive::nullifier(&cfg_hash, &bt_id);
    write(&base, "nullifier", "nullifier-00.json", Obj::new()
        .str("description", "(stateId, txHash, configHash) -> burnTransitionId, nullifier (00 §5); H = SHA-256 over CBOR array")
        .obj("in", Obj::new()
            .hex("state_id", &state_id)
            .hex("tx_hash", &tx_hash)
            .hex("config_hash", &cfg_hash))
        .obj("out", Obj::new()
            .hex("burn_transition_id", &bt_id)
            .hex("nullifier", &nullifier_a))
        .render());

    // ---- public (two leaves, two lock refs) ----------------------------------
    let bt_b =
        derive::burn_transition_id(&hash::sha256(b"burn-state-b"), &hash::sha256(b"burn-tx-b"));
    let nullifier_b = derive::nullifier(&cfg_hash, &bt_b);
    let leaves = vec![
        ReturnLeaf {
            nullifier: nullifier_a,
            recipient: reason.recipient,
            amount: u256(400_000),
            fee_recipient: reason.fee_recipient,
            fee_amount: u256(1_000),
            deadline: reason.deadline,
        },
        ReturnLeaf {
            nullifier: nullifier_b,
            recipient: h20("00000000000000000000000000000000000000d4"),
            amount: u256(600_000),
            fee_recipient: h20("0000000000000000000000000000000000000000"),
            fee_amount: u256(0),
            deadline: 0,
        },
    ];
    let refs = vec![
        // intentionally unsorted to exercise the sort-by-nonce rule
        LockRef {
            nonce: u256(7),
            digest: lock_digest,
            gross_amount: leaves[0].amount,
        },
        LockRef {
            nonce: u256(3),
            digest: hash::sha256(b"another-lock-digest"),
            gross_amount: leaves[1].amount,
        },
    ];
    let return_root = derive::return_root(&leaves);
    let lock_ref_root = derive::lock_ref_root(&refs);
    let pv = PublicValues {
        domain_tag: derive::domain_tag(),
        config_hash: cfg_hash,
        trust_base_hash: hash::sha256(b"example-root-trust-base"),
        spent_root_old: [0u8; 32], // EMPTY_TREE_ROOT placeholder (00 §6)
        spent_root_new: hash::sha256(b"example-new-spent-root"),
        return_root,
        lock_ref_root,
        batch_size: 2,
        total_amount: u256(1_000_000),
    };
    let pv_abi = derive::public_values_abi(&pv);

    let leaf_json = |l: &ReturnLeaf| {
        Obj::new()
            .hex("nullifier", &l.nullifier)
            .hex("recipient", &l.recipient)
            .hex("amount", &l.amount)
            .hex("fee_recipient", &l.fee_recipient)
            .hex("fee_amount", &l.fee_amount)
            .num("deadline", l.deadline)
            .render_inline()
    };
    let ref_json = |r: &LockRef| {
        Obj::new()
            .num("nonce", u64::from_be_bytes(r.nonce[24..].try_into().unwrap()))
            .hex("digest", &r.digest)
            .hex("gross_amount", &r.gross_amount)
            .render_inline()
    };
    let leaves_arr = format!("[{}, {}]", leaf_json(&leaves[0]), leaf_json(&leaves[1]));
    let refs_arr = format!("[{}, {}]", ref_json(&refs[0]), ref_json(&refs[1]));

    write(&base, "public", "public-00.json", Obj::new()
        .str("description", "ReturnLeaf[]/SourceLockRef[] -> returnRoot/lockRefRoot (keccak over fixed-width words) + PublicValues ABI (00 §7)")
        .obj("in", Obj::new()
            .raw("leaves", leaves_arr)
            .raw("lock_refs", refs_arr)
            .hex("trust_base_hash", &pv.trust_base_hash)
            .hex("spent_root_old", &pv.spent_root_old)
            .hex("spent_root_new", &pv.spent_root_new)
            .num("batch_size", pv.batch_size as u64)
            .hex("total_amount", &pv.total_amount))
        .obj("out", Obj::new()
            .hex("domain_tag", &pv.domain_tag)
            .hex("return_root", &return_root)
            .hex("lock_ref_root", &lock_ref_root)
            .hex("config_hash", &cfg_hash)
            .hex("public_values_abi", &pv_abi))
        .render());

    // ---- accumulator --------------------------------------------------------
    let nullifiers = vec![nullifier_a, nullifier_b, hash::sha256(b"burn-nullifier-c")];
    let mut tree = accumulator::Tree::new();
    let mut roots = Vec::new();
    let mut witnesses = Vec::new();
    for n in &nullifiers {
        let against_root = tree.root();
        let witness = tree.witness(n).expect("canonical witness");
        tree.insert(*n);
        let new_root = tree.root();
        roots.push(new_root);
        witnesses.push(witness_json(n, &against_root, &new_root, &witness));
    }
    write(&base, "accumulator", "accumulator-00.json", Obj::new()
        .str("description", "Radix nullifier roots with terminal-leaf absence certificates for each prior root")
        .obj("in", Obj::new()
            .hex("empty_root", &accumulator::EMPTY_TREE_ROOT)
            .raw("nullifiers", hash_array(&nullifiers)))
        .obj("out", Obj::new()
            .raw("roots", hash_array(&roots))
            .raw("witnesses", format!("[{}]", witnesses.join(", "))))
        .render());

    // The host's deterministic certified burn fixture supplies these keys.
    // Feed the reference in submission order, which differs from radix order.
    let added = [
        "d6d9c30b0b52601027b28b69f9d31bbca364dfce993981e00a823758cd8258e0",
        "8d7bc69075da0c002cebad8ff4ce86d15da353fe71f9a43767112ee18bc963fa",
        "6331d48307a4e07fb9fe06d15b714bd707bb2baf8d4621084ff9112ce1737913",
    ].map(|key| unhex(key).try_into().unwrap());
    let [a, b, c] = added;
    let flip = |mut key: [u8; 32], bit: usize| {
        key[bit / 8] ^= 128 >> (bit % 8);
        key
    };
    let old_branch = flip(b, 24);
    let prior = [
        flip(a, 255), // Leaves a preserved leaf to open at a new junction.
        old_branch, flip(old_branch, 255), // Opens a preserved junction.
        flip(c, 255), flip(c, 20), // Leaves an opaque child at an existing junction.
    ];
    let (old_root, new_root, proof) = accumulator::continuation_vector(&prior, &added);
    write(&base, "accumulator", "accumulator-01.json", Obj::new()
        .str("description", "Canonical continuation for three certified burns in descending submission order")
        .obj("in", Obj::new()
            .raw("prior_nullifiers", hash_array(&prior))
            .raw("nullifiers", hash_array(&added)))
        .obj("out", Obj::new()
            .hex("spent_root_old", &old_root)
            .hex("spent_root_new", &new_root)
            .hex("proof", &proof))
        .render());

    let value_amount: u64 = 1_000_000;
    let payload = |memo: &[u8]| {
        let mut v = cbor::tag(39050);
        v.extend(cbor::array_header(3));
        v.extend(cbor::uint(1));
        v.extend(cbor::array_header(1));
        v.extend(cbor::array_header(2));
        v.extend(cbor::bytes(&cfg.coin_id));
        v.extend(cbor::bytes(&value_amount.to_be_bytes()[5..]));
        v.extend_from_slice(memo);
        v
    };
    let null_memo = payload(&[0xf6]);
    let mut trailing = null_memo.clone();
    trailing.push(0x00);
    let invalid = [
        ("the memo is an integer", payload(&cbor::uint(0))),
        ("the memo is a text string", payload(&cbor::text("memo"))),
        ("a byte follows the payload", trailing),
    ];
    let invalid_arr: Vec<String> = invalid
        .iter()
        .map(|(why, bytes)| Obj::new().str("why", why).hex("payload", bytes).render_inline())
        .collect();
    write(&base, "value", "value-00.json", Obj::new()
        .str("description", "wallet value payload tag(39050) [ 1, [[coinId, amount]], memo ]: the memo is a byte string or null and nothing follows the item; accept `valid` with this amount, reject every `invalid`")
        .obj("in", Obj::new()
            .hex("coin_id", &cfg.coin_id)
            .num("amount", value_amount))
        .raw("valid", format!("[\"0x{}\", \"0x{}\"]", hex(&null_memo), hex(&payload(&cbor::bytes(b"memo")))))
        .raw("invalid", format!("[{}]", invalid_arr.join(", ")))
        .render());

    println!("done — token vectors are regenerated separately with bridge-return-host.");
}

// ---- helpers ---------------------------------------------------------------

fn u256(n: u128) -> [u8; 32] {
    let mut w = [0u8; 32];
    w[16..].copy_from_slice(&n.to_be_bytes());
    w
}

fn h20(s: &str) -> [u8; 20] {
    let v = unhex(s);
    let mut a = [0u8; 20];
    a.copy_from_slice(&v);
    a
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("valid hex"))
        .collect()
}

fn hash_array(hashes: &[[u8; 32]]) -> String {
    let elements: Vec<_> = hashes.iter().map(|hash| format!("\"0x{}\"", hex(hash))).collect();
    format!("[{}]", elements.join(", "))
}

fn write(base: &Path, group: &str, file: &str, content: String) {
    let dir = base.join(group);
    fs::create_dir_all(&dir).expect("create group dir");
    fs::write(dir.join(file), content).expect("write vector");
    println!("  wrote {group}/{file}");
}

fn witness_json(
    nullifier: &[u8; 32],
    against_root: &[u8; 32],
    new_root: &[u8; 32],
    witness: &[u8],
) -> String {
    Obj::new()
        .hex("nullifier", nullifier)
        .hex("against_root", against_root)
        .hex("new_root", new_root)
        .hex("proof", witness)
        .render_inline()
}

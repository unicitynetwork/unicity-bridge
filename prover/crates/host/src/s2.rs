//! S2 — rebuild the nullifier accumulator from on-chain settlement events.
//!
//! The vault advances its replay accumulator once per settled batch and emits:
//!   - `Released { nullifier, recipient, amount, feeRecipient, feeAmount, deadline }`
//!     once per leaf, and
//!   - `BatchFulfilled { spentRootOld, spentRootNew, batchSize, totalAmount }`
//!     once per batch.
//!
//! Rebuild the radix tree by verifying each emitted batch's transition, then
//! build the consistency proof for the next batch from the verified snapshot.

use std::collections::{hash_map::Entry, HashMap};

use bridge_return_sdk_ext::rsmt::{batch_roots, NullifierTree, EMPTY_TREE_ROOT};

use crate::{HostError, Result};

/// One settled batch, as read from the vault's events. `nullifiers` are the
/// per-leaf `Released.nullifier` values **in the batch's leaf order**; the roots
/// are the matching `BatchFulfilled` fields, and `txid` the transaction that emitted
/// them, when the source names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettledBatch {
    pub nullifiers: Vec<[u8; 32]>,
    pub spent_root_old: [u8; 32],
    pub spent_root_new: [u8; 32],
    pub txid: Option<String>,
}

impl SettledBatch {
    /// The same accumulator step: what one source names its transaction does not change it.
    pub fn same_transition(&self, other: &SettledBatch) -> bool {
        self.nullifiers == other.nullifiers
            && self.spent_root_old == other.spent_root_old
            && self.spent_root_new == other.spent_root_new
    }
}

/// The decoded settlement log a chain watcher hands to S2: the ordered settled
/// batches plus, optionally, the vault's current on-chain `spentRoot` so the
/// caller can assert the rebuilt accumulator actually matches the chain.
#[derive(Debug, Clone, Default)]
pub struct SettledLog {
    pub batches: Vec<SettledBatch>,
    /// The vault's live `spentRoot()`, if the watcher included it.
    pub on_chain_spent_root: Option<[u8; 32]>,
    pub config_hash: Option<[u8; 32]>,
    /// Program key read at the same vault log cutoff.
    pub vkey: Option<[u8; 32]>,
}

/// Parse the settlement-log JSON emitted by a chain watcher (e.g.
/// `relayer-eth.js events`) into a [`SettledLog`]. Shape:
/// `{ "batches": [{ "nullifiers": [hex…], "spent_root_old": hex, "spent_root_new": hex,
///    "txid": string? }], "spent_root": hex? }`. This is the single decoder shared by the `s2-rebuild`
/// CLI and the live service, so both agree on the wire shape.
pub fn parse_settled_log(json: &serde_json::Value) -> Result<SettledLog> {
    let err = |m: String| HostError::Check(m);
    let b32 = |v: &serde_json::Value| -> Result<[u8; 32]> {
        let s = v
            .as_str()
            .ok_or_else(|| err("expected hex string".to_string()))?;
        hex::decode(s.strip_prefix("0x").unwrap_or(s))?
            .try_into()
            .map_err(|_| err("expected 32 bytes".to_string()))
    };
    let b32_arr = |v: &serde_json::Value| -> Result<Vec<[u8; 32]>> {
        v.as_array()
            .ok_or_else(|| err("expected array".to_string()))?
            .iter()
            .map(b32)
            .collect()
    };
    let mut batches = Vec::new();
    for b in json["batches"]
        .as_array()
        .ok_or_else(|| err("settlement log: missing `batches` array".to_string()))?
    {
        let txid = match b.get("txid") {
            None | Some(serde_json::Value::Null) => None,
            Some(serde_json::Value::String(t)) if t.is_empty() => None,
            Some(serde_json::Value::String(t)) => Some(t.clone()),
            Some(_) => return Err(err("settlement log: `txid` must be a string".to_string())),
        };
        batches.push(SettledBatch {
            nullifiers: b32_arr(&b["nullifiers"])?,
            spent_root_old: b32(&b["spent_root_old"])?,
            spent_root_new: b32(&b["spent_root_new"])?,
            txid,
        });
    }
    let on_chain_spent_root = match json.get("spent_root") {
        Some(v) if !v.is_null() => Some(b32(v)?),
        _ => None,
    };
    Ok(SettledLog {
        batches,
        on_chain_spent_root,
        config_hash: json.get("config_hash").filter(|v| !v.is_null()).map(b32).transpose()?,
        vkey: json.get("vkey").filter(|v| !v.is_null()).map(b32).transpose()?,
    })
}

/// The reconstructed accumulator after replaying the event log.
#[derive(Debug, Clone)]
pub struct RebuiltAccumulator {
    pub tree: NullifierTree,
    /// Current root — equals the vault's on-chain `spentRoot`.
    pub spent_root: [u8; 32],
    /// Total nullifiers spent so far (across all batches).
    pub spent_count: usize,
    /// The transaction that spent each nullifier, for those whose batch a source named one for.
    pub txids: HashMap<[u8; 32], String>,
    /// The transitions replayed, in chain order, one per distinct batch, each with the
    /// first txid any copy of it names.
    pub batches: Vec<SettledBatch>,
}

impl RebuiltAccumulator {
    /// Whether the log spent `nullifier`.
    pub fn is_spent(&self, nullifier: &[u8; 32]) -> bool {
        self.tree.contains(nullifier)
    }
}

/// Replay `batches` into the accumulator by following the root links from the
/// empty tree: each step takes the batch whose `spentRootOld` is the current
/// root and checks that its `spentRootNew` is what the accumulator computes.
/// The input may come from more than one source and in any order; a duplicate of
/// the same transition is applied once, and takes the first txid any copy names. A
/// batch no reached root continues, or two different batches continuing the same root,
/// mean the log is incomplete or tampered — the relayer must not settle on top of an
/// unverified state.
pub fn rebuild(batches: &[SettledBatch]) -> Result<RebuiltAccumulator> {
    let mut links = HashMap::with_capacity(batches.len());
    for (i, batch) in batches.iter().enumerate() {
        match links.entry(batch.spent_root_old) {
            Entry::Vacant(slot) => {
                slot.insert((i, batch, batch.txid.as_ref()));
            }
            Entry::Occupied(mut slot) => {
                let (prior_i, prior, txid) = slot.get_mut();
                if !prior.same_transition(batch) {
                    return Err(HostError::Check(format!(
                        "S2 batches {prior_i} and {i} both continue root 0x{} with different contents",
                        hex::encode(batch.spent_root_old),
                    )));
                }
                *txid = txid.or(batch.txid.as_ref());
            }
        }
    }

    let mut tree = NullifierTree::new();
    let mut root = EMPTY_TREE_ROOT;
    let mut spent_count = 0usize;
    let mut txids = HashMap::new();
    let mut replayed = Vec::with_capacity(links.len());
    while let Some((i, batch, txid)) = links.remove(&root) {
        if batch.nullifiers.is_empty() {
            return Err(HostError::Check(format!("S2 batch {i}: empty batch")));
        }
        for &nullifier in &batch.nullifiers {
            tree.insert(nullifier).map_err(|_| {
                HostError::Check(format!(
                    "S2 batch {i}: nullifier 0x{} is spent twice",
                    hex::encode(nullifier),
                ))
            })?;
        }
        let new_root = tree.root();
        if new_root != batch.spent_root_new {
            return Err(HostError::Check(format!(
                "S2 batch {i}: recomputed spentRootNew 0x{} != chain 0x{}",
                hex::encode(new_root),
                hex::encode(batch.spent_root_new),
            )));
        }
        if let Some(txid) = txid {
            for nullifier in &batch.nullifiers {
                txids.insert(*nullifier, txid.clone());
            }
        }
        replayed.push(SettledBatch {
            txid: txid.cloned(),
            ..batch.clone()
        });
        root = new_root;
        spent_count += batch.nullifiers.len();
    }
    if let Some((i, batch, _)) = links.into_values().min_by_key(|(i, _, _)| *i) {
        return Err(HostError::Check(format!(
            "S2 batch {i}: spentRootOld 0x{} does not chain from any settled root (rebuild stopped at 0x{})",
            hex::encode(batch.spent_root_old), hex::encode(root),
        )));
    }
    Ok(RebuiltAccumulator {
        tree,
        spent_root: root,
        spent_count,
        txids,
        batches: replayed,
    })
}

/// Rebuild from a [`SettledLog`] and, when the watcher reported the vault's live
/// `spentRoot`, assert the reconstructed root matches it. A divergence means the
/// event log is incomplete/tampered or came from a different accumulator version
/// — settling on top of it would revert on-chain (`vault: stale root`), so fail
/// loudly *before* spending a ~7-minute proof.
pub fn rebuild_verified(log: &SettledLog) -> Result<RebuiltAccumulator> {
    let acc = rebuild(&log.batches)?;
    if let Some(on_chain) = log.on_chain_spent_root {
        if acc.spent_root != on_chain {
            return Err(HostError::Check(format!(
                "accumulator diverged from chain: rebuilt spentRoot 0x{} != on-chain 0x{} \
                 ({} batch(es), {} nullifier(s) replayed) — event log incomplete or stale",
                hex::encode(acc.spent_root),
                hex::encode(on_chain),
                log.batches.len(),
                acc.spent_count,
            )));
        }
    }
    Ok(acc)
}

/// The one consistency proof and both roots for the next batch.
#[derive(Debug, Clone)]
pub struct NextBatch {
    pub spent_root_old: [u8; 32],
    pub proof: Vec<u8>,
    pub spent_root_new: [u8; 32],
}

pub fn next_batch(acc: &RebuiltAccumulator, new_nullifiers: &[[u8; 32]]) -> Result<NextBatch> {
    let spent_root_old = acc.tree.root();
    let (proof, next) = acc
        .tree
        .prove_batch(new_nullifiers)
        .map_err(|e| HostError::Check(format!("S2 next batch: {e:?}")))?;
    let spent_root_new = next.root();
    let mut sorted = new_nullifiers.to_vec();
    sorted.sort_unstable();
    if batch_roots(&proof, &sorted) != Some((spent_root_old, spent_root_new)) {
        return Err(HostError::Check(
            "S2 next batch: consistency proof does not verify".to_string(),
        ));
    }
    Ok(NextBatch {
        spent_root_old,
        proof,
        spent_root_new,
    })
}

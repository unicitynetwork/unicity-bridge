//! Region-committing radix accumulator for bridge nullifiers.

use unicity_token::crypto::hash::sha256;

pub type Hash = [u8; 32];
pub const EMPTY_TREE_ROOT: Hash = [0; 32];
const KEY_BITS: u16 = 256;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Region {
    depth: u16,
    prefix: Hash,
}

impl Region {
    fn containing(key: &Hash, depth: u16) -> Self {
        let mut prefix = *key;
        if depth < KEY_BITS {
            let byte = usize::from(depth / 8);
            prefix[byte] &= !(u8::MAX >> (depth % 8));
            prefix[byte + 1..].fill(0);
        }
        Self { depth, prefix }
    }
}

fn bit(key: &Hash, depth: u16) -> usize {
    usize::from((key[usize::from(depth / 8)] >> (7 - depth % 8)) & 1)
}

fn digest(bytes: &[u8]) -> Hash {
    sha256(bytes).data().try_into().expect("SHA-256 digest")
}

fn leaf_hash(key: &Hash) -> Hash {
    let mut bytes = [0; 34];
    bytes[1..33].copy_from_slice(key);
    bytes[33] = 1;
    digest(&bytes)
}

fn junction_hash(region: Region, left: &Hash, right: &Hash) -> Hash {
    let mut bytes = [0; 98];
    bytes[0] = 1;
    bytes[1] = region.depth as u8;
    bytes[2..34].copy_from_slice(&region.prefix);
    bytes[34..66].copy_from_slice(left);
    bytes[66..].copy_from_slice(right);
    digest(&bytes)
}

/// Verify a terminal-leaf proof of absence. The empty proof denotes an empty tree.
pub fn verify_non_member(root: &Hash, key: &Hash, proof: &[u8]) -> bool {
    if proof.is_empty() {
        return *root == EMPTY_TREE_ROOT;
    }
    let Some((path, terminal)) = proof.len().checked_sub(32).map(|mid| proof.split_at(mid)) else {
        return false;
    };
    let terminal: &Hash = terminal.try_into().expect("split off a 32-byte key");
    terminal != key && verify_path(root, key, terminal, path)
}

/// Verify a membership proof. The queried key supplies the terminal leaf.
pub fn verify_member(root: &Hash, key: &Hash, proof: &[u8]) -> bool {
    verify_path(root, key, key, proof)
}

fn verify_path(root: &Hash, key: &Hash, terminal: &Hash, path: &[u8]) -> bool {
    let Some(bitmap) = path.get(..32).and_then(|b| <&Hash>::try_from(b).ok()) else {
        return false;
    };
    let count = bitmap
        .iter()
        .map(|b| b.count_ones() as usize)
        .sum::<usize>();
    if *root == EMPTY_TREE_ROOT || path.len() != 32 * (1 + count) {
        return false;
    }
    let mut siblings = path[32..].rchunks_exact(32);
    let mut hash = leaf_hash(terminal);
    for depth in (0..KEY_BITS).rev().filter(|&d| bit(bitmap, d) == 1) {
        let side = bit(terminal, depth);
        if bit(key, depth) != side {
            return false;
        }
        let sibling: &Hash = siblings.next().unwrap().try_into().unwrap();
        if hash == EMPTY_TREE_ROOT || *sibling == EMPTY_TREE_ROOT {
            return false;
        }
        let region = Region::containing(terminal, depth);
        hash = if side == 0 {
            junction_hash(region, &hash, sibling)
        } else {
            junction_hash(region, sibling, &hash)
        };
    }
    hash == *root
}

#[cfg(not(target_os = "zkvm"))]
mod tree;
#[cfg(not(target_os = "zkvm"))]
pub use tree::NullifierTree;

mod batch;
pub use batch::{batch_roots, max_batch_proof_bytes};

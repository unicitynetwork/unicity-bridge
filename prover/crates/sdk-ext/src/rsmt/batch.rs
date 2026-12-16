use alloc::vec::Vec;

use super::{bit, junction_hash, leaf_hash, Hash, Region, EMPTY_TREE_ROOT, KEY_BITS};

pub(super) const OPAQUE: u8 = 0;
pub(super) const NEW_LEAF: u8 = 1;
pub(super) const JUNCTION: u8 = 2;
pub(super) const OPEN_JUNCTION: u8 = 3;
pub(super) const OPEN_LEAF: u8 = 4;

pub fn max_batch_proof_bytes(batch: usize) -> Option<usize> {
    batch
        .checked_mul(usize::from(KEY_BITS) * 100)?
        .checked_add(98)
}

#[derive(Clone, Copy)]
struct Subtree {
    old: Hash,
    new: Hash,
    region: Option<Region>,
    touched: bool,
}

impl Subtree {
    fn preserved(hash: Hash, region: Option<Region>) -> Self {
        Self {
            old: hash,
            new: hash,
            region,
            touched: false,
        }
    }
}

/// Rebuild the old and new roots from one canonical proof and strictly sorted keys.
pub fn batch_roots(mut proof: &[u8], keys: &[Hash]) -> Option<(Hash, Hash)> {
    if keys.is_empty()
        || keys.windows(2).any(|p| p[0] >= p[1])
        || proof.len() > max_batch_proof_bytes(keys.len())?
    {
        return None;
    }
    let mut keys = keys.iter();
    let stack_limit = usize::from(KEY_BITS) + 1;
    let mut stack = Vec::with_capacity(stack_limit.min(proof.len()));
    while let Some((&opcode, rest)) = proof.split_first() {
        proof = rest;
        let subtree = match opcode {
            OPAQUE => Subtree::preserved(read::<32>(&mut proof)?, None),
            NEW_LEAF => {
                let key = keys.next()?;
                Subtree {
                    old: EMPTY_TREE_ROOT,
                    new: leaf_hash(key),
                    region: Some(Region::containing(key, KEY_BITS)),
                    touched: true,
                }
            }
            JUNCTION => {
                let [depth] = read::<1>(&mut proof)?;
                let right = stack.pop()?;
                let left = stack.pop()?;
                join(u16::from(depth), [left, right])?
            }
            OPEN_JUNCTION => {
                let [depth] = read::<1>(&mut proof)?;
                let prefix = read::<32>(&mut proof)?;
                let left = read::<32>(&mut proof)?;
                let right = read::<32>(&mut proof)?;
                let region = Region::containing(&prefix, u16::from(depth));
                if region.prefix != prefix || left == EMPTY_TREE_ROOT || right == EMPTY_TREE_ROOT {
                    return None;
                }
                Subtree::preserved(junction_hash(region, &left, &right), Some(region))
            }
            OPEN_LEAF => {
                let key = read::<32>(&mut proof)?;
                Subtree::preserved(leaf_hash(&key), Some(Region::containing(&key, KEY_BITS)))
            }
            _ => return None,
        };
        if subtree.new == EMPTY_TREE_ROOT || stack.len() == stack_limit {
            return None;
        }
        stack.push(subtree);
    }
    let [root] = stack.as_slice() else {
        return None;
    };
    (root.touched && keys.next().is_none()).then_some((root.old, root.new))
}

fn join(depth: u16, [left, right]: [Subtree; 2]) -> Option<Subtree> {
    if !left.touched && !right.touched {
        return None;
    }
    let existed = left.old != EMPTY_TREE_ROOT && right.old != EMPTY_TREE_ROOT;
    let mut region = None;
    for (side, child) in [left, right].into_iter().enumerate() {
        // A preserved child is opaque exactly when this edge already existed.
        if !child.touched && child.region.is_none() != existed {
            return None;
        }
        if let Some(advice) = child.region {
            if advice.depth <= depth || bit(&advice.prefix, depth) != side {
                return None;
            }
            let parent = Region::containing(&advice.prefix, depth);
            if region.is_some_and(|previous| parent != previous) {
                return None;
            }
            region = Some(parent);
        }
    }
    let region = region?;
    let old = if existed {
        let hash = junction_hash(region, &left.old, &right.old);
        if hash == EMPTY_TREE_ROOT {
            return None;
        }
        hash
    } else if left.old != EMPTY_TREE_ROOT {
        left.old
    } else {
        right.old
    };
    Some(Subtree {
        old,
        new: junction_hash(region, &left.new, &right.new),
        region: Some(region),
        touched: true,
    })
}

fn read<const N: usize>(proof: &mut &[u8]) -> Option<[u8; N]> {
    let (head, rest) = proof.split_at_checked(N)?;
    *proof = rest;
    head.try_into().ok()
}

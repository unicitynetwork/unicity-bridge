//! Independent radix Merkle reference. Rebuilds the whole tree from sorted keys.

use crate::hash::sha256;
use std::collections::HashSet;

type Hash = [u8; 32];
pub const EMPTY_TREE_ROOT: Hash = [0; 32];

#[derive(Default)]
pub struct Tree(Vec<Hash>);

struct Node {
    root: Hash,
    key: Hash,
    children: Option<(usize, Box<Node>, Box<Node>)>,
}

fn bit(key: &Hash, i: usize) -> bool {
    key[i / 8] & (128 >> (i % 8)) != 0
}

fn padded_prefix(key: &Hash, depth: usize) -> Hash {
    let mut prefix = [0; 32];
    for i in 0..depth {
        if bit(key, i) {
            prefix[i / 8] |= 128 >> (i % 8);
        }
    }
    prefix
}

fn rebuild(keys: &[Hash]) -> Node {
    let key = keys[0];
    if keys.len() == 1 {
        return Node {
            root: sha256(&[&[0][..], &key, &[1]].concat()),
            key,
            children: None,
        };
    }
    let last = keys.last().unwrap();
    let d = (0..256).find(|&i| bit(&key, i) != bit(last, i)).unwrap();
    let split = keys.iter().position(|k| bit(k, d)).unwrap();
    let l = Box::new(rebuild(&keys[..split]));
    let r = Box::new(rebuild(&keys[split..]));
    let prefix = padded_prefix(&key, d);
    let root = sha256(&[&[1, d as u8][..], &prefix, &l.root, &r.root].concat());
    Node { root, key, children: Some((d, l, r)) }
}

/// Diff two independently rebuilt trees for a vector covering all five opcodes.
pub fn continuation_vector(prior: &[Hash], added: &[Hash]) -> (Hash, Hash, Vec<u8>) {
    let mut keys = prior.to_vec();
    keys.sort_unstable();
    let old = rebuild(&keys);
    keys.extend_from_slice(added);
    keys.sort_unstable();
    assert!(keys.windows(2).all(|pair| pair[0] < pair[1]));
    let new = rebuild(&keys);

    let mut old_hashes = HashSet::new();
    let mut old_junctions = HashSet::new();
    index_old(&old, &mut old_hashes, &mut old_junctions);
    let mut proof = Vec::new();
    let mut opcodes = HashSet::new();
    encode(
        &new,
        false,
        &old_hashes,
        &old_junctions,
        &mut |opcode, payload| {
            opcodes.insert(opcode);
            proof.push(opcode);
            proof.extend_from_slice(payload);
        },
    );
    assert_eq!(opcodes, HashSet::from([0, 1, 2, 3, 4]));
    (old.root, new.root, proof)
}

fn index_old(node: &Node, hashes: &mut HashSet<Hash>, junctions: &mut HashSet<(usize, Hash)>) {
    hashes.insert(node.root);
    if let Some((depth, left, right)) = &node.children {
        junctions.insert((*depth, padded_prefix(&node.key, *depth)));
        index_old(left, hashes, junctions);
        index_old(right, hashes, junctions);
    }
}

fn encode(
    node: &Node,
    parent_existed: bool,
    old_hashes: &HashSet<Hash>,
    old_junctions: &HashSet<(usize, Hash)>,
    write: &mut impl FnMut(u8, &[u8]),
) {
    if old_hashes.contains(&node.root) {
        if parent_existed {
            write(0, &node.root);
        } else if let Some((depth, left, right)) = &node.children {
            let prefix = padded_prefix(&node.key, *depth);
            write(
                3,
                &[&[*depth as u8][..], &prefix, &left.root, &right.root].concat(),
            );
        } else {
            write(4, &node.key);
        }
    } else if let Some((depth, left, right)) = &node.children {
        let existed = old_junctions.contains(&(*depth, padded_prefix(&node.key, *depth)));
        encode(left, existed, old_hashes, old_junctions, write);
        encode(right, existed, old_hashes, old_junctions, write);
        write(2, &[*depth as u8]);
    } else {
        write(1, &[]);
    }
}

impl Tree {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn root(&self) -> Hash {
        if self.0.is_empty() { EMPTY_TREE_ROOT } else { rebuild(&self.0).root }
    }

    pub fn insert(&mut self, key: Hash) {
        let index = self.0.binary_search(&key).unwrap_err();
        self.0.insert(index, key);
    }

    pub fn witness(&self, key: &Hash) -> Option<Vec<u8>> {
        if self.0.is_empty() {
            return Some(Vec::new());
        }
        let tree = rebuild(&self.0);
        let mut node = &tree;
        let mut proof = vec![0; 32];
        while let Some((d, left, right)) = &node.children {
            proof[d / 8] |= 128 >> (d % 8);
            let (next, sibling) = if bit(key, *d) { (right, left) } else { (left, right) };
            proof.extend_from_slice(&sibling.root);
            node = next;
        }
        if node.key == *key {
            return None;
        }
        proof.extend_from_slice(&node.key);
        Some(proof)
    }
}

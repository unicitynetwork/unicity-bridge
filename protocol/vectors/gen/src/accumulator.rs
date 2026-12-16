//! Independent radix Merkle reference. Rebuilds the whole tree from sorted keys.

use crate::hash::sha256;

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
    let mut prefix = [0; 32];
    for i in 0..d {
        if bit(&key, i) {
            prefix[i / 8] |= 128 >> (i % 8);
        }
    }
    let root = sha256(&[&[1, d as u8][..], &prefix, &l.root, &r.root].concat());
    Node { root, key, children: Some((d, l, r)) }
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

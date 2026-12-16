use alloc::{sync::Arc, vec, vec::Vec};

use unicity_token::Error;

use super::{bit, junction_hash, leaf_hash, Hash, Region, EMPTY_TREE_ROOT, KEY_BITS};

/// An immutable-node tree. Cloning a snapshot shares all unchanged branches.
#[derive(Debug, Clone, Default)]
pub struct NullifierTree(Option<Arc<Node>>);

#[derive(Debug)]
struct Node {
    hash: Hash,
    region: Region,
    children: Option<[Arc<Node>; 2]>,
}

impl Node {
    fn leaf(key: Hash) -> Arc<Self> {
        Arc::new(Self {
            hash: leaf_hash(&key),
            region: Region::containing(&key, KEY_BITS),
            children: None,
        })
    }

    fn junction(region: Region, [left, right]: [Arc<Self>; 2]) -> Arc<Self> {
        Arc::new(Self {
            hash: junction_hash(region, &left.hash, &right.hash),
            region,
            children: Some([left, right]),
        })
    }

    fn insert(node: &Arc<Self>, key: Hash) -> Result<Arc<Self>, Error> {
        let depth = common_prefix(&node.region.prefix, &key);
        if depth < node.region.depth {
            let mut children = [Arc::clone(node), Arc::clone(node)];
            children[bit(&key, depth)] = Self::leaf(key);
            return Ok(Self::junction(Region::containing(&key, depth), children));
        }
        let mut children = node
            .children
            .clone()
            .ok_or(Error::UnexpectedValue("duplicate accumulator key"))?;
        let side = bit(&key, node.region.depth);
        children[side] = Self::insert(&children[side], key)?;
        Ok(Self::junction(node.region, children))
    }
}

fn common_prefix(left: &Hash, right: &Hash) -> u16 {
    left.iter()
        .zip(right)
        .enumerate()
        .find_map(|(i, (&a, &b))| (a != b).then(|| (i as u16) * 8 + (a ^ b).leading_zeros() as u16))
        .unwrap_or(KEY_BITS)
}

impl NullifierTree {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn root(&self) -> Hash {
        self.0.as_ref().map_or(EMPTY_TREE_ROOT, |node| node.hash)
    }

    pub fn insert(&mut self, key: Hash) -> Result<(), Error> {
        self.0 = Some(match &self.0 {
            None => Node::leaf(key),
            Some(root) => Node::insert(root, key)?,
        });
        Ok(())
    }

    pub fn contains(&self, key: &Hash) -> bool {
        let Some(mut node) = self.0.as_deref() else {
            return false;
        };
        while let Some(children) = &node.children {
            node = &children[bit(key, node.region.depth)];
        }
        node.region.prefix == *key
    }

    pub fn membership_witness(&self, key: &Hash) -> Option<Vec<u8>> {
        let (proof, terminal) = self.terminal_path(key)?;
        (terminal == *key).then_some(proof)
    }

    pub fn non_membership_witness(&self, key: &Hash) -> Option<Vec<u8>> {
        let Some((mut proof, terminal)) = self.terminal_path(key) else {
            return Some(Vec::new());
        };
        if terminal == *key {
            return None;
        }
        proof.extend_from_slice(&terminal);
        Some(proof)
    }

    fn terminal_path(&self, key: &Hash) -> Option<(Vec<u8>, Hash)> {
        let mut node = self.0.as_deref()?;
        let mut proof = vec![0; 32];
        while let Some(children) = &node.children {
            let depth = node.region.depth;
            let side = bit(key, depth);
            proof[usize::from(depth / 8)] |= 1 << (7 - depth % 8);
            proof.extend_from_slice(&children[1 - side].hash);
            node = &children[side];
        }
        Some((proof, node.region.prefix))
    }
}

use super::batch::{JUNCTION, NEW_LEAF, OPAQUE, OPEN_JUNCTION, OPEN_LEAF};

impl NullifierTree {
    /// Stage a batch and produce its canonical postorder consistency proof.
    pub fn prove_batch(&self, keys: &[Hash]) -> Result<(Vec<u8>, Self), Error> {
        let mut keys = keys.to_vec();
        keys.sort_unstable();
        if keys.is_empty() || keys.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(Error::UnexpectedValue(
                "empty or duplicate accumulator batch",
            ));
        }
        let mut proof = Vec::new();
        let node = prove_subtree(self.0.as_ref(), &keys, false, &mut proof)?;
        Ok((proof, Self(Some(node))))
    }

    #[cfg(feature = "rsmt-bench")]
    pub fn from_benchmark_history(keys: Vec<Hash>) -> Result<Self, Error> {
        let mut tree = Self::new();
        for key in keys {
            tree.insert(key)?;
        }
        Ok(tree)
    }
}

fn prove_subtree(
    old: Option<&Arc<Node>>,
    keys: &[Hash],
    parent_existed: bool,
    proof: &mut Vec<u8>,
) -> Result<Arc<Node>, Error> {
    let Some(first) = keys.first() else {
        let node = old.ok_or(Error::UnexpectedValue("empty junction child"))?;
        if parent_existed {
            proof.push(OPAQUE);
            proof.extend_from_slice(&node.hash);
        } else if let Some([left, right]) = &node.children {
            proof.extend_from_slice(&[OPEN_JUNCTION, node.region.depth as u8]);
            proof.extend_from_slice(&node.region.prefix);
            proof.extend_from_slice(&left.hash);
            proof.extend_from_slice(&right.hash);
        } else {
            proof.push(OPEN_LEAF);
            proof.extend_from_slice(&node.region.prefix);
        }
        return Ok(Arc::clone(node));
    };
    let last = keys.last().unwrap();
    let mut depth = common_prefix(first, last);
    if let Some(node) = old {
        depth = depth
            .min(node.region.depth)
            .min(common_prefix(&node.region.prefix, first))
            .min(common_prefix(&node.region.prefix, last));
    }
    if depth == KEY_BITS {
        if old.is_some() {
            return Err(Error::UnexpectedValue("duplicate accumulator key"));
        }
        proof.push(NEW_LEAF);
        return Ok(Node::leaf(*first));
    }
    let mut old_children = [None, None];
    let existed = old.is_some_and(|node| node.region.depth == depth);
    if let Some(node) = old {
        if existed {
            let [left, right] = node.children.as_ref().unwrap();
            old_children = [Some(left), Some(right)];
        } else {
            old_children[bit(&node.region.prefix, depth)] = Some(node);
        }
    }
    let split = keys.partition_point(|key| bit(key, depth) == 0);
    let left = prove_subtree(old_children[0], &keys[..split], existed, proof)?;
    let right = prove_subtree(old_children[1], &keys[split..], existed, proof)?;
    proof.extend_from_slice(&[JUNCTION, depth as u8]);
    Ok(Node::junction(
        Region::containing(first, depth),
        [left, right],
    ))
}

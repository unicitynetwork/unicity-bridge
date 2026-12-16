use bridge_return_sdk_ext::rsmt::{
    verify_member, verify_non_member, Hash, NullifierTree, EMPTY_TREE_ROOT,
};
use unicity_token::crypto::hash::sha256;

fn key(first: u8, last: u8) -> Hash {
    let mut key = [0; 32];
    key[0] = first;
    key[31] = last;
    key
}

/// Rebuild from sorted keys instead of incrementally splitting edges.
fn independent_root(keys: &[Hash]) -> Hash {
    match keys {
        [] => EMPTY_TREE_ROOT,
        [key] => {
            let image = [&[0][..], key, &[1]].concat();
            sha256(&image).data().try_into().unwrap()
        }
        _ => {
            let first = keys.first().unwrap();
            let last = keys.last().unwrap();
            let branch = (0..256)
                .find(|i| (first[i / 8] ^ last[i / 8]) & (0x80 >> (i % 8)) != 0)
                .unwrap();
            let middle = keys.partition_point(|k| k[branch / 8] & (0x80 >> (branch % 8)) == 0);
            let mut prefix = [0; 32];
            for i in 0..branch {
                prefix[i / 8] |= first[i / 8] & (0x80 >> (i % 8));
            }
            let left = independent_root(&keys[..middle]);
            let right = independent_root(&keys[middle..]);
            let image = [&[1, branch as u8][..], &prefix, &left, &right].concat();
            sha256(&image).data().try_into().unwrap()
        }
    }
}

#[test]
fn insertion_in_any_order_matches_independent_roots_and_preserves_snapshots() {
    let mut keys = (0u16..120)
        .map(|i| sha256(&i.to_be_bytes()).data().try_into().unwrap())
        .collect::<Vec<Hash>>();
    keys.extend([key(0x10, 0), key(0x10, 1), key(0x90, 0)]);
    let mut tree = NullifierTree::new();
    let mut sorted = Vec::new();
    for key in keys {
        let before = tree.clone();
        let previous = before.root();
        tree.insert(key).unwrap();
        assert_eq!(before.root(), previous);
        sorted.insert(sorted.binary_search(&key).unwrap_err(), key);
        assert_eq!(tree.root(), independent_root(&sorted));
        assert!(tree.insert(key).is_err());
        assert_eq!(tree.root(), independent_root(&sorted));
        let member = tree.membership_witness(&key).unwrap();
        assert!(verify_member(&tree.root(), &key, &member));
        assert!(tree.non_membership_witness(&key).is_none());
    }
}

#[test]
fn terminal_certificates_allow_divergence_before_root_and_inside_edge() {
    let mut tree = NullifierTree::new();
    assert!(verify_non_member(&tree.root(), &key(0, 0), &[]));
    assert!(!verify_member(&tree.root(), &key(0, 0), &[]));
    for entry in [key(0x10, 0), key(0x10, 1), key(0x20, 0)] {
        tree.insert(entry).unwrap();
    }
    for query in [key(0x90, 0), key(0x11, 0), key(0x10, 2)] {
        let proof = tree.non_membership_witness(&query).unwrap();
        assert!(verify_non_member(&tree.root(), &query, &proof));
        assert!(!verify_non_member(&tree.root(), &key(0x20, 0), &proof));
        assert!(!verify_non_member(
            &tree.root(),
            &query,
            &proof[..proof.len() - 1]
        ));
        let mut extra = proof;
        extra.push(0);
        assert!(!verify_non_member(&tree.root(), &query, &extra));
    }
    let bad_query = key(0x20, 3);
    let path_left = tree.non_membership_witness(&key(0x10, 2)).unwrap();
    assert!(!verify_non_member(&tree.root(), &bad_query, &path_left));
}

#[test]
fn batch_proof_preserves_prior_subtrees_and_matches_independent_union() {
    use bridge_return_sdk_ext::rsmt::batch_roots;
    let mut keys = vec![key(0x10, 0), key(0x10, 1), key(0x10, 7), key(0x20, 0)];
    let mut tree = NullifierTree::new();
    for &key in &keys {
        tree.insert(key).unwrap();
    }
    for mut new in [
        vec![key(0x11, 0), key(0x90, 0), key(0x10, 2)],
        vec![key(0x08, 0), key(0x10, 6), key(0x90, 1)],
    ] {
        let (proof, next) = tree.prove_batch(&new).unwrap();
        new.sort_unstable();
        keys.extend(&new);
        keys.sort_unstable();
        assert_eq!(
            batch_roots(&proof, &new),
            Some((tree.root(), independent_root(&keys)))
        );
        assert_eq!(next.root(), independent_root(&keys));

        let mut duplicate = new.clone();
        duplicate[1] = duplicate[0];
        assert!(tree.prove_batch(&duplicate).is_err());
        assert!(next.prove_batch(&new).is_err());
        assert!(batch_roots(&proof, &duplicate).is_none());
        assert!(batch_roots(&proof, &new[..2]).is_none());
        assert!(batch_roots(&proof[..proof.len() - 1], &new).is_none());
        let mut trailing = proof;
        trailing.push(1);
        assert!(batch_roots(&trailing, &new).is_none());
        tree = next;
    }
}

#[test]
fn batch_proof_checks_openings_and_child_order_on_a_new_edge() {
    use bridge_return_sdk_ext::rsmt::batch_roots;
    let mut tree = NullifierTree::new();
    tree.insert(key(0x40, 0)).unwrap();
    tree.insert(key(0x40, 1)).unwrap();
    let keys = [key(0x80, 0)];
    let (proof, next) = tree.prove_batch(&keys).unwrap();
    assert_eq!(batch_roots(&proof, &keys), Some((tree.root(), next.root())));
    assert_eq!(proof[0], 3);

    let mut opaque = vec![0];
    opaque.extend_from_slice(&tree.root());
    opaque.extend_from_slice(&proof[98..]);
    assert!(batch_roots(&opaque, &keys).is_none());

    let mut bad_padding = proof.clone();
    bad_padding[33] |= 1;
    assert!(batch_roots(&bad_padding, &keys).is_none());

    let mut wrong_order = vec![1];
    wrong_order.extend_from_slice(&proof[..98]);
    wrong_order.extend_from_slice(&proof[99..]);
    assert!(batch_roots(&wrong_order, &keys).is_none());
    let mut bad_depth = proof;
    *bad_depth.last_mut().unwrap() = 255;
    assert!(batch_roots(&bad_depth, &keys).is_none());
}

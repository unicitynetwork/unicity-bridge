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

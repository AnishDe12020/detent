use super::*;

#[test]
fn collision_deletion_wraparound() {
    let mut index = OrderIndex::new(4);

    let ids: Vec<_> = (0u64..)
        .filter(|&id| index.home(id) == index.mask)
        .take(3)
        .collect();

    for (i, &id) in ids.iter().enumerate() {
        index.insert(id, i as SlabIdx);
    }

    assert_eq!(index.remove(&ids[0]), Some(0));
    assert_eq!(index.get(&ids[1]), Some(&1));
    assert_eq!(index.get(&ids[2]), Some(&2));

    assert_eq!(index.remove(&ids[1]), Some(1));
    assert_eq!(index.remove(&ids[2]), Some(2));
    assert_eq!(index.len(), 0);

    index.insert(0, 0);
    index.insert(u64::MAX, 1);

    assert_eq!(index.get(&0), Some(&0));
    assert_eq!(index.get(&u64::MAX), Some(&1));
}

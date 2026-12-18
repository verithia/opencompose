//! Persistent reverse references for descriptions of shared clip edits.
use std::{collections::BTreeSet, ops::Range, sync::Arc};

#[derive(Clone, Debug)]
pub(super) struct Users {
    root: Option<Arc<Node>>,
    row_width: usize,
}

#[derive(Debug)]
struct Node {
    first: usize,
    last: usize,
    count: usize,
    children: Option<(Arc<Self>, Arc<Self>)>,
}

impl Node {
    fn leaf(key: usize) -> Arc<Self> {
        Arc::new(Self {
            first: key,
            last: key,
            count: 1,
            children: None,
        })
    }

    fn branch(left: Arc<Self>, right: Arc<Self>) -> Arc<Self> {
        Arc::new(Self {
            first: left.first,
            last: right.last,
            count: left.count + right.count,
            children: Some((left, right)),
        })
    }

    fn bit(a: usize, b: usize) -> usize {
        1 << (usize::BITS - 1 - (a ^ b).leading_zeros())
    }

    fn build(keys: &[usize]) -> Option<Arc<Self>> {
        let first = *keys.first()?;
        let last = *keys.last()?;
        if keys.len() == 1 {
            return Some(Self::leaf(first));
        }
        let bit = Self::bit(first, last);
        let at = keys.partition_point(|key| key & bit == 0);
        Some(Self::branch(
            Self::build(&keys[..at])?,
            Self::build(&keys[at..])?,
        ))
    }

    fn insert(node: &Arc<Self>, key: usize) -> Arc<Self> {
        if node.first == key {
            return Arc::clone(node);
        }
        let key_bit = Self::bit(node.first, key);
        if let Some((left, right)) = &node.children {
            let node_bit = Self::bit(node.first, node.last);
            if key_bit <= node_bit {
                return if key & node_bit == 0 {
                    Self::branch(Self::insert(left, key), Arc::clone(right))
                } else {
                    Self::branch(Arc::clone(left), Self::insert(right, key))
                };
            }
        }
        let other = Self::leaf(key);
        if key < node.first {
            Self::branch(other, Arc::clone(node))
        } else {
            Self::branch(Arc::clone(node), other)
        }
    }

    fn remove(node: &Arc<Self>, key: usize) -> Option<Arc<Self>> {
        let Some((left, right)) = &node.children else {
            return (node.first != key).then(|| Arc::clone(node));
        };
        if key < right.first {
            Some(Self::remove(left, key).map_or_else(
                || Arc::clone(right),
                |left| Self::branch(left, Arc::clone(right)),
            ))
        } else {
            Some(Self::remove(right, key).map_or_else(
                || Arc::clone(left),
                |right| Self::branch(Arc::clone(left), right),
            ))
        }
    }

    fn query(&self, range: &Range<usize>, limit: usize, hits: &mut Vec<usize>) -> usize {
        if self.last < range.start || self.first >= range.end {
            return 0;
        }
        if hits.len() == limit && range.start <= self.first && self.last < range.end {
            return self.count;
        }
        if let Some((left, right)) = &self.children {
            left.query(range, limit, hits) + right.query(range, limit, hits)
        } else {
            if hits.len() < limit {
                hits.push(self.first - range.start);
            }
            1
        }
    }
}

impl Users {
    pub(super) fn new(row_count: usize, clips: &[Vec<usize>]) -> Option<Self> {
        let row_width = row_count.checked_next_power_of_two()?;
        clips.len().checked_mul(row_width)?;
        let keys = clips
            .iter()
            .enumerate()
            .flat_map(|(clip, users)| users.iter().map(move |row| clip * row_width + row))
            .collect::<Vec<_>>();
        Some(Self {
            root: Node::build(&keys),
            row_width,
        })
    }

    pub(super) fn update(&mut self, row: usize, old: &BTreeSet<usize>, new: &BTreeSet<usize>) {
        for clip in old.difference(new) {
            let key = clip * self.row_width + row;
            self.root = self.root.as_ref().and_then(|root| Node::remove(root, key));
        }
        for clip in new.difference(old) {
            let key = clip * self.row_width + row;
            self.root = Some(
                self.root
                    .as_ref()
                    .map_or_else(|| Node::leaf(key), |root| Node::insert(root, key)),
            );
        }
    }

    pub(super) fn query(&self, clip: usize, limit: usize) -> (Vec<usize>, usize) {
        let mut hits = Vec::new();
        let start = clip * self.row_width;
        let count = self.root.as_ref().map_or(0, |root| {
            root.query(&(start..start + self.row_width), limit, &mut hits)
        });
        (hits, count)
    }
}

#[test]
fn reverse_references_update_only_changed_keys_and_report_in_order() {
    let clip_users = vec![vec![1, 2, 5], vec![], vec![0, 2, 3, 5, 6]];
    let before = Users::new(7, &clip_users).unwrap();
    let mut after = before.clone();
    after.update(2, &BTreeSet::from([0, 2]), &BTreeSet::from([1]));
    after.update(4, &BTreeSet::new(), &BTreeSet::from([0, 2]));
    after.update(0, &BTreeSet::from([2]), &BTreeSet::from([1, 2]));
    assert_eq!(after.query(0, 10), (vec![1, 4, 5], 3));
    assert_eq!(after.query(1, 10), (vec![0, 2], 2));
    assert_eq!(after.query(2, 2), (vec![0, 3], 5));
    assert_eq!(before.query(2, 10), (vec![0, 2, 3, 5, 6], 5));
}

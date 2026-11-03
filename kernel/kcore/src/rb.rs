//! A red-black tree of fixed capacity, after Zephyr's `lib/utils/rb.c`. Zephyr's is intrusive and goes by a
//! comparison function, and this holds its keys and values in an array, by `Ord`, with no allocation and no
//! recursion, so the stack it takes doesn't depend on what's in it. Operations take `O(log n)` steps.

type Link = u16;
const NIL: Link = Link::MAX;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Color {
    Red,
    Black,
}

#[derive(Debug)]
struct Node<K, V> {
    key: K,
    value: V,
    color: Color,
    parent: Link,
    left: Link,
    right: Link,
}

#[derive(Debug)]
enum Slot<K, V> {
    Free(Link),
    Used(Node<K, V>),
}

#[derive(Debug)]
pub struct RbTree<K, V, const N: usize> {
    slots: [Slot<K, V>; N],
    root: Link,
    free: Link,
    /// Slots at this number and above have never been used, so need no free list to begin with.
    fresh: Link,
    len: usize,
}

impl<K: Ord, V, const N: usize> RbTree<K, V, N> {
    pub const fn new() -> Self {
        assert!(N < NIL as usize, "too many nodes for the links");
        Self {
            slots: [const { Slot::Free(NIL) }; N],
            root: NIL,
            free: NIL,
            fresh: 0,
            len: 0,
        }
    }

    pub const fn len(&self) -> usize {
        self.len
    }

    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    fn node(&self, at: Link) -> &Node<K, V> {
        match &self.slots[at as usize] {
            Slot::Used(node) => node,
            Slot::Free(_) => unreachable!("a link to a free node"),
        }
    }

    fn node_mut(&mut self, at: Link) -> &mut Node<K, V> {
        match &mut self.slots[at as usize] {
            Slot::Used(node) => node,
            Slot::Free(_) => unreachable!("a link to a free node"),
        }
    }

    fn color(&self, at: Link) -> Color {
        if at == NIL { Color::Black } else { self.node(at).color }
    }

    fn set_child(&mut self, parent: Link, was: Link, now: Link) {
        if parent == NIL {
            self.root = now;
        } else if self.node(parent).left == was {
            self.node_mut(parent).left = now;
        } else {
            self.node_mut(parent).right = now;
        }
        if now != NIL {
            self.node_mut(now).parent = parent;
        }
    }

    fn rotate_left(&mut self, x: Link) {
        let y = self.node(x).right;
        let beta = self.node(y).left;
        self.node_mut(x).right = beta;
        if beta != NIL {
            self.node_mut(beta).parent = x;
        }
        let parent = self.node(x).parent;
        self.set_child(parent, x, y);
        self.node_mut(y).left = x;
        self.node_mut(x).parent = y;
    }

    fn rotate_right(&mut self, x: Link) {
        let y = self.node(x).left;
        let beta = self.node(y).right;
        self.node_mut(x).left = beta;
        if beta != NIL {
            self.node_mut(beta).parent = x;
        }
        let parent = self.node(x).parent;
        self.set_child(parent, x, y);
        self.node_mut(y).right = x;
        self.node_mut(x).parent = y;
    }

    fn find(&self, key: &K) -> Link {
        let mut at = self.root;
        while at != NIL {
            let node = self.node(at);
            at = match key.cmp(&node.key) {
                core::cmp::Ordering::Less => node.left,
                core::cmp::Ordering::Greater => node.right,
                core::cmp::Ordering::Equal => return at,
            };
        }
        NIL
    }

    fn take_slot(&mut self) -> Option<Link> {
        if self.free != NIL {
            let at = self.free;
            if let Slot::Free(next) = self.slots[at as usize] {
                self.free = next;
            }
            Some(at)
        } else if (self.fresh as usize) < N {
            self.fresh += 1;
            Some(self.fresh - 1)
        } else {
            None
        }
    }

    /// Sets a key's value, returning what it had. When there's no room, the pair comes back.
    pub fn insert(&mut self, key: K, value: V) -> Result<Option<V>, (K, V)> {
        let mut parent = NIL;
        let mut at = self.root;
        let mut went_left = false;
        while at != NIL {
            parent = at;
            let node = self.node(at);
            match key.cmp(&node.key) {
                core::cmp::Ordering::Less => {
                    at = node.left;
                    went_left = true;
                }
                core::cmp::Ordering::Greater => {
                    at = node.right;
                    went_left = false;
                }
                core::cmp::Ordering::Equal => {
                    return Ok(Some(core::mem::replace(&mut self.node_mut(at).value, value)));
                }
            }
        }
        let Some(fresh) = self.take_slot() else {
            return Err((key, value));
        };
        self.slots[fresh as usize] = Slot::Used(Node {
            key,
            value,
            color: Color::Red,
            parent,
            left: NIL,
            right: NIL,
        });
        if parent == NIL {
            self.root = fresh;
        } else if went_left {
            self.node_mut(parent).left = fresh;
        } else {
            self.node_mut(parent).right = fresh;
        }
        self.len += 1;
        self.fix_insert(fresh);
        Ok(None)
    }

    fn fix_insert(&mut self, mut at: Link) {
        while self.color(self.node(at).parent) == Color::Red {
            let parent = self.node(at).parent;
            // A red parent isn't the root, so there's a grandparent.
            let grand = self.node(parent).parent;
            let parent_is_left = self.node(grand).left == parent;
            let uncle = if parent_is_left {
                self.node(grand).right
            } else {
                self.node(grand).left
            };
            if self.color(uncle) == Color::Red {
                self.node_mut(parent).color = Color::Black;
                self.node_mut(uncle).color = Color::Black;
                self.node_mut(grand).color = Color::Red;
                at = grand;
                continue;
            }
            let mut top = parent;
            if parent_is_left {
                if self.node(parent).right == at {
                    self.rotate_left(parent);
                    top = at;
                }
                self.rotate_right(grand);
            } else {
                if self.node(parent).left == at {
                    self.rotate_right(parent);
                    top = at;
                }
                self.rotate_left(grand);
            }
            self.node_mut(top).color = Color::Black;
            self.node_mut(grand).color = Color::Red;
            break;
        }
        let root = self.root;
        self.node_mut(root).color = Color::Black;
    }

    fn lowest_from(&self, mut at: Link) -> Link {
        while self.node(at).left != NIL {
            at = self.node(at).left;
        }
        at
    }

    fn highest_from(&self, mut at: Link) -> Link {
        while self.node(at).right != NIL {
            at = self.node(at).right;
        }
        at
    }

    /// Takes a key out, and returns its value.
    pub fn remove(&mut self, key: &K) -> Option<V> {
        let z = self.find(key);
        if z == NIL {
            return None;
        }
        let z_left = self.node(z).left;
        let z_right = self.node(z).right;
        let mut removed_color = self.node(z).color;
        let x;
        let x_parent;
        if z_left == NIL {
            x = z_right;
            x_parent = self.node(z).parent;
            self.set_child(x_parent, z, x);
        } else if z_right == NIL {
            x = z_left;
            x_parent = self.node(z).parent;
            self.set_child(x_parent, z, x);
        } else {
            let y = self.lowest_from(z_right);
            removed_color = self.node(y).color;
            x = self.node(y).right;
            if self.node(y).parent == z {
                x_parent = y;
            } else {
                x_parent = self.node(y).parent;
                self.set_child(x_parent, y, x);
                self.node_mut(y).right = z_right;
                self.node_mut(z_right).parent = y;
            }
            let z_parent = self.node(z).parent;
            self.set_child(z_parent, z, y);
            self.node_mut(y).left = z_left;
            self.node_mut(z_left).parent = y;
            self.node_mut(y).color = self.node(z).color;
        }
        if removed_color == Color::Black {
            self.fix_remove(x, x_parent);
        }
        self.len -= 1;
        let was = core::mem::replace(&mut self.slots[z as usize], Slot::Free(self.free));
        self.free = z;
        match was {
            Slot::Used(node) => Some(node.value),
            Slot::Free(_) => None,
        }
    }

    fn fix_remove(&mut self, mut x: Link, mut parent: Link) {
        while x != self.root && self.color(x) == Color::Black {
            if self.node(parent).left == x {
                let mut w = self.node(parent).right;
                if self.color(w) == Color::Red {
                    self.node_mut(w).color = Color::Black;
                    self.node_mut(parent).color = Color::Red;
                    self.rotate_left(parent);
                    w = self.node(parent).right;
                }
                if self.color(self.node(w).left) == Color::Black && self.color(self.node(w).right) == Color::Black {
                    self.node_mut(w).color = Color::Red;
                    x = parent;
                    parent = self.node(x).parent;
                } else {
                    if self.color(self.node(w).right) == Color::Black {
                        let near = self.node(w).left;
                        self.node_mut(near).color = Color::Black;
                        self.node_mut(w).color = Color::Red;
                        self.rotate_right(w);
                        w = self.node(parent).right;
                    }
                    self.node_mut(w).color = self.node(parent).color;
                    self.node_mut(parent).color = Color::Black;
                    let far = self.node(w).right;
                    self.node_mut(far).color = Color::Black;
                    self.rotate_left(parent);
                    x = self.root;
                }
            } else {
                let mut w = self.node(parent).left;
                if self.color(w) == Color::Red {
                    self.node_mut(w).color = Color::Black;
                    self.node_mut(parent).color = Color::Red;
                    self.rotate_right(parent);
                    w = self.node(parent).left;
                }
                if self.color(self.node(w).left) == Color::Black && self.color(self.node(w).right) == Color::Black {
                    self.node_mut(w).color = Color::Red;
                    x = parent;
                    parent = self.node(x).parent;
                } else {
                    if self.color(self.node(w).left) == Color::Black {
                        let near = self.node(w).right;
                        self.node_mut(near).color = Color::Black;
                        self.node_mut(w).color = Color::Red;
                        self.rotate_left(w);
                        w = self.node(parent).left;
                    }
                    self.node_mut(w).color = self.node(parent).color;
                    self.node_mut(parent).color = Color::Black;
                    let far = self.node(w).left;
                    self.node_mut(far).color = Color::Black;
                    self.rotate_right(parent);
                    x = self.root;
                }
            }
        }
        if x != NIL {
            self.node_mut(x).color = Color::Black;
        }
    }

    pub fn get(&self, key: &K) -> Option<&V> {
        match self.find(key) {
            NIL => None,
            at => Some(&self.node(at).value),
        }
    }

    pub fn get_mut(&mut self, key: &K) -> Option<&mut V> {
        match self.find(key) {
            NIL => None,
            at => Some(&mut self.node_mut(at).value),
        }
    }

    pub fn contains_key(&self, key: &K) -> bool {
        self.find(key) != NIL
    }

    /// The pair with the lowest key.
    pub fn first(&self) -> Option<(&K, &V)> {
        (self.root != NIL).then(|| {
            let node = self.node(self.lowest_from(self.root));
            (&node.key, &node.value)
        })
    }

    /// The pair with the highest key.
    pub fn last(&self) -> Option<(&K, &V)> {
        (self.root != NIL).then(|| {
            let node = self.node(self.highest_from(self.root));
            (&node.key, &node.value)
        })
    }

    /// The pair with the lowest key that isn't below `key`.
    pub fn at_or_above(&self, key: &K) -> Option<(&K, &V)> {
        let mut best = NIL;
        let mut at = self.root;
        while at != NIL {
            let node = self.node(at);
            if node.key >= *key {
                best = at;
                at = node.left;
            } else {
                at = node.right;
            }
        }
        (best != NIL).then(|| {
            let node = self.node(best);
            (&node.key, &node.value)
        })
    }

    fn next_after(&self, mut at: Link) -> Link {
        if self.node(at).right != NIL {
            return self.lowest_from(self.node(at).right);
        }
        loop {
            let parent = self.node(at).parent;
            if parent == NIL || self.node(parent).left == at {
                return parent;
            }
            at = parent;
        }
    }

    /// Every pair, by key.
    pub fn iter(&self) -> Iter<'_, K, V, N> {
        Iter {
            tree: self,
            at: if self.root == NIL {
                NIL
            } else {
                self.lowest_from(self.root)
            },
        }
    }

    /// Black nodes on each path are equal, no red has a red child, links agree, and keys are in order.
    #[cfg(test)]
    fn check(&self) {
        assert_eq!(self.color(self.root), Color::Black);
        fn walk<K: Ord, V, const N: usize>(tree: &RbTree<K, V, N>, at: Link, parent: Link, count: &mut usize) -> usize {
            if at == NIL {
                return 1;
            }
            *count += 1;
            let node = tree.node(at);
            assert_eq!(node.parent, parent);
            if node.color == Color::Red {
                assert_eq!(tree.color(node.left), Color::Black, "red with a red child");
                assert_eq!(tree.color(node.right), Color::Black, "red with a red child");
            }
            if node.left != NIL {
                assert!(tree.node(node.left).key < node.key);
            }
            if node.right != NIL {
                assert!(tree.node(node.right).key > node.key);
            }
            let left = walk(tree, node.left, at, count);
            let right = walk(tree, node.right, at, count);
            assert_eq!(left, right, "black height differs");
            left + usize::from(node.color == Color::Black)
        }
        let mut count = 0;
        walk(self, self.root, NIL, &mut count);
        assert_eq!(count, self.len);
    }
}

impl<K: Ord, V, const N: usize> Default for RbTree<K, V, N> {
    fn default() -> Self {
        Self::new()
    }
}

/// See `RbTree::iter`.
pub struct Iter<'a, K, V, const N: usize> {
    tree: &'a RbTree<K, V, N>,
    at: Link,
}

impl<'a, K: Ord, V, const N: usize> Iterator for Iter<'a, K, V, N> {
    type Item = (&'a K, &'a V);

    fn next(&mut self) -> Option<Self::Item> {
        if self.at == NIL {
            return None;
        }
        let node = self.tree.node(self.at);
        self.at = self.tree.next_after(self.at);
        Some((&node.key, &node.value))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;
    use std::collections::BTreeMap;
    use std::vec::Vec;

    #[test]
    fn full_gives_it_back_and_a_slot_comes_back_with_a_removal() {
        let mut tree = RbTree::<u8, u8, 2>::new();
        assert_eq!(tree.insert(1, 1), Ok(None));
        assert_eq!(tree.insert(2, 2), Ok(None));
        assert_eq!(tree.insert(3, 3), Err((3, 3)));
        assert_eq!(tree.insert(1, 9), Ok(Some(1)));
        assert_eq!(tree.remove(&7), None);
        assert_eq!(tree.remove(&1), Some(9));
        assert_eq!(tree.insert(3, 3), Ok(None));
        assert_eq!(tree.iter().map(|(k, _)| *k).collect::<Vec<_>>(), [2, 3]);
    }

    #[test]
    fn empty() {
        let mut tree = RbTree::<u8, u8, 2>::new();
        assert_eq!(tree.first(), None);
        assert_eq!(tree.last(), None);
        assert_eq!(tree.iter().next(), None);
        assert_eq!(tree.remove(&1), None);
        assert_eq!(tree.at_or_above(&1), None);
        tree.check();
    }

    #[test]
    fn sorted_input_stays_shallow() {
        let mut tree = RbTree::<u32, (), 1024>::new();
        for key in 0..1024 {
            tree.insert(key, ()).unwrap();
            tree.check();
        }
        fn depth<const N: usize>(tree: &RbTree<u32, (), N>, at: Link) -> usize {
            if at == NIL {
                0
            } else {
                1 + depth(tree, tree.node(at).left).max(depth(tree, tree.node(at).right))
            }
        }
        assert!(depth(&tree, tree.root) <= 2 * 11, "{}", depth(&tree, tree.root));
    }

    #[test]
    fn against_a_model_with_the_rules_checked_each_step() {
        for seed in 0..40 {
            let mut rng = Rng::new(seed);
            let mut tree = RbTree::<u16, u64, 128>::new();
            let mut model = BTreeMap::new();
            let keys = if seed % 2 == 0 { 100 } else { 400 };
            for _ in 0..4000 {
                let key = rng.below(keys) as u16;
                match rng.below(6) {
                    0 | 1 => {
                        let value = rng.next();
                        let full = model.len() == 128 && !model.contains_key(&key);
                        match tree.insert(key, value) {
                            Ok(old) => assert_eq!(old, model.insert(key, value)),
                            Err(_) => assert!(full),
                        }
                    }
                    2 | 3 => assert_eq!(tree.remove(&key), model.remove(&key)),
                    4 => assert_eq!(tree.get(&key), model.get(&key)),
                    _ => assert_eq!(tree.at_or_above(&key), model.range(key..).next()),
                }
                tree.check();
                assert_eq!(tree.len(), model.len());
                assert_eq!(tree.first(), model.iter().next());
                assert_eq!(tree.last(), model.iter().next_back());
            }
            assert!(tree.iter().eq(model.iter()));
        }
    }
}

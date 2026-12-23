//! Puts objects in an order in which each finds what it needs.

use std::collections::{HashMap, HashSet};

/// The order, and which edges had to be left out to break a circle.
pub struct Order {
    pub nodes: Vec<usize>,
    /// Nodes whose edges to nodes for which `deferrable` holds were ignored.
    pub deferred: HashSet<usize>,
}

/// `needs` lists for each node what has to come before it. Among nodes that
/// don't need each other, the given order stays. Where nodes need each other
/// in a circle, the edges for which `deferrable` holds are given up.
pub fn order(needs: &[Vec<usize>], deferrable: impl Fn(usize, usize) -> bool) -> Order {
    let circle = circles(needs);
    let mut deferred = HashSet::new();
    let kept: Vec<Vec<usize>> = needs
        .iter()
        .enumerate()
        .map(|(node, needs)| {
            let mut kept = needs.clone();
            kept.retain(|need| {
                let give_up =
                    node != *need && circle[node] == circle[*need] && deferrable(node, *need);
                if give_up {
                    deferred.insert(node);
                }
                !give_up
            });
            kept
        })
        .collect();
    let mut nodes = Vec::with_capacity(needs.len());
    let mut seen = vec![false; needs.len()];
    for start in 0..needs.len() {
        // A stack instead of recursion: chains of views can be long.
        let mut stack = vec![(start, 0)];
        while let Some((node, next)) = stack.pop() {
            if next == 0 && std::mem::replace(&mut seen[node], true) {
                continue;
            }
            match kept[node].get(next) {
                Some(need) => {
                    stack.push((node, next + 1));
                    stack.push((*need, 0));
                }
                None => nodes.push(node),
            }
        }
    }
    Order { nodes, deferred }
}

/// The number of the circle each node is in. Nodes outside of any have one of
/// their own. This is Tarjan's algorithm.
fn circles(needs: &[Vec<usize>]) -> Vec<usize> {
    let count = needs.len();
    let mut found = vec![usize::MAX; count];
    let mut index = HashMap::with_capacity(count);
    let mut low = vec![0; count];
    let mut path = Vec::new();
    for start in 0..count {
        let mut stack = vec![(start, 0)];
        while let Some((node, next)) = stack.pop() {
            if next == 0 {
                if index.contains_key(&node) {
                    continue;
                }
                low[node] = index.len();
                index.insert(node, index.len());
                path.push(node);
            } else {
                let child = needs[node][next - 1];
                if found[child] == usize::MAX {
                    low[node] = low[node].min(low[child]);
                }
            }
            if let Some(need) = needs[node].get(next) {
                stack.push((node, next + 1));
                if !index.contains_key(need) {
                    stack.push((*need, 0));
                } else if found[*need] == usize::MAX {
                    low[node] = low[node].min(index[need]);
                }
            } else if low[node] == index[&node] {
                while let Some(member) = path.pop() {
                    found[member] = node;
                    if member == node {
                        break;
                    }
                }
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn needs_come_first_and_the_rest_stays() {
        let needs = [vec![2], vec![], vec![3], vec![], vec![1]];
        let order = order(&needs, |_, _| false);
        assert_eq!(order.nodes, [3, 2, 0, 1, 4]);
        assert!(order.deferred.is_empty());
    }

    #[test]
    fn circles_are_broken_where_allowed() {
        // 0 needs 1, 1 needs 2, 2 needs 0. 3 needs 2, outside of the circle.
        let needs = [vec![1], vec![2], vec![0], vec![2]];
        assert_eq!(circles(&needs)[..3], [circles(&needs)[0]; 3]);
        assert_ne!(circles(&needs)[3], circles(&needs)[0]);
        let order = order(&needs, |node, _| node == 0 || node == 3);
        assert_eq!(order.nodes, [0, 2, 1, 3]);
        assert_eq!(order.deferred, HashSet::from([0]));
    }

    #[test]
    fn a_node_may_need_itself_or_a_long_chain() {
        let mut needs: Vec<_> = (0..100_000).map(|ix| vec![ix + 1]).collect();
        needs.push(vec![100_000]);
        let order = order(&needs, |_, _| false);
        assert_eq!(order.nodes[0], 100_000);
        assert_eq!(order.nodes.len(), 100_001);
    }
}

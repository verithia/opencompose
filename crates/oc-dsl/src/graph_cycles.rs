//! Indexed directed-graph cycle and marked-edge strongly connected component traversal.
//!
//! Shared between DSL validation and render-graph preparation so both layers
//! detect cycles completely regardless of edge declaration order.

use std::collections::{HashSet, VecDeque};

/// Nodes that survive peeling every zero-indegree node: each is either on a
/// cycle or downstream of one.
pub fn cyclic_nodes(edges: &[Vec<usize>]) -> Vec<bool> {
    let mut indegree = vec![0_usize; edges.len()];
    for targets in edges {
        for &target in targets {
            if target < indegree.len() {
                indegree[target] += 1;
            }
        }
    }
    let mut ready: Vec<usize> = (0..edges.len())
        .filter(|index| indegree[*index] == 0)
        .collect();
    while let Some(node) = ready.pop() {
        for &next in &edges[node] {
            if next < indegree.len() {
                indegree[next] -= 1;
                if indegree[next] == 0 {
                    ready.push(next);
                }
            }
        }
    }
    indegree.into_iter().map(|degree| degree > 0).collect()
}

/// Find one closed simple cycle (`cycle.first() == cycle.last()`) in `edges`,
/// if any cycle exists.
///
/// Uses a complete iterative three-color DFS with active-stack positions so
/// dead-end sinks listed ahead of cycle edges cannot hide a cycle.
pub fn find_cycle(edges: &[Vec<usize>]) -> Option<Vec<usize>> {
    const UNVISITED: u8 = 0;
    const ACTIVE: u8 = 1;
    const DONE: u8 = 2;

    let n = edges.len();
    let mut color = vec![UNVISITED; n];
    let mut stack_pos = vec![usize::MAX; n];
    let mut path: Vec<usize> = Vec::new();
    let mut frames: Vec<(usize, usize)> = Vec::new();

    for root in 0..n {
        if color[root] != UNVISITED {
            continue;
        }
        color[root] = ACTIVE;
        stack_pos[root] = path.len();
        path.push(root);
        frames.push((root, 0));

        while let Some((node, next_idx)) = frames.last_mut() {
            let u = *node;
            if *next_idx >= edges[u].len() {
                color[u] = DONE;
                stack_pos[u] = usize::MAX;
                path.pop();
                frames.pop();
                continue;
            }
            let v = edges[u][*next_idx];
            *next_idx += 1;
            if v >= n {
                continue;
            }
            match color[v] {
                UNVISITED => {
                    color[v] = ACTIVE;
                    stack_pos[v] = path.len();
                    path.push(v);
                    frames.push((v, 0));
                }
                ACTIVE => {
                    let mut cycle = path[stack_pos[v]..].to_vec();
                    cycle.push(v);
                    return Some(cycle);
                }
                _ => {}
            }
        }
    }
    None
}

/// Find one closed simple cycle starting and ending at `start`, restricted to
/// nodes marked true in `residual`, preserving edge declaration order.
pub fn cycle_containing_node(
    start: usize,
    edges: &[Vec<usize>],
    residual: &[bool],
) -> Option<Vec<usize>> {
    if start >= edges.len() || !residual[start] {
        return None;
    }
    let mut seen = vec![false; edges.len()];
    let mut stack = vec![(start, 0_usize)];
    seen[start] = true;
    while let Some((node, next_idx)) = stack.last_mut() {
        let u = *node;
        if *next_idx >= edges[u].len() {
            stack.pop();
            continue;
        }
        let next = edges[u][*next_idx];
        *next_idx += 1;
        if next == start {
            return Some(stack.into_iter().map(|(i, _)| i).chain([start]).collect());
        }
        if next < edges.len() && residual[next] && !seen[next] {
            seen[next] = true;
            stack.push((next, 0));
        }
    }
    None
}

/// Compute strongly connected component IDs (`0..scc_count`) for all vertices
/// using iterative Tarjan's algorithm in O(V + E).
fn tarjan_scc(edges: &[Vec<usize>]) -> Vec<usize> {
    let n = edges.len();
    let mut index = vec![usize::MAX; n];
    let mut lowlink = vec![0_usize; n];
    let mut on_stack = vec![false; n];
    let mut tarjan_stack: Vec<usize> = Vec::new();
    let mut scc_id = vec![usize::MAX; n];
    let mut next_index = 0_usize;
    let mut next_scc = 0_usize;

    let mut call_stack: Vec<(usize, usize)> = Vec::new();
    for root in 0..n {
        if index[root] != usize::MAX {
            continue;
        }
        index[root] = next_index;
        lowlink[root] = next_index;
        next_index += 1;
        tarjan_stack.push(root);
        on_stack[root] = true;
        call_stack.push((root, 0));

        while let Some((u, edge_idx)) = call_stack.last_mut() {
            let u = *u;
            if *edge_idx < edges[u].len() {
                let v = edges[u][*edge_idx];
                *edge_idx += 1;
                if v >= n {
                    continue;
                }
                if index[v] == usize::MAX {
                    index[v] = next_index;
                    lowlink[v] = next_index;
                    next_index += 1;
                    tarjan_stack.push(v);
                    on_stack[v] = true;
                    call_stack.push((v, 0));
                } else if on_stack[v] {
                    lowlink[u] = lowlink[u].min(index[v]);
                }
            } else {
                if lowlink[u] == index[u] {
                    while let Some(member) = tarjan_stack.pop() {
                        on_stack[member] = false;
                        scc_id[member] = next_scc;
                        if member == u {
                            break;
                        }
                    }
                    next_scc += 1;
                }
                let finished_low = lowlink[u];
                call_stack.pop();
                if let Some((parent, _)) = call_stack.last() {
                    lowlink[*parent] = lowlink[*parent].min(finished_low);
                }
            }
        }
    }
    scc_id
}

/// Find a shortest simple path from `start` to `goal` using only vertices in
/// `target_scc`.
fn shortest_path_in_scc(
    edges: &[Vec<usize>],
    scc_id: &[usize],
    target_scc: usize,
    start: usize,
    goal: usize,
) -> Option<Vec<usize>> {
    let n = edges.len();
    let mut prev = vec![usize::MAX; n];
    let mut visited = vec![false; n];
    let mut queue = VecDeque::new();
    visited[start] = true;
    queue.push_back(start);

    while let Some(u) = queue.pop_front() {
        if u == goal {
            let mut path = vec![goal];
            let mut cursor = goal;
            while cursor != start {
                cursor = prev[cursor];
                path.push(cursor);
            }
            path.reverse();
            return Some(path);
        }
        for &v in &edges[u] {
            if v < n && scc_id[v] == target_scc && !visited[v] {
                visited[v] = true;
                prev[v] = u;
                queue.push_back(v);
            }
        }
    }
    None
}

/// Recover deduplicated closed simple cycles that each traverse at least one
/// edge in `marked_edges`.
///
/// Computes strongly connected components once. A marked edge `(u, v)` belongs
/// to a cycle if and only if `u` and `v` share a component, ensuring a
/// main-only cycle in the same component can never shadow a marked-edge cycle.
pub fn find_cycles_containing_marked_edges(
    edges: &[Vec<usize>],
    marked_edges: &[(usize, usize)],
) -> Vec<Vec<usize>> {
    if edges.is_empty() || marked_edges.is_empty() {
        return Vec::new();
    }
    let scc_id = tarjan_scc(edges);
    let mut reported: HashSet<Vec<usize>> = HashSet::new();
    let mut cycles: Vec<Vec<usize>> = Vec::new();

    for &(from, to) in marked_edges {
        if from >= edges.len() || to >= edges.len() {
            continue;
        }
        if scc_id[from] != scc_id[to] {
            continue;
        }
        let cycle = if from == to {
            vec![from, from]
        } else {
            let Some(return_path) = shortest_path_in_scc(edges, &scc_id, scc_id[from], to, from)
            else {
                continue;
            };
            let mut closed = Vec::with_capacity(return_path.len() + 1);
            closed.push(from);
            closed.extend(return_path);
            closed
        };
        let mut members: Vec<usize> = cycle[..cycle.len() - 1].to_vec();
        members.sort_unstable();
        if reported.insert(members) {
            cycles.push(cycle);
        }
    }
    cycles
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_cycle_handles_sink_listed_before_cycle_edge() {
        // A -> [C, B], B -> [A], C -> [] (sink C listed before B).
        let sink_first = vec![vec![2, 1], vec![0], vec![]];
        assert_eq!(find_cycle(&sink_first), Some(vec![0, 1, 0]));

        // Same graph with B listed before C.
        let cycle_first = vec![vec![1, 2], vec![0], vec![]];
        assert_eq!(find_cycle(&cycle_first), Some(vec![0, 1, 0]));
    }

    #[test]
    fn find_cycle_handles_downstream_sink_declared_first_disconnected_dag_and_self_loop() {
        // Sink is node 0; cycle is 1 <-> 2 with edge 1 -> 0 listed first.
        let sink_node_first = vec![vec![], vec![0, 2], vec![1]];
        assert_eq!(find_cycle(&sink_node_first), Some(vec![1, 2, 1]));

        // Disconnected DAG has no cycle.
        let dag = vec![vec![1], vec![2], vec![], vec![4], vec![]];
        assert_eq!(find_cycle(&dag), None);

        // Self-loop closes on itself.
        let self_loop = vec![vec![1], vec![1]];
        assert_eq!(find_cycle(&self_loop), Some(vec![1, 1]));
    }

    #[test]
    fn marked_edge_cycles_are_not_shadowed_by_unmarked_loops_in_same_scc() {
        // SCC {0, 1, 2} contains unmarked loop 0 <-> 1 AND key loop 0 -> 2 -> 1 -> 0,
        // plus downstream sink 3 listed first from node 0.
        let edges = vec![vec![3, 1, 2], vec![0], vec![1], vec![]];
        let key_edges = vec![(0, 2)];
        let cycles = find_cycles_containing_marked_edges(&edges, &key_edges);
        assert_eq!(cycles, vec![vec![0, 2, 1, 0]]);
    }
}

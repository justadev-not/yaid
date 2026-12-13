//! Startup transactions: pull-in closure, then cycle detection. Ordering
//! edges do not pull in services. No recursion or allocation.
use crate::{
    config::{Config, Relation},
    limits,
};

pub struct Graph {
    pub selected: [bool; limits::SERVICES],
    pub cycle: [bool; limits::SERVICES],
}
impl Graph {
    pub const fn empty() -> Self {
        Self {
            selected: [false; limits::SERVICES],
            cycle: [false; limits::SERVICES],
        }
    }
    // Conservative strict reload: all known edges must be acyclic even
    // when an ordering-only edge is not currently scheduled.
    pub fn all_cycles(config: &Config) -> [bool; limits::SERVICES] {
        cycle_members(config, &[true; limits::SERVICES])
    }
    pub fn has_cycle(config: &Config, selected: [bool; limits::SERVICES]) -> bool {
        cycle_members(config, &selected).iter().any(|&v| v)
    }
    pub fn build(config: &Config, root: usize) -> Self {
        let mut g = Self {
            selected: [false; limits::SERVICES],
            cycle: [false; limits::SERVICES],
        };
        let mut stack = [0usize; limits::SERVICES];
        let mut count = 1;
        stack[0] = root;
        g.selected[root] = true;
        while count != 0 {
            count -= 1;
            let s = &config.services[stack[count]];
            for d in &s.deps[..s.depc] {
                if d.relation == Relation::After {
                    continue;
                }
                if let Some(id) = d.id()
                    && !g.selected[id]
                {
                    g.selected[id] = true;
                    stack[count] = id;
                    count += 1;
                }
            }
        }
        g.cycle = cycle_members(config, &g.selected);
        g
    }
}

/// Iterative Tarjan strongly connected components. The DFS frames track the
/// next edge to visit, and the component stack holds unresolved vertices.
/// No recursion, reverse graph, heap, or repeated searches per vertex.
fn cycle_members(config: &Config, selected: &[bool; limits::SERVICES]) -> [bool; limits::SERVICES] {
    const UNSEEN: usize = usize::MAX;
    #[derive(Clone, Copy)]
    struct Frame {
        node: usize,
        edge: usize,
    }
    let mut frames = [Frame { node: 0, edge: 0 }; limits::SERVICES];
    let mut stack = [0usize; limits::SERVICES];
    let mut index = [UNSEEN; limits::SERVICES];
    let mut low = [0usize; limits::SERVICES];
    let mut in_stack = [false; limits::SERVICES];
    let mut cycle = [false; limits::SERVICES];
    let mut next = 0;
    let mut top = 0;
    for origin in 0..config.count {
        if !selected[origin] || index[origin] != UNSEEN {
            continue;
        }
        index[origin] = next;
        low[origin] = next;
        next += 1;
        stack[top] = origin;
        top += 1;
        in_stack[origin] = true;
        frames[0] = Frame {
            node: origin,
            edge: 0,
        };
        let mut depth = 1;
        while depth != 0 {
            let frame = &mut frames[depth - 1];
            let v = frame.node;
            let def = &config.services[v];
            if frame.edge < def.depc {
                let dep = def.deps[frame.edge].id();
                frame.edge += 1;
                let Some(w) = dep else { continue };
                if !selected[w] {
                    continue;
                }
                if index[w] == UNSEEN {
                    index[w] = next;
                    low[w] = next;
                    next += 1;
                    stack[top] = w;
                    top += 1;
                    in_stack[w] = true;
                    frames[depth] = Frame { node: w, edge: 0 };
                    depth += 1;
                } else if in_stack[w] {
                    low[v] = low[v].min(index[w]);
                    if w == v {
                        cycle[v] = true;
                    }
                }
                continue;
            }
            // Returning from DFS: every unresolved vertex above v is in its
            // component if v is a component root.
            if low[v] == index[v] {
                let end = top;
                loop {
                    top -= 1;
                    let w = stack[top];
                    in_stack[w] = false;
                    if w == v {
                        break;
                    }
                }
                if end - top > 1 {
                    for &w in &stack[top..end] {
                        cycle[w] = true;
                    }
                }
            }
            depth -= 1;
            if depth != 0 {
                let parent = frames[depth - 1].node;
                low[parent] = low[parent].min(low[v]);
            }
        }
    }
    cycle
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::parse_service;
    #[test]
    fn cycles_and_order_only_edges() {
        let mut cfg = Config::new();
        for (name, data) in [
            (
                "default.target",
                "[service]\ntype=target\n[dependencies]\nwants=a.service\nrequires=good.service\nafter=unused.service",
            ),
            (
                "a.service",
                "[service]\ntype=simple\nexec=/a\n[dependencies]\nrequires=b.service",
            ),
            (
                "b.service",
                "[service]\ntype=simple\nexec=/b\n[dependencies]\nafter=a.service",
            ),
            ("good.service", "[service]\ntype=oneshot\nexec=/good"),
            ("unused.service", "[service]\ntype=simple\nexec=/unused"),
        ] {
            assert!(parse_service(&mut cfg, name, data).is_ok());
        }
        // Resolve IDs just as the loader does. Name lookup is pure, so no
        // filesystem or process creation is needed for this test.
        for id in 0..cfg.count {
            for i in 0..cfg.services[id].depc {
                let name = cfg.services[id].deps[i].name;
                let resolved = cfg.find(cfg.text(name));
                cfg.services[id].deps[i].set_id(resolved);
            }
        }
        let g = Graph::build(&cfg, 0);
        assert!(g.selected[0] && g.selected[1] && g.selected[2] && g.selected[3]);
        assert!(!g.selected[4]);
        assert!(g.cycle[1] && g.cycle[2]);
        assert!(!g.cycle[0] && !g.cycle[3]);
    }
}

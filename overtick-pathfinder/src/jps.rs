use crate::coords::WPos;

#[derive(Debug, Clone, Copy)]
pub(crate) struct JumpGoal {
    pub(crate) pos: WPos,
    pub(crate) range: u32,
}

pub(crate) fn heuristic(goals: &[JumpGoal], flee: bool, p: WPos) -> u32 {
    if flee {
        let mut ret = 0;
        for g in goals {
            let dist = p.range_to(g.pos);
            if dist < g.range {
                ret = ret.max(g.range - dist);
            }
        }
        ret
    } else {
        let mut ret = u32::MAX;
        for g in goals {
            let dist = p.range_to(g.pos);
            if dist > g.range {
                ret = ret.min(dist - g.range);
            } else {
                ret = 0;
            }
        }
        ret
    }
}

fn axis_edge_blocked(a: u32, na: u32, b: u32, nb: u32) -> Option<bool> {
    match a % 50 {
        0 => Some((na % 50 == 49 && b != nb) || a == na),
        49 => Some((na.is_multiple_of(50) && b != nb) || a == na),
        _ => None,
    }
}

/// Official `pf.cc` origin-step edge rule: `x` takes precedence on corners (`if / else if`).
pub(crate) fn is_blocked_edge_step(pos: WPos, n: WPos) -> bool {
    axis_edge_blocked(pos.x, n.x, pos.y, n.y)
        .or_else(|| axis_edge_blocked(pos.y, n.y, pos.x, n.x))
        .unwrap_or(false)
}

/// `at(out, side)` is the neighbor `out` steps across the border and `side` steps along it.
fn exit_neighbors(d: i32, exit_dir: i32, at: impl Fn(i32, i32) -> WPos) -> ([WPos; 3], usize) {
    if d == exit_dir {
        ([at(d, 0), WPos::NULL, WPos::NULL], 1)
    } else if d == -exit_dir {
        ([at(d, -1), at(d, 0), at(d, 1)], 3)
    } else {
        ([WPos::NULL; 3], 0)
    }
}

/// Official `pf.cc` border-tile expansion: only moves through or away from the exit are legal.
/// `None` for interior tiles; a border tile with 0 legal neighbors falls through to interior JPS.
pub(crate) fn border_neighbors(pos: WPos, dx: i32, dy: i32) -> Option<([WPos; 3], usize)> {
    let across_x = |out, side| pos.add(out, side);
    let across_y = |out, side| pos.add(side, out);
    match pos.x % 50 {
        0 => Some(exit_neighbors(dx, -1, across_x)),
        49 => Some(exit_neighbors(dx, 1, across_x)),
        _ => match pos.y % 50 {
            0 => Some(exit_neighbors(dy, -1, across_y)),
            49 => Some(exit_neighbors(dy, 1, across_y)),
            _ => None,
        },
    }
}

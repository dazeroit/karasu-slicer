//! A plan's columns settled on the model's shaft grid (TD-172).
//!
//! Joining a held node's column is tried once a support, at the nearest held node: a farther
//! column would take a long slanted branch, and the search down a column is costly. A support
//! found off the grid is not looked at again in the plan's later settlings.
//!
//! The plan grows its trees on every core at once, each trunk routed to the nearest node it
//! reaches clear of the model, whoever else stands there. Afterwards, in the plan's order (so
//! the result does not depend on the cores), each standard support standing on the plate takes
//! its node; on a node an earlier column already holds, it joins that column as a branch where
//! a junction within 45° of vertical clear of the model is found, and otherwise moves to the
//! nearest node still free that its column reaches. One with no such node stays where it is,
//! off the grid, and is counted. The branches hanging from a support it moved, or made a branch,
//! join that support's new path where a junction is found again, and otherwise stand on their
//! own, to be settled in turn. The final check then builds every support as a slice builds
//! them: what this moved is checked there like the rest.
use super::super::{
    branches::{junction_on, Junction},
    islands::{alone, Growing, Outcome},
    route::{route_on_grid, OnGrid, Routed},
};
use karasu_core::supports::{AxisSpec, BaseSpec, ShaftGrid, SupportKind};
use std::{
    collections::BTreeMap,
    sync::atomic::{AtomicBool, Ordering},
};

/// The node of `grid` that `routed`'s column stands on: where its shaft ends, for a standard
/// support standing on the plate; `None` off the grid or for any other. A foot on the plate
/// and a knee give it at once; a shaft straight down from its tip's join is built alone within
/// `growing`'s volume to tell where the build puts that join.
fn node_of(routed: &Routed, growing: &Growing<'_>, grid: &ShaftGrid) -> Option<[i64; 2]> {
    let support = &routed.support;
    if support.kind != SupportKind::Standard {
        return None;
    }
    let foot = match (support.base, support.bends.last()) {
        (BaseSpec::Platform(xy), _) => xy,
        (BaseSpec::Vertical, Some(knee)) => [knee[0], knee[1]],
        (BaseSpec::Vertical, None) => {
            let scene = alone(&[(routed, None)], growing.volume)?;
            let foot = *scene.shaft_path(1)?.last()?;
            [foot[0], foot[1]]
        }
        _ => return None,
    };
    grid.on_node(foot)
}

/// The supports `plan`'s support `k` stands on, down to one standing on its own, with `k`
/// last, as [`alone`] builds them: each with the place of the one it joins in this list and
/// the junction's height.
fn chain(plan: &Outcome, k: usize) -> Vec<(&Routed, Option<(usize, f64)>)> {
    let mut places = vec![k];
    let mut at = k;
    while let Some((trunk, _)) = plan.supports[at].joins {
        if places.contains(&trunk) || places.len() > plan.supports.len() {
            break;
        }
        places.push(trunk);
        at = trunk;
    }
    places.reverse();
    places
        .iter()
        .enumerate()
        .map(|(i, &p)| {
            let joins = plan.supports[p]
                .joins
                .filter(|_| i > 0)
                .map(|(_, z)| (i - 1, z));
            (&plan.supports[p].routed, joins)
        })
        .collect()
}

/// Where a branch from `tip` (outward mean `normal`, as its anchor holds it) of `parameters`
/// joins the path of `plan`'s support `k` as built with what it stands on, within `growing`'s
/// volume, its tip along the normal as the plan's tips go: the junction, in world mm; `None`
/// without one within 45° of vertical clear of the model. The slanted part is checked again
/// from the join the build makes, along `normal` itself.
fn junction(
    plan: &Outcome,
    k: usize,
    (tip, normal): ([f64; 3], [f64; 3]),
    parameters: &karasu_core::supports::SupportParameters,
    growing: &Growing<'_>,
) -> Option<[f64; 3]> {
    let supports = chain(plan, k);
    let parent = supports.len() as u64;
    let scene = alone(&supports, growing.volume)?;
    junction_in(&scene, parent, plan, k, (tip, normal), parameters, growing)
}

/// [`junction`] on `scene`, where `plan`'s support `k` is built as support `parent`.
fn junction_in(
    scene: &karasu_core::supports::SupportScene,
    parent: u64,
    plan: &Outcome,
    k: usize,
    (tip, normal): ([f64; 3], [f64; 3]),
    parameters: &karasu_core::supports::SupportParameters,
    growing: &Growing<'_>,
) -> Option<[f64; 3]> {
    let at = junction_on(&Junction {
        scene,
        parent,
        trunk_mm: plan.supports[k].routed.support.parameters.shaft_diameter_mm,
        tip,
        normal,
        parameters,
        kind: SupportKind::Standard,
        document: growing.document,
        surface: Some(growing.surface),
        keep_normal: true,
        limits: None,
    })?;
    let length = (normal[0] * normal[0] + normal[1] * normal[1] + normal[2] * normal[2]).sqrt();
    if length <= 0.0 {
        return None;
    }
    let join: [f64; 3] =
        std::array::from_fn(|c| tip[c] + normal[c] / length * parameters.tip_length_mm);
    let across = (join[0] - at[0]).hypot(join[1] - at[1]);
    let rise = join[2] - at[2];
    (rise > 0.0 && across <= rise * SLANT).then_some(at)
}

/// The steepest a branch's slanted part goes, as the tangent of its angle from vertical: 45°
/// less a margin for rounding, as the junctions are looked for.
const SLANT: f64 = 0.98;

/// The branches hanging from `plan`'s support `k`, whose path changed: each joins the new path
/// where a junction is found, and otherwise stands on its own, straight down from its tip's join,
/// for the plan to settle after. A branch stands after its trunk in the plan.
fn reattach(plan: &mut Outcome, k: usize, growing: &Growing<'_>) {
    for j in k + 1..plan.supports.len() {
        if plan.supports[j].joins.map(|(t, _)| t) != Some(k) {
            continue;
        }
        let Some(&(tip, normal)) = plan.supports[j].routed.anchors.first() else {
            continue;
        };
        let parameters = plan.supports[j].routed.support.parameters.clone();
        let at = junction(plan, k, (tip, normal), &parameters, growing);
        let branch = &mut plan.supports[j];
        if let Some(at) = at {
            branch.joins = Some((k, at[2]));
        } else {
            branch.joins = None;
            plan.branches = plan.branches.saturating_sub(1);
        }
    }
}

/// What settling a plan's columns did: how many standard supports standing on the plate stand
/// off the grid, and whether a support changed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Settled {
    pub off: usize,
    pub changed: bool,
}

/// Settle `plan`'s columns on `grid` (see the module), its supports routed as `growing` routes
/// them.
pub(super) fn settle(
    plan: &mut Outcome,
    growing: &Growing<'_>,
    grid: &ShaftGrid,
    off_before: &mut std::collections::BTreeSet<[u64; 3]>,
    stop: &AtomicBool,
) -> Settled {
    let mut taken: BTreeMap<[i64; 2], usize> = BTreeMap::new();
    // The columns holding a node, built alone once: they do not change after.
    let mut built: BTreeMap<usize, Option<karasu_core::supports::SupportScene>> = BTreeMap::new();
    let mut settled = Settled::default();
    for k in 0..plan.supports.len() {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let planned = &plan.supports[k];
        let support = &planned.routed.support;
        if planned.joins.is_some()
            || support.kind != SupportKind::Standard
            || !matches!(support.base, BaseSpec::Vertical | BaseSpec::Platform(_))
        {
            continue;
        }
        let Some(&(tip, normal)) = planned.routed.anchors.first() else {
            continue;
        };
        // On a node of its own: it keeps it.
        let node = node_of(&planned.routed, growing, grid);
        if let Some(node) = node.filter(|n| !taken.contains_key(n)) {
            taken.insert(node, k);
            continue;
        }
        // Off the grid in an earlier settling: still off.
        let key = tip.map(f64::to_bits);
        if node.is_none() && off_before.contains(&key) {
            settled.off += 1;
            continue;
        }
        // On a node held, or on none (a branch set free, a column off the grid): the nearest
        // node in reach, as placing by hand takes it; the first held one's column joined as a
        // branch.
        let parameters = support.parameters.clone();
        let mut tried = false;
        let plan_now: &Outcome = plan;
        let on = route_on_grid(
            growing.surface,
            &parameters,
            (AxisSpec::Normal, true),
            growing.document,
            (tip, normal),
            grid,
            &|n| taken.get(&n).map(|&h| h as u64),
            &mut |holder| {
                if std::mem::replace(&mut tried, true) {
                    return None;
                }
                let holder = usize::try_from(holder).ok()?;
                let scene = built.entry(holder).or_insert_with(|| {
                    alone(&[(&plan_now.supports[holder].routed, None)], growing.volume)
                });
                let scene = scene.as_ref()?;
                junction_in(
                    scene,
                    1,
                    plan_now,
                    holder,
                    (tip, normal),
                    &parameters,
                    growing,
                )
            },
        );
        match on {
            OnGrid::Column(routed, _) => {
                let mut routed = *routed;
                routed.support.origin = growing.origin;
                if let Some(node) = node_of(&routed, growing, grid) {
                    taken.insert(node, k);
                }
                plan.supports[k].routed = routed;
            }
            OnGrid::Branch { parent, junction } => {
                let Ok(holder) = usize::try_from(parent) else {
                    continue;
                };
                let planned = &mut plan.supports[k];
                planned.routed.support.bends.clear();
                planned.routed.support.base = BaseSpec::Vertical;
                planned.routed.support.tip_axis = AxisSpec::Normal;
                planned.routed.anchors.truncate(1);
                planned.joins = Some((holder, junction[2]));
                plan.branches += 1;
            }
            OnGrid::Off => {
                settled.off += 1;
                off_before.insert(key);
                continue;
            }
        }
        settled.changed = true;
        reattach(plan, k, growing);
    }
    settled
}

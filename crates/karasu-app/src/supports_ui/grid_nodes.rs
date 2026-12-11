//! Supports' shafts on a grid (TD-172), placed by hand: the model's shaft grid, the columns
//! already standing on its nodes, and its nodes shown under the selected model while supports
//! are placed on it.
//!
//! **The grid** is the model's ([`karasu_project::support_plan::route::model_shaft_grid`]): on
//! the plate under the centre of its bounding box, its rows along its own X axis as placed, the
//! panel's pitch along its X and its Y. It moves, and turns about the vertical, with the model.
//!
//! **The nodes shown** are small squares on the plate, or the raft's top, under the model's
//! footprint and a little beyond: a mesh made once for the model's placement and the pitch, and
//! uploaded once ([`Nodes`]); the viewport draws it on the GPU each frame.
use super::SupportsUi;
use crate::workspace::Workspace;
use karasu_core::{
    geometry::{ObjectTransform, Point3},
    mesh::TriangleMesh,
    supports::{BaseSpec, ShaftGrid, SupportKind},
};
use karasu_project::support_plan::route::model_shaft_grid;
use std::collections::BTreeMap;

/// A node's mark: a square this wide, in mm, flat on the plate.
const MARK_MM: f64 = 0.4;
/// How far past the model's footprint the nodes are shown, in mm.
const AROUND_MM: f64 = 3.0;
/// How far above the plate, or the raft's top, the marks lie, in mm: over the plate's surface.
const ABOVE_MM: f64 = 0.02;
/// The most nodes shown: a fine pitch under a large model shows none rather than a slow mesh.
const MOST: usize = 40_000;

/// What the nodes shown are made for: the model, its placement, the pitch and the floor.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct NodesKey {
    object: usize,
    placement: ObjectTransform,
    pitch: [f64; 2],
    floor: f64,
}

/// The nodes shown under a model: their marks' mesh, relative to `origin`, and what for.
pub(super) struct Nodes {
    pub(super) key: NodesKey,
    pub(super) mesh: Option<TriangleMesh>,
    pub(super) origin: [f64; 3],
}

/// The marks of `grid`'s nodes inside `[min, max]` in plan, at height `z`: a square facing up at
/// each, in world mm, and the origin the viewport uploads them relative to (the middle of
/// `[min, max]`); `None` without a node there, or past [`MOST`] of them.
fn marks(
    grid: &ShaftGrid,
    min: [f64; 2],
    max: [f64; 2],
    z: f64,
) -> Option<(TriangleMesh, [f64; 3])> {
    let corners = [
        grid.nearest(min),
        grid.nearest(max),
        grid.nearest([min[0], max[1]]),
        grid.nearest([max[0], min[1]]),
    ];
    let low = [0, 1].map(|k| corners.iter().map(|c| c[k]).min().unwrap_or(0) - 1);
    let high = [0, 1].map(|k| corners.iter().map(|c| c[k]).max().unwrap_or(0) + 1);
    let span = |k: usize| usize::try_from(high[k] - low[k] + 1).unwrap_or(usize::MAX);
    if span(0).saturating_mul(span(1)) > MOST * 4 {
        return None;
    }
    let mut nodes = Vec::new();
    for j in low[1]..=high[1] {
        for i in low[0]..=high[0] {
            let [x, y] = grid.node([i, j]);
            if (min[0]..=max[0]).contains(&x) && (min[1]..=max[1]).contains(&y) {
                nodes.push([x, y]);
            }
        }
    }
    if nodes.is_empty() || nodes.len() > MOST {
        return None;
    }
    let origin = [
        f64::midpoint(min[0], max[0]),
        f64::midpoint(min[1], max[1]),
        z,
    ];
    let half = MARK_MM / 2.0;
    let mut points = Vec::with_capacity(nodes.len() * 4);
    let mut triangles = Vec::with_capacity(nodes.len() * 2);
    for [x, y] in nodes {
        let base = u32::try_from(points.len()).ok()?;
        for [dx, dy] in [[-half, -half], [half, -half], [half, half], [-half, half]] {
            points.push(Point3::new(x + dx, y + dy, z));
        }
        triangles.push([base, base + 1, base + 2]);
        triangles.push([base, base + 2, base + 3]);
    }
    let mesh = TriangleMesh::try_new(points, triangles).ok()?;
    Some((mesh, origin))
}

impl SupportsUi {
    /// Object `index`'s shaft grid at the panel's pitch (TD-172), as the model stands.
    pub(super) fn shaft_grid_of(&self, workspace: &Workspace, index: usize) -> Option<ShaftGrid> {
        let object = workspace.plate().objects.get(index)?;
        let centre = workspace.meshes().get(&object.model)?.origin;
        let to_world = workspace.model_to_world(index)?;
        model_shaft_grid(centre, &to_world, self.shaft_pitch_mm)
    }

    /// The columns of object `index`'s supports as built that stand on `grid`'s nodes, by the
    /// node: a standard support standing on the plate whose shaft ends there. The first by the
    /// document's order holds a node.
    pub(super) fn grid_columns(
        &self,
        workspace: &Workspace,
        index: usize,
        grid: &ShaftGrid,
    ) -> BTreeMap<[i64; 2], u64> {
        let mut columns = BTreeMap::new();
        let (Some(document), Some(scene)) = (workspace.supports(index), self.scene(index)) else {
            return columns;
        };
        for s in &document.supports {
            if s.kind != SupportKind::Standard
                || !matches!(s.base, BaseSpec::Platform(_) | BaseSpec::Vertical)
            {
                continue;
            }
            let foot = scene.shaft_path(s.id).and_then(<[[f64; 3]]>::last);
            if let Some(k) = foot.and_then(|f| grid.on_node([f[0], f[1]])) {
                columns.entry(k).or_insert(s.id);
            }
        }
        columns
    }

    /// Keep the selected model's nodes ready while supports are placed on its grid, and drop
    /// them otherwise: made again when the model moves, the pitch or the floor changes.
    pub(super) fn poll_nodes(&mut self, workspace: &Workspace, selected: Option<usize>) {
        let wanted = selected.filter(|_| self.placing && self.shaft_grid && !self.mini);
        let key = wanted.and_then(|object| {
            Some(NodesKey {
                object,
                placement: workspace.placement_of(object)?.transform,
                pitch: self.shaft_pitch_mm,
                floor: workspace
                    .supports(object)
                    .and_then(|d| d.raft)
                    .map_or(0.0, |r| r.thickness_mm),
            })
        });
        let Some(key) = key else {
            self.nodes = None;
            return;
        };
        if self.nodes.as_ref().is_some_and(|n| n.key == key) {
            return;
        }
        let made = workspace.placement_of(key.object).and_then(|placed| {
            let grid = self.shaft_grid_of(workspace, key.object)?;
            let (lo, hi) = (placed.min.coordinates(), placed.max.coordinates());
            marks(
                &grid,
                [lo[0] - AROUND_MM, lo[1] - AROUND_MM],
                [hi[0] + AROUND_MM, hi[1] + AROUND_MM],
                key.floor + ABOVE_MM,
            )
        });
        let (mesh, origin) = match made {
            Some((mesh, origin)) => (Some(mesh), origin),
            None => (None, [0.0; 3]),
        };
        self.nodes = Some(Nodes { key, mesh, origin });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_nodes_under_a_footprint_are_marked_once_each() {
        let grid = ShaftGrid::new([0.0, 0.0], [1.0, 0.0], [3.0, 4.0]).unwrap();
        // From -1 to 7 along X and -1 to 9 along Y: nodes at X 0, 3, 6 and Y 0, 4, 8.
        let (mesh, origin) = marks(&grid, [-1.0, -1.0], [7.0, 9.0], 0.02).unwrap();
        assert_eq!(mesh.triangles().len(), 9 * 2);
        assert_eq!(origin, [3.0, 4.0, 0.02]);
        // In world mm, as the viewport takes them (it subtracts the origin itself): every mark
        // flat at the height asked, around its node.
        assert!(mesh.vertices().iter().all(|p| (p.z - 0.02).abs() < 1e-12));
        let (lo, hi) = mesh.vertices().iter().fold(
            ([f64::INFINITY; 2], [f64::NEG_INFINITY; 2]),
            |(lo, hi), p| {
                (
                    [lo[0].min(p.x), lo[1].min(p.y)],
                    [hi[0].max(p.x), hi[1].max(p.y)],
                )
            },
        );
        assert!(
            (lo[0] + 0.2).abs() < 1e-12 && (hi[0] - 6.2).abs() < 1e-12,
            "{lo:?} {hi:?}"
        );
        assert!(
            (lo[1] + 0.2).abs() < 1e-12 && (hi[1] - 8.2).abs() < 1e-12,
            "{lo:?} {hi:?}"
        );
        // No node inside: none.
        assert!(marks(&grid, [0.5, 0.5], [1.5, 1.5], 0.0).is_none());
    }

    #[test]
    fn supports_placed_with_the_grid_on_stand_on_its_nodes_or_join_a_taken_one() {
        use crate::supports_ui::tests::{built, lifted_cube, ray};
        use std::time::Duration;
        // The cube lifted 15 mm, room for columns under it.
        let (mut workspace, mut preparation, directory) = lifted_cube();
        workspace.edit(|plate| plate.objects[0].pose.lift_mm = Some(15.0));
        crate::hollowing_ui::tests::prepared_within(
            &workspace,
            &mut preparation,
            Duration::from_secs(60),
        );
        let mut ui = SupportsUi::new();
        ui.shaft_grid = true;
        ui.shaft_pitch_mm = [3.0, 3.0];
        ui.toggle_placing();
        built(&mut ui, &workspace, &preparation);
        let grid = ui.shaft_grid_of(&workspace, 0).unwrap();
        let placed = workspace.placement_of(0).unwrap();
        let [cx, cy] =
            [0, 1].map(|k| f64::midpoint(placed.min.coordinates()[k], placed.max.coordinates()[k]));
        // The grid's node under the cube's centre, and its nodes shown while placing.
        assert_eq!(grid.on_node([cx, cy]), Some([0, 0]));
        assert!(ui.nodes.as_ref().is_some_and(|n| n.mesh.is_some()));
        // A tip beside that node: its shaft stands on it, the tip leaning to its knee.
        let under = ray(cx + 1.1, cy + 0.7, true);
        let hit = workspace.hit(&under);
        assert!(ui.click(&mut workspace, &under, hit, 0));
        let first = workspace.supports(0).unwrap().supports[0].clone();
        let to_world = workspace.model_to_world(0).unwrap();
        let knee = to_world.point(first.bends[0]);
        assert_eq!(grid.on_node([knee[0], knee[1]]), Some([0, 0]), "{knee:?}");
        assert_eq!(first.base, BaseSpec::Vertical);
        built(&mut ui, &workspace, &preparation);
        let scene = ui.scene(0).unwrap();
        assert!(!scene.has_errors(), "{:?}", scene.findings());
        // A second tip whose nearest node is the same: it joins that column as a branch.
        let under = ray(cx + 1.3, cy + 0.5, true);
        let hit = workspace.hit(&under);
        assert!(ui.click(&mut workspace, &under, hit, 0));
        let second = workspace.supports(0).unwrap().supports[1].clone();
        assert!(
            matches!(second.base, BaseSpec::Support { parent, .. } if parent == first.id),
            "{:?}",
            second.base
        );
        built(&mut ui, &workspace, &preparation);
        let scene = ui.scene(0).unwrap();
        assert!(!scene.has_errors(), "{:?}", scene.findings());
        // With the grid off, the same place goes straight down, as before.
        ui.shaft_grid = false;
        let under = ray(cx + 4.4, cy + 4.6, true);
        let hit = workspace.hit(&under);
        assert!(ui.click(&mut workspace, &under, hit, 0));
        let third = workspace.supports(0).unwrap().supports[2].clone();
        assert!(third.bends.is_empty() && third.base == BaseSpec::Vertical);
        let _ = std::fs::remove_dir_all(directory);
    }
}

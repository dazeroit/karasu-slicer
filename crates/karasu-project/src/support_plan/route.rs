//! Supports routed clear of the model (owner, 2026-10-29): where a shaft straight down would go
//! through more of the model below its tip, a support goes aside (its shaft in the nearest clear
//! column, the tip leaning to a knee) or, failing that, stands on the model below (see
//! `karasu_core::supports::find_route`). Supports placed by hand and the planners route their
//! supports alike.
//!
//! The route is found against a model's surface (its hollowed shell, or the placed model) and a
//! grid of its triangles, [`RouteSurface`]: built once per preparation and placement, then
//! routes are found at once.
use crate::pipeline::{placed_mesh, Preparation};
use crate::placement::Affine;
use karasu_core::{
    cancellation::Cancellation,
    geometry::ObjectTransform,
    mesh::TriangleMesh,
    supports::{
        column_at, column_start, find_mini_foot, find_route, AxisSpec, BaseSpec, ManualSupport,
        MiniQuery, Route, RouteQuery, ShaftGrid, SupportKind, SupportParameters, SurfaceGrid,
        COLUMN_REACH_MM,
    },
};
use std::sync::Arc;

/// The surface routes are found against.
pub enum SurfaceMesh {
    /// The placed model, solid.
    Placed(TriangleMesh),
    /// The hollowed shell of object `index` in a preparation.
    Hollow(Arc<Preparation>, usize),
}

impl SurfaceMesh {
    /// Where the hollowed shell's cavity triangles start, for a hollowed model.
    fn interior_from(&self) -> Option<usize> {
        match self {
            Self::Placed(_) => None,
            Self::Hollow(preparation, index) => Some(
                preparation
                    .objects
                    .get(*index)?
                    .as_ref()
                    .ok()?
                    .hollowed()?
                    .exterior_faces(),
            ),
        }
    }

    /// The surface: the placed model, or the hollowed shell when the preparation holds one.
    #[must_use]
    pub fn mesh(&self) -> Option<&TriangleMesh> {
        match self {
            Self::Placed(mesh) => Some(mesh),
            Self::Hollow(preparation, index) => Some(
                preparation
                    .objects
                    .get(*index)?
                    .as_ref()
                    .ok()?
                    .hollowed()?
                    .mesh(),
            ),
        }
    }
}

/// A model's surface and its grid, shared with the threads that find routes on it.
pub struct RouteSurface {
    mesh: SurfaceMesh,
    grid: SurfaceGrid,
}

impl RouteSurface {
    /// The surface `mesh` with `grid`, the grid built from that surface's mesh.
    #[must_use]
    pub fn new(mesh: SurfaceMesh, grid: SurfaceGrid) -> Self {
        Self { mesh, grid }
    }

    /// Object `index`'s surface for routes, gridded: the hollowed shell `preparation` holds for
    /// it, or else `source` (the model as imported) placed by `placement`. The Supports tool
    /// grids the selected model so, and the command line's automatic supports (TD-157) too.
    /// `Ok(None)` when the grid is not built: cancelled, or a surface it refuses.
    ///
    /// # Errors
    /// A placement that cannot carry the source's vertices (see [`placed_mesh`]).
    pub fn build(
        source: &TriangleMesh,
        placement: &ObjectTransform,
        preparation: Arc<Preparation>,
        index: usize,
        cancel: &mut Cancellation<'_>,
    ) -> Result<Option<Self>, String> {
        let hollow = preparation
            .objects
            .get(index)
            .and_then(|o| o.as_ref().ok())
            .is_some_and(|o| o.hollowed().is_some());
        let mesh = if hollow {
            SurfaceMesh::Hollow(preparation, index)
        } else {
            SurfaceMesh::Placed(placed_mesh(source, placement)?)
        };
        let grid = mesh.mesh().and_then(|m| SurfaceGrid::build(m, cancel).ok());
        Ok(grid.map(|grid| Self::new(mesh, grid)))
    }

    /// The surface: the hollowed shell, or the placed model, in world millimetres.
    #[must_use]
    pub fn mesh(&self) -> Option<&TriangleMesh> {
        self.mesh.mesh().filter(|m| self.grid.fits(m))
    }

    /// Its grid.
    #[must_use]
    pub fn grid(&self) -> &SurfaceGrid {
        &self.grid
    }

    /// The surface's outward normal at `point` as a support's build measures it (TD-124): the
    /// mean within `radius` of the triangles facing the `facet` normal's way; `facet` itself
    /// without the surface. Planned supports are built alone against a triangle facing this
    /// way, so they take the shape the whole surface gives them.
    #[must_use]
    pub fn normal_at(&self, point: [f64; 3], facet: [f64; 3], radius: f64) -> [f64; 3] {
        self.mesh()
            .map_or(facet, |m| self.grid.surface_normal(m, point, facet, radius))
    }

    /// Whether triangle `t` of the surface is one of a hollowed shell's cavity triangles.
    #[must_use]
    pub fn is_cavity(&self, t: u32) -> bool {
        self.mesh
            .interior_from()
            .is_some_and(|first| t as usize >= first)
    }
}

/// A support in world coordinates, with the surfaces it stands on: its tip's, and its foot's
/// when it stands on the model (point and outward normal), for its preview.
pub struct Routed {
    /// The support, in world coordinates.
    pub support: ManualSupport,
    /// The surfaces it stands on: its tip's, then its foot's on the model, each a point and
    /// the surface's outward normal there.
    pub anchors: Vec<([f64; 3], [f64; 3])>,
}

/// The support of `parameters` with its tip at `tip` (outward `normal`) on `surface`, in world
/// coordinates, routed clear of the model (see [`find_route`]): straight down, aside with a
/// knee, or standing on the model below; with the way found. `document` gives the clearance,
/// the floor and the axis limit, its defaults without one.
#[must_use]
pub fn route_support(
    surface: &RouteSurface,
    parameters: &SupportParameters,
    axis: AxisSpec,
    document: Option<&karasu_core::supports::SupportDocument>,
    tip: [f64; 3],
    normal: [f64; 3],
) -> (Routed, Route) {
    routed_with(surface, parameters, (axis, false), document, tip, normal)
}

/// The support of `parameters` with its tip at `tip` (outward `normal`) on `surface`, routed as
/// the Islands and Automatic tools route it (TD-164): its tip along the surface's normal, never
/// tilted, bending at the tip's join to go aside ([`Route::Bent`]), with the way found;
/// [`Route::Crowded`] where the model beside the contact leaves the tip along the normal no
/// room, [`Route::None`] where it finds no way down. `document` as for [`route_support`].
#[must_use]
pub fn route_planned(
    surface: &RouteSurface,
    parameters: &SupportParameters,
    document: Option<&karasu_core::supports::SupportDocument>,
    tip: [f64; 3],
    normal: [f64; 3],
) -> (Routed, Route) {
    routed_with(
        surface,
        parameters,
        (AxisSpec::Normal, true),
        document,
        tip,
        normal,
    )
}

/// [`route_support`] with the tip's axis, and whether the tip is kept along the normal.
fn routed_with(
    surface: &RouteSurface,
    parameters: &SupportParameters,
    (axis, keep_normal): (AxisSpec, bool),
    document: Option<&karasu_core::supports::SupportDocument>,
    tip: [f64; 3],
    normal: [f64; 3],
) -> (Routed, Route) {
    let (routed, query) = start(
        surface,
        parameters,
        (axis, keep_normal),
        document,
        tip,
        normal,
    );
    let (Some(mesh), Some(query)) = (surface.mesh(), query) else {
        return (routed, Route::None);
    };
    let route = find_route(mesh, &surface.grid, &query);
    (taking(routed, route, surface, parameters), route)
}

/// The support of `parameters` with its tip at `tip` (outward `normal`) on `surface`, straight
/// down before it is routed, and the route's query: `None` without the surface's mesh. As
/// [`routed_with`] takes them.
fn start(
    surface: &RouteSurface,
    parameters: &SupportParameters,
    (axis, keep_normal): (AxisSpec, bool),
    document: Option<&karasu_core::supports::SupportDocument>,
    tip: [f64; 3],
    normal: [f64; 3],
) -> (Routed, Option<RouteQuery>) {
    let routed = Routed {
        support: ManualSupport {
            id: 1,
            tip_mm: tip,
            tip_axis: axis,
            bends: Vec::new(),
            base: BaseSpec::Vertical,
            parameters: parameters.clone(),
            accept_collision: false,
            origin: karasu_core::supports::SupportOrigin::Placed,
            kind: karasu_core::supports::SupportKind::Standard,
        },
        anchors: vec![(
            tip,
            surface.normal_at(tip, normal, parameters.footprint_radius_mm()),
        )],
    };
    if surface.mesh().is_none() {
        return (routed, None);
    }
    let query = RouteQuery {
        tip_mm: tip,
        normal,
        tip: karasu_core::supports::TipCone::of(
            parameters,
            document.map_or(karasu_core::supports::DEFAULT_ANCHOR_TOLERANCE_MM, |d| {
                d.anchor_tolerance_mm
            }),
        ),
        radius_mm: widest(parameters) + document.map_or(0.3, |d| d.clearance_mm),
        floor_mm: document
            .and_then(|d| d.raft)
            .map_or(0.0, |r| r.thickness_mm),
        foot_length_mm: parameters.foot_length_mm,
        foot_radius_mm: parameters.foot_contact_diameter_mm / 2.0,
        max_axis_deviation_deg: document.map_or(60.0, |d| d.max_axis_deviation_deg),
        towards_shaft: axis == AxisSpec::Straight,
        keep_normal,
        contact_clearance_mm: contact_clearance(document),
    };
    (routed, Some(query))
}

/// `routed`, straight down from its tip, taking `route` (see [`find_route`]).
fn taking(
    mut routed: Routed,
    route: Route,
    surface: &RouteSurface,
    parameters: &SupportParameters,
) -> Routed {
    match route {
        Route::Straight | Route::Crowded | Route::None => {}
        Route::Tilted(axis) => routed.support.tip_axis = AxisSpec::Direction(axis),
        Route::Aside(knee) => {
            routed.support.bends = vec![knee];
            routed.support.tip_axis = AxisSpec::Straight;
        }
        // The tip stays along the normal; the shaft bends at its join.
        Route::Bent(knee) => routed.support.bends = vec![knee],
        Route::OnModel {
            point_mm,
            normal,
            axis,
        } => {
            // Towards its shaft, as the route checked it (TD-132).
            routed.support.base = BaseSpec::Model {
                point_mm,
                axis: AxisSpec::Direction(axis),
            };
            let radius = parameters.foot_contact_diameter_mm / 2.0;
            routed
                .anchors
                .push((point_mm, surface.normal_at(point_mm, normal, radius)));
        }
    }
    routed
}

/// How a model's shafts stand on a grid it is given (TD-172): on the plate under `centre` (the
/// centre of the model's bounding box, in its own frame) as `to_world` places it, its rows
/// along the model's own X axis as placed, seen from above (its Y axis turned a quarter when X
/// stands within about 6° of vertical), `pitch_mm` apart along its X and its Y. It moves, and
/// turns about the vertical, with the model and the supports in its frame. `None` for a pitch
/// out of [`karasu_core::supports::SHAFT_PITCH_MM`] or a placement without a direction.
#[must_use]
pub fn model_shaft_grid(
    centre: [f64; 3],
    to_world: &Affine,
    pitch_mm: [f64; 2],
) -> Option<ShaftGrid> {
    let [ox, oy, _] = to_world.point(centre);
    let x = to_world.vector([1.0, 0.0, 0.0]);
    let length = (x[0] * x[0] + x[1] * x[1] + x[2] * x[2]).sqrt();
    let axis = if x[0].hypot(x[1]) >= 0.1 * length {
        [x[0], x[1]]
    } else {
        // The model's X stands upright: its Y gives the rows, turned to play the X.
        let y = to_world.vector([0.0, 1.0, 0.0]);
        [y[1], -y[0]]
    };
    ShaftGrid::new([ox, oy], axis, pitch_mm)
}

/// What a support placed on a shaft grid becomes (TD-172).
pub enum OnGrid {
    /// A column of its own on a free node: the support routed there, and the way.
    Column(Box<Routed>, Route),
    /// It joins the column standing on the nearest node it reaches: that column's support, and
    /// where on its shaft, in world mm.
    Branch {
        /// The support whose column it joins.
        parent: u64,
        /// The junction, in world mm.
        junction: [f64; 3],
    },
    /// No node in reach: it takes the ways [`find_route`] gives, off the grid.
    Off,
}

/// Where the support of `parameters` with its tip at `tip` (outward `normal`) on `surface`
/// stands on `shafts` (TD-172): the nodes within reach of where its column starts looking
/// ([`column_start`]), nearest first. At a node `columns` says a support's column already
/// stands on, the support joins that column as a branch where `join` finds a junction on it
/// (`None`: the next node is tried); at a free node, a column of its own where it reaches it
/// clear of the model ([`column_at`]). The tip's axis and whether it is kept along the normal,
/// and `document`, as for [`route_support`].
#[must_use]
#[allow(clippy::too_many_arguments)] // A placement's whole context.
pub fn route_on_grid(
    surface: &RouteSurface,
    parameters: &SupportParameters,
    tip_axis: (AxisSpec, bool),
    document: Option<&karasu_core::supports::SupportDocument>,
    (tip, normal): ([f64; 3], [f64; 3]),
    shafts: &ShaftGrid,
    columns: &dyn Fn([i64; 2]) -> Option<u64>,
    join: &mut dyn FnMut(u64) -> Option<[f64; 3]>,
) -> OnGrid {
    let (routed, query) = start(surface, parameters, tip_axis, document, tip, normal);
    let (Some(mesh), Some(query)) = (surface.mesh(), query) else {
        return OnGrid::Off;
    };
    let from = column_start(mesh, &surface.grid, &query);
    for (k, node) in shafts.nodes_within(from, COLUMN_REACH_MM) {
        if let Some(parent) = columns(k) {
            if let Some(junction) = join(parent) {
                return OnGrid::Branch { parent, junction };
            }
            continue;
        }
        if let Some(route) = column_at(mesh, &surface.grid, &query, node) {
            return OnGrid::Column(Box::new(taking(routed, route, surface, parameters)), route);
        }
    }
    OnGrid::Off
}

/// The clearance a contact keeps from the walls beside it in `document` (TD-164): its clearance
/// when it applies it, as a new document does; `None` in a document written before.
#[must_use]
pub fn contact_clearance(document: Option<&karasu_core::supports::SupportDocument>) -> Option<f64> {
    document.map_or(Some(DEFAULT_CLEARANCE_MM), |d| {
        d.contact_clearance.then_some(d.clearance_mm)
    })
}

/// How long and how high a mini support the tools place may be (TD-167), in mm: its rod at most
/// `max_length_mm` long between its balls' centres (or its ball and its junction), rising at
/// least `min_height_mm` from the lower to the higher; whether its foot's ball must rest on the
/// model (TD-169); and whether it keeps off the model (TD-170).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MiniLimits {
    /// The longest its rod may be.
    pub max_length_mm: f64,
    /// The least height its rod may rise.
    pub min_height_mm: f64,
    /// Its foot's ball rests on the model (TD-169): the tools always ask it; only the reason a
    /// refusal is given looks without it.
    pub foot_rests: bool,
    /// It keeps off the model (TD-170): its rod enters it nowhere past its balls and keeps
    /// [`karasu_core::supports::MINI_ROD_GAP_MM`] from it, and its balls reach it no deeper than
    /// their penetration. The tools always ask it; only the reason a refusal is given looks
    /// without it.
    pub keep_off: bool,
}

/// The clearance of a new document, in mm (the core's default).
const DEFAULT_CLEARANCE_MM: f64 = 0.3;

/// The mini support of `parameters` with its tip at `tip` (outward `normal`) on `surface`, in
/// world coordinates, standing on the model (see [`find_mini_foot`]): straight below its tip,
/// or, when `clear` (the Islands and Automatic tools, TD-126), where its rod keeps off the model,
/// within `limits` when given (the tools, TD-167), its foot's ball resting on the model and the
/// support kept off the model when they ask it (TD-169, TD-170). `None` when it finds nowhere to
/// stand.
/// `document` gives the floor, the plate without one.
#[must_use]
pub fn mini_routed(
    surface: &RouteSurface,
    parameters: &SupportParameters,
    document: Option<&karasu_core::supports::SupportDocument>,
    (tip, normal): ([f64; 3], [f64; 3]),
    (clear, limits): (bool, Option<MiniLimits>),
) -> Option<Routed> {
    let mesh = surface.mesh()?;
    let query = MiniQuery {
        tip_mm: tip,
        normal,
        diameter_mm: parameters.mini_diameter_mm,
        penetration_mm: parameters.mini_penetration_mm,
        floor_mm: document
            .and_then(|d| d.raft)
            .map_or(0.0, |r| r.thickness_mm),
        clear,
        max_length_mm: limits.map(|l| l.max_length_mm),
        min_height_mm: limits.map(|l| l.min_height_mm),
        foot_rests: limits.is_some_and(|l| l.foot_rests),
        keep_off: limits.is_some_and(|l| l.keep_off),
    };
    let (point_mm, foot_normal) = find_mini_foot(mesh, &surface.grid, &query)?;
    Some(Routed {
        support: ManualSupport {
            id: 1,
            tip_mm: tip,
            tip_axis: AxisSpec::Normal,
            bends: Vec::new(),
            base: BaseSpec::Model {
                point_mm,
                axis: AxisSpec::Normal,
            },
            parameters: parameters.clone(),
            accept_collision: false,
            origin: karasu_core::supports::SupportOrigin::Placed,
            kind: SupportKind::Mini,
        },
        anchors: {
            let radius = parameters.mini_diameter_mm / 2.0;
            vec![
                (tip, surface.normal_at(tip, normal, radius)),
                (point_mm, surface.normal_at(point_mm, foot_normal, radius)),
            ]
        },
    })
}

/// `axis`, a tip's or a foot's in world coordinates, in the model frame `to_model` maps to: a
/// direction turns with the model (a tilted tip, TD-124); the others are the model's own.
#[must_use]
pub fn axis_to_model(axis: AxisSpec, to_model: &crate::placement::Affine) -> AxisSpec {
    match axis {
        AxisSpec::Direction(d) => AxisSpec::Direction(to_model.vector(d)),
        other => other,
    }
}

/// The widest radius of a support's parts along its path, in mm.
#[must_use]
pub fn widest(p: &SupportParameters) -> f64 {
    p.shaft_diameter_mm
        .max(p.tip_body_diameter_mm)
        .max(p.shaft_bottom_diameter_mm.unwrap_or(0.0))
        / 2.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tilted_tip_turns_with_the_model_and_the_others_are_its_own() {
        // A model turned a quarter about Z: world +X is its -Y.
        let to_model = crate::placement::Affine {
            linear: [[0.0, 1.0, 0.0], [-1.0, 0.0, 0.0], [0.0, 0.0, 1.0]],
            translation: [3.0, 4.0, 0.0],
        };
        assert_eq!(
            axis_to_model(AxisSpec::Direction([1.0, 0.0, -1.0]), &to_model),
            AxisSpec::Direction([0.0, -1.0, -1.0])
        );
        for own in [AxisSpec::Normal, AxisSpec::Straight] {
            assert_eq!(axis_to_model(own, &to_model), own);
        }
    }

    /// The surface for routes of a closed box from its lowest corner `min` to `max`.
    fn slab(min: [f64; 3], max: [f64; 3]) -> RouteSurface {
        let points = (0..8)
            .map(|i| {
                karasu_core::geometry::Point3::new(
                    if i & 1 == 0 { min[0] } else { max[0] },
                    if i & 2 == 0 { min[1] } else { max[1] },
                    if i & 4 == 0 { min[2] } else { max[2] },
                )
            })
            .collect();
        let triangles = [
            [0, 2, 3, 1],
            [4, 5, 7, 6],
            [0, 1, 5, 4],
            [2, 6, 7, 3],
            [0, 4, 6, 2],
            [1, 3, 7, 5],
        ]
        .into_iter()
        .flat_map(|q: [u32; 4]| [[q[0], q[1], q[2]], [q[0], q[2], q[3]]])
        .collect();
        let mesh = TriangleMesh::try_new(points, triangles).unwrap();
        let grid = SurfaceGrid::build(&mesh, &mut Cancellation::never()).unwrap();
        RouteSurface::new(SurfaceMesh::Placed(mesh), grid)
    }

    #[test]
    fn a_model_s_shaft_grid_follows_it_on_the_plate() {
        // TD-172. Placed 5 mm along X: the grid's node under its centre, rows along X.
        let moved = Affine {
            linear: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
            translation: [5.0, 0.0, 0.0],
        };
        let grid = model_shaft_grid([1.0, 2.0, 3.0], &moved, [3.0, 4.0]).unwrap();
        assert_eq!(grid.node([0, 0]), [6.0, 2.0]);
        assert_eq!(grid.node([1, 1]), [9.0, 6.0]);
        // Turned a quarter about Z: its rows along the plate's Y, the node still under its
        // centre.
        let turned = Affine {
            linear: [[0.0, -1.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, 1.0]],
            translation: [0.0; 3],
        };
        let grid = model_shaft_grid([1.0, 2.0, 3.0], &turned, [3.0, 4.0]).unwrap();
        assert_eq!(grid.node([0, 0]), [-2.0, 1.0]);
        assert_eq!(grid.node([1, 0]), [-2.0, 4.0]);
        // Its X turned upright (a quarter about Y): its Y gives the rows.
        let upright = Affine {
            linear: [[0.0, 0.0, 1.0], [0.0, 1.0, 0.0], [-1.0, 0.0, 0.0]],
            translation: [0.0; 3],
        };
        let grid = model_shaft_grid([0.0; 3], &upright, [3.0, 3.0]).unwrap();
        assert_eq!(grid.node([1, 0]), [3.0, 0.0]);
        // A pitch out of range: no grid.
        assert!(model_shaft_grid([0.0; 3], &moved, [0.0, 3.0]).is_none());
    }

    #[test]
    fn a_support_on_a_grid_takes_a_free_node_or_joins_the_column_on_a_taken_one() {
        // TD-172. A slab's underside at Z 10 over an empty plate; nodes 3 mm apart from the
        // origin.
        let surface = slab([0.0, 0.0, 10.0], [30.0, 20.0, 12.0]);
        let parameters = karasu_core::supports::Preset::Medium.parameters();
        let shafts = ShaftGrid::new([0.0, 0.0], [1.0, 0.0], [3.0, 3.0]).unwrap();
        let tip = ([19.0, 10.0, 10.0], [0.0, 0.0, -1.0]);
        let place = |columns: &dyn Fn([i64; 2]) -> Option<u64>,
                     join: &mut dyn FnMut(u64) -> Option<[f64; 3]>| {
            route_on_grid(
                &surface,
                &parameters,
                (AxisSpec::Straight, false),
                None,
                tip,
                &shafts,
                columns,
                join,
            )
        };
        // Free: a column of its own on the nearest node, (18, 9).
        let OnGrid::Column(routed, Route::Aside(knee)) = place(&|_| None, &mut |_| None) else {
            panic!("no column");
        };
        assert_eq!([knee[0], knee[1]], [18.0, 9.0]);
        assert_eq!(routed.support.bends, vec![knee]);
        assert_eq!(routed.support.base, BaseSpec::Vertical);
        // That node taken by support 7: it joins that column.
        let taken = |k: [i64; 2]| (k == [6, 3]).then_some(7);
        let OnGrid::Branch { parent, junction } = place(&taken, &mut |parent| {
            (parent == 7).then_some([18.0, 9.0, 6.0])
        }) else {
            panic!("no branch");
        };
        assert_eq!((parent, junction), (7, [18.0, 9.0, 6.0]));
        // Joining it found no junction: the next node, free, takes a column.
        let OnGrid::Column(_, Route::Aside(knee)) = place(&taken, &mut |_| None) else {
            panic!("no column beside");
        };
        assert_ne!([knee[0], knee[1]], [18.0, 9.0]);
        // A tip too low for any node's knee: off the grid.
        let low = ([19.0, 10.0, 3.0], [0.0, 0.0, -1.0]);
        let off = route_on_grid(
            &surface,
            &parameters,
            (AxisSpec::Straight, false),
            None,
            low,
            &shafts,
            &|_| None,
            &mut |_| None,
        );
        assert!(matches!(off, OnGrid::Off));
    }
}

//! Every support of a model planned at once (M6.4i, owner mockup "Automatic supports tool",
//! 2026-10-30).
//!
//! **What needs support** is the per-layer analysis's (TD-107): its islands, and with "Islands
//! and overhangs" its overhangs too, found on the model sliced alone.
//!
//! **Islands** are supported as Support the islands supports them ([`super::islands`]): each
//! takes a support of its own where it starts. An island a support placed by hand already holds
//! is left to it, and counted apart (TD-171).
//!
//! **Overhangs.** Each region's footprint is probed on a grid half its tip spacing apart, a
//! vertical line up from under the region to its first surface. A point is a candidate where
//! that surface faces down less steeply than the critical angle. A point a drain hole cuts away
//! is none: the surface probed there is removed, with nothing to hold (TD-131). Each candidate
//! wants a tip within its reach: the tip spacing under a level surface, growing in proportion to
//! the slope up to the spacing at the critical angle.
//!
//! **Edges and corners** (owner, 2026-11-06, TD-136): where the underside ends, its outline
//! takes candidates of its own [`EDGE_INSET_MM`] in from the edge, and from both edges at a
//! corner; beside a leading edge, which the underside rises away from, the face beside it takes
//! side tips ([`edges`]); a leading edge's own tips stand the contact's radius from it, as close
//! as supports placed by hand. Candidates are taken corners first, then edges, then the inside,
//! each lowest first, and a candidate becomes a tip when no tip (the islands', those placed by
//! hand, and those taken before) lies within its reach. Side tips go between the tips taken
//! (half their reach from them) and their reach apart, and one that finds no support is
//! reported as a place left unsupported.
//!
//! **Density** (owner, 2026-11-04, TD-127): the reach is scaled by `sqrt(100 / density)`, so
//! the density is the tips per area as a percentage of the spacing's. With **Closer under wide
//! undersides** on, a region whose underside spans more than the area set (an island's, or an
//! overhang's, over its layers: what the supports hold) takes its tips closer, by
//! `sqrt(from / area)` and no closer than the share set: a wide surface pulls on the film and
//! sags more, a small one keeps the spacing.
//!
//! **Where** (owner, 2026-10-30): on a hollowed model the plan covers everywhere, only the
//! outside or only the cavity; islands and candidates elsewhere are left out, and Generate
//! replaces only the automatic supports of the place it covers (see [`Place::holds`]).
//!
//! **Growing** is shared with the Islands tool ([`super::islands`]): tips close
//! together share trunks, each routed down as placing routes it, then trunks merge into trees.
//!
//! **The closing check.** A tip whose support finds no way down leaves its candidates without
//! one. Each pass tries the next candidates that are still uncovered, lowest first, never a point
//! tried before, up to the passes asked for or until a pass adds nothing. Whatever is still
//! uncovered is reported as places left unsupported, each with why. The check is geometric:
//! slicing again with the supports would not tell it, since the per-layer analysis judges a
//! layer's self-support (a 0.05 mm reach at 45°), which the gap between any two tips exceeds.
//!
//! **The final check.** The supports are built as a slice builds them, against the model, with
//! the kept ones. A planned support built with an error (its tip piercing a thin part, a part
//! too close to the model, a path the build refuses) goes; what hung from it is grown again on
//! supports of its own and checked in the next round. Its place is reported as left, with why.
//!
//! **Braces**, when asked for, are the Braces tool's automatic ones over the kept supports and
//! the planned ones together.
//!
//! The plan is deterministic for equal inputs: candidates and passes follow a fixed order, and
//! growing is (see [`super::islands`]).
use super::{
    islands::{
        self, add_planned,
        check::{self, check_built, distance, held, Kept},
        grow, hold_every_start,
        minis::{self, Minis},
        order, Growing, Island, IslandSupports, Nudge, Outcome, Skip, Starts, Tip, PROBE_MM,
    },
    route::RouteSurface,
    values::{NextSupport, SupportPreset, Weight},
};
use crate::placement::Affine;
use edges::Rank;
use karasu_core::{
    analysis::unsupported::RegionKind,
    geometry::acos_degrees,
    mesh::TriangleMesh,
    supports::{Brace, BuildVolume, DrainCylinder, ShaftGrid, SupportDocument, SupportOrigin},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeSet, HashMap},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

/// The tip spacing under a level surface the panel accepts, in mm.
pub const SPACING_MM: std::ops::RangeInclusive<f64> = 0.5..=20.0;
/// The lifts the panel accepts, in mm (TD-128).
pub const LIFT_MM: std::ops::RangeInclusive<f64> = 0.0..=50.0;
/// The densities the panel accepts, in percent of the tips the spacing gives (TD-127).
pub const DENSITY_PCT: std::ops::RangeInclusive<f64> = 50.0..=200.0;
/// The mini supports' densities the panel accepts, in percent of the tips the spacing gives
/// (TD-167).
pub const MINI_DENSITY_PCT: std::ops::RangeInclusive<f64> = 25.0..=100.0;
/// The underside areas from which tips stand closer that the panel accepts, in mm².
pub const WIDE_FROM_MM2: std::ops::RangeInclusive<f64> = 1.0..=1000.0;
/// The closest share of the spacing under a wide underside the panel accepts, in percent.
pub const WIDE_CLOSEST_PCT: std::ops::RangeInclusive<f64> = 20.0..=100.0;
/// The closing check's passes the panel accepts.
pub const PASSES: std::ops::RangeInclusive<f64> = 0.0..=10.0;
/// The clearances the panel accepts, in mm: a document's.
pub const CLEARANCE_MM: std::ops::RangeInclusive<f64> = 0.0..=5.0;
/// The finest grid an overhang is probed on, in mm.
const FINEST_PROBE_MM: f64 = 0.25;
/// How far in from an underside's edge its edge and corner tips stand, in mm (TD-136): the test
/// tiles held flat on tips 0.4 mm in, and curled or fell with their outer tips 1.25 mm in.
pub const EDGE_INSET_MM: f64 = 0.4;
/// A side tip is held when a planned tip stands this close to it, in mm.
const SIDE_HELD_MM: f64 = 0.01;

/// What the Automatic tool covers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Cover {
    /// Islands and overhangs: everything the analysis finds.
    #[default]
    All,
    /// Only the islands, as Support the islands supports them.
    IslandsOnly,
}

/// Where on a hollowed model the Automatic tool plans (owner, 2026-10-30).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Place {
    /// Outside and inside the cavity.
    #[default]
    Everywhere,
    /// Only outside: the cavity is left as it is.
    Outside,
    /// Only inside the cavity, from its ceiling to its floor: the outside is left as it is.
    Cavity,
}

impl Place {
    /// Whether a place in the cavity (`cavity`) or outside it is covered.
    #[must_use]
    pub const fn holds(self, cavity: bool) -> bool {
        match self {
            Self::Everywhere => true,
            Self::Outside => !cavity,
            Self::Cavity => cavity,
        }
    }
}

/// `place`, or as the settings before it held it: "inside" on or off.
fn place_or_inside<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Place, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Saved {
        Place(Place),
        Inside(bool),
    }
    Ok(match Saved::deserialize(d)? {
        Saved::Place(place) => place,
        Saved::Inside(true) => Place::Everywhere,
        Saved::Inside(false) => Place::Outside,
    })
}

/// How the Automatic tool plans: tool values, from Settings › Supports each time the tool
/// opens (owner's mockup values; feet on the model on, owner 2026-10-30).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
#[allow(clippy::struct_excessive_bools)] // The panel's switches, each its own value.
pub struct AutoSupports {
    /// What is covered.
    pub cover: Cover,
    /// Where on a hollowed model; everywhere on one that is not. Settings that knew only
    /// "inside" read as everywhere (on) or outside (off).
    #[serde(alias = "inside", deserialize_with = "place_or_inside")]
    pub place: Place,
    /// Islands smaller than this get no support, in mm².
    pub skip_under_mm2: f64,
    /// How high the model's lowest point stands above the plate when the plan is made, in mm
    /// (owner, 2026-11-04, TD-128): Generate lifts the model there first.
    pub lift_mm: f64,
    /// The preset: a weight, or the user's preset at this place (the window's, never kept).
    pub weight: Weight,
    /// The user's preset chosen, by its place in the list.
    #[serde(skip)]
    pub mine: Option<usize>,
    /// Tips stand this far apart under a level surface, in mm.
    pub spacing_mm: f64,
    /// ... and this far apart where the surface is as steep as the critical angle, in mm.
    pub steep_spacing_mm: f64,
    /// The tips per area, in percent of what the spacings give (TD-127).
    pub density_pct: f64,
    /// Tips stand closer under undersides wider than `wide_from_mm2` (TD-127).
    pub wide: bool,
    /// The underside area from which tips stand closer, in mm².
    pub wide_from_mm2: f64,
    /// The closest they stand there, in percent of the spacing.
    pub wide_closest_pct: f64,
    /// A support whose way down reaches no plate stands on the model below.
    pub feet_on_model: bool,
    /// Where a support finds no room or no way down, a mini support stands on the model below
    /// its tip (owner, 2026-10-30).
    pub minis: bool,
    /// The mini supports' tips per area, in percent of what the spacings give (TD-167): their
    /// reach scales by `sqrt(100 / mini_density_pct)`. Islands keep theirs whatever it is.
    pub mini_density_pct: f64,
    /// The branches a mini support carries at most, other mini supports (TD-167); zero, none.
    pub mini_branches: u32,
    /// The longest a mini support may be, between its balls' centres, in mm (TD-167).
    pub mini_max_length_mm: f64,
    /// The least height a mini support may rise, between its balls' centres, in mm (TD-167,
    /// owner 2026-11-20); zero, no minimum.
    pub mini_min_height_mm: f64,
    /// The supports' columns stand on the model's shaft grid (TD-172): trunks then do not merge.
    pub shaft_grid: bool,
    /// The shaft grid's pitch along the model's X and its Y, in mm (TD-172).
    pub shaft_pitch_mm: [f64; 2],
    /// Tips close together share trunks, and trunks merge.
    pub branches: bool,
    /// Tips closer than this in plan share a trunk, in mm.
    pub branch_mm: f64,
    /// The branches a trunk takes at most.
    pub per_trunk: u32,
    /// Trunks closer than this merge, in mm.
    pub merge_mm: f64,
    /// The trunks a group merges at most.
    pub per_group: u32,
    /// How many times trunks merge.
    pub levels: u32,
    /// The Braces tool's automatic braces are added.
    pub braces: bool,
    /// The closing check's passes at most.
    pub passes: u32,
    /// The contacts fit the surface, narrowing down to this diameter at least (TD-116).
    pub contact_fit_min_mm: Option<f64>,
    /// The contacts end in a ball, not a cone, whatever the preset (owner, 2026-11-02).
    pub sphere_contact: bool,
    /// The least distance every part of the planned supports keeps from the model, their
    /// contacts from the walls beside them included (TD-164), in mm. Apply writes it to the
    /// model's supports, with that rule.
    pub clearance_mm: f64,
    /// A hollowed model's cavity takes its own preset and density (owner, 2026-11-06,
    /// TD-137): the cavity is not seen and is lighter to hold. Off, it takes the outside's.
    pub cavity_own: bool,
    /// The cavity's preset: a weight, or the user's preset at this place (never kept).
    pub cavity_weight: Weight,
    /// The user's preset the cavity takes, by its place in the list.
    #[serde(skip)]
    pub cavity_mine: Option<usize>,
    /// The cavity's tips per area, in percent of what the spacings give.
    pub cavity_density_pct: f64,
}

/// The values the Automatic tool starts from when the settings hold none.
pub const DEFAULT_AUTO_SUPPORTS: AutoSupports = AutoSupports {
    cover: Cover::All,
    place: Place::Everywhere,
    skip_under_mm2: 0.0,
    lift_mm: 5.0,
    // Medium, and no braces (owner, 2026-11-06, TD-136): Light held no flat area on the test
    // plates, and braces made the supports hard to remove where none were needed.
    weight: Weight::Medium,
    mine: None,
    spacing_mm: 2.5,
    steep_spacing_mm: 5.0,
    density_pct: 100.0,
    wide: true,
    wide_from_mm2: 20.0,
    wide_closest_pct: 60.0,
    feet_on_model: true,
    minis: true,
    mini_density_pct: 100.0,
    mini_branches: 2,
    mini_max_length_mm: 10.0,
    mini_min_height_mm: 0.5,
    shaft_grid: false,
    shaft_pitch_mm: [3.0, 3.0],
    branches: true,
    branch_mm: 5.0,
    per_trunk: 4,
    merge_mm: 10.0,
    per_group: 3,
    levels: 2,
    braces: false,
    passes: 3,
    contact_fit_min_mm: None,
    sphere_contact: false,
    clearance_mm: 0.3,
    cavity_own: false,
    cavity_weight: Weight::Medium,
    cavity_mine: None,
    cavity_density_pct: 100.0,
};

impl Default for AutoSupports {
    fn default() -> Self {
        DEFAULT_AUTO_SUPPORTS
    }
}

impl AutoSupports {
    /// These values if every one is in its range, else the built-in ones.
    #[must_use]
    pub fn valid(self) -> Self {
        let islands = self.growing().valid() == self.growing();
        if islands
            && SPACING_MM.contains(&self.spacing_mm)
            && SPACING_MM.contains(&self.steep_spacing_mm)
            && self.steep_spacing_mm >= self.spacing_mm
            && LIFT_MM.contains(&self.lift_mm)
            && DENSITY_PCT.contains(&self.density_pct)
            && DENSITY_PCT.contains(&self.cavity_density_pct)
            && MINI_DENSITY_PCT.contains(&self.mini_density_pct)
            && WIDE_FROM_MM2.contains(&self.wide_from_mm2)
            && WIDE_CLOSEST_PCT.contains(&self.wide_closest_pct)
            && PASSES.contains(&f64::from(self.passes))
            && CLEARANCE_MM.contains(&self.clearance_mm)
            && self
                .shaft_pitch_mm
                .iter()
                .all(|p| karasu_core::supports::SHAFT_PITCH_MM.contains(p))
        {
            self
        } else {
            DEFAULT_AUTO_SUPPORTS
        }
    }

    /// How much the density scales the tips' spacing: the tips per area go with its inverse
    /// square.
    #[must_use]
    pub fn density_scale(&self) -> f64 {
        (100.0 / self.density_pct).sqrt()
    }

    /// How much farther than a standard tip's a mini support's tip reaches (TD-167): 1 at
    /// 100 %, and with mini supports off.
    #[must_use]
    pub fn mini_scale(&self) -> f64 {
        if self.minis {
            (100.0 / self.mini_density_pct).sqrt()
        } else {
            1.0
        }
    }

    /// How much closer the tips stand under an underside of `area_mm2` (TD-127): 1 when wide
    /// undersides are off or it is no wider than the area set, else `sqrt(from / area)`, no
    /// closer than the share set.
    #[must_use]
    pub fn wide_factor(&self, area_mm2: f64) -> f64 {
        if !self.wide || area_mm2 <= self.wide_from_mm2 {
            return 1.0;
        }
        (self.wide_from_mm2 / area_mm2)
            .sqrt()
            .max(self.wide_closest_pct / 100.0)
    }

    /// The farthest any candidate reaches for a tip, in mm: the spacing at the critical angle
    /// as the density scales it.
    #[must_use]
    pub fn widest_reach(&self) -> f64 {
        self.steep_spacing_mm * self.density_scale()
    }

    /// What the supports are made with: the preset's values.
    #[must_use]
    pub fn next(&self, presets: &[SupportPreset]) -> NextSupport {
        self.growing().next(presets)
    }

    /// The values the cavity is planned with, when it takes its own (TD-137): its preset and
    /// density, the rest the outside's, covering the cavity only.
    #[must_use]
    pub fn cavity(&self) -> Option<Self> {
        self.cavity_own.then_some(Self {
            weight: self.cavity_weight,
            mine: self.cavity_mine,
            density_pct: self.cavity_density_pct,
            place: Place::Cavity,
            ..*self
        })
    }

    /// The values the shared growing takes: no branches nor merging with Branches off.
    #[must_use]
    pub fn growing(&self) -> IslandSupports {
        IslandSupports {
            weight: self.weight,
            mine: self.mine,
            skip_under_mm2: self.skip_under_mm2,
            foot_on_model: self.feet_on_model,
            minis: self.minis,
            mini_branches: self.mini_branches,
            mini_max_length_mm: self.mini_max_length_mm,
            mini_min_height_mm: self.mini_min_height_mm,
            branch_mm: if self.branches { self.branch_mm } else { 0.0 },
            per_trunk: self.per_trunk,
            // On the shaft grid the grid gives the columns: trunks do not merge (TD-172).
            merge_mm: if self.branches && !self.shaft_grid {
                self.merge_mm
            } else {
                0.0
            },
            per_group: self.per_group,
            levels: self.levels,
            contact_fit_min_mm: self.contact_fit_min_mm,
            sphere_contact: self.sphere_contact,
        }
    }
}

/// A point of an overhang that wants a tip within `reach` of it, and how its place was found.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Candidate {
    /// The point, its outward normal and whether it lies on the cavity's surface.
    pub tip: Tip,
    /// How far from it a tip holds it, in mm.
    pub reach: f64,
    /// How its place was found.
    pub rank: Rank,
}

/// A place left unsupported: where, and why its tips found no support.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Left {
    /// Its lowest point, in world millimetres.
    pub point: [f64; 3],
    /// Its extent: lowest and highest corners, in world millimetres.
    pub bounds: [[f64; 3]; 2],
    /// An island (otherwise part of an overhang).
    pub island: bool,
    /// Why.
    pub why: Skip,
}

/// A finished plan: the supports, what they cover, what is left, and the braces to add.
#[derive(Default)]
pub struct AutoOutcome {
    /// The supports planned, as Support the islands plans them.
    pub plan: Outcome,
    /// Islands held, and islands wanted: those [`Self::not_counted`] counts are not among
    /// them.
    pub islands: [usize; 2],
    /// The islands found that `islands` leaves out, and why (TD-171): the reports name them.
    pub not_counted: NotCounted,
    /// The standard supports standing on the plate without a node of their own on the shaft
    /// grid that is on (TD-172): no free node in reach was clear for their column, and no
    /// column near enough to join; some stand on a node another column holds.
    pub off_grid: usize,
    /// Overhang points covered, and every overhang point: their share approximates the
    /// overhangs' area covered.
    pub overhangs: [usize; 2],
    /// Places left unsupported, lowest first.
    pub left: Vec<Left>,
    /// Tips the closing check added.
    pub added: usize,
    /// The passes the closing check ran.
    pub passes: u32,
    /// Braces between the supports, numbered as [`add_planned`] numbers the supports after the
    /// document's own.
    pub braces: Vec<Brace>,
    /// The clearance the plan kept, its contacts from the walls beside them too (TD-164): Apply
    /// writes it to the document with that rule ([`with_planned`]). `None`: the document's own
    /// checks (the Grid mode's tips).
    pub clearance_mm: Option<f64>,
}

/// The islands found that a plan neither holds nor leaves unsupported (TD-171): each counted
/// once, under the first of these that applies.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NotCounted {
    /// In the place the plan does not cover: the cavity, or outside it.
    pub elsewhere: usize,
    /// Smaller than the area Skip islands under leaves out.
    pub smaller: usize,
    /// Held by a support the plan keeps (placed by hand, or by another tool), by its tip.
    pub kept: usize,
}

impl NotCounted {
    /// Whether no island is left out.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// The shaft grid a plan with `values` stands its columns on (TD-172): the model's, under
/// `centre` (the centre of its bounding box, in its own frame) as `to_world` places it, at the
/// values' pitch; `None` with the grid off.
#[must_use]
pub fn shaft_grid(values: &AutoSupports, centre: [f64; 3], to_world: &Affine) -> Option<ShaftGrid> {
    values
        .shaft_grid
        .then(|| super::route::model_shaft_grid(centre, to_world, values.shaft_pitch_mm))
        .flatten()
}

/// Everything a plan is made from.
pub struct Input {
    /// The regions found, in world millimetres, for their overhangs.
    pub regions: Vec<(RegionKind, Island)>,
    /// The islands found, one where each piece starts in mid-air.
    pub islands: Vec<Island>,
    /// The supports the plan keeps: the document without the automatic ones, model frame.
    pub document: Option<SupportDocument>,
    /// The kept supports' tips, in world millimetres.
    pub kept_tips: Vec<[f64; 3]>,
    /// The model's surface for routes.
    pub surface: Arc<RouteSurface>,
    /// What the supports are made with.
    pub next: NextSupport,
    /// How the plan is made.
    pub values: AutoSupports,
    /// What the cavity's supports are made with, when a hollowed model's cavity takes its own
    /// preset and density (TD-137); `None` otherwise.
    pub cavity_next: Option<NextSupport>,
    /// The critical angle, in degrees from the plate.
    pub angle_deg: f64,
    /// The printer's build volume, which the supports are built within.
    pub volume: BuildVolume,
    /// From world to the model frame.
    pub to_model: Affine,
    /// For the final check and the braces; without it, neither is made.
    pub model: Option<check::ModelInput>,
    /// The model's shaft grid, when the values ask for one (TD-172): see [`shaft_grid`].
    pub shafts: Option<ShaftGrid>,
}

/// A region's underside as the plan probes it: the first surface above within its heights.
struct Underside<'a> {
    surface: &'a RouteSurface,
    mesh: &'a TriangleMesh,
    cuts: &'a [DrainCylinder],
    place: Place,
    heights: [f64; 2],
    angle: f64,
}

impl edges::Probe for Underside<'_> {
    fn between(&self, x: f64, y: f64, from_z: f64, to_z: f64) -> Option<edges::Seen> {
        let (point, normal, t) =
            self.surface
                .grid()
                .first_above(self.mesh, [x, y, from_z], to_z)?;
        Some(edges::Seen {
            point,
            normal,
            cavity: self.surface.is_cavity(t),
            cut: self.cuts.iter().any(|c| c.removes(point)),
        })
    }

    fn look(&self, x: f64, y: f64) -> Option<edges::Seen> {
        let [under, top] = self.heights;
        self.between(x, y, under - 1e-3, top + PROBE_MM)
    }

    fn wanted(&self, seen: &edges::Seen) -> bool {
        // Facing down, less steep than the critical angle, within the region's layers.
        seen.normal[2] < 0.0
            && tilt(seen.normal) < self.angle
            && seen.point[2] >= self.heights[0] - PROBE_MM
            && self.holds(seen)
            && !seen.cut
    }

    fn holds(&self, seen: &edges::Seen) -> bool {
        self.place.holds(seen.cavity)
    }

    fn meets(&self, from: [f64; 3], to: [f64; 3]) -> bool {
        self.surface.grid().first_hit(self.mesh, from, to).is_some()
    }
}

/// How far a surface of outward `normal` faces away from straight down, in radians: the same on
/// every platform (issue #21).
#[must_use]
pub fn tilt(normal: [f64; 3]) -> f64 {
    acos_degrees(-normal[2]).to_radians()
}

/// What `regions` want held: their candidates and the side tips beside their leading edges.
#[derive(Default)]
pub struct Probed {
    /// The candidates: corners, then edges, then the inside, each lowest first.
    pub candidates: Vec<Candidate>,
    /// The side tips beside leading edges, lowest first.
    pub sides: Vec<Candidate>,
}

/// The overhang candidates of `regions`: see the module documentation and [`edges`]. Corners,
/// then edges, then the inside, each lowest first, ties by plan position; no point twice, and
/// none where one of `cuts` (the drain holes) removes the material: the surface probed there
/// is cut away, with nothing to hold (TD-131). The side tips, lowest first.
#[must_use]
pub fn candidates(
    surface: &RouteSurface,
    mesh: &TriangleMesh,
    regions: &[(RegionKind, Island)],
    cuts: &[DrainCylinder],
    (values, radius): (&AutoSupports, f64),
    angle_deg: f64,
) -> Probed {
    let angle = angle_deg.to_radians();
    let scale = values.density_scale();
    let mut seen = BTreeSet::new();
    let mut out = Probed::default();
    for (_, region) in regions {
        // Its own spacing: the density's, closer under a wide underside (TD-127).
        let closer = scale * values.wide_factor(region.area_mm2);
        let step = (values.spacing_mm * closer / 2.0).max(FINEST_PROBE_MM);
        let underside = Underside {
            surface,
            mesh,
            cuts,
            place: values.place,
            heights: region.heights,
            angle,
        };
        let [[x0, y0], [x1, y1]] = region.footprint;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // A few per mm.
        let count = |extent: f64| (extent / step).floor() as usize + 1;
        let (nx, ny) = (count(x1 - x0), count(y1 - y0));
        #[allow(clippy::cast_precision_loss)] // A few hundred points per side.
        let start = |low: f64, extent: f64, n: usize| low + (extent - step * (n - 1) as f64) / 2.0;
        let mut grid = edges::Grid {
            start: [start(x0, x1 - x0, nx), start(y0, y1 - y0, ny)],
            step,
            nx,
            ny,
            seen: Vec::with_capacity(nx * ny),
            wanted: Vec::with_capacity(nx * ny),
        };
        for j in 0..ny {
            for i in 0..nx {
                #[allow(clippy::cast_precision_loss)] // A few hundred points per side.
                let (x, y) = (
                    grid.start[0] + step * i as f64,
                    grid.start[1] + step * j as f64,
                );
                let look = edges::Probe::look(&underside, x, y);
                grid.wanted.push(
                    look.as_ref()
                        .is_some_and(|s| edges::Probe::wanted(&underside, s)),
                );
                grid.seen.push(look);
            }
        }
        let reach = |s: &edges::Seen| {
            closer
                * (values.spacing_mm
                    + (values.steep_spacing_mm - values.spacing_mm) * (tilt(s.normal) / angle))
        };
        let mut push = |s: &edges::Seen, rank: Rank| {
            #[allow(clippy::cast_possible_truncation)] // A key, rounded to a micrometre.
            let key = s.point.map(|c| (c * 1e3).round() as i64);
            if seen.insert(key) {
                out.candidates.push(Candidate {
                    tip: (s.point, s.normal, s.cavity),
                    reach: reach(s),
                    rank,
                });
            }
        };
        for (s, &wanted) in grid.seen.iter().zip(&grid.wanted) {
            if let Some(s) = s.as_ref().filter(|_| wanted) {
                push(s, Rank::Inside);
            }
        }
        let outline = edges::outline(&underside, &grid, radius);
        for (s, rank) in &outline.tips {
            push(s, *rank);
        }
        // A side tip's reach along its edge is the level spacing's.
        out.sides.extend(outline.sides.iter().map(|s| Candidate {
            tip: (s.point, s.normal, s.cavity),
            reach: closer * values.spacing_mm,
            rank: Rank::Edge,
        }));
    }
    let order = |a: &Candidate, b: &Candidate| {
        let (p, q) = (a.tip.0, b.tip.0);
        a.rank
            .cmp(&b.rank)
            .then(p[2].total_cmp(&q[2]))
            .then(p[0].total_cmp(&q[0]))
            .then(p[1].total_cmp(&q[1]))
    };
    out.candidates.sort_by(order);
    out.sides.sort_by(order);
    out
}

/// Points kept in cells `size` wide, to find those near a point.
struct Near {
    size: f64,
    cells: HashMap<[i64; 3], Vec<[f64; 3]>>,
}

impl Near {
    fn new(size: f64) -> Self {
        Self {
            size: size.max(FINEST_PROBE_MM),
            cells: HashMap::new(),
        }
    }

    #[allow(clippy::cast_possible_truncation)] // Cells of millimetres.
    fn cell(&self, p: [f64; 3]) -> [i64; 3] {
        p.map(|c| (c / self.size).floor() as i64)
    }

    fn add(&mut self, p: [f64; 3]) {
        let cell = self.cell(p);
        self.cells.entry(cell).or_default().push(p);
    }

    /// Whether a point lies within `reach` (at most the cells' size) of `p`.
    fn within(&self, p: [f64; 3], reach: f64) -> bool {
        let [cx, cy, cz] = self.cell(p);
        (-1..=1).any(|dx| {
            (-1..=1).any(|dy| {
                (-1..=1).any(|dz| {
                    self.cells
                        .get(&[cx + dx, cy + dy, cz + dz])
                        .is_some_and(|points| {
                            points.iter().any(|q| {
                                let d = [p[0] - q[0], p[1] - q[1], p[2] - q[2]];
                                (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt() <= reach
                            })
                        })
                })
            })
        })
    }
}

/// Plan every support of `input`: see the module documentation. `stage` is told each stage's
/// start: 0 placing the tips, 1 growing, 2 the closing check's pass, 3 the final check, 4
/// braces.
///
/// **The cavity's own values** (TD-137): when a hollowed model's cavity takes its own preset
/// and density, a plan of the cavity alone is made with them, and a plan of everywhere is two:
/// the outside with the outside's values, then the cavity with its own, joined, with braces
/// over both. Each surface is probed by both, each keeping its own place.
pub fn plan(input: &Input, stage: &dyn Fn(u32), stop: &AtomicBool) -> AutoOutcome {
    let mut out = plan_places(input, stage, stop);
    out.clearance_mm = Some(input.values.clearance_mm);
    out
}

/// [`plan()`]'s supports, place by place.
fn plan_places(input: &Input, stage: &dyn Fn(u32), stop: &AtomicBool) -> AutoOutcome {
    let values = input.values;
    let (Some(next), Some(cavity)) = (input.cavity_next.as_ref(), values.cavity()) else {
        return plan_with(input, (&values, &input.next), stage, stop);
    };
    match values.place {
        Place::Outside => plan_with(input, (&values, &input.next), stage, stop),
        Place::Cavity => plan_with(input, (&cavity, next), stage, stop),
        Place::Everywhere => {
            let outside = AutoSupports {
                place: Place::Outside,
                braces: false,
                ..values
            };
            let inside = AutoSupports {
                braces: false,
                ..cavity
            };
            let mut out = plan_with(input, (&outside, &input.next), stage, stop);
            if stop.load(Ordering::Relaxed) {
                return out;
            }
            out.join(plan_with(input, (&inside, next), stage, stop));
            if let Some(model) = input.model.as_ref().filter(|_| values.braces) {
                stage(4);
                out.braces = plan_braces(input, model, &out.plan, stop);
            }
            out
        }
    }
}

impl AutoOutcome {
    /// Join `other`, a plan of another place on the same model, to this one: its supports
    /// after these (the trunks they join numbered after them), the counts summed and the places
    /// left together, lowest first. Braces are planned again over both by the caller.
    fn join(&mut self, other: Self) {
        let base = self.plan.supports.len();
        self.plan
            .supports
            .extend(other.plan.supports.into_iter().map(|mut p| {
                p.joins = p.joins.map(|(trunk, z)| (trunk + base, z));
                p
            }));
        self.plan.held += other.plan.held;
        self.plan.branches += other.plan.branches;
        self.plan.skipped.extend(other.plan.skipped);
        self.plan.room_needed_mm = self.plan.room_needed_mm.max(other.plan.room_needed_mm);
        self.islands = [0, 1].map(|k| self.islands[k] + other.islands[k]);
        // The two places cover every island: none is elsewhere.
        self.not_counted = NotCounted {
            elsewhere: 0,
            smaller: self.not_counted.smaller + other.not_counted.smaller,
            kept: self.not_counted.kept + other.not_counted.kept,
        };
        self.plan.unchecked = self.plan.unchecked.take().or(other.plan.unchecked);
        self.off_grid += other.off_grid;
        self.overhangs = [0, 1].map(|k| self.overhangs[k] + other.overhangs[k]);
        self.left.extend(other.left);
        self.left.sort_by(|a, b| a.point[2].total_cmp(&b.point[2]));
        self.added += other.added;
        self.passes = self.passes.max(other.passes);
        self.braces.clear();
    }
}

/// Supports for `tips` chosen beforehand (the Grid mode's, TD-138): each grown as the plan grows
/// its tips, with branches when `values` ask, made with `next` and of `origin`, then built as a
/// slice builds them against the model, those with an error going. A tip left without a support
/// is a place left unsupported, with why. `input`'s regions and islands are not used.
pub fn plan_tips(
    input: &Input,
    (values, next): (&AutoSupports, &NextSupport),
    (tips, origin): (&[Tip], SupportOrigin),
    stop: &AtomicBool,
) -> AutoOutcome {
    let mut out = AutoOutcome::default();
    if input.model.is_none() {
        check::not_checked(&mut out.plan, islands::NO_MODEL.to_owned());
    }
    let surface = input.surface.as_ref();
    let growing_values = IslandSupports {
        merge_mm: 0.0,
        ..values.growing()
    };
    // Standard supports first; mini supports last, at the tips left (TD-167).
    let standard_values = IslandSupports {
        minis: false,
        ..growing_values
    };
    let growing = Growing {
        surface,
        next,
        document: input.document.as_ref(),
        values: &standard_values,
        volume: input.volume,
        origin,
        nudge: None,
        // The Grid mode's tips stand as it lays them (TD-138): not on the shaft grid.
        shafts: None,
    };
    let tasks: Vec<(usize, Tip)> = tips.iter().copied().enumerate().collect();
    let mut why_at: Vec<([f64; 3], Skip)> = Vec::new();
    let grove = grow(&tasks, tasks.len(), &growing, stop);
    for (g, (kept, why)) in grove.kept.iter().zip(&grove.why).enumerate() {
        if *kept == 0 {
            why_at.push((tasks[g].1 .0, *why));
        }
    }
    out.plan.branches = grove.branches;
    out.plan.supports = grove.supports;
    if let Some(model) = &input.model {
        let kept = Kept {
            document: input.document.as_ref(),
            to_model: &input.to_model,
        };
        check_built(&kept, model, &mut out.plan, &growing, &mut why_at, stop);
    }
    let made = |plan: &Outcome| -> Vec<[f64; 3]> {
        plan.supports
            .iter()
            .map(|p| p.routed.support.tip_mm)
            .collect()
    };
    if growing_values.minis && !stop.load(Ordering::Relaxed) {
        let with_minis = Growing {
            values: &growing_values,
            ..growing
        };
        let mut minis = Minis::new(&with_minis);
        let standing = made(&out.plan);
        for &tip in tips {
            if standing
                .iter()
                .any(|&made| distance(made, tip.0) <= SIDE_HELD_MM)
            {
                continue;
            }
            if let Err(Some(why)) = minis.place(&mut out.plan, tip) {
                minis::refused(&mut why_at, tip.0, why);
            }
        }
        minis.branch(&mut out.plan);
        if let Some(model) = &input.model {
            let kept = Kept {
                document: input.document.as_ref(),
                to_model: &input.to_model,
            };
            check_built(&kept, model, &mut out.plan, &with_minis, &mut why_at, stop);
        }
    }
    let made = made(&out.plan);
    for &(point, ..) in tips {
        if !made.iter().any(|&tip| distance(tip, point) <= SIDE_HELD_MM) {
            out.left.push(Left {
                point,
                bounds: [point, point],
                island: false,
                why: check::nearest_why(&why_at, point),
            });
        }
    }
    out.left.sort_by(|a, b| a.point[2].total_cmp(&b.point[2]));
    out.overhangs = [tips.len() - out.left.len(), tips.len()];
    out
}

/// Plan the supports of `input` with `values`, made with `next`: see [`plan()`].
#[allow(clippy::too_many_lines)] // The plan's stages, in order.
fn plan_with(
    input: &Input,
    (values, next): (&AutoSupports, &NextSupport),
    stage: &dyn Fn(u32),
    stop: &AtomicBool,
) -> AutoOutcome {
    let mut out = AutoOutcome::default();
    let surface = input.surface.as_ref();
    let Some(mesh) = surface.mesh() else {
        return out;
    };
    let growing_values = values.growing();
    // Standard supports first, every place of an island tried; mini supports last, in the mini
    // pass (TD-167).
    let standard_values = IslandSupports {
        minis: false,
        ..growing_values
    };
    let growing = Growing {
        surface,
        next,
        document: input.document.as_ref(),
        values: &standard_values,
        volume: input.volume,
        origin: SupportOrigin::Automatic,
        nudge: None,
        shafts: input.shafts,
    };
    // Where drain holes cut the surface away: no tip there (TD-131).
    let cuts = input
        .model
        .as_ref()
        .and_then(|m| m.preparation.objects.get(m.index))
        .and_then(|p| p.as_ref().ok())
        .map_or_default(crate::pipeline::ObjectPreparation::drain_cylinders);
    // An overhang's tip crowded by a wall moves along the surface within a level probe grid's
    // step; an island's does not move (TD-164).
    let overhangs = Growing {
        nudge: Some(Nudge {
            reach_mm: (values.spacing_mm * values.density_scale() / 2.0).max(FINEST_PROBE_MM),
            cuts: &cuts,
        }),
        ..growing
    };
    stage(0);
    // The islands wanted, each held where it starts as Support the islands holds it; those left
    // out are counted, and said (TD-171).
    let mut islands: Vec<(usize, Island)> = Vec::new();
    for island in &input.islands {
        let counted = &mut out.not_counted;
        if !values.place.holds(island.inside) {
            counted.elsewhere += 1;
        } else if island.area_mm2 < values.skip_under_mm2 {
            counted.smaller += 1;
        } else if held(island, &input.kept_tips) {
            counted.kept += 1;
        } else {
            islands.push((islands.len(), *island));
        }
    }
    let island_order = order(&islands);
    let kept = Kept {
        document: input.document.as_ref(),
        to_model: &input.to_model,
    };
    let checking = input.model.as_ref().map(|model| (&kept, model));
    if checking.is_none() {
        check::not_checked(&mut out.plan, islands::NO_MODEL.to_owned());
    }
    let mut why_at: Vec<([f64; 3], Skip)> = Vec::new();
    let island_why = hold_every_start(
        &Starts {
            islands: &islands,
            order: &island_order,
            surface,
            mesh,
            growing: &growing,
            checking,
        },
        &mut out.plan,
        &mut why_at,
        stop,
    );
    // The overhangs' candidates, thinned against every tip so far.
    let probed = if values.cover == Cover::All {
        candidates(
            surface,
            mesh,
            &input.regions,
            &cuts,
            (values, next.parameters().surface_width_mm() / 2.0),
            input.angle_deg,
        )
    } else {
        Probed::default()
    };
    let all = probed.candidates;
    let mut near = Near::new(values.widest_reach());
    for &tip in &input.kept_tips {
        near.add(tip);
    }
    for p in &out.plan.supports {
        near.add(p.routed.support.tip_mm);
    }
    let mut tried = BTreeSet::new();
    let take = |near: &mut Near, tried: &mut BTreeSet<usize>, tasks: &mut Vec<(usize, Tip)>| {
        let mut chosen = Near::new(values.widest_reach());
        for (k, c) in all.iter().enumerate() {
            if tried.contains(&k)
                || near.within(c.tip.0, c.reach)
                || chosen.within(c.tip.0, c.reach)
            {
                continue;
            }
            tried.insert(k);
            chosen.add(c.tip.0);
            // Each a group of its own.
            tasks.push((tasks.len(), c.tip));
        }
    };
    let mut tasks: Vec<(usize, Tip)> = Vec::new();
    take(&mut near, &mut tried, &mut tasks);
    // The side tips beside leading edges (TD-136): the tips under such an edge hold it from
    // below, these from its side, between them, as supports placed by hand are: each half its
    // reach from the tips taken, and its reach from the other side tips.
    let mut taken_now = Near::new(values.widest_reach());
    for (_, tip) in &tasks {
        taken_now.add(tip.0);
    }
    let mut sides: Vec<&Candidate> = Vec::new();
    let mut taken = Near::new(values.widest_reach());
    for c in &probed.sides {
        if !taken_now.within(c.tip.0, c.reach / 2.0) && !taken.within(c.tip.0, c.reach) {
            taken.add(c.tip.0);
            sides.push(c);
        }
    }
    for c in &sides {
        tasks.push((tasks.len(), c.tip));
    }
    if stop.load(Ordering::Relaxed) {
        return out;
    }
    stage(1);
    let grove = grow(&tasks, tasks.len(), &overhangs, stop);
    for (g, (kept, why)) in grove.kept.iter().zip(&grove.why).enumerate() {
        if *kept == 0 {
            why_at.push((tasks[g].1 .0, *why));
        }
    }
    let base = out.plan.supports.len();
    out.plan.branches += grove.branches;
    out.plan
        .supports
        .extend(grove.supports.into_iter().map(|mut p| {
            p.joins = p.joins.map(|(trunk, z)| (trunk + base, z));
            p
        }));
    // The closing check: candidates still uncovered get the next tips, pass after pass.
    // As wide as the mini supports' reach, which covers too (TD-167).
    let tips_now = |supports: &[islands::Planned]| {
        let mut kept = Near::new(values.widest_reach() * values.mini_scale());
        for s in supports {
            kept.add(s.routed.support.tip_mm);
        }
        for &tip in &input.kept_tips {
            kept.add(tip);
        }
        kept
    };
    for pass in 1..=values.passes {
        if stop.load(Ordering::Relaxed) || all.is_empty() {
            break;
        }
        stage(2);
        let mut kept = tips_now(&out.plan.supports);
        let mut more: Vec<(usize, Tip)> = Vec::new();
        take(&mut kept, &mut tried, &mut more);
        if more.is_empty() {
            break;
        }
        out.passes = pass;
        for (k, task) in more.iter_mut().enumerate() {
            task.0 = k;
        }
        let grove = grow(&more, more.len(), &overhangs, stop);
        for (g, (count, why)) in grove.kept.iter().zip(&grove.why).enumerate() {
            if *count == 0 {
                why_at.push((more[g].1 .0, *why));
            }
        }
        // Their trunks' places follow the supports before them.
        let base = out.plan.supports.len();
        out.added += grove.supports.len();
        out.plan.branches += grove.branches;
        out.plan
            .supports
            .extend(grove.supports.into_iter().map(|mut p| {
                p.joins = p.joins.map(|(trunk, z)| (trunk + base, z));
                p
            }));
    }
    islands::merge(
        &mut out.plan,
        surface,
        mesh,
        &growing_values,
        input.document.as_ref(),
        input.volume,
        stop,
    );
    // The final check: built as a slice builds them, supports with errors go.
    if let Some(model) = &input.model {
        stage(3);
        let kept = Kept {
            document: input.document.as_ref(),
            to_model: &input.to_model,
        };
        check_built(&kept, model, &mut out.plan, &overhangs, &mut why_at, stop);
    }
    // On the shaft grid, one column a node (TD-172).
    let mut off_before = BTreeSet::new();
    let settling = (&overhangs, &mut off_before);
    out.off_grid = settled_on_grid(input, &mut out.plan, settling, &mut why_at, stop);
    // The mini pass (TD-167): mini supports at the islands and candidates the standard supports
    // left, the candidates as far apart as the mini density asks; then they stand on one
    // another, and are checked.
    // The side tips thinned away by the mini supports, by their places, with the reach that
    // thinned them: counted again once the final check has removed what it removes.
    let mut thinned: Vec<(usize, f64)> = Vec::new();
    if values.minis && !stop.load(Ordering::Relaxed) {
        let with_minis = Growing {
            values: &growing_values,
            ..overhangs
        };
        let mut minis = Minis::new(&with_minis);
        minis.at_islands(&islands, mesh, &mut out.plan, &mut why_at, stop);
        let scale = values.mini_scale();
        let mut near = tips_now(&out.plan.supports);
        // The candidates in the order the plan takes them, then the side tips, half their reach
        // apart as they were placed.
        let wanted = all.iter().map(|c| (c, c.reach * scale, None)).chain(
            sides
                .iter()
                .enumerate()
                .map(|(k, &c)| (c, c.reach / 2.0 * scale, Some(k))),
        );
        for (c, reach, side) in wanted {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            if near.within(c.tip.0, reach) {
                // A side tip thinned away counts as held while a tip stays within that reach,
                // as a candidate within reach does.
                if let Some(k) = side {
                    thinned.push((k, reach));
                }
                continue;
            }
            match minis.place(&mut out.plan, c.tip) {
                Ok(()) => near.add(c.tip.0),
                Err(Some(why)) => minis::refused(&mut why_at, c.tip.0, why),
                Err(None) => {}
            }
        }
        minis.branch(&mut out.plan);
        if let Some(model) = &input.model {
            let kept = Kept {
                document: input.document.as_ref(),
                to_model: &input.to_model,
            };
            check_built(&kept, model, &mut out.plan, &with_minis, &mut why_at, stop);
        }
        // What the check grew again stands on the grid too.
        let settling = (&overhangs, &mut off_before);
        out.off_grid = settled_on_grid(input, &mut out.plan, settling, &mut why_at, stop);
    }
    // What is left: islands no tip holds, and uncovered candidates joined into places, each
    // with why the failed tip nearest it found no support.
    let nearest_why = |point: [f64; 3]| check::nearest_why(&why_at, point);
    let final_tips: Vec<[f64; 3]> = out
        .plan
        .supports
        .iter()
        .map(|p| p.routed.support.tip_mm)
        .chain(input.kept_tips.iter().copied())
        .collect();
    let mut held_now = 0;
    for (m, (_, island)) in islands.iter().enumerate() {
        if held(island, &final_tips) {
            held_now += 1;
        } else {
            let [[x0, y0], [x1, y1]] = island.footprint;
            out.left.push(Left {
                point: island.point,
                bounds: [[x0, y0, island.heights[0]], [x1, y1, island.heights[1]]],
                island: true,
                why: check::why_near(&why_at, island.point).unwrap_or(island_why[m]),
            });
        }
    }
    out.islands = [held_now, islands.len()];
    // After the final check: a side tip thinned away by a mini support it removed is not held.
    let kept = tips_now(&out.plan.supports);
    for (k, point) in sides.iter().map(|c| c.tip.0).enumerate() {
        let held_here = final_tips
            .iter()
            .any(|&tip| distance(tip, point) <= SIDE_HELD_MM);
        let thinned_here = thinned
            .iter()
            .any(|&(side, reach)| side == k && kept.within(point, reach));
        if !held_here && !thinned_here {
            out.left.push(Left {
                point,
                bounds: [point, point],
                island: false,
                why: nearest_why(point),
            });
        }
    }
    let uncovered: Vec<&Candidate> = all
        .iter()
        .filter(|c| !kept.within(c.tip.0, c.reach * values.mini_scale()))
        .collect();
    out.overhangs = [all.len() - uncovered.len(), all.len()];
    let mut places: Vec<Vec<&Candidate>> = Vec::new();
    for c in uncovered {
        let p = c.tip.0;
        let joined = places.iter_mut().find(|place| {
            place
                .iter()
                .any(|q| distance(p, q.tip.0) <= values.widest_reach())
        });
        match joined {
            Some(place) => place.push(c),
            None => places.push(vec![c]),
        }
    }
    for place in places {
        let lowest = place[0].tip.0;
        let mut bounds = [lowest, lowest];
        for c in &place {
            let p = c.tip.0;
            bounds[0] = std::array::from_fn(|k| bounds[0][k].min(p[k]));
            bounds[1] = std::array::from_fn(|k| bounds[1][k].max(p[k]));
        }
        out.left.push(Left {
            point: lowest,
            bounds,
            island: false,
            why: nearest_why(lowest),
        });
    }
    out.left.sort_by(|a, b| a.point[2].total_cmp(&b.point[2]));
    if let Some(model) = input.model.as_ref().filter(|_| values.braces) {
        stage(4);
        out.braces = plan_braces(input, model, &out.plan, stop);
    }
    out
}

/// `plan`'s columns settled on the shaft grid of `input`, when it has one (TD-172; see
/// [`grid::settle`]), and what moved checked as a slice builds it, settled again for what the
/// check grew again, twice at most. Returns how many standard supports standing on the plate
/// stand off the grid.
fn settled_on_grid(
    input: &Input,
    plan: &mut Outcome,
    (growing, off_before): (&Growing<'_>, &mut BTreeSet<[u64; 3]>),
    why_at: &mut Vec<([f64; 3], Skip)>,
    stop: &AtomicBool,
) -> usize {
    let Some(shafts) = &input.shafts else {
        return 0;
    };
    let mut settled = grid::settle(plan, growing, shafts, off_before, stop);
    for round in 0..3 {
        let Some(model) = input.model.as_ref().filter(|_| settled.changed) else {
            break;
        };
        let kept = Kept {
            document: input.document.as_ref(),
            to_model: &input.to_model,
        };
        check_built(&kept, model, plan, growing, why_at, stop);
        // The last round only checks what the one before moved.
        if round < 2 {
            settled = grid::settle(plan, growing, shafts, off_before, stop);
        }
    }
    settled.off
}

/// The braces over the kept supports and `planned` together, numbered as [`add_planned`] will
/// number them; none when they cannot be planned.
fn plan_braces(
    input: &Input,
    model: &check::ModelInput,
    planned: &Outcome,
    stop: &AtomicBool,
) -> Vec<Brace> {
    if planned.supports.is_empty() {
        return Vec::new();
    }
    let mut document = input
        .document
        .clone()
        .unwrap_or_else(|| SupportDocument::new(karasu_core::supports::Preset::Medium));
    add_planned(&mut document, &input.to_model, planned);
    let Some(Ok(prepared)) = model.preparation.objects.get(model.index) else {
        return Vec::new();
    };
    crate::pipeline::plan_model_braces(
        &document,
        &model.mesh,
        &model.placement,
        prepared,
        &model.braces,
        &|_| stop.load(Ordering::Relaxed),
    )
    .map_or_default(|planned| {
        planned
            .into_iter()
            .filter(|p| p.skipped.is_none())
            .map(|p| p.brace)
            .collect()
    })
}

/// What a plan of one model is made from, as Generate makes it: [`Input`] without its regions
/// and islands, which the slice of the model alone finds, and the automatic supports of the
/// model's `document` (model frame) that the plan replaces. The model's surface for routes is
/// `surface`, `to_world` maps its model frame to the world, and `hollowed` tells whether it is
/// hollowed: a model that is not has no cavity to choose, so it is planned everywhere. The plan
/// keeps the supports placed by hand or by the Islands tool and the automatic ones of the place
/// it leaves as it is. `None` for a placement without an inverse.
#[allow(clippy::too_many_arguments)] // The plan's whole context.
#[must_use]
pub fn input_for(
    surface: Arc<RouteSurface>,
    document: Option<&SupportDocument>,
    to_world: &Affine,
    hollowed: bool,
    (values, presets): (AutoSupports, &[SupportPreset]),
    angle_deg: f64,
    volume: BuildVolume,
    model: Option<check::ModelInput>,
) -> Option<(Input, Vec<u64>)> {
    let to_model = to_world.inverse()?;
    let mut values = values;
    // A model that is not hollowed has no cavity to choose.
    if !hollowed {
        values.place = Place::Everywhere;
    }
    // The supports kept: placed by hand or by the Islands tool, and the automatic ones of the
    // place the plan leaves as it is.
    let replaced = document.map_or_default(|d| replaced(d, &surface, to_world, values.place));
    // The plan keeps the tool's clearance, the contacts' too (TD-164), as Apply will write it.
    let mut document = document.map_or_else(
        || SupportDocument::new(karasu_core::supports::Preset::Medium),
        |d| without(d, &replaced),
    );
    document.clearance_mm = values.clearance_mm;
    document.contact_clearance = true;
    let document = Some(document);
    let kept_tips = document.as_ref().map_or_default(|d| {
        d.supports
            .iter()
            .map(|s| to_world.point(s.tip_mm))
            .collect()
    });
    // The model's shaft grid, under the centre of its own bounding box (TD-172), as the
    // application places supports by hand on it.
    let shafts = model
        .as_ref()
        .and_then(|m| bounds_centre(&m.mesh))
        .and_then(|centre| shaft_grid(&values, centre, to_world));
    let input = Input {
        regions: Vec::new(),
        islands: Vec::new(),
        document,
        kept_tips,
        surface,
        next: values.next(presets),
        cavity_next: values
            .cavity()
            .filter(|_| hollowed)
            .map(|cavity| cavity.next(presets)),
        values,
        angle_deg,
        volume,
        to_model,
        model,
        shafts,
    };
    Some((input, replaced))
}

/// The centre of `mesh`'s bounding box, in its own frame; `None` without a vertex.
fn bounds_centre(mesh: &TriangleMesh) -> Option<[f64; 3]> {
    let mut lo = [f64::INFINITY; 3];
    let mut hi = [f64::NEG_INFINITY; 3];
    for p in mesh.vertices() {
        for (k, c) in [p.x, p.y, p.z].into_iter().enumerate() {
            lo[k] = lo[k].min(c);
            hi[k] = hi[k].max(c);
        }
    }
    (lo[0] <= hi[0]).then(|| std::array::from_fn(|k| f64::midpoint(lo[k], hi[k])))
}

/// The automatic supports of `document` that a plan covering `place` replaces: every one, or
/// those whose tip (`to_world` from the model frame) touches the cavity's surface, or the
/// outside's. A tip over no surface within [`PROBE_MM`] counts as outside.
#[must_use]
pub fn replaced(
    document: &SupportDocument,
    surface: &RouteSurface,
    to_world: &Affine,
    place: Place,
) -> Vec<u64> {
    let probe = PROBE_MM;
    let in_cavity = |tip: [f64; 3]| {
        let [x, y, z] = to_world.point(tip);
        surface.mesh().is_some_and(|mesh| {
            surface
                .grid()
                .first_above(mesh, [x, y, z - probe], z + probe)
                .is_some_and(|(_, _, t)| surface.is_cavity(t))
        })
    };
    document
        .supports
        .iter()
        .filter(|s| {
            s.origin == SupportOrigin::Automatic
                && (place == Place::Everywhere || place.holds(in_cavity(s.tip_mm)))
        })
        .map(|s| s.id)
        .collect()
}

/// `document` without the supports `ids`, the branches and braces on them too.
#[must_use]
pub fn without(document: &SupportDocument, ids: &[u64]) -> SupportDocument {
    let mut kept = document.clone();
    super::branches::without(&mut kept, ids);
    kept
}

/// The document `document` (the kept supports) with `outcome`'s supports and braces added, as
/// Apply adds them, and the clearance the plan kept, with the contacts' rule (TD-164).
#[must_use]
pub fn with_planned(
    document: Option<&SupportDocument>,
    to_model: &Affine,
    outcome: &AutoOutcome,
) -> SupportDocument {
    let mut document = document
        .cloned()
        .unwrap_or_else(|| SupportDocument::new(karasu_core::supports::Preset::Medium));
    add_planned(&mut document, to_model, &outcome.plan);
    document.braces.extend(outcome.braces.iter().copied());
    if let Some(clearance) = outcome.clearance_mm {
        document.clearance_mm = clearance;
        document.contact_clearance = true;
    }
    document
}

pub mod edges;
mod grid;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::support_plan::route::SurfaceMesh;
    use karasu_core::{
        cancellation::Cancellation,
        geometry::Point3,
        supports::{SupportKind, SurfaceGrid},
    };

    /// A 20 × 20 mm slab whose underside is at Z 12, over an empty plate: its overhang as the
    /// analysis reports it, and the plan's input with `values`.
    fn over_the_plate(values: AutoSupports) -> Input {
        let (min, max) = ([0.0, 0.0, 12.0], [20.0, 20.0, 14.0]);
        let points: Vec<Point3> = (0..8)
            .map(|i| {
                Point3::new(
                    if i & 1 == 0 { min[0] } else { max[0] },
                    if i & 2 == 0 { min[1] } else { max[1] },
                    if i & 4 == 0 { min[2] } else { max[2] },
                )
            })
            .collect();
        let triangles: Vec<[u32; 3]> = [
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
        let mut input = over_a_floor(values);
        input.surface = Arc::new(RouteSurface::new(SurfaceMesh::Placed(mesh), grid));
        input.regions = vec![(
            RegionKind::Overhang,
            Island {
                point: [10.0, 10.0, 12.0],
                layers: [240, 241],
                heights: [11.95, 12.05],
                area_mm2: 400.0,
                footprint: [[0.0, 0.0], [20.0, 20.0]],
                inside: false,
            },
        )];
        input
    }

    #[test]
    fn on_the_shaft_grid_every_column_stands_on_a_node_of_its_own() {
        // TD-172: the slab's columns on a 3 × 3 mm grid, one a node; tips sharing a node's
        // column join it as branches.
        let values = AutoSupports {
            shaft_grid: true,
            minis: false,
            ..DEFAULT_AUTO_SUPPORTS
        };
        let mut input = over_the_plate(values);
        let shafts = ShaftGrid::new([10.0, 10.0], [1.0, 0.0], [3.0, 3.0]).unwrap();
        input.shafts = Some(shafts);
        let out = plan(&input, &|_| {}, &AtomicBool::new(false));
        let mut nodes = Vec::new();
        for p in out.plan.supports.iter().filter(|p| p.joins.is_none()) {
            let scene = islands::alone(&[(&p.routed, None)], input.volume).unwrap();
            let foot = *scene.shaft_path(1).unwrap().last().unwrap();
            let node = shafts.on_node([foot[0], foot[1]]);
            assert!(node.is_some(), "a column off the grid at {foot:?}");
            nodes.push(node.unwrap());
        }
        assert!(nodes.len() > 4, "{nodes:?}");
        let count = nodes.len();
        nodes.sort_unstable();
        nodes.dedup();
        assert_eq!(nodes.len(), count, "two columns on one node");
        assert_eq!(out.off_grid, 0);
        assert!(out.plan.supports.len() > count, "no branch");
        // The grid off: the same slab's supports go straight down, off its nodes.
        let input = over_the_plate(DEFAULT_AUTO_SUPPORTS);
        let out = plan(&input, &|_| {}, &AtomicBool::new(false));
        assert_eq!(out.off_grid, 0);
        let on = out
            .plan
            .supports
            .iter()
            .filter(|p| p.joins.is_none())
            .filter_map(|p| islands::alone(&[(&p.routed, None)], input.volume))
            .filter_map(|scene| {
                let foot = *scene.shaft_path(1)?.last()?;
                shafts.on_node([foot[0], foot[1]])
            })
            .count();
        assert!(on < count, "{on}");
    }

    /// A 20 × 20 mm slab whose underside is at Z 6, over a floor reaching Z 3.2 under all of it:
    /// no standard support fits under it, and a mini support's rod is 2.6 mm long. Its overhang
    /// as the analysis reports it, and the plan's input with `values`.
    fn over_a_floor(values: AutoSupports) -> Input {
        let (mut points, mut triangles) = (Vec::new(), Vec::new());
        for (min, max) in [
            ([0.0, 0.0, 6.0], [20.0, 20.0, 8.0]),
            ([-5.0, -5.0, 0.0], [25.0, 25.0, 3.2]),
        ] {
            let base = u32::try_from(points.len()).unwrap();
            for i in 0..8 {
                points.push(Point3::new(
                    if i & 1 == 0 { min[0] } else { max[0] },
                    if i & 2 == 0 { min[1] } else { max[1] },
                    if i & 4 == 0 { min[2] } else { max[2] },
                ));
            }
            for q in [
                [0, 2, 3, 1],
                [4, 5, 7, 6],
                [0, 1, 5, 4],
                [2, 6, 7, 3],
                [0, 4, 6, 2],
                [1, 3, 7, 5],
            ] {
                for t in [[q[0], q[1], q[2]], [q[0], q[2], q[3]]] {
                    triangles.push(t.map(|v| v + base));
                }
            }
        }
        let mesh = TriangleMesh::try_new(points, triangles).unwrap();
        let grid = SurfaceGrid::build(&mesh, &mut Cancellation::never()).unwrap();
        let surface = Arc::new(RouteSurface::new(SurfaceMesh::Placed(mesh), grid));
        let overhang = Island {
            point: [10.0, 10.0, 6.0],
            layers: [120, 121],
            heights: [5.95, 6.05],
            area_mm2: 400.0,
            footprint: [[0.0, 0.0], [20.0, 20.0]],
            inside: false,
        };
        Input {
            regions: vec![(RegionKind::Overhang, overhang)],
            islands: Vec::new(),
            document: None,
            kept_tips: Vec::new(),
            surface,
            next: values.next(&[]),
            cavity_next: None,
            values,
            angle_deg: 45.0,
            volume: BuildVolume {
                origin_xy_mm: [-50.0, -50.0],
                size_mm: [150.0, 150.0, 100.0],
            },
            to_model: Affine {
                linear: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
                translation: [0.0; 3],
            },
            model: None,
            shafts: None,
        }
    }

    #[test]
    fn the_mini_density_thins_the_mini_supports_and_counts_the_rest_held() {
        let planned =
            |values: AutoSupports| plan(&over_a_floor(values), &|_| {}, &AtomicBool::new(false));
        let full = planned(AutoSupports {
            branches: false,
            ..AutoSupports::default()
        });
        let minis = |made: &AutoOutcome| {
            let kinds: Vec<SupportKind> = made
                .plan
                .supports
                .iter()
                .map(|p| p.routed.support.kind)
                .collect();
            assert!(kinds.iter().all(|&k| k == SupportKind::Mini), "{kinds:?}");
            kinds.len()
        };
        let all = minis(&full);
        assert!(all > 20, "{all}");
        let [covered, points] = full.overhangs;
        assert_eq!(covered, points);
        // A quarter of the tips per area: mini supports twice as far apart, the overhang still
        // counted as held.
        let quarter = planned(AutoSupports {
            branches: false,
            mini_density_pct: 25.0,
            ..AutoSupports::default()
        });
        let few = minis(&quarter);
        assert!(few > 0 && 2 * few <= all, "{few} of {all}");
        let [covered, points] = quarter.overhangs;
        assert_eq!(covered, points);
        assert!(quarter.left.is_empty(), "{:?}", quarter.left);
        // Mini supports off: nothing fits, and the overhang is left.
        let none = planned(AutoSupports {
            minis: false,
            ..AutoSupports::default()
        });
        assert!(none.plan.supports.is_empty());
        assert_ne!(none.left.len(), 0);
    }

    #[test]
    fn settings_that_knew_only_inside_read_as_a_place() {
        let read = |json: &str| serde_json::from_str::<AutoSupports>(json).unwrap().place;
        assert_eq!(read(r#"{"inside": true}"#), Place::Everywhere);
        assert_eq!(read(r#"{"inside": false}"#), Place::Outside);
        assert_eq!(read(r#"{"place": "cavity"}"#), Place::Cavity);
        assert_eq!(read("{}"), Place::Everywhere);
        let saved = serde_json::to_string(&AutoSupports {
            place: Place::Cavity,
            ..AutoSupports::default()
        })
        .unwrap();
        assert!(saved.contains(r#""place":"cavity""#), "{saved}");
        assert_eq!(read(&saved), Place::Cavity);
    }
}

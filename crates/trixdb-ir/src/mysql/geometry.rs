//! Spatial values and functions.
//!
//! A value is a little-endian SRID followed by WKB, the bytes MySQL stores and
//! sends. Shapes in SRID 0 lie on a plane; SRID 4326 is the WGS 84 ellipsoid,
//! whose texts give latitude before longitude while the bytes keep longitude
//! first.

use trixdb_core::{DbError, GeometryShape, Value};

use super::convert::shown;
use super::eval::Args;
use super::json::{Json, member};
use super::{Class, error};

type Result<T> = std::result::Result<T, DbError>;
type Point = (f64, f64);

#[derive(Debug, Clone, PartialEq)]
pub(super) enum Shape {
    Point(Point),
    Line(Vec<Point>),
    /// The outer ring, then the holes.
    Polygon(Vec<Vec<Point>>),
    Points(Vec<Point>),
    Lines(Vec<Vec<Point>>),
    Polygons(Vec<Vec<Vec<Point>>>),
    Collection(Vec<Shape>),
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Geometry {
    pub srid: u32,
    pub shape: Shape,
}

/// What a spatial function does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(
    clippy::enum_variant_names,
    reason = "variants are MySQL function names"
)]
pub enum Geo {
    /// From WKT, restricted to a shape.
    FromText(GeometryShape),
    FromWkb(GeometryShape),
    FromGeoJson,
    Point,
    LineString,
    Polygon,
    MultiPoint,
    MultiLineString,
    MultiPolygon,
    Collection,
    AsText,
    AsBinary,
    AsGeoJson,
    X,
    Y,
    Latitude,
    Longitude,
    Srid,
    SwapXy,
    GeometryType,
    Dimension,
    IsEmpty,
    IsSimple,
    IsValid,
    IsClosed,
    Envelope,
    NumPoints,
    PointN,
    StartPoint,
    EndPoint,
    Length,
    Area,
    Centroid,
    ExteriorRing,
    NumInteriorRings,
    InteriorRingN,
    NumGeometries,
    GeometryN,
    Distance,
    DistanceSphere,
    ConvexHull,
    Simplify,
    Buffer,
    MakeEnvelope,
    Validate,
    GeoHash,
    LatFromGeoHash,
    LongFromGeoHash,
    PointFromGeoHash,
    LineInterpolatePoint,
    PointAtDistance,
    Mbr(Relation),
    Relate(Relation),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Relation {
    Contains,
    Within,
    Covers,
    CoveredBy,
    Equals,
    Intersects,
    Disjoint,
    Touches,
    Overlaps,
    Crosses,
}

/// The spatial function called `name`, in upper case, with its arguments.
pub(super) fn function(name: &str) -> Option<(Geo, usize, usize)> {
    use Geo::*;
    use GeometryShape as S;
    let from_text = |rest: &str| -> Option<GeometryShape> {
        Some(match rest {
            "GEOM" | "GEOMETRY" => S::Any,
            "POINT" => S::Point,
            "LINE" | "LINESTRING" => S::LineString,
            "POLY" | "POLYGON" => S::Polygon,
            "MPOINT" | "MULTIPOINT" => S::MultiPoint,
            "MLINE" | "MULTILINESTRING" => S::MultiLineString,
            "MPOLY" | "MULTIPOLYGON" => S::MultiPolygon,
            "GEOMCOLL" | "GEOMETRYCOLLECTION" | "GEOMCOLLECTION" => S::Collection,
            _ => return None,
        })
    };
    if let Some(rest) = name.strip_prefix("ST_") {
        if let Some(shape) = rest
            .strip_suffix("FROMTEXT")
            .or_else(|| rest.strip_suffix("FROMTXT"))
            .and_then(from_text)
        {
            return Some((FromText(shape), 1, 3));
        }
        if let Some(shape) = rest.strip_suffix("FROMWKB").and_then(from_text) {
            return Some((FromWkb(shape), 1, 3));
        }
    }
    Some(match name {
        "POINT" => (Point, 2, 2),
        "LINESTRING" => (LineString, 1, usize::MAX),
        "POLYGON" => (Polygon, 1, usize::MAX),
        "MULTIPOINT" => (MultiPoint, 1, usize::MAX),
        "MULTILINESTRING" => (MultiLineString, 1, usize::MAX),
        "MULTIPOLYGON" => (MultiPolygon, 1, usize::MAX),
        "GEOMETRYCOLLECTION" | "GEOMCOLLECTION" => (Collection, 0, usize::MAX),
        "ST_GEOMFROMGEOJSON" => (FromGeoJson, 1, 3),
        "ST_ASTEXT" | "ST_ASWKT" => (AsText, 1, 2),
        "ST_ASBINARY" | "ST_ASWKB" => (AsBinary, 1, 2),
        "ST_ASGEOJSON" => (AsGeoJson, 1, 3),
        "ST_X" => (X, 1, 2),
        "ST_Y" => (Y, 1, 2),
        "ST_LATITUDE" => (Latitude, 1, 2),
        "ST_LONGITUDE" => (Longitude, 1, 2),
        "ST_SRID" => (Srid, 1, 2),
        "ST_SWAPXY" => (SwapXy, 1, 1),
        "ST_GEOMETRYTYPE" => (GeometryType, 1, 1),
        "ST_DIMENSION" => (Dimension, 1, 1),
        "ST_ISEMPTY" => (IsEmpty, 1, 1),
        "ST_ISSIMPLE" => (IsSimple, 1, 1),
        "ST_ISVALID" => (IsValid, 1, 1),
        "ST_ISCLOSED" => (IsClosed, 1, 1),
        "ST_ENVELOPE" => (Envelope, 1, 1),
        "ST_NUMPOINTS" => (NumPoints, 1, 1),
        "ST_POINTN" => (PointN, 2, 2),
        "ST_STARTPOINT" => (StartPoint, 1, 1),
        "ST_ENDPOINT" => (EndPoint, 1, 1),
        "ST_LENGTH" => (Length, 1, 2),
        "ST_AREA" => (Area, 1, 1),
        "ST_CENTROID" => (Centroid, 1, 1),
        "ST_EXTERIORRING" => (ExteriorRing, 1, 1),
        "ST_NUMINTERIORRING" | "ST_NUMINTERIORRINGS" => (NumInteriorRings, 1, 1),
        "ST_INTERIORRINGN" => (InteriorRingN, 2, 2),
        "ST_NUMGEOMETRIES" => (NumGeometries, 1, 1),
        "ST_GEOMETRYN" => (GeometryN, 2, 2),
        "ST_DISTANCE" => (Distance, 2, 3),
        "ST_DISTANCE_SPHERE" => (DistanceSphere, 2, 3),
        "ST_CONVEXHULL" => (ConvexHull, 1, 1),
        "ST_SIMPLIFY" => (Simplify, 2, 2),
        "ST_BUFFER" => (Buffer, 2, 5),
        "ST_MAKEENVELOPE" => (MakeEnvelope, 2, 2),
        "ST_VALIDATE" => (Validate, 1, 1),
        "ST_GEOHASH" => (GeoHash, 2, 3),
        "ST_LATFROMGEOHASH" => (LatFromGeoHash, 1, 1),
        "ST_LONGFROMGEOHASH" => (LongFromGeoHash, 1, 1),
        "ST_POINTFROMGEOHASH" => (PointFromGeoHash, 2, 2),
        "ST_LINEINTERPOLATEPOINT" => (LineInterpolatePoint, 2, 2),
        "ST_POINTATDISTANCE" => (PointAtDistance, 2, 2),
        _ => {
            let (mbr, rest) = match name.strip_prefix("MBR") {
                Some(rest) => (true, rest),
                None => (false, name.strip_prefix("ST_")?),
            };
            let relation = match rest {
                "CONTAINS" => Relation::Contains,
                "WITHIN" => Relation::Within,
                "EQUALS" => Relation::Equals,
                "INTERSECTS" => Relation::Intersects,
                "DISJOINT" => Relation::Disjoint,
                "TOUCHES" => Relation::Touches,
                "OVERLAPS" => Relation::Overlaps,
                "CROSSES" if !mbr => Relation::Crosses,
                "COVERS" if mbr => Relation::Covers,
                "COVEREDBY" if mbr => Relation::CoveredBy,
                _ => return None,
            };
            (if mbr { Mbr(relation) } else { Relate(relation) }, 2, 2)
        }
    })
}

/// The type of a spatial function's result.
pub fn result_type(geo: Geo, arguments: usize) -> super::Ty {
    use super::{Ty, coercibility};
    use Geo::*;
    use trixdb_core::CollationId;
    let text = |len| Ty::text(len, CollationId::UTF8MB4_0900_AI_CI, coercibility::LITERAL);
    match geo {
        AsText => text(u32::MAX),
        GeometryType => text(20),
        GeoHash => text(100),
        AsBinary => Ty::binary(u32::MAX),
        AsGeoJson => Ty::JSON,
        X | Y | Latitude | Longitude if arguments > 1 => Ty::GEOMETRY,
        Srid if arguments > 1 => Ty::GEOMETRY,
        X | Y | Latitude | Longitude | Length | Area | Distance | DistanceSphere
        | LatFromGeoHash | LongFromGeoHash => Ty::DOUBLE,
        Srid | Dimension | NumPoints | NumInteriorRings | NumGeometries => Ty::int(10),
        IsEmpty | IsSimple | IsValid | IsClosed | Mbr(_) | Relate(_) => Ty::BOOL,
        _ => Ty::GEOMETRY,
    }
}

// ---------------------------------------------------------------------------
// Reading and writing
// ---------------------------------------------------------------------------

fn invalid_data(function: &str) -> DbError {
    error(
        3037,
        format!("Invalid GIS data provided to function {function}."),
    )
}

struct Wkb<'a> {
    bytes: &'a [u8],
}

impl Wkb<'_> {
    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (head, rest) = self.bytes.split_first_chunk::<N>()?;
        self.bytes = rest;
        Some(*head)
    }

    fn number(&mut self, little: bool) -> Option<u32> {
        let bytes = self.take::<4>()?;
        Some(if little {
            u32::from_le_bytes(bytes)
        } else {
            u32::from_be_bytes(bytes)
        })
    }

    fn coordinate(&mut self, little: bool) -> Option<f64> {
        let bytes = self.take::<8>()?;
        let value = if little {
            f64::from_le_bytes(bytes)
        } else {
            f64::from_be_bytes(bytes)
        };
        value.is_finite().then_some(value)
    }

    fn point(&mut self, little: bool) -> Option<Point> {
        Some((self.coordinate(little)?, self.coordinate(little)?))
    }

    fn points(&mut self, little: bool) -> Option<Vec<Point>> {
        let count = self.number(little)? as usize;
        if count > self.bytes.len() / 16 {
            return None;
        }
        (0..count).map(|_| self.point(little)).collect()
    }

    fn rings(&mut self, little: bool) -> Option<Vec<Vec<Point>>> {
        let count = self.number(little)? as usize;
        if count > self.bytes.len() / 4 {
            return None;
        }
        (0..count).map(|_| self.points(little)).collect()
    }

    fn shape(&mut self, depth: usize) -> Option<Shape> {
        if depth > 32 {
            return None;
        }
        let little = match self.take::<1>()? {
            [0] => false,
            [1] => true,
            _ => return None,
        };
        let kind = self.number(little)?;
        Some(match kind {
            1 => Shape::Point(self.point(little)?),
            2 => Shape::Line(self.points(little)?),
            3 => Shape::Polygon(self.rings(little)?),
            4..=7 => {
                let count = self.number(little)? as usize;
                if count > self.bytes.len() / 5 {
                    return None;
                }
                let parts: Vec<Shape> = (0..count)
                    .map(|_| self.shape(depth + 1))
                    .collect::<Option<_>>()?;
                if kind == 7 {
                    return Some(Shape::Collection(parts));
                }
                multi(kind, parts)?
            }
            _ => return None,
        })
    }
}

/// The multi-shape numbered `kind` of `parts`, which must all be of its kind.
fn multi(kind: u32, parts: Vec<Shape>) -> Option<Shape> {
    Some(match kind {
        4 => Shape::Points(
            parts
                .into_iter()
                .map(|part| match part {
                    Shape::Point(point) => Some(point),
                    _ => None,
                })
                .collect::<Option<_>>()?,
        ),
        5 => Shape::Lines(
            parts
                .into_iter()
                .map(|part| match part {
                    Shape::Line(line) => Some(line),
                    _ => None,
                })
                .collect::<Option<_>>()?,
        ),
        _ => Shape::Polygons(
            parts
                .into_iter()
                .map(|part| match part {
                    Shape::Polygon(rings) => Some(rings),
                    _ => None,
                })
                .collect::<Option<_>>()?,
        ),
    })
}

impl Shape {
    fn kind(&self) -> u32 {
        match self {
            Self::Point(_) => 1,
            Self::Line(_) => 2,
            Self::Polygon(_) => 3,
            Self::Points(_) => 4,
            Self::Lines(_) => 5,
            Self::Polygons(_) => 6,
            Self::Collection(_) => 7,
        }
    }

    fn write(&self, out: &mut Vec<u8>) {
        fn point(out: &mut Vec<u8>, (x, y): Point) {
            out.extend(x.to_le_bytes());
            out.extend(y.to_le_bytes());
        }
        fn points(out: &mut Vec<u8>, line: &[Point]) {
            out.extend((line.len() as u32).to_le_bytes());
            line.iter().for_each(|p| point(out, *p));
        }
        out.push(1);
        out.extend(self.kind().to_le_bytes());
        match self {
            Self::Point(p) => point(out, *p),
            Self::Line(line) => points(out, line),
            Self::Polygon(rings) => {
                out.extend((rings.len() as u32).to_le_bytes());
                rings.iter().for_each(|ring| points(out, ring));
            }
            _ => {
                let parts = self.parts();
                out.extend((parts.len() as u32).to_le_bytes());
                parts.iter().for_each(|part| part.write(out));
            }
        }
    }

    /// The members of a multi-shape or collection; a single shape is itself.
    fn parts(&self) -> Vec<Shape> {
        match self {
            Self::Points(points) => points.iter().map(|p| Self::Point(*p)).collect(),
            Self::Lines(lines) => lines.iter().cloned().map(Self::Line).collect(),
            Self::Polygons(polygons) => polygons.iter().cloned().map(Self::Polygon).collect(),
            Self::Collection(parts) => parts.clone(),
            single => vec![single.clone()],
        }
    }

    /// Single shapes, collections taken apart.
    fn flat(&self) -> Vec<Shape> {
        match self {
            Self::Collection(parts) => parts.iter().flat_map(Self::flat).collect(),
            other => other.parts(),
        }
    }

    fn map(&self, f: &dyn Fn(Point) -> Point) -> Self {
        let line = |line: &Vec<Point>| line.iter().map(|p| f(*p)).collect::<Vec<_>>();
        let rings = |rings: &Vec<Vec<Point>>| rings.iter().map(line).collect::<Vec<_>>();
        match self {
            Self::Point(p) => Self::Point(f(*p)),
            Self::Line(points) => Self::Line(line(points)),
            Self::Polygon(r) => Self::Polygon(rings(r)),
            Self::Points(points) => Self::Points(line(points)),
            Self::Lines(lines) => Self::Lines(rings(lines)),
            Self::Polygons(polygons) => Self::Polygons(polygons.iter().map(rings).collect()),
            Self::Collection(parts) => Self::Collection(parts.iter().map(|p| p.map(f)).collect()),
        }
    }

    fn points(&self) -> Vec<Point> {
        match self {
            Self::Point(p) => vec![*p],
            Self::Line(points) | Self::Points(points) => points.clone(),
            Self::Polygon(rings) | Self::Lines(rings) => rings.concat(),
            Self::Polygons(polygons) => polygons.concat().concat(),
            Self::Collection(parts) => parts.iter().flat_map(Self::points).collect(),
        }
    }

    fn is_empty(&self) -> bool {
        matches!(self, Self::Collection(parts) if parts.iter().all(Self::is_empty))
    }

    /// 0 for points, 1 for lines, 2 for areas.
    fn dimension(&self) -> Option<i64> {
        self.flat()
            .iter()
            .map(|part| match part {
                Self::Point(_) => 0,
                Self::Line(_) => 1,
                _ => 2,
            })
            .max()
    }

    /// Least and greatest coordinates.
    fn bounds(&self) -> Option<(Point, Point)> {
        self.points().into_iter().fold(None, |bounds, (x, y)| {
            let ((x0, y0), (x1, y1)) = bounds.unwrap_or(((x, y), (x, y)));
            Some(((x0.min(x), y0.min(y)), (x1.max(x), y1.max(y))))
        })
    }

    /// Whether the parts have the points their kind needs.
    fn is_well_formed(&self) -> bool {
        let ring = |ring: &Vec<Point>| ring.len() >= 4 && ring.first() == ring.last();
        let polygon = |rings: &Vec<Vec<Point>>| !rings.is_empty() && rings.iter().all(ring);
        match self {
            Self::Point(_) => true,
            Self::Line(points) => points.len() >= 2,
            Self::Polygon(rings) => polygon(rings),
            Self::Points(points) => !points.is_empty(),
            Self::Lines(lines) => !lines.is_empty() && lines.iter().all(|line| line.len() >= 2),
            Self::Polygons(polygons) => !polygons.is_empty() && polygons.iter().all(polygon),
            Self::Collection(parts) => parts.iter().all(Self::is_well_formed),
        }
    }
}

/// The text of a coordinate, in MySQL's WKT notation.
///
/// MySQL's WKT writer gives my_gcvt 25 characters: the shorter layout wins,
/// except that tiny values stay fractional only while their whole fixed text
/// fits. A `SELECT` of a DOUBLE uses a different width and is not this.
fn number(value: f64) -> String {
    let value = if value == 0.0 { 0.0 } else { value };
    const WIDTH: i32 = 25;
    const MAX_DECPT_FOR_F_FORMAT: i32 = 15;
    let scientific = format!("{value:e}");
    let (mantissa, exponent) = scientific.split_once('e').unwrap_or((&scientific, "0"));
    let (sign, mantissa) = match mantissa.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", mantissa),
    };
    let exponent: i32 = exponent.parse().unwrap_or(0);
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let digits = digits.trim_end_matches('0');
    if digits.is_empty() {
        return "0".into();
    }
    let decpt = exponent + 1;
    let len = i32::try_from(digits.len()).unwrap_or(i32::MAX);
    let width = WIDTH - i32::from(!sign.is_empty());
    let exp_len =
        1 + i32::from(decpt >= 101 || decpt <= -99) + i32::from(decpt >= 11 || decpt <= -9);
    let fixed_len = if decpt <= 0 {
        len - decpt + 2
    } else if decpt < len {
        len + 1
    } else {
        decpt
    };
    let have_space = fixed_len <= width;
    let force_e = decpt <= 0 && width <= 2 - decpt && width >= 3 + exp_len;
    let fractional = (have_space
        || ((decpt <= width && (decpt >= -1 || (decpt == -2 && (len > 1 || !force_e))))
            && !force_e))
        && (!have_space
            || (decpt > -MAX_DECPT_FOR_F_FORMAT
                && (decpt <= MAX_DECPT_FOR_F_FORMAT || len > decpt)));
    if !fractional {
        let rest = &digits[1..];
        let dot = if rest.is_empty() { "" } else { "." };
        return format!("{sign}{}{dot}{rest}e{exponent}", &digits[..1]);
    }
    let body = if decpt <= 0 {
        format!("0.{}{digits}", "0".repeat(decpt.unsigned_abs() as usize))
    } else if i32::try_from(digits.len()).unwrap_or(i32::MAX) <= decpt {
        format!("{digits}{}", "0".repeat((decpt - len).max(0) as usize))
    } else {
        let (whole, rest) = digits.split_at(decpt as usize);
        format!("{whole}.{rest}")
    };
    format!("{sign}{body}")
}

/// The 32-gon Boost.Geometry draws around a point and MySQL returns, in the
/// counterclockwise order Boost's ring correction produces.
///
/// The directions are the correctly rounded cosines and sines of
/// `-k * 2*pi / 32` for the `k` Boost's decrementing angle reaches. They are
/// written here because C math libraries differ in the last bit at two of
/// these angles, and MySQL's WKT output is compared as text.
fn point_circle((x, y): Point, distance: f64) -> Vec<Point> {
    #[rustfmt::skip]
    #[allow(clippy::approx_constant, reason = "correctly rounded table values, kept verbatim")]
    const DIRECTIONS: [(f64, f64); 32] = [
        (1.0, 0.0),
        (0.9807852804032304, -0.19509032201612825),
        (0.9238795325112867, -0.3826834323650898),
        (0.8314696123025452, -0.5555702330196022),
        (0.7071067811865476, -0.7071067811865475),
        (0.5555702330196023, -0.8314696123025452),
        (0.38268343236508984, -0.9238795325112867),
        (0.19509032201612833, -0.9807852804032304),
        (6.123233995736766e-17, -1.0),
        (-0.1950903220161282, -0.9807852804032304),
        (-0.3826834323650897, -0.9238795325112867),
        (-0.555570233019602, -0.8314696123025455),
        (-0.7071067811865475, -0.7071067811865476),
        (-0.8314696123025453, -0.5555702330196022),
        (-0.9238795325112868, -0.38268343236508945),
        (-0.9807852804032305, -0.19509032201612772),
        (-1.0, 7.657137397853899e-16),
        (-0.9807852804032302, 0.19509032201612922),
        (-0.9238795325112863, 0.3826834323650909),
        (-0.8314696123025445, 0.5555702330196034),
        (-0.7071067811865464, 0.7071067811865487),
        (-0.5555702330196007, 0.8314696123025462),
        (-0.3826834323650879, 0.9238795325112875),
        (-0.19509032201612606, 0.9807852804032309),
        (2.4808382392282726e-15, 1.0),
        (0.1950903220161309, 0.9807852804032299),
        (0.38268343236509245, 0.9238795325112856),
        (0.5555702330196048, 0.8314696123025435),
        (0.7071067811865499, 0.7071067811865451),
        (0.8314696123025472, 0.5555702330195993),
        (0.9238795325112882, 0.3826834323650863),
        (0.9807852804032312, 0.19509032201612436),
    ];
    let at = |(cos, sin): (f64, f64)| (x + distance * cos, y + distance * sin);
    let first = at(DIRECTIONS[0]);
    let mut ring = Vec::with_capacity(DIRECTIONS.len() + 1);
    ring.push(first);
    for &direction in DIRECTIONS[1..].iter().rev() {
        ring.push(at(direction));
    }
    ring.push(first);
    ring
}

fn wkt(shape: &Shape, out: &mut String, named: bool) {
    fn line(points: &[Point], out: &mut String) {
        out.push('(');
        for (at, (x, y)) in points.iter().enumerate() {
            if at > 0 {
                out.push(',');
            }
            out.push_str(&format!("{} {}", number(*x), number(*y)));
        }
        out.push(')');
    }
    fn rings(rings: &[Vec<Point>], out: &mut String) {
        out.push('(');
        for (at, ring) in rings.iter().enumerate() {
            if at > 0 {
                out.push(',');
            }
            line(ring, out);
        }
        out.push(')');
    }
    if named {
        out.push_str(match shape {
            Shape::Point(_) => "POINT",
            Shape::Line(_) => "LINESTRING",
            Shape::Polygon(_) => "POLYGON",
            Shape::Points(_) => "MULTIPOINT",
            Shape::Lines(_) => "MULTILINESTRING",
            Shape::Polygons(_) => "MULTIPOLYGON",
            Shape::Collection(_) => "GEOMETRYCOLLECTION",
        });
    }
    match shape {
        Shape::Point(p) => line(&[*p], out),
        Shape::Line(points) => line(points, out),
        Shape::Polygon(r) | Shape::Lines(r) => rings(r, out),
        Shape::Points(points) => {
            out.push('(');
            for (at, p) in points.iter().enumerate() {
                if at > 0 {
                    out.push(',');
                }
                line(&[*p], out);
            }
            out.push(')');
        }
        Shape::Polygons(polygons) => {
            out.push('(');
            for (at, polygon) in polygons.iter().enumerate() {
                if at > 0 {
                    out.push(',');
                }
                rings(polygon, out);
            }
            out.push(')');
        }
        Shape::Collection(parts) if parts.is_empty() => out.push_str(" EMPTY"),
        Shape::Collection(parts) => {
            out.push('(');
            for (at, part) in parts.iter().enumerate() {
                if at > 0 {
                    out.push(',');
                }
                wkt(part, out, true);
            }
            out.push(')');
        }
    }
}

struct Wkt<'a> {
    rest: &'a str,
}

impl Wkt<'_> {
    fn eat(&mut self, token: char) -> bool {
        self.rest = self.rest.trim_start();
        match self.rest.strip_prefix(token) {
            Some(rest) => {
                self.rest = rest;
                true
            }
            None => false,
        }
    }

    fn word(&mut self) -> String {
        self.rest = self.rest.trim_start();
        let len = self
            .rest
            .find(|c: char| !c.is_ascii_alphabetic())
            .unwrap_or(self.rest.len());
        let word = self.rest[..len].to_ascii_uppercase();
        self.rest = &self.rest[len..];
        word
    }

    fn number(&mut self) -> Option<f64> {
        self.rest = self.rest.trim_start();
        let len = self
            .rest
            .find(|c: char| !(c.is_ascii_digit() || matches!(c, '+' | '-' | '.' | 'e' | 'E')))
            .unwrap_or(self.rest.len());
        let value: f64 = self.rest[..len].parse().ok()?;
        self.rest = &self.rest[len..];
        value.is_finite().then_some(value)
    }

    fn point(&mut self) -> Option<Point> {
        Some((self.number()?, self.number()?))
    }

    fn list<T>(&mut self, mut item: impl FnMut(&mut Self) -> Option<T>) -> Option<Vec<T>> {
        if !self.eat('(') {
            return None;
        }
        let mut out = vec![item(self)?];
        while self.eat(',') {
            out.push(item(self)?);
        }
        self.eat(')').then_some(out)
    }

    fn line(&mut self) -> Option<Vec<Point>> {
        self.list(Self::point)
    }

    fn rings(&mut self) -> Option<Vec<Vec<Point>>> {
        self.list(Self::line)
    }

    fn shape(&mut self) -> Option<Shape> {
        Some(match self.word().as_str() {
            "POINT" => {
                let mut points = self.line()?;
                if points.len() != 1 {
                    return None;
                }
                Shape::Point(points.remove(0))
            }
            "LINESTRING" => Shape::Line(self.line()?),
            "POLYGON" => Shape::Polygon(self.rings()?),
            "MULTIPOINT" => Shape::Points(self.list(|this| {
                if this.eat('(') {
                    let point = this.point()?;
                    return this.eat(')').then_some(point);
                }
                this.point()
            })?),
            "MULTILINESTRING" => Shape::Lines(self.rings()?),
            "MULTIPOLYGON" => Shape::Polygons(self.list(Self::rings)?),
            "GEOMETRYCOLLECTION" | "GEOMCOLLECTION" => {
                let before = self.rest;
                if self.word() == "EMPTY" {
                    return Some(Shape::Collection(Vec::new()));
                }
                self.rest = before;
                if self.eat('(') {
                    if self.eat(')') {
                        return Some(Shape::Collection(Vec::new()));
                    }
                    self.rest = before;
                }
                Shape::Collection(self.list(Self::shape)?)
            }
            _ => return None,
        })
    }
}

impl Geometry {
    pub(super) fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let (srid, body) = bytes.split_first_chunk::<4>()?;
        let mut reader = Wkb { bytes: body };
        let shape = reader.shape(0)?;
        (reader.bytes.is_empty() && shape.is_well_formed()).then_some(Self {
            srid: u32::from_le_bytes(*srid),
            shape,
        })
    }

    fn to_value(&self) -> Value {
        let mut out = self.srid.to_le_bytes().to_vec();
        self.shape.write(&mut out);
        Value::Bytes(out)
    }

    /// Latitude first, for text in a system that is written so.
    fn in_axis_order(&self, swap: bool) -> Shape {
        if swap {
            self.shape.map(&|(x, y)| (y, x))
        } else {
            self.shape.clone()
        }
    }
}

fn is_geographic(srid: u32) -> bool {
    srid == 4326
}

fn known_srid(srid: i128) -> Result<u32> {
    match u32::try_from(srid) {
        Ok(srid) if srid == 0 || is_geographic(srid) => Ok(srid),
        Ok(srid) => Err(error(
            3548,
            format!("There's no spatial reference system with SRID {srid}."),
        )),
        Err(_) => Err(error(1690, "SRID value is out of range in 'st_srid'")),
    }
}

/// Whether the coordinates of text and bytes are swapped, from the SRID and
/// an `axis-order` option.
fn swaps(args: &Args<'_>, at: usize, srid: u32, name: &str) -> Result<Option<bool>> {
    if args.len() <= at {
        return Ok(Some(is_geographic(srid)));
    }
    let Some(options) = args.text(at)? else {
        return Ok(None);
    };
    let invalid = || {
        error(
            3559,
            format!("Invalid options to function {name}: '{}'", shown(&options)),
        )
    };
    let mut swap = is_geographic(srid);
    for option in options
        .split(',')
        .filter(|option| !option.trim().is_empty())
    {
        let (key, value) = option.split_once('=').ok_or_else(invalid)?;
        if !key.trim().eq_ignore_ascii_case("axis-order") {
            return Err(error(
                3560,
                format!("Invalid option key '{}' in function {name}.", key.trim()),
            ));
        }
        swap = match value.trim().to_ascii_lowercase().as_str() {
            "long-lat" => false,
            "lat-long" => is_geographic(srid),
            "srid-defined" => is_geographic(srid),
            other => {
                return Err(error(
                    3561,
                    format!(
                        "Invalid value '{other}' for option 'axis-order' in function '{name}'."
                    ),
                ));
            }
        };
    }
    Ok(Some(swap))
}

fn check_range(geometry: &Geometry, name: &str) -> Result<()> {
    if !is_geographic(geometry.srid) {
        return Ok(());
    }
    for (longitude, latitude) in geometry.shape.points() {
        if !(longitude > -180.0 && longitude <= 180.0) {
            return Err(error(
                3616,
                format!(
                    "Longitude {longitude:.6} is out of range in function {name}. It must be within (-180.000000, 180.000000]."
                ),
            ));
        }
        if !(-90.0..=90.0).contains(&latitude) {
            return Err(error(
                3617,
                format!(
                    "Latitude {latitude:.6} is out of range in function {name}. It must be within [-90.000000, 90.000000]."
                ),
            ));
        }
    }
    Ok(())
}

/// Refuse a value a column of `shape` and `srid` does not take.
pub(super) fn check_stored(
    value: &Value,
    shape: GeometryShape,
    srid: Option<u32>,
    column: &str,
) -> Result<()> {
    let refused = || {
        error(
            1416,
            "Cannot get geometry object from data you send to the GEOMETRY field",
        )
    };
    let Value::Bytes(bytes) = value else {
        return Err(refused());
    };
    let geometry = Geometry::from_bytes(bytes).ok_or_else(refused)?;
    if shape != GeometryShape::Any && geometry.shape.kind() != shape.wkb_type() {
        return Err(refused());
    }
    match srid {
        Some(srid) if srid != geometry.srid => Err(error(
            3643,
            format!(
                "The SRID of the geometry does not match the SRID of the column '{column}'. The SRID of the geometry is {}, but the SRID of the column is {srid}. Consider changing the SRID of the geometry or the SRID property of the column.",
                geometry.srid
            ),
        )),
        _ => Ok(()),
    }
}

// ---------------------------------------------------------------------------
// Measures on the plane
// ---------------------------------------------------------------------------

fn cross(o: Point, a: Point, b: Point) -> f64 {
    (a.0 - o.0) * (b.1 - o.1) - (a.1 - o.1) * (b.0 - o.0)
}

fn on_segment(p: Point, a: Point, b: Point) -> bool {
    cross(a, b, p) == 0.0
        && p.0 >= a.0.min(b.0)
        && p.0 <= a.0.max(b.0)
        && p.1 >= a.1.min(b.1)
        && p.1 <= a.1.max(b.1)
}

fn segments_meet(a: Point, b: Point, c: Point, d: Point) -> bool {
    let (d1, d2) = (cross(c, d, a), cross(c, d, b));
    let (d3, d4) = (cross(a, b, c), cross(a, b, d));
    (d1 > 0.0 && d2 < 0.0 || d1 < 0.0 && d2 > 0.0) && (d3 > 0.0 && d4 < 0.0 || d3 < 0.0 && d4 > 0.0)
        || on_segment(a, c, d)
        || on_segment(b, c, d)
        || on_segment(c, a, b)
        || on_segment(d, a, b)
}

/// Where a point lies: 1 inside, 0 on the boundary, -1 outside.
fn place_in_ring(p: Point, ring: &[Point]) -> i8 {
    let mut inside = false;
    for pair in ring.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        if on_segment(p, a, b) {
            return 0;
        }
        if (a.1 > p.1) != (b.1 > p.1) && p.0 < (b.0 - a.0) * (p.1 - a.1) / (b.1 - a.1) + a.0 {
            inside = !inside;
        }
    }
    if inside { 1 } else { -1 }
}

fn place_in_polygon(p: Point, rings: &[Vec<Point>]) -> i8 {
    let outer = place_in_ring(p, &rings[0]);
    if outer <= 0 {
        return outer;
    }
    for hole in &rings[1..] {
        match place_in_ring(p, hole) {
            0 => return 0,
            1 => return -1,
            _ => {}
        }
    }
    1
}

fn place(p: Point, shape: &Shape) -> i8 {
    match shape {
        Shape::Point(q) => {
            if p == *q {
                1
            } else {
                -1
            }
        }
        Shape::Line(line) => {
            if !line.windows(2).any(|s| on_segment(p, s[0], s[1])) {
                return -1;
            }
            let closed = line.first() == line.last();
            i8::from(closed || Some(&p) != line.first() && Some(&p) != line.last())
        }
        Shape::Polygon(rings) => place_in_polygon(p, rings),
        other => {
            let places: Vec<i8> = other.flat().iter().map(|part| place(p, part)).collect();
            // The shared end of two lines is inside them.
            if places.iter().filter(|place| **place == 0).count() % 2 == 0
                && places.contains(&0)
                && matches!(other, Shape::Lines(_))
            {
                return 1;
            }
            places.into_iter().max().unwrap_or(-1)
        }
    }
}

fn segments(shape: &Shape) -> Vec<(Point, Point)> {
    shape
        .flat()
        .iter()
        .flat_map(|part| match part {
            Shape::Line(line) => line.windows(2).map(|s| (s[0], s[1])).collect::<Vec<_>>(),
            Shape::Polygon(rings) => rings
                .iter()
                .flat_map(|ring| ring.windows(2).map(|s| (s[0], s[1])))
                .collect(),
            _ => Vec::new(),
        })
        .collect()
}

/// Points that witness how two shapes lie: the vertices, the crossings, and
/// the middles between neighbours of both along every segment, so that every
/// piece of a boundary is represented.
fn witnesses(a: &Shape, b: &Shape) -> Vec<Point> {
    let mut out = a.points();
    let others = segments(b);
    let corners = b.points();
    for (p, q) in segments(a) {
        let mut along = vec![0.0, 1.0];
        let length = (q.0 - p.0).powi(2) + (q.1 - p.1).powi(2);
        if length == 0.0 {
            continue;
        }
        for (c, d) in &others {
            let denominator = (q.0 - p.0) * (d.1 - c.1) - (q.1 - p.1) * (d.0 - c.0);
            if denominator != 0.0 {
                let t = ((c.0 - p.0) * (d.1 - c.1) - (c.1 - p.1) * (d.0 - c.0)) / denominator;
                let u = ((c.0 - p.0) * (q.1 - p.1) - (c.1 - p.1) * (q.0 - p.0)) / denominator;
                if (0.0..=1.0).contains(&t) && (0.0..=1.0).contains(&u) {
                    along.push(t);
                    out.push((p.0 + t * (q.0 - p.0), p.1 + t * (q.1 - p.1)));
                }
            }
        }
        for c in &corners {
            if on_segment(*c, p, q) {
                along.push(((c.0 - p.0) * (q.0 - p.0) + (c.1 - p.1) * (q.1 - p.1)) / length);
            }
        }
        along.sort_by(f64::total_cmp);
        for pair in along.windows(2) {
            if pair[1] > pair[0] {
                let t = f64::midpoint(pair[0], pair[1]);
                out.push((p.0 + t * (q.0 - p.0), p.1 + t * (q.1 - p.1)));
            }
        }
    }
    out
}

/// A point inside a polygon, away from its boundary.
fn interior_point(rings: &[Vec<Point>]) -> Option<Point> {
    let mut heights: Vec<f64> = rings.concat().iter().map(|p| p.1).collect();
    heights.sort_by(f64::total_cmp);
    heights.dedup();
    for pair in heights.windows(2) {
        let y = f64::midpoint(pair[0], pair[1]);
        let mut crossings: Vec<f64> = rings
            .iter()
            .flat_map(|ring| ring.windows(2))
            .filter(|s| (s[0].1 > y) != (s[1].1 > y))
            .map(|s| (s[1].0 - s[0].0) * (y - s[0].1) / (s[1].1 - s[0].1) + s[0].0)
            .collect();
        crossings.sort_by(f64::total_cmp);
        for pair in crossings.windows(2) {
            let point = (f64::midpoint(pair[0], pair[1]), y);
            if place_in_polygon(point, rings) == 1 {
                return Some(point);
            }
        }
    }
    None
}

/// What parts of two shapes meet: interiors, anything, and what of each lies
/// outside the other.
struct Meeting {
    interiors: bool,
    any: bool,
    a_outside: bool,
    b_outside: bool,
    /// The interiors meet along a line or in an area.
    along: bool,
}

fn meeting(a: &Shape, b: &Shape) -> Meeting {
    let mut meeting = Meeting {
        interiors: false,
        any: false,
        a_outside: false,
        b_outside: false,
        along: false,
    };
    let inner: Vec<Point> = [a, b]
        .iter()
        .flat_map(|shape| shape.flat())
        .filter_map(|part| match part {
            Shape::Polygon(rings) => interior_point(&rings),
            _ => None,
        })
        .collect();
    let areas = a.dimension() == Some(2) && b.dimension() == Some(2);
    for p in witnesses(a, b)
        .into_iter()
        .chain(witnesses(b, a))
        .chain(inner)
    {
        let (in_a, in_b) = (place(p, a), place(p, b));
        meeting.any |= in_a >= 0 && in_b >= 0;
        // Around a boundary point of one area lie points inside it, and near
        // enough they are inside the other area too.
        if areas && in_a + in_b == 1 {
            meeting.interiors = true;
            meeting.along = true;
        }
        if in_a == 1 && in_b == 1 {
            meeting.interiors = true;
            if areas {
                meeting.along = true;
            }
        }
        meeting.a_outside |= in_a >= 0 && in_b < 0;
        meeting.b_outside |= in_b >= 0 && in_a < 0;
    }
    meeting.along |= segments(a).iter().any(|(p, q)| {
        segments(b)
            .iter()
            .any(|(r, s)| positive_overlap((*p, *q), (*r, *s)))
    });
    meeting.any |= meeting.interiors
        || segments(a).iter().any(|(p, q)| {
            segments(b)
                .iter()
                .any(|(r, s)| segments_meet(*p, *q, *r, *s))
        });
    meeting
}

/// Whether two collinear segments share a positive length.
fn positive_overlap(a: (Point, Point), b: (Point, Point)) -> bool {
    let (p, q) = a;
    let (c, d) = b;
    let (dx, dy) = (q.0 - p.0, q.1 - p.1);
    let length = dx * dx + dy * dy;
    if length == 0.0
        || dx * (c.1 - p.1) - dy * (c.0 - p.0) != 0.0
        || dx * (d.1 - p.1) - dy * (d.0 - p.0) != 0.0
    {
        return false;
    }
    let t = |point: Point| ((point.0 - p.0) * dx + (point.1 - p.1) * dy) / length;
    let (t0, t1) = (t(c).min(t(d)), t(c).max(t(d)));
    let (low, high) = (t0.max(0.0), t1.min(1.0));
    high > low
}

fn relates(relation: Relation, a: &Shape, b: &Shape) -> Option<bool> {
    let (da, db) = (a.dimension()?, b.dimension()?);
    let m = meeting(a, b);
    Some(match relation {
        Relation::Intersects => m.any,
        Relation::Disjoint => !m.any,
        Relation::Contains => m.interiors && !m.b_outside,
        Relation::Within => m.interiors && !m.a_outside,
        Relation::Covers => m.any && !m.b_outside,
        Relation::CoveredBy => m.any && !m.a_outside,
        Relation::Equals => m.any && !m.a_outside && !m.b_outside,
        Relation::Touches => {
            if da == 0 && db == 0 {
                return None;
            }
            m.any && !m.interiors
        }
        Relation::Overlaps => {
            if da != db {
                return None;
            }
            m.interiors && m.a_outside && m.b_outside && (da != 1 || m.along)
        }
        Relation::Crosses => {
            if da == 2 || db == 0 {
                return None;
            }
            if da == 1 && db == 1 {
                m.interiors && !m.along
            } else {
                m.interiors && m.a_outside
            }
        }
    })
}

/// The rectangle of a shape as a shape of its own dimension.
fn rectangle((a, b): (Point, Point)) -> Shape {
    if a == b {
        Shape::Point(a)
    } else if a.0 == b.0 || a.1 == b.1 {
        Shape::Line(vec![a, b])
    } else {
        Shape::Polygon(vec![vec![a, (b.0, a.1), b, (a.0, b.1), a]])
    }
}

fn mbr_relates(relation: Relation, a: (Point, Point), b: (Point, Point)) -> bool {
    let ((ax0, ay0), (ax1, ay1)) = a;
    let ((bx0, by0), (bx1, by1)) = b;
    let covers = |((x0, y0), (x1, y1)): (Point, Point), ((u0, v0), (u1, v1)): (Point, Point)| {
        x0 <= u0 && y0 <= v0 && x1 >= u1 && y1 >= v1
    };
    let meets = ax0 <= bx1 && bx0 <= ax1 && ay0 <= by1 && by0 <= ay1;
    match relation {
        Relation::Equals => a == b,
        Relation::Intersects => meets,
        Relation::Disjoint => !meets,
        Relation::Covers => covers(a, b),
        Relation::CoveredBy => covers(b, a),
        _ => relates(relation, &rectangle(a), &rectangle(b)).unwrap_or(false),
    }
}

fn ring_area(ring: &[Point]) -> f64 {
    ring.windows(2)
        .map(|s| s[0].0 * s[1].1 - s[1].0 * s[0].1)
        .sum::<f64>()
        / 2.0
}

fn polygon_area(rings: &[Vec<Point>]) -> f64 {
    rings[0..1].iter().map(|r| ring_area(r).abs()).sum::<f64>()
        - rings[1..].iter().map(|r| ring_area(r).abs()).sum::<f64>()
}

fn centroid(shape: &Shape) -> Option<Point> {
    let dimension = shape.dimension()?;
    let (mut weight, mut x, mut y) = (0.0, 0.0, 0.0);
    let mut add = |w: f64, p: Point| {
        weight += w;
        x += w * p.0;
        y += w * p.1;
    };
    for part in shape.flat() {
        match part {
            Shape::Point(p) if dimension == 0 => add(1.0, p),
            Shape::Line(line) if dimension == 1 => {
                for s in line.windows(2) {
                    let length = (s[1].0 - s[0].0).hypot(s[1].1 - s[0].1);
                    add(
                        length,
                        (f64::midpoint(s[0].0, s[1].0), f64::midpoint(s[0].1, s[1].1)),
                    );
                }
            }
            Shape::Polygon(rings) if dimension == 2 => {
                for (at, ring) in rings.iter().enumerate() {
                    let sign = if at == 0 { 1.0 } else { -1.0 } * ring_area(ring).signum();
                    for s in ring.windows(2) {
                        let w = s[0].0 * s[1].1 - s[1].0 * s[0].1;
                        add(
                            sign * w / 2.0,
                            ((s[0].0 + s[1].0) / 3.0, (s[0].1 + s[1].1) / 3.0),
                        );
                    }
                }
            }
            _ => {}
        }
    }
    if weight == 0.0 {
        return shape.points().first().copied();
    }
    Some((x / weight, y / weight))
}

fn point_distance(a: Point, b: Point) -> f64 {
    (a.0 - b.0).hypot(a.1 - b.1)
}

fn segment_distance(p: Point, (a, b): (Point, Point)) -> f64 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let length = dx * dx + dy * dy;
    if length == 0.0 {
        return point_distance(p, a);
    }
    let t = (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / length).clamp(0.0, 1.0);
    point_distance(p, (a.0 + t * dx, a.1 + t * dy))
}

fn distance(a: &Shape, b: &Shape) -> f64 {
    if meeting(a, b).any {
        return 0.0;
    }
    let mut best = f64::INFINITY;
    for (x, y) in [(a, b), (b, a)] {
        let others = segments(y);
        for p in x.points() {
            for segment in &others {
                best = best.min(segment_distance(p, *segment));
            }
            for q in y.points() {
                best = best.min(point_distance(p, q));
            }
        }
    }
    best
}

fn convex_hull(mut points: Vec<Point>) -> Shape {
    points.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)));
    points.dedup();
    match points.len() {
        1 => return Shape::Point(points[0]),
        2 => return Shape::Line(points),
        _ => {}
    }
    let half = |points: &mut dyn Iterator<Item = Point>| {
        let mut hull: Vec<Point> = Vec::new();
        for p in points {
            while hull.len() >= 2 && cross(hull[hull.len() - 2], hull[hull.len() - 1], p) <= 0.0 {
                hull.pop();
            }
            hull.push(p);
        }
        hull.pop();
        hull
    };
    let mut hull = half(&mut points.iter().copied());
    hull.extend(half(&mut points.iter().rev().copied()));
    if hull.len() < 3 {
        return Shape::Line(hull);
    }
    // MySQL starts at the leftmost point and goes round clockwise.
    let first = hull[0];
    let mut ring = vec![first];
    ring.extend(hull[1..].iter().rev());
    ring.push(first);
    ring.reverse();
    Shape::Polygon(vec![ring])
}

/// Douglas and Peucker's simplification.
fn simplify(line: &[Point], limit: f64) -> Vec<Point> {
    if line.len() < 3 {
        return line.to_vec();
    }
    let ends = (line[0], line[line.len() - 1]);
    let (at, far) = line[1..line.len() - 1]
        .iter()
        .enumerate()
        .map(|(at, p)| (at + 1, segment_distance(*p, ends)))
        .fold(
            (0, -1.0),
            |best, next| if next.1 > best.1 { next } else { best },
        );
    if far <= limit {
        return vec![ends.0, ends.1];
    }
    let mut out = simplify(&line[..=at], limit);
    out.pop();
    out.extend(simplify(&line[at..], limit));
    out
}

fn is_simple(shape: &Shape) -> bool {
    match shape {
        Shape::Points(points) => points
            .iter()
            .enumerate()
            .all(|(at, p)| !points[..at].contains(p)),
        Shape::Line(line) => {
            let segments: Vec<(Point, Point)> = line.windows(2).map(|s| (s[0], s[1])).collect();
            let closed = line.first() == line.last();
            for (i, a) in segments.iter().enumerate() {
                for (j, b) in segments.iter().enumerate().skip(i + 1) {
                    let neighbours = j == i + 1 || closed && i == 0 && j == segments.len() - 1;
                    let meet = segments_meet(a.0, a.1, b.0, b.1);
                    if neighbours {
                        // Neighbours share their end alone.
                        let shared = if j == i + 1 { a.1 } else { a.0 };
                        let others = if j == i + 1 { (a.0, b.1) } else { (a.1, b.0) };
                        if others.0 != shared && on_segment(others.0, b.0, b.1)
                            || others.1 != shared && on_segment(others.1, a.0, a.1)
                        {
                            return false;
                        }
                    } else if meet {
                        return false;
                    }
                }
            }
            true
        }
        Shape::Lines(_) | Shape::Collection(_) => shape.parts().iter().all(is_simple),
        _ => true,
    }
}

fn is_valid(shape: &Shape) -> bool {
    match shape {
        Shape::Line(line) => line.iter().any(|p| *p != line[0]),
        Shape::Polygon(rings) => {
            rings
                .iter()
                .all(|ring| is_simple(&Shape::Line(ring.clone())) && ring_area(ring) != 0.0)
                && rings[1..].iter().all(|hole| {
                    hole.iter().all(|p| place_in_ring(*p, &rings[0]) >= 0)
                        && !hole.iter().all(|p| place_in_ring(*p, &rings[0]) == 0)
                })
        }
        Shape::Polygons(polygons) => {
            let parts = shape.parts();
            parts.iter().all(is_valid)
                && (0..polygons.len())
                    .all(|i| (0..i).all(|j| !meeting(&parts[i], &parts[j]).interiors))
        }
        Shape::Lines(_) | Shape::Collection(_) => shape.parts().iter().all(is_valid),
        _ => true,
    }
}

// ---------------------------------------------------------------------------
// Measures on the sphere and the ellipsoid
// ---------------------------------------------------------------------------

const WGS84_A: f64 = 6_378_137.0;
const WGS84_F: f64 = 1.0 / 298.257_223_563;

/// Distance over a sphere between points in degrees.
fn haversine(a: Point, b: Point, radius: f64) -> f64 {
    let (lon1, lat1) = (a.0.to_radians(), a.1.to_radians());
    let (lon2, lat2) = (b.0.to_radians(), b.1.to_radians());
    let s = ((lat2 - lat1) / 2.0).sin().powi(2)
        + lat1.cos() * lat2.cos() * ((lon2 - lon1) / 2.0).sin().powi(2);
    2.0 * radius * s.sqrt().min(1.0).asin()
}

/// Geodesic distance on the WGS 84 ellipsoid by Andoyer's formula, as MySQL
/// computes it.
fn geodesic(a: Point, b: Point) -> f64 {
    if a == b {
        return 0.0;
    }
    let (lat1, lat2) = (a.1.to_radians(), b.1.to_radians());
    let dlon = (b.0 - a.0).to_radians();
    let cos_d = (lat1.sin() * lat2.sin() + lat1.cos() * lat2.cos() * dlon.cos()).clamp(-1.0, 1.0);
    let d = cos_d.acos();
    let sin_d = d.sin();
    let k = (lat1.sin() - lat2.sin()).powi(2);
    let l = (lat1.sin() + lat2.sin()).powi(2);
    let h = if cos_d >= 1.0 {
        0.0
    } else {
        (d + 3.0 * sin_d) / (1.0 - cos_d)
    };
    let g = if cos_d <= -1.0 {
        0.0
    } else {
        (d - 3.0 * sin_d) / (1.0 + cos_d)
    };
    let dd = -(WGS84_F / 4.0) * (h * k + g * l);
    WGS84_A * (d + dd)
}

fn line_length(line: &[Point], srid: u32) -> f64 {
    line.windows(2)
        .map(|s| {
            if is_geographic(srid) {
                geodesic(s[0], s[1])
            } else {
                point_distance(s[0], s[1])
            }
        })
        .sum()
}

// ---------------------------------------------------------------------------
// GeoJSON and geohash
// ---------------------------------------------------------------------------

fn to_geojson(shape: &Shape, digits: Option<i32>) -> Json {
    let coordinate = |value: f64| {
        let value = match digits {
            Some(digits) => {
                let unit = 10f64.powi(digits);
                let scaled = value * unit;
                if scaled.is_finite() {
                    scaled.round() / unit
                } else {
                    value
                }
            }
            None => value,
        };
        Json::Double(value)
    };
    let point = |p: &Point| Json::Array(vec![coordinate(p.0), coordinate(p.1)]);
    let line = |line: &Vec<Point>| Json::Array(line.iter().map(point).collect());
    let rings = |rings: &Vec<Vec<Point>>| Json::Array(rings.iter().map(line).collect());
    let (kind, coordinates) = match shape {
        Shape::Point(p) => ("Point", point(p)),
        Shape::Line(points) => ("LineString", line(points)),
        Shape::Polygon(r) => ("Polygon", rings(r)),
        Shape::Points(points) => ("MultiPoint", line(points)),
        Shape::Lines(lines) => ("MultiLineString", rings(lines)),
        Shape::Polygons(polygons) => (
            "MultiPolygon",
            Json::Array(polygons.iter().map(rings).collect()),
        ),
        Shape::Collection(parts) => {
            return Json::object(vec![
                ("type".into(), Json::Str("GeometryCollection".into())),
                (
                    "geometries".into(),
                    Json::Array(parts.iter().map(|p| to_geojson(p, digits)).collect()),
                ),
            ]);
        }
    };
    Json::object(vec![
        ("type".into(), Json::Str(kind.into())),
        ("coordinates".into(), coordinates),
    ])
}

fn from_geojson(json: &Json) -> Option<Shape> {
    let Json::Object(members) = json else {
        return None;
    };
    let Some(Json::Str(kind)) = member(members, "type") else {
        return None;
    };
    fn coordinate(json: &Json) -> Option<f64> {
        Some(match json {
            Json::Int(v) => *v as f64,
            Json::UInt(v) => *v as f64,
            Json::Double(v) => *v,
            Json::Decimal(v, _) => v.to_f64(),
            _ => return None,
        })
    }
    fn point(json: &Json) -> Option<Point> {
        match json {
            Json::Array(items) if items.len() >= 2 => {
                Some((coordinate(&items[0])?, coordinate(&items[1])?))
            }
            _ => None,
        }
    }
    fn many<T>(json: &Json, read: fn(&Json) -> Option<T>) -> Option<Vec<T>> {
        match json {
            Json::Array(items) => items.iter().map(read).collect(),
            _ => None,
        }
    }
    fn line(json: &Json) -> Option<Vec<Point>> {
        many(json, point)
    }
    fn rings(json: &Json) -> Option<Vec<Vec<Point>>> {
        many(json, line)
    }
    let at = || member(members, "coordinates");
    let shape = match kind.to_ascii_lowercase().as_str() {
        "point" => Shape::Point(point(at()?)?),
        "linestring" => Shape::Line(line(at()?)?),
        "polygon" => Shape::Polygon(rings(at()?)?),
        "multipoint" => Shape::Points(line(at()?)?),
        "multilinestring" => Shape::Lines(rings(at()?)?),
        "multipolygon" => Shape::Polygons(many(at()?, rings)?),
        "geometrycollection" => {
            Shape::Collection(many(member(members, "geometries")?, from_geojson)?)
        }
        "feature" => from_geojson(member(members, "geometry")?)?,
        "featurecollection" => Shape::Collection(many(member(members, "features")?, from_geojson)?),
        _ => return None,
    };
    shape.is_well_formed().then_some(shape)
}

const GEOHASH: &[u8; 32] = b"0123456789bcdefghjkmnpqrstuvwxyz";

fn geohash(longitude: f64, latitude: f64, len: usize) -> String {
    let (mut west, mut east, mut south, mut north) = (-180.0, 180.0, -90.0, 90.0);
    let mut out = String::new();
    let mut even = true;
    for _ in 0..len {
        let mut digit = 0;
        for _ in 0..5 {
            let (low, high, value): (&mut f64, &mut f64, f64) = if even {
                (&mut west, &mut east, longitude)
            } else {
                (&mut south, &mut north, latitude)
            };
            let middle = f64::midpoint(*low, *high);
            digit <<= 1;
            if value < middle {
                *high = middle;
            } else {
                digit |= 1;
                *low = middle;
            }
            even = !even;
        }
        out.push(char::from(GEOHASH[digit]));
        if longitude == f64::midpoint(west, east) && latitude == f64::midpoint(south, north) {
            break;
        }
    }
    out
}

/// The cell of a geohash: its ranges of longitude and latitude.
fn geohash_cell(text: &str) -> Option<((f64, f64), (f64, f64))> {
    let (mut longitude, mut latitude) = ((-180.0, 180.0), (-90.0, 90.0));
    let mut even = true;
    if text.is_empty() {
        return None;
    }
    for c in text.bytes() {
        let digit = GEOHASH
            .iter()
            .position(|known| *known == c.to_ascii_lowercase())?;
        for bit in (0..5).rev() {
            let range: &mut (f64, f64) = if even { &mut longitude } else { &mut latitude };
            let middle = f64::midpoint(range.0, range.1);
            if digit >> bit & 1 == 1 {
                range.0 = middle;
            } else {
                range.1 = middle;
            }
            even = !even;
        }
    }
    Some((longitude, latitude))
}

/// The shortest number within a cell.
fn rounded_into((low, high): (f64, f64)) -> f64 {
    let middle = f64::midpoint(low, high);
    for digits in 0..=17 {
        let unit = 10f64.powi(digits);
        let value = (middle * unit).round() / unit;
        if (low..=high).contains(&value) {
            return value + 0.0;
        }
    }
    middle
}

// ---------------------------------------------------------------------------
// Calls
// ---------------------------------------------------------------------------

fn geometry(args: &Args<'_>, at: usize, name: &str) -> Result<Option<Geometry>> {
    match args.value(at)? {
        Value::Null => Ok(None),
        Value::Bytes(bytes) => Geometry::from_bytes(&bytes)
            .map(Some)
            .ok_or_else(|| invalid_data(name)),
        _ => Err(invalid_data(name)),
    }
}

fn build(args: &Args<'_>, name: &str, join: fn(Vec<Shape>) -> Option<Shape>) -> Result<Value> {
    let mut parts = Vec::new();
    for at in 0..args.len() {
        match geometry(args, at, name)? {
            Some(part) => parts.push(part.shape),
            None => return Ok(Value::Null),
        }
    }
    let shape = join(parts)
        .filter(Shape::is_well_formed)
        .ok_or_else(|| invalid_data(name))?;
    Ok(Geometry { srid: 0, shape }.to_value())
}

/// The wrong kind of shape for a function.
fn unexpected(shape: &Shape, name: &str) -> DbError {
    let found = match shape {
        Shape::Point(_) => "POINT",
        Shape::Line(_) => "LINESTRING",
        Shape::Polygon(_) => "POLYGON",
        Shape::Points(_) => "MULTIPOINT",
        Shape::Lines(_) => "MULTILINESTRING",
        Shape::Polygons(_) => "MULTIPOLYGON",
        Shape::Collection(_) => "GEOMCOLLECTION",
    };
    error(
        3516,
        format!("{found} value is a geometry of unexpected type in {name}."),
    )
}

fn not_planar(name: &str, geometry: &Geometry) -> DbError {
    let _ = geometry;
    error(
        3618,
        format!("{name} has not been implemented for geographic spatial reference systems."),
    )
}

#[allow(clippy::too_many_lines)]
pub(super) fn call(geo: Geo, args: &Args<'_>) -> Result<Value> {
    use Geo::*;
    let name = name_of(geo);
    let name = name.as_str();
    let float = |value: f64| Ok(Value::Float64(value));
    let shape_value = |srid: u32, shape: Shape| Geometry { srid, shape }.to_value();
    // Constructors, which take no geometry first.
    match geo {
        FromText(_) | FromWkb(_) => {
            let srid = if args.len() > 1 {
                match args.int(1)? {
                    Some(srid) => known_srid(srid)?,
                    None => return Ok(Value::Null),
                }
            } else {
                0
            };
            let shape = if matches!(geo, FromText(_)) {
                let Some(text) = args.text(0)? else {
                    return Ok(Value::Null);
                };
                let mut reader = Wkt { rest: &text };
                let shape = reader.shape();
                shape.filter(|_| reader.rest.trim().is_empty())
            } else {
                let value = args.value(0)?;
                if value.is_null() {
                    return Ok(Value::Null);
                }
                if args.ty(0).class == Class::Geometry {
                    return Ok(value);
                }
                let bytes = args.bytes(0)?.unwrap_or_default();
                let mut reader = Wkb { bytes: &bytes };
                let shape = reader.shape(0);
                shape.filter(|_| reader.bytes.is_empty())
            };
            let Some(swap) = swaps(args, 2, srid, name)? else {
                return Ok(Value::Null);
            };
            let shape = shape
                .filter(Shape::is_well_formed)
                .ok_or_else(|| invalid_data(name))?;
            let (FromText(wanted) | FromWkb(wanted)) = geo else {
                return Err(invalid_data(name));
            };
            if wanted != GeometryShape::Any && shape.kind() != wanted.wkb_type() {
                return Err(unexpected(&shape, name));
            }
            let shape = if swap {
                shape.map(&|(x, y)| (y, x))
            } else {
                shape
            };
            let geometry = Geometry { srid, shape };
            check_range(&geometry, name)?;
            return Ok(geometry.to_value());
        }
        FromGeoJson => {
            let Some(json) = super::json_funcs::document(args, 0, name)? else {
                return Ok(Value::Null);
            };
            let srid = if args.len() > 2 {
                match args.int(2)? {
                    Some(srid) => known_srid(srid)?,
                    None => return Ok(Value::Null),
                }
            } else {
                4326
            };
            let shape = from_geojson(&json).ok_or_else(|| {
                error(
                    3072,
                    format!("Invalid GeoJSON data provided to function {name}: Invalid geometry"),
                )
            })?;
            let geometry = Geometry { srid, shape };
            check_range(&geometry, name)?;
            return Ok(geometry.to_value());
        }
        Point => {
            return Ok(match (args.double(0)?, args.double(1)?) {
                (Some(x), Some(y)) => shape_value(0, Shape::Point((x, y))),
                _ => Value::Null,
            });
        }
        LineString => {
            return build(args, name, |parts| match multi(4, parts)? {
                Shape::Points(points) => Some(Shape::Line(points)),
                _ => None,
            });
        }
        Polygon => {
            return build(args, name, |parts| match multi(5, parts)? {
                Shape::Lines(rings) => Some(Shape::Polygon(rings)),
                _ => None,
            });
        }
        MultiPoint => return build(args, name, |parts| multi(4, parts)),
        MultiLineString => return build(args, name, |parts| multi(5, parts)),
        MultiPolygon => return build(args, name, |parts| multi(6, parts)),
        Collection => return build(args, name, |parts| Some(Shape::Collection(parts))),
        LatFromGeoHash | LongFromGeoHash | PointFromGeoHash => {
            let Some(text) = args.text(0)? else {
                return Ok(Value::Null);
            };
            let (longitude, latitude) = geohash_cell(&text)
                .ok_or_else(|| super::incorrect_value("geohash", &shown(&text), name))?;
            let (longitude, latitude) = (rounded_into(longitude), rounded_into(latitude));
            return match geo {
                LatFromGeoHash => float(latitude),
                LongFromGeoHash => float(longitude),
                _ => {
                    let Some(srid) = args.int(1)? else {
                        return Ok(Value::Null);
                    };
                    Ok(shape_value(
                        known_srid(srid)?,
                        Shape::Point((longitude, latitude)),
                    ))
                }
            };
        }
        GeoHash if args.len() == 3 => {
            return Ok(match (args.double(0)?, args.double(1)?, args.int(2)?) {
                (Some(x), Some(y), Some(len)) => hash_of((x, y), len, args, name)?,
                _ => Value::Null,
            });
        }
        _ => {}
    }
    let Some(first) = geometry(args, 0, name)? else {
        return Ok(Value::Null);
    };
    let srid = first.srid;
    let nth = |count: usize| -> Result<Option<usize>> {
        Ok(args
            .int(1)?
            .and_then(|at| usize::try_from(at - 1).ok())
            .filter(|at| *at < count))
    };
    let line = || match &first.shape {
        Shape::Line(line) => Ok(line),
        other => Err(unexpected(other, name)),
    };
    Ok(match geo {
        AsText | AsBinary => {
            let Some(swap) = swaps(args, 1, srid, name)? else {
                return Ok(Value::Null);
            };
            let shape = first.in_axis_order(swap);
            if geo == AsText {
                let mut out = String::new();
                wkt(&shape, &mut out, true);
                args.out(out)
            } else {
                let mut out = Vec::new();
                shape.write(&mut out);
                Value::Bytes(out)
            }
        }
        AsGeoJson => {
            let digits = if args.len() > 1 {
                match args.int(1)? {
                    Some(digits) if (0..=i128::from(u32::MAX)).contains(&digits) => {
                        Some(digits.min(17) as i32)
                    }
                    Some(_) => {
                        return Err(super::incorrect_value("max decimal digits", "", name));
                    }
                    None => return Ok(Value::Null),
                }
            } else {
                None
            };
            let options = if args.len() > 2 {
                match args.int(2)? {
                    Some(options) => options,
                    None => return Ok(Value::Null),
                }
            } else {
                0
            };
            let Json::Object(mut members) = to_geojson(&first.shape, digits) else {
                return Ok(Value::Null);
            };
            if options & 1 == 1
                && let Some((a, b)) = first.shape.bounds()
            {
                let bounds = [a.0, a.1, b.0, b.1].into_iter().map(Json::Double).collect();
                members.push(("bbox".into(), Json::Array(bounds)));
            }
            if options & 6 != 0 && srid != 0 {
                let urn = if options & 4 != 0 {
                    format!("urn:ogc:def:crs:EPSG::{srid}")
                } else {
                    format!("EPSG:{srid}")
                };
                members.push((
                    "crs".into(),
                    Json::object(vec![
                        ("type".into(), Json::Str("name".into())),
                        (
                            "properties".into(),
                            Json::object(vec![("name".into(), Json::Str(urn))]),
                        ),
                    ]),
                ));
            }
            Value::Varchar(Json::object(members).to_string())
        }
        X | Y | Latitude | Longitude => {
            let Shape::Point((x, y)) = first.shape else {
                return Err(unexpected(&first.shape, name));
            };
            if matches!(geo, Latitude | Longitude) && !is_geographic(srid) {
                return Err(error(
                    3726,
                    format!(
                        "Function {name} is only defined for geographic spatial reference systems, but one of its arguments is in SRID {srid}, which is not geographic."
                    ),
                ));
            }
            // In a geographic system X is the first axis, the latitude.
            let wants_latitude = match geo {
                X => is_geographic(srid),
                Y => !is_geographic(srid),
                Latitude => true,
                _ => false,
            };
            let second = wants_latitude;
            if args.len() == 1 {
                return float(if second { y } else { x });
            }
            let Some(new) = args.double(1)? else {
                return Ok(Value::Null);
            };
            let moved = Geometry {
                srid,
                shape: Shape::Point(if second { (x, new) } else { (new, y) }),
            };
            check_range(&moved, name)?;
            moved.to_value()
        }
        Srid if args.len() == 1 => Value::Int64(i64::from(srid)),
        Srid => match args.int(1)? {
            Some(srid) => {
                let moved = Geometry {
                    srid: known_srid(srid)?,
                    shape: first.shape,
                };
                check_range(&moved, name)?;
                moved.to_value()
            }
            None => Value::Null,
        },
        SwapXy => shape_value(srid, first.shape.map(&|(x, y)| (y, x))),
        GeometryType => args.out(
            match first.shape {
                Shape::Point(_) => "POINT",
                Shape::Line(_) => "LINESTRING",
                Shape::Polygon(_) => "POLYGON",
                Shape::Points(_) => "MULTIPOINT",
                Shape::Lines(_) => "MULTILINESTRING",
                Shape::Polygons(_) => "MULTIPOLYGON",
                Shape::Collection(_) => "GEOMCOLLECTION",
            }
            .to_string(),
        ),
        Dimension => first.shape.dimension().map_or(Value::Null, Value::Int64),
        IsEmpty => Value::Bool(first.shape.is_empty()),
        IsSimple => Value::Bool(is_simple(&first.shape)),
        IsValid => Value::Bool(is_valid(&first.shape)),
        Validate => {
            if is_valid(&first.shape) {
                first.to_value()
            } else {
                Value::Null
            }
        }
        IsClosed => match &first.shape {
            Shape::Line(line) => Value::Bool(line.first() == line.last()),
            Shape::Lines(lines) => {
                Value::Bool(lines.iter().all(|line| line.first() == line.last()))
            }
            _ => Value::Null,
        },
        Envelope => {
            if is_geographic(srid) {
                return Err(not_planar(name, &first));
            }
            match first.shape.bounds() {
                Some(bounds) => shape_value(srid, rectangle(bounds)),
                None => first.to_value(),
            }
        }
        NumPoints => match &first.shape {
            Shape::Line(line) => Value::Int64(line.len() as i64),
            _ => Value::Null,
        },
        PointN | StartPoint | EndPoint => match &first.shape {
            Shape::Line(line) => {
                let at = match geo {
                    PointN => nth(line.len())?,
                    StartPoint => Some(0),
                    _ => line.len().checked_sub(1),
                };
                at.map_or(Value::Null, |at| shape_value(srid, Shape::Point(line[at])))
            }
            _ => Value::Null,
        },
        Length => {
            let length = match &first.shape {
                Shape::Line(line) => line_length(line, srid),
                Shape::Lines(lines) => lines.iter().map(|line| line_length(line, srid)).sum(),
                _ => return Ok(Value::Null),
            };
            Value::Float64(length / unit(args, 1, srid, name)?)
        }
        Area => {
            if is_geographic(srid) {
                return Err(not_planar(name, &first));
            }
            let area = match &first.shape {
                Shape::Polygon(rings) => polygon_area(rings),
                Shape::Polygons(polygons) => polygons.iter().map(|rings| polygon_area(rings)).sum(),
                other => return Err(unexpected(other, name)),
            };
            Value::Float64(area)
        }
        Centroid => {
            if is_geographic(srid) {
                return Err(not_planar(name, &first));
            }
            centroid(&first.shape).map_or(Value::Null, |p| shape_value(srid, Shape::Point(p)))
        }
        ExteriorRing => match &first.shape {
            Shape::Polygon(rings) => shape_value(srid, Shape::Line(rings[0].clone())),
            _ => Value::Null,
        },
        NumInteriorRings => match &first.shape {
            Shape::Polygon(rings) => Value::Int64(rings.len() as i64 - 1),
            _ => Value::Null,
        },
        InteriorRingN => match &first.shape {
            Shape::Polygon(rings) => nth(rings.len() - 1)?.map_or(Value::Null, |at| {
                shape_value(srid, Shape::Line(rings[at + 1].clone()))
            }),
            _ => Value::Null,
        },
        NumGeometries => match &first.shape {
            Shape::Points(_) | Shape::Lines(_) | Shape::Polygons(_) | Shape::Collection(_) => {
                Value::Int64(first.shape.parts().len() as i64)
            }
            _ => Value::Null,
        },
        GeometryN => match &first.shape {
            Shape::Points(_) | Shape::Lines(_) | Shape::Polygons(_) | Shape::Collection(_) => {
                let mut parts = first.shape.parts();
                nth(parts.len())?.map_or(Value::Null, |at| shape_value(srid, parts.swap_remove(at)))
            }
            _ => Value::Null,
        },
        ConvexHull => {
            if is_geographic(srid) {
                return Err(not_planar(name, &first));
            }
            let points = first.shape.points();
            if points.is_empty() {
                return Ok(Value::Null);
            }
            shape_value(srid, convex_hull(points))
        }
        Simplify => {
            let Some(limit) = args.double(1)? else {
                return Ok(Value::Null);
            };
            if limit <= 0.0 || limit.is_nan() {
                return Err(super::wrong_arguments(name));
            }
            let reduced = match &first.shape {
                Shape::Line(line) => Shape::Line(simplify(line, limit)),
                Shape::Lines(lines) => {
                    Shape::Lines(lines.iter().map(|line| simplify(line, limit)).collect())
                }
                Shape::Polygon(rings) => {
                    Shape::Polygon(rings.iter().map(|ring| simplify(ring, limit)).collect())
                }
                other => other.clone(),
            };
            if reduced.is_well_formed() {
                shape_value(srid, reduced)
            } else {
                Value::Null
            }
        }
        Buffer => {
            let Some(distance) = args.double(1)? else {
                return Ok(Value::Null);
            };
            if args.len() > 2 {
                return Err(super::wrong_arguments(name));
            }
            if is_geographic(srid) {
                return Err(not_planar(name, &first));
            }
            if distance < 0.0 {
                return Err(super::wrong_arguments(name));
            }
            if distance == 0.0 {
                return Ok(first.to_value());
            }
            match first.shape {
                Shape::Point(center) => {
                    shape_value(srid, Shape::Polygon(vec![point_circle(center, distance)]))
                }
                Shape::Points(points) => shape_value(
                    srid,
                    Shape::Polygons(
                        points
                            .into_iter()
                            .map(|center| vec![point_circle(center, distance)])
                            .collect(),
                    ),
                ),
                _ => {
                    return Err(DbError::Unsupported(
                        "ST_Buffer is only implemented for points and multipoints".into(),
                    ));
                }
            }
        }
        GeoHash => {
            let Shape::Point(p) = first.shape else {
                return Err(unexpected(&first.shape, name));
            };
            match args.int(1)? {
                Some(len) => hash_of(p, len, args, name)?,
                None => Value::Null,
            }
        }
        LineInterpolatePoint | PointAtDistance => {
            let Some(wanted) = args.double(1)? else {
                return Ok(Value::Null);
            };
            let line = line()?;
            let total = line_length(line, srid);
            let mut rest = if geo == LineInterpolatePoint {
                if !(0.0..=1.0).contains(&wanted) {
                    return Err(error(
                        1690,
                        format!("fraction value is out of range in '{name}'"),
                    ));
                }
                wanted * total
            } else {
                if !(0.0..=total).contains(&wanted) {
                    return Err(error(
                        1690,
                        format!("distance value is out of range in '{name}'"),
                    ));
                }
                wanted
            };
            let mut found = line[line.len() - 1];
            for s in line.windows(2) {
                let length = line_length(s, srid);
                if rest <= length {
                    let t = if length == 0.0 { 0.0 } else { rest / length };
                    found = (
                        s[0].0 + t * (s[1].0 - s[0].0),
                        s[0].1 + t * (s[1].1 - s[0].1),
                    );
                    break;
                }
                rest -= length;
            }
            shape_value(srid, Shape::Point(found))
        }
        _ => {
            let Some(second) = geometry(args, 1, name)? else {
                return Ok(Value::Null);
            };
            if second.srid != srid {
                return Err(error(
                    3033,
                    format!(
                        "Binary geometry function {name} given two geometries of different srids: {srid} and {}, which should have been identical.",
                        second.srid
                    ),
                ));
            }
            two(geo, args, name, &first, &second)?
        }
    })
}

/// Functions of two geometries in one reference system.
fn two(
    geo: Geo,
    args: &Args<'_>,
    name: &str,
    first: &Geometry,
    second: &Geometry,
) -> Result<Value> {
    let (a, b) = (&first.shape, &second.shape);
    if a.is_empty() || b.is_empty() {
        return Ok(Value::Null);
    }
    let geographic = is_geographic(first.srid);
    let points = match (a, b) {
        (Shape::Point(a), Shape::Point(b)) => Some((*a, *b)),
        _ => None,
    };
    Ok(match geo {
        Geo::Distance => {
            let value = match (geographic, points) {
                (false, _) => distance(a, b),
                (true, Some((a, b))) => geodesic(a, b),
                (true, None) => return Err(not_planar(name, first)),
            };
            Value::Float64(value / unit(args, 2, first.srid, name)?)
        }
        Geo::DistanceSphere => {
            let radius = if args.len() > 2 {
                match args.double(2)? {
                    Some(radius) if radius > 0.0 => radius,
                    Some(_) => {
                        return Err(error(
                            3706,
                            format!("Argument #3 of {name} must be positive"),
                        ));
                    }
                    None => return Ok(Value::Null),
                }
            } else if geographic {
                // The mean radius of the ellipsoid.
                (2.0 * WGS84_A + WGS84_A * (1.0 - WGS84_F)) / 3.0
            } else {
                6_370_986.0
            };
            let many = |shape: &Shape| match shape {
                Shape::Point(p) => Ok(vec![*p]),
                Shape::Points(points) => Ok(points.clone()),
                other => Err(unexpected(other, name)),
            };
            for geometry in [first, second] {
                check_range(
                    &Geometry {
                        srid: 4326,
                        shape: geometry.shape.clone(),
                    },
                    name,
                )?;
            }
            let others = many(b)?;
            let best = many(a)?
                .into_iter()
                .flat_map(|p| others.iter().map(move |q| haversine(p, *q, radius)))
                .fold(f64::INFINITY, f64::min);
            Value::Float64(best)
        }
        Geo::MakeEnvelope => match points {
            Some((a, b)) if !geographic => Geometry {
                srid: first.srid,
                shape: rectangle(((a.0.min(b.0), a.1.min(b.1)), (a.0.max(b.0), a.1.max(b.1)))),
            }
            .to_value(),
            Some(_) => return Err(not_planar(name, first)),
            None => return Err(super::wrong_arguments(name)),
        },
        Geo::Mbr(relation) => match (a.bounds(), b.bounds()) {
            (Some(a), Some(b)) => Value::Bool(mbr_relates(relation, a, b)),
            _ => Value::Null,
        },
        Geo::Relate(relation) => relates(relation, a, b).map_or(Value::Null, Value::Bool),
        _ => return Err(error(1105, format!("{name} has no evaluation"))),
    })
}

fn hash_of((longitude, latitude): Point, len: i128, args: &Args<'_>, name: &str) -> Result<Value> {
    if !(1..=100).contains(&len) {
        return Err(error(
            1690,
            format!("max geohash length value is out of range in '{name}'"),
        ));
    }
    if !(-180.0..=180.0).contains(&longitude) {
        return Err(error(
            1690,
            format!("longitude value is out of range in '{name}'"),
        ));
    }
    if !(-90.0..=90.0).contains(&latitude) {
        return Err(error(
            1690,
            format!("latitude value is out of range in '{name}'"),
        ));
    }
    Ok(args.out(geohash(longitude, latitude, len as usize)))
}

/// Metres in the unit an argument names.
fn unit(args: &Args<'_>, at: usize, srid: u32, name: &str) -> Result<f64> {
    if args.len() <= at {
        return Ok(1.0);
    }
    let text = args.text(at)?.unwrap_or_default();
    if srid == 0 {
        return Err(error(
            3882,
            format!(
                "The geometry passed to function {name} is in SRID 0, which doesn't specify a length unit. Can't convert to '{text}'."
            ),
        ));
    }
    Ok(match text.to_ascii_lowercase().as_str() {
        "metre" => 1.0,
        "kilometre" => 1000.0,
        "centimetre" => 0.01,
        "millimetre" => 0.001,
        "foot" => 0.3048,
        "us survey foot" => 0.304_800_609_601_219_2,
        "yard" => 0.9144,
        "statute mile" => 1609.344,
        "us survey mile" => 1_609.347_218_694_437_5,
        "nautical mile" => 1852.0,
        "fathom" => 1.8288,
        _ => {
            return Err(error(
                3902,
                format!("There's no unit of measure named '{text}'."),
            ));
        }
    })
}

fn name_of(geo: Geo) -> String {
    use Geo::*;
    let shape_prefix = |shape: GeometryShape| match shape {
        GeometryShape::Any => "geom",
        GeometryShape::Point => "point",
        GeometryShape::LineString => "line",
        GeometryShape::Polygon => "poly",
        GeometryShape::MultiPoint => "mpoint",
        GeometryShape::MultiLineString => "mline",
        GeometryShape::MultiPolygon => "mpoly",
        GeometryShape::Collection => "geomcoll",
    };
    match geo {
        FromText(shape) => format!("st_{}fromtext", shape_prefix(shape)),
        FromWkb(shape) => format!("st_{}fromwkb", shape_prefix(shape)),
        FromGeoJson => "st_geomfromgeojson".into(),
        Point | LineString | Polygon | MultiPoint | MultiLineString | MultiPolygon => {
            format!("{geo:?}").to_ascii_lowercase()
        }
        Collection => "geometrycollection".into(),
        AsBinary => "st_aswkb".into(),
        Buffer => "st_buffer".into(),
        DistanceSphere => "st_distance_sphere".into(),
        NumInteriorRings => "st_numinteriorring".into(),
        Mbr(relation) => format!("mbr{relation:?}").to_ascii_lowercase(),
        Relate(relation) => format!("st_{relation:?}").to_ascii_lowercase(),
        other => format!("st_{other:?}").to_ascii_lowercase(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> Shape {
        let mut reader = Wkt { rest: text };
        reader.shape().unwrap()
    }

    #[test]
    fn shapes_survive_text_and_bytes() {
        for text in [
            "POINT(1 2)",
            "LINESTRING(0 0,1 1.5)",
            "POLYGON((0 0,4 0,4 4,0 4,0 0),(1 1,2 1,2 2,1 2,1 1))",
            "MULTIPOINT((1 2),(3 4))",
            "MULTILINESTRING((0 0,1 1),(2 2,3 3))",
            "MULTIPOLYGON(((0 0,1 0,1 1,0 0)))",
            "GEOMETRYCOLLECTION(POINT(1 2),LINESTRING(0 0,1 1))",
            "GEOMETRYCOLLECTION EMPTY",
        ] {
            let shape = read(text);
            let mut out = String::new();
            wkt(&shape, &mut out, true);
            assert_eq!(out, text);
            let geometry = Geometry { srid: 7, shape };
            let Value::Bytes(bytes) = geometry.to_value() else {
                panic!()
            };
            assert_eq!(Geometry::from_bytes(&bytes), Some(geometry));
        }
    }

    #[test]
    fn relations_on_the_plane() {
        let square = read("POLYGON((0 0,4 0,4 4,0 4,0 0))");
        let inner = read("POLYGON((1 1,2 1,2 2,1 2,1 1))");
        let beside = read("POLYGON((4 0,8 0,8 4,4 4,4 0))");
        let across = read("POLYGON((2 2,6 2,6 6,2 6,2 2))");
        let is = |relation, a: &Shape, b: &Shape| relates(relation, a, b).unwrap_or(false);
        assert!(is(Relation::Contains, &square, &inner));
        assert!(is(Relation::Within, &inner, &square));
        assert!(!is(Relation::Touches, &square, &inner));
        assert!(is(Relation::Touches, &square, &beside));
        assert!(is(Relation::Overlaps, &square, &across));
        assert!(!is(Relation::Overlaps, &square, &beside));
        assert!(is(Relation::Equals, &square, &square));
        assert!(is(Relation::Contains, &square, &read("POINT(1 1)")));
        assert!(!is(Relation::Contains, &square, &read("POINT(0 0)")));
        assert!(is(
            Relation::Crosses,
            &read("LINESTRING(-1 1,5 1)"),
            &square
        ));
        assert!(is(
            Relation::Crosses,
            &read("LINESTRING(0 0,2 2)"),
            &read("LINESTRING(0 2,2 0)")
        ));
        assert!(is(Relation::Disjoint, &square, &read("POINT(9 9)")));
    }

    #[test]
    fn measures() {
        let square = read("POLYGON((0 0,4 0,4 4,0 4,0 0))");
        assert_eq!(centroid(&square), Some((2.0, 2.0)));
        assert_eq!(distance(&square, &read("POINT(7 8)")), 5.0);
        assert_eq!(distance(&square, &read("POINT(1 1)")), 0.0);
        assert_eq!(geohash(180.0, 0.0, 10), "xbpbpbpbpb");
        assert!(is_simple(&read("LINESTRING(0 0,1 1,2 0)")));
        assert!(!is_simple(&read("LINESTRING(0 0,2 2,0 2,2 0)")));
    }

    #[test]
    fn point_buffer_matches_mysql_8_4() {
        let shape = Shape::Polygon(vec![point_circle((0.0, 0.0), 1.0)]);
        let mut out = String::new();
        wkt(&shape, &mut out, true);
        assert_eq!(
            out,
            "POLYGON((1 0,0.9807852804032312 0.19509032201612436,0.9238795325112882 0.3826834323650863,0.8314696123025472 0.5555702330195993,0.7071067811865499 0.7071067811865451,0.5555702330196048 0.8314696123025435,0.38268343236509245 0.9238795325112856,0.1950903220161309 0.9807852804032299,2.4808382392282726e-15 1,-0.19509032201612606 0.9807852804032309,-0.3826834323650879 0.9238795325112875,-0.5555702330196007 0.8314696123025462,-0.7071067811865464 0.7071067811865487,-0.8314696123025445 0.5555702330196034,-0.9238795325112863 0.3826834323650909,-0.9807852804032302 0.19509032201612922,-1 7.657137397853899e-16,-0.9807852804032305 -0.19509032201612772,-0.9238795325112868 -0.38268343236508945,-0.8314696123025453 -0.5555702330196022,-0.7071067811865475 -0.7071067811865476,-0.555570233019602 -0.8314696123025455,-0.3826834323650897 -0.9238795325112867,-0.1950903220161282 -0.9807852804032304,6.123233995736766e-17 -1,0.19509032201612833 -0.9807852804032304,0.38268343236508984 -0.9238795325112867,0.5555702330196023 -0.8314696123025452,0.7071067811865476 -0.7071067811865475,0.8314696123025452 -0.5555702330196022,0.9238795325112867 -0.3826834323650898,0.9807852804032304 -0.19509032201612825,1 0))"
        );
    }

    #[test]
    fn wkt_numbers_follow_mysql_width() {
        assert_eq!(number(1e-15), "0.000000000000001");
        assert_eq!(number(2.4808382392282726e-15), "2.4808382392282726e-15");
        assert_eq!(number(-1.2345678901234566e-7), "-1.2345678901234566e-7");
        assert_eq!(
            number(0.00000012345678901234566),
            "0.00000012345678901234566"
        );
        assert_eq!(number(12345678901234567.0), "1.2345678901234568e16");
        assert_eq!(number(-0.0), "0");
    }
}

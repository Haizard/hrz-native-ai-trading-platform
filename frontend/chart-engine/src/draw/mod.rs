//! The geometry of a drawing: resolved points in, positioned parts out.
//!
//! `scene.rs` owns the frame, the anchors and the request; this module owns the
//! rule for what goes *between* the points, and it is split one way per toolbar
//! group so a 80-tool vocabulary stays readable (`docs/21`). The split is
//! enforced by the compiler rather than by review: [`parts`] matches on every
//! [`DrawingKind`] and has no wildcard arm, so a new kind without geometry is a
//! build failure, not a tool that draws nothing.
//!
//! ## What a group function is given
//!
//! A [`Geometry`] — the points already resolved to `(milliseconds, price)`, the
//! frame that turns those into pixels, and the options the user set. There is no
//! unit left to get wrong inside a group function, which is why the resolved
//! pair is passed rather than the [`crate::drawing::Anchor`]s: a fraction that
//! reached geometry code would be a *second* place the plot is inverted, and the
//! whole reason [`crate::scene`] exists is that there is one.
//!
//! ## What a group function returns
//!
//! [`DrawingPart`]s in canvas pixels, already ordered, already dashed or filled.
//! The shell strokes them and decides nothing (`docs/14`), and a shape that
//! cannot be placed is refused upstream in `scene::place` rather than returning
//! an empty list from here.

use crate::drawing::{DrawingKind, DrawingOptions, DrawingPart, Extend};
use crate::scene::Frame;
use analytics_core::types::Candle;

pub mod annotation;
pub mod channels;
pub mod cyclic;
pub mod elliott;
pub mod fibonacci;
pub mod gann;
pub mod lines;
pub mod measurement;
pub mod patterns;
pub mod pitchforks;
pub mod positions;
pub mod shapes;

/// One point of a drawing, resolved: `(milliseconds, price)`.
pub type Point = (f64, f64);

/// Everything a group function reads: where the points are, what the user asked
/// for, and the mapping that makes either one a pixel.
#[derive(Debug, Clone, Copy)]
pub struct Geometry<'a> {
    /// The window's price/time mapping.
    pub frame: &'a Frame,
    /// The drawing's points, in placement order.
    pub points: &'a [Point],
    /// What the user asked the shape to do beyond where its points are.
    pub options: &'a DrawingOptions,
    /// The traded bars, ascending by open time.
    ///
    /// The **real** series, not the drawn one — the same rule [`crate::scene`]'s
    /// region bands follow. A regression line, a volume profile and an anchored
    /// VWAP are facts about prices that traded, so switching the chart to
    /// Heikin-Ashi must not move them.
    ///
    /// Some kinds read every bar in it, some read none, and a tool that computed
    /// its own idea of "the bars in this range" from the frame's width would be
    /// a second price feed. Passing the series is what keeps one.
    pub candles: &'a [Candle],
    /// The drawing's text content, for annotation kinds that render a label.
    pub text: Option<&'a str>,
}

impl<'a> Geometry<'a> {
    /// A point's canvas x.
    #[must_use]
    pub fn x(self, index: usize) -> f64 {
        self.frame.x_at_ms(self.points[index].0)
    }

    /// A point's canvas y.
    #[must_use]
    pub fn y(self, index: usize) -> f64 {
        self.frame.y_at(self.points[index].1)
    }

    /// A point's price.
    #[must_use]
    pub fn price(self, index: usize) -> f64 {
        self.points[index].1
    }

    /// The point at `index`, when the drawing has one.
    #[must_use]
    pub fn point(self, index: usize) -> Option<Point> {
        self.points.get(index).copied()
    }

    /// The traded bars whose open time falls between two points, inclusive.
    ///
    /// Order-independent — a drag left-to-right and the same drag right-to-left
    /// select the same bars, because a range of time does not have a direction
    /// — and empty rather than panicking when the window holds none. A tool that
    /// reads the market returns what the market actually printed, and a caller
    /// with nothing to read says so in its own geometry rather than inventing a
    /// line from two anchors.
    pub fn bars_between(self, a: Point, b: Point) -> &'a [Candle] {
        let (from, to) = if a.0 <= b.0 { (a.0, b.0) } else { (b.0, a.0) };
        let start = self.candles.partition_point(|candle| ms(candle) < from);
        let end = self.candles.partition_point(|candle| ms(candle) <= to);
        &self.candles[start..end]
    }
}

/// A candle's open time in **milliseconds** — the unit a drawing's point uses.
///
/// The conversion is here rather than at each call site because the two units
/// meet constantly in this module: bars arrive on the platform's nanosecond
/// clock and every anchor in `draw/` is a millisecond. A silent `* 1e6` in one
/// group and `/ 1_000_000` in another is the same unit bug the scene's two `x_`
/// methods exist to prevent.
#[must_use]
pub fn ms(candle: &Candle) -> f64 {
    (candle.open_time / 1_000_000) as f64
}

/// Where the untested part of a price band begins, in canvas x.
///
/// The last bar that traded into the band, plus one bar: what a zone has
/// already given back is everything to the left of that, which is the shape of
/// a supply or demand area in every reference this project cites. `None` is not
/// "unknown" -- it means no bar touched the band, so the whole band is fresh
/// and the caller fills from its left edge.
///
/// Takes the span in milliseconds rather than as two points because both
/// callers have a time range and neither has it in the shape the other uses: a
/// `rect` has its two anchors, a full-width band has the window.
///
/// Reads [`Geometry::candles`] (the traded series, not the drawn one) for the
/// same reason every other measurement here does: switching the chart to
/// Heikin-Ashi must not move a level.
pub(super) fn fresh_edge(
    geometry: Geometry<'_>,
    from_ms: f64,
    to_ms: f64,
    price_hi: f64,
    price_lo: f64,
) -> Option<f64> {
    let last_test = geometry
        .bars_between((from_ms, 0.0), (to_ms, 0.0))
        .iter()
        .rev()
        .find(|candle| candle.high >= price_lo && candle.low <= price_hi)?;
    let bar_width_ms = geometry.frame.bar_nanos as f64 / 1_000_000.0;
    let plot = geometry.frame.plot;
    // Clamped to the plot, which is the widest thing this can legally mean: a
    // zone dragged to the right edge has no untested part left to show, and a
    // sub-band drawn past the plot is a paint bug. A *box* is narrower than the
    // plot, so a zone part takes the answer through [`zone_fresh_from`] -- see
    // the doc there.
    Some(
        geometry
            .frame
            .x_at_ms(ms(last_test) + bar_width_ms)
            .min(plot.x + plot.w)
            .max(plot.x),
    )
}

/// The `fresh_from` a [`DrawingPart::Zone`] carries: [`fresh_edge`] clamped into
/// the box it belongs to.
///
/// The bar after the last touch can sit past the box's right edge -- the box is
/// two anchors, the series is the whole window -- and a fill that runs to it
/// paints the quiet portion *outside* the zone's own border, which is the smear
/// `docs/31` exists to forbid. So the invariant lives here rather than at each
/// emitter: a `zone` part cannot carry a fill edge beyond `x ..= x + w`.
///
/// `box_` is the emitter's `(left edge, width)` in canvas x, which is what both
/// callers already have: `shapes::rect` normalises its corners to exactly that
/// pair, and a full-width band's box is the plot.
#[must_use]
pub(super) fn zone_fresh_from(
    geometry: Geometry<'_>,
    box_: (f64, f64),
    from_ms: f64,
    to_ms: f64,
    price_hi: f64,
    price_lo: f64,
) -> Option<f64> {
    let (left, width) = box_;
    fresh_edge(geometry, from_ms, to_ms, price_hi, price_lo)
        .map(|edge| edge.clamp(left, left + width))
}

/// The slope of the line through two pixel positions.
///
/// A zero run is reported as a vertical line rather than as a division clamped to a
/// positive epsilon: a band or a fork whose anchors were placed right-to-left has a
/// *negative* run, and clamping it flips the sign of the slope, which mirrors the
/// shape -- and a mirrored trendline reads as the chart disagreeing about the
/// direction of the trader's own analysis.
#[must_use]
pub(crate) fn pixel_slope(from: (f64, f64), to: (f64, f64)) -> f64 {
    let dx = to.0 - from.0;
    if dx == 0.0 {
        (to.1 - from.1) / f64::EPSILON
    } else {
        (to.1 - from.1) / dx
    }
}

/// A ray from `apex` at `slope`, run out as `extend` says.
///
/// The fan-shaped tools in two groups — Fibonacci's fans and wedges, Gann's fan
/// and corner angles — all ask the same question: where does this stroke stop?
/// The answer must be one function, because a ray that stops at the swing's box
/// in one group and at the plot's edge in another is the same tool disagreeing
/// with itself. `stop` is the point the stroke would end at with no extension,
/// and `default` is what the kind does when the user has set nothing: a fan's
/// reference default is forward, a wedge's too.
pub(crate) fn ray_to(
    geometry: Geometry<'_>,
    apex: (f64, f64),
    slope: f64,
    stop: f64,
    default: Extend,
) -> DrawingPart {
    let plot = geometry.frame.plot;
    let (mut left, mut right) = (apex.0.min(stop), apex.0.max(stop));
    match geometry.options.extend.unwrap_or(default) {
        Extend::None => {}
        Extend::Left => left = plot.x,
        Extend::Right => right = plot.x + plot.w,
        Extend::Both => {
            left = plot.x;
            right = plot.x + plot.w;
        }
    }
    let y = |x: f64| apex.1 + slope * (x - apex.0);
    DrawingPart::Segment {
        x1: left,
        y1: y(left),
        x2: right,
        y2: y(right),
        dashed: false,
    }
}

/// A stage: one frame, one traded series, and the points a drawing sits on.
#[cfg(test)]
pub(crate) struct Stage {
    pub(crate) frame: Frame,
    pub(crate) candles: Vec<Candle>,
}

#[cfg(test)]
impl Stage {
    /// `bars` M5 candles, each closing one `step` above the last from `first`,
    /// over a price window from the first close to the last.
    ///
    /// A ramp is the fixture that catches a fit that is not a fit: every point is
    /// on the line, so a regression drawn over it is the closes themselves and
    /// its *R* is exactly 1.00 — and a stage whose window *is* that range puts
    /// the first close at the bottom edge and the last at the top, which is a
    /// pixel position a test can name without inverting the mapping.
    pub(crate) fn ramp(bars: usize, first: f64, step: f64) -> Self {
        Self::over(
            bars,
            |index| first + index as f64 * step,
            first,
            first + (bars as f64 - 1.0) * step,
        )
    }

    /// `bars` candles that closed at one price, under a window wide enough to
    /// make the scale a variable rather than a constant.
    pub(crate) fn flat(bars: usize, price: f64) -> Self {
        Self::over(bars, |_| price, price - 100.0, price + 100.0)
    }

    pub(crate) fn over(bars: usize, close: impl Fn(usize) -> f64, low: f64, high: f64) -> Self {
        let candles = (0..bars)
            .map(|index| {
                let price = close(index);
                Candle {
                    symbol: "BTCUSDT".into(),
                    timeframe: analytics_core::types::Timeframe::M5,
                    open_time: T0_NS + index as i64 * BAR_NS,
                    open: price,
                    high: price + 0.25,
                    low: price - 0.25,
                    close: price,
                    volume: 10.0,
                    buy_volume: 6.0,
                    sell_volume: 4.0,
                }
            })
            .collect();
        Self {
            frame: Frame {
                plot: crate::scene::Plot {
                    x: 0.0,
                    y: 0.0,
                    w: 1_000.0,
                    h: 500.0,
                },
                from: T0_NS,
                to: T0_NS + bars as i64 * BAR_NS,
                price_min: low,
                price_max: high,
                bar_nanos: BAR_NS,
                scale: crate::scene::ScaleMap::Linear,
            },
            candles,
        }
    }

    /// The open time of bar `index`, in the milliseconds a drawing carries.
    pub(crate) fn ms(&self, index: usize) -> f64 {
        ms(&self.candles[index])
    }

    /// What the group function is handed.
    pub(crate) fn geometry<'a>(
        &'a self,
        points: &'a [Point],
        options: &'a crate::drawing::DrawingOptions,
    ) -> Geometry<'a> {
        Geometry {
            frame: &self.frame,
            points,
            options,
            candles: &self.candles,
            text: None,
        }
    }
}

/// One M5 bar, in the two units the engine keeps apart.
#[cfg(test)]
pub(crate) const BAR_NS: i64 = 300_000_000_000;
/// The instant the fixtures count from, in nanoseconds.
#[cfg(test)]
pub(crate) const T0_NS: i64 = 1_700_000_000_000_000_000;

/// The shapes one drawing is made of, including its grab points.
///
/// `points` is `kind.anchors()` long -- `place` refused anything else -- so a
/// group function may index the points its kind declares and no further.
#[must_use]
pub fn parts(kind: DrawingKind, selected: bool, geometry: Geometry<'_>) -> Vec<DrawingPart> {
    let mut parts = match kind {
        // Lines.
        DrawingKind::Trendline => lines::stroked(geometry, Extend::None),
        DrawingKind::Ray => lines::stroked(geometry, Extend::Right),
        DrawingKind::Extended => lines::stroked(geometry, Extend::Both),
        DrawingKind::Angle => lines::stroked(geometry, Extend::None),
        DrawingKind::Hline => lines::horizontal(geometry),
        DrawingKind::Hray => lines::horizontal_ray(geometry),
        DrawingKind::Vline => lines::vertical(geometry),
        DrawingKind::Crossline => lines::cross(geometry),
        DrawingKind::Infoline => lines::info(geometry),
        DrawingKind::Regression => lines::regression(geometry),
        DrawingKind::Arrow => lines::arrow(geometry),
        DrawingKind::ArrowMarkUp => lines::mark(geometry, true),
        DrawingKind::ArrowMarkDown => lines::mark(geometry, false),
        // Channels.
        DrawingKind::Channel => channels::parallel(geometry),
        DrawingKind::DisjointChannel => channels::disjoint(geometry),
        DrawingKind::FlatTopBottom => channels::flat_top_bottom(geometry),
        // Pitchforks: one builder, four templates.
        DrawingKind::Pitchfork => pitchforks::fork(geometry, pitchforks::Template::Andrews),
        DrawingKind::SchiffPitchfork => pitchforks::fork(geometry, pitchforks::Template::Schiff),
        DrawingKind::ModifiedSchiffPitchfork => {
            pitchforks::fork(geometry, pitchforks::Template::ModifiedSchiff)
        }
        DrawingKind::InsidePitchfork => pitchforks::fork(geometry, pitchforks::Template::Inside),
        // Shapes. The rectangle is the zone tool: this kind emits a `Zone`, not
        // a `Rect` (`docs/46`), and every other shape here keeps its own part.
        DrawingKind::Rect => shapes::rect(geometry),
        DrawingKind::Triangle => shapes::triangle(geometry),
        DrawingKind::Circle => shapes::circle(geometry),
        DrawingKind::Arc => shapes::arc(geometry),
        DrawingKind::RotatedRect => shapes::rotated_rect(geometry),
        DrawingKind::EllipseTool => shapes::ellipse(geometry),
        DrawingKind::Polyline => shapes::polyline(geometry),
        DrawingKind::Curve => shapes::curve(geometry),
        DrawingKind::DoubleCurve => shapes::double_curve(geometry),
        DrawingKind::Brush => shapes::brush(geometry),
        DrawingKind::Highlighter => shapes::highlighter(geometry),
        // Fibonacci.
        DrawingKind::Fib => fibonacci::retracement(geometry),
        DrawingKind::FibExtension => fibonacci::extension(geometry),
        DrawingKind::TrendFibExtension => fibonacci::trend_extension(geometry),
        DrawingKind::TrendFibTime => fibonacci::trend_time(geometry),
        DrawingKind::FibTimeZone => fibonacci::time_zones(geometry),
        DrawingKind::FibChannel => fibonacci::channel(geometry),
        DrawingKind::FibFan => fibonacci::fan(geometry),
        DrawingKind::Pitchfan => fibonacci::pitchfan(geometry),
        DrawingKind::FibArcs => fibonacci::arcs(geometry),
        DrawingKind::FibCircles => fibonacci::circles(geometry),
        DrawingKind::FibSpiral => fibonacci::spiral(geometry),
        DrawingKind::FibWedge => fibonacci::wedge(geometry),
        // Gann.
        DrawingKind::GannBox => gann::boxed(geometry),
        DrawingKind::GannFan => gann::fan(geometry),
        DrawingKind::GannSquare => gann::square(geometry),
        DrawingKind::GannSquareFixed => gann::square_fixed(geometry),
        // Patterns.
        DrawingKind::Xabcd => patterns::xabcd(geometry),
        DrawingKind::AbcdPattern => patterns::abcd(geometry),
        DrawingKind::Cypher => patterns::cypher(geometry),
        DrawingKind::HeadShoulders => patterns::head_shoulders(geometry),
        DrawingKind::ThreeDrives => patterns::three_drives(geometry),
        DrawingKind::TrianglePattern => patterns::triangle_pattern(geometry),
        // Elliott.
        DrawingKind::ElliottImpulse => elliott::impulse(geometry),
        DrawingKind::ElliottCorrection => elliott::correction(geometry),
        DrawingKind::ElliottTriangle => elliott::triangle(geometry),
        DrawingKind::ElliottDoubleCombo => elliott::double_combo(geometry),
        DrawingKind::ElliottTripleCombo => elliott::triple_combo(geometry),
        // Cyclic.
        DrawingKind::CyclicLines => cyclic::lines(geometry),
        DrawingKind::TimeCycles => cyclic::bands(geometry),
        DrawingKind::SineLine => cyclic::sine(geometry),
        // Measurement and forecast.
        DrawingKind::PriceRange => measurement::price_band(geometry),
        // Setup zones are bounded in time: they start where price is expected
        // to reach the entry and run to the projected target time, rather than
        // covering the whole chart's width.
        DrawingKind::DemandZone | DrawingKind::SupplyZone | DrawingKind::TakeProfitZone => shapes::setup_band(geometry),
        DrawingKind::DateRange => measurement::time_band(geometry),
        DrawingKind::Forecast => measurement::forecast(geometry),
        DrawingKind::FixedRangeVP => measurement::fixed_vp(geometry),
        DrawingKind::AnchoredVP => measurement::anchored_vp(geometry),
        DrawingKind::AnchoredVWAP => measurement::avwap(geometry),
        // Measurement.
        DrawingKind::Measure => measurement::ruler(geometry),
        DrawingKind::DatepriceRange => measurement::range(geometry),
        // Positions.
        DrawingKind::PositionLong => positions::risk_box(geometry, true),
        DrawingKind::PositionShort => positions::risk_box(geometry, false),
        // Annotations.
        DrawingKind::TextNote => annotation::text_note(geometry),
        DrawingKind::StickyNote => annotation::sticky_note(geometry),
        DrawingKind::Callout => annotation::callout(geometry),
        DrawingKind::PriceLabel => annotation::price_label(geometry),
        DrawingKind::FlagMark => annotation::flag_mark(geometry),
        DrawingKind::IconMark => annotation::icon_mark(geometry),
    };

    // A grab point at every point the kind declares, and only when this drawing
    // is the selected one. That is what makes "the shell cannot offer a grab
    // point the engine would not honour" true rather than aspirational: the
    // handles come from the same list the geometry drew from.
    if selected {
        for index in 0..geometry.points.len() {
            parts.push(DrawingPart::Handle {
                x: geometry.x(index),
                y: geometry.y(index),
                anchor: index as u8,
            });
        }
    }

    parts
}

#[cfg(test)]
mod completeness_gate {
    use super::*;
    use crate::drawing::{DrawingKind, DrawingOptions, DrawingPart, REGISTRY};

    /// The time_ms of bar `i` in the ramp stage.
    fn t(i: usize) -> f64 {
        (T0_NS + i as i64 * BAR_NS) as f64 / 1_000_000.0
    }

    /// The close price of bar `i` in a 40-bar ramp from 120 stepping 0.25.
    fn p(i: usize) -> f64 {
        120.0 + i as f64 * 0.25
    }

    /// n distinct points spread across bars.
    fn points(n: usize) -> Vec<Point> {
        (0..n).map(|i| (t(i * 3 % 40), p(i * 3 % 40))).collect()
    }

    fn assert_finite(parts: &[DrawingPart], kind: DrawingKind) {
        for part in parts {
            match part {
                DrawingPart::Segment { x1, y1, x2, y2, .. } => {
                    assert!(
                        x1.is_finite() && y1.is_finite() && x2.is_finite() && y2.is_finite(),
                        "{kind:?} has NaN in a segment"
                    );
                }
                DrawingPart::Rect { x, y, w, h, .. } => {
                    assert!(
                        x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite(),
                        "{kind:?} has NaN in a rect"
                    );
                }
                DrawingPart::Text { x, y, .. } => {
                    assert!(
                        x.is_finite() && y.is_finite(),
                        "{kind:?} has NaN in text position"
                    );
                }
                DrawingPart::Ellipse { cx, cy, rx, ry, .. } => {
                    assert!(
                        cx.is_finite() && cy.is_finite() && rx.is_finite() && ry.is_finite(),
                        "{kind:?} has NaN in ellipse"
                    );
                }
                DrawingPart::Polygon { points: pts, .. } => {
                    for &(px, py) in pts {
                        assert!(
                            px.is_finite() && py.is_finite(),
                            "{kind:?} has NaN in polygon"
                        );
                    }
                }
                DrawingPart::Handle { x, y, .. } => {
                    assert!(x.is_finite() && y.is_finite(), "{kind:?} has NaN in handle");
                }
                DrawingPart::Zone { x, y, w, h, .. } => {
                    for value in [x, y, w, h] {
                        assert!(
                            value.is_finite(),
                            "{kind:?} emitted a non-finite zone edge: {value}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn every_registry_kind_draws_something() {
        let stage = Stage::ramp(40, 120.0, 0.25);
        let opts = DrawingOptions::default();
        for tool in REGISTRY {
            let kind = tool.kind;
            let min = kind.anchors().minimum();
            let pts = points(min);
            let geom = Geometry {
                frame: &stage.frame,
                points: &pts,
                options: &opts,
                candles: &stage.candles,
                text: Some("test"),
            };
            let parts = parts(kind, false, geom);
            assert!(
                !parts.is_empty(),
                "{kind:?} produced no parts with minimum points"
            );
            assert_finite(&parts, kind);
        }
    }

    #[test]
    fn parts_move_when_a_point_moves() {
        let stage = Stage::ramp(40, 120.0, 0.25);
        let opts = DrawingOptions::default();
        for tool in REGISTRY {
            let kind = tool.kind;
            let min = kind.anchors().minimum();
            let pts = points(min);
            let geom1 = Geometry {
                frame: &stage.frame,
                points: &pts,
                options: &opts,
                candles: &stage.candles,
                text: Some("test"),
            };
            let parts1 = parts(kind, false, geom1);

            let mut shifted = pts.clone();
            let last = shifted.len() - 1;
            shifted[last] = (t(last * 3 % 40 + 1), p(last * 3 % 40) + 5.0);
            let geom2 = Geometry {
                frame: &stage.frame,
                points: &shifted,
                options: &opts,
                candles: &stage.candles,
                text: Some("test"),
            };
            let parts2 = parts(kind, false, geom2);

            let changed = format!("{parts1:?}") != format!("{parts2:?}");
            assert!(
                changed,
                "{kind:?}: parts did not change when the last point moved"
            );
        }
    }

    #[test]
    fn many_kinds_draw_with_extra_points() {
        let stage = Stage::ramp(40, 120.0, 0.25);
        let opts = DrawingOptions::default();
        let many_kinds: Vec<_> = REGISTRY
            .iter()
            .filter(|t| t.anchors.points_for().is_none())
            .collect();
        for tool in many_kinds {
            let kind = tool.kind;
            let min = kind.anchors().minimum();
            for n in [min, 10, 30] {
                let pts = points(n);
                let geom = Geometry {
                    frame: &stage.frame,
                    points: &pts,
                    options: &opts,
                    candles: &stage.candles,
                    text: Some("test"),
                };
                let parts = parts(kind, false, geom);
                assert!(
                    !parts.is_empty(),
                    "{kind:?} with {n} points produced nothing"
                );
                assert_finite(&parts, kind);
            }
        }
    }

    #[test]
    fn every_options_field_is_read() {
        let stage = Stage::ramp(40, 120.0, 0.25);

        // extend: a ray, a channel, and an extended line all honour it.
        let opts_extend = DrawingOptions {
            extend: Some(crate::drawing::Extend::Both),
            ..DrawingOptions::default()
        };
        let pts = points(2);
        let geom = Geometry {
            frame: &stage.frame,
            points: &pts,
            options: &opts_extend,
            candles: &stage.candles,
            text: None,
        };
        let with_extend = parts(DrawingKind::Trendline, false, geom);
        let base_opts = DrawingOptions::default();
        let geom_base = Geometry {
            frame: &stage.frame,
            points: &pts,
            options: &base_opts,
            candles: &stage.candles,
            text: None,
        };
        let without_extend = parts(DrawingKind::Trendline, false, geom_base);
        assert!(
            format!("{with_extend:?}") != format!("{without_extend:?}"),
            "extend was not read by trendline"
        );

        // reverse: a fib retracement reads it.
        let opts_rev = DrawingOptions {
            reverse: true,
            ..DrawingOptions::default()
        };
        let geom_rev = Geometry {
            frame: &stage.frame,
            points: &pts,
            options: &opts_rev,
            candles: &stage.candles,
            text: None,
        };
        let reversed = parts(DrawingKind::Fib, false, geom_rev);
        let normal = parts(DrawingKind::Fib, false, geom_base);
        assert!(
            format!("{reversed:?}") != format!("{normal:?}"),
            "reverse was not read by fib retracement"
        );

        // level_profile: a fib retracement reads it.
        let opts_prof = DrawingOptions {
            level_profile: Some(crate::drawing::LevelProfile::Ote),
            ..DrawingOptions::default()
        };
        let geom_prof = Geometry {
            frame: &stage.frame,
            points: &pts,
            options: &opts_prof,
            candles: &stage.candles,
            text: None,
        };
        let profiled = parts(DrawingKind::Fib, false, geom_prof);
        assert!(
            format!("{profiled:?}") != format!("{normal:?}"),
            "level_profile was not read by fib retracement"
        );

        // closed: a polyline reads it.
        let opts_closed = DrawingOptions {
            closed: true,
            ..DrawingOptions::default()
        };
        let pts_many = points(5);
        let geom_closed = Geometry {
            frame: &stage.frame,
            points: &pts_many,
            options: &opts_closed,
            candles: &stage.candles,
            text: None,
        };
        let geom_open = Geometry {
            frame: &stage.frame,
            points: &pts_many,
            options: &base_opts,
            candles: &stage.candles,
            text: None,
        };
        let closed = parts(DrawingKind::Polyline, false, geom_closed);
        let open = parts(DrawingKind::Polyline, false, geom_open);
        assert!(
            format!("{closed:?}") != format!("{open:?}"),
            "closed was not read by polyline"
        );
    }

    #[test]
    fn a_setup_band_keeps_a_visible_width_on_a_wide_window() {
        // A thesis drawn on 5m stores a bar-count width; on a 200-bar window
        // that span is one pixel. The band must still be readable without the
        // trader having to zoom in, and must never spill into the price axis.
        let stage = Stage::ramp(200, 100.0, 0.1);
        let options = crate::drawing::DrawingOptions::default();
        let start = stage.ms(199);
        let points = [(start, 110.0), (start + BAR_NS as f64 / 1_000_000.0, 108.0)];
        let geometry = crate::draw::Geometry {
            text: Some("thesis ENTRY"),
            ..stage.geometry(&points, &options)
        };
        let parts = parts(DrawingKind::DemandZone, false, geometry);
        let rect = parts
            .iter()
            .find_map(|part| match part {
                DrawingPart::Rect { .. } => Some(part),
                _ => None,
            })
            .expect("a setup band is a filled rect");
        let DrawingPart::Rect { x, w, .. } = rect else {
            unreachable!()
        };
        let plot = stage.frame.plot;
        assert!(*w >= (plot.w * 0.12).max(72.0), "band collapsed to {w}px");
        assert!(*x >= plot.x && *x + *w <= plot.x + plot.w, "band left the plot");
    }

    #[test]
    fn a_rect_is_a_zone_that_carries_its_own_edge_prices_and_a_name() {
        // 20 M5 bars closing 100.00 -> 119.00, so the band 101..103 is traded
        // through: bar 3 (close 103, low 102.75) is the last touch inside the
        // box, and everything right of it is what price has not tested yet.
        let stage = Stage::ramp(20, 100.0, 1.0);
        let options = crate::drawing::DrawingOptions::default();
        let points = [(stage.ms(2), 103.0), (stage.ms(10), 101.0)];
        let geometry = crate::draw::Geometry {
            text: Some("demand"),
            ..stage.geometry(&points, &options)
        };
        let parts = parts(DrawingKind::Rect, false, geometry);
        let zone = parts
            .iter()
            .find(|part| matches!(part, DrawingPart::Zone { .. }))
            .expect("a rect draws a zone");
        let DrawingPart::Zone {
            top_label,
            bottom_label,
            fresh_from,
            y,
            h,
            ..
        } = zone
        else {
            unreachable!()
        };
        assert_eq!(top_label, "103.00");
        assert_eq!(bottom_label, "101.00");
        assert!(fresh_from.is_some(), "a tested zone has a spent portion");
        assert!(*h > 0.0);
        // Canvas y runs down, so the *higher* price is the smaller y. A zone
        // whose top is its low edge is a band drawn one price off.
        assert!(*y < stage.frame.y_at(101.0));
        assert!(
            parts
                .iter()
                .any(|part| matches!(part, DrawingPart::Text { text, .. } if text == "demand")),
            "the label is drawn beside the box, not lost"
        );
    }

    #[test]
    fn a_band_the_series_never_touched_is_fresh_from_its_left_edge() {
        // flat(10, 100.0) trades 99.75..100.25 under a 0..200 window, so a band
        // at 120..130 has nothing tested in it. `None` is the answer, and the
        // shell reads it as "fill the whole thing solid".
        let stage = Stage::flat(10, 100.0);
        let options = crate::drawing::DrawingOptions::default();
        let parts = parts(
            DrawingKind::Rect,
            false,
            stage.geometry(&[(stage.ms(1), 130.0), (stage.ms(8), 120.0)], &options),
        );
        let DrawingPart::Zone { fresh_from, .. } = &parts[0] else {
            panic!("expected a zone, got {:?}", parts[0]);
        };
        assert!(fresh_from.is_none());
    }

    #[test]
    fn a_zone_whose_last_touch_is_its_own_edge_fills_to_the_box_and_not_past_it() {
        // The same 20-bar ramp in a box that stops at bar 3. Bar 3 is the last bar
        // to trade into 101..103, so the untested edge the raw measure reports is
        // bar 4's x -- one bar *outside* the box and still inside the plot, which
        // is precisely the ~45px smear `docs/31` forbids: quiet fill painted past
        // the zone's own border. The part must not carry it.
        let stage = Stage::ramp(20, 100.0, 1.0);
        let options = crate::drawing::DrawingOptions::default();
        let points = [(stage.ms(2), 103.0), (stage.ms(3), 101.0)];
        let parts = parts(DrawingKind::Rect, false, stage.geometry(&points, &options));
        let DrawingPart::Zone {
            x, w, fresh_from, ..
        } = &parts[0]
        else {
            panic!("expected a zone, got {:?}", parts[0]);
        };
        // The fixture has to overshoot, or the assertion below proves nothing.
        let past_the_box = stage.frame.x_at_ms(stage.ms(4));
        assert!(
            past_the_box > *x + *w,
            "the bar after the last touch sits past the box: {past_the_box} vs {}",
            *x + *w
        );
        assert_eq!(
            *fresh_from,
            Some(*x + *w),
            "the fill edge stops at the box's right edge, not at the plot's"
        );
    }

    #[test]
    fn a_point_zone_is_still_a_zone_with_its_price_and_its_fill_edge() {
        // Both anchors at one price: the leg a thesis emits most often. `h` is
        // zero, the two labels are the same number, and bars 2..6 still hold a
        // touch (bar 3), so it still gets a fill edge -- inside its own box.
        let stage = Stage::ramp(20, 100.0, 1.0);
        let options = crate::drawing::DrawingOptions::default();
        let points = [(stage.ms(2), 103.0), (stage.ms(6), 103.0)];
        let parts = parts(DrawingKind::Rect, false, stage.geometry(&points, &options));
        let DrawingPart::Zone {
            x,
            y: _,
            w,
            h,
            fresh_from,
            top_label,
            bottom_label,
        } = &parts[0]
        else {
            panic!("expected a zone, got {:?}", parts[0]);
        };
        assert_eq!(*h, 0.0, "a one-price zone has no height to draw");
        assert_eq!(*top_label, "103.00");
        assert_eq!(top_label, bottom_label, "one price, one number twice");
        assert!(
            fresh_from.is_some_and(|edge| edge <= *x + *w),
            "a point zone cannot smear either: {fresh_from:?} in {}..={}",
            *x,
            *x + *w
        );
    }

    #[test]
    fn a_price_range_is_the_same_zone_part_as_a_rect() {
        // Two kinds, one treatment: a supply/demand area drawn as a full-width
        // band must not read differently from the same area dragged as a box.
        let stage = Stage::ramp(20, 100.0, 1.0);
        let options = crate::drawing::DrawingOptions::default();
        let parts = parts(
            DrawingKind::PriceRange,
            false,
            stage.geometry(&[(stage.ms(2), 103.0), (stage.ms(10), 101.0)], &options),
        );
        assert!(
            parts
                .iter()
                .any(|part| matches!(part, DrawingPart::Zone { .. })),
            "price_range still draws a Rect: {parts:?}"
        );
        assert!(
            !parts
                .iter()
                .any(|part| matches!(part, DrawingPart::Text { .. })),
            "the left-edge labels are the part's tags now"
        );
    }
}

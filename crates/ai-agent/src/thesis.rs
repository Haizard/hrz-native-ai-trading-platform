//! The explainable-thesis object (`docs/09`).
//!
//! ## The one rule this module enforces
//!
//! > The narrative is generated **from** the structured numeric fields, never
//! > the other way around. The numbers are ground truth; the prose explains
//! > them.
//!
//! That rule exists because of a measured behaviour of the configured model:
//! given `103250.5` in a tool result, it wrote `$103,250.50` back. A pipeline
//! that recovered numbers by parsing the model's prose would therefore be
//! parsing reformatted, rounded, sometimes invented values. So the structured
//! fields are what the model fills in via a tool call, and the prose is written
//! afterwards from those fields.
//!
//! ## What is recomputed rather than trusted
//!
//! [`TradeThesis::finalize`] recalculates every derived field from the
//! primitives:
//!
//! * `risk_reward` from entry/stop/target -- the model's own arithmetic is
//!   discarded entirely;
//! * `confidence_pct` is clamped to 0..100;
//! * levels are checked against the prices actually observed in tool results
//!   (see [`PriceRange`]), which is what turns "the model typed a plausible
//!   number" into "the number is reconcilable with the data".
//!
//! A thesis that fails the structural checks is rejected with
//! [`AgentError::Ungrounded`] rather than quietly repaired: a long whose stop is
//! above its entry is not a thesis with a minor arithmetic slip.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::error::AgentError;
use crate::llm_client::ToolSpec;

/// Smallest gap between entry and stop that counts as risk, as a fraction of
/// the entry price. `0.0002` is two basis points.
///
/// Purely a sanity floor. It exists because a live run placed the stop exactly
/// on the swept level -- 0.7bp below entry -- and the recomputed R came out at
/// 44, which is the kind of number that makes the whole thesis look
/// fabricated. It is set loose on purpose: this catches stops that are noise,
/// it does not tell the model how wide a stop should be.
pub const MIN_RISK_FRACTION: f64 = 0.0002;

/// Smallest zone height as a fraction of the entry-to-stop distance. A band
/// thinner than this is a single price wearing a zone's clothes, and the
/// honest way to say one price is one price (`low == high`).
pub const MIN_ZONE_FRACTION: f64 = 0.05;

/// Which way the thesis points.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Bias {
    /// Expecting price to rise.
    Long,
    /// Expecting price to fall.
    Short,
    /// No directional view -- a "stand aside" thesis.
    None,
}

impl Bias {
    /// Parse from a model-supplied string.
    #[must_use]
    pub fn parse(text: &str) -> Self {
        match text.trim().to_ascii_lowercase().as_str() {
            "long" | "buy" | "bullish" => Self::Long,
            "short" | "sell" | "bearish" => Self::Short,
            _ => Self::None,
        }
    }

    /// Whether this bias implies a direction.
    #[must_use]
    pub fn is_directional(self) -> bool {
        !matches!(self, Self::None)
    }
}

/// Whether a condition held.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CheckStatus {
    /// The condition held.
    Pass,
    /// The condition did not hold.
    Fail,
    /// It could not be evaluated -- no data, or the method does not cover it.
    ///
    /// Distinct from [`CheckStatus::Fail`] on purpose. "Absorption absent" and
    /// "absorption undetectable in this window" are different statements and
    /// collapsing them is how an agent talks itself into a setup that was never
    /// actually confirmed.
    Unknown,
}

impl CheckStatus {
    /// A short mark for rendering: tick, cross, question mark.
    #[must_use]
    pub fn mark(self) -> &'static str {
        match self {
            Self::Pass => "PASS",
            Self::Fail => "FAIL",
            Self::Unknown => "UNKNOWN",
        }
    }
}

/// One evaluated condition, with where its number came from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConditionCheck {
    /// What was checked.
    pub label: String,
    /// Whether it held.
    pub status: CheckStatus,
    /// Human-readable detail, ideally naming the observed value.
    pub detail: String,
    /// The number that decided it, when there is one.
    pub observed: Option<f64>,
    /// The tool (or skill rule) the number came from.
    pub source: String,
}

/// A skill rule that cannot be evaluated with the tools and indicators
/// available on this chart.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AnalysisGap {
    /// Name and version of the skill containing the rule.
    pub skill: String,
    /// The exact skill rule that could not be evaluated.
    pub rule: String,
    /// Exact check labels whose status depends on this rule.
    #[serde(default)]
    pub affected_check_labels: Vec<String>,
    /// The calculation or detection logic that is missing.
    pub missing_logic: String,
    /// Why the current tools and attached indicator readings cannot provide it.
    pub why_unavailable: String,
    /// A concrete request the user can send to the indicator builder.
    pub concept_indicator_request: String,
}

/// One tool call and its raw result, kept for audit.
///
/// `docs/09`'s done criteria require every numeric field in a thesis to be
/// traceable to a specific tool call, logged alongside it. This is that log.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolTrace {
    /// Tool name.
    pub tool: String,
    /// Arguments the model supplied.
    pub args: Value,
    /// The result returned.
    pub result: Value,
}

/// A price *area*: the way a trader actually marks a level.
///
/// `low == high` is legal and means exactly one price, so nothing that today
/// reports a single number has to invent a second edge to keep working. The
/// edges are normalised by `new`, so a model that answers `{"low": 103_200,
/// "high": 102_800}` describes the same band as the other way round.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(from = "ZoneInput")]
pub struct PriceZone {
    /// Lower edge.
    pub low: f64,
    /// Upper edge.
    pub high: f64,
}

impl PriceZone {
    /// Both edges, ordered -- whichever way round the model wrote them.
    #[must_use]
    pub fn new(low: f64, high: f64) -> Self {
        Self {
            low: low.min(high),
            high: low.max(high),
        }
    }

    /// One price, wearing no band.
    #[must_use]
    pub const fn point(value: f64) -> Self {
        Self {
            low: value,
            high: value,
        }
    }

    /// The centre, which is what the arithmetic uses: an R computed from the
    /// far edge of a fat entry zone would flatter the trade.
    #[must_use]
    pub fn midpoint(&self) -> f64 {
        (self.low + self.high) / 2.0
    }

    /// The width of the band; zero for a one-price zone.
    #[must_use]
    pub fn height(&self) -> f64 {
        self.high - self.low
    }

    /// Whether this leg is a single price rather than an area.
    #[must_use]
    pub fn is_point(&self) -> bool {
        self.low == self.high
    }

    /// One number for a one-price zone, a range otherwise. Every prose
    /// consumer (narrative, memory, CLI, card) goes through this so the three
    /// of them cannot disagree about what the plan was.
    #[must_use]
    pub fn describe(&self) -> String {
        if self.is_point() {
            format!("{:.4}", self.low)
        } else {
            format!("{:.4} -> {:.4}", self.low, self.high)
        }
    }
}

impl Default for PriceZone {
    /// The "no levels" a `Bias::None` thesis carries. `finalize` zeroes to
    /// this, so a consumer that reads the legs without checking the direction
    /// sees nothing usable rather than a band around zero.
    fn default() -> Self {
        Self::point(0.0)
    }
}

/// The two shapes a leg arrives in, on the wire and in stored rows.
///
/// A bare number is one price; a `{low, high}` pair is an area. `serde` cannot
/// express that with a plain struct derive, so `PriceZone` reads through this
/// untagged enum instead -- the same tolerance `parse_zone` gives the model's
/// tool call, extended to a stored thesis deserialising from JSON.
#[derive(Deserialize)]
#[serde(untagged)]
enum ZoneInput {
    Point(f64),
    Area { low: f64, high: f64 },
}

impl From<ZoneInput> for PriceZone {
    fn from(input: ZoneInput) -> Self {
        match input {
            ZoneInput::Point(value) => Self::point(value),
            ZoneInput::Area { low, high } => Self::new(low, high),
        }
    }
}

/// The explainable thesis.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TradeThesis {
    /// Symbol analysed.
    pub symbol: String,
    /// The timeframe the entry decision was made on.
    pub timeframe: String,
    /// Direction.
    pub direction: Bias,
    /// Confidence, 0..100.
    pub confidence_pct: f64,
    /// True when the setup is pending: wait for price to reach the entry.
    #[serde(default)]
    pub pending: bool,
    /// Optional number of minutes the pending entry stays valid.
    #[serde(default)]
    pub wait_minutes: Option<u32>,
    /// Higher-timeframe context checks.
    pub higher_timeframe_checks: Vec<ConditionCheck>,
    /// Order-flow checks on the decision timeframe.
    pub order_flow_checks: Vec<ConditionCheck>,
    /// Missing skill logic that blocks a reliable directional thesis.
    #[serde(default)]
    pub analysis_gaps: Vec<AnalysisGap>,
    /// Planned entry area.
    pub entry: PriceZone,
    /// Planned stop area -- the invalidation *level*, which is why the
    /// narrative keeps the `invalidation` sentence for the why.
    pub stop: PriceZone,
    /// Planned target area.
    pub target: PriceZone,
    /// Reward-to-risk, recomputed in Rust.
    pub risk_reward: f64,
    /// What would prove the thesis wrong.
    pub invalidation: String,
    /// The skill that produced this, as `name vVersion`.
    pub skill_used: Option<String>,
    /// How many similar setups fired historically.
    pub historical_similar_setups: Option<u32>,
    /// Their win rate, 0..1.
    pub historical_win_rate: Option<f64>,
    /// Prose explanation, generated last from the fields above.
    pub narrative: String,
    /// Every tool call and result behind this thesis.
    pub provenance: Vec<ToolTrace>,
}

impl TradeThesis {
    /// Every check, higher-timeframe first.
    #[must_use]
    pub fn all_checks(&self) -> Vec<&ConditionCheck> {
        self.higher_timeframe_checks
            .iter()
            .chain(self.order_flow_checks.iter())
            .collect()
    }

    /// How many checks passed, failed and were unknown.
    #[must_use]
    pub fn check_tally(&self) -> (usize, usize, usize) {
        let mut passed = 0;
        let mut failed = 0;
        let mut unknown = 0;
        for check in self.all_checks() {
            match check.status {
                CheckStatus::Pass => passed += 1,
                CheckStatus::Fail => failed += 1,
                CheckStatus::Unknown => unknown += 1,
            }
        }
        (passed, failed, unknown)
    }

    /// Whether any check outright failed.
    #[must_use]
    pub fn has_failed_check(&self) -> bool {
        self.check_tally().1 > 0
    }

    /// Withhold a trade plan when a selected skill needs unsupported logic.
    pub fn withhold_for_analysis_gaps(&mut self) {
        for gap in &self.analysis_gaps {
            for check in self
                .higher_timeframe_checks
                .iter_mut()
                .chain(self.order_flow_checks.iter_mut())
            {
                if gap
                    .affected_check_labels
                    .iter()
                    .any(|label| label.eq_ignore_ascii_case(&check.label))
                {
                    check.status = CheckStatus::Unknown;
                    check.detail = format!(
                        "Not evaluated: required logic is unavailable. {}",
                        gap.missing_logic
                    );
                }
            }
        }
        self.direction = Bias::None;
        self.pending = false;
        self.wait_minutes = None;
        self.entry = PriceZone::default();
        self.stop = PriceZone::default();
        self.target = PriceZone::default();
        self.risk_reward = 0.0;
        self.invalidation =
            "analysis blocked until the missing skill logic is supplied by an attached indicator"
                .into();

        let mut lines = vec![
            "Analysis is blocked; no trade setup is issued until the missing skill logic is available.".to_string(),
        ];
        for gap in &self.analysis_gaps {
            lines.push(format!(
                "{} — rule: {}. Missing: {}. Why unavailable: {}. Create an indicator for: {}",
                gap.skill,
                gap.rule,
                gap.missing_logic,
                gap.why_unavailable,
                gap.concept_indicator_request
            ));
        }
        lines.push(
            "After creating and attaching the indicator to this chart, rerun the selected skill."
                .into(),
        );
        self.narrative = lines.join("\n\n");
    }

    /// Whether this is a pending setup waiting for price to reach the entry.
    ///
    /// A pending thesis keeps its levels but is not an immediate instruction.
    /// Its target may legitimately sit outside the candles read so far, so
    /// time-proximity grounding is relaxed while price sanity is not.
    #[must_use]
    pub const fn is_pending(&self) -> bool {
        self.pending
    }

    /// Recompute derived fields and verify the thesis is internally coherent.
    ///
    /// A [`Bias::None`] thesis is exempt from the level checks. A model that
    /// examined the data and concluded there is no setup is giving the most
    /// valuable answer there is, and it has no entry, stop or target to
    /// report -- requiring one would force it to invent a trade it had
    /// correctly ruled out. Its levels are zeroed so a consumer reading them
    /// without checking the direction sees "no levels", not "levels at zero".
    ///
    /// # Errors
    /// [`AgentError::Ungrounded`] when a number is non-finite, when the
    /// stop/target sit on the wrong side of entry for the direction, or when a
    /// level cannot be reconciled with anything the tools reported.
    pub fn finalize(&mut self, observed: &PriceRange) -> Result<(), AgentError> {
        self.confidence_pct = self.confidence_pct.clamp(0.0, 100.0);
        if !self.confidence_pct.is_finite() {
            self.confidence_pct = 0.0;
        }

        if !self.direction.is_directional() {
            self.entry = PriceZone::default();
            self.stop = PriceZone::default();
            self.target = PriceZone::default();
            self.risk_reward = 0.0;
            return Ok(());
        }

        // Normalise once, here, so every rule below can read the legs as
        // ordered and `low <= high` stops being a check.
        self.entry = PriceZone::new(self.entry.low, self.entry.high);
        self.stop = PriceZone::new(self.stop.low, self.stop.high);
        self.target = PriceZone::new(self.target.low, self.target.high);

        for (name, zone) in [
            ("entry", self.entry),
            ("stop", self.stop),
            ("target", self.target),
        ] {
            for (edge, value) in [("low", zone.low), ("high", zone.high)] {
                if !value.is_finite() || value <= 0.0 {
                    return Err(AgentError::Ungrounded(format!(
                        "{name}.{edge} is {value}, which is not a usable price"
                    )));
                }
            }
        }

        // Structural sanity, now stated as non-overlap: a stop that reaches
        // into the entry area is not a stop, it is the entry. `stop.high <=
        // entry.low` says "entirely under it", which also refuses a stop
        // parked above a long's entry without a second branch.
        {
            let long = matches!(self.direction, Bias::Long);
            let stop_clear = if long {
                self.stop.high <= self.entry.low
            } else {
                self.stop.low >= self.entry.high
            };
            let target_clear = if long {
                self.target.low >= self.entry.high
            } else {
                self.target.high <= self.entry.low
            };
            if !stop_clear {
                return Err(AgentError::Ungrounded(format!(
                    "{:?} thesis has entry {} and stop {}: the stop is on the wrong side",
                    self.direction,
                    self.entry.describe(),
                    self.stop.describe()
                )));
            }
            if !target_clear {
                return Err(AgentError::Ungrounded(format!(
                    "{:?} thesis has entry {} and target {}: the target is on the wrong side",
                    self.direction,
                    self.entry.describe(),
                    self.target.describe()
                )));
            }

            // Midpoint to midpoint: the size of the trade is the distance
            // between the two levels as the trader means them, not between
            // whichever edges happen to be closest.
            let risk = if long {
                self.entry.midpoint() - self.stop.midpoint()
            } else {
                self.stop.midpoint() - self.entry.midpoint()
            };
            let reward = if long {
                self.target.midpoint() - self.entry.midpoint()
            } else {
                self.entry.midpoint() - self.target.midpoint()
            };

            let min_risk = self.entry.midpoint() * MIN_RISK_FRACTION;
            if risk < min_risk {
                return Err(AgentError::Ungrounded(format!(
                    "{:?} thesis risks {} between entry {} and stop {}, which is under \
                     the {} minimum ({:.4}): the stop may sit on a level, but it must sit \
                     beyond it with room",
                    self.direction,
                    risk,
                    self.entry.describe(),
                    self.stop.describe(),
                    MIN_RISK_FRACTION,
                    min_risk
                )));
            }

            // A zone thinner than 5% of the risk is decoration. Refusing it
            // (rather than silently widening) is what keeps the marks on the
            // chart the ones the trade was actually taken at.
            for (name, zone) in [
                ("entry", self.entry),
                ("stop", self.stop),
                ("target", self.target),
            ] {
                if zone.is_point() {
                    continue;
                }
                let min_height = risk * MIN_ZONE_FRACTION;
                if zone.height() < min_height {
                    return Err(AgentError::Ungrounded(format!(
                        "{name} spans {} (height {:.4}), thinner than {:.4}, which is {} of \
                         the {:.4} entry-to-stop distance: to price one level exactly, give \
                         the same number for both edges",
                        zone.describe(),
                        zone.height(),
                        min_height,
                        MIN_ZONE_FRACTION,
                        risk
                    )));
                }
            }

            self.risk_reward = reward / risk;
        }

        if !self.risk_reward.is_finite() {
            self.risk_reward = 0.0;
        }

        // Grounding: every edge is a claim about the data, so every edge is
        // checked. Three prices became six numbers, and a fat zone whose far
        // edge is invented is exactly as ungrounded as an invented price was.
        // A pending setup may wait for prices the run has not traded yet, so
        // its target (and sometimes its entry) is legitimately outside the
        // observed window. Structural sanity above still applies; only the
        // "was this price actually seen?" check is relaxed.
        if !self.pending {
            for (name, zone) in [
                ("entry", self.entry),
                ("stop", self.stop),
                ("target", self.target),
            ] {
                observed.check(&format!("{name}.low"), zone.low)?;
                observed.check(&format!("{name}.high"), zone.high)?;
            }
        }

        Ok(())
    }

    /// Withhold the plan and keep the read.
    ///
    /// Used when a submitted thesis fails grounding on the run's last turn: the
    /// levels it proposed may not reach a card, so they become the zeroed band a
    /// directionless thesis carries -- the same shape [`Bias::None`] leaves --
    /// and the narrative keeps the analysis, with the refusal stated ahead of it.
    /// The numbers that could not be reconciled are written out rather than
    /// dropped: a reader has to be able to see what was refused.
    pub fn stand_aside(&mut self, reason: &str) {
        let proposed = format!(
            "entry {}, stop {}, target {}",
            self.entry.describe(),
            self.stop.describe(),
            self.target.describe()
        );
        self.direction = Bias::None;
        self.entry = PriceZone::default();
        self.stop = PriceZone::default();
        self.target = PriceZone::default();
        self.risk_reward = 0.0;
        let first = format!(
            "No plan is given: {reason}. The levels proposed ({proposed}) could not be \
             reconciled with the charts this run read."
        );
        let words = self.narrative.trim();
        self.narrative = if words.is_empty() {
            first
        } else {
            format!("{first}\n\n{words}")
        };
        self.invalidation = format!("stand-aside: {reason}");
    }

    /// A deterministic narrative, used when the model cannot be asked for one.
    ///
    /// Every sentence is built from the structured fields, so this is a valid
    /// (if flat) narrative rather than a placeholder. It is also the control
    /// against which a model-written narrative can be sanity-checked by a human.
    #[must_use]
    pub fn fallback_narrative(&self) -> String {
        let (passed, failed, unknown) = self.check_tally();
        let mut out = format!(
            "{} on {} ({}): {:?} bias at {:.1}% confidence.\n",
            self.symbol,
            self.timeframe,
            self.direction_mark(),
            self.direction,
            self.confidence_pct
        );

        if self.direction.is_directional() {
            out.push_str(&format!(
                "Entry {}, stop {}, target {} -> {:.2}R.\n",
                self.entry.describe(),
                self.stop.describe(),
                self.target.describe(),
                self.risk_reward
            ));
            if self.pending {
                match self.wait_minutes {
                    Some(minutes) => out.push_str(&format!(
                        "Pending setup: wait up to {minutes} minutes for price to reach the entry area; no immediate entry.\n"
                    )),
                    None => out.push_str("Pending setup: wait for price to reach the entry area; no immediate entry.\n"),
                }
            }
        } else {
            out.push_str("No trade: the conditions for a setup were not met.\n");
        }

        out.push_str(&format!(
            "Checks: {passed} passed, {failed} failed, {unknown} unknown.\n"
        ));
        for check in self.all_checks() {
            let observed = check
                .observed
                .map(|v| format!(" (observed {v:.4} via {})", check.source))
                .unwrap_or_else(|| format!(" (via {})", check.source));
            out.push_str(&format!(
                "  [{}] {}: {}{}\n",
                check.status.mark(),
                check.label,
                check.detail,
                observed
            ));
        }

        if !self.invalidation.is_empty() {
            out.push_str(&format!("Invalidation: {}\n", self.invalidation));
        }
        if let Some(skill) = &self.skill_used {
            out.push_str(&format!("Skill: {skill}\n"));
        }
        if let (Some(count), Some(rate)) =
            (self.historical_similar_setups, self.historical_win_rate)
        {
            out.push_str(&format!(
                "Historically: {count} similar setups, {:.1}% win rate.\n",
                rate * 100.0
            ));
        }
        out
    }

    fn direction_mark(&self) -> &'static str {
        match self.direction {
            Bias::Long => "long",
            Bias::Short => "short",
            Bias::None => "no-direction",
        }
    }
}

// ---------------------------------------------------------------------------
// Observed price range -- the grounding evidence
// ---------------------------------------------------------------------------

/// The span of prices the tools actually reported.
///
/// Populated by walking every tool result for numeric fields whose *name* says
/// they are a price. Key-name matching rather than "any number in the payload"
/// matters: totals, counts and ratios are numbers too, and treating CVD or a
/// volume total as a price would widen the range until it accepted anything.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PriceRange {
    min: Option<f64>,
    max: Option<f64>,
    samples: usize,
}

/// JSON keys whose values are prices.
const PRICE_KEYS: &[&str] = &[
    "price",
    "poc",
    "vah",
    "val",
    "vwap",
    "open",
    "high",
    "low",
    "close",
    "o",
    "h",
    "l",
    "c",
    "price_level",
    // Zone edges. `top`/`bottom` are what the tools actually emit:
    // `detect_zones` renames the analytics region's `price_low`/`price_high`
    // to `top`/`bottom` at the tool boundary, and the S/R rows are built with
    // `top`/`bottom` natively. `price_low`/`price_high` are admitted as the
    // serde field names of analytics-core's `Region` itself -- no tool result
    // emits them as keys today. A thesis leg must be citable from the
    // reported area, not only from the midpoint someone chose to quote.
    "top",
    "bottom",
    "price_low",
    "price_high",
    "level",
    "nearest_above",
    "nearest_below",
    "nearest_liquidity_above",
    "nearest_liquidity_below",
    "swing_highs",
    "swing_lows",
    "high_volume_nodes",
    "low_volume_nodes",
];

impl PriceRange {
    /// An empty range, which accepts everything.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Fold one tool result into the range.
    pub fn observe_result(&mut self, result: &Value) {
        self.walk(result, None);
    }

    /// Whether any price has been observed.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.min.is_none() || self.max.is_none()
    }

    /// Lowest observed price.
    #[must_use]
    pub fn min(&self) -> Option<f64> {
        self.min
    }

    /// Highest observed price.
    #[must_use]
    pub fn max(&self) -> Option<f64> {
        self.max
    }

    /// Number of price samples folded in.
    #[must_use]
    pub fn samples(&self) -> usize {
        self.samples
    }

    /// Verify a level is reconcilable with what was observed.
    ///
    /// The band is deliberately generous (20% below the lowest observed price,
    /// 25% above the highest): a target may legitimately sit beyond the
    /// window's high, and a stop below its low. What it catches is the failure
    /// mode that matters -- a level from a different symbol, a different
    /// regime, or nowhere near the data at all.
    ///
    /// # Errors
    /// [`AgentError::Ungrounded`] when the level falls outside the band.
    pub fn check(&self, field: &str, value: f64) -> Result<(), AgentError> {
        let (Some(min), Some(max)) = (self.min, self.max) else {
            return Ok(());
        };
        let lower = min * 0.8;
        let upper = max * 1.25;
        if value < lower || value > upper {
            return Err(AgentError::Ungrounded(format!(
                "{field} is {value:.4}, but every price the tools reported lies in \
                 [{min:.4}, {max:.4}] (accepted band [{lower:.4}, {upper:.4}])"
            )));
        }
        Ok(())
    }

    fn walk(&mut self, value: &Value, key: Option<&str>) {
        match value {
            Value::Number(number) => {
                let is_price_key = key.is_some_and(|k| PRICE_KEYS.contains(&k));
                if is_price_key {
                    if let Some(number) = number.as_f64().filter(|v| v.is_finite() && *v > 0.0) {
                        self.min = Some(self.min.map_or(number, |m: f64| m.min(number)));
                        self.max = Some(self.max.map_or(number, |m: f64| m.max(number)));
                        self.samples += 1;
                    }
                }
            }
            Value::Object(map) => {
                for (key, value) in map {
                    self.walk(value, Some(key.as_str()));
                }
            }
            Value::Array(items) => {
                for item in items {
                    self.walk(item, key);
                }
            }
            _ => {}
        }
    }
}

// ---------------------------------------------------------------------------
// The submit_thesis tool
// ---------------------------------------------------------------------------

/// The name of the tool the model must call to deliver a thesis.
pub const SUBMIT_THESIS: &str = "submit_thesis";

/// The `submit_thesis` schema.
///
/// This is how the thesis becomes structured *before* any prose exists: the
/// model fills fields, not sentences.
#[must_use]
pub fn submit_thesis_spec() -> ToolSpec {
    ToolSpec {
        name: SUBMIT_THESIS.into(),
        description: "Deliver your final answer as a structured trade thesis. Call this \
            exactly once, after you have the tool results you need. All required fields \
            must be present, including confidence_pct: a number from 0 to 100. Set pending=true \
            (or status='pending') when the setup is not live yet and price must reach \
            the entry first; wait_minutes may say how long the pending entry stays valid. \
            For a directional thesis, provide explicit entry, stop and target price \
            zones; use low/high bands when the analysis supports an area and do not \
            invent a band around a single supported price. A stand-aside thesis must \
            not invent levels. If a selected skill requires logic unavailable from the \
            offered tools and attached indicators, report it in analysis_gaps, set \
            direction to none, and provide no trade plan. Use the advanced research report as contextual evidence, \
            not as a standalone directional signal or proof of edge. Copy numbers \
            verbatim from tool output -- never round, reformat or estimate them."
            .into(),
        input_schema: check_schema(),
        exposed_tool: None, // Always exposed
    }
}

fn check_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "symbol": {"type": "string", "description": "e.g. BTCUSDT"},
            "timeframe": {"type": "string", "description": "The timeframe the entry decision was made on"},
            "direction": {"type": "string", "enum": ["long", "short", "none"]},
            "confidence_pct": {"type": "number", "minimum": 0, "maximum": 100},
            "pending": {"type": "boolean", "description": "true when the setup is waiting for price to reach the entry; target may be outside the observed window"},
            "status": {"type": "string", "enum": ["pending", "ready"], "description": "pending means wait for the entry"},
            "wait_minutes": {"type": "integer", "minimum": 1, "description": "How long a pending entry stays valid, e.g. 20"},
            "entry": zone_schema(),
            "stop": zone_schema(),
            "target": zone_schema(),
            "invalidation": {"type": "string", "description": "What would prove this wrong"},
            "higher_timeframe_checks": check_array_schema(),
            "order_flow_checks": check_array_schema(),
            "analysis_gaps": {
                "type": "array",
                "description": "Skill rules that cannot be evaluated using offered tools or attached indicator readings. Use [] when none.",
                "items": {
                    "type": "object",
                    "properties": {
                        "skill": {"type": "string"},
                        "rule": {"type": "string"},
                        "affected_check_labels": {
                            "type": "array",
                            "description": "Exact labels of thesis checks whose status depends on this unsupported rule.",
                            "items": {"type": "string"}
                        },
                        "missing_logic": {"type": "string"},
                        "why_unavailable": {"type": "string"},
                        "concept_indicator_request": {"type": "string"},
                    },
                    "required": ["skill", "rule", "affected_check_labels", "missing_logic", "why_unavailable", "concept_indicator_request"],
                }
            },
        },
        "required": [
            "symbol", "timeframe", "direction", "confidence_pct",
            "invalidation", "higher_timeframe_checks", "order_flow_checks",
            "analysis_gaps"
        ],
    })
}

/// One leg of the plan.
///
/// A bare number is legal and means both edges. The alternative -- forcing an
/// object -- would make a model that has decided "stop at 102000.00" invent a
/// second price to satisfy syntax, which is how invented levels get into a
/// thesis. `finalize` is where a wrong number is refused.
fn zone_schema() -> Value {
    json!({
        "description": "Required for directional theses only. Omit for direction=none \
        or unresolved analysis_gaps. A price area is {\"low\": .., \"high\": ..}; \
        a bare number means one price for both edges. Copy numbers verbatim from tool output.",
        "type": ["number", "object"],
        "properties": {
            "low": {"type": "number"},
            "high": {"type": "number"},
        },
        "required": ["low", "high"],
    })
}

/// The schema for one checked condition.
///
/// `status` is a three-way enum, not a boolean, and that is load-bearing.
/// The first cut of this schema used `passed: true|false`, and a live model
/// answered `"passed": false` on a condition whose detail read "tick data
/// unavailable; absorption check UNKNOWN" -- it had correctly determined the
/// condition was unevaluable, then had nowhere to say so except `false`, and
/// so reported a confident failure instead of an honest blank.
///
/// A boolean cannot express [`CheckStatus::Unknown`]. Making the model's
/// vocabulary match the internal one is what keeps "not checked" from being
/// recorded as "checked and failed".
fn check_array_schema() -> Value {
    json!({
        "type": "array",
        "items": {
            "type": "object",
            "properties": {
                "label": {"type": "string", "description": "Short name of the condition"},
                "status": {
                    "type": "string",
                    "enum": ["pass", "fail", "unknown"],
                    "description": "pass = the condition held. fail = it was evaluated \
                        and did not hold. unknown = it could not be evaluated at all \
                        (no data, tool reported available:false). Use unknown rather \
                        than fail whenever the data was missing.",
                },
                "detail": {"type": "string"},
                "observed": {
                    "description": "The number that decided it, if any",
                    "type": ["number", "null"],
                },
                "source": {"type": "string", "description": "Tool or rule the number came from"},
            },
            "required": ["label", "status", "detail"],
        },
    })
}

/// Parse the `submit_thesis` arguments into a thesis.
///
/// Tolerant on purpose: a missing `source` defaults to "unattributed" rather
/// than failing the call, because a thesis with an unattributed check is still
/// inspectable, whereas a rejected call produces nothing at all. The hard
/// checks (finite prices, coherent geometry) happen in
/// [`TradeThesis::finalize`], where failing is the right answer.
///
/// # Errors
/// [`AgentError::InvalidToolArgs`] when a required field is missing or of the
/// wrong type.
/// Find a confidence value anywhere in the tool arguments.
///
/// Providers rename and reformat this field more than any other. We accept any
/// key containing "confidence", numeric or percentage-string values, nested
/// objects, and finally derive the value from the check statuses in Rust. A
/// derived confidence is explicit in the narrative and is never presented as
/// the model's own claim.
fn confidence_from_args(args: &Value) -> f64 {
    fn numeric(value: &Value) -> Option<f64> {
        if let Some(number) = value.as_f64() {
            return Some(number);
        }
        if let Some(text) = value.as_str() {
            let cleaned = text.trim().trim_end_matches('%').trim();
            if let Ok(number) = cleaned.parse::<f64>() {
                return Some(number);
            }
            let parts: Vec<&str> = cleaned.split('/').collect();
            if parts.len() == 2 {
                if let (Ok(top), Ok(bottom)) = (
                    parts[0].trim().parse::<f64>(),
                    parts[1].trim().parse::<f64>(),
                ) {
                    if bottom > 0.0 {
                        return Some(top / bottom * 100.0);
                    }
                }
            }
        }
        None
    }

    fn walk(value: &Value, depth: usize) -> Option<f64> {
        if depth > 4 {
            return None;
        }
        match value {
            Value::Object(map) => {
                for (key, child) in map {
                    if key.to_ascii_lowercase().contains("confidence") {
                        if let Some(number) = numeric(child) {
                            return Some(number);
                        }
                        if let Some(nested) = walk(child, depth + 1) {
                            return Some(nested);
                        }
                    }
                }
                None
            }
            Value::Array(items) => items.iter().find_map(|item| walk(item, depth + 1)),
            _ => numeric(value),
        }
    }

    if let Some(value) = walk(args, 0) {
        return value.clamp(0.0, 100.0);
    }

    // Derive from the checks the model did cite. Each pass is evidence, each
    // unknown is half a claim, each failure is none.
    let mut total = 0.0_f64;
    let mut count = 0usize;
    for key in ["higher_timeframe_checks", "order_flow_checks"] {
        if let Some(items) = args.get(key).and_then(Value::as_array) {
            for item in items {
                let status = item
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown");
                total += match status {
                    "pass" => 1.0,
                    "fail" => 0.0,
                    _ => 0.5,
                };
                count += 1;
            }
        }
    }
    if count == 0 {
        0.0
    } else {
        (total / count as f64 * 100.0).clamp(0.0, 100.0)
    }
}

/// Parse and validate a `submit_thesis` tool call into a structured thesis.
pub fn parse_thesis(args: &Value) -> Result<TradeThesis, AgentError> {
    const TOOL: &str = SUBMIT_THESIS;

    let symbol = args
        .get("symbol")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let timeframe = args
        .get("timeframe")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let direction = Bias::parse(args.get("direction").and_then(Value::as_str).unwrap_or(""));
    let analysis_gaps = parse_analysis_gaps(args.get("analysis_gaps"))?;
    let no_plan = !direction.is_directional() || !analysis_gaps.is_empty();

    // Providers sometimes rename this field or send it as a numeric string.
    // Accept the common spellings rather than discarding an otherwise complete
    // thesis over a field name. A missing value is still refused: confidence is
    // the user-facing claim about the thesis and must come from the model.

    let zone = |key: &str| parse_zone(args.get(key));
    let missing_zone = |key: &str| {
        AgentError::InvalidToolArgs {
        tool: TOOL.into(),
        reason: format!(
            "`{key}` is required as a number, a {{\"low\": .., \"high\": ..}} pair, a [low, high] array, or {key}_low/{key}_high fields"
        ),
    }
    };

    let pending = args
        .get("pending")
        .and_then(Value::as_bool)
        .unwrap_or_else(|| {
            args.get("status")
                .and_then(Value::as_str)
                .is_some_and(|value| value.eq_ignore_ascii_case("pending"))
        });

    let wait_minutes = args
        .get("wait_minutes")
        .and_then(Value::as_u64)
        .and_then(|value| u32::try_from(value).ok());

    Ok(TradeThesis {
        pending,
        wait_minutes,
        symbol,
        timeframe,
        direction,
        confidence_pct: confidence_from_args(args),
        higher_timeframe_checks: parse_checks(args.get("higher_timeframe_checks")),
        order_flow_checks: parse_checks(args.get("order_flow_checks")),
        analysis_gaps,
        entry: zone("entry")
            .or_else(|| zone_from_edges(args, "entry"))
            .or_else(|| parse_zone(args.get("entry_price")))
            .or_else(|| no_plan.then(PriceZone::default))
            .ok_or_else(|| missing_zone("entry"))?,
        stop: zone("stop")
            .or_else(|| zone_from_edges(args, "stop"))
            .or_else(|| parse_zone(args.get("stop_price")))
            .or_else(|| no_plan.then(PriceZone::default))
            .ok_or_else(|| missing_zone("stop"))?,
        target: zone("target")
            .or_else(|| zone_from_edges(args, "target"))
            .or_else(|| parse_zone(args.get("target_price")))
            .or_else(|| no_plan.then(PriceZone::default))
            .ok_or_else(|| missing_zone("target"))?,
        // Recomputed by finalize(); zero here means "not yet derived", and
        // finalize always overwrites it before the thesis is returned.
        risk_reward: 0.0,
        invalidation: args
            .get("invalidation")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        skill_used: None,
        historical_similar_setups: None,
        historical_win_rate: None,
        narrative: String::new(),
        provenance: Vec::new(),
    })
}

/// Read one leg in either accepted shape.
///
/// Tolerant for the same reason as `parse_status`, which already bends for a
/// bare `"passed": true`: the wire is the model's, and a shape slip should not
/// discard an otherwise checkable thesis.
fn zone_number(value: &Value) -> Option<f64> {
    if let Some(number) = value.as_f64() {
        return Some(number);
    }
    if let Some(text) = value.as_str() {
        return text.trim().replace(',', "").parse::<f64>().ok();
    }
    None
}

fn zone_from_edges(args: &Value, prefix: &str) -> Option<PriceZone> {
    let low = args
        .get(format!("{prefix}_low"))
        .or_else(|| args.get(format!("{prefix}_min")))
        .and_then(zone_number);
    let high = args
        .get(format!("{prefix}_high"))
        .or_else(|| args.get(format!("{prefix}_max")))
        .and_then(zone_number);
    match (low, high) {
        (Some(low), Some(high)) => Some(PriceZone::new(low, high)),
        (Some(value), None) | (None, Some(value)) => Some(PriceZone::point(value)),
        _ => None,
    }
}

/// Read a price zone from whatever shape a provider actually sent.
///
/// The canonical shape is a number or `{"low": .., "high": ..}`, but live
/// providers send numeric strings, `[low, high]` arrays, `min`/`max` pairs and
/// split `*_low`/`*_high` fields. All of those are unambiguous prices, so they
/// are accepted rather than losing a complete thesis over formatting.
fn parse_zone(value: Option<&Value>) -> Option<PriceZone> {
    match value? {
        Value::Number(number) => number.as_f64().map(PriceZone::point),
        Value::String(text) => text
            .trim()
            .replace(',', "")
            .parse::<f64>()
            .ok()
            .map(PriceZone::point),
        Value::Array(items) => match items.as_slice() {
            [single] => zone_number(single).map(PriceZone::point),
            [first, second] => {
                let low = zone_number(first)?;
                let high = zone_number(second)?;
                Some(PriceZone::new(low, high))
            }
            _ => None,
        },
        Value::Object(map) => {
            let low = map
                .get("low")
                .or_else(|| map.get("min"))
                .or_else(|| map.get("from"))
                .and_then(zone_number);
            let high = map
                .get("high")
                .or_else(|| map.get("max"))
                .or_else(|| map.get("to"))
                .and_then(zone_number);
            match (low, high) {
                (Some(low), Some(high)) => Some(PriceZone::new(low, high)),
                (Some(value), None) | (None, Some(value)) => Some(PriceZone::point(value)),
                _ => map.get("price").and_then(zone_number).map(PriceZone::point),
            }
        }
        _ => None,
    }
}

/// Read a check's status, preferring `status` and falling back to `passed`.
///
/// `passed` is not in the schema any more, but models do emit it, and a
/// boolean-shaped answer is still an answer: `true` and `false` are
/// unambiguous. Only the third case is lost, which is the one the enum exists
/// to recover -- so the fallback is accepted, not treated as an error.
fn parse_status(item: &Value) -> CheckStatus {
    if let Some(status) = item.get("status").and_then(Value::as_str) {
        return match status.trim().to_ascii_lowercase().as_str() {
            "pass" | "passed" | "true" => CheckStatus::Pass,
            "fail" | "failed" | "false" => CheckStatus::Fail,
            // Anything unrecognised -- including "unknown" -- is Unknown. A
            // status we cannot read is not a status we can trust as a failure.
            _ => CheckStatus::Unknown,
        };
    }

    match item.get("passed").and_then(Value::as_bool) {
        Some(true) => CheckStatus::Pass,
        Some(false) => CheckStatus::Fail,
        // Absent entirely is Unknown rather than false: a hedging model is not
        // the same as a model reporting a failure.
        None => CheckStatus::Unknown,
    }
}

fn parse_checks(value: Option<&Value>) -> Vec<ConditionCheck> {
    let Some(items) = value.and_then(Value::as_array) else {
        return Vec::new();
    };

    items
        .iter()
        .filter_map(|item| {
            let label = item.get("label").and_then(Value::as_str)?;
            let status = parse_status(item);
            Some(ConditionCheck {
                label: label.to_string(),
                status,
                detail: item
                    .get("detail")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                observed: item.get("observed").and_then(Value::as_f64),
                source: item
                    .get("source")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("unattributed")
                    .to_string(),
            })
        })
        .collect()
}

fn parse_analysis_gaps(value: Option<&Value>) -> Result<Vec<AnalysisGap>, AgentError> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    if value.is_null() {
        return Ok(Vec::new());
    }
    let Some(items) = value.as_array() else {
        return Err(AgentError::InvalidToolArgs {
            tool: SUBMIT_THESIS.into(),
            reason: "`analysis_gaps` must be an array".into(),
        });
    };
    if items.len() > 8 {
        return Err(AgentError::InvalidToolArgs {
            tool: SUBMIT_THESIS.into(),
            reason: "`analysis_gaps` may contain at most 8 items".into(),
        });
    }

    items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let required = |field: &str, max_chars: usize| {
                item.get(field)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|text| !text.is_empty() && text.chars().count() <= max_chars)
                    .map(str::to_string)
                    .ok_or_else(|| AgentError::InvalidToolArgs {
                        tool: SUBMIT_THESIS.into(),
                        reason: format!(
                            "`analysis_gaps[{index}].{field}` must be non-empty and at most {max_chars} characters"
                        ),
                    })
            };
            let Some(labels) = item
                .get("affected_check_labels")
                .and_then(Value::as_array)
            else {
                return Err(AgentError::InvalidToolArgs {
                    tool: SUBMIT_THESIS.into(),
                    reason: format!(
                        "`analysis_gaps[{index}].affected_check_labels` must be an array"
                    ),
                });
            };
            if labels.len() > 8 {
                return Err(AgentError::InvalidToolArgs {
                    tool: SUBMIT_THESIS.into(),
                    reason: format!(
                        "`analysis_gaps[{index}].affected_check_labels` may contain at most 8 items"
                    ),
                });
            }
            let affected_check_labels = labels
                .iter()
                .enumerate()
                .map(|(label_index, label)| {
                    label
                        .as_str()
                        .map(str::trim)
                        .filter(|text| !text.is_empty() && text.chars().count() <= 160)
                        .map(str::to_string)
                        .ok_or_else(|| AgentError::InvalidToolArgs {
                            tool: SUBMIT_THESIS.into(),
                            reason: format!(
                                "`analysis_gaps[{index}].affected_check_labels[{label_index}]` must be non-empty and at most 160 characters"
                            ),
                        })
                })
                .collect::<Result<Vec<_>, _>>()?;
            Ok(AnalysisGap {
                skill: required("skill", 160)?,
                rule: required("rule", 800)?,
                affected_check_labels,
                missing_logic: required("missing_logic", 800)?,
                why_unavailable: required("why_unavailable", 800)?,
                concept_indicator_request: required("concept_indicator_request", 1600)?,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn thesis(direction: Bias, entry: f64, stop: f64, target: f64) -> TradeThesis {
        TradeThesis {
            pending: false,
            wait_minutes: None,
            symbol: "BTCUSDT".into(),
            timeframe: "5m".into(),
            direction,
            confidence_pct: 62.0,
            higher_timeframe_checks: vec![ConditionCheck {
                label: "4h trend".into(),
                status: CheckStatus::Pass,
                detail: "bullish".into(),
                observed: Some(1.0),
                source: "analyze_timeframe".into(),
            }],
            order_flow_checks: vec![ConditionCheck {
                label: "absorption".into(),
                status: CheckStatus::Unknown,
                detail: "no tick data in window".into(),
                observed: None,
                source: "detect_absorption".into(),
            }],
            analysis_gaps: Vec::new(),
            entry: PriceZone::point(entry),
            stop: PriceZone::point(stop),
            target: PriceZone::point(target),
            risk_reward: 0.0,
            invalidation: "5m close below the swept low".into(),
            skill_used: Some("Liquidity Sweep + Absorption v2.1".into()),
            historical_similar_setups: Some(219),
            historical_win_rate: Some(0.269),
            narrative: String::new(),
            provenance: Vec::new(),
        }
    }

    /// Prices a model could plausibly return against [`observed`].
    ///
    /// The happy-path cases deliberately use realistic BTC-scale numbers rather
    /// than round placeholders: with `100.0 / 90.0 / 130.0` every one of them
    /// was rejected by the grounding check before reaching the arithmetic it
    /// meant to test, which is exactly the failure the check exists to catch.
    fn observed() -> PriceRange {
        let mut range = PriceRange::new();
        range.observe_result(&json!({
            "price": 103250.5, "poc": 103000.0, "vah": 104000.0, "val": 102000.0,
            "high": 104500.0, "low": 101500.0,
        }));
        range
    }

    #[test]
    fn a_reported_zone_edge_is_a_citable_price() {
        // `detect_zones` answers with "top"/"bottom", and a thesis level taken
        // straight from one used to fail grounding because the folding list did
        // not know those keys held prices -- which is how single invented
        // prices crept in to "simplify" a reported zone.
        let mut range = PriceRange::new();
        range.observe_result(&json!({
            "zones": [{ "kind": "demand", "top": 103400.0, "bottom": 102900.0 }],
        }));
        assert!(!range.is_empty(), "a zone edge must feed the range");
        assert_eq!(range.min(), Some(102900.0));
        assert_eq!(range.max(), Some(103400.0));

        let mut t = thesis(Bias::Long, 103150.0, 102000.0, 106000.0);
        t.entry = PriceZone::new(102900.0, 103400.0);
        t.finalize(&range).expect("the edges came from the tool");
    }

    #[test]
    fn risk_reward_is_recomputed_not_trusted() {
        let mut t = thesis(Bias::Long, 103000.0, 102000.0, 106000.0);
        t.risk_reward = 99.0; // the model's own arithmetic
        t.finalize(&observed()).unwrap();
        // (106000-103000) / (103000-102000) == 3.0
        assert!((t.risk_reward - 3.0).abs() < 1e-9, "got {}", t.risk_reward);
    }

    #[test]
    fn a_short_thesis_inverts_the_ratio() {
        let mut t = thesis(Bias::Short, 103000.0, 104000.0, 101000.0);
        t.finalize(&observed()).unwrap();
        // (103000-101000) / (104000-103000) == 2.0
        assert!((t.risk_reward - 2.0).abs() < 1e-9, "got {}", t.risk_reward);
    }

    #[test]
    fn a_long_with_its_stop_above_entry_is_rejected() {
        let mut t = thesis(Bias::Long, 103000.0, 104000.0, 106000.0);
        let err = t.finalize(&observed()).unwrap_err();
        assert!(matches!(err, AgentError::Ungrounded(_)), "got {err}");
        assert!(err.to_string().contains("wrong side"));
    }

    #[test]
    fn a_target_on_the_wrong_side_is_rejected_too() {
        let mut t = thesis(Bias::Long, 103000.0, 102000.0, 101000.0);
        let err = t.finalize(&observed()).unwrap_err();
        assert!(matches!(err, AgentError::Ungrounded(_)), "got {err}");
    }

    #[test]
    fn a_stop_that_is_noise_not_risk_is_rejected() {
        // The live bug: the stop landed exactly on the swept level, 5.73 below
        // a 77221.10 entry, and the recomputed R came out at 44. Structurally
        // valid, grounding-clean, and useless -- so it is rejected outright.
        let mut t = thesis(Bias::Long, 103000.0, 102995.0, 106000.0);
        let err = t.finalize(&observed()).unwrap_err();
        assert!(matches!(err, AgentError::Ungrounded(_)), "got {err}");
        assert!(err.to_string().contains("minimum"), "got {err}");
        // 5.0 of risk on a 103000 entry would otherwise be a 600R "setup".
        assert!(
            t.risk_reward == 0.0,
            "R must not be published: {}",
            t.risk_reward
        );
    }

    #[test]
    fn the_risk_floor_is_loose_enough_to_allow_a_normal_stop() {
        // 100 points on 103000 is ~10bp -- tighter than most real stops, and
        // still accepted. The floor catches noise, it does not set policy.
        let mut t = thesis(Bias::Long, 103000.0, 102900.0, 103300.0);
        t.finalize(&observed()).unwrap();
        assert!((t.risk_reward - 3.0).abs() < 1e-9, "got {}", t.risk_reward);
    }

    #[test]
    fn confidence_is_clamped_into_range() {
        let mut t = thesis(Bias::Long, 103000.0, 102000.0, 106000.0);
        t.confidence_pct = 250.0;
        t.finalize(&observed()).unwrap();
        assert!((t.confidence_pct - 100.0).abs() < 1e-9);

        t.confidence_pct = -40.0;
        t.finalize(&observed()).unwrap();
        assert!(t.confidence_pct.abs() < 1e-9);
    }

    #[test]
    fn a_stand_aside_thesis_needs_no_levels() {
        // Found on live data: the model checked the sweep, found the most
        // recent one was buy-side rather than sell-side, and honestly returned
        // direction "none" with zeroed levels. That answer was rejected for
        // having no usable entry price -- which would have forced the model to
        // invent a setup it had correctly ruled out.
        let mut t = thesis(Bias::None, 0.0, 0.0, 0.0);
        t.confidence_pct = 0.0;
        t.finalize(&observed()).unwrap();

        assert_eq!(t.entry, PriceZone::default());
        assert_eq!(t.risk_reward, 0.0);
        assert!(t.fallback_narrative().contains("No trade"));
    }

    #[test]
    fn a_directional_thesis_still_needs_real_levels() {
        // The exemption must not leak: a long with no stop is still nonsense.
        let mut t = thesis(Bias::Long, 0.0, 0.0, 0.0);
        let err = t.finalize(&observed()).unwrap_err();
        assert!(matches!(err, AgentError::Ungrounded(_)), "got {err}");
        assert!(err.to_string().contains("entry.low"), "got {err}");
    }

    #[test]
    fn a_level_nowhere_near_the_data_is_rejected() {
        // 250000 against data around 103000: the model typed a number from
        // somewhere else entirely.
        let mut t = thesis(Bias::Long, 250000.0, 249000.0, 253000.0);
        let err = t.finalize(&observed()).unwrap_err();
        assert!(matches!(err, AgentError::Ungrounded(_)), "got {err}");
        assert!(err.to_string().contains("250000"));
    }

    #[test]
    fn a_target_beyond_the_window_high_is_allowed() {
        // Legitimate: targets sit beyond recent extremes all the time.
        let mut t = thesis(Bias::Long, 104000.0, 102000.0, 125000.0);
        t.finalize(&observed()).unwrap();
        assert!(t.risk_reward > 0.0);
    }

    #[test]
    fn an_empty_range_accepts_everything() {
        // With no tool results there is no evidence to contradict, and the
        // orchestrator should not have produced a thesis anyway.
        let mut t = thesis(Bias::Long, 103000.0, 102000.0, 106000.0);
        t.finalize(&PriceRange::new()).unwrap();
    }

    #[test]
    fn the_price_range_only_absorbs_fields_named_like_prices() {
        let mut range = PriceRange::new();
        range.observe_result(&json!({
            "price": 100.0,
            "cvd": 500000.0,
            "total_trades": 219,
            "ratio": 3.7,
        }));
        assert_eq!(range.min(), Some(100.0));
        assert_eq!(range.max(), Some(100.0));
        assert_eq!(range.samples(), 1);
    }

    #[test]
    fn nested_arrays_of_levels_are_folded_in() {
        let mut range = PriceRange::new();
        range.observe_result(&json!({
            "swing_highs": [10.0, 40.0],
            "swing_lows": [5.0],
            "liquidity": [{"price": 60.0}],
        }));
        assert_eq!(range.min(), Some(5.0));
        assert_eq!(range.max(), Some(60.0));
    }

    #[test]
    fn thesis_zones_accept_common_provider_shapes() {
        let base = json!({
            "symbol": "BTCUSDT", "timeframe": "5m", "direction": "long",
            "confidence_pct": 60, "invalidation": "x",
            "higher_timeframe_checks": [], "order_flow_checks": [],
        });
        let mut args = base.clone();
        args["entry"] = json!([100.0, 101.0]);
        args["stop"] = json!({"min": "99.0", "max": 100.0});
        args["target"] = json!("102.5");
        let thesis = parse_thesis(&args).unwrap();
        assert_eq!(thesis.entry, PriceZone::new(100.0, 101.0));
        assert_eq!(thesis.stop, PriceZone::new(99.0, 100.0));
        assert_eq!(thesis.target, PriceZone::point(102.5));

        let mut split = base;
        split["entry_low"] = json!("100");
        split["entry_high"] = json!("101");
        split["stop_low"] = json!(99);
        split["stop_high"] = json!(100);
        split["target_low"] = json!(102);
        split["target_high"] = json!(103);
        let thesis = parse_thesis(&split).unwrap();
        assert_eq!(thesis.entry, PriceZone::new(100.0, 101.0));
        assert_eq!(thesis.target, PriceZone::new(102.0, 103.0));
    }

    fn parse_thesis_reads_a_model_shaped_payload() {
        let args = json!({
            "symbol": "BTCUSDT",
            "timeframe": "5m",
            "direction": "long",
            "confidence_pct": 64.0,
            "entry": 103250.5,
            "stop": 102900.0,
            "target": 104300.0,
            "invalidation": "5m close below the swept low",
            "higher_timeframe_checks": [
                {"label": "4h trend", "passed": true, "detail": "bullish",
                 "observed": 1.0, "source": "analyze_timeframe"}
            ],
            "order_flow_checks": [
                {"label": "absorption", "passed": false, "detail": "none detected"}
            ],
        });
        let t = parse_thesis(&args).unwrap();
        assert_eq!(t.direction, Bias::Long);
        assert_eq!(t.higher_timeframe_checks.len(), 1);
        assert_eq!(t.higher_timeframe_checks[0].status, CheckStatus::Pass);
        // A missing `source` must not drop the check.
        assert_eq!(t.order_flow_checks[0].source, "unattributed");
        assert_eq!(t.order_flow_checks[0].status, CheckStatus::Fail);
        assert_eq!(t.check_tally(), (1, 1, 0));
        assert!(t.has_failed_check());
    }

    #[test]
    fn a_check_can_report_unknown_without_being_counted_as_failed() {
        // The bug this fixes, caught on a live model: it marked absorption
        // `passed: false` while writing "tick data unavailable" in the detail.
        // A boolean gave it nowhere to say "I could not check this", so an
        // honest blank was recorded as a confident failure.
        let args = json!({
            "symbol": "BTCUSDT", "timeframe": "5m", "direction": "long",
            "confidence_pct": 40.0, "entry": 77221.1, "stop": 77125.03,
            "target": 77475.0, "invalidation": "x",
            "higher_timeframe_checks": [],
            "order_flow_checks": [
                {"label": "absorption", "status": "unknown",
                 "detail": "tick data unavailable", "source": "detect_absorption"}
            ],
        });
        let t = parse_thesis(&args).unwrap();
        assert_eq!(t.order_flow_checks[0].status, CheckStatus::Unknown);
        assert!(!t.has_failed_check(), "unknown must not be a failure");
        assert_eq!(t.check_tally(), (0, 0, 1));
    }

    #[test]
    fn the_check_schema_offers_three_states_not_a_boolean() {
        let schema = submit_thesis_spec().input_schema;
        let status = schema["properties"]["order_flow_checks"]["items"]["properties"]["status"]
            .as_object()
            .expect("checks must have a `status` property");
        let values = status["enum"].as_array().unwrap();
        for expected in ["pass", "fail", "unknown"] {
            assert!(values.iter().any(|v| v == expected), "missing `{expected}`");
        }
        // A boolean `passed` is exactly what caused the bug.
        let props = schema["properties"]["order_flow_checks"]["items"]["properties"]
            .as_object()
            .unwrap();
        assert!(
            !props.contains_key("passed"),
            "`passed` must not be offered"
        );
    }

    #[test]
    fn a_boolean_passed_is_still_understood_when_a_model_emits_it() {
        let args = json!({
            "symbol": "BTCUSDT", "timeframe": "5m", "direction": "long",
            "confidence_pct": 40.0, "entry": 1.0, "stop": 0.9,
            "target": 1.3, "invalidation": "x",
            "higher_timeframe_checks": [{"label": "trend", "passed": true, "detail": "up"}],
            "order_flow_checks": [{"label": "absorption", "passed": false, "detail": "none"}],
        });
        let t = parse_thesis(&args).unwrap();
        assert_eq!(t.higher_timeframe_checks[0].status, CheckStatus::Pass);
        assert_eq!(t.order_flow_checks[0].status, CheckStatus::Fail);
    }

    #[test]
    fn a_missing_number_is_a_recoverable_argument_error() {
        let args = json!({"symbol": "BTCUSDT", "direction": "long"});
        let err = parse_thesis(&args).unwrap_err();
        assert!(
            matches!(err, AgentError::InvalidToolArgs { .. }),
            "got {err}"
        );
    }

    #[test]
    fn a_pending_thesis_can_wait_for_an_unseen_target() {
        let args = json!({
            "symbol": "BTCUSDT", "timeframe": "1h", "direction": "long",
            "confidence_pct": 70, "pending": true,
            "entry": 100.0, "stop": 99.0, "target": 120.0,
            "invalidation": "close below 99",
            "higher_timeframe_checks": [], "order_flow_checks": [],
        });
        let mut thesis = parse_thesis(&args).unwrap();
        let observed = PriceRange::new();
        thesis
            .finalize(&observed)
            .expect("a pending target may be outside the observed window");
        assert!(thesis.is_pending());
        assert!(thesis
            .fallback_narrative()
            .contains("wait for price to reach the entry"));
    }

    #[test]
    fn confidence_accepts_common_provider_spellings() {
        let base = json!({
            "symbol": "BTCUSDT", "timeframe": "5m", "direction": "long",
            "entry": 1.0, "stop": 0.9, "target": 1.3, "invalidation": "x",
            "higher_timeframe_checks": [], "order_flow_checks": [],
        });
        for alias in ["confidence_pct", "confidence", "confidence_percent"] {
            let mut args = base.clone();
            args[alias] = json!("62.5%");
            assert!(
                (parse_thesis(&args).unwrap().confidence_pct - 62.5).abs() < 1e-9,
                "{alias}"
            );
        }
        assert_eq!(parse_thesis(&base).unwrap().confidence_pct, 0.0);
        let mut with_checks = base.clone();
        with_checks["higher_timeframe_checks"] = json!([{"label": "bias", "status": "pass"}]);
        assert_eq!(parse_thesis(&with_checks).unwrap().confidence_pct, 100.0);
    }

    fn an_absent_passed_flag_is_unknown_not_failed() {
        let args = json!({
            "symbol": "BTCUSDT", "timeframe": "5m", "direction": "long",
            "confidence_pct": 10.0, "entry": 1.0, "stop": 0.9,
            "target": 1.3, "invalidation": "x",
            "higher_timeframe_checks": [{"label": "trend", "detail": "unclear"}],
            "order_flow_checks": [],
        });
        let t = parse_thesis(&args).unwrap();
        assert_eq!(t.higher_timeframe_checks[0].status, CheckStatus::Unknown);
        assert!(!t.has_failed_check());
    }

    #[test]
    fn the_fallback_narrative_is_built_only_from_the_fields() {
        let mut t = thesis(Bias::Long, 103000.0, 102000.0, 106000.0);
        t.finalize(&observed()).unwrap();
        let narrative = t.fallback_narrative();
        assert!(narrative.contains("BTCUSDT on 5m"));
        assert!(narrative.contains("103000.0000"));
        assert!(narrative.contains("3.00R"));
        assert!(narrative.contains("[PASS] 4h trend"));
        assert!(narrative.contains("[UNKNOWN] absorption"));
        assert!(narrative.contains("Liquidity Sweep + Absorption v2.1"));
        assert!(narrative.contains("219 similar setups"));
    }

    #[test]
    fn the_submit_thesis_schema_requires_the_fields_the_thesis_needs() {
        let spec = submit_thesis_spec();
        let required = spec.input_schema["required"].as_array().unwrap();
        for field in [
            "symbol",
            "timeframe",
            "direction",
            "confidence_pct",
            "invalidation",
            "higher_timeframe_checks",
            "order_flow_checks",
            "analysis_gaps",
        ] {
            assert!(
                required.iter().any(|v| v == field),
                "schema must require {field}"
            );
        }
        for field in ["entry", "stop", "target"] {
            assert!(
                !required.iter().any(|v| v == field),
                "directionless outcomes must not require invented {field} levels"
            );
        }
    }

    #[test]
    fn an_analysis_gap_withholds_trade_levels_and_requests_an_indicator() {
        let payload = json!({
            "symbol": "BTCUSDT",
            "timeframe": "5m",
            "direction": "long",
            "confidence_pct": 70.0,
            "invalidation": "not applicable",
            "higher_timeframe_checks": [{
                "label": "environment",
                "status": "pass",
                "detail": "top-down context",
                "source": "analyze_market_conclusion"
            }],
            "order_flow_checks": [{
                "label": "confirmation",
                "status": "pass",
                "detail": "initially marked supported",
                "source": "analyze_market_conclusion"
            }],
            "analysis_gaps": [{
                "skill": "Custom v1.0",
                "rule": "Enter only after a proprietary impulse score exceeds 80",
                "affected_check_labels": ["confirmation"],
                "missing_logic": "the impulse score calculation",
                "why_unavailable": "no offered tool or attached indicator computes it",
                "concept_indicator_request": "Define an indicator that calculates the impulse score using trader-approved inputs and thresholds"
            }]
        });
        let mut parsed = parse_thesis(&payload).unwrap();
        parsed.withhold_for_analysis_gaps();
        parsed.finalize(&PriceRange::new()).unwrap();

        assert_eq!(parsed.direction, Bias::None);
        assert_eq!(parsed.entry, PriceZone::default());
        assert_eq!(parsed.stop, PriceZone::default());
        assert_eq!(parsed.target, PriceZone::default());
        assert!(parsed.narrative.contains("Analysis is blocked"));
        assert!(parsed.narrative.contains("Define an indicator"));
        assert_eq!(parsed.analysis_gaps.len(), 1);
        assert_eq!(parsed.order_flow_checks[0].status, CheckStatus::Unknown);
        assert!(parsed.order_flow_checks[0].detail.contains("unavailable"));
        assert_eq!(parsed.higher_timeframe_checks[0].status, CheckStatus::Pass);
    }

    #[test]
    fn malformed_analysis_gaps_are_rejected_instead_of_silently_dropped() {
        let payload = json!({
            "analysis_gaps": [{
                "skill": "Custom v1",
                "rule": "Requires unavailable logic",
                "affected_check_labels": [],
                "missing_logic": "the calculation",
                "why_unavailable": "no available tool",
            }]
        });
        assert!(parse_analysis_gaps(payload.get("analysis_gaps"))
            .unwrap_err()
            .to_string()
            .contains("concept_indicator_request"));

        let missing_check_labels = json!([{
            "skill": "Custom v1",
            "rule": "Requires unavailable logic",
            "missing_logic": "the calculation",
            "why_unavailable": "no available tool",
            "concept_indicator_request": "Define the indicator"
        }]);
        assert!(parse_analysis_gaps(Some(&missing_check_labels))
            .unwrap_err()
            .to_string()
            .contains("affected_check_labels"));
    }

    #[test]
    fn a_zone_leg_is_stored_with_both_edges_and_scored_from_its_midpoint() {
        let mut t = thesis(Bias::Long, 103000.0, 102000.0, 106000.0);
        t.entry = PriceZone::new(102800.0, 103200.0);
        t.finalize(&observed()).unwrap();
        assert_eq!(t.entry, PriceZone::new(102800.0, 103200.0));
        // midpoint 103000 -- the same trade as the single price above.
        assert!((t.risk_reward - 3.0).abs() < 1e-9, "got {}", t.risk_reward);
    }

    #[test]
    fn reversed_edges_describe_the_same_band() {
        assert_eq!(
            PriceZone::new(103_200.0, 102_800.0),
            PriceZone::new(102_800.0, 103_200.0)
        );
    }

    #[test]
    fn describe_prints_each_shape_as_a_literal_price() {
        // Pinned to literals, never to `describe()` against itself: every
        // prose consumer (narrative, memory, CLI, card) takes its prices
        // from here, so a regression that drops an area's far edge or
        // switches to the midpoint must fail somewhere, not re-derive
        // its own expected value and pass.
        assert_eq!(PriceZone::new(1.0, 2.0).describe(), "1.0000 -> 2.0000");
        assert_eq!(PriceZone::point(1.5).describe(), "1.5000");
    }

    #[test]
    fn a_stop_that_reaches_into_the_entry_area_is_not_a_stop() {
        let mut t = thesis(Bias::Long, 103000.0, 102000.0, 106000.0);
        t.entry = PriceZone::new(102800.0, 103200.0);
        t.stop = PriceZone::new(102900.0, 103100.0);
        let err = t.finalize(&observed()).unwrap_err();
        assert!(err.to_string().contains("wrong side"), "got {err}");
    }

    #[test]
    fn a_zone_thinner_than_the_floor_is_refused_toward_a_honest_point() {
        let mut t = thesis(Bias::Long, 103000.0, 102000.0, 106000.0);
        // 2 wide against 1000 of risk: a price with a decoration on it.
        t.entry = PriceZone::new(102999.0, 103001.0);
        let err = t.finalize(&observed()).unwrap_err();
        let text = err.to_string();
        assert!(text.contains("same number for both edges"), "got {text}");

        // The exact answer the message invites is accepted.
        let mut exact = thesis(Bias::Long, 103000.0, 102000.0, 106000.0);
        exact.finalize(&observed()).unwrap();
    }

    #[test]
    fn every_edge_is_grounded() {
        let mut t = thesis(Bias::Long, 103000.0, 102000.0, 106000.0);
        // The near edge is plausible; the far edge is from another chart.
        t.entry = PriceZone::new(102800.0, 250000.0);
        // A leg this wide carries its target with it: the non-overlap rule
        // refuses a target parked inside the entry area before grounding runs,
        // so the plan sits above the far edge and the invented edge is the
        // only thing left to reject.
        t.target = PriceZone::point(260000.0);
        let err = t.finalize(&observed()).unwrap_err();
        let text = err.to_string();
        assert!(text.contains("entry.high"), "got {text}");
        assert!(text.contains("250000"), "got {text}");
    }

    #[test]
    fn a_bare_number_from_the_model_is_one_price_not_a_rejection() {
        // Old-shaped arguments (and a model that simply prefers one number)
        // must still parse: the shape tolerance exists so that `finalize` is
        // the only place a thesis can be refused.
        let t = parse_thesis(&json!({
            "symbol": "BTCUSDT", "timeframe": "5m", "direction": "long",
            "confidence_pct": 60.0,
            "entry": 103000.0, "stop": 102000.0, "target": 106000.0,
            "invalidation": "x",
            "higher_timeframe_checks": [], "order_flow_checks": [],
        }))
        .expect("a number is a leg");
        assert!(t.entry.is_point());
        assert_eq!(t.entry.low, 103000.0);
    }

    #[test]
    fn a_zone_pair_parses() {
        let t = parse_thesis(&json!({
            "symbol": "BTCUSDT", "timeframe": "5m", "direction": "long",
            "confidence_pct": 60.0,
            "entry": {"low": 102800.0, "high": 103200.0},
            "stop": 102000.0, "target": 106000.0,
            "invalidation": "x",
            "higher_timeframe_checks": [], "order_flow_checks": [],
        }))
        .expect("a pair is a leg");
        assert_eq!(t.entry.height(), 400.0);
    }

    #[test]
    fn bias_parsing_accepts_the_words_a_model_actually_uses() {
        assert_eq!(Bias::parse("long"), Bias::Long);
        assert_eq!(Bias::parse("Bullish"), Bias::Long);
        assert_eq!(Bias::parse("short"), Bias::Short);
        assert_eq!(Bias::parse("bearish"), Bias::Short);
        assert_eq!(Bias::parse(""), Bias::None);
        assert!(!Bias::None.is_directional());
    }
}

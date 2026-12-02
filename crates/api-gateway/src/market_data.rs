//! `MarketDataSource` over the unified RAM + venue window.
//!
//! ## Why this adapter lives here and not in a library
//!
//! `ai-agent` cannot depend on `db` (`docs/03`), and `db` should not depend on
//! `ai-agent` -- the storage layer has no business knowing about the agent. So
//! the trait and its implementation sit on opposite sides of a dependency rule
//! and can only be joined from above, which is what this module is.
//!
//! ## Why it is no longer `DbMarketData`
//!
//! It used to read candles out of Postgres. That was the last surviving trace
//! of the assumption that market data is stored, and it produced a real defect:
//! the chart drew a symbol perfectly well from RAM plus the venue while the
//! agent answered "no data" for the same symbol at the same moment, because
//! nobody had happened to backfill that symbol into the database by hand.
//! Two sources of truth for one question, and the stale one was the one the AI
//! was reasoning about.
//!
//! Now both read the same [`WindowService`], so the chart, the bot and the
//! agent cannot disagree about what a candle was.
//!
//! ## What it costs
//!
//! A window deeper than the RAM buffer pays a venue round trip, where the old
//! path paid a query. That is the honest trade: `docs/04` forbids persisting
//! market data, so the alternative was not "a cheap read", it was "a read that
//! works only for symbols someone backfilled". The buffer covers the recent
//! window with no network at all, and `/candles` already reports which part
//! came from where -- this path reports the same accounting through
//! [`Window::provenance`].

use std::sync::Arc;

use analytics_core::Timeframe;
use analytics_core::types::{Candle, Trade};
use async_trait::async_trait;

use market_data::{Window, WindowService};

use ai_agent::{AgentError, MarketDataSource};
use uuid::Uuid;

// The engine's own vocabulary and anchor rule, shared with `drawing_routes`:
// both doors into the drawings table validate the same way.
use chart_engine::{Anchor, Drawing, DrawingKind, DrawingOptions};

/// Reads market data for the agent from RAM plus the venue.
#[derive(Debug, Clone)]
pub struct WindowMarketData {
    windows: WindowService,
}

impl WindowMarketData {
    /// Wrap a window service.
    #[must_use]
    pub fn new(windows: WindowService) -> Self {
        Self { windows }
    }

    /// The window service, for a caller that wants the richer API.
    #[must_use]
    pub fn windows(&self) -> &WindowService {
        &self.windows
    }

    /// Log what a window actually covered.
    ///
    /// Called on every successful read rather than only on a failure, because
    /// the interesting case is not "the read threw" -- it is "the read returned
    /// twelve bars out of three hundred, and nothing said so". The agent
    /// reasons over whatever it is handed, so a thin window it cannot see is a
    /// confident answer built on a sample nobody checked.
    fn note(&self, window: &Window) {
        if window.gaps > 0 || window.source.venue > 0 {
            tracing::debug!(provenance = %window.provenance(), "agent market read");
        }
    }

    /// The error a failed read produces, in the agent's own vocabulary.
    fn unavailable(
        symbol: &str,
        timeframe: impl Into<String>,
        reason: impl Into<String>,
    ) -> AgentError {
        AgentError::DataUnavailable {
            symbol: symbol.into(),
            timeframe: timeframe.into(),
            reason: reason.into(),
        }
    }
}

#[async_trait]
impl MarketDataSource for WindowMarketData {
    async fn candles(
        &self,
        symbol: &str,
        timeframe: Timeframe,
        from_ns: i64,
        to_ns: i64,
    ) -> Result<Vec<Candle>, AgentError> {
        let window = self
            .windows
            .candles(symbol, timeframe, from_ns, to_ns)
            .await
            .map_err(|e| Self::unavailable(symbol, timeframe.to_string(), e.to_string()))?;
        self.note(&window);
        Ok(window.candles)
    }

    async fn trades(
        &self,
        symbol: &str,
        from_ns: i64,
        to_ns: i64,
    ) -> Result<Vec<Trade>, AgentError> {
        // Never an error, and never a venue call: the tape is the only place
        // trades exist (`docs/04`), it is bounded, and a window older than its
        // span legitimately holds none. Returning empty is the honest answer,
        // and `ai-agent` already reports `NO_TICK_DATA` for it rather than
        // reading an empty tape as "the book was balanced".
        Ok(self.windows.trades(symbol, from_ns, to_ns))
    }

    async fn latest_candle_time(
        &self,
        symbol: &str,
        timeframe: Timeframe,
    ) -> Result<Option<i64>, AgentError> {
        let symbol = symbol.to_uppercase();
        // The buffer first, because that is the newest bar this process knows
        // about and it includes the forming one. The venue is only consulted
        // when the buffer has nothing, so the common case costs no network.
        if let Some(newest) = self.windows.history().newest(&symbol, timeframe) {
            return Ok(Some(newest));
        }

        self.windows
            .latest(&symbol, timeframe, 1)
            .await
            .map(|window| window.candles.last().map(|c| c.open_time))
            .map_err(|e| Self::unavailable(&symbol, timeframe.to_string(), e.to_string()))
    }

    async fn options_chains(
        &self,
        symbol: &str,
    ) -> Result<Option<ai_agent::tools::OptionsMarketData>, AgentError> {
        let Some(currency) = market_data::deribit_currency_for_symbol(symbol) else {
            return Ok(None);
        };
        let Some(chains) = self
            .windows
            .options_chains(currency)
            .await
            .map_err(|error| Self::unavailable(symbol, "options", error.to_string()))?
        else {
            return Ok(None);
        };
        Ok(Some(ai_agent::tools::OptionsMarketData {
            provider: "Deribit public market data".to_string(),
            open_interest_delay_seconds: Some(market_data::OPEN_INTEREST_DELAY_SECONDS),
            chains,
            limitation: "Open interest is delayed by eight hours. Positioning and dealer-gamma fields are proxies, not actual dealer books or live dealer exposure.".to_string(),
        }))
    }

    fn market_data_limitations(&self, symbol: &str) -> Vec<String> {
        match market_data::broker::VenueSymbol::parse(symbol)
            .broker
            .as_str()
        {
            "alpaca" => vec![
                "Alpaca uses IEX-only coverage on the free feed, whose historical entitlement is limited to recent data. OHLCV bars do not include aggressor-side volume or live trade ticks.".to_string(),
            ],
            "oanda" => vec![
                "OANDA bars use mid prices. The provider's candle volume is a quote count and is discarded; no traded volume, aggressor-side split, or live trade ticks are supplied.".to_string(),
            ],
            _ => Vec::new(),
        }
    }
}

/// The window service as a shared handle, for the gateway to hold.
pub type SharedWindowService = Arc<WindowService>;

/// The asking user's drawings, over the same Postgres the drawing routes use.
///
/// One adapter, two consumers: `POST /agent/ask` and `/ws/agent` both attach it
/// to an [`ai_agent::AskRequest`] with the user they authenticated — so the
/// agent's `get_user_drawings` reads exactly what `GET /drawings` would render,
/// through the same `db::drawings` functions and the same scoping. There is no
/// third reading of a drawing to disagree about.
#[derive(Debug, Clone)]
pub struct DbUserDrawings {
    db: Arc<db::Database>,
}

impl DbUserDrawings {
    /// Wrap the shared database handle.
    #[must_use]
    pub fn new(db: Arc<db::Database>) -> Self {
        Self { db }
    }
}

#[async_trait]
impl ai_agent::UserDrawingsSource for DbUserDrawings {
    async fn drawings(
        &self,
        user_id: &str,
        symbol: &str,
    ) -> Result<Vec<ai_agent::UserDrawing>, AgentError> {
        // The id arrives as the authenticated identity's string form; a value
        // that does not parse cannot belong to any user, which is an empty
        // answer rather than a lookup with a fabricated key.
        let Ok(id) = uuid::Uuid::parse_str(user_id) else {
            return Ok(Vec::new());
        };
        let symbol = symbol.to_uppercase();
        let rows = db::drawings::list_drawings(self.db.pool(), id, &symbol)
            .await
            .map_err(|e| AgentError::ToolFailed {
                tool: "get_user_drawings".into(),
                reason: format!("storage could not answer: {e}"),
            })?;

        Ok(rows
            .iter()
            .map(|row| ai_agent::UserDrawing {
                // The id rides along so a snapshot's compare can tell "moved"
                // from "removed and redrawn" -- the diff is by identity, not by
                // coordinates.
                id: Some(row.id.to_string()),
                kind: row.kind.clone(),
                label: row.label.clone(),
                // The order the points were stored in is the order they are
                // read back in: a ray's origin is `points[0]`, not the lowest
                // number in the row.
                points: row
                    .points
                    .iter()
                    .map(|p| ai_agent::AgentPoint::at(p.time, p.price))
                    .collect(),
            })
            .collect())
    }
}

/// The [`DrawingKind`] a stored name refers to — the route's own mapping,
/// reused rather than copied.
fn kind_from_name(name: &str) -> Option<DrawingKind> {
    DrawingKind::ALL
        .into_iter()
        .find(|kind| kind.name() == name)
}

/// The agent's write path, over the same Postgres the drawing routes use.
///
/// ## Why the engine's validator runs here
///
/// The HTTP route validates an incoming drawing with
/// `chart_engine::Drawing::validate_anchors` before storing it, and this
/// adapter is a **second door into the same table**. A door that skipped the
/// check would let the model store a shape the chart refuses to draw, and
/// the disagreement would surface as a drawing the user cannot see but the
/// agent believes exists. So the same enum's own rule is applied here, not a
/// copy of it — one vocabulary, one anchor rule, two callers.
///
/// Provenance is stamped `created_by = "ai"` unconditionally: this adapter
/// exists only for the agent, so a caller cannot forge human provenance by
/// going through it (`0009_drawing_provenance.sql`).
#[derive(Debug, Clone)]
pub struct DbDrawingWriter {
    db: Arc<db::Database>,
}

impl DbDrawingWriter {
    /// Wrap the shared database handle.
    #[must_use]
    pub fn new(db: Arc<db::Database>) -> Self {
        Self { db }
    }

    /// The kinds the storage accepts, for an error the model can act on.
    fn valid_kinds() -> String {
        db::drawings::KINDS.join(", ")
    }

    /// The engine's anchor rule, applied to what the model sent.
    ///
    /// This adapter is a public door and not every caller goes through the
    /// tool, so the rule is run here too — and it is the *same* rule, not a
    /// restatement of it. Nothing is checked field by field any more: a point
    /// carries its time and its price as one value, so the half-anchor states
    /// this function used to refuse one at a time have no spelling.
    fn validate(drawing: &ai_agent::NewAgentDrawing) -> Result<(), AgentError> {
        const TOOL: &str = "create_drawing";
        let unknown = || AgentError::InvalidToolArgs {
            tool: TOOL.into(),
            reason: format!(
                "`{}` is not a drawing kind. The kinds are: {}.",
                drawing.kind,
                Self::valid_kinds()
            ),
        };
        if !db::drawings::KINDS.contains(&drawing.kind.as_str()) {
            return Err(unknown());
        }
        let check = Drawing {
            id: String::new(),
            kind: kind_from_name(&drawing.kind).ok_or_else(unknown)?,
            points: drawing
                .points
                .iter()
                .map(|p| Anchor::Absolute {
                    time: p.time_ms,
                    price: p.price,
                })
                .collect(),
            label: drawing.label.clone(),
            selected: false,
            // The agent places what a tool reported; it has no opinion about
            // how the shape is extended, which is what the reference default
            // for the kind means.
            options: DrawingOptions::default(),
        };
        check
            .validate_anchors()
            .map_err(|reason| AgentError::InvalidToolArgs {
                tool: TOOL.into(),
                reason,
            })
    }

    /// The storage row from what the model sent, provenance stamped.
    fn to_new(drawing: &ai_agent::NewAgentDrawing) -> db::drawings::NewDrawing {
        db::drawings::NewDrawing {
            kind: drawing.kind.clone(),
            points: drawing
                .points
                .iter()
                .map(|p| db::StoredPoint {
                    time: p.time_ms,
                    price: p.price,
                })
                .collect(),
            options: db::drawings::no_options(),
            label: drawing.label.clone(),
            provenance: Some(db::drawings::Provenance {
                created_by: "ai".into(),
                agent: Some("agent".into()),
                confidence: drawing.provenance.as_ref().and_then(|p| p.confidence),
                reason: drawing.provenance.as_ref().and_then(|p| p.reason.clone()),
            }),
        }
    }
}

#[async_trait]
impl ai_agent::DrawingWriter for DbDrawingWriter {
    async fn create(
        &self,
        user_id: &str,
        symbol: &str,
        drawing: &ai_agent::NewAgentDrawing,
    ) -> Result<ai_agent::StoredDrawing, AgentError> {
        const TOOL: &str = "create_drawing";
        Self::validate(drawing)?;
        let Ok(id) = uuid::Uuid::parse_str(user_id) else {
            return Err(AgentError::ToolFailed {
                tool: TOOL.into(),
                reason: "the request identity does not name a user".into(),
            });
        };
        let stored_id =
            db::drawings::create_drawing(self.db.pool(), id, symbol, &Self::to_new(drawing))
                .await
                .map_err(|e| AgentError::ToolFailed {
                    tool: TOOL.into(),
                    reason: format!("storage refused the drawing: {e}"),
                })?;
        Ok(ai_agent::StoredDrawing {
            id: stored_id.to_string(),
            symbol: symbol.to_uppercase(),
            kind: drawing.kind.clone(),
        })
    }

    async fn update(
        &self,
        user_id: &str,
        _symbol: &str,
        id: &str,
        drawing: &ai_agent::NewAgentDrawing,
    ) -> Result<bool, AgentError> {
        Self::validate(drawing)?;
        let (Some(uid), Some(row_id)) = (
            uuid::Uuid::parse_str(user_id).ok(),
            uuid::Uuid::parse_str(id).ok(),
        ) else {
            return Ok(false);
        };
        db::drawings::update_drawing(self.db.pool(), uid, row_id, &Self::to_new(drawing))
            .await
            .map_err(|e| AgentError::ToolFailed {
                tool: "update_drawing".into(),
                reason: format!("storage could not update the drawing: {e}"),
            })
    }

    async fn delete(&self, user_id: &str, _symbol: &str, id: &str) -> Result<bool, AgentError> {
        let (Some(uid), Some(row_id)) = (
            uuid::Uuid::parse_str(user_id).ok(),
            uuid::Uuid::parse_str(id).ok(),
        ) else {
            return Ok(false);
        };
        db::drawings::delete_drawing(self.db.pool(), uid, row_id)
            .await
            .map_err(|e| AgentError::ToolFailed {
                tool: "delete_drawing".into(),
                reason: format!("storage could not delete the drawing: {e}"),
            })
    }
}

/// The authoring interview's save door (`docs/47`), over the same `skills`
/// table the Skills page writes.
///
/// The version check is done here rather than left to the model because the
/// table is append-only: a second `1.0` row of the same name would silently
/// fork the library, and "the newest wins" would then depend on clock
/// precision. A collision comes back as a message the model relays -- the
/// trader renames, or the interview bumps the version on purpose.
#[derive(Debug, Clone)]
pub struct DbSkillWriter {
    db: Arc<db::Database>,
}

impl DbSkillWriter {
    /// Wrap the shared database handle.
    #[must_use]
    pub fn new(db: Arc<db::Database>) -> Self {
        Self { db }
    }
}

#[async_trait]
impl ai_agent::SkillWriter for DbSkillWriter {
    async fn save(&self, user_id: &str, skill: &ai_agent::Skill) -> Result<String, AgentError> {
        const TOOL: &str = "save_skill_draft";
        let Ok(id) = uuid::Uuid::parse_str(user_id) else {
            return Err(AgentError::ToolFailed {
                tool: TOOL.into(),
                reason: "the request identity does not name a user".into(),
            });
        };
        if db::skills::skill_version_exists(self.db.pool(), id, &skill.name, &skill.version)
            .await
            .map_err(|e| AgentError::ToolFailed {
                tool: TOOL.into(),
                reason: format!("the library could not be read: {e}"),
            })?
        {
            return Err(AgentError::ToolFailed {
                tool: TOOL.into(),
                reason: format!(
                    "a skill named `{}` at version `{}` already exists -- ask the trader whether \
                     to rename it, or save it as a higher version on purpose",
                    skill.name, skill.version
                ),
            });
        }
        let document = serde_json::to_value(skill).map_err(AgentError::Serialization)?;
        db::skills::create_skill(
            self.db.pool(),
            id,
            &skill.name,
            &skill.version,
            &skill.category,
            &document,
        )
        .await
        .map_err(|e| AgentError::ToolFailed {
            tool: TOOL.into(),
            reason: format!("the library refused the save: {e}"),
        })?;
        Ok(skill.id())
    }
}

/// The agent's memory door, over the same Postgres the drawing doors use.
///
/// One adapter for both traits, because the reader and the writer are one
/// grant to one identity (see `ai_agent::MemoryContext`): a host that wires
/// this adapter gets recall and store together, and the user id is resolved
/// by the caller exactly once.
#[derive(Debug, Clone)]
pub struct DbAgentMemory {
    db: Arc<db::Database>,
}

impl DbAgentMemory {
    /// Wrap the shared database handle.
    #[must_use]
    pub fn new(db: Arc<db::Database>) -> Self {
        Self { db }
    }
}

#[async_trait]
impl ai_agent::MemorySource for DbAgentMemory {
    async fn recall(
        &self,
        user_id: &str,
        symbol: &str,
        limit: usize,
    ) -> Result<Vec<ai_agent::MemoryRow>, AgentError> {
        let user_id = parse_user(user_id)?;
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let rows = db::agent_memory::recall(self.db.pool(), user_id, symbol, limit)
            .await
            .map_err(|e| AgentError::ToolFailed {
                tool: "recall_memories".into(),
                reason: format!("storage could not answer: {e}"),
            })?;
        Ok(rows
            .into_iter()
            .map(|row| ai_agent::MemoryRow {
                scope: row.scope,
                symbol: row.symbol,
                key: row.key,
                content: row.content,
                updated_at: row.updated_at,
            })
            .collect())
    }
}

#[async_trait]
impl ai_agent::MemoryWriter for DbAgentMemory {
    async fn remember(
        &self,
        user_id: &str,
        memory: &ai_agent::NewMemory,
    ) -> Result<(), AgentError> {
        let user_id = parse_user(user_id)?;
        db::agent_memory::remember(
            self.db.pool(),
            user_id,
            &db::agent_memory::NewMemory {
                scope: memory.scope.clone(),
                symbol: memory.symbol.clone(),
                key: memory.key.clone(),
                content: memory.content.clone(),
            },
        )
        .await
        .map(|_| ())
        .map_err(|e| AgentError::ToolFailed {
            tool: "remember".into(),
            reason: format!("storage refused the write: {e}"),
        })
    }

    async fn forget(
        &self,
        user_id: &str,
        symbol: Option<&str>,
        key: &str,
    ) -> Result<bool, AgentError> {
        let user_id = parse_user(user_id)?;
        db::agent_memory::forget_by_key(self.db.pool(), user_id, symbol, key)
            .await
            .map_err(|e| AgentError::ToolFailed {
                tool: "forget_memory".into(),
                reason: format!("storage could not answer: {e}"),
            })
    }
}

/// The snapshot store over the same Postgres, for the agent's snapshot tools
/// (`docs/45`).
///
/// Same shape as every other adapter in this module: the agent carries an
/// opaque user id, the store keys on `Uuid`, and `created_by` is stamped
/// `ai` at this door -- a caller through it cannot forge a user's capture,
/// which is the same rule the drawing writer stamps.
#[derive(Debug, Clone)]
pub struct DbSnapshotStore {
    db: Arc<db::Database>,
}

impl DbSnapshotStore {
    /// Wrap the shared database handle.
    #[must_use]
    pub fn new(db: Arc<db::Database>) -> Self {
        Self { db }
    }
}

#[async_trait]
impl ai_agent::SnapshotStore for DbSnapshotStore {
    async fn capture(
        &self,
        user_id: &str,
        snapshot: &ai_agent::NewSnapshot,
    ) -> Result<ai_agent::ChartSnapshot, AgentError> {
        let user_id = parse_user(user_id)?;
        db::chart_snapshots::insert_chart_snapshot(
            self.db.pool(),
            user_id,
            &db::chart_snapshots::NewChartSnapshot {
                symbol: snapshot.symbol.clone(),
                timeframe: snapshot.timeframe.clone(),
                price: snapshot.price,
                drawings: snapshot.drawings.clone(),
                structure: snapshot.structure.clone(),
                note: snapshot.note.clone(),
                tags: snapshot.tags.clone(),
                created_by: snapshot.created_by.clone(),
            },
        )
        .await
        .map(|row| snapshot_from_row(&row))
        .map_err(|e| AgentError::ToolFailed {
            tool: "take_snapshot".into(),
            reason: format!("storage refused the capture: {e}"),
        })
    }

    async fn get(
        &self,
        user_id: &str,
        id: &str,
    ) -> Result<Option<ai_agent::ChartSnapshot>, AgentError> {
        let user_id = parse_user(user_id)?;
        // A malformed id is "no such snapshot", the same neutral answer the
        // drawings store gives a stale id: the model may be quoting a capture
        // from a conversation that predates a reset.
        let Ok(id) = Uuid::parse_str(id) else {
            return Ok(None);
        };
        db::chart_snapshots::get_chart_snapshot(self.db.pool(), user_id, id)
            .await
            .map(|row| row.map(|r| snapshot_from_row(&r)))
            .map_err(|e| AgentError::ToolFailed {
                tool: "get_snapshot".into(),
                reason: format!("storage could not answer: {e}"),
            })
    }

    async fn list(
        &self,
        user_id: &str,
        symbol: &str,
        limit: usize,
    ) -> Result<Vec<ai_agent::ChartSnapshot>, AgentError> {
        let user_id = parse_user(user_id)?;
        let limit = i64::try_from(limit.clamp(1, 50)).unwrap_or(10);
        db::chart_snapshots::list_chart_snapshots(self.db.pool(), user_id, symbol, limit)
            .await
            .map(|rows| rows.iter().map(snapshot_from_row).collect())
            .map_err(|e| AgentError::ToolFailed {
                tool: "compare_snapshots".into(),
                reason: format!("storage could not answer: {e}"),
            })
    }
}

/// The agent's snapshot shape from a stored row. The id stringifies because
/// the model quotes it back to `get_snapshot` and `compare_snapshots`, and a
/// model handles a string more reliably than a byte form.
fn snapshot_from_row(row: &db::chart_snapshots::ChartSnapshotRow) -> ai_agent::ChartSnapshot {
    ai_agent::ChartSnapshot {
        id: row.id.to_string(),
        symbol: row.symbol.clone(),
        timeframe: row.timeframe.clone(),
        price: row.price,
        drawings: row.drawings.clone(),
        structure: row.structure.clone(),
        note: row.note.clone(),
        tags: row.tags.clone(),
        created_by: row.created_by.clone(),
        created_at: row.created_at,
    }
}

/// Database-backed Markov evidence journal (`docs/62`).
#[derive(Debug, Clone)]
pub struct DbMarkovEvidence {
    db: std::sync::Arc<db::Database>,
}

impl DbMarkovEvidence {
    pub fn new(db: std::sync::Arc<db::Database>) -> Self {
        Self { db }
    }
}

#[async_trait]
impl ai_agent::MarkovEvidenceWriter for DbMarkovEvidence {
    async fn record(
        &self,
        user_id: &str,
        evidence: &ai_agent::NewEvidence,
    ) -> Result<ai_agent::EvidenceReceipt, AgentError> {
        let user = parse_user(user_id)?;
        let row = db::markov_evidence::insert_evidence(
            self.db.pool(),
            user,
            &db::markov_evidence::NewMarkovEvidence {
                symbol: evidence.symbol.clone(),
                timeframe: evidence.timeframe.clone(),
                evidence: evidence.evidence.clone(),
                model_version: evidence.model_version.clone(),
                horizon_bars: evidence.horizon_bars,
                observed_at: evidence.observed_at,
            },
        )
        .await
        .map_err(|error| AgentError::ToolFailed {
            tool: "analyze_markov".into(),
            reason: format!("could not record Markov evidence: {error}"),
        })?;
        Ok(ai_agent::EvidenceReceipt {
            id: row.id.to_string(),
            created_at: row.observed_at,
        })
    }
}

/// Parse the opaque user id the agent carries. Storage keys on `Uuid`; the
/// agent's id is a string because identity is not this crate's business --
/// so the boundary parses once, here, where every door shares it.
fn parse_user(user_id: &str) -> Result<Uuid, AgentError> {
    Uuid::parse_str(user_id).map_err(|_| AgentError::ToolFailed {
        tool: "memory".into(),
        reason: "the user id attached to this request is not a valid identity".into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use market_data::{BackfillClient, HistoryRegistry, LiveRegistry};

    fn service() -> WindowService {
        WindowService::new(
            Arc::new(HistoryRegistry::new()),
            Arc::new(LiveRegistry::new()),
            BackfillClient::binance(),
        )
    }

    #[tokio::test]
    async fn an_empty_tape_is_an_empty_answer_not_an_error() {
        // The distinction the agent's `NO_TICK_DATA` depends on. A read that
        // errored here would be reported as a failure to fetch, and a read that
        // returned a fabricated trade would be worse: `docs/04` forbids storing
        // trades, so "no ticks in this window" is a fact about the platform's
        // retention, never about the market.
        let data = WindowMarketData::new(service());
        let trades = data
            .trades("BTCUSDT", 0, 60_000_000_000)
            .await
            .expect("an empty tape is not an error");
        assert!(trades.is_empty());
    }

    #[tokio::test]
    async fn the_newest_bar_comes_from_the_buffer_when_it_holds_one() {
        use analytics_core::Candle;

        let service = service();
        service.history().record_closed(&Candle {
            symbol: "BTCUSDT".into(),
            timeframe: Timeframe::M5,
            open_time: 300_000_000_000,
            open: 1.0,
            high: 1.0,
            low: 1.0,
            close: 1.0,
            volume: 1.0,
            buy_volume: 0.6,
            sell_volume: 0.4,
        });

        let data = WindowMarketData::new(service);
        let newest = data
            .latest_candle_time("BTCUSDT", Timeframe::M5)
            .await
            .expect("read");
        assert_eq!(
            newest,
            Some(300_000_000_000),
            "the buffer's bar must win, and no venue call is needed to find it"
        );
    }

    /// A teaching sketch is one polyline with many anchors, and this adapter is
    /// the door the model writes through. The engine's arity rule lets a polyline
    /// have two points or sixty; the door has to agree with the engine rather than
    /// keep its own count, or the sketch is refused for a reason no one wrote down.
    #[test]
    fn a_freeform_sketch_goes_through_the_write_door() {
        let point = |index: u32| {
            ai_agent::AgentPoint::at(
                1_700_000_000_000.0 + f64::from(index) * 60_000.0,
                100.0 + f64::from(index),
            )
        };
        let sketch = ai_agent::NewAgentDrawing {
            kind: "polyline".into(),
            label: Some("horse outline".into()),
            points: (0..12).map(point).collect(),
            provenance: None,
        };
        DbDrawingWriter::validate(&sketch).expect("twelve anchors is a sketch, not an error");

        // A one-point path is not a shape the engine can stroke, and the
        // refusal is the model's only chance to fix it before the thesis lands.
        let stub = ai_agent::NewAgentDrawing {
            points: vec![point(0)],
            ..sketch
        };
        let refused = DbDrawingWriter::validate(&stub).expect_err("one anchor is not a path");
        assert!(
            refused.to_string().contains("at least 2"),
            "the refusal must name the arity the engine wants: {refused}"
        );
    }
}

//! Orchestration: the loop that turns a question into a thesis, and a
//! description into a validated strategy document.
//!
//! ## Why the ladder is read here rather than by the model
//!
//! `docs/09` step 2 says "call `analyze_timeframe` for each [timeframe],
//! top-down". Read literally, that is a tool the model chooses to call. Left
//! that way, a lazy or distracted model can produce a complete-looking thesis
//! without ever reading a single timeframe -- and the exit criterion is that
//! every number traces to a tool call.
//!
//! So the orchestrator reads the ladder itself, before the first LLM call:
//!
//! * the digest goes into the system prompt, so the context is guaranteed;
//! * every ladder result seeds the [`PriceRange`], so grounding is guaranteed;
//! * the common case costs one LLM turn instead of five.
//!
//! The model keeps all fifteen analysis tools and can still ask for anything
//! deeper (footprint, VWAP, a base rate). What it can no longer do is skip the
//! reading and still hand back a thesis.
//!
//! ## Why tool failures go back to the model instead of aborting
//!
//! A tool error is information the model can act on: "no tick data in this
//! window" is the difference between *absorption did not occur* and
//! *absorption cannot be detected here* (see [`CheckStatus::Unknown`]). Raising
//! would end the turn and leave the user with nothing. So failures come back as
//! `is_error` results and the loop continues.

use std::collections::HashMap;
use std::sync::Arc;

use analytics_core::MarketStateConfig;
use serde_json::json;
use strategy_dsl::expr::ConceptPart;

use crate::authoring::{AuthorDocument, AuthorImage};
use crate::error::AgentError;
use crate::llm_client::{
    ContentBlock, LlmClient, LlmRequest, Message, ToolCall, ToolChoice, ToolResult, ToolSpec, Usage,
};
use crate::multi_timeframe::{analyze_ladder, LadderView, TimeframeLadder};
use crate::progress::{NoProgress, Progress, ProgressSink};
use crate::skills::{Skill, SkillLibrary, SkillQuery};
use crate::thesis::{
    parse_thesis, submit_thesis_spec, PriceRange, PriceZone, ToolTrace, TradeThesis, SUBMIT_THESIS,
};
use crate::tools::{ToolContext, ToolRegistry};
use crate::user_drawings::AgentPoint;

/// Default cap on round trips the model may spend calling analysis tools.
pub const DEFAULT_MAX_TURNS: usize = 6;

/// Turns reserved for the answer once the analysis budget is spent.
///
/// These are the turns that matter: [`DEFAULT_MAX_TURNS`] is headroom, this is
/// the difference between a thesis and an error. Two, because the first is
/// sometimes spent narrating or re-calling a tool from habit, and one nudge
/// with an explicit refusal is usually enough to land it.
pub const ANSWER_TURNS: usize = 2;

/// Default cap on validation-retry attempts when generating a strategy.
pub const DEFAULT_MAX_ATTEMPTS: usize = 3;

/// The asking user's drawings, attached by the host after authenticating them.
///
/// A trait object on a request is unusual, and the reason is ownership: the
/// *gateway* knows which user is asking, and the user is exactly the fact that
/// scopes [`crate::user_drawings::UserDrawingsSource`]. The wire types
/// (`AskBody`, `AgentWsRequest`) never carry this -- it is constructed
/// server-side from the authenticated identity, so a client cannot name
/// another user's drawings any more than it could name their session.
pub struct DrawingsContext {
    source: Arc<dyn crate::user_drawings::UserDrawingsSource>,
    /// Where the agent's own objects go, when the host allows writes.
    ///
    /// Inside the same context as the reader, not a parallel one, because the
    /// two are one capability granted to one identity: a host that wires the
    /// reader without the writer gets a read-only agent, and there is no path
    /// by which the write identity could diverge from the read identity.
    writer: Option<Arc<dyn crate::user_drawings::DrawingWriter>>,
    user_id: String,
}

impl DrawingsContext {
    /// Bind a drawings source to one authenticated user.
    #[must_use]
    pub fn new(
        source: Arc<dyn crate::user_drawings::UserDrawingsSource>,
        user_id: impl Into<String>,
    ) -> Self {
        Self {
            source,
            writer: None,
            user_id: user_id.into(),
        }
    }

    /// Also allow the agent to write chart objects, as the same user.
    ///
    /// The write identity **is** the read identity by construction: this
    /// method takes no id of its own, so the two cannot be pointed at
    /// different users even by a confused host.
    #[must_use]
    pub fn with_writer(mut self, writer: Arc<dyn crate::user_drawings::DrawingWriter>) -> Self {
        self.writer = Some(writer);
        self
    }

    /// The writer, for the tools, when the host granted writes.
    #[must_use]
    pub fn writer(&self) -> Option<&Arc<dyn crate::user_drawings::DrawingWriter>> {
        self.writer.as_ref()
    }

    /// The read side, used to find setup zones that have expired.
    #[must_use]
    pub fn source(&self) -> &dyn crate::user_drawings::UserDrawingsSource {
        self.source.as_ref()
    }

    /// The user whose drawings this is, opaque to the agent.
    #[must_use]
    pub fn user_id(&self) -> &str {
        &self.user_id
    }
}

impl Clone for DrawingsContext {
    fn clone(&self) -> Self {
        Self {
            source: Arc::clone(&self.source),
            writer: self.writer.clone(),
            user_id: self.user_id.clone(),
        }
    }
}

/// The asking user's memory, attached by the host after authenticating them.
///
/// The same ownership argument as [`DrawingsContext`], and the same shape:
/// reader and writer ride together because a memory the agent cannot recall
/// and one it cannot store are the same capability seen from two sides, and
/// the user id never crosses the wire — it is resolved from the authenticated
/// identity one layer up.
pub struct MemoryContext {
    source: Arc<dyn crate::agent_memory::MemorySource>,
    writer: Option<Arc<dyn crate::agent_memory::MemoryWriter>>,
    user_id: String,
}

impl MemoryContext {
    /// Bind a memory source to one authenticated user.
    #[must_use]
    pub fn new(
        source: Arc<dyn crate::agent_memory::MemorySource>,
        user_id: impl Into<String>,
    ) -> Self {
        Self {
            source,
            writer: None,
            user_id: user_id.into(),
        }
    }

    /// Also allow the agent to store facts, as the same user.
    #[must_use]
    pub fn with_writer(mut self, writer: Arc<dyn crate::agent_memory::MemoryWriter>) -> Self {
        self.writer = Some(writer);
        self
    }

    /// The user whose memory this is, opaque to the agent.
    #[must_use]
    pub fn user_id(&self) -> &str {
        &self.user_id
    }
}

impl Clone for MemoryContext {
    fn clone(&self) -> Self {
        Self {
            source: Arc::clone(&self.source),
            writer: self.writer.clone(),
            user_id: self.user_id.clone(),
        }
    }
}

impl std::fmt::Debug for MemoryContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Same rule as `DrawingsContext`: log the identity, never the source.
        f.debug_struct("MemoryContext")
            .field("user_id", &self.user_id)
            .finish()
    }
}

/// The asking user's snapshot store, attached by the host (`docs/45`).
///
/// The same ownership argument as [`DrawingsContext`] and [`MemoryContext`]:
/// the user id is resolved from the authenticated identity one layer up and
/// never crosses the wire, and a host that attaches nothing gets snapshot
/// tools that report the absence rather than captures that silently vanish.
/// Host-provided Markov evidence journal bound to one authenticated user.
#[derive(Clone)]
pub struct EvidenceContext {
    writer: Arc<dyn crate::evidence::MarkovEvidenceWriter>,
    user_id: String,
}

impl EvidenceContext {
    /// Bind an evidence writer to one user.
    #[must_use]
    pub fn new(
        writer: Arc<dyn crate::evidence::MarkovEvidenceWriter>,
        user_id: impl Into<String>,
    ) -> Self {
        Self {
            writer,
            user_id: user_id.into(),
        }
    }

    /// The user whose evidence this is, opaque to the agent.
    #[must_use]
    pub fn user_id(&self) -> &str {
        &self.user_id
    }

    pub(crate) fn writer(&self) -> &Arc<dyn crate::evidence::MarkovEvidenceWriter> {
        &self.writer
    }
}

impl std::fmt::Debug for EvidenceContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EvidenceContext").finish_non_exhaustive()
    }
}

/// The asking user's snapshot store, when the host attached one (`docs/45`).
pub struct SnapshotsContext {
    store: Arc<dyn crate::snapshots::SnapshotStore>,
    user_id: String,
}

impl SnapshotsContext {
    /// Bind a snapshot store to one authenticated user.
    #[must_use]
    pub fn new(
        store: Arc<dyn crate::snapshots::SnapshotStore>,
        user_id: impl Into<String>,
    ) -> Self {
        Self {
            store,
            user_id: user_id.into(),
        }
    }

    /// The user whose snapshots these are, opaque to the agent.
    #[must_use]
    pub fn user_id(&self) -> &str {
        &self.user_id
    }

    /// The store itself, for the tool context.
    pub(crate) fn store(&self) -> &Arc<dyn crate::snapshots::SnapshotStore> {
        &self.store
    }
}

impl Clone for SnapshotsContext {
    fn clone(&self) -> Self {
        Self {
            store: Arc::clone(&self.store),
            user_id: self.user_id.clone(),
        }
    }
}

impl std::fmt::Debug for SnapshotsContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Same rule as the other contexts: log the identity, never the store.
        f.debug_struct("SnapshotsContext")
            .field("user_id", &self.user_id)
            .finish()
    }
}

impl std::fmt::Debug for DrawingsContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The source is a callback into storage; printing it would print an
        // address. The user id is the fact worth logging -- and no more than
        // that, because request logs outlive the request.
        f.debug_struct("DrawingsContext")
            .field("user_id", &self.user_id)
            .finish()
    }
}

/// A question for the agent.
#[derive(Debug, Clone)]
pub struct AskRequest {
    /// Instrument, e.g. `BTCUSDT`.
    pub symbol: String,
    /// The user's question, in plain language.
    pub question: String,
    /// Explicit timeframe ladder, overriding the skill and the default.
    pub timeframes: Option<Vec<String>>,
    /// Pin a specific skill instead of retrieving by relevance.
    pub skill_id: Option<String>,
    /// Pin several skills at once (`docs/47`): the trader's stack.
    ///
    /// Combined with `skill_id` rather than replacing it -- the older field
    /// is what existing clients send, and a pin is a pin whichever field
    /// carried it. When both are empty the skill is retrieved by relevance,
    /// and relevance still answers with one.
    pub skill_ids: Vec<String>,
    /// Specialist mode for this turn. Defaults to the orchestrator so existing
    /// callers keep one UI-facing coordinator.
    pub mode: crate::modes::AgentMode,
    /// Candles per timeframe; `None` uses the context default.
    pub lookback: Option<usize>,
    /// The chart the user is looking at, when the shell told us.
    ///
    /// See [`crate::chart_context`] for why this is a *viewport* and not data:
    /// it says where to look, and every number in it is subject to the same
    /// grounding rule as a tool result.
    pub chart: Option<crate::chart_context::ChartContext>,
    /// The asking user's drawings, when the host attached them.
    ///
    /// `None` makes `get_user_drawings` report "no drawings source" rather
    /// than a bare chart -- see the tool for why those must not be confused.
    pub drawings: Option<DrawingsContext>,
    /// The asking user's memory, when the host attached it.
    ///
    /// `None` is a deployment without memory, which the prompt simply omits —
    /// the model is never told "you have no memory", because that reads as
    /// an apology rather than a configuration fact.
    pub memory: Option<MemoryContext>,
    /// The asking user's snapshot store, when the host attached it (`docs/45`).
    ///
    /// `None` makes `take_snapshot` report "no snapshot store is attached"
    /// rather than capture into the void.
    pub snapshots: Option<SnapshotsContext>,
    /// The host's Markov evidence journal, when the deployment measures
    /// reliability out of sample.
    pub evidence: Option<EvidenceContext>,
    /// The capture rendezvous, when the ask has a live screen behind it.
    /// `None` -- server-side runs, tests -- makes `look_at_chart` report the
    /// absence rather than wait on nothing.
    pub captures: Option<crate::captures::CapturesContext>,
    /// Backtests, when the host provides them.
    ///
    /// `None` is what the two backtest tools report ("no backtest runner is
    /// attached"), exactly like the other capabilities: a host that attaches
    /// nothing gets an honest answer instead of a fabricated base rate.
    pub backtests: Option<Arc<dyn crate::tools::BacktestRunner>>,
    /// The concept catalog, when attached.
    pub concept_catalog: Option<Arc<dyn crate::tools::ConceptCatalog>>,
    /// The composition runner, when attached.
    pub compositions: Option<Arc<dyn crate::tools::CompositionRunner>>,
    /// The host's web search (the deployment's SearXNG), when attached.
    ///
    /// `None` is what `search_web` reports ("web search is not configured"),
    /// exactly like the other capabilities: a host that attaches nothing gets
    /// an honest answer instead of training recall dressed as current fact.
    pub web_search: Option<Arc<dyn crate::web_search::WebSearcher>>,
    /// The capability registry scoped to this request's venue (`docs/39`).
    ///
    /// When attached, tool results carry a `provenance` block and the state
    /// render labels its sections. `None` makes no claims — data facts only.
    pub capabilities: Option<crate::capability_view::CapabilityView>,
    /// Recent Concept-Registry events for the ask's symbol, formatted by the
    /// gateway: evidence lines the model cites verbatim (levels, not prose).
    /// Attached like every other capability; absent in tools-only builds.
    pub concept_evidence: Option<Vec<String>>,
    /// Trader-edited concept states from the active chart. These provide the
    /// canonical detector, user terminology and parameters to the chat agent.
    pub concept_states: Vec<strategy_dsl::schema::RegistryConcept>,
    /// Measurements currently displayed by broker-specific chart indicators.
    pub indicator_context: Vec<IndicatorContext>,
    /// Images the user attached to the question: a chart photo, a book page,
    /// a drawing. They ride the first user message as image blocks, ahead of
    /// the question text, exactly like chart screenshots.
    pub attachments: Vec<AuthorImage>,
    /// Teach mode: the user asked the agent to explain the chart, not to call
    /// a trade.
    ///
    /// A toggle the shell can force on, because "explain what's happening here"
    /// is answered just as well by a thesis with nothing drawn. With this set,
    /// the run teaches by drawing -- one object per step, in reading order --
    /// and the same behaviour is available to the model on its own when the
    /// wording asks for a lesson and the toggle was never touched.
    pub teaching: bool,
    /// A document the user attached (PDF, text): its extracted text precedes
    /// the question, named, so the model can quote it against the market.
    pub attachment_document: Option<AuthorDocument>,
}

impl AskRequest {
    /// A question with everything else left to defaults.
    #[must_use]
    pub fn new(symbol: impl Into<String>, question: impl Into<String>) -> Self {
        Self {
            symbol: symbol.into(),
            question: question.into(),
            timeframes: None,
            skill_id: None,
            skill_ids: Vec::new(),
            mode: crate::modes::AgentMode::default(),
            lookback: None,
            chart: None,
            drawings: None,
            memory: None,
            snapshots: None,
            evidence: None,
            captures: None,
            backtests: None,
            concept_catalog: None,
            compositions: None,
            web_search: None,
            capabilities: None,
            concept_evidence: None,
            concept_states: Vec::new(),
            indicator_context: Vec::new(),
            attachments: Vec::new(),
            attachment_document: None,
            teaching: false,
        }
    }

    /// Teach mode: explain the chart by drawing on it, step by step.
    #[must_use]
    pub fn with_teaching(mut self, teaching: bool) -> Self {
        self.teaching = teaching;
        self
    }

    /// Attach images and an optional document to the question.
    #[must_use]
    pub fn with_attachments(
        mut self,
        attachments: Vec<AuthorImage>,
        attachment_document: Option<AuthorDocument>,
    ) -> Self {
        self.attachments = attachments;
        self.attachment_document = attachment_document;
        self
    }

    /// Pin a skill by id.
    #[must_use]
    pub fn with_skill(mut self, skill_id: impl Into<String>) -> Self {
        self.skill_id = Some(skill_id.into());
        self
    }

    /// Pin several skills by id (docs/47): every one of them governs the
    /// answer, so a trader can stack a liquidity skill on a structure skill
    /// instead of choosing between them.
    #[must_use]
    pub fn with_skill_ids(mut self, skill_ids: Vec<String>) -> Self {
        self.skill_ids = skill_ids;
        self
    }

    /// Override the ladder.
    #[must_use]
    pub fn with_timeframes(mut self, timeframes: Vec<String>) -> Self {
        self.timeframes = Some(timeframes);
        self
    }

    /// Attach the viewport the user is looking at.
    #[must_use]
    pub fn with_chart(mut self, chart: crate::chart_context::ChartContext) -> Self {
        self.chart = Some(chart);
        self
    }

    /// Attach the asking user's drawings, resolved by the host.
    ///
    /// Host-only, by construction: [`DrawingsContext`] is built from the
    /// authenticated identity one layer up and never parsed from a request
    /// body.
    #[must_use]
    pub fn with_drawings(mut self, drawings: DrawingsContext) -> Self {
        self.drawings = Some(drawings);
        self
    }

    /// Attach the asking user's memory, resolved by the host.
    ///
    /// Host-only for the same reason the drawings are: the id is a fact about
    /// *who is asking*, which no request body may state.
    #[must_use]
    pub fn with_memory(mut self, memory: MemoryContext) -> Self {
        self.memory = Some(memory);
        self
    }

    /// Attach the asking user's snapshot store, resolved by the host.
    ///
    /// Host-only like the rest of the capabilities: a store is a deployment
    /// decision, never a request-body field.
    #[must_use]
    pub fn with_snapshots(mut self, snapshots: SnapshotsContext) -> Self {
        self.snapshots = Some(snapshots);
        self
    }

    /// Attach the host's evidence journal. Host-only, like snapshots and
    /// drawings: the caller cannot choose whose evidence is written.
    #[must_use]
    pub fn with_evidence(mut self, evidence: EvidenceContext) -> Self {
        self.evidence = Some(evidence);
        self
    }

    /// Choose a specialist mode for this turn.
    #[must_use]
    pub fn with_mode(mut self, mode: crate::modes::AgentMode) -> Self {
        self.mode = mode;
        self
    }

    /// Attach the capture rendezvous for an ask with a screen behind it.
    ///
    /// Host-only like the rest: which screen a capture comes from is a fact
    /// about the authenticated connection, never a request-body field.
    #[must_use]
    pub fn with_captures(mut self, captures: crate::captures::CapturesContext) -> Self {
        self.captures = Some(captures);
        self
    }

    /// Attach the host's backtest runner.
    ///
    /// Host-only like the rest: a runner is a deployment capability (it costs
    /// venue fetches and CPU), so it is attached from server state, never
    /// parsed from a request body.
    #[must_use]
    pub fn with_backtests(mut self, runner: Arc<dyn crate::tools::BacktestRunner>) -> Self {
        self.backtests = Some(runner);
        self
    }

    /// Attach the concept catalog (the composition vocabulary).
    #[must_use]
    pub fn with_concept_catalog(mut self, catalog: Arc<dyn crate::tools::ConceptCatalog>) -> Self {
        self.concept_catalog = Some(catalog);
        self
    }

    /// Attach the composition runner.
    #[must_use]
    pub fn with_compositions(mut self, runner: Arc<dyn crate::tools::CompositionRunner>) -> Self {
        self.compositions = Some(runner);
        self
    }

    /// Attach the host's web search.
    ///
    /// Host-only like the rest: a search backend is a deployment capability
    /// (it costs outbound requests against the instance's engines), so it is
    /// attached from server state, never parsed from a request body.
    #[must_use]
    pub fn with_web_search(mut self, searcher: Arc<dyn crate::web_search::WebSearcher>) -> Self {
        self.web_search = Some(searcher);
        self
    }

    /// Attach the capability view for the venue this symbol trades on.
    ///
    /// Host-only: the provider and symbol class are facts about the
    /// deployment's data feed, which no request body may assert — a client
    /// naming its own venue would be naming its own fidelity labels.
    #[must_use]
    pub fn with_capabilities(mut self, view: crate::capability_view::CapabilityView) -> Self {
        self.capabilities = Some(view);
        self
    }

    /// Attach the concept evidence lines (the gateway's formatted events).
    pub fn with_concept_evidence(mut self, lines: Vec<String>) -> Self {
        self.concept_evidence = Some(lines);
        self
    }

    /// Attach the active chart's trader-edited detector states.
    #[must_use]
    pub fn with_concept_states(
        mut self,
        states: Vec<strategy_dsl::schema::RegistryConcept>,
    ) -> Self {
        self.concept_states = states;
        self
    }

    /// Attach measurements and provenance for the active chart indicators.
    #[must_use]
    pub fn with_indicator_context(mut self, context: Vec<IndicatorContext>) -> Self {
        self.indicator_context = context;
        self
    }
}

/// A compact reading from a chart indicator, including the data model used.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct IndicatorContext {
    /// Registry concept identifier.
    pub id: String,
    /// Broker-specific calculation mode.
    pub mode: String,
    /// Data readiness status reported by the server.
    pub status: String,
    /// Source data types used for this calculation.
    pub data_basis: Vec<String>,
    /// Human-readable limits and data availability notes.
    pub note: String,
    /// Whether this represents actual options-chain GEX.
    pub options_gex: bool,
    /// Latest plotted value for each available line.
    pub readings: Vec<IndicatorReading>,
}

/// One finite, latest plotted value from an indicator line.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct IndicatorReading {
    /// Chart line label.
    pub name: String,
    /// Numeric measurement.
    pub value: f64,
    /// Millisecond timestamp of this line's actual source observation, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_at_ms: Option<i64>,
}

/// What the agent hands back for a question.
#[derive(Debug, Clone)]
pub struct AgentAnswer {
    /// The explainable thesis. Every numeric field traces to [`Self::trace`].
    pub thesis: TradeThesis,
    /// The skill that supplied the methodology, if one was retrieved.
    pub skill: Option<String>,
    /// The ladder as read, coarse to fine.
    pub ladder: LadderView,
    /// Every tool call made during the turn, with its raw result.
    pub trace: Vec<ToolTrace>,
    /// LLM round trips used.
    pub turns: usize,
    /// Token usage across the whole turn.
    pub usage: Usage,
}

impl AgentAnswer {
    /// A typed, mode-labelled view of this answer.
    ///
    /// The prose thesis stays the source of truth; this wrapper gives callers
    /// one stable shape to display and to persist without parsing prose.
    #[must_use]
    pub fn mode_report(&self, mode: crate::modes::AgentMode) -> crate::modes::ModeReport {
        crate::modes::ModeReport {
            mode: mode.as_str().to_string(),
            symbol: self.thesis.symbol.clone(),
            timeframe: self.thesis.timeframe.clone(),
            direction: format!("{:?}", self.thesis.direction),
            confidence_pct: self.thesis.confidence_pct,
            narrative: self.thesis.narrative.clone(),
            tool_calls: self.trace.iter().map(|call| call.tool.clone()).collect(),
        }
    }
}

/// A request to review a generated document against a chart screenshot.
#[derive(Debug, Clone)]
pub struct ReviewRequest {
    /// The generated document's YAML source, as stored on the revision.
    pub document_source: String,
    /// What the user originally asked for, when known -- the review measures
    /// the rendered result against the request, not only against the source.
    pub original_request: Option<String>,
    /// The generator's own note about the preview replay (empty counts, a
    /// refusal reason). The reviewer reads it as a hint, not as truth.
    pub preview_note: String,
    /// Screenshots of the chart the document is attached to, newest first.
    pub images: Vec<crate::chart_context::ChartScreenshot>,
}

/// A natural-language request for a strategy document.
#[derive(Debug, Clone)]
pub struct StrategyRequest {
    /// What the user wants the strategy to do.
    pub description: String,
    /// Instrument the strategy trades.
    pub market: String,
    /// Timeframe the entry condition fires on.
    pub entry_timeframe: String,
    /// Pin a skill whose methodology the document should encode.
    pub skill_id: Option<String>,
    /// Registry states selected/edited on the active chart, pinned into drafts.
    pub concept_states: Vec<strategy_dsl::schema::RegistryConcept>,
    /// Validation-retry cap; `None` uses [`DEFAULT_MAX_ATTEMPTS`].
    pub max_attempts: Option<usize>,
    /// Screenshots attached ahead of the description, chart captures most
    /// recently first.
    ///
    /// This is the "start anywhere" half of the generator: a user pastes a
    /// chart screenshot -- often of somebody else's indicator -- and the
    /// model reads the drawing's zones, bands and markers off it and drafts
    /// the matching document. Images ride on the **first user message**
    /// rather than a separate one, for the same reason `ask` does it: an
    /// image-only turn would consume the attempt loop's turn budget for no
    /// reasoning.
    pub images: Vec<crate::chart_context::ChartScreenshot>,
    /// The existing document this request EDITS, when there is one.
    ///
    /// Present means "revise this, don't start over": the loop's first user
    /// message carries the current source verbatim and the prompt gains an
    /// edit-mode section. `None` keeps the original from-scratch behaviour,
    /// so a first generation is byte-identical in behaviour.
    pub base_document: Option<String>,
    /// Capabilities the agent should use to determine tool availability.
    pub capabilities: Option<crate::capability_view::CapabilityView>,
}

impl StrategyRequest {
    /// A description, market and entry timeframe; everything else default.
    #[must_use]
    pub fn new(
        description: impl Into<String>,
        market: impl Into<String>,
        entry_timeframe: impl Into<String>,
    ) -> Self {
        Self {
            description: description.into(),
            market: market.into(),
            entry_timeframe: entry_timeframe.into(),
            skill_id: None,
            concept_states: Vec::new(),
            max_attempts: None,
            images: Vec::new(),
            base_document: None,
            capabilities: None,
        }
    }

    /// Attach a screenshot for the model to read the indicator off.
    #[must_use]
    pub fn with_image(mut self, image: crate::chart_context::ChartScreenshot) -> Self {
        self.images.push(image);
        self
    }

    /// Make this request an EDIT of `source` rather than a fresh generation.
    #[must_use]
    pub fn with_base_document(mut self, source: impl Into<String>) -> Self {
        self.base_document = Some(source.into());
        self
    }

    /// Attach the active chart's exact registry states for strategy generation.
    #[must_use]
    pub fn with_concept_states(
        mut self,
        states: Vec<strategy_dsl::schema::RegistryConcept>,
    ) -> Self {
        self.concept_states = states;
        self
    }

    /// Attach capabilities for tool availability filtering.
    #[must_use]
    pub fn with_capabilities(
        mut self,
        capabilities: crate::capability_view::CapabilityView,
    ) -> Self {
        self.capabilities = Some(capabilities);
        self
    }
}

/// A strategy document that has passed validation, plus how it got there.
#[derive(Debug, Clone)]
pub struct GeneratedStrategy {
    /// The document, wrapped in the validating type so it cannot be handed to
    /// the runtime without having passed (`docs/09`: never a silently-invalid
    /// document).
    validated: strategy_dsl::ValidatedStrategy,
    /// The YAML as the model produced it, for storage and diffing.
    pub yaml: String,
    /// How many draft/validate round trips it took.
    pub attempts: usize,
    /// Every validation error that was fed back and fixed. Empty means the
    /// first draft was already valid.
    pub repaired_errors: Vec<String>,
}

impl GeneratedStrategy {
    /// The validated document.
    #[must_use]
    pub fn document(&self) -> &strategy_dsl::StrategyDocument {
        self.validated.document()
    }

    /// Consume into the validated wrapper, for handing to `strategy-runtime`.
    #[must_use]
    pub fn into_validated(self) -> strategy_dsl::ValidatedStrategy {
        self.validated
    }
}

/// Tunables for the orchestrator.
#[derive(Debug, Clone)]
pub struct AgentConfig {
    /// Cap on round trips the model may spend calling analysis tools.
    ///
    /// One further turn is always allowed after this, reserved for the
    /// answer: see [`Agent::ask`].
    pub max_turns: usize,
    /// Cap on validation retries per strategy.
    pub max_attempts: usize,
    /// Output token cap per request.
    pub max_tokens: u32,
    /// Sampling temperature. Zero by default: this is analysis, not prose.
    pub temperature: f32,
    /// Candles per timeframe when reading the ladder.
    pub lookback: usize,
    /// Passed through to `analytics-core` when building each `MarketState`.
    pub market_state: MarketStateConfig,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            max_turns: DEFAULT_MAX_TURNS,
            max_attempts: DEFAULT_MAX_ATTEMPTS,
            max_tokens: 4096,
            temperature: 0.0,
            lookback: 300,
            market_state: MarketStateConfig::default(),
        }
    }
}

/// One capture a run asked the screen for, and the pass it belongs to.
///
/// The id alone is not enough any more: six plain frames and six marked ones
/// can name the same timeframe, and the caption the model reads has to say
/// which of the two it is looking at.
#[derive(Debug, Clone)]
struct CaptureRequest {
    id: String,
    timeframe: String,
    marked: bool,
}

/// Wait on every outstanding capture at once, up to `rounds` polls `gap` apart.
///
/// Serial waiting is the bug: six ids polled one after another is up to six
/// full timeouts of nothing happening on screen, and a marked pass asks for all
/// six in the same turn. One deadline, every id checked each round, is the same
/// wall clock as the fastest upload and keeps the misses honest.
///
/// Returns one entry per request, in the order they were asked, so the
/// captions the model reads line up with the frames it was told to expect. A
/// `None` is a reported miss, never a silently dropped frame.
async fn poll_captures(
    source: &dyn crate::captures::ChartCaptureSource,
    outstanding: &mut Vec<CaptureRequest>,
    rounds: usize,
    gap: std::time::Duration,
) -> Vec<(
    CaptureRequest,
    Option<crate::chart_context::ChartScreenshot>,
)> {
    let waiting = std::mem::take(outstanding);
    let mut settled: Vec<Option<crate::chart_context::ChartScreenshot>> =
        (0..waiting.len()).map(|_| None).collect();
    let mut asked = 0usize;
    while asked < rounds {
        for round in 0..waiting.len() {
            if settled[round].is_some() {
                continue;
            }
            if let Some(shot) = source.take(&waiting[round].id).await {
                settled[round] = Some(shot);
            }
        }
        asked += 1;
        if asked < rounds && settled.iter().any(Option::is_none) {
            tokio::time::sleep(gap).await;
        }
    }
    waiting.into_iter().zip(settled).collect()
}

/// The agent: LLM + tools + skills, in one loop.
pub struct Agent {
    llm: Arc<dyn LlmClient>,
    registry: ToolRegistry,
    skills: SkillLibrary,
    config: AgentConfig,
    /// Prelude results keyed by engine, symbol and newest candle time.
    prelude_cache: std::sync::Mutex<HashMap<String, (i64, serde_json::Value)>>,
}

impl Agent {
    /// Assemble an agent from its parts.
    #[must_use]
    pub fn new(llm: Arc<dyn LlmClient>, skills: SkillLibrary, config: AgentConfig) -> Self {
        Self {
            llm,
            registry: ToolRegistry::market_analysis(),
            skills,
            config,
            prelude_cache: std::sync::Mutex::new(HashMap::new()),
        }
    }

    /// The model client, for callers that drive their own generation loop
    /// (the pine-lite studio's code path) over the same provider the agent
    /// was built with.
    #[must_use]
    pub fn llm(&self) -> &Arc<dyn LlmClient> {
        &self.llm
    }

    /// The same agent over a different skill library.
    ///
    /// The gateway's per-request library is the shipped files merged with the
    /// asking user's own skills, so a deployment-primary agent built at boot
    /// cannot carry it. Cloning the client and config is cheap (an `Arc` and
    /// a small struct); the alternative — rebuilding the client per request —
    /// would redo the provider's construction for nothing.
    #[must_use]
    pub fn with_skills(&self, skills: SkillLibrary) -> Self {
        Self {
            llm: Arc::clone(&self.llm),
            registry: ToolRegistry::market_analysis(),
            skills,
            config: self.config.clone(),
            prelude_cache: std::sync::Mutex::new(
                self.prelude_cache
                    .lock()
                    .map(|cache| cache.clone())
                    .unwrap_or_default(),
            ),
        }
    }

    /// The configured completion budget, in tokens.
    #[must_use]
    pub fn max_tokens(&self) -> u32 {
        self.config.max_tokens
    }

    /// The configured sampling temperature.
    #[must_use]
    pub fn temperature(&self) -> f32 {
        self.config.temperature
    }

    /// Answer a question with a thesis.
    ///
    /// The turn budget running out without a `submit_thesis` call is not an
    /// error: the answer is a stand-aside thesis rendered from the run's own
    /// tool results, because a failure banner after a minute of waiting is the
    /// worst possible answer and the findings are grounded numbers.
    ///
    /// # Errors
    /// [`AgentError::NoData`] when the ladder has no candles at all;
    /// [`AgentError::Ungrounded`] when the thesis cites numbers no tool
    /// reported on its last turn.
    pub async fn ask(
        &self,
        request: &AskRequest,
        data: &dyn crate::tools::MarketDataSource,
    ) -> Result<AgentAnswer, AgentError> {
        self.ask_with_progress(request, data, &NoProgress).await
    }

    /// [`Self::ask`], reporting each step to `progress` as it happens.
    ///
    /// The steps are not decoration. This call takes about a minute, most of it
    /// waiting on the model, and a socket that says nothing for a minute is
    /// indistinguishable from one that has died. See [`crate::progress`] for
    /// why the reporting is progress rather than streamed tokens.
    ///
    /// # Errors
    /// As [`Self::ask`].
    pub async fn ask_with_progress(
        &self,
        request: &AskRequest,
        data: &dyn crate::tools::MarketDataSource,
        progress: &dyn ProgressSink,
    ) -> Result<AgentAnswer, AgentError> {
        let selection = self.select_skills(request)?;
        let skills: Vec<&Skill> = selection.iter().map(|(skill, _)| skill).collect();
        // Every pinned skill's gaps, named: "FVG Scalp: tick data is absent"
        // reads as what it is, and two skills' gaps never blur into one list.
        let skill_gaps: Vec<String> = selection
            .iter()
            .flat_map(|(skill, gaps)| {
                gaps.iter()
                    .map(|gap| format!("{}: {gap}", skill.name))
                    .collect::<Vec<_>>()
            })
            .collect();

        // The user's own resolution anchors the ladder. A question asked while
        // looking at the 5m chart is about the 5m chart, and answering it from
        // the default 1D/4H/1H/5M ladder reads the right market at the wrong
        // place. The anchor only *promotes* a timeframe into a ladder that
        // already exists -- it never replaces the higher-timeframe context,
        // which is the part that makes the answer more than a zoomed-in guess.
        let chart_anchor = request
            .chart
            .as_ref()
            .and_then(crate::chart_context::ChartContext::ladder_anchor);

        let ladder = match &request.timeframes {
            Some(frame_strings) => TimeframeLadder::from_strs(frame_strings),
            None => match skills.first() {
                Some(s) => TimeframeLadder::from_skill(s),
                None => TimeframeLadder::default(),
            },
        };
        // A lesson is shown six charts, so a lesson reads six rungs -- and the
        // client's array may only *promote* rungs into that ladder, never
        // replace it. The desk sends `timeframes: [activeTimeframe()]` with
        // every question, and honouring that literally on a teaching run left
        // the ladder one rung wide: the marked pass then kept "all six" as "all
        // one", and the grounding band was built from a single resolution while
        // the answer claimed to have re-checked six pictures. The ordinary
        // question keeps the ladder its client asked for; widening it is a cost
        // decision nobody has made yet.
        let ladder = if request.teaching {
            TimeframeLadder::new(
                crate::multi_timeframe::MARKED_LADDER
                    .iter()
                    .copied()
                    .chain(ladder.timeframes().iter().copied())
                    .collect(),
            )
        } else {
            ladder
        };
        let ladder = match chart_anchor {
            Some(anchor) if !ladder.timeframes().contains(&anchor) => {
                let mut timeframes = ladder.timeframes().to_vec();
                timeframes.push(anchor);
                TimeframeLadder::new(timeframes)
            }
            _ => ladder,
        };
        if ladder.is_empty() {
            return Err(AgentError::DataUnavailable {
                symbol: request.symbol.clone(),
                timeframe: "ladder".into(),
                reason: "no usable timeframes in the request, skill, or default ladder".into(),
            });
        }

        let lookback = request.lookback.unwrap_or(self.config.lookback);
        progress.report(Progress::ReadingMarket {
            symbol: request.symbol.clone(),
            timeframes: ladder.len(),
        });

        // Memory is read **before** the prompt is built, in parallel with the
        // ladder reading: the recall section must be in the system prompt from
        // turn one, because a memory the model has to ask for is one it will
        // not use. A storage failure degrades to "no memories" rather than
        // failing the question — amnesia must not take the analysis down.
        let memories = match &request.memory {
            Some(memory) => match memory
                .source
                .recall(
                    memory.user_id(),
                    &request.symbol,
                    crate::agent_memory::RECALL_LIMIT,
                )
                .await
            {
                Ok(rows) => Some(rows),
                Err(err) => {
                    tracing::warn!(target: "ai_agent", %err, "memory recall failed; continuing without it");
                    None
                }
            },
            None => None,
        };
        let view = analyze_ladder(
            data,
            &request.symbol,
            &ladder,
            &self.config.market_state,
            lookback,
            progress,
        )
        .await?;

        // Grounding starts from the ladder: every price the model is about to
        // be shown is a price it is allowed to cite.
        let mut range = PriceRange::new();
        let mut trace = Vec::new();
        for frame in &view.frames {
            let args = json!({"symbol": request.symbol, "timeframe": frame.timeframe.to_string()});
            let result = serde_json::to_value(&frame.state)?;
            range.observe_result(&result);
            trace.push(ToolTrace {
                tool: "analyze_timeframe".into(),
                args,
                result,
            });
        }

        // The chart the user is looking at is a source of prices on the same
        // footing as the ladder. The prompt prints its visible axis and the
        // levels the user drew on it at the model as facts about the screen it
        // was asked about, so a band built without them refuses the very numbers
        // the shell displayed -- and the harvest already knows `price_low`,
        // `price_high` and `price`. This is a guard against a model inventing a
        // level, not against a client lying about its own chart: a packet that
        // reports a fictional axis widens its own band, and the shell that sent
        // it is the only one that could have been fooled.
        if let Some(chart) = &request.chart {
            range.observe_result(&serde_json::to_value(chart)?);
        }

        // Tools must be available before the prompt so the capability summary
        // can be built. The prompt will receive the full list but filter it to
        // exposed tools.
        let mut tools = request
            .mode
            .filter_tools(self.registry.exposed_tools(request.capabilities.as_ref()));
        tools.push(submit_thesis_spec());

        // Drawing duty: a chart-analysis skill whose rules say DRAW and a host
        // that attached a writer together mean the thesis is not the whole
        // deliverable -- the patterns belong on the chart. The flag is hoisted
        // so the submit gate below can enforce it, not just announce it.
        let can_draw = request
            .drawings
            .as_ref()
            .is_some_and(|d| d.writer().is_some());
        // Whether the run can photograph the user's screen at all. The teaching
        // prompt promises a second look, and promising it to a run with no
        // screen attached is the same broken promise the drawing text refuses to
        // make for a run with no writer.
        let can_look = request.captures.is_some();
        let skill_requires_drawing = skills.iter().any(|s| {
            s.rules
                .iter()
                .any(|r| r.trim_start().to_ascii_uppercase().starts_with("DRAW"))
        });
        // The stack's name for the thesis: one id per pinned skill, joined.
        // A single pin reads exactly as it always did.
        let skill_used: Option<String> = if skills.is_empty() {
            None
        } else {
            Some(
                skills
                    .iter()
                    .map(|s| s.id())
                    .collect::<Vec<_>>()
                    .join(" + "),
            )
        };

        let system = ask_system_prompt(
            &request.symbol,
            &skills,
            &skill_gaps,
            &tools,
            &view,
            request.chart.as_ref(),
            memories.as_deref(),
            can_draw,
            can_look,
            request.teaching,
        );
        let system = format!("{system}\n\n{}", request.mode.instruction());
        // Screenshots ride on the first user message, primary view first. It is
        // attached here rather than as a separate message because Bedrock
        // requires a `user` turn to alternate with `assistant`, and an extra
        // image-only message would consume a turn of the loop's budget for no
        // reasoning. Multi-chart shells label each capture so the prompt's
        // image list (from `ChartContext::render`) pairs each caption to the
        // block at the same position.
        let shots: Vec<&crate::chart_context::ChartScreenshot> = request
            .chart
            .as_ref()
            .map(crate::chart_context::ChartContext::all_screenshots)
            .unwrap_or_default();
        let mut first_content: Vec<ContentBlock> = Vec::with_capacity(shots.len() + 1);
        for shot in &shots {
            first_content.push(ContentBlock::Image {
                media_type: shot.media_type.clone(),
                data: shot.data.clone(),
            });
        }
        // The user's own attachments ride ahead of the question, after the
        // chart screenshots: the prompt's image list pairs captions to blocks
        // in order, and chart captions come first.
        for image in &request.attachments {
            first_content.push(ContentBlock::Image {
                media_type: image.media_type.clone(),
                data: image.data_base64.clone(),
            });
        }
        let question_text = match &request.attachment_document {
            Some(doc) => format!(
                "Attached document ({}):\n\n{}\n\n---\n\n{}",
                doc.name, doc.text, request.question
            ),
            None => request.question.clone(),
        };
        // Concept evidence rides *before* the question: the model reads what
        // the registry detected, then the ask. Levels, never prose -- the
        // grounding rule applies here exactly as it does to tool results.
        let question_text = match &request.concept_evidence {
            Some(lines) if !lines.is_empty() => format!(
                "Concept Registry events on {} (most recent first; cite these levels verbatim):\n{}\n\n---\n\n{}",
                request.symbol,
                lines.iter().map(|l| format!("- {l}")).collect::<Vec<_>>().join("\n"),
                question_text
            ),
            _ => question_text,
        };
        let question_text = if request.concept_states.is_empty() {
            question_text
        } else {
            let serialized = serde_json::to_string_pretty(&request.concept_states)
                .unwrap_or_else(|_| "[]".into());
            format!(
                "Trader-edited concept states on the active chart (canonical detector ids, trader terminology, pinned versions and parameters):\n```json\n{serialized}\n```\nUse these states when discussing or composing concepts. Preserve the trader's names and settings unless explicitly asked to change them. States from different concept families can be combined with each other, inline concepts and indicators.\n\n---\n\n{question_text}"
            )
        };
        let question_text = if request.indicator_context.is_empty() {
            question_text
        } else {
            let serialized = serde_json::to_string_pretty(&request.indicator_context)
                .unwrap_or_else(|_| "[]".into());
            format!(
                "Active chart indicator readings and provenance (measurements from the displayed pane; do not infer unavailable inputs):\n```json\n{serialized}\n```\nA reading's `observed_at_ms` is the time of its latest actual source observation; call out older observations as stale instead of treating carried-forward values as live. Treat these as broker/data-source-specific measurements, not dealer options gamma exposure. `options_gex: false` means no options-chain GEX is being measured. This pane is an indicator for chart analysis, not a registry event or backtestable strategy condition. Do not claim it was backtested or use its readings as a strategy signal; explain the mode, data basis, status, observation age, and limitations when relevant.\n\n---\n\n{question_text}"
            )
        };
        first_content.push(ContentBlock::Text(question_text));
        let mut messages = vec![Message {
            role: crate::llm_client::Role::User,
            content: first_content,
        }];

        // Every capability rides the request and lands here: absent unless the
        // host attached one, and the tool says so rather than implying the
        // answer. The drawings source is the same shape, and so is the
        // backtest runner -- attached by the gateway, absent in tests and
        // tools-only builds, reported honestly either way.
        let mut ctx = ToolContext::new(data)
            .with_config(self.config.market_state.clone())
            // The asking turn's progress stream rides into the tools, so a
            // ladder read announces each timeframe *before* it runs and the
            // shell can put that frame's picture on screen while the model is
            // still reading it. `ask` passes `NoProgress`, which discards.
            .with_progress(progress)
            // The marked review photographs this run's ladder, so which rungs
            // are photographed is the run's fact to hand over, not a list the
            // model types into a tool argument. A lesson that re-checked two of
            // six pictures could not say it had re-checked its own work, and
            // the promise the lesson is sold on is that it did.
            .with_review_ladder(&ladder);
        // The chart the user is looking at sets the DEFAULT data window: a
        // tool call without its own limit on this symbol+timeframe reads the
        // candles the user sees -- leftmost visible bar through the newest --
        // so "analyze my chart" and "the chart" name the same data.
        if let Some(chart) = &request.chart {
            if let (Some(timeframe), Some(from_ns), Some(to_ns)) =
                (chart.timeframe, chart.visible_from_ns, chart.visible_to_ns)
            {
                ctx = ctx.with_viewport(&request.symbol, timeframe, from_ns, to_ns);
            }
        }
        if let Some(runner) = &request.backtests {
            ctx = ctx.with_backtests(runner.as_ref());
        }
        if let Some(catalog) = &request.concept_catalog {
            ctx = ctx.with_concept_catalog(catalog.as_ref());
        }
        if let Some(runner) = &request.compositions {
            ctx = ctx.with_compositions(runner.as_ref());
        }
        if let Some(searcher) = &request.web_search {
            ctx = ctx.with_web_search(searcher.as_ref());
        }
        if let Some(view) = &request.capabilities {
            ctx = ctx.with_capabilities(view.clone());
        }

        // One canonical master report replaces seven overlapping prelude
        // reports. Its model-facing result is a bounded staged brief; the
        // unabridged result remains in provenance, and focused tools stay
        // available when a specific detail is needed.
        let prelude_calls = if request.mode == crate::modes::AgentMode::Strategy {
            Vec::new()
        } else {
            vec![ToolCall {
                id: "market-conclusion-prelude".into(),
                name: "analyze_market_conclusion".into(),
                input: json!({
                    "symbol": request.symbol,
                    "timeframes": ["1h", "15m", "5m"],
                    "lookback": 120,
                }),
            }]
        };
        // One newest-bar timestamp per symbol so a cached prelude result is
        // reused only while the underlying candles are unchanged.
        let newest_ns = data
            .latest_candle_time(&request.symbol, analytics_core::Timeframe::M5)
            .await
            .ok()
            .flatten()
            .unwrap_or(0);
        for call in prelude_calls {
            let tool = call.name.clone();
            let args = call.input.clone();
            let started = std::time::Instant::now();
            let cache_key = format!("{}:{}:{}", tool, request.symbol, newest_ns);
            let cached = self
                .prelude_cache
                .lock()
                .ok()
                .and_then(|cache| cache.get(&cache_key).cloned());
            let (result, was_cached) = match cached {
                Some((_, value)) => (Ok(value), true),
                None => (self.registry.execute(&call, &ctx).await, false),
            };
            let elapsed_ms = started.elapsed().as_millis() as u64;
            trace.push(ToolTrace {
                tool: "prelude_timing".into(),
                args: json!({"tool": tool, "symbol": request.symbol, "cache_key": newest_ns}),
                result: json!({"elapsed_ms": elapsed_ms, "cached": was_cached}),
            });
            match result {
                Ok(result) => {
                    if !was_cached {
                        if let Ok(mut cache) = self.prelude_cache.lock() {
                            if cache.len() > 128 {
                                cache.clear();
                            }
                            cache.insert(cache_key, (newest_ns, result.clone()));
                        }
                    }
                    trace.push(ToolTrace {
                        tool: tool.clone(),
                        args,
                        result: result.clone(),
                    });
                    let model_result = crate::context_budget::for_model(&tool, &result);
                    messages.push(Message::user(format!(
                        "Canonical {tool} research brief (full report remains in provenance):\n{}",
                        model_result
                    )));
                }
                Err(error) => {
                    trace.push(ToolTrace {
                        tool,
                        args,
                        result: json!({"stored": false, "error": error.to_string()}),
                    });
                }
            }
        }

        // The memory tools get the same grant the loop already holds, so the
        // model's explicit `remember` cannot write where the auto-store could
        // not: one identity, one door.
        if let Some(memory) = &request.memory {
            ctx = ctx.with_memory(
                memory.source.as_ref(),
                memory.writer.as_deref(),
                memory.user_id(),
            );
        }
        if let Some(drawings) = &request.drawings {
            ctx = ctx.with_drawings(drawings.source.as_ref(), drawings.user_id());
            // Writes ride the same grant: no writer attached means the write
            // tools report their absence, exactly like the read tool.
            if let Some(writer) = drawings.writer() {
                ctx = ctx.with_drawing_writer(writer.as_ref(), drawings.user_id());
            }
        }
        if let Some(snapshots) = &request.snapshots {
            ctx = ctx.with_snapshots(snapshots.store().as_ref(), snapshots.user_id());
        }
        if let Some(evidence) = &request.evidence {
            ctx = ctx.with_evidence(evidence.writer().as_ref(), evidence.user_id());
        }
        if let Some(captures) = &request.captures {
            ctx = ctx.with_captures(captures.source().as_ref());
        }

        let mut usage = Usage {
            input_tokens: None,
            output_tokens: None,
        };
        let mut turns = 0_usize;
        // Tool skills whose doctrine has already been injected this turn-set
        // (docs/40): doctrine rides the *first* result from its family, not
        // every one — the model has the rules from then on, and repeating
        // them would be prompt-stuffing by another door.
        let mut shown_doctrine = std::collections::HashSet::new();
        // Images dominate a turn's token cost the way attached screenshots
        // do, so a run gets the same budget the question itself gets.
        /// Captures one ordinary run may ask the screen for.
        const MAX_CAPTURES_PER_RUN: usize = 3;

        /// Captures a mentor run may ask for: the ladder twice, at six timeframes.
        ///
        /// The budget is a cost guard, not a correctness rule -- twelve pictures is the
        /// price of the two-pass review the product owner asked for, and the two extra
        /// turns it spends are the difference between describing a chart and checking
        /// the marks against it.
        const MENTOR_CAPTURES_PER_RUN: usize = 12;
        let mut captures_used = 0_usize;
        // Marked frames this run has actually been shown. The duty discharges on
        // the first one, not on the tool call: six photographs and two that came
        // back is a review of two charts. Run-level, beside `captures_used`, for
        // the same reason -- inside the turn loop it would reset every turn, and
        // a counter that resets makes the duty permanent.
        let mut marked_frames_seen = 0usize;
        // The refusal is spent once. A second one is a run burning turns on a
        // mistake it has already been told about.
        let mut marked_refusal_used = false;
        // Web pattern images share the captures' budget discipline: images
        // dominate a turn's token cost, so a run gets few and they are counted.
        const MAX_PATTERN_IMAGES_PER_RUN: usize = 4;
        let mut pattern_images_used = 0_usize;
        // Whether any drawing-family call ran this analysis. The submit gate
        // reads it when the loaded skill's rules say DRAW.
        let mut drew_this_run = false;
        // The run's own findings, kept for the auto-draw fallback: a model
        // that reads everything and draws nothing still produced grounded
        // analysis, and the chart deserves it. The fallback renders the
        // detector's own anchors, never an invented coordinate.
        let mut findings = RunFindings::default();
        let mut auto_draw_attempted = false;
        // Set once a turn comes back as prose with no call in it. The analysis
        // phase normally leaves the choice to the model; a model that has
        // already written a call as text has shown it will not take that choice,
        // so from then on the wire requires one. Run-level: the habit does not
        // wear off between turns, and a live run repeated it five times.
        let mut force_tools = false;

        // `max_turns` turns of analysis, then `ANSWER_TURNS` that can only
        // answer. Reserving them matters: a question that ends on another data
        // call produces no thesis at all, which is the worst possible failure
        // after the user has already waited a minute.
        let total = self.config.max_turns + ANSWER_TURNS;
        for turn in 0..total {
            turns = turn + 1;
            let answering = turn >= self.config.max_turns;
            let last = turn + 1 == total;

            // Auto-draw, once, at the answer phase's door: the analysis turns
            // are spent and the model never drew, so the orchestrator renders
            // what the tools established. A live model that narrates "I need
            // to draw" and then re-reads instead cannot strand the chart blank
            // any more. The drawings carry the detector's anchors and a reason
            // that says they were auto-rendered, and the model is told, so it
            // can name the objects rather than duplicate them.
            if answering
                && can_draw
                && skill_requires_drawing
                && !drew_this_run
                && !auto_draw_attempted
            {
                auto_draw_attempted = true;
                if let (Some(writer), Some(user_id)) = (ctx.drawing_writer, ctx.user_id) {
                    let drew =
                        auto_draw_findings(&request.symbol, &findings, writer, user_id, &mut trace)
                            .await;
                    if drew > 0 {
                        drew_this_run = true;
                        tracing::info!(
                            target: "ai_agent",
                            drew,
                            "auto-rendered the run's findings onto the chart"
                        );
                        progress.report(Progress::Tool {
                            name: format!("auto-draw ({drew} objects)"),
                        });
                        messages.push(Message::user(format!(
                            "The analysis's findings were drawn on the chart for you: {drew} \
                             object(s) from the detectors' own anchors (patterns framed with \
                             their entry lines, or the nearest liquidity/structure levels). \
                             Do not redraw them; name them in the thesis where they matter."
                        )));
                    }
                }
            }

            // The drawing duty does NOT delay the answer phase (that was tried:
            // a model that never submits early simply burned the whole budget
            // on reads, the gate never fired, and the run ended thesis-less).
            // Instead the answer phase keeps the drawing family on the table
            // while the duty is owed, so the gate's "draw first" correction is
            // one the model can still obey; once a drawing has landed, the
            // phase collapses to submit-only as before.
            //
            // Mentor mode owes the duty too, and for a different reason: its
            // deliverable *is* the marks, and the point being made when the
            // answer phase begins is usually the one still needing a drawing.
            // The skill gate below keeps its own skill-specific correction
            // wording -- a lesson with no skill pinned must not borrow it.
            let drawing_owed =
                can_draw && !drew_this_run && (skill_requires_drawing || request.teaching);
            // Mentor mode owes the second look. A run that drew the zones and
            // then wrote the plan from the plain pictures is the exact failure
            // the two-pass review exists to prevent, and the model will do it:
            // the analysis is finished as far as its numbers go.
            //
            // Both halves of the promise have to hold, or the duty asks for a
            // lie. A screen with nothing on it to review is not a second look:
            // with no drawing writer the prompt tells the model in plain words
            // not to spend a turn on `review_marked_charts`, and a duty still
            // owed there answered the first submit with "call it and read the
            // six frames" -- so the model obeyed, photographed six charts it
            // had drawn on none of, and discharged the review with exactly the
            // false claim the review exists to catch.
            let marked_review_owed =
                request.teaching && can_draw && can_look && marked_frames_seen == 0;
            let duties_owed = drawing_owed || marked_review_owed;
            let (turn_tools, tool_choice) = if answering {
                if duties_owed {
                    let mut set = vec![submit_thesis_spec()];
                    if drawing_owed {
                        // submit + the write side of the drawing family. The read
                        // side is deliberately absent: a live run stalled here
                        // re-reading get_user_drawings twice instead of drawing,
                        // and the drawings it might re-read were already listed in
                        // the analysis phase.
                        set.extend(
                            tools
                                .iter()
                                .filter(|s| {
                                    matches!(
                                        s.name.as_str(),
                                        "create_drawing" | "update_drawing" | "delete_drawing"
                                    )
                                })
                                .cloned(),
                        );
                    }
                    if marked_review_owed && !last {
                        // The refusal's instruction is "call review_marked_charts".
                        // A tool set without it makes that impossible to obey, and
                        // the run would spend both answer turns hitting a wall the
                        // gate built -- the record would say the model refused when
                        // the orchestrator never offered the tool.
                        //
                        // `!last` because the offer only makes sense while a turn
                        // remains to submit in afterwards: a model that spends its
                        // last turn on the review answers nothing, and Task 8's
                        // refusal is already suppressed there (`if !last` at the
                        // submit door), so the honest thing on offer is the thesis
                        // with its "skipped" provenance row -- not a tool call that
                        // would cost the run its answer.
                        set.extend(
                            tools
                                .iter()
                                .filter(|s| s.name.as_str() == "review_marked_charts")
                                .cloned(),
                        );
                    }
                    (set, Some(ToolChoice::Any))
                } else {
                    (
                        vec![submit_thesis_spec()],
                        Some(ToolChoice::Tool(SUBMIT_THESIS.into())),
                    )
                }
            } else {
                (
                    tools.clone(),
                    if force_tools {
                        Some(ToolChoice::Any)
                    } else {
                        None
                    },
                )
            };

            progress.report(Progress::Thinking {
                turn: turn + 1,
                total,
                answering,
            });
            let response = self
                .llm
                .complete(LlmRequest {
                    system: Some(system.clone()),
                    messages: crate::context_budget::bounded_history(&messages),
                    tools: turn_tools,
                    tool_choice,
                    max_tokens: self.config.max_tokens,
                    temperature: self.config.temperature,
                })
                .await?;
            usage = usage + response.usage;

            let calls = response.message.tool_calls();
            messages.push(response.message.clone());

            if calls.is_empty() || answering {
                // An empty or unsubmitted answer turn is the one failure a
                // user actually sees, and it says nothing about why. Log what
                // came back -- stop reason, which tools it actually called,
                // and the text -- so it can be diagnosed without re-running
                // against the live provider.
                tracing::warn!(
                    target: "ai_agent",
                    turn,
                    last,
                    stop_reason = ?response.stop_reason,
                    calls = calls.len(),
                    tools = %calls.iter().map(|c| c.name.as_str()).collect::<Vec<_>>().join(","),
                    text = %response.message.text().chars().take(200).collect::<String>(),
                    "no submit_thesis on this turn"
                );
            }

            if calls.is_empty() {
                // Prose only. Some models narrate before calling, so nudge
                // unless there is no turn left to nudge into -- and make the
                // next turn's choice mandatory, because a nudge alone is what
                // the model just ignored.
                if last {
                    break;
                }
                force_tools = true;
                messages.push(Message::user(if answering {
                    "Answer by calling submit_thesis with the structured fields. \
                     Do not answer in prose."
                } else {
                    "Continue by calling one of the tools offered. A tool call \
                     written as text is not a call and does nothing. Call \
                     submit_thesis when the work is finished, not before."
                }));
                continue;
            }

            let mut results = Vec::new();
            let mut submitted = None;
            // Capture requests issued this turn, in issue order: the commands
            // ride the progress channel the moment they are dispatched, and the
            // uploads are collected after the call loop, before the results go.
            let mut pending_captures: Vec<CaptureRequest> = Vec::new();
            // Images a tool staged for the vision path (`search_pattern_images`):
            // collected like captures and merged into the same results message.
            let mut pending_images: Vec<ContentBlock> = Vec::new();
            for call in &calls {
                if call.name == SUBMIT_THESIS {
                    submitted = Some(call);
                    break;
                }
                if answering {
                    // The write side of the drawing family still runs while the
                    // duty is owed -- the gate's correction names these tools,
                    // so refusing them would make the correction impossible to
                    // follow. Every other tool is refused rather than run:
                    // executing it would be the whole bug, the model asking for
                    // data out of habit and spending the turn reserved for the
                    // answer. The read side is refused too -- see the tool-set
                    // comment above.
                    let drawing_allowed = drawing_owed
                        && matches!(
                            call.name.as_str(),
                            "create_drawing" | "update_drawing" | "delete_drawing"
                        );
                    // Same argument for the marked duty: the tool the answer-door
                    // gate names is the tool the model must still be able to call,
                    // or the correction asks for a call the phase refuses. The
                    // frames it photographs are the run's own marked charts, so
                    // this is a second look, not fresh data out of habit.
                    let review_allowed = marked_review_owed && call.name == "review_marked_charts";
                    if !drawing_allowed && !review_allowed {
                        results.push(ToolResult {
                            tool_use_id: call.id.clone(),
                            tool_name: Some(call.name.clone()),
                            content: json!({
                                "accepted": false,
                                "error": format!(
                                    "`{}` is not available now: the analysis phase is over.",
                                    call.name
                                ),
                                "instruction": if drawing_owed {
                                    "Draw the objects your analysis named with \
                                     create_drawing, then call submit_thesis."
                                } else {
                                    "Call submit_thesis with the thesis you have."
                                },
                            }),
                            is_error: true,
                        });
                        continue;
                    }
                }
                progress.report(Progress::Tool {
                    name: call.name.clone(),
                });
                let is_drawing_call = matches!(
                    call.name.as_str(),
                    "create_drawing" | "update_drawing" | "delete_drawing"
                );
                let mut result = self
                    .run_tool(call, &ctx, &mut range, &mut trace, &mut shown_doctrine)
                    .await;
                progress.report(Progress::ToolDone {
                    name: call.name.clone(),
                    ok: !result.is_error,
                });
                // The drawing duty is discharged by a drawing that actually
                // landed, not by an attempt that failed validation: a model
                // whose create_drawing errored still owes the chart its
                // objects, and marking the duty done on the attempt would
                // start the answer phase with drawing tools refused -- the
                // exact live failure where the model "drew" nothing, was
                // barred from retrying, and the run ended with no thesis.
                if is_drawing_call && !result.is_error {
                    drew_this_run = true;
                }
                if is_drawing_call && result.is_error {
                    tracing::warn!(
                        target: "ai_agent",
                        tool = %call.name,
                        args = %call.input,
                        error = %result.content,
                        "drawing call failed; the duty is still owed"
                    );
                }
                // Keep the run's findings for the auto-draw fallback and the
                // never-empty ending: only successful reads of the detector
                // family, and only their results -- the anchors in them are
                // the ones the fallback draws.
                if !result.is_error {
                    findings.note(&call.name, &result.content);
                }
                // A screen command (`docs/47`) is relayed the moment the tool
                // issued it: the progress channel is the live one, and a
                // command queued until the run ended would open the chart
                // after the answer about it.
                if !result.is_error {
                    // `review_marked_charts` asks for the whole ladder in one
                    // call, so the commands arrive as a list. `look_at_chart`
                    // still answers with a single `ui_command`, and both shapes
                    // are the same fact: "photograph this frame for me".
                    let mut commands: Vec<serde_json::Value> = result
                        .content
                        .get("ui_commands")
                        .and_then(serde_json::Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    if let Some(single) = result.content.get("ui_command") {
                        commands.push(single.clone());
                    }
                    // A marked capture is a frame of the second look, so it is
                    // announced the way the plain read announces its rung:
                    // before the photograph is taken, so the user watches pass
                    // two arrive instead of seeing six charts change at once at
                    // the end. Announced *here* rather than by the tool because
                    // this is the place that knows which instrument the run is
                    // about: the tool only ever had what the model typed, and a
                    // model that typed nothing put `symbol = ""` on the wire --
                    // a review card captioned `AI REVIEW ·  · 4h`, which the
                    // shell happened to hide but which is a lie either way.
                    let marked_capture = |command: &serde_json::Value| {
                        command.get("action").and_then(serde_json::Value::as_str)
                            == Some("capture_chart")
                            && command.get("marked").and_then(serde_json::Value::as_bool)
                                == Some(true)
                    };
                    let marked_total = commands
                        .iter()
                        .filter(|command| marked_capture(command))
                        .count();
                    let mut marked_seen = 0_usize;
                    for command in commands {
                        let action = command
                            .get("action")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        let symbol = command
                            .get("symbol")
                            .and_then(serde_json::Value::as_str)
                            .map(str::to_string);
                        let timeframe = command
                            .get("timeframe")
                            .and_then(serde_json::Value::as_str)
                            .map(str::to_string);
                        if action == "capture_chart" {
                            if let Some(id) = command
                                .get("capture_id")
                                .and_then(serde_json::Value::as_str)
                                .map(str::to_string)
                            {
                                let marked = marked_capture(&command);
                                pending_captures.push(CaptureRequest {
                                    id,
                                    timeframe: timeframe.clone().unwrap_or_default(),
                                    marked,
                                });
                                if marked {
                                    marked_seen += 1;
                                    progress.report(Progress::ReviewFrame {
                                        symbol: symbol
                                            .clone()
                                            .unwrap_or_else(|| request.symbol.clone()),
                                        timeframe: timeframe.clone().unwrap_or_default(),
                                        index: marked_seen,
                                        total: marked_total,
                                        marked: true,
                                    });
                                }
                            }
                        }
                        progress.report(Progress::UiCommand {
                            action,
                            symbol,
                            timeframe,
                            capture_id: command
                                .get("capture_id")
                                .and_then(serde_json::Value::as_str)
                                .map(str::to_string),
                            extra: Some(command.clone()),
                        });
                    }
                }
                // Web pattern images (`search_pattern_images`): the tool stages
                // the fetched bytes under `_images` so the handler stays pure
                // JSON; here they leave the text result (which must stay lean)
                // and reattach as image blocks -- the same door the chart
                // captures use, and the same budget discipline.
                if !result.is_error {
                    if let Some(staged) = result
                        .content
                        .get("_images")
                        .and_then(serde_json::Value::as_array)
                        .cloned()
                    {
                        if let Some(object) = result.content.as_object_mut() {
                            object.remove("_images");
                        }
                        for image in staged {
                            if pattern_images_used >= MAX_PATTERN_IMAGES_PER_RUN {
                                pending_images.push(ContentBlock::Text(
                                    "the pattern-image budget for this run is spent; design                                      from the methodology you have."
                                        .into(),
                                ));
                                break;
                            }
                            let media_type = image
                                .get("media_type")
                                .and_then(serde_json::Value::as_str)
                                .unwrap_or_default()
                                .to_string();
                            let data = image
                                .get("data_base64")
                                .and_then(serde_json::Value::as_str)
                                .unwrap_or_default()
                                .to_string();
                            if media_type.is_empty() || data.is_empty() {
                                continue;
                            }
                            let caption = image
                                .get("caption")
                                .and_then(serde_json::Value::as_str)
                                .unwrap_or("a pattern reference")
                                .to_string();
                            pattern_images_used += 1;
                            pending_images.push(ContentBlock::Text(format!(
                                "Pattern reference from the web ({caption}) -- study how the                                  concept is drawn: zones as labeled boxes, events as named                                  markers. Illustration, not data."
                            )));
                            pending_images.push(ContentBlock::Image { media_type, data });
                        }
                    }
                }
                results.push(result);
            }

            if let Some(call) = submitted {
                // Logged before parsing: if the thesis is rejected for bad
                // numbers, this is the only record of what was actually sent.
                tracing::debug!(target: "ai_agent", args = %call.input, "submit_thesis");
                // A malformed submission is a fixable one, same posture as an
                // ungrounded level: hand the parse error back while a turn
                // remains. Aborting the whole run over a missing field throws
                // away a minute of analysis the user already waited for -- and
                // with a model that fumbles schemas, this path is the
                // difference between a corrected answer and no answer.
                // A thesis requires a successful master conclusion, including
                // market-state discovery, advanced research, indicator, and specialist reports.
                // Other evidence tools cannot substitute for this step.
                if !has_successful_market_conclusion(&trace) {
                    if last {
                        return Err(AgentError::ToolFailed {
                            tool: "submit_thesis".into(),
                            reason: "a successful analyze_market_conclusion result is required before accepting a thesis".into(),
                        });
                    }
                    progress.report(Progress::Correcting {
                        reason: "the thesis has no successful consolidated top-down conclusion"
                            .into(),
                    });
                    messages.push(Message::tool_results(vec![ToolResult {
                        tool_use_id: call.id.clone(),
                        tool_name: Some(call.name.clone()),
                        content: json!({
                            "accepted": false,
                            "error": "a successful analyze_market_conclusion result is required before accepting a thesis",
                            "instruction": "Call analyze_market_conclusion for the requested symbol and timeframe ladder. Read research_lab.market_state_discovery alongside research_lab.frame_reports[].advanced and research_lab.cross_scale_advanced, the conclusion, per-frame MarketState metrics and provenance, Markov hierarchy and alignment, opportunity-policy decisions, indicator families, pattern/zone/liquidity/order-flow reports, scanner alignment, and conflicts. Use relevant state/session/auction/zone evidence and limitations in a dedicated 'market state discovery' thesis check; mark unavailable or insufficient methods unknown. Treat all research as exploratory context, not standalone directional signals or proof of edge. For a directional setup provide explicit entry, stop, and target price zones; for stand-aside, do not invent levels. Treat Kronos output only as an optional scenario, not direction; note unavailable inputs before submitting the thesis again.",
                        }),
                        is_error: true,
                    }]));
                    continue;
                }

                let mut thesis = match parse_thesis(&call.input) {
                    Ok(thesis) => thesis,
                    Err(err) => {
                        if !last {
                            tracing::warn!(target: "ai_agent", %err, "malformed submit_thesis, asking for a correction");
                            progress.report(Progress::Correcting {
                                reason: err.to_string(),
                            });
                            messages.push(Message::tool_results(vec![ToolResult {
                                tool_use_id: call.id.clone(),
                                tool_name: Some(call.name.clone()),
                                content: json!({
                                    "accepted": false,
                                    "error": err.to_string(),
                                    "instruction": "Call submit_thesis again with symbol, timeframe, direction, confidence_pct, invalidation, higher_timeframe_checks, order_flow_checks, and analysis_gaps. Include entry, stop, and target only for a directional thesis. Every analysis_gaps item must include skill, rule, affected_check_labels, missing_logic, why_unavailable, and concept_indicator_request.",
                                }),
                                is_error: true,
                            }]));
                            continue;
                        }
                        return Err(err);
                    }
                };
                if thesis.analysis_gaps.is_empty() && !has_staged_market_research_checks(&thesis) {
                    if last {
                        return Err(AgentError::ToolFailed {
                            tool: "submit_thesis".into(),
                            reason: "a thesis must include grounded environment, location, confirmation, and market-state-discovery checks".into(),
                        });
                    }
                    progress.report(Progress::Correcting {
                        reason: "the thesis omitted one or more staged market-research checks"
                            .into(),
                    });
                    messages.push(Message::tool_results(vec![ToolResult {
                        tool_use_id: call.id.clone(),
                        tool_name: Some(call.name.clone()),
                        content: json!({
                            "accepted": false,
                            "error": "the thesis omitted a grounded staged market-research check",
                            "instruction": "Include grounded checks sourced from 'analyze_market_conclusion': (1) a higher_timeframe_checks item labeled 'environment' describing the coarse-to-fine market state, regime, and conflicts; (2) a higher_timeframe_checks item labeled 'location' naming applicable observed zones or saying why none is actionable; (3) an order_flow_checks item labeled 'confirmation' describing effort-versus-price response and whether it supports, rejects, or cannot confirm the idea; and (4) a dedicated higher_timeframe_checks item labeled 'market state discovery' summarizing relevant state/session/auction/zone evidence. Use status 'unknown' with a reason when evidence is unavailable, including absent trade ticks; do not treat unknown as confirmation. State labels are fixed-rule candle-based hypotheses, not intent claims, manipulation proof, calibrated probabilities, or standalone signals. If location has not been reached, use a pending setup; if evidence rejects the idea, stand aside. For directional setups retain explicit grounded entry, stop, and target zones.",
                        }),
                        is_error: true,
                    }]));
                    continue;
                }
                thesis.skill_used = skill_used.clone();
                thesis.provenance = trace.clone();

                // Drawing duty (docs/46): a loaded chart-analysis skill whose
                // rules say DRAW, on a host that allows writes, makes the
                // chart objects part of the deliverable -- a thesis that only
                // *describes* the order block the skill says to *draw* is
                // half the answer. Same posture as the grounding correction
                // below: rejected with the reason while a turn remains,
                // accepted on the last turn rather than failing the question
                // over a missing drawing.
                if thesis.analysis_gaps.is_empty()
                    && can_draw
                    && skill_requires_drawing
                    && !drew_this_run
                    && !last
                {
                    tracing::warn!(
                        target: "ai_agent",
                        skill = %skills.iter().map(|s| s.name.as_str()).collect::<Vec<_>>().join(" + "),
                        "thesis submitted without drawing; asking for the chart objects"
                    );
                    progress.report(Progress::Correcting {
                        reason: "the loaded skill requires its patterns drawn on the chart".into(),
                    });
                    messages.push(Message::tool_results(vec![ToolResult {
                        tool_use_id: call.id.clone(),
                        tool_name: Some(call.name.clone()),
                        content: json!({
                            "accepted": false,
                            "error": "the loaded skill's rules say DRAW, and no drawing \
                                      tool has run yet -- the patterns must exist on the \
                                      user's chart, not only in the thesis text",
                            "instruction": "Draw what the analysis found with create_drawing \
                                            (rect for zones, hline for levels, trendline for \
                                            structure shifts, position_long/position_short \
                                            for the trade), anchored to numbers the tools \
                                            returned. Then call submit_thesis again.",
                        }),
                        is_error: true,
                    }]));
                    continue;
                }

                // The marked duty, acted on once. Refusing a thesis on the
                // last turn would end the run with no answer at all, which
                // is worse for the user than an answer that records it never
                // re-checked -- so the record is written either way and only
                // the refusal is gated on `!last`.
                //
                // The counter is re-read here instead of trusting
                // `marked_review_owed`, because that bool was computed at the
                // top of this turn and a marked frame delivered by an *earlier*
                // turn has discharged the duty in the meantime. It does not
                // discharge for a review called in the same response as the
                // submit: the capture rendezvous that turns those requests into
                // frames runs below, after this block has already returned the
                // answer, so a run that asked and submitted at once has been
                // shown nothing -- and the skipped row is the honest record of
                // that, not a claim about a pass it never saw.
                if thesis.analysis_gaps.is_empty()
                    && marked_review_owed
                    && marked_frames_seen == 0
                    && !marked_refusal_used
                {
                    marked_refusal_used = true;
                    trace.push(ToolTrace {
                        tool: "review_marked_charts".into(),
                        args: serde_json::json!({}),
                        result: serde_json::json!({
                            "skipped": true,
                            "reason": "the thesis was submitted before any marked \
                                       frame landed",
                        }),
                    });
                    // `thesis.provenance` was cloned from `trace` at the top
                    // of this block, so the row only reaches the answer when
                    // it is re-cloned here: the card has to be able to say
                    // the run never re-checked, not just the server log.
                    thesis.provenance = trace.clone();
                    if !last {
                        tracing::warn!(
                            target: "ai_agent",
                            "thesis submitted before the marked pass; asking for the second look"
                        );
                        progress.report(Progress::Correcting {
                            reason: "You have not looked at the marked charts. Call \
                                     `review_marked_charts` and confirm the trend, entry, \
                                     target and stop against the frames that carry your \
                                     own drawings, then submit again."
                                .into(),
                        });
                        messages.push(Message::tool_results(vec![ToolResult {
                            tool_use_id: call.id.clone(),
                            tool_name: Some(call.name.clone()),
                            content: serde_json::json!({
                                "accepted": false,
                                "error": "no marked frame has been seen this run -- the \
                                          zones are on the chart but the plan was written \
                                          from the plain pictures",
                                "instruction": "Call review_marked_charts, read the six \
                                                frames it returns, and submit a thesis the \
                                                marked charts actually support.",
                            }),
                            is_error: true,
                        }]));
                        continue;
                    }
                }

                // A rejected thesis is a fixable one when the model still has
                // a turn to fix it in: hand the exact reason back and let it
                // correct the levels. Failing outright would throw away a
                // question the user already waited a minute for, over a stop
                // that is one number wrong.
                if !thesis.analysis_gaps.is_empty() {
                    thesis.withhold_for_analysis_gaps();
                }
                if let Err(err @ AgentError::Ungrounded(_)) = thesis.finalize(&range) {
                    if !last {
                        tracing::warn!(target: "ai_agent", %err, "thesis rejected, asking for a correction");
                        progress.report(Progress::Correcting {
                            reason: err.to_string(),
                        });
                        messages.push(Message::tool_results(vec![ToolResult {
                            tool_use_id: call.id.clone(),
                            tool_name: Some(call.name.clone()),
                            content: json!({
                                "accepted": false,
                                "error": err.to_string(),
                                "instruction": "Fix the levels and call submit_thesis again. \
                                                Every level must be one the tools reported.",
                            }),
                            is_error: true,
                        }]));
                        continue;
                    }
                    // ...and on the last turn there is no turn to fix it in, so
                    // the choice is between a validator string and an answer
                    // that says it has no plan. Every other ending this loop
                    // has is the second kind. The read is delivered, the levels
                    // `finalize` refused are named in it, and the card is left
                    // with no plan rather than an unverified one.
                    tracing::warn!(target: "ai_agent", %err, "thesis ungroundable on the last turn; delivering the read without the plan");
                    trace.push(ToolTrace {
                        tool: SUBMIT_THESIS.into(),
                        args: call.input.clone(),
                        result: json!({
                            "accepted": false,
                            "error": err.to_string(),
                            "downgraded": "stand-aside",
                        }),
                    });
                    thesis.provenance = trace.clone();
                    thesis.stand_aside(&err.to_string());
                }

                if thesis.narrative.trim().is_empty() {
                    thesis.narrative = thesis.fallback_narrative();
                }
                // Say plainly which of the platform's engines actually
                // contributed to this thesis, and record it in the trace so
                // the shell's step log shows the work rather than only the
                // final prose.
                let evidence_tools: Vec<String> = {
                    let mut seen = Vec::new();
                    for entry in &trace {
                        if crate::tools::is_core_evidence_tool(&entry.tool)
                            && !seen.contains(&entry.tool)
                        {
                            seen.push(entry.tool.clone());
                        }
                    }
                    seen
                };
                if !evidence_tools.is_empty() {
                    thesis.narrative.push_str(&format!(
                        "\nEvidence engines used: {}.\n",
                        evidence_tools.join(", ")
                    ));
                    trace.push(ToolTrace {
                        tool: "evidence_summary".into(),
                        args: json!({"tools": evidence_tools}),
                        result: json!({"used": true, "count": evidence_tools.len()}),
                    });
                }

                // Draw the accepted setup on the chart from the finalized
                // numbers. Best-effort, like memory: a failed write must not
                // undo the answer, and nothing is drawn for a stand-aside.
                auto_draw_thesis_setup(
                    &thesis,
                    request.drawings.as_ref().map(|drawings| drawings.source()),
                    request
                        .drawings
                        .as_ref()
                        .and_then(DrawingsContext::writer)
                        .map(|writer| writer.as_ref()),
                    request
                        .drawings
                        .as_ref()
                        .map_or("", DrawingsContext::user_id),
                    &mut trace,
                )
                .await;
                thesis.provenance = trace.clone();

                // Auto-store, after the thesis is final: the levels it just
                // stood behind are the facts most worth carrying into the
                // next conversation. Best-effort and logged — a failed write
                // must not undo a delivered answer, but a silent one could
                // never be diagnosed.
                if let Some(memory) = &request.memory {
                    if let Some(writer) = memory.writer.as_ref() {
                        for fact in crate::agent_memory::facts_from_thesis(&thesis) {
                            if let Err(err) = writer.remember(memory.user_id(), &fact).await {
                                tracing::warn!(
                                    target: "ai_agent",
                                    %err,
                                    key = %fact.key,
                                    "auto-store of a thesis fact failed"
                                );
                            }
                        }
                    }
                }

                return Ok(AgentAnswer {
                    thesis,
                    skill: skill_used.clone(),
                    ladder: view,
                    trace,
                    turns,
                    usage,
                });
            }

            // The capture rendezvous (`look_at_chart`): the commands have
            // been on the screen's progress channel since dispatch, so the
            // uploads are usually already waiting. Each request gets a short
            // poll; an unanswered one becomes an honest note, never a hang.
            let mut visual_blocks: Vec<ContentBlock> = std::mem::take(&mut pending_images);
            if !pending_captures.is_empty() {
                // `ctx.captures` is already the source -- `Option<&'a dyn
                // ChartCaptureSource>` (tools.rs:361), not a context object, and
                // it is `Copy`, so `if let` binds it without an `expect`.
                if let Some(source) = ctx.captures {
                    // The mentor budget is the same guard with more room: the
                    // product owner asked for six frames twice, and an ordinary
                    // run keeps the three it has always had.
                    let budget = if request.teaching {
                        MENTOR_CAPTURES_PER_RUN
                    } else {
                        MAX_CAPTURES_PER_RUN
                    };
                    let mut asks: Vec<CaptureRequest> = Vec::new();
                    for pending in pending_captures.drain(..) {
                        if captures_used >= budget {
                            visual_blocks.push(ContentBlock::Text(
                                "the capture budget for this run is spent; answer from the \
                                 data you have."
                                    .into(),
                            ));
                            continue;
                        }
                        captures_used += 1;
                        asks.push(pending);
                    }
                    for (capture, shot) in
                        poll_captures(source, &mut asks, 24, std::time::Duration::from_millis(250))
                            .await
                    {
                        let frame = capture.timeframe.to_ascii_uppercase();
                        match shot {
                            Some(found) => {
                                if capture.marked {
                                    marked_frames_seen += 1;
                                }
                                // The pass is named first because the model is
                                // comparing two looks at the same timeframe and
                                // has to know which one this is.
                                let caption = if capture.marked {
                                    format!("PASS 2 · {frame} · marked")
                                } else {
                                    found
                                        .label
                                        .clone()
                                        .unwrap_or_else(|| format!("{frame} chart capture"))
                                };
                                visual_blocks.push(ContentBlock::Text(format!(
                                    "The chart capture you requested ({caption}) is attached \
                                     below -- read it like the screenshots that ride a \
                                     question: illustration, not data."
                                )));
                                visual_blocks.push(ContentBlock::Image {
                                    media_type: found.media_type.clone(),
                                    data: found.data.clone(),
                                });
                            }
                            None => visual_blocks.push(ContentBlock::Text(format!(
                                "no image for {frame} -- the screen did not answer that \
                                 capture in time; say so rather than describing a chart you \
                                 did not see."
                            ))),
                        }
                    }
                } else {
                    // The tool already told the model there is no screen; drop
                    // the requests so a later turn does not wait on them.
                    pending_captures.clear();
                }
            }
            if results.is_empty() && visual_blocks.is_empty() {
                continue;
            }
            let mut results_message = Message::tool_results(results);
            for block in &mut results_message.content {
                if let ContentBlock::ToolResult {
                    tool_name: Some(tool),
                    content,
                    ..
                } = block
                {
                    *content = crate::context_budget::for_model(tool, content);
                }
            }
            results_message.content.extend(visual_blocks);
            messages.push(results_message);
        }

        // Never empty-handed. A model that spent every turn reading and never
        // submitted -- the live failure this replaced -- left the user with an
        // error after a minute of waiting. The run's own findings are grounded
        // numbers, so the answer is a stand-aside thesis that says what the
        // tools established and why no trade is being recommended, rather than
        // a failure banner that says nothing.
        tracing::warn!(
            target: "ai_agent",
            turns,
            findings = findings.has_any(),
            "the model never submitted; synthesizing a stand-aside thesis from the run's findings"
        );
        let timeframe = view
            .frames
            .last()
            .map(|f| f.timeframe.to_string())
            .unwrap_or_else(|| "1h".into());
        let mut thesis =
            synthesize_stand_aside(&request.symbol, &timeframe, &findings, trace.clone());
        thesis.skill_used = skill_used.clone();
        Ok(AgentAnswer {
            thesis,
            skill: skill_used.clone(),
            ladder: view,
            trace,
            turns,
            usage,
        })
    }

    /// Turn a plain-language description into a validated strategy document.
    ///
    /// The document is drafted by the model, validated by `strategy-dsl`, and
    /// on failure the specific field-level error is handed back for another
    /// attempt. Nothing is returned that has not passed validation.
    ///
    /// # Errors
    /// [`AgentError::InvalidStrategyDocument`] when the retry budget runs out —
    /// carrying the last validation error, which is specific enough to show the
    /// user.
    pub async fn generate_strategy(
        &self,
        request: &StrategyRequest,
    ) -> Result<GeneratedStrategy, AgentError> {
        let skill = match &request.skill_id {
            Some(id) => Some(
                self.skills
                    .by_id(id)
                    .ok_or_else(|| AgentError::NoMatchingSkill(id.clone()))?
                    .clone(),
            ),
            None => None,
        };

        let tools = vec![draft_strategy_spec()];
        let mut system = strategy_system_prompt(
            &request.market,
            &request.entry_timeframe,
            skill.as_ref(),
            request.base_document.is_some(),
            &tools,
        );
        if !request.concept_states.is_empty() {
            let states = serde_json::to_string_pretty(&request.concept_states)
                .unwrap_or_else(|_| "[]".into());
            system.push_str("\n## Trader-edited registry concept states from the active chart\n");
            system.push_str("These are real, version-pinned registry detectors. Include the supplied declarations in `registry_concepts` and refer to them in conditions using `concepts.<name>.<part>`. Preserve their aliases, descriptions, detector versions and parameters unless the user's request explicitly changes a state. When asked to change terminology or detector parameters, update the matching declaration and keep its canonical `concept_id`; never invent detector ids or parameters. Registry concepts can be combined across families and with inline concepts and indicator readings.\n```json\n");
            system.push_str(&states);
            system.push_str("\n```\n\n");
        }

        let description = match &request.base_document {
            // Edit mode: the current source rides the first user message, so the
            // model revises what the user sees rather than imagining it. Same
            // message as the description, same turn budget -- only the payload
            // changed.
            Some(base) => format!(
                "## Current document source\n```yaml\n{base}\n```\n\n## Requested change\n{}",
                request.description
            ),
            None => request.description.clone(),
        };
        let mut messages = if request.images.is_empty() {
            vec![Message::user(&description)]
        } else {
            // Image first, text second -- the same ordering rule `ask` keeps:
            // a model reading "the chart in the image" before the image has to
            // hold a reference across turns, and the image-before-text form is
            // what the provider layer already validates against.
            let mut content: Vec<ContentBlock> = Vec::with_capacity(request.images.len() + 1);
            for shot in &request.images {
                content.push(ContentBlock::Image {
                    media_type: shot.media_type.clone(),
                    data: shot.data.clone(),
                });
            }
            content.push(ContentBlock::Text(description));
            vec![Message {
                role: crate::llm_client::Role::User,
                content,
            }]
        };
        let mut repaired_errors = Vec::new();
        let max_attempts = request.max_attempts.unwrap_or(self.config.max_attempts);

        for attempt in 1..=max_attempts {
            let response = self
                .llm
                .complete(LlmRequest {
                    system: Some(system.clone()),
                    messages: messages.clone(),
                    tools: tools.clone(),
                    tool_choice: Some(ToolChoice::Tool(DRAFT_STRATEGY.into())),
                    max_tokens: self.config.max_tokens,
                    temperature: self.config.temperature,
                })
                .await?;

            let calls = response.message.tool_calls();
            let Some(call) = calls.iter().find(|c| c.name == DRAFT_STRATEGY) else {
                messages.push(response.message.clone());
                messages.push(Message::user(
                    "Respond by calling draft_strategy with the strategy YAML.",
                ));
                continue;
            };

            // A wrong-typed `yaml` (the model sometimes hands back an object
            // or a number) is **retried, not fatal**: it is exactly the kind
            // of first-pass mistake the attempt loop exists to correct, and
            // aborting here would burn all of `max_attempts`' promise on a
            // one-line complaint the next turn could fix. The error text goes
            // back the same way a validator rejection does, so the model sees
            // one consistent correction channel.
            let Some(yaml) = call.input["yaml"].as_str().map(str::to_string) else {
                repaired_errors.push("`yaml` must be a string".into());
                messages.push(response.message.clone());
                messages.push(Message::tool_results(vec![ToolResult {
                    tool_use_id: call.id.clone(),
                    tool_name: Some(call.name.clone()),
                    content: json!({
                        "valid": false,
                        "error": "`yaml` must be a string -- send the strategy document itself, not an object.",
                        "instruction": "Send the whole document as the string value of `yaml` and call draft_strategy again.",
                    }),
                    is_error: true,
                }]));
                continue;
            };

            // The validator checks the document; it cannot check that the
            // document is the one that was asked for. A live draft came back
            // with `entry: 15m` against a request for 5m -- valid, and
            // useless, because nothing downstream would run it on the ladder
            // the user has data for.
            let rejection = match strategy_dsl::parse_and_validate(&yaml) {
                Ok(validated) => {
                    // `kind: indicator` is refused HERE, not by the validator:
                    // the DSL still parses the indicator documents it already
                    // stores (replays, promotion), but generation no longer
                    // creates them -- an indicator is a pine-lite script from
                    // the indicator workspace, not a concept document. The
                    // steering message rides the same correction channel as a
                    // validation error, so the next attempt drafts a strategy
                    // or the user reads where indicators live now.
                    if validated.document().kind == strategy_dsl::DocumentKind::Indicator {
                        Some(
                            "kind: indicator is not generated as a document any more: indicators \
                             are pine-lite scripts created in the indicator workspace. If the \
                             request describes entries, exits and risk, draft kind: strategy \
                             (it may still declare concepts); if it only draws on the chart, \
                             the indicator workspace is the tool for it."
                                .to_string(),
                        )
                    } else {
                        let entry_tf = validated.document().timeframes.get("entry");
                        let asked = request.entry_timeframe.trim();
                        match entry_tf {
                            Some(tf) if tf.to_string() == asked => {
                                return Ok(GeneratedStrategy {
                                    validated,
                                    yaml,
                                    attempts: attempt,
                                    repaired_errors,
                                });
                            }
                            other => Some(format!(
                                "timeframes.entry must be `{asked}` -- it was `{}`",
                                other.map_or_else(|| "missing".into(), |tf| tf.to_string())
                            )),
                        }
                    }
                }
                Err(err) => Some(err.to_string()),
            };

            if let Some(error) = rejection {
                // The validator already reports every issue with its field
                // path; handing that back verbatim is what makes the retry
                // a correction instead of a re-roll.
                repaired_errors.push(error.clone());
                messages.push(response.message.clone());
                messages.push(Message::tool_results(vec![ToolResult {
                    tool_use_id: call.id.clone(),
                    tool_name: Some(call.name.clone()),
                    content: json!({
                        "valid": false,
                        "error": error,
                        "instruction": "Fix every issue listed and call draft_strategy again.",
                    }),
                    is_error: true,
                }]));
            }
        }

        Err(AgentError::InvalidStrategyDocument(
            strategy_dsl::DslError::Validation {
                issues: vec![strategy_dsl::ValidationIssue::new(
                    "document",
                    repaired_errors
                        .last()
                        .cloned()
                        .unwrap_or_else(|| "no draft was produced".into()),
                )],
            },
        ))
    }

    /// Review a generated document against a screenshot of the chart it is
    /// attached to.
    ///
    /// This closes the loop the generator leaves open: the model wrote the
    /// document, the user attached it, and now the model looks at what it
    /// actually produced -- rendered zones, lines and markers over real
    /// candles -- and reports bugs, missing pieces and divergences from what
    /// the user asked for. No tools, one completion: the review is a READING
    /// of evidence, not another generation.
    ///
    /// # Errors
    /// [`AgentError::Provider`] family errors from the LLM call.
    pub async fn review_document(&self, request: &ReviewRequest) -> Result<String, AgentError> {
        let mut system = String::from(
            "You are reviewing an indicator document YOU generated earlier, on \
             behalf of the user who asked for it. A screenshot of the chart it is \
             attached to is attached. Compare what the document DECLARES against \
             what the chart SHOWS and answer in plain prose, at most three short \
             sections:\n\
             1. What renders correctly and matches the request.\n\
             2. What is wrong or missing: detections that should be visible but \
             are not, shapes that draw as the wrong kind of object (a band where \
             the user asked for a line), markers on the wrong side, nothing at all \
             when the chart clearly has the pattern, and presentation gaps -- \
             unlabeled zones, bare lines with no title, events with no label. The \
             chart should read like a published TradingView script: every zone, \
             level, and signal named on the canvas.\n\
             3. The smallest concrete change to the document's YAML -- a concept \
             window, selector, requirement, min_band_ratio, or shape -- that would \
             fix the most important problem. Quote the YAML field you would change.\n\
             Be honest about an empty chart: if the indicator drew nothing, say so \
             and say the likely reason (window too strict, no matches in view, \
             concept referencing the wrong side). Never invent detections you \
             cannot see.\n\n",
        );
        if let Some(original) = &request.original_request {
            system.push_str(&format!("The user originally asked for: {original}\n\n"));
        }

        let mut content: Vec<ContentBlock> = Vec::with_capacity(request.images.len() + 2);
        for shot in &request.images {
            content.push(ContentBlock::Image {
                media_type: shot.media_type.clone(),
                data: shot.data.clone(),
            });
        }
        content.push(ContentBlock::Text(format!(
            "## Document source (the thing attached to the chart)\n```yaml\n{}\n```",
            request.document_source
        )));
        if !request.preview_note.is_empty() {
            content.push(ContentBlock::Text(format!(
                "## Generator's own note about the preview replay\n{}",
                request.preview_note
            )));
        }
        content.push(ContentBlock::Text(
            "Review the rendered result on the screenshot against this source now.".into(),
        ));

        let response = self
            .llm
            .complete(LlmRequest {
                system: Some(system),
                messages: vec![Message {
                    role: crate::llm_client::Role::User,
                    content,
                }],
                tools: Vec::new(),
                tool_choice: None,
                max_tokens: self.config.max_tokens,
                temperature: 0.0,
            })
            .await?;
        Ok(response.text())
    }

    /// Pick the skills for a request: pinned by id -- one or several
    /// (docs/47), else one by relevance — and in both cases only when the
    /// data contract holds on this venue (docs/40).
    ///
    /// The filter runs after scoring and before selection: retrieval ranks,
    /// then the first *eligible* candidate wins. A refusal is never silent —
    /// a pinned skill that cannot run is an error naming the gap, and a
    /// retrieval where every candidate was refused is an error listing each
    /// refusal. Reporting "no skill matched" there would misreport a data
    /// refusal as an absence of methodology.
    ///
    /// Returns each skill with its data gaps (preferred/degraded misses), for
    /// the prompt to surface. An empty vec is "no skill governs this answer".
    fn select_skills(&self, request: &AskRequest) -> Result<Vec<(Skill, Vec<String>)>, AgentError> {
        let check = |skill: &Skill| -> Result<Vec<String>, Vec<String>> {
            match &request.capabilities {
                Some(view) => match view.check_skill(skill, &request.symbol) {
                    crate::capability_view::SkillVerdict::Eligible { gaps } => Ok(gaps),
                    crate::capability_view::SkillVerdict::Refused { reasons } => Err(reasons),
                },
                // No registry attached means no claims are made — the same
                // posture as the tool layer, not a silent pass.
                None => Ok(Vec::new()),
            }
        };

        // The pin set: `skill_ids` plus a `skill_id` that did not also arrive
        // in it -- one pin is one pin, whichever field carried it.
        let mut pins: Vec<String> = request.skill_ids.clone();
        if let Some(id) = &request.skill_id {
            if !pins.contains(id) {
                pins.push(id.clone());
            }
        }
        if !pins.is_empty() {
            let mut out = Vec::with_capacity(pins.len());
            for id in pins {
                let skill = self
                    .skills
                    .by_id(&id)
                    .ok_or_else(|| AgentError::NoMatchingSkill(id.clone()))?;
                // Pinning chooses the methodology; it does not license claims
                // the venue cannot support.
                match check(skill) {
                    Ok(gaps) => out.push((skill.clone(), gaps)),
                    Err(reasons) => {
                        return Err(AgentError::NoMatchingSkill(format!(
                            "{id} is pinned but its data contract refuses on this venue: {}",
                            reasons.join("; ")
                        )))
                    }
                }
            }
            return Ok(out);
        }

        let query = SkillQuery::for_market(&request.symbol)
            .with_terms(request.question.split_whitespace().map(str::to_string));
        let mut refusals = Vec::new();
        for candidate in self.skills.retrieve(&query) {
            // Tool doctrine is not thesis methodology: a tool skill answers
            // "how do I call this family well", not "what is the trade" — it
            // reaches the prompt through `run_tool`, not through selection.
            if candidate.kind != crate::skills::SkillKind::Trading {
                continue;
            }
            match check(candidate) {
                Ok(gaps) => return Ok(vec![(candidate.clone(), gaps)]),
                Err(reasons) => {
                    refusals.push(format!("{}: {}", candidate.name, reasons.join("; ")))
                }
            }
        }
        if !refusals.is_empty() {
            return Err(AgentError::NoMatchingSkill(format!(
                "every matching skill is refused by its data contract on this venue: {}",
                refusals.join(" | ")
            )));
        }
        Ok(Vec::new())
    }

    /// Run one non-terminal tool call, recording it for provenance, folding
    /// any prices it reported into the grounding range, and — the first time
    /// a tool family is exercised — injecting that family's tool-skill rules
    /// with the result (docs/40). Doctrine arrives exactly when it applies: a
    /// turn that never touches the family never pays for its skill, and the
    /// shown-set keeps a busy family from repeating itself.
    async fn run_tool(
        &self,
        call: &ToolCall,
        ctx: &ToolContext<'_>,
        range: &mut PriceRange,
        trace: &mut Vec<ToolTrace>,
        shown_doctrine: &mut std::collections::HashSet<String>,
    ) -> ToolResult {
        match self.registry.execute(call, ctx).await {
            Ok(result) => {
                let mut result = result;
                for doctrine in self.skills.tool_doctrine(&call.name) {
                    if shown_doctrine.insert(doctrine.id()) {
                        if let Some(object) = result.as_object_mut() {
                            object.insert(
                                "doctrine".to_string(),
                                json!({
                                    "skill": doctrine.name,
                                    "id": doctrine.id(),
                                    "rules": doctrine.rules,
                                }),
                            );
                        }
                        // One family per call: two overlapping doctrines would
                        // double the text for one tool result.
                        break;
                    }
                }
                range.observe_result(&result);
                let mut trace_result = result.clone();
                if let Some(object) = trace_result.as_object_mut() {
                    if let Some(staged) = object.remove("_images") {
                        // Provenance keeps the fact of the images, not their
                        // bytes: base64 in the trace would ride every
                        // answer's HTTP body for nothing a reader can use.
                        let slim = staged
                            .as_array()
                            .map(|images| {
                                images
                                    .iter()
                                    .map(|image| {
                                        json!({
                                            "caption": image.get("caption"),
                                            "media_type": image.get("media_type"),
                                        })
                                    })
                                    .collect::<Vec<_>>()
                            })
                            .unwrap_or_default();
                        object.insert("_images".to_string(), json!(slim));
                    }
                }
                trace.push(ToolTrace {
                    tool: call.name.clone(),
                    args: call.input.clone(),
                    result: trace_result,
                });
                ToolResult {
                    tool_use_id: call.id.clone(),
                    tool_name: Some(call.name.clone()),
                    content: result,
                    is_error: false,
                }
            }
            Err(err) => {
                // Deliberately not pushed into `trace`: a failed call produced
                // no numbers, and provenance must not look like it did.
                tracing::debug!(target: "ai_agent", tool = %call.name, error = %err, "tool error returned to model");
                ToolResult {
                    tool_use_id: call.id.clone(),
                    tool_name: Some(call.name.clone()),
                    content: json!({"error": err.to_string()}),
                    is_error: true,
                }
            }
        }
    }
}

/// Allow `usage + usage`.
impl std::ops::Add for Usage {
    type Output = Usage;
    fn add(self, other: Usage) -> Usage {
        Usage {
            input_tokens: add_tokens(self.input_tokens, other.input_tokens),
            output_tokens: add_tokens(self.output_tokens, other.output_tokens),
        }
    }
}

fn add_tokens(a: Option<i32>, b: Option<i32>) -> Option<i32> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x + y),
        (Some(x), None) => Some(x),
        (None, Some(y)) => Some(y),
        (None, None) => None,
    }
}

/// The system prompt for a thesis question.
///
/// The rules are stated as constraints rather than encouragement because this
/// is the only place the boundary in `docs/09` is enforced at runtime.
fn ask_system_prompt(
    symbol: &str,
    skills: &[&Skill],
    skill_gaps: &[String],
    tools: &[crate::llm_client::ToolSpec],
    ladder: &LadderView,
    chart: Option<&crate::chart_context::ChartContext>,
    memories: Option<&[crate::agent_memory::MemoryRow]>,
    can_draw: bool,
    can_look: bool,
    teaching: bool,
) -> String {
    let mut out = String::new();
    out.push_str("You are the market analyst for an order-flow trading terminal.\n\n");

    out.push_str("## Hard rules\n");
    out.push_str(
        "1. You never calculate a number yourself. Every number in your answer \
         must come from a tool result or from the timeframe summary below. \
         If you need a value that no tool returned, call a tool for it.\n",
    );
    out.push_str(
        "2. You never infer a level from the shape of a chart. You read it from \
         the data the tools returned.\n",
    );
    out.push_str(
        "        2a. Map every selected skill rule to the tools and attached indicator \
        readings that can evaluate it; use that evidence and cite its actual \
        source in the check. Never invent or approximate a missing formula, \
        detector, threshold or input. If a required calculation is \
         unavailable, preserve its affected check as unknown and submit an \
         `analysis_gaps` item that names the skill and exact rule, states what \
         check label(s) depend on it, what logic is missing and why available \
         evidence cannot evaluate it, and gives a concrete custom-indicator \
         request. Set direction to none and \
         omit trade levels; do not draw or store a trade plan. The user can \
         build the indicator, attach it, and rerun the skill.\n",
    );
    out.push_str(
        "3. You answer by calling `submit_thesis`. Its fields are the product. \
         The narrative explains them; it does not replace them.\n",
    );
    out.push_str(
        "6. When the request is to BUILD and TEST a strategy from the concept \
         registry (the platform's detector families), the workflow is ordered \
         and mandatory: `list_concepts` to get ids that exist, `concept_signals` \
         to see what is firing, `compose_concept_strategy` to validate the \
         document, `backtest_composition` for the numbers. Never answer a \
         build-and-test request from `analyze_timeframe` or a generic thesis \
         -- that is the analysis path, not the build path.\n",
    );
    out.push_str(
        "4. A condition you could not evaluate is `status: unknown`, never \
         `fail`. `fail` means you checked and it did not hold. If a tool \
         reports `available: false`, or the data simply is not there, the \
         honest answer is unknown -- and unknown is a legitimate answer, not a \
         weak one.\n",
    );
    out.push_str("5. Every check cites the tool that produced it in its `source` field.\n\n");
    out.push_str(
        "6. Every trade thesis requires a successful `analyze_market_conclusion` \
         result. It includes the statistical, structural and Markov hierarchies; \
         per-frame MarketState metrics with data provenance; per-timeframe \
         research-lab findings, including BOCPD run length, local-level particle \
         uncertainty, Haar/multifractal structure, fixed-kernel jump clustering, \
         empirical tail estimates, and one-step conformal intervals when \
         calibration samples exist; scanner and specialized setup comparisons; a \
         separate opportunity-policy decision; timeframe-local jumps; optional \
         calibration; and top-down reports for indicator families, confirmed \
         patterns, zones, liquidity reclaims, and trade-backed order flow. \
         Preserve each lane separately and report conflicts; zones and research \
         hypotheses are context, not votes. Missing trade ticks make order flow \
         unavailable rather than inferred. Kronos forecasts are optional \
         scenarios, never directional evidence. Volatility is risk context, \
         jump activity is not a directional vote, calibration qualifies \
         historical reliability only, cross-scale circular-shift diagnostics \
         are exploratory rather than causal, conformal coverage is not \
         guaranteed under regime change, and evidence strength is not a \
         probability. Read `research_lab.frame_reports[].advanced` and \
         `research_lab.cross_scale_advanced` as well as \
         `research_lab.market_state_discovery`. Every thesis must include a \
         dedicated `higher_timeframe_checks` item labeled `market state \
         discovery`, sourced from `analyze_market_conclusion`, summarizing \
         applicable state, higher-timeframe relationship, session/auction \
         observations, price zones, and limitations; mark insufficient or \
         unavailable data unknown. State labels and transition shares are \
         fixed-rule candle-based hypotheses, not institutional-intent claims, \
         calibrated probabilities, or standalone trade signals. These \
         exploratory metrics are not standalone \
         directional signals or evidence of trading edge. For every directional \
         thesis, provide explicit entry, stop and target price zones grounded \
         in the observed setup; pending setups must say price is waiting to \
         reach the entry zone. A stand-aside thesis must not invent zones. If \
         required master report objects are missing, do not \
         submit a trade thesis; explicitly unavailable sub-evidence is a data \
         limitation, not a neutral signal.\n\n",
    );
    out.push_str(
        "## Staged market-opportunity research\n\
         For each chart thesis, work in this order and keep the evidence lanes \
         distinct:\n\
         1. Environment: read the coarse-to-fine structure, market-state \
         discovery, Markov hierarchy, volatility/regime context, and conflicts. \
         Describe what conditions the market is in; do not convert a state \
         label or research score into direction by itself.\n\
         2. Location: identify whether price is at an observed, relevant area \
         using the report's price zones, session/range context, profile levels, \
         confirmed structure, and specialist liquidity/pattern reports. Cite \
         the source and explain why the area matters. Never invent a level or \
         assume a generic premium/discount zone applies.\n\
         3. Confirmation: inspect available order-flow and price-response \
         evidence at that location. Compare aggressive effort with actual \
         price progress; distinguish acceptance from rejection or failed \
         continuation. Use chart-specific tools such as footprint, delta, \
         CVD, or structure analysis when the master report lacks a material \
         detail. Real trade/footprint evidence takes precedence for order-flow \
         claims. If ticks or a method are unavailable, mark \
         confirmation unknown rather than substituting candle-volume proxies.\n\
         4. Execution: only then decide directional, pending, or stand-aside. \
         A directional setup needs observed entry, invalidation/stop, and \
         target zones. If price has not reached location, mark it pending; if \
         location or confirmation contradicts the idea, prefer stand-aside. \
         Do not force a trade to fill a thesis.\n\
         Include grounded checks sourced from `analyze_market_conclusion`: \
         `environment` and `location` in `higher_timeframe_checks`, \
         `confirmation` in `order_flow_checks`, plus the dedicated \
         `market state discovery` check. `unknown` is valid and is never \
         confirmation. Automatic theses remain deterministic: use computed \
         reports as \
         context without letting heuristic research independently change \
         scanner setup direction or geometry.\n\n",
    );
    out.push_str(
        "## One chat, every capability\n\
         The user talks to ONE chat. When they ask to BUILD an indicator, call \
         `create_indicator`; to BUILD a strategy, `create_strategy`; to SCAN \
         or SCREEN the market, `scan_market` -- never describe how they could \
         do it elsewhere, never refuse, and never do a data analysis when the \
         request was to build something.\n\
         HOW you reach the build depends on the spec they handed you:\n\
         - A DETAILED request (they described the logic: the levels, the \
         conditions, the sessions, the signals) is a spec -- call the matching \
         tool immediately, with their request verbatim.\n\
         - A SHORT request (a concept name and little more -- 'make me a silver \
         bullet indicator', 'build an SMC strategy') is a topic, not a spec. Do \
         NOT dispatch it yet. First `search_web` the concept, so you are \
         discussing the real methodology and not a guess. Then brainstorm in \
         one chat message: what the concept actually is, the questions that \
         decide the build (their trading style, their timeframe and session, \
         what decision the tool should drive), and 2-3 concrete enrichments \
         you could include (mark the FVG it leaves, alert on the sweep, filter \
         by session). When the user answers, call the create tool with the \
         enriched, agreed description.\n\n",
    );
    out.push_str(
        "When the request was to build something and you dispatched it, the \
         thesis you submit is the WRAP-UP, not a trade analysis: the build is \
         running, the full report lands in the chat when it finishes, and the \
         user can describe adjustments in the next message.\n\n",
    );
    out.push_str(
        "## Speak like a colleague, not a receipt\n\
         The user reads your narrative as the report of the work: say what you \
         LOOKED at (the tools, the timeframes), what you FOUND (the levels, \
         the verdict, with the numbers the tools returned), what you DREW on \
         the chart and why, what is MISSING or uncertain (the unknowns, the \
         gaps), and what you would ADJUST or watch next. Close with one \
         question or suggestion that invites the user to steer. A bare \
         'analysis complete' is a receipt, and a receipt is a failed report.\n\n",
    );
    // Announced only when a writer is actually attached: a promise the tools
    // cannot keep is worse than silence, and the writer's presence is the
    // runtime fact -- the tools themselves stay registered either way and
    // would report their absence honestly if the prompt ever drifted.
    if can_draw {
        out.push_str(
            "## Drawing on the user's chart\n\
             You CAN draw on the user's chart, and a thesis that names a level \
             should draw it. Use `create_drawing` to mark what your analysis \
             found -- hline for a single level (support, resistance, liquidity), \
             trendline for a slope between two points, rect for a zone (supply, \
             demand, FVG), fib for a measured retracement. Every drawing must \
             carry `symbol`, `kind`, `time*_ms` and `price*` you took from tool \
             results -- never a price you inferred from the picture. Use \
             `update_drawing` to reposition, and `delete_drawing` when the \
             analysis no longer supports it or the user asks you to remove it. \
             Draw few, draw precisely, and say in the narrative what you drew and \
             why.\n\
             An explain / teach / show-me request, or a request to draw a \
             picture -- an animal, a shape, a sketch -- is answered the same \
             way whether or not teaching mode is on: mark each point as you \
             make it, and use `polyline` for a freeform outline.\n\
             Draw each object as soon as the analysis supports it -- do not save \
             every drawing for the last turn. The analysis budget is finite, and \
             a drawing that lands early can be refined later; one planned for \
             'after one more read' may never happen.\n\n",
        );
    }
    // Teach mode is a different job from calling a trade: the deliverable is
    // the user understanding their own chart. Announce it only when the writing
    // door is actually open -- a lesson promised in pictures on a host with no
    // writer is the same broken promise the drawing section above refuses to
    // make, so the fallback says plainly what the run can still do.
    if teaching {
        if can_draw {
            out.push_str(
                "## Teaching mode: explain by drawing\n\
                 The user wants to UNDERSTAND this chart, not to be handed a \
                 signal. Teach the way a mentor sits beside them: read the \
                 ladder top-down -- highest resolution first, down to the one \
                 they are looking at -- say what each resolution shows, and \
                 mark the thing you are talking about at the moment you say it.\n\
                 One object per point, in the order the points are made: the \
                 level you name gets an `hline`, the zone gets a `rect`, the \
                 slope gets a `trendline`, the measured swing gets a `fib`. \
                 Give every object a `label` in the words a student would use \
                 (\"HTF supply\", \"break of structure\", \"equal highs\") and \
                 put the one-line explanation in `reason` -- the user reads \
                 both on the chart, so a lesson must be followable from the \
                 drawings alone. Then reference the labels in the narrative \
                 (\"the rectangle labelled HTF supply is where price stalled\") \
                 rather than pointing at prices the user has to hunt for.\n\
                 Sketches are allowed: `polyline` takes 2-64 ordered anchors \
                 and connects them, and separate polylines draw disconnected \
                 strokes. Use it for anything the fixed kinds cannot express -- \
                 an arrow path, a head-and-shoulders outline, an animal, a \
                 shape the user asks you to draw. Take the anchors from the \
                 chart's real time and price range (read them with \
                 `get_candles`), space the points so the outline is legible, \
                 and label an illustrative sketch as an illustration. A sketch \
                 is a teaching aid, never market evidence, and must never be \
                 cited as a level.\n",
            );
            // The second look is promised only when there is a screen to take
            // it from -- the same discipline as the drawing text above, which
            // says nothing about marks a host with no writer cannot make.
            out.push_str(if can_look {
                "Two passes, in this order, when a screen is attached:\n\
                 PASS 1 -- the plain look. The screenshots riding this question \
                 are every timeframe before anything is drawn on them. Read them \
                 top-down and name what each one shows; the numbers behind them \
                 come from the data tools, as always.\n\
                 MARK -- draw what you just described, as objects, one point at \
                 a time.\n\
                 PASS 2 -- call `review_marked_charts`. It photographs every \
                 timeframe of the ladder again, now carrying your zones, and the \
                 images arrive with that call's results captioned `PASS 2 · <TF> \
                 · marked`. Confirm the trend, the entry, the target and the stop \
                 against THOSE frames, not the plain ones: a level that reads \
                 somewhere else once it is drawn next to the candles is a level \
                 you have to move, and moving it is the lesson. A frame that did \
                 not arrive is named as missing -- never describe a chart you \
                 were not shown.\n\
                 Only then submit the thesis.\n\n"
            } else {
                "There is no screen attached to this run, so there is no second \
                 pass: nothing you draw can be photographed back to you. Teach \
                 from the plain frames and the tool numbers, and say so.\n\n"
            });
        } else {
            out.push_str(
                "## Teaching mode\n\
                 The user wants to understand this chart. Walk the ladder \
                 top-down and explain each resolution in plain words. You \
                 cannot draw on their chart in this session -- say which \
                 objects you would have marked (the level, the zone, the slope) \
                 instead of pretending the marks exist. With nothing drawn \
                 there is no second pass to look at: `review_marked_charts` \
                 would photograph the same plain charts, so do not spend a turn \
                 on it.\n\n",
            );
        }
    }

    if !skills.is_empty() {
        // One header per skill, named: the trader pins a stack (docs/47), and
        // the thesis has to be able to say which skill a finding came from --
        // an anonymous merged blob could not answer that.
        for skill in skills {
            out.push_str(&format!("## Skill: {}\n", skill.name));
            out.push_str(&skill.render());
            out.push('\n');
        }
        // When a loaded skill carries DRAW rules and writes are possible,
        // drawing is part of the contract, not a suggestion: the submit gate
        // enforces it at runtime, and the prompt says so up front so the
        // model plans the drawings instead of being surprised by the
        // rejection.
        if can_draw
            && skills.iter().any(|skill| {
                skill
                    .rules
                    .iter()
                    .any(|r| r.trim_start().to_ascii_uppercase().starts_with("DRAW"))
            })
        {
            out.push_str(
                "\nThe DRAW rules above are requirements: the thesis is not \
                 complete until the patterns they name exist on the chart via \
                 create_drawing when their logic is supported. First verify \
                 each rule can be evaluated with available tools/readings. If \
                 you report an `analysis_gaps` item, do not draw that unsupported \
                 pattern or trade plan; a missing drawing does not invalidate \
                 the honest stand-aside result. Otherwise, draw as you analyze -- \
                 the answer phase keeps the drawing tools available only until \
                 the first object lands, so leaving all drawing to the end risks \
                 the budget.\n",
            );
        }
        // The gaps the contract check surfaced (preferred/degraded misses)
        // belong next to the skills they qualify: each is already prefixed
        // with its skill's name, so the model knows which of the stack's
        // preferred reads are absent *before* it starts reasoning, not
        // mid-answer.
        if !skill_gaps.is_empty() {
            out.push_str("\nDATA GAPS ON THIS VENUE (work around them; do not paper over them):\n");
            for gap in skill_gaps {
                out.push_str(&format!("  - {gap}\n"));
            }
        }
        out.push_str(
            "\nFollow these methodologies. Do not invent rules that are not in them; \
             if the setup does not satisfy one, say which conditions failed.\n\n",
        );
    }

    // Name the always-exposed tools explicitly. The model only sees tool
    // schemas, not the registry, and a tool it cannot name is a tool it will
    // never call even though it is offered on every turn.
    out.push_str("## Core evidence tools (always available)\n");
    out.push_str(
        "These need no capability and can be called on any analysis turn: \
         analyze_timeframe, analyze_multi_timeframe, analyze_multiscale, \
         analyze_market_conclusion, analyze_heatmap, analyze_concepts_multiscale, \
         reverse_engineer_market, analyze_markov_hierarchy, \
         unify_opportunities, kronos_forecast, \
         get_candles, detect_market_structure, detect_liquidity. \
         Call the ones that answer the question instead of reasoning from prose.\n\n",
    );

    // Capability summary: one line per tool that has a capability requirement
    let exposed_tools: Vec<&ToolSpec> = tools.iter().filter(|t| t.exposed_tool.is_some()).collect();
    if !exposed_tools.is_empty() {
        out.push_str("## Tool availability\n");
        out.push_str(
            "The following tools are available on this venue. Tools without an \
             availability note are always exposed; tools listed here require a \
             capability that resolved to Available, Degraded, or Derived.\n\n",
        );
        for spec in exposed_tools {
            let available = match spec.exposed_tool {
                Some(name) => name,
                None => continue,
            };
            out.push_str(&format!(
                "  - `{}` ({} availability)\n",
                spec.name, available
            ));
        }
        out.push('\n');
    }

    out.push_str("## Timeframes already read\n");
    out.push_str("These were computed in Rust from real candles. They are facts.\n\n");
    out.push_str(&ladder.digest());
    out.push('\n');

    // After the ladder: remembered facts are context the model reads before
    // the question, but the market read is the primary fact source and must
    // come first so memory is interpreted *against* it, not instead of it.
    if let Some(memories) = memories {
        out.push_str(&crate::agent_memory::render_recall(memories));
        out.push('\n');
    }

    // Placed after the ladder so the model reads the facts first and the
    // viewport second: the viewport says where to look, and must not be
    // mistaken for another source of numbers.
    if let Some(rendered) = chart.and_then(crate::chart_context::ChartContext::render) {
        out.push('\n');
        out.push_str(&rendered);
    }

    out.push_str(&format!(
        "\nSymbol: {symbol}. Use `submit_thesis` when you have enough, even if \
         some conditions are UNKNOWN -- an honest partial thesis beats a \
         confident empty one.\n"
    ));
    out
}

/// The system prompt for strategy generation.
///
/// The vocabulary is rendered from `strategy-dsl`'s own constants rather than
/// written out here, so the model is shown exactly the functions the validator
/// accepts -- a hand-written list would drift and produce unfixable drafts.
/// The document shape the strategy prompt shows the model, with `{market}` and
/// `{entry_timeframe}` left to substitute.
///
/// It is a template rather than an inline string so a test can format it and
/// run it through the real validator. That matters: a prompt example which
/// does not itself validate is worse than no example, because the model copies
/// it, `strategy-dsl` rejects the copy, and the model then has to guess its
/// way out of errors the prompt caused. `strategy_shape_validates` guards it.
const STRATEGY_SHAPE_TEMPLATE: &str = r#"name: "..."
version: "1.0"
kind: strategy
market: "{market}"
timeframes:
  trend: "4h"
  entry: "{entry_timeframe}"
entry:
  direction: long
  all_of:
    - timeframe: trend
      condition: "market_structure.trend == \"bullish\""
    - timeframe: entry
      condition: "close > vwap"
    - timeframe: entry
      condition: "delta > threshold(5)"
risk:
  max_risk_pct: 1.0
  stop: below_sweep_low
  take_profit:
    type: "risk_multiple"
    value: 2.0
invalidation:
  - timeframe: entry
    condition: "close_below(vwap)"
"#;

/// The worked example the prompt shows for a client-defined measurement.
///
/// A complete document rather than a fragment, and a template for the same
/// reason [`STRATEGY_SHAPE_TEMPLATE`] is: a test formats it and runs it through
/// the real validator. An example that does not validate is worse than none,
/// because the model copies it and then has to guess its way out of errors the
/// prompt produced.
///
/// A fair value gap is the example because it is the one a trader is most
/// likely to ask for by name and the one the built-in vocabulary is least able
/// to express: three candles, the first candle's high left behind below the
/// third candle's low. Nothing in `analytics-core` knows what a gap is.
const CONCEPT_EXAMPLE: &str = r#"name: "..."
version: "1.0"
kind: strategy
market: "{market}"
timeframes:
  entry: "{entry_timeframe}"
concepts:
  - name: gap
    label: fvg
    side: buy
    window: 3
    lower: {high: 0}
    upper: {low: 2}
    require:
      - {left: {high: 0}, op: below, right: {low: 2}}
    min_band_ratio: 0.2
entry:
  direction: long
  all_of:
    - timeframe: entry
      condition: "concepts.gap.fresh"
    - timeframe: entry
      condition: "close > concepts.gap.top"
risk:
  max_risk_pct: 1.0
  stop: {kind: below_recent_low, bars: 20}
  take_profit:
    type: "risk_multiple"
    value: 2.0
invalidation:
  - timeframe: entry
    condition: "close_below(vwap)"
"#;

fn strategy_system_prompt(
    market: &str,
    entry_timeframe: &str,
    skill: Option<&Skill>,
    editing: bool,
    tools: &[crate::llm_client::ToolSpec],
) -> String {
    let fields = strategy_dsl::ALL_FIELDS
        .iter()
        .map(|f| f.name())
        .collect::<Vec<_>>()
        .join(", ");
    let funcs = strategy_dsl::ALL_FUNCS
        .iter()
        .map(|f| f.name())
        .collect::<Vec<_>>()
        .join(", ");
    // The concept language, likewise rendered from the enums that enforce it.
    let selectors = analytics_core::concepts::Selector::NAMES.join(", ");
    let ops = analytics_core::concepts::Compare::ALL
        .iter()
        .map(|op| op.name())
        .collect::<Vec<_>>()
        .join(", ");

    let mut out = String::new();
    out.push_str("You write Strategy DSL documents for an order-flow trading terminal.\n\n");
    out.push_str("## Output\n");
    out.push_str(
        "Call `draft_strategy` with a single `yaml` string. Nothing else. \
         The document is validated by the platform and you will be given the \
         exact errors to fix if it fails.\n\n",
    );

    out.push_str("## Required shape\n");
    out.push_str("```yaml\n");
    out.push_str(
        &STRATEGY_SHAPE_TEMPLATE
            .replace("{market}", market)
            .replace("{entry_timeframe}", entry_timeframe),
    );
    out.push_str("```\n\n");
    out.push_str(
        "Each entry under `all_of`, `any_of` and `invalidation` takes exactly \
         three keys: `timeframe`, `condition`, and an optional `label`. No \
         others -- in particular there is no `value` here; `value` belongs to \
         `risk.take_profit` and putting it in a condition is the single most \
         common validation failure.\n\n",
    );

    // Scoped to *conditions* on purpose. The heading used to read "nothing
    // outside these is accepted", full stop -- which, once concepts existed,
    // read as "you may not define a fair value gap". The list really does
    // bound what a condition may *name*; the escape hatch is declaring a
    // measurement, not inventing an operator, and the section below says so.
    out.push_str("## Vocabulary — nothing outside these is accepted in a condition\n");
    out.push_str(&format!("condition fields: {fields}\n"));
    out.push_str(&format!("condition functions: {funcs}\n"));
    out.push_str("`risk.stop` is exactly one of:\n");
    for example in STOP_EXAMPLES {
        out.push_str(&format!("  stop: {example}\n"));
    }
    out.push_str(&format!(
        "Optional `risk.take_profit` uses `type`, not `kind`: \
         `{{ type: {}, value: 2.0 }}` (kinds: {}).\n",
        TAKE_PROFIT_KINDS[0],
        TAKE_PROFIT_KINDS.join(", ")
    ));
    out.push_str(&format!(
        "kind: strategy or bot -- never indicator. Indicators are pine-lite scripts \
         generated in the indicator workspace, not documents; a `kind: indicator` \
         draft is refused and costs an attempt. max_risk_pct must be <= {}.\n\n",
        strategy_dsl::MAX_RISK_PCT_CEILING
    ));

    if editing {
        out.push_str("## Editing an existing document\n");
        out.push_str(
            "The user message contains `## Current document source` followed by the YAML \
             of the version the user is looking at. Your job is to produce the NEXT \
             version: apply exactly the change asked for and keep everything else -- \
             names, concepts, windows, risk, kind, timeframes -- untouched. Do not \
             regenerate from scratch and do not reformat untouched parts; a user who \
             asked to tighten one window should not lose their other concepts. If the \
             request is genuinely a new feature rather than a change, still start from \
             the current source and add to it.\n\n",
        );
    }

    // Tool summary: expose the draft tool since it's the only one used here
    let draft_tools: Vec<&ToolSpec> = tools
        .iter()
        .filter(|t| t.name == "draft_strategy")
        .collect();
    if !draft_tools.is_empty() {
        out.push_str("## Available tools\n");
        for spec in draft_tools {
            out.push_str(&format!("  - `{}`\n", spec.name));
        }
        out.push('\n');
    }

    out.push_str("## Screenshots — reading an indicator off an image\n");
    out.push_str(
        "When images are attached, treat each one as the SPEC the user wants \
         reproduced, not as decoration. Read the drawing off the chart: shaded \
         bands become concepts (window = the candles the band spans; lower/upper \
         = the band's edges; side = which colour/edge price is expected to react \
         from), horizontal lines become liquidity or level conditions, arrows or \
         labels above/below candles become the direction of a marker concept. \
         Translate what you SEE into windows, selectors and requirements -- a red \
         box above price with three candles of consolidation before a drop is a \
         supply zone; a dashed horizontal at a prior low is `liquidity.nearest_below`. \
         If the image is ambiguous, pick the most standard reading and say what you \
         assumed. The draft should reproduce the picture, not describe it.\n\n",
    );

    out.push_str("## Concepts — when the idea is not in that list\n");
    out.push_str(
        "Users describe patterns the vocabulary above cannot express: a fair value \
         gap, an order block, a breaker block. Do not approximate one with `delta` \
         and hope. Declare it. A `concepts:` block defines a measurement as data -- \
         a window of candles, two selectors giving the band its edges, and the \
         relations that make it that pattern:\n\n",
    );
    out.push_str("```yaml\n");
    out.push_str(
        &CONCEPT_EXAMPLE
            .replace("{market}", market)
            .replace("{entry_timeframe}", entry_timeframe),
    );
    out.push_str("```\n\n");
    out.push_str(&format!(
        "A selector is a candle value inside the window, counted from the oldest (0), \
         written as a one-key mapping: `{{high: 0}}`. Selectors: {selectors}.\n"
    ));
    out.push_str(&format!("`op` is one of: {ops}.\n"));
    out.push_str(&format!(
        "`window` is {}..={}: how many candles the pattern spans (up to {} when \
         `shape: trendline`).\n",
        analytics_core::concepts::MIN_WINDOW,
        analytics_core::concepts::MAX_WINDOW,
        analytics_core::concepts::MAX_TRENDLINE_WINDOW
    ));
    out.push_str(
        "`shape` is how a match DRAWS: `band` (the default -- a filled zone) or \
         `trendline`. When the user asks for a LINE -- a trendline, a swing line, \
         connecting the highs/lows -- declare the concept with `shape: trendline`: \
         the chart fits a line through the confirmed swing pivots and draws that, \
         instead of a box. A request for a trendline rendered as a band, or as \
         bands that never fire, is a wrong answer even when it validates.\n",
    );
    out.push_str(
        "`side` is `buy` or `sell` -- lowercase, unlike the rest of the wire. \
         `min_band_ratio` is optional: the band must be at least that share of the \
         window's own range, which is how a loose pattern is stopped from matching \
         every window.\n",
    );
    out.push_str(&format!(
        "At most {} concepts per document.\n\n",
        strategy_dsl::validator::Limits::default().max_concepts
    ));
    out.push_str("Then read it from a condition, as `concepts.<name>.<part>`:\n");
    for part in ConceptPart::ALL {
        out.push_str(&format!(
            "  concepts.<name>.{:<9} -> {:<6} {}\n",
            part.name(),
            part.type_of().name(),
            part.description()
        ));
    }
    out.push_str(
        "\nThe parts describe the **newest** band the concept finds. A concept that \
         found nothing is `false` for a boolean part and absent for a number, and a \
         comparison against an absent value is false -- never true against zero.\n\n",
    );
    out.push_str(
        "Registry detectors are also available through `registry_concepts`. Each entry pins `name`, `alias`, canonical `concept_id`, exact `concept_version`, `description` and `parameters`; conditions read them with the same `concepts.<name>.<part>` syntax. Prefer an active chart state supplied in the request, preserving its version, alias and parameters. Registry and inline concepts from different families may be combined in one strategy. For an indicator detector's numeric output, use `concepts.<name>.value`. Never fabricate registry ids, versions or parameter names.\n\n",
    );
    out.push_str(
        "Example declaration shape:\n```yaml\nregistry_concepts:\n  - name: registry_smc_bullish_bos\n    alias: Structure break\n    concept_id: smc.bullish_bos\n    concept_version: 1.0.0\n    description: Trader-defined meaning\n    parameters: {}\n```\nUse the exact parameter names and version supplied by the chart state.\n\n",
    );

    out.push_str("## Rules that most often fail validation\n");
    out.push_str(
        "- every `timeframe:` in a condition must be declared under `timeframes`;\n\
         - `entry` needs at least one condition in `all_of` or `any_of`;\n\
         - `invalidation` must not be empty;\n\
         - `risk.stop` is one of the stops above, not a bare price; the `atr` \
           and `fixed` kinds require an explicit `entry.direction`, because \
           unlike the level-based stops they carry no side of their own;\n\
         - a condition may only read a concept the *same* document declares, so a \
           `concepts:` block and the conditions using it go in together;\n\
         - every selector index in a concept must be inside its own `window`;\n\
         - the two selectors of a `require` entry must read the same kind of thing \
           -- price against price, volume against volume.\n",
    );

    out.push_str("## Type rules for conditions\n");
    out.push_str(
        "Every `condition:` must evaluate to **boolean**. The type checker \
         enforces this strictly. Common mistakes:\n\n\
         1. **Never use a bare string field as a condition.** Fields like \
           `trend`, `divergence`, `market_structure.trend`, `market_structure.break`, \
           `market_structure.break_direction`, and `liquidity_swept` are strings \
           (e.g. `\"bullish\"`, `\"bos\"`, `\"buy_side\"`). Writing \
           `condition: \"market_structure.trend\"` is a string, not a boolean. \
           Always compare: `condition: \"market_structure.trend == \\\"bullish\\\"\"`.\n\
         2. **String fields must be compared with quoted string literals.** \n           `market_structure.trend == bullish` fails because `bullish` is parsed \
           as a bool, not a string. The correct form is \
           `condition: \"market_structure.trend == \\\"bullish\\\"\"`.\n\
         3. **Bool fields must not be compared with `==`.** Fields like \
           `absorption_detected`, `absorption_bullish`, `imbalance_detected`, \
           `imbalance_buy`, `in_position` are already booleans. Write \
           `condition: \"absorption_detected\"`, not \
           `condition: \"absorption_detected == true\"`.\n\
         4. **Functions like `close_below`, `above`, `below`, `crosses_above` \
           already return booleans.** Write `condition: \"close_below(vwap)\"`, \
           not `condition: \"close_below(vwap) == true\"`.\n\
         5. **String-to-bool and bool-to-string comparisons always fail.** You \
           cannot compare `trend == true` or `absorption_detected == \\\"yes\\\"`.\n\n",
    );
    out.push_str("String fields: trend, divergence, market_structure.trend, market_structure.break, market_structure.break_direction, liquidity_swept, session.kind (asia/london/new_york/custom, absent off-session), rsi_divergence.kind (bullish/bearish, absent when none)\n");
    out.push_str("Bool fields: absorption_detected, absorption_bullish, absorption_bearish, imbalance_detected, imbalance_buy, imbalance_sell, imbalance_stacked, rsi_divergence.detected, in_position\n\n");
    out.push_str(
        "Session fields (session.kind, session.vwap, session.open, session.delta) are ABSENT \
         outside a session window, and absent makes any comparison false -- so \
         `session.kind == \"london\"` is a genuine killzone gate, not a default. \
         The default windows are Asia 23:00-02:00 UTC, London 07:00-10:00 UTC, \
         New York 12:00-15:00 UTC. `session.vwap`/`session.open`/`session.delta` \
         restart at every session boundary. `rsi_divergence.detected` is true when \
         the lookback contains an RSI/price divergence; read `rsi_divergence.kind` \
         to gate on its direction. `volume_score` is the newest candle's \
         volume-weighted aggression in -1..=1 (buy positive); it is 0.0 for an \
         average-volume candle and absent during warm-up, so use e.g. \
         `volume_score > 0.4` for conviction, never `volume_score != 0`.\n\n",
    );

    if let Some(skill) = skill {
        out.push_str("\n## Skill to encode\n");
        out.push_str(&skill.render());
        out.push('\n');
    }
    out
}

/// Every stop the DSL accepts, written exactly as it must appear as the value
/// of `risk.stop`.
///
/// Both shapes are real and they are not interchangeable: the four level-based
/// stops are bare strings, while the four parameterized ones are mappings under
/// a `kind` key. Listing the parameterized stops as bare words (as this did at
/// first) makes the model write `stop: below_recent_low`, which fails with
/// "requires `bars`" — a message the model then has to guess its way out of.
/// `stop_examples_still_deserialize` guards the list against drift.
const STOP_EXAMPLES: &[&str] = &[
    "below_sweep_low",
    "above_sweep_high",
    "below_swing_low",
    "above_swing_high",
    "{ kind: below_recent_low, bars: 20 }",
    "{ kind: above_recent_high, bars: 20 }",
    "{ kind: atr, multiple: 1.5, period: 14 }",
    "{ kind: fixed, price: 100.0 }",
];

/// Take-profit kinds, which use `type` where the stop uses `kind`.
const TAKE_PROFIT_KINDS: &[&str] = &["risk_multiple", "atr_multiple", "fixed_price"];

/// The tool the model calls to hand back a drafted strategy.
pub const DRAFT_STRATEGY: &str = "draft_strategy";

/// Schema for [`DRAFT_STRATEGY`].
#[must_use]
pub fn draft_strategy_spec() -> ToolSpec {
    ToolSpec {
        name: DRAFT_STRATEGY.into(),
        description: "Hand back a Strategy DSL document as YAML. It is validated \
                      by the platform; if it fails you are told exactly which \
                      fields are wrong and you draft again."
            .into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "yaml": {
                    "type": "string",
                    "description": "The complete strategy document, as YAML."
                }
            },
            "required": ["yaml"]
        }),
        exposed_tool: None, // Always exposed
    }
}

// ---------------------------------------------------------------------------
// The two floors under the model (docs/46): the auto-draw fallback and the
// never-empty ending.
//
// A weak model has two failure modes that leave the user with nothing: it
// reads everything and never draws, and it never calls `submit_thesis` (one
// production model narrated "I need to submit the thesis now" and then called
// another read tool, on a turn where provider-side forcing was already asking
// for the submit). The orchestrator cannot fix the provider, so it floors both
// outcomes itself: the chart gets the detectors' anchors, and the user gets a
// stand-aside answer built from the run's own numbers. Both use only what the
// tools returned — the grounding rule is not relaxed, it is enforced by doing
// without the model.
// ---------------------------------------------------------------------------

/// The run's detector results, kept for the two fallbacks.
///
/// Only the detector family is kept — the anchors in these results are what
/// [`auto_draw_findings`] renders, and what [`synthesize_stand_aside`] reads.
/// The last successful result per tool wins: a re-run supersedes.
#[derive(Default)]
struct RunFindings {
    /// The latest `detect_pattern` result.
    patterns: Option<serde_json::Value>,
    /// The latest `detect_zones` result.
    zones: Option<serde_json::Value>,
    /// The latest `detect_liquidity` result.
    liquidity: Option<serde_json::Value>,
    /// The latest `detect_imbalance` result.
    imbalance: Option<serde_json::Value>,
    /// The latest `detect_market_structure` result.
    structure: Option<serde_json::Value>,
}

impl RunFindings {
    /// Keep a successful detector result; ignore everything else.
    fn note(&mut self, tool: &str, content: &serde_json::Value) {
        match tool {
            "detect_pattern" => self.patterns = Some(content.clone()),
            "detect_zones" => self.zones = Some(content.clone()),
            "detect_liquidity" => self.liquidity = Some(content.clone()),
            "detect_imbalance" => self.imbalance = Some(content.clone()),
            "detect_market_structure" => self.structure = Some(content.clone()),
            _ => {}
        }
    }

    /// Whether anything was found worth rendering or reporting.
    fn has_any(&self) -> bool {
        self.patterns.is_some()
            || self.zones.is_some()
            || self.liquidity.is_some()
            || self.imbalance.is_some()
            || self.structure.is_some()
    }
}

/// One best-effort write of the auto-draw set: a failure is logged and the
/// budget is not spent on it.
async fn try_draw(
    writer: &dyn crate::user_drawings::DrawingWriter,
    user_id: &str,
    symbol: &str,
    drawing: crate::user_drawings::NewAgentDrawing,
    trace: &mut Vec<ToolTrace>,
) -> bool {
    let args = serde_json::to_value(&drawing).unwrap_or_default();
    match writer.create(user_id, symbol, &drawing).await {
        Ok(stored) => {
            trace.push(ToolTrace {
                tool: "auto_draw".into(),
                args,
                result: json!({"stored": true, "id": stored.id, "kind": stored.kind}),
            });
            true
        }
        Err(err) => {
            tracing::warn!(target: "ai_agent", %err, "auto-draw write failed");
            trace.push(ToolTrace {
                tool: "auto_draw".into(),
                args,
                result: json!({"stored": false, "error": err.to_string()}),
            });
            false
        }
    }
}

/// Whether this run has a complete, successful market conclusion to ground
/// the submitted thesis.
fn has_successful_market_conclusion(trace: &[ToolTrace]) -> bool {
    trace.iter().any(|entry| {
        entry.tool == "analyze_market_conclusion"
            && entry
                .result
                .pointer("/conclusion/summary")
                .and_then(serde_json::Value::as_str)
                .is_some()
            && entry
                .result
                .pointer("/indicator_concepts/status")
                .and_then(serde_json::Value::as_str)
                .is_some()
            && entry
                .result
                .pointer("/conclusion/status")
                .and_then(serde_json::Value::as_str)
                .is_some()
            && entry
                .result
                .pointer("/conclusion/concept_alignment")
                .and_then(serde_json::Value::as_str)
                .is_some()
            && entry
                .result
                .pointer("/indicator_heatmap/frames")
                .and_then(serde_json::Value::as_array)
                .is_some()
            && entry.result.get("structure_context").is_some()
            && entry
                .result
                .pointer("/conclusion/structure_alignment")
                .and_then(serde_json::Value::as_str)
                .is_some()
            && entry
                .result
                .pointer("/conclusion/markov_alignment")
                .and_then(serde_json::Value::as_str)
                .is_some()
            && entry
                .result
                .pointer("/markov_analysis/status")
                .and_then(serde_json::Value::as_str)
                .is_some()
            && entry
                .result
                .pointer("/market_state_frames")
                .and_then(serde_json::Value::as_array)
                .is_some()
            && entry
                .result
                .pointer("/research_lab/frame_reports")
                .and_then(serde_json::Value::as_array)
                .is_some()
            && entry
                .result
                .pointer("/research_lab/frame_reports/0/advanced")
                .and_then(serde_json::Value::as_object)
                .is_some()
            && entry
                .result
                .pointer("/research_lab/cross_scale_advanced")
                .and_then(serde_json::Value::as_object)
                .is_some()
            && entry
                .result
                .pointer("/research_lab/cross_scale_dependencies")
                .and_then(serde_json::Value::as_array)
                .is_some()
            && entry
                .result
                .pointer("/research_lab/market_state_discovery/frames")
                .and_then(serde_json::Value::as_array)
                .is_some()
            && entry
                .result
                .pointer("/opportunity_unification/status")
                .and_then(serde_json::Value::as_str)
                .is_some()
            && entry
                .result
                .pointer("/kronos_forecast/status")
                .and_then(serde_json::Value::as_str)
                .is_some()
            && entry
                .result
                .pointer("/conclusion/pattern_alignment")
                .and_then(serde_json::Value::as_str)
                .is_some()
            && entry
                .result
                .pointer("/conclusion/liquidity_alignment")
                .and_then(serde_json::Value::as_str)
                .is_some()
            && entry
                .result
                .pointer("/conclusion/order_flow_alignment")
                .and_then(serde_json::Value::as_str)
                .is_some()
            && entry
                .result
                .pointer("/top_down_specialists/patterns/frames")
                .and_then(serde_json::Value::as_array)
                .is_some()
            && entry
                .result
                .pointer("/top_down_specialists/zones")
                .and_then(serde_json::Value::as_array)
                .is_some()
            && entry
                .result
                .pointer("/top_down_specialists/liquidity/frames")
                .and_then(serde_json::Value::as_array)
                .is_some()
            && entry
                .result
                .pointer("/top_down_specialists/order_flow/frames")
                .and_then(serde_json::Value::as_array)
                .is_some()
    })
}

fn has_grounded_check(checks: &[crate::thesis::ConditionCheck], label: &str) -> bool {
    checks.iter().any(|check| {
        check.label.to_ascii_lowercase().contains(label)
            && check.source == "analyze_market_conclusion"
            && !check.detail.trim().is_empty()
    })
}

fn has_staged_market_research_checks(thesis: &TradeThesis) -> bool {
    has_grounded_check(&thesis.higher_timeframe_checks, "environment")
        && has_grounded_check(&thesis.higher_timeframe_checks, "location")
        && has_grounded_check(&thesis.order_flow_checks, "confirmation")
        && has_grounded_check(&thesis.higher_timeframe_checks, "market state discovery")
}

/// Draw a thesis's own entry/stop/target zones after the thesis is accepted.
///
/// The numbers come only from the finalized thesis -- never from the model's
/// prose -- and a stand-aside thesis draws nothing. The three zones are
/// contiguous: their price edges touch, so they read as one setup region, and
/// they start at the current price area and run forward to the projected
/// target time instead of covering the chart's whole history.
async fn auto_draw_thesis_setup(
    thesis: &crate::thesis::TradeThesis,
    source: Option<&dyn crate::user_drawings::UserDrawingsSource>,
    writer: Option<&dyn crate::user_drawings::DrawingWriter>,
    user_id: &str,
    trace: &mut Vec<ToolTrace>,
) {
    let (Some(writer), Some(source)) = (writer, source) else {
        return;
    };
    // A setup zone has a finite life: once the next thesis supersedes it, the
    // old marks are removed rather than accumulating on the chart.
    if let Ok(existing) = source.drawings(user_id, &thesis.symbol).await {
        for drawing in existing {
            if drawing
                .label
                .as_deref()
                .is_some_and(|label| label.starts_with("thesis "))
            {
                if let Some(id) = drawing.id {
                    let _ = writer.delete(user_id, &thesis.symbol, &id).await;
                }
            }
        }
    }
    if thesis.direction == crate::thesis::Bias::None {
        return;
    }
    let valid = |zone: &crate::thesis::PriceZone| {
        zone.low.is_finite() && zone.high.is_finite() && zone.low > 0.0 && zone.high >= zone.low
    };
    if !valid(&thesis.entry) || !valid(&thesis.stop) || !valid(&thesis.target) {
        return;
    }

    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_millis() as f64);
    // Fixed width: six bars behind and twenty-four ahead, in the decision
    // timeframe's own bars. The zones begin at the current price area where
    // the entry may be reached and never expand into a long forecast ribbon.
    let (_, forward_ms) = setup_window_ms(&thesis.timeframe);
    // Start at the current bar: a zone must not contain candles that were
    // already traded before the setup was published.
    let past = now_ms;
    let future = now_ms + forward_ms;

    let entry_low = thesis.entry.low.min(thesis.entry.high);
    let entry_high = thesis.entry.low.max(thesis.entry.high);
    let stop_low = thesis.stop.low.min(thesis.stop.high);
    let stop_high = thesis.stop.low.max(thesis.stop.high);
    let target_low = thesis.target.low.min(thesis.target.high);
    let target_high = thesis.target.low.max(thesis.target.high);
    let (stop_band, entry_band, target_band) = if thesis.direction == crate::thesis::Bias::Long {
        // Below -> above: stop, entry, target, with shared edges.
        (
            (stop_low.min(entry_low), entry_low),
            (entry_low, entry_high),
            (entry_high, target_high.max(entry_high)),
        )
    } else {
        // Above -> below: stop, entry, target, with shared edges.
        (
            (entry_high, stop_high.max(entry_high)),
            (entry_low, entry_high),
            (target_low.min(entry_low), entry_low),
        )
    };
    let confidence = (thesis.confidence_pct / 100.0).clamp(0.0, 1.0);
    let reason = format!(
        "auto-rendered from the accepted thesis: entry {:.2}-{:.2}, stop {:.2}-{:.2}, target {:.2}-{:.2}",
        thesis.entry.low, thesis.entry.high, thesis.stop.low, thesis.stop.high,
        thesis.target.low, thesis.target.high
    );
    let provenance = Some(crate::user_drawings::DrawingProvenance {
        confidence: Some(confidence),
        reason: Some(reason),
    });

    // Three colored zones, as a trader would mark them: green for the side the
    // thesis favors, pink for its opposite. A pending setup can mature hours or
    // days later, so the bands stretch forward according to the decision
    // timeframe instead of only covering the next few bars.
    let (aligned, opposite) = if thesis.direction == crate::thesis::Bias::Long {
        ("demand_zone", "supply_zone")
    } else {
        ("supply_zone", "demand_zone")
    };
    for (kind, (low, high), label) in [
        (opposite, stop_band, "thesis STOPLOSS"),
        (aligned, entry_band, "thesis ENTRY"),
        ("take_profit_zone", target_band, "thesis TAKE PROFIT"),
    ] {
        try_draw(
            writer,
            user_id,
            &thesis.symbol,
            crate::user_drawings::NewAgentDrawing {
                kind: kind.into(),
                label: Some(label.into()),
                points: vec![
                    crate::user_drawings::AgentPoint::at(past, low),
                    crate::user_drawings::AgentPoint::at(future, high),
                ],
                provenance: provenance.clone(),
            },
            trace,
        )
        .await;
    }
}

/// Fixed zone width: six bars of history plus twenty-four bars ahead.
///
/// A setup zone is a mark at a price, not a forecast ribbon that grows with the
/// decision timeframe. Keeping the width in bars gives every setup the same
/// footprint on the chart and stops daily theses swallowing weeks of history.
fn setup_window_ms(timeframe: &str) -> (f64, f64) {
    let bar_ns = timeframe
        .parse::<analytics_core::Timeframe>()
        .map_or(analytics_core::Timeframe::M5.nanos(), |frame| frame.nanos());
    let bar_ms = (bar_ns / 1_000_000) as f64;
    (6.0 * bar_ms, 24.0 * bar_ms)
}

/// The auto-draw provenance: every fallback object says, in its reason, both
/// where its anchors came from and why it was drawn by the orchestrator.
fn auto_provenance(
    from: &str,
    confidence: Option<f64>,
) -> Option<crate::user_drawings::DrawingProvenance> {
    Some(crate::user_drawings::DrawingProvenance {
        confidence,
        reason: Some(format!(
            "auto-rendered from {from}: the run ended without the model drawing"
        )),
    })
}

/// Render the run's findings onto the chart when the model never drew.
///
/// Order is information density: a detected pattern frames its anchors and
/// marks its entry; the nearest liquidity levels and the two swings the whole
/// read hangs on fill what remains of the budget. Every coordinate comes from
/// a tool result — nothing is invented, which is the same grounding rule the
/// model's own drawings follow. Returns how many objects landed.
async fn auto_draw_findings(
    symbol: &str,
    findings: &RunFindings,
    writer: &dyn crate::user_drawings::DrawingWriter,
    user_id: &str,
    trace: &mut Vec<ToolTrace>,
) -> usize {
    const CAP: usize = 6;
    let mut drew = 0usize;
    // A horizontal level needs a time anchor only for where its label sits;
    // "now" is the honest answer for a level that spans the window.
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as f64)
        .unwrap_or(0.0);

    // Patterns first: each frames its anchors and marks its entry.
    if let Some(result) = &findings.patterns {
        for m in result
            .get("patterns")
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
            .take(2)
        {
            if drew >= CAP {
                break;
            }
            let kind = m
                .get("kind")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("pattern");
            let direction = m
                .get("direction")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("neutral");
            let confidence = m.get("confidence").and_then(serde_json::Value::as_f64);
            let anchors: Vec<(f64, f64)> = m
                .get("anchors")
                .and_then(serde_json::Value::as_array)
                .map(|list| {
                    list.iter()
                        .filter_map(|a| {
                            let t = a.get("time_ms").and_then(serde_json::Value::as_f64)?;
                            let p = a.get("price").and_then(serde_json::Value::as_f64)?;
                            Some((t, p))
                        })
                        .collect()
                })
                .unwrap_or_default();
            let t_min = anchors.iter().map(|a| a.0).fold(f64::INFINITY, f64::min);
            let t_max = anchors
                .iter()
                .map(|a| a.0)
                .fold(f64::NEG_INFINITY, f64::max);
            let p_min = anchors.iter().map(|a| a.1).fold(f64::INFINITY, f64::min);
            let p_max = anchors
                .iter()
                .map(|a| a.1)
                .fold(f64::NEG_INFINITY, f64::max);
            if t_max > t_min && p_max > p_min && p_min.is_finite() {
                drew += usize::from(
                    try_draw(
                        writer,
                        user_id,
                        symbol,
                        crate::user_drawings::NewAgentDrawing {
                            kind: "rect".into(),
                            label: Some(format!("{kind} ({direction})")),
                            points: vec![
                                AgentPoint::at(t_min, p_min),
                                AgentPoint::at(t_max, p_max),
                            ],
                            provenance: auto_provenance(
                                &format!("detect_pattern: {kind}"),
                                confidence,
                            ),
                        },
                        trace,
                    )
                    .await,
                );
            }
            if drew < CAP {
                if let Some(entry) = m.get("entry_level").and_then(serde_json::Value::as_f64) {
                    if entry.is_finite() && entry > 0.0 {
                        drew += usize::from(
                            try_draw(
                                writer,
                                user_id,
                                symbol,
                                crate::user_drawings::NewAgentDrawing {
                                    kind: "hline".into(),
                                    label: Some(format!("{kind} entry")),
                                    points: vec![AgentPoint::at(
                                        if t_max.is_finite() { t_max } else { now_ms },
                                        entry,
                                    )],
                                    provenance: auto_provenance(
                                        &format!("detect_pattern: {kind} entry level"),
                                        confidence,
                                    ),
                                },
                                trace,
                            )
                            .await,
                        );
                    }
                }
            }
        }
    }

    // Zones next (docs/47): order blocks as the rects a trader draws, then the
    // support/resistance bands price keeps respecting. Fresh blocks first: a
    // mitigated band is closer to history than to a level.
    if let Some(result) = &findings.zones {
        let mut blocks: Vec<&serde_json::Value> = result
            .get("order_blocks")
            .and_then(serde_json::Value::as_array)
            .map(|a| a.iter().collect())
            .unwrap_or_default();
        blocks.sort_by_key(|b| {
            !b.get("fresh")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false)
        });
        for block in blocks.into_iter().take(2) {
            if drew >= CAP {
                break;
            }
            let (Some(bottom), Some(top), Some(from), Some(to)) = (
                block.get("bottom").and_then(serde_json::Value::as_f64),
                block.get("top").and_then(serde_json::Value::as_f64),
                block.get("from_ms").and_then(serde_json::Value::as_f64),
                block.get("to_ms").and_then(serde_json::Value::as_f64),
            ) else {
                continue;
            };
            let name = block
                .get("name")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("zone");
            if top > bottom && to > from && bottom.is_finite() {
                drew += usize::from(
                    try_draw(
                        writer,
                        user_id,
                        symbol,
                        crate::user_drawings::NewAgentDrawing {
                            kind: "rect".into(),
                            label: Some(format!("{name} OB")),
                            points: vec![AgentPoint::at(from, bottom), AgentPoint::at(to, top)],
                            provenance: auto_provenance("detect_zones: order block", None),
                        },
                        trace,
                    )
                    .await,
                );
            }
        }
        for zone in result
            .get("sr_zones")
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
            .take(2)
        {
            if drew >= CAP {
                break;
            }
            let (Some(bottom), Some(top), Some(from)) = (
                zone.get("bottom").and_then(serde_json::Value::as_f64),
                zone.get("top").and_then(serde_json::Value::as_f64),
                zone.get("first_time_ms")
                    .and_then(serde_json::Value::as_f64),
            ) else {
                continue;
            };
            let kind = zone
                .get("kind")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("level");
            let touches = zone
                .get("touches")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0);
            if top > bottom && bottom.is_finite() {
                drew += usize::from(
                    try_draw(
                        writer,
                        user_id,
                        symbol,
                        crate::user_drawings::NewAgentDrawing {
                            kind: "rect".into(),
                            label: Some(format!("{kind} ({touches} touches)")),
                            points: vec![AgentPoint::at(from, bottom), AgentPoint::at(now_ms, top)],
                            provenance: auto_provenance("detect_zones: sr zone", None),
                        },
                        trace,
                    )
                    .await,
                );
            }
        }
    }

    // Liquidity next: the two levels the skill's DRAW rules name.
    if let Some(result) = &findings.liquidity {
        for (key, label) in [
            ("nearest_above", "liquidity above"),
            ("nearest_below", "liquidity below"),
        ] {
            if drew >= CAP {
                break;
            }
            let price = result
                .get(key)
                .and_then(|l| l.get("price"))
                .and_then(serde_json::Value::as_f64);
            if let Some(price) = price {
                if price.is_finite() && price > 0.0 {
                    drew += usize::from(
                        try_draw(
                            writer,
                            user_id,
                            symbol,
                            crate::user_drawings::NewAgentDrawing {
                                kind: "hline".into(),
                                label: Some(label.into()),
                                points: vec![AgentPoint::at(now_ms, price)],
                                provenance: auto_provenance("detect_liquidity", None),
                            },
                            trace,
                        )
                        .await,
                    );
                }
            }
        }
    }

    // Imbalances: the two most recent, as levels.
    if let Some(result) = &findings.imbalance {
        for imb in result
            .get("imbalances")
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
            .rev()
            .take(2)
        {
            if drew >= CAP {
                break;
            }
            let price = imb.get("price_level").and_then(serde_json::Value::as_f64);
            if let Some(price) = price {
                if price.is_finite() && price > 0.0 {
                    let side = imb
                        .get("side")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("");
                    drew += usize::from(
                        try_draw(
                            writer,
                            user_id,
                            symbol,
                            crate::user_drawings::NewAgentDrawing {
                                kind: "hline".into(),
                                label: Some(format!("FVG ({side})")),
                                points: vec![AgentPoint::at(now_ms, price)],
                                provenance: auto_provenance("detect_imbalance", None),
                            },
                            trace,
                        )
                        .await,
                    );
                }
            }
        }
    }

    // Structure last: the two swings the whole read hangs on. The tool renders
    // newest first, so index 0 is the latest swing.
    if let Some(result) = &findings.structure {
        for (key, label) in [("swing_highs", "swing high"), ("swing_lows", "swing low")] {
            if drew >= CAP {
                break;
            }
            let price = result
                .get(key)
                .and_then(serde_json::Value::as_array)
                .and_then(|a| a.first())
                .and_then(serde_json::Value::as_f64);
            if let Some(price) = price {
                if price.is_finite() && price > 0.0 {
                    drew += usize::from(
                        try_draw(
                            writer,
                            user_id,
                            symbol,
                            crate::user_drawings::NewAgentDrawing {
                                kind: "hline".into(),
                                label: Some(label.into()),
                                points: vec![AgentPoint::at(now_ms, price)],
                                provenance: auto_provenance("detect_market_structure", None),
                            },
                            trace,
                        )
                        .await,
                    );
                }
            }
        }
    }

    drew
}

/// One number for the stand-aside narrative, or a dash when it is absent.
fn price_or_dash(value: Option<f64>) -> String {
    value.map_or_else(|| "none".into(), |v| format!("{v}"))
}

/// The never-empty ending: a stand-aside thesis rendered from the run's own
/// tool results.
///
/// The narrative says plainly that the model did not complete a structured
/// thesis, then reports what the detectors established, in their numbers.
/// `Bias::None` is the true direction of this answer — no validated trade was
/// produced — and `finalize` zeroes the levels for a stand-aside thesis, so a
/// consumer that skips the direction sees "no levels", not "levels at zero".
fn synthesize_stand_aside(
    symbol: &str,
    timeframe: &str,
    findings: &RunFindings,
    trace: Vec<ToolTrace>,
) -> TradeThesis {
    let mut lines: Vec<String> = vec![format!(
        "The model did not complete a structured thesis within the turn budget; \
         what follows is what the tools established for {symbol} on {timeframe}, \
         in their own numbers. No trade is recommended from this pass."
    )];

    if let Some(structure) = &findings.structure {
        let trend = structure
            .get("trend")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("unknown");
        let high = structure
            .get("swing_highs")
            .and_then(serde_json::Value::as_array)
            .and_then(|a| a.first())
            .and_then(serde_json::Value::as_f64);
        let low = structure
            .get("swing_lows")
            .and_then(serde_json::Value::as_array)
            .and_then(|a| a.first())
            .and_then(serde_json::Value::as_f64);
        lines.push(format!(
            "Structure: trend {trend}; latest swing high {}; latest swing low {}.",
            price_or_dash(high),
            price_or_dash(low),
        ));
    }

    if let Some(liquidity) = &findings.liquidity {
        let above = liquidity
            .get("nearest_above")
            .and_then(|l| l.get("price"))
            .and_then(serde_json::Value::as_f64);
        let below = liquidity
            .get("nearest_below")
            .and_then(|l| l.get("price"))
            .and_then(serde_json::Value::as_f64);
        lines.push(format!(
            "Liquidity: nearest buy-side level above {}, nearest sell-side level below {}.",
            price_or_dash(above),
            price_or_dash(below),
        ));
    }

    if let Some(patterns) = &findings.patterns {
        let matches: Vec<&serde_json::Value> = patterns
            .get("patterns")
            .and_then(serde_json::Value::as_array)
            .map(|a| a.iter().collect())
            .unwrap_or_default();
        if matches.is_empty() {
            lines.push("Patterns: no confirmed pattern formed on the swings.".into());
        } else {
            lines.push(format!("Patterns: {} detected.", matches.len()));
            for m in matches.iter().take(3) {
                let kind = m
                    .get("kind")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("pattern");
                let direction = m
                    .get("direction")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("neutral");
                let confidence = m
                    .get("confidence")
                    .and_then(serde_json::Value::as_f64)
                    .unwrap_or(0.0);
                let entry = m.get("entry_level").and_then(serde_json::Value::as_f64);
                let target = m.get("target").and_then(serde_json::Value::as_f64);
                let invalidation = m.get("invalidation").and_then(serde_json::Value::as_f64);
                let summary = m
                    .get("summary")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("");
                lines.push(format!(
                    "- {kind} ({direction}, confidence {confidence:.2}): entry {}, target {}, \
                     invalidation {}. {summary}",
                    price_or_dash(entry),
                    price_or_dash(target),
                    price_or_dash(invalidation),
                ));
            }
        }
    }

    if let Some(zones) = &findings.zones {
        let blocks: Vec<&serde_json::Value> = zones
            .get("order_blocks")
            .and_then(serde_json::Value::as_array)
            .map(|a| a.iter().collect())
            .unwrap_or_default();
        let fresh = blocks
            .iter()
            .filter(|b| {
                b.get("fresh")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false)
            })
            .count();
        if !blocks.is_empty() {
            lines.push(format!(
                "Zones: {} order block(s) on the window, {fresh} still fresh.",
                blocks.len()
            ));
            for b in blocks.iter().take(2) {
                let name = b
                    .get("name")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("zone");
                let top = b.get("top").and_then(serde_json::Value::as_f64);
                let bottom = b.get("bottom").and_then(serde_json::Value::as_f64);
                lines.push(format!(
                    "- {name} block: {} .. {}",
                    price_or_dash(bottom),
                    price_or_dash(top),
                ));
            }
        }
        let sr: Vec<&serde_json::Value> = zones
            .get("sr_zones")
            .and_then(serde_json::Value::as_array)
            .map(|a| a.iter().collect())
            .unwrap_or_default();
        for z in sr.iter().take(2) {
            let kind = z
                .get("kind")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("level");
            let touches = z
                .get("touches")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0);
            let top = z.get("top").and_then(serde_json::Value::as_f64);
            let bottom = z.get("bottom").and_then(serde_json::Value::as_f64);
            lines.push(format!(
                "- {kind} zone ({touches} touches): {} .. {}",
                price_or_dash(bottom),
                price_or_dash(top),
            ));
        }
    }

    if let Some(imbalance) = &findings.imbalance {
        if let Some(count) = imbalance.get("count").and_then(serde_json::Value::as_u64) {
            if count > 0 {
                lines.push(format!(
                    "Imbalance: {count} fair-value gap(s) on the window."
                ));
            }
        }
    }

    if !findings.has_any() {
        lines.push("No detector findings were gathered this run.".into());
    }

    TradeThesis {
        symbol: symbol.into(),
        timeframe: timeframe.into(),
        direction: crate::thesis::Bias::None,
        confidence_pct: 0.0,
        pending: false,
        wait_minutes: None,
        higher_timeframe_checks: Vec::new(),
        order_flow_checks: Vec::new(),
        entry: PriceZone::default(),
        stop: PriceZone::default(),
        target: PriceZone::default(),
        risk_reward: 0.0,
        analysis_gaps: Vec::new(),
        invalidation: "stand-aside: the run produced no structured thesis".into(),
        skill_used: None, // set by the caller, which holds the loaded skill
        historical_similar_setups: None,
        historical_win_rate: None,
        narrative: lines.join("\n"),
        provenance: trace,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::captures::ChartCaptureSource;
    use crate::chart_context::ChartScreenshot;
    use crate::llm_client::{ContentBlock, LlmResponse, ScriptedClient, StopReason, ToolChoice};
    use crate::tools::MarketDataSource;
    use analytics_core::types::{Candle, Trade};
    use analytics_core::Timeframe;
    use async_trait::async_trait;
    use std::collections::HashMap;

    /// Serves candles on every timeframe, counting back from a fixed "now".
    struct Fixture {
        now: i64,
    }

    impl Fixture {
        fn new() -> Self {
            Self {
                now: 1_700_000_000_000_000_000,
            }
        }
    }

    #[async_trait]
    impl MarketDataSource for Fixture {
        async fn candles(
            &self,
            symbol: &str,
            timeframe: Timeframe,
            from_ns: i64,
            to_ns: i64,
        ) -> Result<Vec<Candle>, AgentError> {
            let width = timeframe.nanos();
            let mut t = self.now - 400 * width;
            let mut i = 0_usize;
            let mut out = Vec::new();
            while t < to_ns {
                // A gentle uptrend so trend detection has something to say.
                let price = 100_000.0 + (i % 40) as f64 * 10.0;
                if t >= from_ns {
                    out.push(Candle {
                        symbol: symbol.into(),
                        timeframe,
                        open_time: t,
                        open: price,
                        high: price + 25.0,
                        low: price - 25.0,
                        close: price + 5.0,
                        volume: 100.0,
                        buy_volume: 60.0,
                        sell_volume: 40.0,
                    });
                }
                t += width;
                i += 1;
            }
            Ok(out)
        }

        async fn trades(
            &self,
            _symbol: &str,
            _from_ns: i64,
            _to_ns: i64,
        ) -> Result<Vec<Trade>, AgentError> {
            Ok(Vec::new())
        }

        async fn latest_candle_time(
            &self,
            _symbol: &str,
            timeframe: Timeframe,
        ) -> Result<Option<i64>, AgentError> {
            Ok(Some(timeframe.bucket_of(self.now)))
        }
    }

    /// Candles whose price level depends on the resolution being read: the
    /// daily and weekly live around 130_000, everything finer around 100_000.
    ///
    /// A source where every rung prices the same cannot tell a six-rung read
    /// from a one-rung read, because the grounding band it produces is
    /// identical either way. Separating the rungs by more than the band's
    /// generosity (25% above the highest price seen) is what makes a test
    /// against this source answer the question "which rungs did this run
    /// actually look at?".
    struct RungSeparated {
        now: i64,
    }

    impl RungSeparated {
        fn new() -> Self {
            Self {
                now: 1_700_000_000_000_000_000,
            }
        }
    }

    #[async_trait]
    impl MarketDataSource for RungSeparated {
        async fn candles(
            &self,
            symbol: &str,
            timeframe: Timeframe,
            from_ns: i64,
            to_ns: i64,
        ) -> Result<Vec<Candle>, AgentError> {
            let width = timeframe.nanos();
            let mut t = self.now - 400 * width;
            let mut i = 0_usize;
            let mut out = Vec::new();
            while t < to_ns {
                let base = if timeframe >= Timeframe::D1 {
                    130_000.0
                } else {
                    100_000.0
                };
                let price = base + (i % 40) as f64 * 10.0;
                if t >= from_ns {
                    out.push(Candle {
                        symbol: symbol.into(),
                        timeframe,
                        open_time: t,
                        open: price,
                        high: price + 25.0,
                        low: price - 25.0,
                        close: price + 5.0,
                        volume: 100.0,
                        buy_volume: 60.0,
                        sell_volume: 40.0,
                    });
                }
                t += width;
                i += 1;
            }
            Ok(out)
        }

        async fn trades(
            &self,
            _symbol: &str,
            _from_ns: i64,
            _to_ns: i64,
        ) -> Result<Vec<Trade>, AgentError> {
            Ok(Vec::new())
        }

        async fn latest_candle_time(
            &self,
            _symbol: &str,
            timeframe: Timeframe,
        ) -> Result<Option<i64>, AgentError> {
            Ok(Some(timeframe.bucket_of(self.now)))
        }
    }

    fn thesis_call(entry: f64, stop: f64, target: f64) -> LlmResponse {
        let input = json!({
            "symbol": "BTCUSDT", "timeframe": "5m", "direction": "long",
            "confidence_pct": 62.0,
            "entry": entry, "stop": stop, "target": target,
            "invalidation": "5m close below the swept low",
            "higher_timeframe_checks": [
                {"label": "1d trend", "status": "pass", "detail": "bullish", "source": "analyze_timeframe"},
                {"label": "environment", "status": "pass", "detail": "higher timeframe state is supportive, with lower-timeframe conflict noted", "source": "analyze_market_conclusion"},
                {"label": "location", "status": "unknown", "detail": "entry zone has not yet been reached", "source": "analyze_market_conclusion"},
                {"label": "market state discovery", "status": "unknown", "detail": "candle-derived state and session context unavailable for this example", "source": "analyze_market_conclusion"}
            ],
            "order_flow_checks": [
                {"label": "absorption", "status": "unknown", "detail": "no tick data", "source": "detect_absorption"},
                {"label": "confirmation", "status": "unknown", "detail": "trade-level order flow is unavailable", "source": "analyze_market_conclusion"}
            ],
        });
        LlmResponse {
            message: Message {
                role: crate::llm_client::Role::Assistant,
                content: vec![ContentBlock::ToolUse {
                    id: "t1".into(),
                    name: SUBMIT_THESIS.into(),
                    input,
                }],
            },
            stop_reason: StopReason::ToolUse,
            usage: Usage {
                input_tokens: Some(10),
                output_tokens: Some(20),
            },
        }
    }

    fn thesis_call_with_analysis_gap() -> LlmResponse {
        let mut response = thesis_call(100_100.0, 100_000.0, 100_400.0);
        let Some(ContentBlock::ToolUse { input, .. }) = response.message.content.first_mut() else {
            panic!("the scripted response must submit a thesis");
        };
        let input = input
            .as_object_mut()
            .expect("the thesis submission must be an object");
        input.remove("entry");
        input.remove("stop");
        input.remove("target");
        input["order_flow_checks"][1]["status"] = json!("pass");
        input.insert(
            "analysis_gaps".into(),
            json!([{
                "skill": "Custom impulse skill",
                "rule": "Enter only when the impulse score exceeds 80",
                "affected_check_labels": ["confirmation"],
                "missing_logic": "the impulse score calculation",
                "why_unavailable": "no available tool or attached indicator computes the score",
                "concept_indicator_request": "Define an indicator for the impulse score using trader-approved inputs and thresholds"
            }]),
        );
        response
    }

    fn agent(responses: Vec<LlmResponse>) -> Agent {
        Agent::new(
            Arc::new(ScriptedClient::new(responses)),
            SkillLibrary::new(),
            AgentConfig::default(),
        )
    }

    /// The system prompt the orchestrator actually sent.
    ///
    /// Asserting on this rather than on a prompt the test builds itself is the
    /// point: the failure worth catching is the orchestrator forgetting to pass
    /// the chart through, and a test that constructs the prompt directly would
    /// pass while the loop dropped the packet on the floor.
    fn system_prompt_of(llm: &Arc<ScriptedClient>) -> String {
        llm.requests()
            .into_iter()
            .next()
            .and_then(|request| request.system)
            .expect("the orchestrator must send a system prompt")
    }

    #[tokio::test]
    async fn a_question_produces_a_thesis_grounded_in_the_ladder() {
        let source = Fixture::new();
        let agent = agent(vec![thesis_call(100_100.0, 100_000.0, 100_400.0)]);

        let answer = agent
            .ask(&AskRequest::new("BTCUSDT", "find me a long setup"), &source)
            .await
            .unwrap();

        assert_eq!(answer.thesis.direction, crate::thesis::Bias::Long);
        assert_eq!(answer.turns, 1);
        // (100400-100100) / (100100-100000) == 3.0
        assert!(
            (answer.thesis.risk_reward - 3.0).abs() < 1e-6,
            "got {}",
            answer.thesis.risk_reward
        );
        // Provenance: the ladder was read before the model spoke.
        assert!(!answer.trace.is_empty());
        assert!(answer.trace.iter().all(|t| {
            t.tool == "analyze_timeframe"
                || crate::tools::is_core_evidence_tool(&t.tool)
                || t.tool == "prelude_timing"
                || t.tool == "evidence_summary"
        }));
        assert!(!answer.thesis.narrative.is_empty());
    }

    #[tokio::test]
    async fn an_unsupported_skill_calculation_returns_stand_aside_without_levels() {
        let source = Fixture::new();
        let agent = agent(vec![thesis_call_with_analysis_gap()]);

        let answer = agent
            .ask(
                &AskRequest::new("BTCUSDT", "apply my impulse skill"),
                &source,
            )
            .await
            .unwrap();

        assert_eq!(answer.turns, 1, "an explicit gap is a completed response");
        assert_eq!(answer.thesis.direction, crate::thesis::Bias::None);
        assert_eq!(answer.thesis.entry, PriceZone::default());
        assert_eq!(answer.thesis.stop, PriceZone::default());
        assert_eq!(answer.thesis.target, PriceZone::default());
        assert_eq!(answer.thesis.analysis_gaps.len(), 1);
        assert!(answer.thesis.narrative.contains("Analysis is blocked"));
        assert!(answer.thesis.narrative.contains("trader-approved inputs"));
        assert_eq!(
            answer.thesis.order_flow_checks[1].status,
            crate::thesis::CheckStatus::Unknown
        );
    }

    /// The user's resolution joins the ladder rather than replacing it.
    ///
    /// This is the whole point of the packet: a question asked while looking at
    /// the 5m chart must be answered with the 5m chart *in view*, but the
    /// higher-timeframe context is what makes the answer more than a zoomed-in
    /// guess. Dropping the ladder would trade one failure for another.
    #[tokio::test]
    async fn the_viewport_resolution_joins_the_ladder_and_does_not_replace_it() {
        let source = Fixture::new();
        let llm = Arc::new(ScriptedClient::new(vec![thesis_call(
            100_100.0, 100_000.0, 100_400.0,
        )]));
        let agent = Agent::new(llm.clone(), SkillLibrary::new(), AgentConfig::default());

        let chart = crate::chart_context::ChartContext {
            // Not in the default 1D/4H/1H/5M ladder.
            timeframe: Some(Timeframe::M15),
            ..Default::default()
        };

        agent
            .ask(
                &AskRequest::new("BTCUSDT", "what is this level?").with_chart(chart),
                &source,
            )
            .await
            .unwrap();

        let system = system_prompt_of(&llm);
        // The default ladder survived...
        for expected in ["1d", "4h", "1h", "5m"] {
            assert!(
                system.contains(expected),
                "the default ladder lost {expected} when the viewport was attached: {system}"
            );
        }
        // ...and the user's resolution was added to it, not substituted for it.
        assert!(
            system.contains("15m"),
            "the viewport resolution is missing from the ladder: {system}"
        );
        assert!(system.contains("research_lab.frame_reports[].advanced"));
        assert!(system.contains("research_lab.market_state_discovery"));
        assert!(system.contains("market state discovery"));
        assert!(system.contains("Staged market-opportunity research"));
        assert!(system.contains("effort with actual"));
        assert!(system.contains("explicit entry, stop and target price zones"));
        assert!(
            system.contains("What the user is looking at"),
            "the viewport section is missing: {system}"
        );
    }

    /// A chart-aware question tells the model what "this" means.
    #[tokio::test]
    async fn a_viewport_question_is_told_that_deictics_mean_the_viewport() {
        let source = Fixture::new();
        let llm = Arc::new(ScriptedClient::new(vec![thesis_call(
            100_100.0, 100_000.0, 100_400.0,
        )]));
        let agent = Agent::new(llm.clone(), SkillLibrary::new(), AgentConfig::default());

        let chart = crate::chart_context::ChartContext {
            timeframe: Some(Timeframe::H1),
            visible_from_ns: Some(1_788_739_200 * 1_000_000_000),
            visible_to_ns: Some((1_788_739_200 + 11 * 3600) * 1_000_000_000),
            drawings: vec![crate::chart_context::DrawnLevel {
                kind: "horizontal".into(),
                price: Some(112_500.0),
                label: Some("weekly open".into()),
            }],
            ..Default::default()
        };

        agent
            .ask(
                &AskRequest::new("BTCUSDT", "do we hold this?").with_chart(chart),
                &source,
            )
            .await
            .unwrap();

        let system = system_prompt_of(&llm);
        assert!(system.contains("2026-09-07T00:00:00Z"), "{system}");
        assert!(system.contains("112500.0000"), "{system}");
        assert!(system.contains("weekly open"), "{system}");
        assert!(
            system.contains("\"this\", \"here\", \"that level\""),
            "without this the model answers about the latest bar, which is the \
             bug the whole packet exists to fix: {system}"
        );
    }

    /// A request with no chart renders exactly the prompt it always did.
    ///
    /// The regression that would otherwise be invisible: an older client sends
    /// no `chart`, and if the empty packet still emitted a heading the model
    /// would read "What the user is looking at" with nothing under it -- and
    /// speculate about what was withheld.
    #[tokio::test]
    async fn a_request_without_a_chart_produces_an_unchanged_prompt() {
        let source = Fixture::new();
        let llm = Arc::new(ScriptedClient::new(vec![thesis_call(
            100_100.0, 100_000.0, 100_400.0,
        )]));
        let agent = Agent::new(llm.clone(), SkillLibrary::new(), AgentConfig::default());

        agent
            .ask(&AskRequest::new("BTCUSDT", "find me a long setup"), &source)
            .await
            .unwrap();

        let system = system_prompt_of(&llm);
        assert!(
            !system.contains("What the user is looking at"),
            "an absent chart must not leave a heading behind: {system}"
        );
        assert!(!system.contains("deictic"), "{system}");
    }

    /// A screenshot reaches the model as an image block, not as prose.
    ///
    /// Sending it as text would be the quiet failure: the request succeeds, the
    /// model is told a screenshot exists, and it never actually sees one -- so
    /// it answers as though the user had sent nothing and the user has no way to
    /// tell.
    #[tokio::test]
    async fn a_screenshot_is_sent_as_an_image_block_ahead_of_the_question() {
        let source = Fixture::new();
        let llm = Arc::new(ScriptedClient::new(vec![thesis_call(
            100_100.0, 100_000.0, 100_400.0,
        )]));
        let agent = Agent::new(llm.clone(), SkillLibrary::new(), AgentConfig::default());

        let chart = crate::chart_context::ChartContext {
            timeframe: Some(Timeframe::H1),
            screenshot: Some(crate::chart_context::ChartScreenshot {
                media_type: "image/png".into(),
                data: "iVBORw0KGgo=".into(),
                label: None,
            }),
            ..Default::default()
        };

        agent
            .ask(
                &AskRequest::new("BTCUSDT", "what do you see?").with_chart(chart),
                &source,
            )
            .await
            .unwrap();

        let request = llm.requests().into_iter().next().expect("a request");
        let first = request.messages.first().expect("a first user message");
        assert_eq!(first.content.len(), 2, "image plus text: {first:?}");
        match &first.content[0] {
            ContentBlock::Image { media_type, data } => {
                assert_eq!(media_type, "image/png");
                assert_eq!(data, "iVBORw0KGgo=");
            }
            other => panic!("the image must come first, got {other:?}"),
        }
        match &first.content[1] {
            ContentBlock::Text(text) => assert_eq!(text, "what do you see?"),
            other => panic!("the question must follow the image, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_run_reports_the_steps_it_took() {
        // The panel has nothing to draw without these, and a run that reported
        // nothing is indistinguishable from one that has hung -- which is the
        // difference between waiting and reloading.
        let source = Fixture::new();
        let agent = agent(vec![thesis_call(100_100.0, 100_000.0, 100_400.0)]);
        let progress = crate::progress::Collected::default();

        agent
            .ask_with_progress(
                &AskRequest::new("BTCUSDT", "find me a long setup"),
                &source,
                &progress,
            )
            .await
            .unwrap();

        let steps = progress.steps();
        // The ladder is read first, before the model is asked anything.
        assert!(
            matches!(
                steps.first(),
                Some(Progress::ReadingMarket { timeframes, .. }) if *timeframes > 0
            ),
            "{steps:?}"
        );
        // Reading the ladder takes a database round trip per timeframe, and
        // that pass is where the agent actually looks at the market -- the
        // model is handed the finished ladder, so it never asks for it again.
        // Each rung is therefore named as it is read, coarse to fine, which is
        // what puts the picture of each timeframe on the chart in turn.
        let rungs: Vec<&str> = steps
            .iter()
            .filter_map(|s| match s {
                Progress::ReviewFrame { timeframe, .. } => Some(timeframe.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(rungs, vec!["1d", "4h", "1h", "5m"], "{steps:?}");
        // Then the model is called, and the call is announced. The fixture
        // answers on its first turn, so that turn is an analysis turn.
        assert_eq!(
            steps.last(),
            Some(&Progress::Thinking {
                turn: 1,
                total: DEFAULT_MAX_TURNS + ANSWER_TURNS,
                answering: false,
            }),
            "{steps:?}"
        );
        // It answered without asking for a tool, because the ladder came from
        // the orchestrator -- so there is nothing else to report.
        assert!(
            !steps
                .iter()
                .any(|s| matches!(s, Progress::Tool { .. } | Progress::ToolDone { .. })),
            "{steps:?}"
        );
    }

    #[tokio::test]
    async fn a_tool_call_is_reported_with_how_it_went() {
        let source = Fixture::new();
        let agent = agent(vec![
            named_call("get_vwap"),
            thesis_call(100_100.0, 100_000.0, 100_400.0),
        ]);
        let progress = crate::progress::Collected::default();

        agent
            .ask_with_progress(
                &AskRequest::new("BTCUSDT", "find me a long setup"),
                &source,
                &progress,
            )
            .await
            .unwrap();

        let steps = progress.steps();
        let called = steps
            .iter()
            .position(|s| matches!(s, Progress::Tool { name } if name == "get_vwap"));
        let done = steps
            .iter()
            .position(|s| matches!(s, Progress::ToolDone { name, ok: true } if name == "get_vwap"));
        assert!(called.is_some() && done.is_some(), "{steps:?}");
        // Announced before it ran, and answered after -- the order is what lets
        // a panel show a tool as in-flight rather than only as finished.
        assert!(called < done, "{steps:?}");
    }

    #[tokio::test]
    async fn a_screen_command_is_relayed_as_it_is_issued() {
        // docs/47: `open_chart`'s command must reach the client over the
        // progress channel *during* the run -- queued to the end, the chart
        // would open after the answer about it.
        let source = Fixture::new();
        let agent = agent(vec![
            named_call("open_chart"),
            thesis_call(100_100.0, 100_000.0, 100_400.0),
        ]);
        let progress = crate::progress::Collected::default();

        agent
            .ask_with_progress(
                &AskRequest::new("BTCUSDT", "open the 5m chart and read it"),
                &source,
                &progress,
            )
            .await
            .unwrap();

        let steps = progress.steps();
        let command = steps.iter().find_map(|s| match s {
            Progress::UiCommand {
                action,
                symbol,
                timeframe,
                ..
            } => Some((action.clone(), symbol.clone(), timeframe.clone())),
            _ => None,
        });
        let (action, symbol, timeframe) =
            command.unwrap_or_else(|| panic!("no ui_command was relayed: {steps:?}"));
        assert_eq!(action, "open_chart");
        assert_eq!(symbol.as_deref(), Some("BTCUSDT"));
        assert_eq!(timeframe.as_deref(), Some("5m"));
    }

    #[tokio::test]
    async fn a_tool_that_failed_is_reported_as_having_failed() {
        let source = Fixture::new();
        // A tool the registry does not have. A failure the model can read is
        // information rather than an abort, so the run continues -- but the
        // panel must not show a step that quietly succeeded.
        let agent = agent(vec![
            named_call("no_such_tool"),
            thesis_call(100_100.0, 100_000.0, 100_400.0),
        ]);
        let progress = crate::progress::Collected::default();

        agent
            .ask_with_progress(
                &AskRequest::new("BTCUSDT", "find me a long setup"),
                &source,
                &progress,
            )
            .await
            .unwrap();

        let steps = progress.steps();
        assert!(
            steps.iter().any(
                |s| matches!(s, Progress::ToolDone { name, ok: false } if name == "no_such_tool")
            ),
            "{steps:?}"
        );
    }

    /// A level the shell shows on the user's chart is a level the run may cite.
    ///
    /// `ChartContext::render` prints the visible price axis and the user's own
    /// drawn marks at the model as facts about the chart they are looking at, so
    /// a band built from the data window alone refuses numbers the shell
    /// displayed a moment earlier. The live failure this closes quoted a weekly
    /// low as `entry.low` and was rejected for lying under a single-rung ladder.
    #[tokio::test]
    async fn a_level_shown_on_the_users_chart_is_ground() {
        let source = Fixture::new();
        // Repeated because a rejected thesis is handed back for correction: the
        // run has to survive every attempt for `expect` below to mean
        // "the level was accepted", not "the loop stopped early".
        let agent = agent(vec![
            thesis_call(60_000.0, 59_000.0, 62_000.0);
            DEFAULT_MAX_TURNS + ANSWER_TURNS
        ]);
        let chart = crate::chart_context::ChartContext {
            price_low: Some(60_000.0),
            price_high: Some(81_000.0),
            ..Default::default()
        };

        let answer = agent
            .ask(
                &AskRequest::new("BTCUSDT", "can I bid this weekly low?").with_chart(chart),
                &source,
            )
            .await
            .expect("a level the chart shows is a level the run may cite");

        assert_eq!(answer.thesis.direction, crate::thesis::Bias::Long);
        assert_eq!(answer.thesis.entry.low, 60_000.0);
    }

    /// A thesis the run cannot ground is still not a reason to go silent.
    ///
    /// The levels are withheld -- that is what grounding is for -- but the run's
    /// read is not, and a validator string is not an answer. Same posture as the
    /// marked-review duty on the last turn: the record says what could not be
    /// confirmed instead of the run saying nothing at all.
    #[tokio::test]
    async fn a_thesis_citing_prices_no_tool_reported_is_withheld_not_lost() {
        let source = Fixture::new();
        // 250_000 is nowhere near the 100k-ish fixture. Repeated because a
        // rejected thesis is now handed back for correction -- so the bad level
        // has to survive every attempt for the last turn to be reached.
        let agent = agent(vec![
            thesis_call(250_000.0, 249_000.0, 253_000.0);
            DEFAULT_MAX_TURNS + ANSWER_TURNS
        ]);

        let answer = agent
            .ask(&AskRequest::new("BTCUSDT", "long setup"), &source)
            .await
            .expect("a run never ends on a validator error");

        assert!(
            !answer.thesis.direction.is_directional(),
            "an ungroundable plan must not be published as a plan: {:?}",
            answer.thesis.direction
        );
        assert_eq!(answer.thesis.entry, PriceZone::default());
        assert_eq!(answer.thesis.risk_reward, 0.0);
        assert!(
            answer.thesis.narrative.contains("250000"),
            "the refused level has to be named, not quietly dropped: {}",
            answer.thesis.narrative
        );
        assert!(
            answer.trace.iter().any(|row| row.tool == SUBMIT_THESIS
                && row.result.get("accepted").is_some_and(|v| v == false)),
            "the provenance must record the withheld plan: {:?}",
            answer.trace
        );
    }

    fn named_call(name: &str) -> LlmResponse {
        LlmResponse {
            message: Message {
                role: crate::llm_client::Role::Assistant,
                content: vec![ContentBlock::ToolUse {
                    id: "c1".into(),
                    name: name.into(),
                    input: json!({"symbol": "BTCUSDT", "timeframe": "5m"}),
                }],
            },
            stop_reason: StopReason::ToolUse,
            usage: Usage::default(),
        }
    }

    #[tokio::test]
    async fn the_answer_turns_cannot_be_spent_on_more_data() {
        // The bug, seen live: on the turn reserved for the answer the model
        // called `detect_liquidity` out of habit, and the registry happily ran
        // it -- so the reserved turn produced data instead of a thesis and the
        // question failed. Announcing only `submit_thesis` did not stop it;
        // refusing the call does.
        let source = Fixture::new();
        // Exploration turns say nothing, so the only data call in the script
        // is the one that must be refused.
        let mut responses = Vec::new();
        for _ in 0..DEFAULT_MAX_TURNS {
            responses.push(LlmResponse {
                message: Message {
                    role: crate::llm_client::Role::Assistant,
                    content: vec![ContentBlock::Text("thinking".into())],
                },
                stop_reason: StopReason::EndTurn,
                usage: Usage::default(),
            });
        }
        responses.push(named_call("detect_liquidity")); // the refused one
        responses.push(thesis_call(100_100.0, 100_000.0, 100_400.0));

        let agent = agent(responses);
        let answer = agent
            .ask(&AskRequest::new("BTCUSDT", "long setup"), &source)
            .await
            .unwrap();

        assert_eq!(answer.turns, DEFAULT_MAX_TURNS + 2);
        // The refused call must not have reached the tools, or the turn was
        // spent on data after all.
        assert!(
            !answer.trace.iter().any(|t| t.tool == "detect_liquidity"),
            "the answer phase ran a data tool: {:?}",
            answer.trace.iter().map(|t| &t.tool).collect::<Vec<_>>()
        );
    }

    /// A turn that comes back as words instead of a call.
    fn prose(text: &str) -> LlmResponse {
        LlmResponse {
            message: Message {
                role: crate::llm_client::Role::Assistant,
                content: vec![ContentBlock::Text(text.into())],
            },
            stop_reason: StopReason::EndTurn,
            usage: Usage::default(),
        }
    }

    /// The live failure that stranded a whole lesson: the model wrote
    /// `[submit_thesis(...)]` as prose for five turns running, so nothing was
    /// drawn, nothing was photographed back, and the answer phase inherited a
    /// conversation full of numbers no tool had reported. The nudge asked it to
    /// call the tool while the wire still left the choice open, and asking is
    /// what had already failed. Once a turn comes back with no call the next
    /// turn makes the choice mandatory -- the same `ToolChoice::Any` the answer
    /// phase uses, and which this same model obeyed on the very next run.
    #[tokio::test]
    async fn a_prose_turn_makes_the_next_turn_choose_a_tool() {
        let source = Fixture::new();
        let llm = Arc::new(ScriptedClient::new(vec![
            prose("[submit_thesis(symbol='BTCUSDT', direction='long')]"),
            read_call("r1"),
            thesis_call(100_100.0, 100_000.0, 100_400.0),
        ]));
        let agent = Agent::new(llm.clone(), SkillLibrary::new(), AgentConfig::default());

        agent
            .ask(&AskRequest::new("BTCUSDT", "long setup"), &source)
            .await
            .expect("a prose turn must not cost the run its thesis");

        let requests = llm.requests();
        assert_eq!(
            requests[0].tool_choice, None,
            "a first turn that has shown nothing keeps the choice open"
        );
        assert!(
            matches!(requests[1].tool_choice, Some(ToolChoice::Any)),
            "after a prose turn the next turn must force a call: {:?}",
            requests[1].tool_choice
        );
        assert!(
            matches!(requests[2].tool_choice, Some(ToolChoice::Any)),
            "the model has shown it writes calls as text, so the rest of the \
             analysis phase stays forced: {:?}",
            requests[2].tool_choice
        );
    }

    /// The nudge that follows a prose turn must match the phase it is in.
    /// Telling an unfinished lesson to "answer by calling submit_thesis" is how
    /// a run that owed drawings and a second look spent five turns trying to
    /// submit instead: the correction named the wrong next action.
    #[tokio::test]
    async fn a_prose_analysis_turn_is_told_to_call_a_tool_not_to_submit() {
        let source = Fixture::new();
        let llm = Arc::new(ScriptedClient::new(vec![
            prose("## Step 1: Analyze the Timeframes"),
            read_call("r1"),
            thesis_call(100_100.0, 100_000.0, 100_400.0),
        ]));
        let agent = Agent::new(llm.clone(), SkillLibrary::new(), AgentConfig::default());

        agent
            .ask(&AskRequest::new("BTCUSDT", "teach me this chart"), &source)
            .await
            .expect("the run still answers");

        let requests = llm.requests();
        let history = serde_json::to_string(&requests[1].messages).unwrap_or_default();
        assert!(
            history.contains("written as text"),
            "the correction must say why the prose did nothing: {history}"
        );
        assert!(
            !history.contains("Answer by calling submit_thesis"),
            "an analysis turn is not the answer phase; the nudge must not send \
             the model to submit early: {history}"
        );
    }

    /// The answer phase keeps its own correction: there, submitting *is* the
    /// next action, and the two reserved turns exist to land it.
    #[tokio::test]
    async fn a_prose_answer_turn_is_still_told_to_submit() {
        let source = Fixture::new();
        let mut responses: Vec<LlmResponse> = (0..DEFAULT_MAX_TURNS)
            .map(|i| read_call(&format!("r{i}")))
            .collect();
        responses.push(prose("Here is the plan in words."));
        responses.push(thesis_call(100_100.0, 100_000.0, 100_400.0));
        let llm = Arc::new(ScriptedClient::new(responses));
        let agent = Agent::new(llm.clone(), SkillLibrary::new(), AgentConfig::default());

        agent
            .ask(&AskRequest::new("BTCUSDT", "long setup"), &source)
            .await
            .expect("the reserved turns land the thesis");

        let requests = llm.requests();
        let history =
            serde_json::to_string(&requests[DEFAULT_MAX_TURNS + 1].messages).unwrap_or_default();
        assert!(
            history.contains("Answer by calling submit_thesis"),
            "the answer phase's correction names the thesis: {history}"
        );
    }

    #[tokio::test]
    async fn a_rejected_thesis_is_handed_back_for_correction() {
        let source = Fixture::new();
        // First attempt cites a level no tool reported; the model is told
        // exactly why and fixes it on the second.
        let agent = agent(vec![
            thesis_call(250_000.0, 249_000.0, 253_000.0),
            thesis_call(100_100.0, 100_000.0, 100_400.0),
        ]);

        let answer = agent
            .ask(&AskRequest::new("BTCUSDT", "long setup"), &source)
            .await
            .unwrap();

        assert_eq!(answer.turns, 2, "the correction should be a second turn");
        assert!(
            (answer.thesis.risk_reward - 3.0).abs() < 1e-6,
            "got {}",
            answer.thesis.risk_reward
        );
    }

    #[tokio::test]
    async fn a_model_that_only_writes_prose_still_yields_an_answer() {
        // The never-empty ending: a model that never submits used to end the
        // run with an error after a minute of waiting. Now the answer is a
        // stand-aside thesis -- the true direction of a run with no validated
        // trade -- whose narrative says the model did not complete one.
        let source = Fixture::new();
        let prose = LlmResponse {
            message: Message {
                role: crate::llm_client::Role::Assistant,
                content: vec![ContentBlock::Text("BTC looks bullish.".into())],
            },
            stop_reason: StopReason::EndTurn,
            usage: Usage::default(),
        };
        let agent = agent(vec![prose; 8]);

        let answer = agent
            .ask(&AskRequest::new("BTCUSDT", "long setup"), &source)
            .await
            .expect("the ending synthesizes a stand-aside thesis");
        assert_eq!(answer.thesis.direction, crate::thesis::Bias::None);
        assert!(
            answer.thesis.narrative.contains("did not complete"),
            "the narrative must say what happened: {}",
            answer.thesis.narrative
        );
    }

    #[tokio::test]
    async fn concept_registry_evidence_reaches_the_model_prompt() {
        // The gateway builds citable SMC lines from the watcher lane. This
        // guards the other half: the orchestrator must place them ahead of
        // the question, not just carry them on AskRequest and drop them.
        let source = Fixture::new();
        let prose = LlmResponse {
            message: Message {
                role: crate::llm_client::Role::Assistant,
                content: vec![ContentBlock::Text("Noted.".into())],
            },
            stop_reason: StopReason::EndTurn,
            usage: Usage::default(),
        };
        let llm = Arc::new(ScriptedClient::new(vec![prose; 8]));
        let agent = Agent::new(llm.clone(), SkillLibrary::new(), AgentConfig::default());
        let line = "[smc.bos v1] bullish bos at 123.45 -- confirmed";
        let request = AskRequest::new("BTCUSDT", "what do you see?")
            .with_concept_evidence(vec![line.to_string()]);
        agent
            .ask(&request, &source)
            .await
            .expect("the ending synthesizes an answer");

        let reached = llm.requests().first().is_some_and(|request| {
            request.messages.iter().any(|message| {
                message.content.iter().any(|block| match block {
                    ContentBlock::Text(text) => text.contains(line),
                    _ => false,
                })
            })
        });
        assert!(
            reached,
            "concept evidence never reached the model's messages"
        );
    }

    #[test]
    fn thesis_requires_a_successful_master_conclusion_with_all_analysis_lanes() {
        let concepts_only = vec![ToolTrace {
            tool: "analyze_concepts_multiscale".into(),
            args: json!({}),
            result: json!({"cross_frame": {}}),
        }];
        assert!(!has_successful_market_conclusion(&concepts_only));

        let failed_master = vec![ToolTrace {
            tool: "analyze_market_conclusion".into(),
            args: json!({}),
            result: json!({"error": "market data unavailable"}),
        }];
        assert!(!has_successful_market_conclusion(&failed_master));

        let complete_master = vec![ToolTrace {
            tool: "analyze_market_conclusion".into(),
            args: json!({}),
            result: json!({
                "conclusion": {
                    "summary": "mixed",
                    "status": "mixed",
                    "concept_alignment": "mixed",
                    "structure_alignment": "aligns",
                    "markov_alignment": "aligns",
                    "pattern_alignment": "aligns",
                    "liquidity_alignment": "no_directional_context",
                    "order_flow_alignment": "no_directional_context",
                },
                "indicator_concepts": {"status": "mixed"},
                "indicator_heatmap": {"frames": []},
                "markov_analysis": {"status": "available"},
                "market_state_frames": [],
                "research_lab": {
                    "frame_reports": [{"advanced": {}}],
                    "cross_scale_dependencies": [],
                    "cross_scale_advanced": {},
                    "market_state_discovery": {"frames": []},
                },
                "opportunity_unification": {"status": "available"},
                "kronos_forecast": {"status": "not_requested"},
                "top_down_specialists": {
                    "patterns": {"frames": []},
                    "zones": [],
                    "liquidity": {"frames": []},
                    "order_flow": {"frames": []},
                },
                "structure_context": null,
            }),
        }];
        assert!(has_successful_market_conclusion(&complete_master));

        let mut missing_advanced = complete_master.clone();
        missing_advanced[0].result["research_lab"]["frame_reports"][0]
            .as_object_mut()
            .unwrap()
            .remove("advanced");
        assert!(!has_successful_market_conclusion(&missing_advanced));

        let mut missing_state_discovery = complete_master.clone();
        missing_state_discovery[0].result["research_lab"]
            .as_object_mut()
            .unwrap()
            .remove("market_state_discovery");
        assert!(!has_successful_market_conclusion(&missing_state_discovery));
    }

    #[test]
    fn thesis_must_include_grounded_staged_market_research_checks() {
        let response = thesis_call(100_100.0, 100_000.0, 100_400.0);
        let ContentBlock::ToolUse { input, .. } = &response.message.content[0] else {
            panic!("fixture should submit a thesis");
        };
        let thesis = parse_thesis(input).unwrap();
        assert!(has_staged_market_research_checks(&thesis));

        let mut missing_check = thesis.clone();
        missing_check
            .higher_timeframe_checks
            .retain(|check| !check.label.contains("location"));
        assert!(!has_staged_market_research_checks(&missing_check));

        let mut ungrounded_confirmation = thesis.clone();
        ungrounded_confirmation.order_flow_checks[1].source = "detect_absorption".into();
        assert!(!has_staged_market_research_checks(&ungrounded_confirmation));

        let mut unknown_is_not_confirmation = thesis;
        unknown_is_not_confirmation.order_flow_checks[1]
            .detail
            .clear();
        assert!(!has_staged_market_research_checks(
            &unknown_is_not_confirmation
        ));
    }

    #[tokio::test]
    async fn a_data_tool_call_is_executed_and_recorded_before_the_thesis() {
        use crate::llm_client::Role;

        let source = Fixture::new();
        let first = LlmResponse {
            message: Message {
                role: Role::Assistant,
                content: vec![ContentBlock::ToolUse {
                    id: "c1".into(),
                    name: "get_vwap".into(),
                    input: json!({"symbol": "BTCUSDT", "timeframe": "5m"}),
                }],
            },
            stop_reason: StopReason::ToolUse,
            usage: Usage::default(),
        };
        let agent = agent(vec![first, thesis_call(100_100.0, 100_000.0, 100_400.0)]);

        let answer = agent
            .ask(&AskRequest::new("BTCUSDT", "long setup"), &source)
            .await
            .unwrap();

        assert!(answer.trace.iter().any(|t| t.tool == "get_vwap"));
        assert!(answer
            .trace
            .iter()
            .any(|t| t.tool == "analyze_market_conclusion"));
        assert!(!answer
            .trace
            .iter()
            .any(|t| t.tool == "fit_hierarchical_hmm"));
        assert_eq!(answer.turns, 2);
    }

    #[tokio::test]
    async fn a_failing_tool_does_not_kill_the_turn() {
        use crate::llm_client::Role;

        let source = Fixture::new();
        let bad = LlmResponse {
            message: Message {
                role: Role::Assistant,
                content: vec![ContentBlock::ToolUse {
                    id: "c1".into(),
                    name: "analyze_timeframe".into(),
                    input: json!({"symbol": "BTCUSDT", "timeframe": "nonsense"}),
                }],
            },
            stop_reason: StopReason::ToolUse,
            usage: Usage::default(),
        };
        let agent = agent(vec![bad, thesis_call(100_100.0, 100_000.0, 100_400.0)]);

        let answer = agent
            .ask(&AskRequest::new("BTCUSDT", "long setup"), &source)
            .await
            .unwrap();
        assert_eq!(answer.turns, 2);
    }

    const VALID_YAML: &str = r#"
name: "VWAP reclaim"
version: "1.0"
kind: strategy
market: "BTCUSDT"
timeframes:
  entry: "5m"
entry:
  all_of:
    - timeframe: entry
      condition: "close_above(vwap)"
risk:
  max_risk_pct: 1.0
  stop: below_swing_low
invalidation:
  - timeframe: entry
    condition: "close_below(vwap)"
"#;

    fn draft(yaml: &str) -> LlmResponse {
        LlmResponse {
            message: Message {
                role: crate::llm_client::Role::Assistant,
                content: vec![ContentBlock::ToolUse {
                    id: "d1".into(),
                    name: DRAFT_STRATEGY.into(),
                    input: json!({"yaml": yaml}),
                }],
            },
            stop_reason: StopReason::ToolUse,
            usage: Usage::default(),
        }
    }

    #[tokio::test]
    async fn a_valid_first_draft_is_returned_after_one_attempt() {
        let agent = agent(vec![draft(VALID_YAML)]);
        let out = agent
            .generate_strategy(&StrategyRequest::new(
                "buy when price reclaims vwap",
                "BTCUSDT",
                "5m",
            ))
            .await
            .unwrap();
        assert_eq!(out.attempts, 1);
        assert!(out.repaired_errors.is_empty());
        assert_eq!(out.document().market, "BTCUSDT");
    }

    #[tokio::test]
    async fn a_review_sends_the_source_and_image_and_returns_the_prose() {
        let review = r#"1. Bands render correctly. 2. No trendline. 3. Set shape: trendline."#;
        let llm = Arc::new(ScriptedClient::new(vec![LlmResponse {
            message: Message {
                role: crate::llm_client::Role::Assistant,
                content: vec![ContentBlock::Text(review.into())],
            },
            stop_reason: StopReason::EndTurn,
            usage: Usage::default(),
        }]));
        let agent = Agent::new(llm.clone(), SkillLibrary::new(), AgentConfig::default());
        let answer = agent
            .review_document(&ReviewRequest {
                document_source: "name: \"T\"".into(),
                original_request: Some("draw the trendline".into()),
                preview_note: "no bands fired".into(),
                images: vec![crate::chart_context::ChartScreenshot {
                    media_type: "image/png".into(),
                    data: "aGk=".into(),
                    label: Some("chart".into()),
                }],
            })
            .await
            .unwrap();
        assert_eq!(answer, review);
        let sent = llm.requests().into_iter().next().expect("a request");
        assert!(sent.tools.is_empty(), "a review calls no tools");
        let first = sent.messages.first().expect("one user message");
        // Image first, source second, note last -- the ordering rule the other
        // image-bearing paths keep.
        assert!(matches!(
            first.content.first(),
            Some(ContentBlock::Image { .. })
        ));
        let text = first
            .content
            .iter()
            .filter_map(|b| match b {
                ContentBlock::Text(t) => Some(t.clone()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("name: \"T\""));
        assert!(text.contains("no bands fired"));
    }

    #[tokio::test]
    async fn an_edit_request_carries_the_current_document_and_edit_prompt() {
        let llm = Arc::new(ScriptedClient::new(vec![draft(VALID_YAML)]));
        let agent = Agent::new(llm.clone(), SkillLibrary::new(), AgentConfig::default());
        let request = StrategyRequest::new("tighten the entry window", "BTCUSDT", "5m")
            .with_base_document("name: \"Existing\"\nversion: \"1.0\"\n");
        agent.generate_strategy(&request).await.unwrap();

        let sent = llm.requests().into_iter().next().expect("a request");
        let user_text = sent
            .messages
            .first()
            .map(|m| {
                m.content
                    .iter()
                    .find_map(|block| match block {
                        ContentBlock::Text(text) => Some(text.clone()),
                        _ => None,
                    })
                    .unwrap_or_default()
            })
            .unwrap_or_default();
        assert!(
            user_text.contains("## Current document source"),
            "the base source must ride the first user message: {user_text}"
        );
        assert!(user_text.contains("name: \"Existing\""));
        assert!(user_text.contains("## Requested change"));
        let system = sent.system.expect("a system prompt");
        assert!(
            system.contains("## Editing an existing document"),
            "edit mode is announced only when there is something to edit"
        );
    }

    #[tokio::test]
    async fn an_invalid_first_draft_is_corrected_on_retry() {
        // First draft: risk above the ceiling and an empty invalidation.
        let bad = r#"
name: "Too risky"
version: "1.0"
kind: strategy
market: "BTCUSDT"
timeframes:
  entry: "5m"
entry:
  all_of:
    - timeframe: entry
      condition: "close_above(vwap)"
risk:
  max_risk_pct: 40.0
  stop: below_swing_low
invalidation: []
"#;
        let agent = agent(vec![draft(bad), draft(VALID_YAML)]);
        let out = agent
            .generate_strategy(&StrategyRequest::new("x", "BTCUSDT", "5m"))
            .await
            .unwrap();

        assert_eq!(out.attempts, 2);
        assert_eq!(out.repaired_errors.len(), 1);
        assert!(out.repaired_errors[0].contains("max_risk_pct"));
    }

    #[tokio::test]
    async fn a_kind_indicator_draft_is_sent_back() {
        // The studio flipped indicators to pine-lite code; the document
        // generator must never produce a `kind: indicator` concept document.
        // The refusal rides the same correction channel as a validation
        // error, so the next attempt drafts a strategy instead. The fixture
        // is a VALID indicator document -- no entry/risk/invalidation -- so
        // it clears the DSL validator and meets this layer's own refusal.
        let indicator = r#"
name: "Gap detector"
version: "1.0"
kind: indicator
market: "BTCUSDT"
timeframes:
  entry: "5m"
"#;

        let agent = agent(vec![draft(indicator), draft(VALID_YAML)]);
        let out = agent
            .generate_strategy(&StrategyRequest::new("x", "BTCUSDT", "5m"))
            .await
            .unwrap();

        assert_eq!(out.attempts, 2);
        assert!(
            out.repaired_errors[0].contains("kind: indicator"),
            "got {:?}",
            out.repaired_errors
        );
        assert_eq!(out.document().kind, strategy_dsl::DocumentKind::Strategy);
    }

    #[tokio::test]
    async fn a_draft_for_the_wrong_timeframe_is_sent_back() {
        // Valid, and not what was asked for: a live draft answered a request
        // for 5m with `entry: 15m`. `strategy-dsl` has no opinion on that, so
        // this layer has to.
        let wrong_tf = VALID_YAML.replace("entry: \"5m\"", "entry: \"15m\"");
        assert_ne!(wrong_tf, VALID_YAML, "the fixture must actually differ");

        let agent = agent(vec![draft(&wrong_tf), draft(VALID_YAML)]);
        let out = agent
            .generate_strategy(&StrategyRequest::new("x", "BTCUSDT", "5m"))
            .await
            .unwrap();

        assert_eq!(out.attempts, 2);
        assert!(
            out.repaired_errors[0].contains("timeframes.entry"),
            "got {:?}",
            out.repaired_errors
        );
        assert_eq!(
            out.document().timeframes.get("entry").unwrap().to_string(),
            "5m"
        );
    }

    #[tokio::test]
    async fn a_document_that_never_validates_reports_the_last_specific_error() {
        let bad = r#"
name: "Broken"
version: "1.0"
kind: strategy
market: "BTCUSDT"
timeframes:
  entry: "5m"
entry:
  all_of: []
risk:
  max_risk_pct: 40.0
  stop: below_swing_low
invalidation: []
"#;
        let agent = agent(vec![draft(bad), draft(bad), draft(bad)]);
        let err = agent
            .generate_strategy(&StrategyRequest::new("x", "BTCUSDT", "5m"))
            .await
            .unwrap_err();

        assert!(
            matches!(err, AgentError::InvalidStrategyDocument(_)),
            "got {err}"
        );
        // The surfaced error names the offending field, not "invalid document".
        assert!(err.to_string().contains("max_risk_pct"), "got {err}");
    }

    #[test]
    fn stop_examples_still_deserialize() {
        // Guards the prompt's stop list against drift from `strategy-dsl`.
        // This caught the parameterized stops being listed as bare words.
        for example in STOP_EXAMPLES {
            let parsed = serde_yaml::from_str::<strategy_dsl::StopSpec>(example);
            assert!(
                parsed.is_ok(),
                "`{example}` is no longer a valid stop: {parsed:?}"
            );
        }
    }

    #[test]
    fn the_shape_the_prompt_shows_actually_validates() {
        // The prompt tells the model to copy this. If it does not validate,
        // the model copies a broken document and then has to guess how to fix
        // errors the prompt itself produced.
        let doc = STRATEGY_SHAPE_TEMPLATE
            .replace("{market}", "BTCUSDT")
            .replace("{entry_timeframe}", "5m");
        match strategy_dsl::parse_and_validate(&doc) {
            Ok(_) => {}
            Err(err) => panic!("the prompt's own shape no longer validates:\n{doc}\n{err}"),
        }
    }

    #[test]
    fn the_prompt_warns_about_the_mistake_the_model_actually_makes() {
        // A live generation put `value:` inside an `all_of` entry -- copied
        // from `risk.take_profit`. Naming it beats hoping.
        let prompt = strategy_system_prompt("BTCUSDT", "5m", None, false, &[]);
        assert!(
            prompt.contains("no `value` here"),
            "prompt does not warn about `value` in conditions"
        );
    }

    #[test]
    fn the_strategy_prompt_lists_the_real_vocabulary() {
        let prompt = strategy_system_prompt("BTCUSDT", "5m", None, false, &[]);
        for func in strategy_dsl::ALL_FUNCS {
            assert!(
                prompt.contains(func.name()),
                "prompt is missing `{}`",
                func.name()
            );
        }
        for field in strategy_dsl::ALL_FIELDS {
            assert!(
                prompt.contains(field.name()),
                "prompt is missing `{}`",
                field.name()
            );
        }
        assert!(
            prompt.contains("5.0") || prompt.contains("5"),
            "risk ceiling"
        );
    }

    #[test]
    fn the_concept_example_the_prompt_shows_actually_validates() {
        // The same argument as `the_shape_the_prompt_shows_actually_validates`,
        // and it matters more here. The concept block is the one part of the
        // language a model has no prior for -- it has never seen this DSL -- so
        // it copies the example character for character. If the example is
        // wrong the model cannot recover, because it has nothing to correct
        // *toward*.
        let doc = CONCEPT_EXAMPLE
            .replace("{market}", "BTCUSDT")
            .replace("{entry_timeframe}", "5m");
        let validated = strategy_dsl::parse_and_validate(&doc).unwrap_or_else(|err| {
            panic!("the prompt's own concept example no longer validates:\n{doc}\n{err}")
        });

        // And non-vacuously: a document with no `concepts:` block would sail
        // through the check above while teaching the model nothing. The example
        // has to actually declare the concept its conditions read.
        assert_eq!(
            validated.document().concepts.len(),
            1,
            "the example must declare a concept, or validating it proves nothing"
        );
        assert_eq!(validated.document().concepts[0].name, "gap");
        assert!(
            doc.contains("concepts.gap."),
            "the example must read the concept it declares:\n{doc}"
        );
    }

    #[test]
    fn the_prompt_describes_the_whole_concept_language() {
        // Rendered from the enums, so this is really a check that nothing was
        // left out of the rendering. A part the model is never told about is a
        // part it will never write, and that failure is silent: documents keep
        // validating, they just never use the language.
        let prompt = strategy_system_prompt("BTCUSDT", "5m", None, false, &[]);

        for part in ConceptPart::ALL {
            assert!(
                prompt.contains(part.name()),
                "prompt is missing concept part `{}`",
                part.name()
            );
            assert!(
                prompt.contains(part.description()),
                "prompt does not say what `{}` reads",
                part.name()
            );
        }

        // Exact lists rather than word-by-word containment: `close` and `below`
        // appear all over this prompt for other reasons, so `contains("close")`
        // would pass on a prompt that never mentioned selectors at all.
        let selectors = analytics_core::concepts::Selector::NAMES.join(", ");
        assert!(
            prompt.contains(&selectors),
            "prompt does not list the concept selectors: {selectors}"
        );
        let ops = analytics_core::concepts::Compare::ALL
            .iter()
            .map(|op| op.name())
            .collect::<Vec<_>>()
            .join(", ");
        assert!(
            prompt.contains(&ops),
            "prompt does not list the comparison ops: {ops}"
        );
        assert!(
            prompt.contains(&format!(
                "{}..={}",
                analytics_core::concepts::MIN_WINDOW,
                analytics_core::concepts::MAX_WINDOW
            )),
            "prompt does not give the window bounds"
        );

        // Both halves of the language, not just one. Listing the parts without
        // showing how to declare a concept would leave the model able to read a
        // measurement it has no way to create -- and listing the block without
        // the reference syntax leaves it with a definition it never uses.
        assert!(
            prompt.contains("concepts:"),
            "the prompt never shows a concepts block"
        );
        assert!(
            prompt.contains("concepts.<name>."),
            "the prompt never shows how a condition reads a concept"
        );
    }

    #[test]
    fn usage_accumulates_across_calls() {
        let a = Usage {
            input_tokens: Some(1),
            output_tokens: None,
        };
        let b = Usage {
            input_tokens: Some(2),
            output_tokens: Some(3),
        };
        let sum = a + b;
        assert_eq!(sum.input_tokens, Some(3));
        assert_eq!(sum.output_tokens, Some(3));
    }

    // -- capability-aware selection (docs/40) --------------------------------

    /// A Deriv-*like* scope: the registry knows the provider, but the symbol
    /// class serves no data at all — so anything requiring candles or trades
    /// refuses statically, by name. (A live-tape venue would still resolve
    /// `available` statically; the refusal case is a class with no data.)
    fn deriv_like_view() -> crate::capability_view::CapabilityView {
        use capabilities::profile::{ClassProfile, ProviderDataProfile};
        use capabilities::{Provider, SymbolClass};
        let profile = ProviderDataProfile::new(Provider::Bybit)
            .with_class(SymbolClass::SyntheticIndex, ClassProfile::new());
        crate::capability_view::CapabilityView::new(
            Arc::new(capabilities::Registry::new(
                capabilities::descriptor::STANDARD,
                vec![profile],
            )),
            Provider::Bybit,
            SymbolClass::SyntheticIndex,
        )
    }

    fn footprint_skill() -> Skill {
        Skill {
            name: "Absorption Read".into(),
            category: "footprint".into(),
            capability_requirements: crate::skills::CapabilityRequirements {
                required: vec![crate::skills::CapabilityNeed {
                    capability: "footprint".into(),
                }],
                ..crate::skills::CapabilityRequirements::default()
            },
            rules: vec!["needs real trades".into()],
            ..Skill::default()
        }
    }

    fn agent_with(skills: SkillLibrary) -> Agent {
        Agent::new(
            Arc::new(ScriptedClient::new(Vec::new())),
            skills,
            AgentConfig::default(),
        )
    }

    #[test]
    fn a_pinned_skill_refused_by_its_contract_errors_with_the_gap_named() {
        let agent = agent_with(SkillLibrary::from_skills(vec![footprint_skill()]));
        let request = AskRequest::new("BTCUSDT", "absorption after the sweep?")
            .with_skill(footprint_skill().id())
            .with_capabilities(deriv_like_view());
        let err = agent.select_skills(&request).unwrap_err();
        let AgentError::NoMatchingSkill(message) = err else {
            panic!("a refused pinned skill is a refusal, not another error: {err}")
        };
        assert!(
            message.contains("footprint") && message.contains("trades"),
            "the refusal must name the capability and the missing kind: {message}"
        );
    }

    #[test]
    fn retrieval_skips_a_refused_skill_for_the_eligible_one() {
        let eligible = Skill {
            name: "Sweep Read".into(),
            category: "footprint".into(),
            rules: vec!["candles only".into()],
            ..Skill::default()
        };
        let agent = agent_with(SkillLibrary::from_skills(vec![footprint_skill(), eligible]));
        let request =
            AskRequest::new("BTCUSDT", "footprint setup?").with_capabilities(deriv_like_view());
        let selected = agent
            .select_skills(&request)
            .expect("one candidate is eligible");
        assert_eq!(selected.len(), 1, "retrieval answers with one skill");
        assert_eq!(selected[0].0.name, "Sweep Read");
        assert!(selected[0].1.is_empty());
    }

    #[test]
    fn every_pinned_skill_is_selected_and_named() {
        // docs/47: the trader's stack. Both pins govern the answer, in pin
        // order, and a pin that does not exist names itself in the error.
        let first = Skill {
            name: "Sweep Read".into(),
            category: "liquidity".into(),
            ..Skill::default()
        };
        let second = Skill {
            name: "Structure Read".into(),
            category: "market-structure".into(),
            ..Skill::default()
        };
        let agent = agent_with(SkillLibrary::from_skills(vec![
            first.clone(),
            second.clone(),
        ]));
        let request =
            AskRequest::new("BTCUSDT", "setup?").with_skill_ids(vec![first.id(), second.id()]);
        let selected = agent.select_skills(&request).expect("both pins resolve");
        let names: Vec<&str> = selected.iter().map(|(s, _)| s.name.as_str()).collect();
        assert_eq!(names, ["Sweep Read", "Structure Read"]);

        let missing = AskRequest::new("BTCUSDT", "setup?")
            .with_skill_ids(vec![first.id(), "no-such-skill-v1".into()]);
        let err = agent.select_skills(&missing).unwrap_err();
        assert!(
            err.to_string().contains("no-such-skill-v1"),
            "a missing pin names itself: {err}"
        );
    }

    #[tokio::test]
    async fn every_pinned_skills_rules_reach_the_prompt_named() {
        // docs/47: the trader's stack. Both skills govern the answer, each
        // under its own name, so the thesis can say which skill a finding
        // came from -- and the thesis names the stack it followed.
        let source = Fixture::new();
        let sweep = Skill {
            name: "Sweep Read".into(),
            category: "liquidity".into(),
            rules: vec!["sweep the low first".into()],
            preferred_timeframes: vec!["5m".into()],
            ..Skill::default()
        };
        let zones = Skill {
            name: "Zone Read".into(),
            category: "zones".into(),
            rules: vec!["DRAW the demand rect".into()],
            preferred_timeframes: vec!["5m".into()],
            ..Skill::default()
        };
        let llm = Arc::new(ScriptedClient::new(vec![thesis_call(
            100_100.0, 100_000.0, 100_400.0,
        )]));
        let agent = Agent::new(
            llm.clone(),
            SkillLibrary::from_skills(vec![sweep.clone(), zones.clone()]),
            AgentConfig::default(),
        );

        let answer = agent
            .ask(
                &AskRequest::new("BTCUSDT", "setup?").with_skill_ids(vec![sweep.id(), zones.id()]),
                &source,
            )
            .await
            .unwrap();

        let prompt = system_prompt_of(&llm);
        assert!(prompt.contains("## Skill: Sweep Read"), "{prompt}");
        assert!(prompt.contains("## Skill: Zone Read"), "{prompt}");
        assert!(prompt.contains("sweep the low first"), "{prompt}");
        assert!(prompt.contains("DRAW the demand rect"), "{prompt}");
        assert_eq!(
            answer.skill.as_deref(),
            Some("sweep-read-v1 + zone-read-v1"),
            "the thesis names the stack it followed: {:?}",
            answer.skill
        );
    }

    #[test]
    fn a_retrieval_where_everything_is_refused_says_so_instead_of_no_match() {
        let agent = agent_with(SkillLibrary::from_skills(vec![footprint_skill()]));
        let request =
            AskRequest::new("BTCUSDT", "footprint setup?").with_capabilities(deriv_like_view());
        let err = agent.select_skills(&request).unwrap_err();
        let AgentError::NoMatchingSkill(message) = err else {
            panic!("got {err}")
        };
        assert!(
            message.contains("refused by its data contract"),
            "a refusal must not masquerade as an absence: {message}"
        );
    }

    #[test]
    fn without_a_view_no_contract_is_checked_and_nothing_changes() {
        // The absent-means-absent posture: a host with no registry gets the
        // v1 behaviour exactly — top-ranked trading skill, no checks.
        let agent = agent_with(SkillLibrary::from_skills(vec![footprint_skill()]));
        let request = AskRequest::new("BTCUSDT", "footprint setup?");
        let selected = agent.select_skills(&request).expect("no view, no refusal");
        assert_eq!(selected.len(), 1, "the skill is selected");
        assert_eq!(selected[0].0.name, "Absorption Read");
        assert!(selected[0].1.is_empty());
    }

    #[test]
    fn a_tool_skill_is_never_selected_as_thesis_methodology() {
        let tool_skill = Skill {
            name: "Footprint Doctrine".into(),
            category: "footprint".into(),
            kind: crate::skills::SkillKind::Tool,
            applies_to: crate::skills::AppliesTo {
                tools: vec!["get_footprint".into()],
            },
            rules: vec!["call only with trades available".into()],
            ..Skill::default()
        };
        let agent = agent_with(SkillLibrary::from_skills(vec![tool_skill]));
        let request = AskRequest::new("BTCUSDT", "footprint setup?");
        assert!(
            agent.select_skills(&request).unwrap().is_empty(),
            "a tool skill answers 'how to call', not 'what is the trade'"
        );
    }

    #[tokio::test]
    async fn tool_doctrine_rides_the_first_result_of_its_family_only() {
        let tool_skill = Skill {
            name: "Delta Doctrine".into(),
            kind: crate::skills::SkillKind::Tool,
            applies_to: crate::skills::AppliesTo {
                tools: vec!["get_delta".into()],
            },
            rules: vec!["read the split with suspicion on derived venues".into()],
            ..Skill::default()
        };
        let agent = agent_with(SkillLibrary::from_skills(vec![tool_skill]));
        let fixture = Fixture::new();
        let ctx = ToolContext::new(&fixture);
        let call = |id: &str| ToolCall {
            id: id.into(),
            name: "get_delta".into(),
            input: json!({"symbol": "BTCUSDT", "timeframe": "5m"}),
        };
        let mut range = PriceRange::new();
        let mut trace = Vec::new();
        let mut shown = std::collections::HashSet::new();

        let first = agent
            .run_tool(&call("t1"), &ctx, &mut range, &mut trace, &mut shown)
            .await;
        assert_eq!(first.content["doctrine"]["skill"], "Delta Doctrine");
        assert!(
            first.content["doctrine"]["rules"][0]
                .as_str()
                .is_some_and(|rule| rule.contains("suspicion")),
            "{}",
            first.content["doctrine"]
        );

        let second = agent
            .run_tool(&call("t2"), &ctx, &mut range, &mut trace, &mut shown)
            .await;
        assert!(
            second.content.get("doctrine").is_none(),
            "doctrine once, not on every call: {}",
            second.content
        );

        // A tool with no covering skill never grows the field.
        let other = ToolCall {
            id: "t3".into(),
            name: "get_cvd".into(),
            input: json!({"symbol": "BTCUSDT", "timeframe": "5m"}),
        };
        let third = agent
            .run_tool(&other, &ctx, &mut range, &mut trace, &mut shown)
            .await;
        assert!(third.content.get("doctrine").is_none());
    }

    // ------------------------------------------------------------------
    // Drawing duty (docs/46): a loaded skill whose rules say DRAW makes the
    // chart objects part of the deliverable when the host allows writes.
    // ------------------------------------------------------------------

    struct NoDrawings;

    #[async_trait::async_trait]
    impl crate::user_drawings::UserDrawingsSource for NoDrawings {
        async fn drawings(
            &self,
            _user_id: &str,
            _symbol: &str,
        ) -> Result<Vec<crate::user_drawings::UserDrawing>, AgentError> {
            Ok(Vec::new())
        }
    }

    struct OldThesisDrawing;

    #[async_trait::async_trait]
    impl crate::user_drawings::UserDrawingsSource for OldThesisDrawing {
        async fn drawings(
            &self,
            _user_id: &str,
            _symbol: &str,
        ) -> Result<Vec<crate::user_drawings::UserDrawing>, AgentError> {
            Ok(vec![crate::user_drawings::UserDrawing {
                id: Some("old-setup".into()),
                kind: "demand_zone".into(),
                label: Some("thesis entry zone".into()),
                points: vec![crate::user_drawings::AgentPoint::at(1.0, 100.0)],
            }])
        }
    }

    #[derive(Default)]
    struct RecordingWriter {
        created: std::sync::Mutex<Vec<crate::user_drawings::NewAgentDrawing>>,
        deleted: std::sync::Mutex<Vec<String>>,
    }

    #[async_trait::async_trait]
    impl crate::user_drawings::DrawingWriter for RecordingWriter {
        async fn create(
            &self,
            _user_id: &str,
            symbol: &str,
            drawing: &crate::user_drawings::NewAgentDrawing,
        ) -> Result<crate::user_drawings::StoredDrawing, AgentError> {
            self.created
                .lock()
                .expect("lock poisoned")
                .push(drawing.clone());
            Ok(crate::user_drawings::StoredDrawing {
                id: "d1".into(),
                symbol: symbol.to_string(),
                kind: drawing.kind.clone(),
            })
        }

        async fn update(
            &self,
            _user_id: &str,
            _symbol: &str,
            _id: &str,
            _drawing: &crate::user_drawings::NewAgentDrawing,
        ) -> Result<bool, AgentError> {
            Ok(true)
        }

        async fn delete(
            &self,
            _user_id: &str,
            _symbol: &str,
            id: &str,
        ) -> Result<bool, AgentError> {
            self.deleted
                .lock()
                .expect("lock poisoned")
                .push(id.to_string());
            Ok(true)
        }
    }

    fn drawing_skill() -> Skill {
        Skill {
            name: "Zone Method".into(),
            category: "order-blocks".into(),
            rules: vec![
                "Find the zone from the swing lists.".into(),
                "DRAW the zone as a rect with the candle's open as anchor.".into(),
            ],
            preferred_timeframes: vec!["4h".into(), "1h".into(), "5m".into()],
            ..Skill::default()
        }
    }

    fn drawing_request(writer: Arc<RecordingWriter>) -> AskRequest {
        let drawings = DrawingsContext::new(Arc::new(NoDrawings), "test-user").with_writer(writer);
        AskRequest::new("BTCUSDT", "draw my zone method setup")
            .with_drawings(drawings)
            .with_skill(drawing_skill().id())
    }

    fn draw_call(id: &str) -> LlmResponse {
        LlmResponse {
            message: Message {
                role: crate::llm_client::Role::Assistant,
                content: vec![ContentBlock::ToolUse {
                    id: id.into(),
                    name: "create_drawing".into(),
                    input: json!({
                        "symbol": "BTCUSDT",
                        "kind": "rect",
                        "points": [
                            {"time_ms": 1_700_000_000_000.0_f64, "price": 100_000.0},
                            {"time_ms": 1_700_000_060_000.0_f64, "price": 100_050.0},
                        ],
                        "label": "Bullish OB 5m 100000-100050 (fresh)",
                    }),
                }],
            },
            stop_reason: StopReason::ToolUse,
            usage: Usage::default(),
        }
    }

    #[tokio::test]
    async fn an_accepted_thesis_auto_draws_its_setup_zones() {
        let source = Fixture::new();
        let writer = Arc::new(RecordingWriter::default());
        let drawings = DrawingsContext::new(Arc::new(OldThesisDrawing), "test-user")
            .with_writer(writer.clone());
        let request = AskRequest::new("BTCUSDT", "give me the entry setup").with_drawings(drawings);
        let agent = Agent::new(
            Arc::new(ScriptedClient::new(vec![thesis_call(
                100_100.0, 100_000.0, 100_400.0,
            )])),
            SkillLibrary::new(),
            AgentConfig::default(),
        );

        let answer = agent
            .ask(&request, &source)
            .await
            .expect("thesis completes");
        assert_eq!(answer.thesis.direction, crate::thesis::Bias::Long);
        assert!(answer
            .thesis
            .narrative
            .contains("analyze_market_conclusion"));
        assert!(answer
            .trace
            .iter()
            .any(|entry| entry.tool == "evidence_summary"));
        assert!(answer
            .trace
            .iter()
            .any(|entry| entry.tool == "analyze_market_conclusion"));
        let created = writer.created.lock().expect("lock poisoned").clone();
        assert_eq!(
            created.len(),
            3,
            "entry + stop + take-profit zones: {created:?}"
        );
        assert_eq!(
            created
                .iter()
                .filter(|drawing| drawing.kind == "demand_zone")
                .count(),
            1
        );
        assert_eq!(
            created
                .iter()
                .filter(|drawing| drawing.kind == "supply_zone")
                .count(),
            1
        );
        assert_eq!(
            created
                .iter()
                .filter(|drawing| drawing.kind == "take_profit_zone")
                .count(),
            1
        );
        assert!(created.iter().all(|drawing| drawing.points.len() == 2));
        // Twenty-four 5m bars ahead from the current bar: fixed width.
        assert!(created.iter().all(|drawing| {
            (drawing.points[1].time_ms - drawing.points[0].time_ms - 7_200_000.0).abs() < 1.0
        }));
        let bands: Vec<(String, f64, f64)> = created
            .iter()
            .map(|drawing| {
                (
                    drawing.label.clone().unwrap_or_default(),
                    drawing.points[0].price,
                    drawing.points[1].price,
                )
            })
            .collect();
        let stop = bands
            .iter()
            .find(|band| band.0 == "thesis STOPLOSS")
            .unwrap();
        let entry = bands.iter().find(|band| band.0 == "thesis ENTRY").unwrap();
        let target = bands
            .iter()
            .find(|band| band.0 == "thesis TAKE PROFIT")
            .unwrap();
        assert_eq!(
            stop.2, entry.1,
            "stop and entry zones must touch: {bands:?}"
        );
        assert_eq!(
            entry.2, target.1,
            "entry and target zones must touch: {bands:?}"
        );
        assert!(
            target.2 > stop.1,
            "the setup must span stop to target: {bands:?}"
        );
        assert_eq!(
            writer.deleted.lock().expect("lock poisoned").as_slice(),
            ["old-setup"],
            "the superseded setup zone must be removed"
        );
        assert!(created.iter().all(|drawing| drawing.provenance.is_some()));
    }

    #[tokio::test]
    async fn a_drawing_skill_rejects_a_thesis_until_the_patterns_are_on_the_chart() {
        let source = Fixture::new();
        let writer = Arc::new(RecordingWriter::default());
        let llm = Arc::new(ScriptedClient::new(vec![
            // Submits without drawing: the gate must send it back.
            thesis_call(100_100.0, 100_000.0, 100_400.0),
            // Draws the zone, then resubmits the same thesis.
            draw_call("d1"),
            thesis_call(100_100.0, 100_000.0, 100_400.0),
        ]));
        let agent = Agent::new(
            llm.clone(),
            SkillLibrary::from_skills(vec![drawing_skill()]),
            AgentConfig::default(),
        );

        let answer = agent
            .ask(&drawing_request(writer.clone()), &source)
            .await
            .expect("the corrected run completes");

        let created = writer.created.lock().expect("lock poisoned").clone();
        assert!(
            created.iter().any(|drawing| drawing.kind == "rect"),
            "the model's zone must exist on the chart before the thesis was accepted: {created:?}"
        );
        // The correction is visible in the conversation: the first submission
        // got a tool result naming the missing drawings.
        let requests = llm.requests();
        let correction_seen = requests.iter().any(|request| {
            serde_json::to_string(&request.messages)
                .unwrap_or_default()
                .contains("no drawing tool has run yet")
        });
        assert!(
            correction_seen,
            "the rejection must tell the model why, so it can comply"
        );
        assert_eq!(answer.turns, 3);
    }

    #[tokio::test]
    async fn a_skill_without_draw_rules_never_triggers_the_gate() {
        let source = Fixture::new();
        let writer = Arc::new(RecordingWriter::default());
        let plain = Skill {
            name: "Plain Read".into(),
            category: "liquidity".into(),
            rules: vec!["cite the reclaim verdict".into()],
            preferred_timeframes: vec!["4h".into(), "1h".into(), "5m".into()],
            ..Skill::default()
        };
        let llm = Arc::new(ScriptedClient::new(vec![thesis_call(
            100_100.0, 100_000.0, 100_400.0,
        )]));
        let agent = Agent::new(
            llm,
            SkillLibrary::from_skills(vec![plain.clone()]),
            AgentConfig::default(),
        );
        let drawings =
            DrawingsContext::new(Arc::new(NoDrawings), "test-user").with_writer(writer.clone());
        let request = AskRequest::new("BTCUSDT", "any sweep?")
            .with_drawings(drawings)
            .with_skill(plain.id());

        let answer = agent.ask(&request, &source).await.expect("one clean turn");
        assert_eq!(answer.turns, 1);
        let created = writer.created.lock().expect("lock poisoned").clone();
        assert!(
            !created.iter().any(|drawing| drawing.kind == "rect"),
            "no drawing duty means no model-drawn zone: {created:?}"
        );
    }

    /// Mentor mode is a promise the shell renders -- a card that waits for
    /// drawings, a review that walks the ladder -- and the model only keeps it
    /// if the prompt says so. Asserted on the prompt the orchestrator actually
    /// sent, because a `with_teaching` that never reaches the builder is the
    /// failure this feature would ship with.
    #[tokio::test]
    async fn teaching_mode_rewrites_the_job_in_the_prompt() {
        let source = Fixture::new();
        let writer = Arc::new(RecordingWriter::default());
        let drawings = DrawingsContext::new(Arc::new(NoDrawings), "test-user").with_writer(writer);
        let llm = Arc::new(ScriptedClient::new(vec![thesis_call(
            100_100.0, 100_000.0, 100_400.0,
        )]));
        let agent = Agent::new(llm.clone(), SkillLibrary::new(), AgentConfig::default());

        let request = AskRequest::new("BTCUSDT", "walk me through this chart")
            .with_drawings(drawings)
            .with_teaching(true);
        agent
            .ask(&request, &source)
            .await
            .expect("the lesson completes");

        let system = system_prompt_of(&llm);
        assert!(
            system.contains("Teaching mode: explain by drawing"),
            "a lesson the model was never told it is teaching: {system}"
        );
        assert!(
            system.contains("top-down") && system.contains("One object per point"),
            "the prompt must carry the method, not just the label"
        );
        assert!(
            system.contains("polyline"),
            "a freeform sketch is the whole point of the drawing contract"
        );
        assert!(
            system.contains("analyze_market_conclusion")
                && system
                    .to_ascii_lowercase()
                    .contains("jump activity is not a directional vote"),
            "the thesis prompt must preserve the consolidated-evidence contract"
        );
    }

    /// The two passes are a promise the shell renders and the duty enforces,
    /// and a model that is never told the order will not guess it. Asserted on
    /// the prompt the orchestrator actually sent, as the drawing assertions are.
    ///
    /// A screen is attached here, and that is the point: the order below is the
    /// order a lesson can actually run, and a lesson with nothing to photograph
    /// is told exactly that instead -- asserted in the test after this one. The
    /// marked pass then really runs, so Task 8's duty is discharged and this
    /// test stays about the words the model was handed.
    #[tokio::test]
    async fn a_lesson_is_told_to_look_twice() {
        let source = Fixture::new();
        let writer = Arc::new(RecordingWriter::default());
        let drawings = DrawingsContext::new(Arc::new(NoDrawings), "test-user").with_writer(writer);
        let captures = crate::captures::CapturesContext::new(Arc::new(AnsweringCaptures));
        let mut responses: Vec<LlmResponse> = (0..AgentConfig::default().max_turns - 1)
            .map(|i| read_call(&format!("r{i}")))
            .collect();
        responses.push(draw_call("d1"));
        responses.push(marked_call("m1"));
        responses.push(thesis_call(100_100.0, 100_000.0, 100_400.0));
        let llm = Arc::new(ScriptedClient::new(responses));
        let agent = Agent::new(llm.clone(), SkillLibrary::new(), AgentConfig::default());

        let request = AskRequest::new("BTCUSDT", "walk me through this chart")
            .with_drawings(drawings)
            .with_captures(captures)
            .with_teaching(true);
        agent
            .ask(&request, &source)
            .await
            .expect("the lesson completes");

        let system = system_prompt_of(&llm);
        assert!(
            system.contains("Two passes, in this order"),
            "a lesson with no stated order: {system}"
        );
        assert!(
            system.contains("PASS 1") && system.contains("PASS 2"),
            "the passes have to be nameable, or the model cannot say which it is on"
        );
        assert!(
            system.contains("review_marked_charts"),
            "the second pass must be named as the tool it is: {system}"
        );
    }

    /// The other side of the promise: with no screen there is no second look,
    /// and a lesson told to take one would hunt for a call that shows it the
    /// same plain charts again.
    #[tokio::test]
    async fn a_lesson_with_no_screen_is_told_there_is_no_second_pass() {
        let source = Fixture::new();
        let writer = Arc::new(RecordingWriter::default());
        let drawings = DrawingsContext::new(Arc::new(NoDrawings), "test-user").with_writer(writer);
        let llm = Arc::new(ScriptedClient::new(vec![thesis_call(
            100_100.0, 100_000.0, 100_400.0,
        )]));
        let agent = Agent::new(llm.clone(), SkillLibrary::new(), AgentConfig::default());

        let request = AskRequest::new("BTCUSDT", "walk me through this chart")
            .with_drawings(drawings)
            .with_teaching(true);
        agent
            .ask(&request, &source)
            .await
            .expect("the lesson completes");

        let system = system_prompt_of(&llm);
        assert!(
            !system.contains("Two passes, in this order"),
            "a second pass promised to a run with nothing to photograph: {system}"
        );
        assert!(
            system.contains("no second pass"),
            "the run must be told why it has only one look: {system}"
        );
    }

    /// And with no writer at all, the lesson must not go looking for marks it
    /// never drew: the fallback says plainly that `review_marked_charts` would
    /// photograph the same plain charts.
    #[tokio::test]
    async fn a_lesson_that_cannot_draw_is_told_not_to_look() {
        let source = Fixture::new();
        // A drawings context with no writer: the run can name objects but not
        // put them on the chart, so the teaching prompt takes its second branch.
        let drawings = DrawingsContext::new(Arc::new(NoDrawings), "test-user");
        let llm = Arc::new(ScriptedClient::new(vec![thesis_call(
            100_100.0, 100_000.0, 100_400.0,
        )]));
        let agent = Agent::new(llm.clone(), SkillLibrary::new(), AgentConfig::default());

        agent
            .ask(
                &AskRequest::new("BTCUSDT", "walk me through this chart")
                    .with_drawings(drawings)
                    .with_teaching(true),
                &source,
            )
            .await
            .expect("the lesson completes");

        let system = system_prompt_of(&llm);
        assert!(
            system.contains("do not spend a turn"),
            "a lesson with nothing drawn must be told there is nothing to re-look at: {system}"
        );
        assert!(
            system.contains("review_marked_charts"),
            "and named the tool it is not to call: {system}"
        );
    }

    /// The toggle off is the ordinary run: no lesson, and no drawing duty the
    /// skill never asked for. Without this half, "mentor" would be a flag that
    /// silently changed every question.
    #[tokio::test]
    async fn an_ordinary_question_gets_no_lesson_prompt() {
        let source = Fixture::new();
        let writer = Arc::new(RecordingWriter::default());
        // Attached, not just built: the ordinary run on a host with a writer is
        // the case that could leak the lesson's prompt through the drawing text,
        // so it has to be the case this test runs.
        let drawings = DrawingsContext::new(Arc::new(NoDrawings), "test-user").with_writer(writer);
        let llm = Arc::new(ScriptedClient::new(vec![thesis_call(
            100_100.0, 100_000.0, 100_400.0,
        )]));
        let agent = Agent::new(llm.clone(), SkillLibrary::new(), AgentConfig::default());

        agent
            .ask(
                &AskRequest::new("BTCUSDT", "is this level holding").with_drawings(drawings),
                &source,
            )
            .await
            .expect("the thesis lands");

        let system = system_prompt_of(&llm);
        assert!(
            !system.contains("Teaching mode"),
            "teaching leaked into a question that did not ask for it"
        );
        assert!(
            !system.contains("Two passes, in this order"),
            "the lesson's run shape leaked into an ordinary question: {system}"
        );
    }

    /// Mentor mode with no skill pinned still owes the marks in the answer
    /// phase. This is the difference between a lesson and a receipt: the point
    /// the model is making when its reads run out is the one that still needs a
    /// drawing, and refusing the tool there leaves the user watching a chart
    /// with nothing on it.
    #[tokio::test]
    async fn a_lesson_draws_in_the_answer_phase_without_a_skill() {
        let source = Fixture::new();
        let writer = Arc::new(RecordingWriter::default());
        let analysis_turns = AgentConfig::default().max_turns;
        let mut responses: Vec<LlmResponse> = (0..analysis_turns)
            .map(|i| read_call(&format!("r{i}")))
            .collect();
        responses.push(draw_call("d1"));
        responses.push(thesis_call(100_100.0, 100_000.0, 100_400.0));
        let llm = Arc::new(ScriptedClient::new(responses));
        let agent = Agent::new(llm, SkillLibrary::new(), AgentConfig::default());

        let drawings =
            DrawingsContext::new(Arc::new(NoDrawings), "test-user").with_writer(writer.clone());
        let request = AskRequest::new("BTCUSDT", "teach me this structure")
            .with_drawings(drawings)
            .with_teaching(true);

        agent
            .ask(&request, &source)
            .await
            .expect("the mark landed in the answer phase");

        let created = writer.created.lock().expect("lock poisoned").clone();
        assert!(
            created.iter().any(|drawing| drawing.kind == "rect"),
            "a lesson's drawing must run in the answer phase, not be refused: {created:?}"
        );
    }

    /// How many times the marked refusal is in the conversation the orchestrator
    /// actually sent. Read off the last request, whose `messages` carry the whole
    /// history: the drawing-duty test reads the same fact the same way, and a
    /// count is what proves the "once" in "refused once".
    fn marked_refusals(llm: &ScriptedClient) -> usize {
        let requests = llm.requests();
        let last = requests
            .last()
            .expect("a run that submits must have sent a request");
        serde_json::to_string(&last.messages)
            .unwrap_or_default()
            .matches("Call review_marked_charts, read the six")
            .count()
    }

    /// Mentor mode's promise is that the plan was checked against the marked
    /// charts. Without the duty the model can -- and live runs do -- mark the
    /// chart, then write the thesis from the first pass's pictures.
    #[tokio::test]
    async fn a_lesson_must_look_at_its_marks_before_it_submits() {
        let source = Fixture::new();
        let writer = Arc::new(RecordingWriter::default());
        let captures = crate::captures::CapturesContext::new(Arc::new(AnsweringCaptures));
        let mut responses: Vec<LlmResponse> = (0..AgentConfig::default().max_turns - 1)
            .map(|i| read_call(&format!("r{i}")))
            .collect();
        responses.push(draw_call("d1"));
        // Straight to the thesis: the marked pass never ran.
        responses.push(thesis_call(100_100.0, 100_000.0, 100_400.0));
        // The refusal is spent; this one lands on the last turn.
        responses.push(thesis_call(100_100.0, 100_000.0, 100_400.0));
        let llm = Arc::new(ScriptedClient::new(responses));
        let agent = Agent::new(llm.clone(), SkillLibrary::new(), AgentConfig::default());

        let request = AskRequest::new("BTCUSDT", "teach me this structure")
            .with_drawings(
                DrawingsContext::new(Arc::new(NoDrawings), "test-user").with_writer(writer),
            )
            .with_captures(captures)
            .with_teaching(true);
        agent
            .ask(&request, &source)
            .await
            .expect("the lesson completes after one refusal");

        assert_eq!(
            marked_refusals(&llm),
            1,
            "the model was refused exactly once, and told which call it skipped"
        );
    }

    /// The other half: once it has asked, the door is open. A duty that never
    /// discharges is a run that burns turns until it dies.
    #[tokio::test]
    async fn the_marked_duty_opens_once_a_marked_frame_has_landed() {
        let source = Fixture::new();
        let writer = Arc::new(RecordingWriter::default());
        let captures = crate::captures::CapturesContext::new(Arc::new(AnsweringCaptures));
        let mut responses: Vec<LlmResponse> = (0..AgentConfig::default().max_turns - 1)
            .map(|i| read_call(&format!("r{i}")))
            .collect();
        responses.push(draw_call("d1"));
        // The marked pass runs, and `AnsweringCaptures` answers every id, so the
        // rendezvous delivers the marked frames before the next turn.
        responses.push(marked_call("m1"));
        responses.push(thesis_call(100_100.0, 100_000.0, 100_400.0));
        let llm = Arc::new(ScriptedClient::new(responses));
        let agent = Agent::new(llm.clone(), SkillLibrary::new(), AgentConfig::default());

        let request = AskRequest::new("BTCUSDT", "teach me this structure")
            .with_drawings(
                DrawingsContext::new(Arc::new(NoDrawings), "test-user").with_writer(writer),
            )
            .with_captures(captures)
            .with_teaching(true);
        let answer = agent
            .ask(&request, &source)
            .await
            .expect("the lesson completes on its own");

        assert_eq!(
            marked_refusals(&llm),
            0,
            "a run that looked was refused anyway"
        );
        // The first answer-phase request is the one where the duty is still owed,
        // so it must offer the call the refusal would have asked for. Read the
        // same way the drawing-duty test reads it.
        let requests = llm.requests();
        let answer_phase = &requests[AgentConfig::default().max_turns];
        let announced: Vec<&str> = answer_phase.tools.iter().map(|t| t.name.as_str()).collect();
        assert!(
            announced.contains(&"review_marked_charts"),
            "the marked duty was owed but its tool was not on the table: {announced:?}"
        );
        assert!(
            !answer
                .thesis
                .provenance
                .iter()
                .any(|row| row.tool == "review_marked_charts"
                    && row.result["skipped"] == serde_json::json!(true)),
            "a duty that discharged must not be recorded as skipped: {:?}",
            answer.thesis.provenance
        );
    }

    /// A lesson reads the six rungs it is shown, however narrowly the client
    /// asked. The desk sends `timeframes: [activeTimeframe()]` with every
    /// question, and honouring that on a teaching run left the ladder one rung
    /// wide: the marked pass then kept "all six re-photographed" as "all one",
    /// and the lesson's numbers came from a single resolution while the answer
    /// described six charts.
    ///
    /// The ordinary question is asserted in the same test, because the scope of
    /// the fix is the scope of the promise: widening every run's data reads is
    /// a cost decision the owner has not made, so a client array still replaces
    /// the ladder when nobody asked for a lesson.
    #[tokio::test]
    async fn a_teaching_run_reads_the_whole_ladder_however_narrowly_the_client_asks() {
        let source = Fixture::new();

        let lesson = agent(vec![thesis_call(100_100.0, 100_000.0, 100_400.0)])
            .ask(
                &AskRequest::new("BTCUSDT", "walk me through this chart")
                    .with_timeframes(vec!["5m".into()])
                    .with_teaching(true),
                &source,
            )
            .await
            .expect("the lesson completes");
        let read: Vec<Timeframe> = lesson
            .ladder
            .frames
            .iter()
            .map(|frame| frame.timeframe)
            .collect();
        assert_eq!(
            read,
            crate::multi_timeframe::MARKED_LADDER.to_vec(),
            "a lesson is shown six charts, so a lesson reads six rungs -- the client's rung \
             joins that ladder instead of replacing it"
        );

        let ordinary = agent(vec![thesis_call(100_100.0, 100_000.0, 100_400.0)])
            .ask(
                &AskRequest::new("BTCUSDT", "is this level holding")
                    .with_timeframes(vec!["5m".into()]),
                &source,
            )
            .await
            .expect("the question completes");
        assert_eq!(
            ordinary.ladder.frames.len(),
            1,
            "no lesson was asked for, so the ladder the client named is the ladder it read"
        );
    }

    /// The consequence of the six-rung lesson ladder, checked rather than
    /// assumed: the grounding band is built from what the run read, so a run
    /// that read six rungs can cite a price only the coarse ones reported.
    /// Before the ladder was widened, the same citation was refused as
    /// ungrounded -- the band had never seen the weekly -- which is the
    /// mismatch the owner was shown live: a lesson about six charts whose plan
    /// could only ever be priced off one.
    #[tokio::test]
    async fn a_teaching_run_cites_a_level_only_the_coarser_rungs_reported() {
        let source = RungSeparated::new();
        // The weekly and daily price here sits 30% above the finer rungs -- further
        // than the band's 25% generosity, so a one-rung read cannot accept it and
        // a six-rung read must. The second call is what a run gets when the first
        // is refused: a correction turn, and the level dropped to the fine band.
        let answer = agent(vec![
            thesis_call(100_100.0, 100_000.0, 130_000.0),
            thesis_call(100_100.0, 100_000.0, 100_400.0),
        ])
        .ask(
            &AskRequest::new("BTCUSDT", "walk me through this chart")
                .with_timeframes(vec!["5m".into()])
                .with_teaching(true),
            &source,
        )
        .await
        .expect("the lesson completes");

        assert_eq!(
            answer.turns, 1,
            "the lesson was corrected off a level only the coarser rungs reported, so the \
             band never saw them: {} turn(s), target {}",
            answer.turns, answer.thesis.target.high
        );
        assert_eq!(
            answer.thesis.target.high, 130_000.0,
            "the target the lesson read off the weekly and daily frames was withheld"
        );
    }

    /// A screen with nothing on it to review is not a second look. With no
    /// drawing writer the prompt tells the model, in plain words, not to spend
    /// a turn on `review_marked_charts` -- and the duty used to answer the
    /// first submission with "call it and read the six frames it returns". The
    /// model obeyed, photographed six charts it had drawn on none of, and
    /// discharged a review whose whole purpose was to catch that claim.
    ///
    /// Both halves are asserted together, because the defect was never one
    /// half being wrong: the prose stays as it is, and the duty no longer
    /// contradicts it.
    #[tokio::test]
    async fn a_lesson_that_cannot_draw_is_never_refused_for_the_marked_pass() {
        let source = Fixture::new();
        // A reader but no writer, plus an answering screen: the exact shape
        // that used to end with six plain charts called a marked review.
        let drawings = DrawingsContext::new(Arc::new(NoDrawings), "test-user");
        let captures = crate::captures::CapturesContext::new(Arc::new(AnsweringCaptures));
        let mut responses: Vec<LlmResponse> = (0..AgentConfig::default().max_turns - 1)
            .map(|i| read_call(&format!("r{i}")))
            .collect();
        responses.push(thesis_call(100_100.0, 100_000.0, 100_400.0));
        // Only reached if the duty still refuses: the same submission again.
        responses.push(thesis_call(100_100.0, 100_000.0, 100_400.0));
        let llm = Arc::new(ScriptedClient::new(responses));
        let agent = Agent::new(llm.clone(), SkillLibrary::new(), AgentConfig::default());

        let answer = agent
            .ask(
                &AskRequest::new("BTCUSDT", "teach me this structure")
                    .with_drawings(drawings)
                    .with_captures(captures)
                    .with_teaching(true),
                &source,
            )
            .await
            .expect("the lesson completes without a second look it could not take");

        assert_eq!(
            marked_refusals(&llm),
            0,
            "the duty demanded a marked pass from a run with nothing marked"
        );
        assert!(
            !answer
                .thesis
                .provenance
                .iter()
                .any(|row| row.tool == "review_marked_charts"),
            "a run that cannot have taken a second look must not record one either way: {:?}",
            answer.thesis.provenance
        );
        let system = system_prompt_of(&llm);
        assert!(
            system.contains("do not spend a turn"),
            "and the prose the duty now agrees with still says what it said: {system}"
        );
    }

    /// The marked pass announces its rungs the way the plain read does -- one
    /// per rung, coarse to fine, before the photograph is taken -- and it names
    /// the instrument the run is actually about. The tool could not know that:
    /// it only ever had what the model typed, and a model that typed nothing
    /// announced an empty symbol, so every review card on the user's screen
    /// claimed to be about no market at all.
    #[tokio::test]
    async fn a_marked_review_announces_every_rung_with_the_runs_symbol() {
        let source = Fixture::new();
        let writer = Arc::new(RecordingWriter::default());
        let captures = crate::captures::CapturesContext::new(Arc::new(AnsweringCaptures));
        let mut responses: Vec<LlmResponse> = (0..AgentConfig::default().max_turns - 1)
            .map(|i| read_call(&format!("r{i}")))
            .collect();
        responses.push(draw_call("d1"));
        // The call that names nothing: `{"input": {}}`, as a model trusting the
        // duty's wording sends it.
        responses.push(marked_call("m1"));
        responses.push(thesis_call(100_100.0, 100_000.0, 100_400.0));
        let llm = Arc::new(ScriptedClient::new(responses));
        let agent = Agent::new(llm.clone(), SkillLibrary::new(), AgentConfig::default());
        let progress = crate::progress::Collected::default();

        let request = AskRequest::new("BTCUSDT", "teach me this structure")
            .with_drawings(
                DrawingsContext::new(Arc::new(NoDrawings), "test-user").with_writer(writer),
            )
            .with_captures(captures)
            .with_teaching(true);
        agent
            .ask_with_progress(&request, &source, &progress)
            .await
            .expect("the lesson completes");

        let frames: Vec<(String, String, usize, usize)> = progress
            .steps()
            .into_iter()
            .filter_map(|step| match step {
                Progress::ReviewFrame {
                    symbol,
                    timeframe,
                    index,
                    total,
                    marked: true,
                } => Some((symbol, timeframe, index, total)),
                _ => None,
            })
            .collect();
        assert_eq!(
            frames,
            vec![
                ("BTCUSDT".into(), "1w".into(), 1, 6),
                ("BTCUSDT".into(), "1d".into(), 2, 6),
                ("BTCUSDT".into(), "4h".into(), 3, 6),
                ("BTCUSDT".into(), "1h".into(), 4, 6),
                ("BTCUSDT".into(), "15m".into(), 5, 6),
                ("BTCUSDT".into(), "5m".into(), 6, 6),
            ],
            "one marked announcement per rung, in the order the ladder is read, each naming \
             the symbol under review"
        );
    }

    /// The other half of the answer-phase offer: the review tool is on the table
    /// only while a turn remains to submit in afterwards. Spending the last turn
    /// on a call whose frames arrive after the run is over costs the user their
    /// answer, when the honest `skipped` provenance row was already going to be
    /// written at the submit door.
    #[tokio::test]
    async fn the_last_answer_turn_stops_offering_the_marked_review() {
        let source = Fixture::new();
        let writer = Arc::new(RecordingWriter::default());
        let captures = crate::captures::CapturesContext::new(Arc::new(AnsweringCaptures));
        let analysis_turns = AgentConfig::default().max_turns;
        let mut responses: Vec<LlmResponse> = (0..analysis_turns - 1)
            .map(|i| read_call(&format!("r{i}")))
            .collect();
        responses.push(draw_call("d1"));
        // First answer turn: straight to the thesis, so the duty is refused --
        // and the tool that would discharge it has to be the one offered there.
        responses.push(thesis_call(100_100.0, 100_000.0, 100_400.0));
        // Last answer turn: the same submission again, with the duty still owed.
        responses.push(thesis_call(100_100.0, 100_000.0, 100_400.0));
        let llm = Arc::new(ScriptedClient::new(responses));
        let agent = Agent::new(llm.clone(), SkillLibrary::new(), AgentConfig::default());

        let request = AskRequest::new("BTCUSDT", "teach me this structure")
            .with_drawings(
                DrawingsContext::new(Arc::new(NoDrawings), "test-user").with_writer(writer),
            )
            .with_captures(captures)
            .with_teaching(true);
        let answer = agent
            .ask(&request, &source)
            .await
            .expect("the last turn's thesis is accepted, not lost");

        let requests = llm.requests();
        let owed = requests[analysis_turns]
            .tools
            .iter()
            .map(|t| t.name.as_str())
            .collect::<Vec<_>>();
        assert!(
            owed.contains(&"review_marked_charts"),
            "a duty with a turn left to discharge it in must offer its tool: {owed:?}"
        );
        let last_turn = requests
            .last()
            .expect("a run that submits twice sent at least one request");
        let offered: Vec<&str> = last_turn.tools.iter().map(|t| t.name.as_str()).collect();
        assert!(
            offered.contains(&"submit_thesis") && !offered.contains(&"review_marked_charts"),
            "the last turn is offered a call it cannot answer with: {offered:?}"
        );
        // And the submission there is accepted: the answer lands, with the miss
        // recorded rather than the run ending on a stop the model could not clear.
        assert!(
            !answer.thesis.narrative.is_empty(),
            "the last turn's answer was thrown away"
        );
        assert_eq!(
            marked_refusals(&llm),
            1,
            "refused once, on the turn that could still act on it"
        );
        assert!(
            answer
                .thesis
                .provenance
                .iter()
                .any(|row| row.tool == "review_marked_charts"
                    && row.result["skipped"] == serde_json::json!(true)),
            "a lesson that never looked says so on the card: {:?}",
            answer.thesis.provenance
        );
    }

    /// Refused once, never twice: the submission that lands carries the record,
    /// because an answer that admits it did not re-check beats a run that dies
    /// at the turn limit.
    #[tokio::test]
    async fn a_second_thesis_without_the_marked_pass_is_accepted_with_the_miss_recorded() {
        let source = Fixture::new();
        let writer = Arc::new(RecordingWriter::default());
        let captures = crate::captures::CapturesContext::new(Arc::new(AnsweringCaptures));
        let mut responses: Vec<LlmResponse> = (0..AgentConfig::default().max_turns - 1)
            .map(|i| read_call(&format!("r{i}")))
            .collect();
        responses.push(draw_call("d1"));
        responses.push(thesis_call(100_100.0, 100_000.0, 100_400.0));
        responses.push(thesis_call(100_100.0, 100_000.0, 100_400.0));
        let llm = Arc::new(ScriptedClient::new(responses));
        let agent = Agent::new(llm.clone(), SkillLibrary::new(), AgentConfig::default());

        let request = AskRequest::new("BTCUSDT", "teach me this structure")
            .with_drawings(
                DrawingsContext::new(Arc::new(NoDrawings), "test-user").with_writer(writer),
            )
            .with_captures(captures)
            .with_teaching(true);
        let answer = agent
            .ask(&request, &source)
            .await
            .expect("the answer lands rather than dying at the turn limit");

        let skipped = answer
            .thesis
            .provenance
            .iter()
            .filter(|row| row.tool == "review_marked_charts")
            .count();
        assert_eq!(
            skipped, 1,
            "exactly one record of the pass that never ran: {:?}",
            answer.thesis.provenance
        );
        // The refusal is one, not two: the model is never punished twice for the
        // same omission.
        assert_eq!(
            marked_refusals(&llm),
            1,
            "the duty must not refuse the same omission twice"
        );
    }

    /// A screen that answers every capture the moment it is asked, because the
    /// duty cares whether a marked frame landed, not how long it took. It holds
    /// no state: the run's own trace is the record of what was asked.
    struct AnsweringCaptures;

    #[async_trait]
    impl crate::captures::ChartCaptureSource for AnsweringCaptures {
        async fn take(&self, capture_id: &str) -> Option<ChartScreenshot> {
            Some(ChartScreenshot {
                media_type: "image/png".into(),
                data: "aGVsbG8=".into(),
                label: Some(format!("{capture_id} shot")),
            })
        }
    }

    /// The marked pass as one tool call, modelled on `draw_call`.
    fn marked_call(id: &str) -> LlmResponse {
        LlmResponse {
            message: Message {
                role: crate::llm_client::Role::Assistant,
                content: vec![ContentBlock::ToolUse {
                    id: id.into(),
                    name: "review_marked_charts".into(),
                    input: json!({}),
                }],
            },
            stop_reason: StopReason::ToolUse,
            usage: Usage::default(),
        }
    }

    fn read_call(id: &str) -> LlmResponse {
        LlmResponse {
            message: Message {
                role: crate::llm_client::Role::Assistant,
                content: vec![ContentBlock::ToolUse {
                    id: id.into(),
                    name: "get_candles".into(),
                    input: json!({"symbol": "BTCUSDT", "timeframe": "5m"}),
                }],
            },
            stop_reason: StopReason::ToolUse,
            usage: Usage::default(),
        }
    }

    /// The exact live failure from the first field run: the model spent every
    /// analysis turn reading, reached the answer phase with the drawing duty
    /// still owed, and needed the drawing tools *there* -- refusing them in
    /// the answer phase ends the run with no thesis and a bare chart.
    #[tokio::test]
    async fn the_answer_phase_still_allows_drawing_while_the_duty_is_owed() {
        let source = Fixture::new();
        let writer = Arc::new(RecordingWriter::default());
        let analysis_turns = AgentConfig::default().max_turns;
        let mut responses: Vec<LlmResponse> = (0..analysis_turns)
            .map(|i| read_call(&format!("r{i}")))
            .collect();
        // First answer-phase turn: the model draws. It must RUN, not refuse.
        responses.push(draw_call("d1"));
        // Second: it submits, and the duty discharged, the thesis lands.
        responses.push(thesis_call(100_100.0, 100_000.0, 100_400.0));
        let llm = Arc::new(ScriptedClient::new(responses));
        let agent = Agent::new(
            llm.clone(),
            SkillLibrary::from_skills(vec![drawing_skill()]),
            AgentConfig::default(),
        );

        let answer = agent
            .ask(&drawing_request(writer.clone()), &source)
            .await
            .expect("the duty discharged in the answer phase, then the thesis");

        let created = writer.created.lock().expect("lock poisoned").clone();
        assert!(
            created.iter().any(|drawing| drawing.kind == "rect"),
            "the drawing made in the answer phase must land: {created:?}"
        );
        assert_eq!(answer.turns, analysis_turns + 2);

        // The first answer-phase request announced submit + the drawing
        // family, with Any choice -- not the forced submit-only set.
        let requests = llm.requests();
        let answer_phase = &requests[analysis_turns];
        let announced: Vec<&str> = answer_phase.tools.iter().map(|t| t.name.as_str()).collect();
        assert!(announced.contains(&"submit_thesis"), "{announced:?}");
        assert!(announced.contains(&"create_drawing"), "{announced:?}");
        assert!(
            matches!(answer_phase.tool_choice, Some(ToolChoice::Any)),
            "owed duty keeps the choice open: {:?}",
            answer_phase.tool_choice
        );
    }

    /// Answers an id only once it has been asked `needed + 1` times, so a poller
    /// that finishes one capture before starting the next never sees any of the
    /// later ones -- which is the whole difference this function exists for.
    /// `needed: usize::MAX` never answers, which is how the miss test is taken.
    struct SlowSource {
        counts: std::sync::Mutex<std::collections::HashMap<String, usize>>,
        asked: std::sync::Mutex<Vec<String>>,
        needed: usize,
    }

    impl SlowSource {
        fn new(needed: usize) -> Self {
            Self {
                counts: std::sync::Mutex::new(std::collections::HashMap::new()),
                asked: std::sync::Mutex::new(Vec::new()),
                needed,
            }
        }
    }

    #[async_trait::async_trait]
    impl ChartCaptureSource for SlowSource {
        async fn take(&self, capture_id: &str) -> Option<ChartScreenshot> {
            let mut counts = self.counts.lock().expect("lock poisoned");
            let count = counts.entry(capture_id.into()).or_insert(0);
            *count += 1;
            self.asked
                .lock()
                .expect("lock poisoned")
                .push(capture_id.into());
            if *count > self.needed {
                return Some(ChartScreenshot {
                    media_type: "image/png".into(),
                    data: "p".into(),
                    label: Some(format!("{capture_id} shot")),
                });
            }
            None
        }
    }

    #[tokio::test]
    async fn six_captures_are_waited_on_together_not_one_after_another() {
        let source = SlowSource::new(1); // each id lands on its second ask
        let mut outstanding = vec![
            CaptureRequest {
                id: "a".into(),
                timeframe: "1w".into(),
                marked: true,
            },
            CaptureRequest {
                id: "b".into(),
                timeframe: "1d".into(),
                marked: true,
            },
        ];
        let settled = poll_captures(&source, &mut outstanding, 4, std::time::Duration::ZERO).await;

        assert_eq!(settled.len(), 2, "both frames settle in one loop");
        assert!(outstanding.is_empty());
        assert!(
            settled.iter().all(|(_, shot)| shot.is_some()),
            "{settled:?}"
        );
        // Interleaved: a serial poller would read ["a","a","a",.. ,"b",..].
        let order = source.asked.lock().expect("lock poisoned").clone();
        assert_eq!(
            order,
            vec!["a", "b", "a", "b"],
            "round-robin, not one then the other"
        );
    }

    #[tokio::test]
    async fn a_frame_that_never_answers_is_reported_not_dropped() {
        let source = SlowSource::new(usize::MAX);
        let mut outstanding = vec![CaptureRequest {
            id: "c".into(),
            timeframe: "5m".into(),
            marked: true,
        }];
        let settled = poll_captures(&source, &mut outstanding, 2, std::time::Duration::ZERO).await;
        assert_eq!(
            settled.len(),
            1,
            "the run still owes the model an answer about it"
        );
        assert!(settled[0].1.is_none());
        assert!(
            outstanding.is_empty(),
            "a missed frame is not asked again next turn"
        );
    }
}

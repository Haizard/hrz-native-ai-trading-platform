//! # `ai-agent`
//!
//! Orchestrates LLM reasoning **over structured market data** -- never over raw
//! calculation (principle #2).
//!
//! ## The non-negotiable boundary
//!
//! The agent calls tools that return numbers; it never computes the numbers
//! itself. If a question needs a calculation that is not yet a tool, the answer
//! is to add it to `analytics-core` and expose a tool -- never to let the model
//! approximate it in prose.
//!
//! ## Phase 5 deliverables (`docs/09-AI-AGENT-SYSTEM.md`)
//!
//! * [`tools`] -- registry over analytics-core/backtester with strict JSON
//!   schemas (`analyze_timeframe`, `get_volume_profile`, `detect_absorption`,
//!   `backtest_similar_setups`, ...).
//! * [`llm_client`] -- provider-agnostic `LlmClient` trait, plus the Bedrock
//!   Converse provider in [`providers`].
//! * [`skills`] -- contextual skill retrieval (never wholesale prompt stuffing).
//! * [`multi_timeframe`] -- the 1D -> 4H -> 1H -> 5M ladder.
//! * [`chart_context`] -- what the user is *looking at*, so a question about
//!   "this level" is answered about the viewport rather than the latest bar.
//! * [`thesis`] -- the explainable `TradeThesis`.
//! * [`agent`] -- the orchestration loop, and NL -> validated Strategy DSL.
//!
//! In the thesis, the prose `narrative` is generated **from** the structured
//! numeric fields, never the reverse. The numbers are ground truth.

#![deny(missing_docs)]

pub mod agent;
pub mod agent_memory;
// docs/47: the skill-authoring interview -- pure-language skills the agent
// itself detects with at runtime.
pub mod authoring;
pub mod captures;
// docs/39: where the registry's declared answers meet the window's observed
// facts, so a tool result can carry its provenance.
pub mod capability_view;
mod context_budget;
pub mod evidence;
pub mod chart_context;
pub mod error;
pub mod llm_client;
pub mod multi_timeframe;
pub mod modes;
pub mod progress;
pub mod providers;
pub mod sigv4;
pub mod skills;
pub mod snapshots;
pub mod thesis;
pub mod tools;
pub mod user_drawings;
// The agent's window on the web: `search_web` over the host's SearXNG.
pub mod web_search;

pub use agent::draft_strategy_spec;
pub use agent::{
    Agent, AgentAnswer, AgentConfig, AskRequest, DrawingsContext, EvidenceContext, GeneratedStrategy,
    IndicatorContext, IndicatorReading, MemoryContext, ReviewRequest, SnapshotsContext,
    StrategyRequest, DEFAULT_MAX_ATTEMPTS, DEFAULT_MAX_TURNS, DRAFT_STRATEGY,
};
pub use modes::{AgentMode, ModeReport};

pub use evidence::{EvidenceReceipt, MarkovEvidenceWriter, NewEvidence};

pub use agent_memory::{
    facts_from_thesis, render_recall, MemoryRow, MemorySource, MemoryWriter, NewMemory,
    MAX_CONTENT_CHARS, RECALL_LIMIT,
};
pub use authoring::{
    AuthorAnswer, AuthorDocument, AuthorImage, AuthorRequest, AuthoringContext, ChatTurn,
    SavedSkill, SkillWriter,
};
pub use capability_view::{CapabilityView, SkillVerdict};
pub use captures::{CapturesContext, ChartCaptureSource};
pub use chart_context::{
    ChartContext, ChartScreenshot, DrawnLevel, MAX_DRAWINGS, MAX_SCREENSHOT_BYTES,
    SCREENSHOT_MEDIA_TYPES,
};
pub use error::AgentError;
pub use llm_client::{
    ContentBlock, GeneratedImage, LlmClient, LlmRequest, LlmResponse, Message, Role, StopReason,
    ToolCall, ToolChoice, ToolResult, ToolSpec, Usage,
};
pub use multi_timeframe::{LadderView, TimeframeLadder};
pub use progress::{NoProgress, Progress, ProgressSink};
pub use providers::bedrock::{BedrockClient, BedrockConfig};
pub use providers::openai_compat::{AuthStyle, OpenAiCompatClient, OpenAiCompatConfig};
pub use providers::{from_deployment_env, ProviderId};
pub use skills::{
    AppliesTo, ArtifactKind, CapabilityNeed, CapabilityRequirements, FallbackAccept, FallbackRule,
    Skill, SkillKind, SkillLibrary, SkillQuery,
};
pub use snapshots::{ChartSnapshot, NewSnapshot, SnapshotStore};
pub use strategy_dsl::StrategyDocument;
pub use thesis::{Bias, CheckStatus, ConditionCheck, PriceRange, ToolTrace};

pub use thesis::{PriceZone, TradeThesis};
pub use tools::{
    structure_digest, BacktestRunner, BacktestSummary, MarketDataSource, ToolContext, ToolRegistry,
};
pub use user_drawings::{
    AgentPoint, DrawingProvenance, DrawingWriter, NewAgentDrawing, StoredDrawing, UserDrawing,
    UserDrawingsSource,
};
pub use web_search::{WebImage, WebSearchHit, WebSearcher};

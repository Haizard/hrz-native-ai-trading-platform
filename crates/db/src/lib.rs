//! # `db`
//!
//! PostgreSQL access layer: connection pool configuration, embedded migrations
//! and (from Phase 1) the query models.
//!
//! ## Connection
//!
//! The database is a managed PostgreSQL instance (Northflank). The only thing
//! this crate needs is a `DATABASE_URL`; nothing about the host is hardcoded.
//! Load it from the environment (see `.env.example`):
//!
//! ```text
//! DATABASE_URL=postgres://user:password@host:5432/ai_trading?sslmode=require
//! ```
//!
//! ## Status
//!
//! Phase 0: pool wired and health-checkable, not yet used by any feature code.

#![deny(missing_docs)]

pub mod agent_memory;
pub mod auto_setups;
pub mod bots;
pub mod broker_accounts;
pub mod chart_sessions;
pub mod chart_snapshots;
pub mod chats;
pub mod community;
pub mod config;
pub mod core_analytics;
pub mod discipline_guard;
pub mod drawings;
pub mod error;
pub mod indicator_workspaces;
pub mod live;
pub mod loading;
pub mod market;
pub mod market_source;
pub mod markov_evidence;
pub mod models;
pub mod opportunity_memory;
pub mod paper;
pub mod pattern_library;
pub mod platform_algo;
pub mod platform_algo_lab;
pub mod platform_algo_models;
pub mod provider_configs;
pub mod pump;
pub mod repositories;
pub mod retention;
pub mod skills;
pub mod strategies;
pub mod subscriptions;
pub mod users;
pub mod watch;
pub mod workspace_state;

pub use markov_evidence::{
    get_evidence, insert_evidence, list_evidence, list_unsettled, settle, settle_with_market,
    MarkovEvidenceRow, NewMarkovEvidence, Settlement,
};

pub use platform_algo::{
    close_position as close_platform_position, create_bot as create_platform_algo_bot,
    create_run as create_platform_algo_run, delete_bot as delete_platform_algo_bot,
    find_bot_by_name as find_platform_algo_bot_by_name,
    finish_run as finish_platform_algo_run, get_bot as get_platform_algo_bot,
    get_open_position as get_platform_open_position,
    insert_decision as insert_platform_algo_decision, insert_order as insert_platform_order,
    insert_position as insert_platform_position,
    insert_slave_report as insert_platform_slave_report,
    last_filled_order_ns as last_platform_order_ns, list_bots as list_platform_algo_bots,
    list_open_positions as list_platform_open_positions, list_orders as list_platform_orders,
    list_positions as list_platform_positions, list_runs as list_platform_algo_runs,
    realized_pnl_since as platform_realized_pnl_since,
    realized_pnl_total as platform_realized_pnl_total,
    recent_order_client_ids as recent_platform_order_client_ids,
    set_bot_capital as set_platform_bot_capital, NewPlatformAlgoBot, NewPlatformDecision,
    NewPlatformOrder, NewPlatformPosition, NewPlatformSlaveReport, PlatformAlgoBotRow,
    PlatformAlgoRunRow, PlatformOrderRow, PlatformPositionRow,
};

pub use auto_setups::{
    delete_setup as delete_auto_setup, insert_setup as insert_auto_setup,
    list_active_setups as list_active_auto_setups, list_setups as list_auto_setups,
    settle_setup as settle_auto_setup, AutoSetupRow, NewAutoSetup,
};
pub use agent_memory::{
    forget as forget_memory, recall as recall_memories, remember, MemoryRow, NewMemory,
    MAX_MEMORIES as AGENT_MEMORY_CAP,
};
pub use provider_configs::{
    delete_provider_config, find_provider_config, provider_config_key, upsert_provider_config,
    NewProviderConfig, ProviderConfigRow, SealedProviderKey,
};

pub use bots::{
    create_bot, delete_bot, find_bot_by_key, get_bot, list_bots, set_status, BotRow, STATUSES,
};
pub use broker_accounts::{
    broker_account_for_bot, broker_account_secrets, count_bots_for_broker_account,
    create_broker_account, delete_broker_account, get_broker_account, list_broker_accounts,
    set_bot_broker_account, set_broker_account_status, BrokerAccountRow, NewBrokerAccount,
    SealedKeyMaterial, STATUSES as BROKER_ACCOUNT_STATUSES,
};
pub use chart_sessions::{
    create_chart_session, delete_chart_session, get_chart_session, list_chart_panels,
    list_chart_sessions, update_chart_session, ChartPanelRow, ChartSessionRow, NewChartPanel,
    NewChartSession,
};
pub use chart_snapshots::{
    get_chart_snapshot, insert_chart_snapshot, list_chart_snapshots, ChartSnapshotRow,
    NewChartSnapshot,
};
pub use chats::{
    append_turn, conversation_owned, create_conversation, delete_conversation, get_conversation,
    list_conversations, list_turns, ConversationSummary, NewTurn, TurnRow, MAX_CONVERSATIONS,
};
pub use community::{
    count_author_indicators, count_community_installs, create_community_indicator,
    create_community_version, get_community_indicator, get_community_indicator_by_id,
    get_community_install, get_community_version, install_community_indicator,
    list_author_indicators, list_community_indicators, list_community_installs,
    list_community_versions, report_community_indicator, update_community_indicator,
    update_community_install, CommunityIndicatorRow, CommunityInstallRow, CommunityListItem,
    CommunityVersionRow, InstallOutcome, NewCommunityItem, NewCommunityVersion, UpdateOutcome,
};
pub use config::DatabaseConfig;
pub use core_analytics::{
    insert_prediction as insert_core_prediction,
    list_predictions as list_core_predictions,
    list_settled_predictions as list_settled_core_predictions,
    settle_prediction as settle_core_prediction, CorePredictionRow, NewCorePrediction,
};
pub use drawings::{
    create_drawing, delete_drawing, list_drawings, no_options, points_from_json, update_drawing,
    DrawingRow, NewDrawing, StoredPoint, KINDS as DRAWING_KINDS,
};
pub use error::DbError;
pub use indicator_workspaces::{
    approve_indicator_bot_draft, count_indicator_alert_preferences, create_indicator_bot_draft,
    create_indicator_revision, create_indicator_workspace, create_indicator_workspace_message,
    delete_indicator_workspace, get_indicator_bot_draft, get_indicator_revision,
    get_indicator_workspace, indicator_alert_preference_exists,
    list_enabled_indicator_alert_preferences, list_indicator_alert_preferences,
    list_indicator_bot_drafts, list_indicator_revisions, list_indicator_workspace_messages,
    list_indicator_workspaces, restore_indicator_revision, set_indicator_alert_preference,
    set_indicator_bot_draft_bot_id, update_indicator_workspace_memory, EnabledAlertPreference,
    IndicatorAlertPreference, IndicatorBotDraftRow, IndicatorRevisionRow,
    IndicatorWorkspaceMessageRow, IndicatorWorkspaceRow,
};
pub use indicator_workspaces::{
    broadcast_symbol_room_message, join_symbol_room, leave_symbol_room,
    list_symbol_room_advocates, list_symbol_room_messages, symbol_room_advocate_exists,
    SymbolRoomAdvocateRow, SymbolRoomMessageRow,
};
pub use live::{
    list_live_orders, open_live_orders, opted_in_venues, record_live_order, record_venue_opt_in,
    update_live_order, LiveOrderRow, TERMINAL_STATUSES,
};
pub use loading::{coverage, load_timeframe_series, warn_about_short_series, MIN_COVERAGE};
pub use market::{
    best_bid_ask, latest_orderbook, latest_orderbook_from_source, list_symbols,
    orderbook_history_from_source, orderbook_snapshot_count, orderbook_snapshot_count_from_source, orderbooks_at,
    orderbooks_at_from_source, trade_flow_buckets, trade_flow_buckets_from_source, SymbolCoverage,
    TimeframeCoverage, TradeFlowBucket,
};
pub use market_source::MarketDataSource;
pub use models::Database;
pub use opportunity_memory::{
    insert_opportunity as insert_memory_opportunity,
    list_opportunities as list_memory_opportunities,
    settle_opportunity as settle_memory_opportunity, NewOpportunity, OpportunityRow,
};
pub use paper::{
    bot_summary, count_audit_events, count_executed_trades, create_owner, find_or_create_strategy,
    find_user_by_email, insert_audit_events, insert_bot, insert_executed_trades,
    list_bot_notifications, purge_bot, purge_owner, purge_owners_with_prefix, recent_decisions,
    set_bot_status, strategy_paper_record, AuditEvent, BotSummary, ExecutedTrade, Notification,
    StrategyPaperRecord,
};
pub use pattern_library::{delete_pattern, insert_pattern, list_patterns, NewPattern, PatternRow};
pub use repositories::TradeCoverage;
pub use repositories::{
    dt_to_ns, insert_orderbook_snapshots_from_source, insert_trades_from_source,
    load_trades_from_source, ns_to_dt,
};
pub use retention::{
    delete_older_than as retention_delete_older_than, run as run_retention, spawn_retention_task,
    Cutoff, RetentionPolicy, RetentionReport, Table as RetentionTable, BATCH as RETENTION_BATCH,
    DEFAULT_ORDERBOOK_DAYS, DEFAULT_TRADES_DAYS, RETENTION_INTERVAL_SECS,
};
pub use skills::{
    create_skill, delete_skill, list_skills, skill_version_exists, SkillRow, MAX_SKILLS,
};
pub use strategies::{
    count_bots_for_strategy, create_backtest, create_strategy, delete_strategy, get_backtest,
    get_strategy, list_backtests, list_strategies, newest_backtest_for_symbol, BacktestRow,
    StrategyRow,
};
pub use subscriptions::{
    consume_usage, count_active_bots, count_chart_sessions, count_enabled_watch_monitors,
    count_watch_monitors, get_subscription, record_billing_event, set_cancel_at_period_end,
    upsert_subscription, usage_for_period, SubscriptionRow, SubscriptionWrite, UsageRow,
};
pub use users::{create_user, delete_user, find_by_email, find_by_id, normalize_email, UserRow};
pub use workspace_state::{get_workspace_state, put_workspace_state};

/// Embedded migrations from `crates/db/migrations`.
///
/// `sqlx::migrate!` reads the directory at **compile time**, so a missing or
/// renamed migration file is a build error rather than a runtime surprise.
pub static MIGRATIONS: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

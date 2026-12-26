//! Top-down research and strategy adapters. Research outputs remain non-voting
//! until independently validated against out-of-sample results.
use crate::runner::{Slave, SlaveContext};
use crate::slave::{FrameFinding, SlaveDirection, SlaveReport};
use analytics_core::advanced_research::analyze_frame;
use analytics_core::hierarchical_state_space::{
    analyze_coupled_states, CoupledStateConfig, LatentState,
};
use analytics_core::market_mechanics::{simulate_participants, SimulationConfig};
use analytics_core::neuro_market::{encode, RepresentationConfig};
use analytics_core::specialized_strategies::{analyze_specialized_ladder, strategy_for_symbol};

fn context_report(id: &str, ctx: &SlaveContext<'_>, data: serde_json::Value) -> SlaveReport {
    SlaveReport {
        slave_id: id.into(),
        symbol: ctx.symbol.into(),
        as_of_ns: ctx.as_of_ns,
        ladder: ctx.ladder.clone(),
        direction: SlaveDirection::Neutral,
        strength: 0.0,
        confidence: 0.0,
        vote_eligible: false,
        veto: false,
        per_frame: Vec::new(),
        cross_frame: data,
        setup: None,
        data_quality: serde_json::json!({"ok":true}),
        limitations: vec![
            "Research context only; predictive value requires independent validation".into(),
        ],
        evidence: Vec::new(),
    }
}

/// Instrument-specific CRT, MSNR and Boom/Crash strategy profiles.
pub struct SpecializedStrategySlave;
impl Slave for SpecializedStrategySlave {
    fn id(&self) -> &'static str {
        "specialized_strategy"
    }
    fn analyze(&self, ctx: &SlaveContext<'_>) -> SlaveReport {
        let Some(strategy) = strategy_for_symbol(ctx.symbol) else {
            return SlaveReport::unavailable(
                self.id(),
                ctx.symbol,
                ctx.as_of_ns,
                ctx.ladder.clone(),
                "no specialized profile for this symbol",
            );
        };
        let result = analyze_specialized_ladder(ctx.observation, strategy);
        let mut report = context_report(
            self.id(),
            ctx,
            serde_json::to_value(&result).unwrap_or_default(),
        );
        report.direction = match result.finest_setup.as_ref().map(|s| s.direction_bias) {
            Some(v) if v > 0.0 => SlaveDirection::Bullish,
            Some(v) if v < 0.0 => SlaveDirection::Bearish,
            _ => SlaveDirection::Neutral,
        };
        report.setup = result
            .finest_setup
            .as_ref()
            .and_then(|s| serde_json::to_value(s).ok());
        report.per_frame = result
            .frames
            .iter()
            .map(|f| FrameFinding {
                timeframe: f.timeframe.to_string(),
                bias: match f.setup.as_ref().map(|s| s.direction_bias) {
                    Some(v) if v > 0.0 => SlaveDirection::Bullish,
                    Some(v) if v < 0.0 => SlaveDirection::Bearish,
                    _ => SlaveDirection::Neutral,
                },
                strength: if f.setup.is_some() { 0.5 } else { 0.0 },
                notes: f
                    .setup
                    .as_ref()
                    .map(|s| s.reasons.clone())
                    .unwrap_or_default(),
                metrics: serde_json::to_value(f).unwrap_or_default(),
            })
            .collect();
        report.strength = if result.higher_timeframe_conflict {
            0.0
        } else if result.finest_setup.is_some() {
            0.5
        } else {
            0.0
        };
        report.vote_eligible = !result.higher_timeframe_conflict && result.finest_setup.is_some();
        report.confidence = report.strength;
        report
    }
}

/// Coupled hidden-state and switching Kalman research.
pub struct StateSpaceCouplingSlave;
impl Slave for StateSpaceCouplingSlave {
    fn id(&self) -> &'static str {
        "state_space_coupling"
    }
    fn vote_eligible(&self) -> bool {
        false
    }
    fn analyze(&self, ctx: &SlaveContext<'_>) -> SlaveReport {
        let returns: Vec<Vec<f64>> = ctx
            .observation
            .frames
            .iter()
            .map(|f| {
                f.completed()
                    .windows(2)
                    .filter(|p| p[0].close > 0.0 && p[1].close > 0.0)
                    .map(|p| (p[1].close / p[0].close).ln())
                    .collect()
            })
            .collect();
        let Some(result) = analyze_coupled_states(&returns, &CoupledStateConfig::default()) else {
            return SlaveReport::unavailable(
                self.id(),
                ctx.symbol,
                ctx.as_of_ns,
                ctx.ladder.clone(),
                "insufficient returns",
            );
        };
        let kalman = result.frames.last().and_then(|frame| {
            returns.last().and_then(|r| {
                analytics_core::hierarchical_state_space::switching_kalman(
                    r,
                    &frame
                        .probabilities
                        .iter()
                        .map(|p| {
                            let i = (0..3).max_by(|a, b| p[*a].total_cmp(&p[*b])).unwrap_or(1);
                            LatentState::from_index(i)
                        })
                        .collect::<Vec<_>>(),
                    1.0,
                    0.01,
                    0.1,
                )
            })
        });
        context_report(
            self.id(),
            ctx,
            serde_json::json!({"coupled":result,"switching_kalman":kalman}),
        )
    }
}

/// Advanced deterministic research over each completed timeframe.
pub struct ResearchAdvancedSlave;
impl Slave for ResearchAdvancedSlave {
    fn id(&self) -> &'static str {
        "research_advanced"
    }
    fn vote_eligible(&self) -> bool {
        false
    }
    fn analyze(&self, ctx: &SlaveContext<'_>) -> SlaveReport {
        let frames: Vec<_> = ctx
            .observation
            .frames
            .iter()
            .map(|f| analyze_frame(f, None))
            .collect();
        context_report(
            self.id(),
            ctx,
            serde_json::json!({"frames":frames,
            "cross_scale":analytics_core::advanced_research::analyze_cross_scale(ctx.observation)}),
        )
    }
}

/// Fixed OHLC representation research.
pub struct NeuroMarketSlave;
impl Slave for NeuroMarketSlave {
    fn id(&self) -> &'static str {
        "neuro_market"
    }
    fn vote_eligible(&self) -> bool {
        false
    }
    fn analyze(&self, ctx: &SlaveContext<'_>) -> SlaveReport {
        let frames: Vec<_> = ctx
            .observation
            .frames
            .iter()
            .map(|f| encode(f, &RepresentationConfig::default()))
            .collect();
        context_report(
            self.id(),
            ctx,
            serde_json::json!({"representations":frames,"trained":false}),
        )
    }
}

/// Research lab includes complexity, volatility and information estimators.
pub struct ResearchComplexitySlave;
impl Slave for ResearchComplexitySlave {
    fn id(&self) -> &'static str {
        "research_complexity"
    }
    fn vote_eligible(&self) -> bool {
        false
    }
    fn analyze(&self, ctx: &SlaveContext<'_>) -> SlaveReport {
        let report = analytics_core::research_lab::run_lab(
            ctx.observation,
            &analytics_core::research_lab::LabConfig::default(),
        );
        context_report(
            self.id(),
            ctx,
            serde_json::to_value(report).unwrap_or_default(),
        )
    }
}

/// Cross-market causal discovery requires independent synchronized market series.
pub struct CausalDiscoverySlave;
impl Slave for CausalDiscoverySlave {
    fn id(&self) -> &'static str {
        "research_causal"
    }
    fn vote_eligible(&self) -> bool {
        false
    }
    fn analyze(&self, ctx: &SlaveContext<'_>) -> SlaveReport {
        use analytics_core::causal_discovery::{
            discover_lagged_causal_candidates, CausalDiscoveryConfig,
        };
        let Some(inputs) = ctx.research else {
            return SlaveReport::unavailable(
                self.id(),
                ctx.symbol,
                ctx.as_of_ns,
                ctx.ladder.clone(),
                "no cross-market inputs",
            );
        };
        let mut reports = Vec::new();
        for frame in &ctx.observation.frames {
            let own: std::collections::BTreeMap<_, _> =
                frame.completed().iter().map(|c| (c.open_time, c)).collect();
            for (name, candles) in &inputs.cross_market {
                if name.eq_ignore_ascii_case(ctx.symbol) {
                    continue;
                }
                let pairs: Vec<_> = candles
                    .iter()
                    .filter(|c| {
                        c.timeframe == frame.timeframe
                            && c.open_time.saturating_add(c.timeframe.nanos()) <= ctx.as_of_ns
                    })
                    .filter_map(|c| own.get(&c.open_time).map(|a| ((*a).clone(), c.clone())))
                    .collect();
                let a: Vec<_> = pairs.iter().map(|p| p.0.clone()).collect();
                let b: Vec<_> = pairs.iter().map(|p| p.1.clone()).collect();
                if let Ok(report) = discover_lagged_causal_candidates(
                    &[(ctx.symbol, &a), (name, &b)],
                    CausalDiscoveryConfig::default(),
                ) {
                    reports.push(serde_json::json!({"timeframe":frame.timeframe,"report":report}));
                }
            }
        }
        if reports.is_empty() {
            return SlaveReport::unavailable(
                self.id(),
                ctx.symbol,
                ctx.as_of_ns,
                ctx.ladder.clone(),
                "insufficient aligned cross-market history",
            );
        }
        context_report(self.id(), ctx, serde_json::json!({"reports":reports}))
    }
}

/// Participant simulation is a scenario, never an observed participant identity.
pub struct AgentSimulationSlave;
impl Slave for AgentSimulationSlave {
    fn id(&self) -> &'static str {
        "agent_simulation"
    }
    fn vote_eligible(&self) -> bool {
        false
    }
    fn analyze(&self, ctx: &SlaveContext<'_>) -> SlaveReport {
        let Some(last) = ctx
            .observation
            .frames
            .last()
            .and_then(|f| f.completed().last())
        else {
            return SlaveReport::unavailable(
                self.id(),
                ctx.symbol,
                ctx.as_of_ns,
                ctx.ladder.clone(),
                "no completed candles",
            );
        };
        let bars = simulate_participants(&SimulationConfig {
            start_price: last.close,
            ..Default::default()
        });
        context_report(self.id(), ctx, serde_json::json!({"scenario":bars}))
    }
}

/// Options positioning needs an actual options chain.
pub struct OptionsPositioningSlave;
impl Slave for OptionsPositioningSlave {
    fn id(&self) -> &'static str {
        "research_options"
    }
    fn vote_eligible(&self) -> bool {
        false
    }
    fn analyze(&self, ctx: &SlaveContext<'_>) -> SlaveReport {
        let Some(inputs) = ctx.research else {
            return SlaveReport::unavailable(
                self.id(),
                ctx.symbol,
                ctx.as_of_ns,
                ctx.ladder.clone(),
                "options chain not supplied",
            );
        };
        let reports: Vec<_> = inputs
            .options
            .iter()
            .filter(|c| c.symbol.eq_ignore_ascii_case(ctx.symbol) && c.expiry_ns > ctx.as_of_ns)
            .filter_map(analytics_core::options_positioning::analyze_positioning)
            .collect();
        if reports.is_empty() {
            return SlaveReport::unavailable(
                self.id(),
                ctx.symbol,
                ctx.as_of_ns,
                ctx.ladder.clone(),
                "no matching options chain",
            );
        }
        context_report(
            self.id(),
            ctx,
            serde_json::json!({"positioning":reports,"limitation":"Dealer gamma is a proxy"}),
        )
    }
}

/// Per-symbol trained logistic and neural model, evaluated on its own timeframe.
pub struct TrainedModelSlave;
impl Slave for TrainedModelSlave {
    fn id(&self) -> &'static str {
        "trained_model"
    }
    fn vote_eligible(&self) -> bool {
        false
    }
    fn analyze(&self, ctx: &SlaveContext<'_>) -> SlaveReport {
        let unavailable = |reason: &str| {
            SlaveReport::unavailable(
                self.id(),
                ctx.symbol,
                ctx.as_of_ns,
                ctx.ladder.clone(),
                reason,
            )
        };
        let mut frames = Vec::new();
        let mut findings = Vec::new();
        for frame in &ctx.observation.frames {
            let Some(model) =
                crate::training::get_model(ctx.symbol, Some(&frame.timeframe.to_string()))
            else {
                continue;
            };
            if model.trained_at_ns > ctx.as_of_ns {
                continue;
            }
            let Some(features) = crate::training::latest_features(frame.completed()) else {
                continue;
            };
            let prediction = crate::training::predict(&model, &features);
            let direction = match prediction.direction {
                1 => SlaveDirection::Bullish,
                -1 => SlaveDirection::Bearish,
                _ => SlaveDirection::Neutral,
            };
            let hmm = model.hierarchical_hmm.as_ref().and_then(|hmm| {
                let (high, low) = crate::training::paired_returns(frame.completed());
                hierarchical_intelligence::filter_fitted(hmm, &high, &low)
            });
            frames.push(FrameFinding {
                timeframe: frame.timeframe.to_string(),
                bias: direction,
                strength: prediction.strength,
                notes: vec![format!("holdout accuracy {}", model.holdout_accuracy)],
                metrics: serde_json::json!({"prediction":prediction,"version":model.version,"hierarchical_hmm_posterior":hmm}),
            });
            findings.push(serde_json::json!({"timeframe":frame.timeframe,"holdout_accuracy":model.holdout_accuracy}));
        }
        if frames.is_empty() {
            return unavailable("no point-in-time trained model matching the symbol and ladder");
        }
        let mut report = context_report(self.id(), ctx, serde_json::json!({"models":findings}));
        report.direction = frames
            .last()
            .map(|f| f.bias)
            .unwrap_or(SlaveDirection::Unknown);
        report.strength = frames.last().map(|f| f.strength).unwrap_or(0.0);
        report.per_frame = frames;
        report
    }
}

/// Execution models require sequenced L2 snapshots and queue observations.
pub struct MicrostructureExecutionSlave;
impl Slave for MicrostructureExecutionSlave {
    fn id(&self) -> &'static str {
        "microstructure_execution"
    }
    fn vote_eligible(&self) -> bool {
        false
    }
    fn analyze(&self, ctx: &SlaveContext<'_>) -> SlaveReport {
        let Some(inputs) = ctx.research else {
            return SlaveReport::unavailable(
                self.id(),
                ctx.symbol,
                ctx.as_of_ns,
                ctx.ladder.clone(),
                "L2 history not supplied",
            );
        };
        let books: Vec<_> = inputs
            .books
            .iter()
            .filter(|b| b.symbol.eq_ignore_ascii_case(ctx.symbol) && b.timestamp <= ctx.as_of_ns)
            .cloned()
            .collect();
        let trades: Vec<_> = ctx
            .trades_by_timeframe
            .last()
            .map(|(_, t)| t.clone())
            .unwrap_or_default();
        let Some(report) = crate::microstructure::analyze_books(&books, &trades, ctx.as_of_ns)
        else {
            return SlaveReport::unavailable(
                self.id(),
                ctx.symbol,
                ctx.as_of_ns,
                ctx.ladder.clone(),
                "insufficient valid L2 history",
            );
        };
        context_report(
            self.id(),
            ctx,
            serde_json::to_value(report).unwrap_or_default(),
        )
    }
}

/// Per-symbol strategy policy and discovery over scanner opportunities.
pub struct StrategyIntelligenceSlave;
impl Slave for StrategyIntelligenceSlave {
    fn id(&self) -> &'static str {
        "strategy_intelligence"
    }
    fn vote_eligible(&self) -> bool {
        false
    }
    fn analyze(&self, ctx: &SlaveContext<'_>) -> SlaveReport {
        use analytics_core::opportunity_scanner::{scan_instrument, InstrumentProfile};
        use analytics_core::strategy_intelligence::{
            discover_strategies, unify_opportunities, ChartIntelligenceConfig,
        };
        let Some(frame) = ctx.observation.frames.last() else {
            return SlaveReport::unavailable(
                self.id(),
                ctx.symbol,
                ctx.as_of_ns,
                ctx.ladder.clone(),
                "no frames",
            );
        };
        let profile = InstrumentProfile::new(
            ctx.symbol,
            ctx.observation.frames.iter().map(|f| f.timeframe).collect(),
        );
        let scan = scan_instrument(&profile, ctx.observation, "1.0");
        let config = ChartIntelligenceConfig::new(ctx.symbol, frame.timeframe);
        let candidates: Vec<_> = scan.candidate.into_iter().collect();
        let setups: Vec<_> = scan.setup.into_iter().collect();
        let opportunities = unify_opportunities(
            &config,
            analytics_core::hierarchy::Direction::Neutral,
            false,
            &[],
            &candidates,
            &setups,
        );
        let discovery = discover_strategies(&opportunities, 1);
        context_report(
            self.id(),
            ctx,
            serde_json::json!({"policy":config,"opportunities":opportunities,"discovery":discovery,
            "limitation":"Discovery reflects this observation only"}),
        )
    }
}


/// Optional point-in-time neural research from the isolated training service.
pub struct NeuralResearchSlave;
fn screened_neural_probabilities(
    models: &[serde_json::Value], as_of_ns: i64, ladder: &[String],
) -> std::collections::BTreeMap<String, Vec<f64>> {
    let mut by_frame = std::collections::BTreeMap::<String, Vec<f64>>::new();
    for model in models {
        let accuracy = model.get("holdout_accuracy").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let windows = model.get("holdout_windows").and_then(|v| v.as_u64()).unwrap_or(0);
        let trained = model.get("trained_at_ns").and_then(|v| v.as_i64());
        let probability = model.get("probability_up").and_then(|v| v.as_f64());
        let timeframe = model.get("timeframe").and_then(|v| v.as_str());
        if let (Some(p), Some(tf), Some(trained)) = (probability, timeframe, trained) {
            if trained <= as_of_ns && ladder.iter().any(|t| t == tf) && accuracy >= 0.55
                && windows >= 50 && (0.0..=1.0).contains(&p) {
                by_frame.entry(tf.to_string()).or_default().push(p);
            }
        }
    }
    by_frame
}
impl Slave for NeuralResearchSlave {
    fn id(&self) -> &'static str { "neural_research" }
    fn analyze(&self, ctx: &SlaveContext<'_>) -> SlaveReport {
        let value = ctx.research.and_then(|r| r.neural.as_ref());
        let models = value.and_then(|v| v.get("models")).and_then(|v| v.as_array());
        let Some(models) = models else {
            return SlaveReport::unavailable(self.id(), ctx.symbol, ctx.as_of_ns,
                ctx.ladder.clone(), "neural worker is unavailable or not configured");
        };
        if models.is_empty() {
            return SlaveReport::unavailable(self.id(), ctx.symbol, ctx.as_of_ns,
                ctx.ladder.clone(), "no point-in-time neural artifacts match this symbol and ladder");
        }
        let by_frame = screened_neural_probabilities(models, ctx.as_of_ns, &ctx.ladder);
        let direction = |p: f64| if p > 0.55 { SlaveDirection::Bullish }
            else if p < 0.45 { SlaveDirection::Bearish } else { SlaveDirection::Neutral };
        let mut report = context_report(self.id(), ctx, serde_json::json!({"models": models}));
        let mut probabilities = Vec::new();
        for timeframe in &ctx.ladder {
            let Some(values) = by_frame.get(timeframe) else { continue; };
            let p = values.iter().sum::<f64>() / values.len() as f64;
            probabilities.push(p);
            report.per_frame.push(FrameFinding {
                timeframe: timeframe.clone(), bias: direction(p), strength: (2.0 * p - 1.0).abs(),
                notes: vec!["Mean probability of models passing the holdout screen".into()],
                metrics: serde_json::json!({"probability_up":p,"models":values.len()}),
            });
        }
        if !probabilities.is_empty() {
            let p = probabilities.iter().sum::<f64>() / probabilities.len() as f64;
            report.direction = direction(p);
            report.strength = (2.0 * p - 1.0).abs();
            report.confidence = report.strength;
            report.vote_eligible = matches!(report.direction, SlaveDirection::Bullish | SlaveDirection::Bearish);
        }
        report.limitations = vec!["Voting requires explicit slave configuration. Holdout screening is preliminary and does not establish profitability.".into()];
        report
    }
}

#[cfg(test)]
mod neural_tests {
    use super::screened_neural_probabilities;
    #[test]
    fn screen_rejects_future_small_and_unmatched_models() {
        let models = vec![
            serde_json::json!({"timeframe":"5m","trained_at_ns":10,"holdout_accuracy":0.6,"holdout_windows":50,"probability_up":0.8}),
            serde_json::json!({"timeframe":"5m","trained_at_ns":21,"holdout_accuracy":0.6,"holdout_windows":50,"probability_up":0.8}),
            serde_json::json!({"timeframe":"5m","trained_at_ns":10,"holdout_accuracy":0.6,"holdout_windows":49,"probability_up":0.8}),
            serde_json::json!({"timeframe":"1h","trained_at_ns":10,"holdout_accuracy":0.6,"holdout_windows":50,"probability_up":0.8}),
        ];
        let result = screened_neural_probabilities(&models, 20, &["5m".into()]);
        assert_eq!(result.get("5m").unwrap(), &vec![0.8]);
        assert_eq!(result.len(), 1);
    }
}

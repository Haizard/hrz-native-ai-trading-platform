//! Optional, authenticated neural research service. Fail closed when unavailable.
use analytics_core::types::{Candle, OrderBookSnapshot, Timeframe};
use serde_json::{json, Value};
use std::sync::LazyLock;
use std::time::Duration;

pub const ARCHITECTURES: &[&str] = &[
    "cnn",
    "transformer",
    "vae",
    "lstm",
    "gru",
    "s4",
    "s4d",
    "mamba",
    "jepa",
    "deep_clustering",
    "anomaly",
    "ohlc_encoder",
    "deeplob",
];

static CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(3))
        .build()
        .expect("valid neural HTTP client")
});

fn endpoint() -> Option<(String, String)> {
    let url = std::env::var("PLATFORM_NEURAL_URL").ok()?;
    let token = std::env::var("PLATFORM_NEURAL_TOKEN").ok()?;
    let parsed = reqwest::Url::parse(&url).ok()?;
    if token.is_empty()
        || !matches!(parsed.scheme(), "http" | "https")
        || parsed.host_str().is_none()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return None;
    }
    Some((url.trim_end_matches('/').to_string(), token))
}

pub fn configured() -> bool {
    endpoint().is_some()
}

pub async fn health() -> Value {
    let Some((url, token)) = endpoint() else {
        return json!({"status":"not_configured"});
    };
    let response = CLIENT
        .get(format!("{url}/health"))
        .bearer_auth(token)
        .timeout(Duration::from_secs(2))
        .send()
        .await;
    match response {
        Ok(r) if r.status().is_success() => match r.json::<Value>().await {
            Ok(data) => json!({"status":"ok","details":data}),
            Err(_) => json!({"status":"invalid_response"}),
        },
        _ => json!({"status":"unavailable"}),
    }
}

pub fn valid_architectures(names: &[String]) -> bool {
    let mut seen = std::collections::HashSet::new();
    !names.is_empty()
        && names
            .iter()
            .all(|name| ARCHITECTURES.contains(&name.as_str()) && seen.insert(name.as_str()))
}

async fn post(path: &str, body: Value, timeout: Duration) -> Result<Value, String> {
    let (url, token) = endpoint().ok_or("neural worker is not configured")?;
    let response = CLIENT
        .post(format!("{url}/{path}"))
        .bearer_auth(token)
        .timeout(timeout)
        .json(&body)
        .send()
        .await
        .map_err(|_| "neural worker request failed".to_string())?;
    let status = response.status();
    let value: Value = response
        .json()
        .await
        .map_err(|_| "invalid neural worker response".to_string())?;
    if !status.is_success() {
        return Err(format!(
            "neural worker returned {status}: {}",
            value
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("request rejected")
        ));
    }
    Ok(value)
}

pub async fn train(
    source: &str,
    symbol: &str,
    tf: Timeframe,
    candles: &[Candle],
    books: &[OrderBookSnapshot],
    architectures: &[String],
    epochs: usize,
    horizon: usize,
    as_of_ns: i64,
) -> Result<Value, String> {
    let candles = &candles[candles.len().saturating_sub(5000)..];
    let books = &books[books.len().saturating_sub(5000)..];
    post(
        "train",
        json!({"source":source,"symbol":symbol,"timeframe":tf.to_string(),"candles":candles,
        "books":books,"architectures":architectures,"epochs":epochs,"horizon":horizon,
        "as_of_ns":as_of_ns}),
        Duration::from_secs(3600),
    )
    .await
}

pub async fn backtest(
    source: &str,
    symbol: &str,
    tf: Timeframe,
    candles: &[Candle],
    books: &[OrderBookSnapshot],
    architectures: &[String],
    epochs: usize,
    horizon: usize,
    cost_bps: f64,
    as_of_ns: i64,
) -> Result<Value, String> {
    let candles = &candles[candles.len().saturating_sub(5000)..];
    let books = &books[books.len().saturating_sub(5000)..];
    post(
        "backtest",
        json!({"source":source,"symbol":symbol,"timeframe":tf.to_string(),
        "candles":candles,"books":books,"architectures":architectures,"epochs":epochs,
        "horizon":horizon,"cost_bps":cost_bps,"as_of_ns":as_of_ns}),
        Duration::from_secs(3600),
    )
    .await
}

/// Generate point-in-time predictions for the portfolio simulator in one worker job.
pub async fn portfolio_replay(
    source: &str, symbol: &str, series: &[(Timeframe, Vec<Candle>)],
    books: &[OrderBookSnapshot], architectures: &[String], mode: &str,
    epochs: usize, every: usize, minimum: usize, min_completed: usize, as_of_ns: i64,
) -> Result<Value, String> {
    let (_, finest) = series.iter().min_by_key(|(tf, _)| tf.nanos()).ok_or("empty ladder")?;
    let finest_tf = series.iter().min_by_key(|(tf, _)| tf.nanos()).unwrap().0;
    let mut times: Vec<_> = finest.iter().filter(|c| c.open_time.saturating_add(finest_tf.nanos()) <= as_of_ns)
        .map(|c| c.open_time.saturating_add(finest_tf.nanos())).collect();
    times.sort_unstable();
    times.dedup();
    let times = &times[min_completed.min(times.len())..];
    let mut frames = Vec::new();
    for (tf, candles) in series {
        let mut completed: Vec<_> = candles.iter().filter(|c| c.open_time.saturating_add(tf.nanos()) <= as_of_ns
            && c.symbol.eq_ignore_ascii_case(symbol)).collect();
        completed.sort_by_key(|c| c.open_time);
        completed.dedup_by_key(|c| c.open_time);
        frames.push(json!({"timeframe":tf.to_string(),"duration_ns":tf.nanos(),"candles":completed}));
    }
    post("replay", json!({"source":source,"symbol":symbol,"frames":frames,"books":books,
        "architectures":architectures,"mode":mode,"epochs":epochs,"horizon":4,
        "retrain_every":every,"min_history":minimum,"decision_times":times,"as_of_ns":as_of_ns}),
        Duration::from_secs(3600)).await
}

pub async fn predict(
    source: &str,
    symbol: &str,
    series: &[(Timeframe, Vec<Candle>)],
    books: &[OrderBookSnapshot],
    as_of_ns: i64,
) -> Result<Value, String> {
    if !configured() {
        return Ok(Value::Null);
    }
    let frames: Vec<_> = series
        .iter()
        .map(|(tf, candles)| {
            let mut completed: Vec<_> = candles
                .iter()
                .filter(|c| {
                    c.open_time.saturating_add(tf.nanos()) <= as_of_ns
                        && c.symbol.eq_ignore_ascii_case(symbol)
                })
                .collect();
            completed.sort_by_key(|c| c.open_time);
            completed.dedup_by_key(|c| c.open_time);
            let tail = &completed[completed.len().saturating_sub(33)..];
            json!({"timeframe":tf.to_string(),"candles":tail})
        })
        .collect();
    let books = &books[books.len().saturating_sub(32)..];
    post(
        "predict",
        json!({"source":source,"symbol":symbol,"frames":frames,"books":books,"as_of_ns":as_of_ns}),
        Duration::from_millis(1500),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn validates_architectures() {
        assert!(valid_architectures(&["cnn".into(), "deeplob".into()]));
        assert!(!valid_architectures(&[]));
        assert!(!valid_architectures(&["cnn".into(), "cnn".into()]));
        assert!(!valid_architectures(&["unknown".into()]));
    }
}

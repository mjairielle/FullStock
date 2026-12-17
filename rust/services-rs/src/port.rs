//! The Rust port of `backend/services/`.

#![forbid(unsafe_code)]

#[path = "port/pinned.rs"]
mod pinned;

use std::collections::BTreeMap;

use chrono::{DateTime, Datelike, Duration, NaiveDate, NaiveDateTime, Utc};
use serde_json::{Map, Value, json};

const LOW_DEMAND_TREND_THRESHOLD: f64 = -10.0;

fn now_utc() -> DateTime<Utc> {
    let ms = pinned::now_ms() as i64;
    DateTime::from_timestamp_millis(ms).unwrap_or_else(Utc::now)
}

fn utc_now_iso() -> String {
    let dt = now_utc();
    if dt.timestamp_subsec_nanos() == 0 {
        dt.format("%Y-%m-%dT%H:%M:%SZ").to_string()
    } else {
        dt.format("%Y-%m-%dT%H:%M:%S%.6fZ").to_string()
    }
}

fn parse_iso_utc(val: &Value) -> Option<DateTime<Utc>> {
    let raw = val.as_str()?.trim();
    if raw.is_empty() {
        return None;
    }
    let normalized = if raw.ends_with("+00:00Z") {
        raw[..raw.len() - 1].to_string()
    } else if let Some(prefix) = raw.strip_suffix('Z') {
        format!("{prefix}+00:00")
    } else {
        raw.to_string()
    };

    if let Ok(dt) = DateTime::parse_from_rfc3339(&normalized) {
        return Some(dt.with_timezone(&Utc));
    }
    for fmt in [
        "%Y-%m-%d %H:%M:%S%.f%:z",
        "%Y-%m-%dT%H:%M:%S%.f%:z",
        "%Y-%m-%d %H:%M:%S%:z",
        "%Y-%m-%dT%H:%M:%S%:z",
        "%Y-%m-%d %H:%M:%S%.f%z",
        "%Y-%m-%dT%H:%M:%S%.f%z",
    ] {
        if let Ok(dt) = DateTime::parse_from_str(&normalized, fmt) {
            return Some(dt.with_timezone(&Utc));
        }
    }
    for fmt in [
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%d %H:%M:%S",
    ] {
        if let Ok(ndt) = NaiveDateTime::parse_from_str(&normalized, fmt) {
            return Some(ndt.and_utc());
        }
    }
    NaiveDate::parse_from_str(&normalized, "%Y-%m-%d")
        .ok()
        .and_then(|d| d.and_hms_opt(0, 0, 0))
        .map(|ndt| ndt.and_utc())
}

fn as_f64(val: &Value) -> Option<f64> {
    match val {
        Value::Number(n) => n.as_f64(),
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        _ => None,
    }
}

fn field_f64(map: &Map<String, Value>, key: &str, default: f64) -> f64 {
    map.get(key).and_then(as_f64).unwrap_or(default)
}

fn round2(x: f64) -> f64 {
    (x * 100.0).round_ties_even() / 100.0
}

fn req_obj<'a>(val: Option<&'a Value>, ctx: &str) -> Result<&'a Map<String, Value>, String> {
    match val {
        Some(Value::Object(m)) => Ok(m),
        _ => Err(format!("TypeError: {ctx} must be a dict")),
    }
}

fn is_truthy_obj(val: &Option<Value>) -> Option<&Map<String, Value>> {
    match val {
        Some(Value::Object(m)) if !m.is_empty() => Some(m),
        _ => None,
    }
}

fn sales_slice(sales: Option<&Value>) -> Result<&[Value], String> {
    match sales {
        Some(Value::Array(items)) => Ok(items.as_slice()),
        None | Some(Value::Null) => Ok(&[]),
        _ => Err("TypeError: sales must be a list".into()),
    }
}

fn sale_qty(item: &Value) -> Result<f64, String> {
    let obj = item
        .as_object()
        .ok_or_else(|| "TypeError: sale record must be a dict".to_string())?;
    obj.get("qty_sold")
        .and_then(as_f64)
        .ok_or_else(|| "KeyError: 'qty_sold'".to_string())
}

fn lead_time_days(sku: &Option<Value>) -> i64 {
    let lt = sku
        .as_ref()
        .and_then(Value::as_object)
        .and_then(|m| m.get("lead_time_days"))
        .and_then(as_f64)
        .map(|v| v as i64)
        .filter(|&v| v != 0)
        .unwrap_or(7);
    lt.max(1)
}

fn split_sales_qty(sales: &[Value], cutoff: DateTime<Utc>) -> Result<(f64, f64), String> {
    let mut recent = 0.0;
    let mut prior = 0.0;
    for s in sales {
        let Some(dt) = s.get("sale_date").and_then(parse_iso_utc) else {
            continue;
        };
        let q = sale_qty(s)?;
        if dt >= cutoff {
            recent += q;
        } else {
            prior += q;
        }
    }
    Ok((recent, prior))
}

/// Port of `daily_demand_simple` (`backend/services/calculations.py:43`).
pub fn daily_demand_simple(
    _sku_id: Value,
    _store_id: Value,
    days: i64,
    _sales: Option<Value>,
) -> Result<Value, String> {
    if days <= 0 {
        return Ok(json!(0));
    }
    let sales = sales_slice(_sales.as_ref())?;
    let mut total = 0.0;
    for s in sales {
        total += sale_qty(s)?;
    }
    Ok(json!(total / days as f64))
}

/// Port of `daily_demand_weighted` (`backend/services/calculations.py:49`).
pub fn daily_demand_weighted(
    _sku_id: Value,
    _store_id: Value,
    days: i64,
    _sales: Option<Value>,
) -> Result<Value, String> {
    if days <= 0 {
        return Ok(json!(0));
    }
    let sales = sales_slice(_sales.as_ref())?;
    let split = now_utc() - Duration::days(days.div_euclid(2));
    let (recent, prior) = split_sales_qty(sales, split)?;
    Ok(json!(((recent * 1.5) + prior) / days as f64))
}

/// Port of `calc_safety_stock` (`backend/services/calculations.py:57`).
pub fn calc_safety_stock(
    _sku_id: Value,
    _store_id: Value,
    _service_level: f64,
    _sales: Option<Value>,
    _sku: Option<Value>,
) -> Result<Value, String> {
    let sales = sales_slice(_sales.as_ref())?;
    let today = now_utc().date_naive();
    let mut daily_qtys = [0.0_f64; 30];

    for s in sales {
        let Some(dt) = s.get("sale_date").and_then(parse_iso_utc) else {
            continue;
        };
        let offset = (today - dt.date_naive()).num_days();
        if (0..30).contains(&offset) {
            daily_qtys[offset as usize] += sale_qty(s)?;
        }
    }

    let mean = daily_qtys.iter().sum::<f64>() / 30.0;
    let variance = daily_qtys.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / 30.0;
    let std_dev = variance.sqrt();
    let lt = lead_time_days(&_sku) as f64;
    let ss = (1.65 * std_dev * lt.sqrt()).round_ties_even() as i64;
    Ok(json!(ss.max(1)))
}

fn resolve_daily_demand(
    sku_id: &Value,
    store_id: &Value,
    sales: &Option<Value>,
    daily_demand: &Option<Value>,
) -> Result<f64, String> {
    if let Some(d) = daily_demand.as_ref().and_then(as_f64) {
        return Ok(d);
    }
    let val = daily_demand_simple(sku_id.clone(), store_id.clone(), 30, sales.clone())?;
    Ok(as_f64(&val).unwrap_or(0.0))
}

/// Port of `calc_eoq` (`backend/services/calculations.py:83`).
pub fn calc_eoq(
    sku_id: Value,
    store_id: Value,
    _sales: Option<Value>,
    _sku: Option<Value>,
    _daily_demand: Option<Value>,
) -> Result<Value, String> {
    let avg_daily = resolve_daily_demand(&sku_id, &store_id, &_sales, &_daily_demand)?;
    let d = avg_daily * 365.0;
    let Some(sku) = is_truthy_obj(&_sku) else {
        return Ok(json!(0));
    };
    let s = field_f64(sku, "order_cost", 0.0);
    let h = field_f64(sku, "hold_cost_annual", 0.0);
    if d <= 0.0 || s <= 0.0 || h <= 0.0 {
        return Ok(json!(0));
    }
    Ok(json!(((2.0 * d * s) / h).sqrt().round_ties_even() as i64))
}

/// Port of `calc_rop` (`backend/services/calculations.py:101`).
pub fn calc_rop(
    sku_id: Value,
    store_id: Value,
    _sales: Option<Value>,
    _sku: Option<Value>,
    _safety_stock: Option<Value>,
    _daily_demand: Option<Value>,
) -> Result<Value, String> {
    let avg_daily = resolve_daily_demand(&sku_id, &store_id, &_sales, &_daily_demand)?;
    let lt = lead_time_days(&_sku) as f64;
    if avg_daily <= 0.0 {
        return Ok(json!(((lt * 0.2).ceil() as i64).max(1)));
    }
    let ss = match _safety_stock.as_ref().and_then(as_f64) {
        Some(v) => v,
        None => {
            let v = calc_safety_stock(sku_id, store_id, 0.95, _sales, _sku)?;
            as_f64(&v).unwrap_or(1.0)
        }
    };
    Ok(json!((((avg_daily * lt) + ss).ceil() as i64).max(1)))
}

/// Port of `calc_days_of_cover` (`backend/services/calculations.py:124`).
pub fn calc_days_of_cover(
    sku_id: Value,
    store_id: Value,
    _sales: Option<Value>,
    _qty_on_hand: Option<Value>,
    _daily_demand: Option<Value>,
) -> Result<Value, String> {
    let qty = _qty_on_hand.as_ref().and_then(as_f64).unwrap_or(0.0);
    let d = resolve_daily_demand(&sku_id, &store_id, &_sales, &_daily_demand)?;
    if d <= 0.0 {
        Ok(json!(999))
    } else {
        Ok(json!(round2(qty / d)))
    }
}

/// Port of `calc_trend` (`backend/services/calculations.py:143`).
pub fn calc_trend(
    _sku_id: Value,
    _store_id: Value,
    window1: i64,
    window2: i64,
    _sales: Option<Value>,
) -> Result<Value, String> {
    let sales = sales_slice(_sales.as_ref())?;
    let cutoff = now_utc() - Duration::days(window1);
    let (recent_qty, prior_qty) = split_sales_qty(sales, cutoff)?;
    let avg_recent = recent_qty / window1 as f64;
    let avg_prior = prior_qty / window2 as f64;
    if avg_prior == 0.0 {
        Ok(json!(0))
    } else {
        Ok(json!(round2(
            ((avg_recent - avg_prior) / avg_prior) * 100.0
        )))
    }
}

/// Port of `calc_all_metrics` (`backend/services/calculations.py:160`).
pub fn calc_all_metrics(
    sku_id: Value,
    store_id: Value,
    _sku: Option<Value>,
    _sales_30d: Option<Value>,
    _qty_on_hand: Option<Value>,
    _persist: bool,
) -> Result<Value, String> {
    let sales_30d_list = sales_slice(_sales_30d.as_ref())?;
    let cutoff_28d = now_utc() - Duration::days(28);
    let sales_28d = Value::Array(
        sales_30d_list
            .iter()
            .filter(|s| {
                s.get("sale_date")
                    .and_then(parse_iso_utc)
                    .is_some_and(|dt| dt >= cutoff_28d)
            })
            .cloned()
            .collect(),
    );

    let sales_30d_opt = Some(Value::Array(sales_30d_list.to_vec()));
    let avg_daily =
        daily_demand_simple(sku_id.clone(), store_id.clone(), 30, sales_30d_opt.clone())?;
    let weighted =
        daily_demand_weighted(sku_id.clone(), store_id.clone(), 30, sales_30d_opt.clone())?;
    let ss = calc_safety_stock(
        sku_id.clone(),
        store_id.clone(),
        0.95,
        sales_30d_opt.clone(),
        _sku.clone(),
    )?;
    let eoq = calc_eoq(
        sku_id.clone(),
        store_id.clone(),
        sales_30d_opt.clone(),
        _sku.clone(),
        Some(avg_daily.clone()),
    )?;
    let rop = calc_rop(
        sku_id.clone(),
        store_id.clone(),
        sales_30d_opt.clone(),
        _sku,
        Some(ss.clone()),
        Some(avg_daily.clone()),
    )?;
    let doc = calc_days_of_cover(
        sku_id.clone(),
        store_id.clone(),
        sales_30d_opt,
        _qty_on_hand,
        Some(avg_daily.clone()),
    )?;
    let trend = calc_trend(sku_id.clone(), store_id.clone(), 14, 14, Some(sales_28d))?;

    let mut out = Map::new();
    out.insert("sku_id".into(), sku_id);
    out.insert("store_id".into(), store_id);
    out.insert("timestamp".into(), Value::String(utc_now_iso()));
    out.insert("daily_demand_simple".into(), avg_daily);
    out.insert("daily_demand_weighted".into(), weighted);
    out.insert("safety_stock".into(), ss);
    out.insert("eoq".into(), eoq);
    out.insert("rop".into(), rop);
    out.insert("days_of_cover".into(), doc);
    out.insert("trend_14d".into(), trend);
    Ok(Value::Object(out))
}

/// Port of `get_fresh_metrics_map` (`backend/services/calculations.py:205`).
pub fn get_fresh_metrics_map(_store_id: Value, _records: Option<Value>) -> Result<Value, String> {
    let records = sales_slice(_records.as_ref())?;
    let now = now_utc();
    let mut fresh = Map::new();
    for m in records {
        let Some(obj) = m.as_object() else {
            return Err("TypeError: metric record must be a dict".into());
        };
        let Some(ts) = obj.get("timestamp").and_then(parse_iso_utc) else {
            continue;
        };
        let elapsed_secs = (now - ts)
            .num_microseconds()
            .map_or(f64::INFINITY, |us| us as f64 / 1_000_000.0);
        if elapsed_secs < 3600.0 {
            let sku_id = obj
                .get("sku_id")
                .and_then(Value::as_str)
                .ok_or_else(|| "KeyError: 'sku_id'".to_string())?;
            fresh.insert(sku_id.to_string(), m.clone());
        }
    }
    Ok(Value::Object(fresh))
}

/// Port of `check_stock_alert` (`backend/services/alerts.py:15`).
pub fn check_stock_alert(
    _sku_id: Value,
    _store_id: Value,
    metrics: Option<Value>,
    qty_on_hand: Option<Value>,
) -> Result<Value, String> {
    let m = req_obj(metrics.as_ref(), "metrics")?;
    let rop = m
        .get("rop")
        .and_then(as_f64)
        .ok_or_else(|| "KeyError: 'rop'".to_string())?;
    let qty = qty_on_hand.as_ref().and_then(as_f64).unwrap_or(0.0);

    let sev = if qty <= 0.0 {
        "critical"
    } else if qty < rop {
        "warning"
    } else if qty < rop * 2.0 {
        "info"
    } else {
        "ok"
    };
    Ok(Value::String(sev.into()))
}

/// Port of `get_buy_recommendation` (`backend/services/alerts.py:33`).
pub fn get_buy_recommendation(
    sku_id: Value,
    store_id: Value,
    metrics: Option<Value>,
    qty_on_hand: Option<Value>,
    _severity: Option<Value>,
) -> Result<Value, String> {
    let m = req_obj(metrics.as_ref(), "metrics")?;
    let sev = match _severity {
        Some(Value::String(s)) => s,
        _ => {
            let v = check_stock_alert(sku_id, store_id, metrics.clone(), qty_on_hand)?;
            v.as_str().unwrap_or("ok").to_string()
        }
    };
    let eoq_val = m.get("eoq").ok_or_else(|| "KeyError: 'eoq'".to_string())?;
    let eoq = as_f64(eoq_val).ok_or_else(|| "TypeError: eoq must be numeric".to_string())?;
    let trend = m
        .get("trend_14d")
        .and_then(as_f64)
        .ok_or_else(|| "KeyError: 'trend_14d'".to_string())?;
    let low_demand = trend < LOW_DEMAND_TREND_THRESHOLD;

    let (should_buy, qty_to_buy, reason) = if sev == "ok" {
        (
            false,
            json!(0),
            if low_demand {
                "Declining demand, no buy"
            } else {
                "Sufficient stock, no buy"
            },
        )
    } else if eoq <= 0.0 {
        (
            false,
            json!(0),
            "No recent demand or EOQ unavailable, no buy",
        )
    } else {
        let msg = match sev.as_str() {
            "warning" => "Stock below ROP",
            "critical" => "Stock out! Critical situation",
            "info" => "Low stock, reordering soon",
            _ => "",
        };
        (true, eoq_val.clone(), msg)
    };

    let mut out = Map::new();
    out.insert("should_buy".into(), Value::Bool(should_buy));
    out.insert("qty_to_buy".into(), qty_to_buy);
    out.insert("low_demand_flag".into(), Value::Bool(low_demand));
    out.insert("reason".into(), Value::String(reason.into()));
    Ok(Value::Object(out))
}

/// Port of `build_alert` (`backend/services/alerts.py:69`).
pub fn build_alert(
    sku_id: Value,
    store_id: Value,
    _sku: Option<Value>,
    _qty_on_hand: Option<Value>,
    _metrics: Option<Value>,
) -> Result<Value, String> {
    let Some(sku) = is_truthy_obj(&_sku) else {
        return Ok(Value::Null);
    };
    let product_name = sku
        .get("product_name")
        .ok_or_else(|| "KeyError: 'product_name'".to_string())?
        .clone();
    let qty_val = _qty_on_hand.unwrap_or_else(|| json!(0));
    let m = req_obj(_metrics.as_ref(), "metrics")?;
    let rop = m
        .get("rop")
        .ok_or_else(|| "KeyError: 'rop'".to_string())?
        .clone();
    let eoq = m
        .get("eoq")
        .ok_or_else(|| "KeyError: 'eoq'".to_string())?
        .clone();
    let doc = m
        .get("days_of_cover")
        .ok_or_else(|| "KeyError: 'days_of_cover'".to_string())?
        .clone();
    let trend = m
        .get("trend_14d")
        .ok_or_else(|| "KeyError: 'trend_14d'".to_string())?
        .clone();

    let sev_val = check_stock_alert(
        sku_id.clone(),
        store_id.clone(),
        _metrics.clone(),
        Some(qty_val.clone()),
    )?;
    let rec = get_buy_recommendation(
        sku_id.clone(),
        store_id.clone(),
        _metrics,
        Some(qty_val.clone()),
        Some(sev_val.clone()),
    )?;
    let rec_obj = rec
        .as_object()
        .ok_or_else(|| "TypeError: invalid recommendation".to_string())?;

    let mut out = Map::new();
    out.insert("sku_id".into(), sku_id);
    out.insert("store_id".into(), store_id);
    out.insert("product_name".into(), product_name);
    out.insert("qty_on_hand".into(), qty_val);
    out.insert("rop".into(), rop);
    out.insert("eoq".into(), eoq);
    out.insert("days_of_cover".into(), doc);
    out.insert("trend_14d".into(), trend);
    out.insert("severity".into(), sev_val);
    out.insert(
        "should_buy".into(),
        rec_obj
            .get("should_buy")
            .cloned()
            .unwrap_or(Value::Bool(false)),
    );
    out.insert(
        "qty_to_buy".into(),
        rec_obj.get("qty_to_buy").cloned().unwrap_or(json!(0)),
    );
    out.insert(
        "low_demand_flag".into(),
        rec_obj
            .get("low_demand_flag")
            .cloned()
            .unwrap_or(Value::Bool(false)),
    );
    out.insert(
        "reason".into(),
        rec_obj
            .get("reason")
            .cloned()
            .unwrap_or_else(|| Value::String(String::new())),
    );
    out.insert("timestamp".into(), Value::String(utc_now_iso()));
    Ok(Value::Object(out))
}

fn fit_ols(xs: &[[f64; 3]], ys: &[f64]) -> (f64, [f64; 3]) {
    let n = ys.len();
    if n == 0 {
        return (0.0, [0.0; 3]);
    }
    let nf = n as f64;
    let mut mx = [0.0; 3];
    for r in xs {
        for j in 0..3 {
            mx[j] += r[j];
        }
    }
    for v in &mut mx {
        *v /= nf;
    }
    let my = ys.iter().sum::<f64>() / nf;

    let mut mat = [[0.0; 4]; 3];
    for (row, &y) in xs.iter().zip(ys) {
        let dx = [row[0] - mx[0], row[1] - mx[1], row[2] - mx[2]];
        let dy = y - my;
        for i in 0..3 {
            for j in 0..3 {
                mat[i][j] += dx[i] * dx[j];
            }
            mat[i][3] += dx[i] * dy;
        }
    }
    for (i, row) in mat.iter_mut().enumerate() {
        row[i] += 1e-9;
    }

    for i in 0..3 {
        let mut piv = i;
        let mut best = mat[i][i].abs();
        for (r, row) in mat.iter().enumerate().skip(i + 1) {
            if row[i].abs() > best {
                best = row[i].abs();
                piv = r;
            }
        }
        mat.swap(i, piv);
        let diag = mat[i][i];
        for c in &mut mat[i][i..4] {
            *c /= diag;
        }
        for r in 0..3 {
            if r != i {
                let fac = mat[r][i];
                for j in i..4 {
                    mat[r][j] -= fac * mat[i][j];
                }
            }
        }
    }

    let w = [mat[0][3], mat[1][3], mat[2][3]];
    let bias = my - (w[0] * mx[0] + w[1] * mx[1] + w[2] * mx[2]);
    (bias, w)
}

/// Port of `predict_demand` (`backend/services/ml_forecasting.py:45`).
pub fn predict_demand(
    sku_id: Value,
    store_id: Value,
    days_ahead: i64,
    _sales: Option<Value>,
    _metrics: Option<Value>,
) -> Result<Value, String> {
    let sales = sales_slice(_sales.as_ref())?;
    if sales.is_empty() {
        return fallback_prediction(sku_id, store_id, days_ahead, _metrics);
    }

    let mut daily: BTreeMap<NaiveDate, f64> = BTreeMap::new();
    for s in sales {
        let Some(dt) = s.get("sale_date").and_then(parse_iso_utc) else {
            continue;
        };
        let qty = s.get("qty_sold").and_then(as_f64).unwrap_or(0.0);
        *daily.entry(dt.date_naive()).or_insert(0.0) += qty;
    }

    if daily.len() < 10 {
        return fallback_prediction(sku_id, store_id, days_ahead, _metrics);
    }

    let today = now_utc().date_naive();
    let Some(&min_date) = daily.keys().next() else {
        return fallback_prediction(sku_id, store_id, days_ahead, _metrics);
    };
    let max_sale_date = daily.keys().next_back().copied().unwrap_or(today);
    let end_date = max_sale_date.max(today);
    let span = (end_date - min_date).num_days() + 1;

    let mut xs = Vec::with_capacity(span.max(0) as usize);
    let mut ys = Vec::with_capacity(span.max(0) as usize);
    for i in 0..span {
        let d = min_date + Duration::days(i);
        xs.push([
            d.weekday().num_days_from_monday() as f64,
            d.day() as f64,
            i as f64,
        ]);
        ys.push(*daily.get(&d).unwrap_or(&0.0));
    }

    let (bias, w) = fit_ols(&xs, &ys);
    let mut total = 0.0;
    for step in 1..=days_ahead {
        let d = today + Duration::days(step);
        let pred = bias
            + w[0] * (d.weekday().num_days_from_monday() as f64)
            + w[1] * (d.day() as f64)
            + w[2] * ((d - min_date).num_days() as f64);
        if pred > 0.0 {
            total += pred;
        }
    }
    Ok(json!(total as i64))
}

/// Port of `fallback_prediction` (`backend/services/ml_forecasting.py:84`).
pub fn fallback_prediction(
    _sku_id: Value,
    _store_id: Value,
    days_ahead: i64,
    _metrics: Option<Value>,
) -> Result<Value, String> {
    let m = req_obj(_metrics.as_ref(), "metrics")?;
    let daily = field_f64(m, "daily_demand_simple", 0.0);
    let trend = field_f64(m, "trend_14d", 0.0);
    let factor = (1.0 + (trend / 100.0)).max(0.0);
    Ok(json!((daily * days_ahead as f64 * factor) as i64))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_legacy_and_z_timestamps() {
        let a = parse_iso_utc(&json!("2023-11-10T10:00:00+00:00Z")).expect("valid +00:00Z");
        let b = parse_iso_utc(&json!("2023-11-10T10:00:00Z")).expect("valid Z");
        assert_eq!(a, b);
        assert!(parse_iso_utc(&json!("not-a-date")).is_none());
    }

    #[test]
    fn round_half_to_even_matches_python() {
        assert_eq!(2.5_f64.round_ties_even(), 2.0);
        assert_eq!(3.5_f64.round_ties_even(), 4.0);
        assert_eq!(round2(1.005), 1.0);
    }

    #[test]
    fn alert_thresholds_and_ols_work() {
        let m = json!({"rop": 50, "eoq": 100, "trend_14d": 0});
        assert_eq!(
            check_stock_alert(json!("S"), json!("T"), Some(m.clone()), Some(json!(0))).ok(),
            Some(json!("critical"))
        );
        assert_eq!(
            check_stock_alert(json!("S"), json!("T"), Some(m.clone()), Some(json!(49))).ok(),
            Some(json!("warning"))
        );
        assert_eq!(
            check_stock_alert(json!("S"), json!("T"), Some(m.clone()), Some(json!(50))).ok(),
            Some(json!("info"))
        );
        assert_eq!(
            check_stock_alert(json!("S"), json!("T"), Some(m), Some(json!(100))).ok(),
            Some(json!("ok"))
        );

        let xs = [
            [0.0, 1.0, 0.0],
            [1.0, 2.0, 1.0],
            [2.0, 3.0, 2.0],
            [3.0, 4.0, 3.0],
        ];
        let ys = [2.0, 4.0, 6.0, 8.0];
        let (bias, w) = fit_ols(&xs, &ys);
        let pred = bias + w[0] * 4.0 + w[1] * 5.0 + w[2] * 4.0;
        assert!((pred - 10.0).abs() < 1e-6);
    }
}

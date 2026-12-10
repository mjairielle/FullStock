import math
from datetime import datetime, timedelta, timezone
from backend.db.functions import (
    get_records,
    get_records_compound,
    get_one,
    replace_records,
    utc_now_iso,
    parse_iso_utc,
)


def _lead_time(sku):
    return max(1, (sku.get("lead_time_days") or 7) if sku else 7)


def _split_sales_qty(sales, cutoff):
    """Sum quantities before and after `cutoff` UTC datetime."""
    recent_qty = prior_qty = 0
    for s in sales:
        dt = parse_iso_utc(s.get("sale_date"))
        if dt is None:
            continue
        if dt >= cutoff:
            recent_qty += s["qty_sold"]
        else:
            prior_qty += s["qty_sold"]
    return recent_qty, prior_qty


def _get_recent_sales(sku_id, store_id, days):
    """Fetch and filter sales for a SKU/store within the last N days."""
    sales = get_records("sales_log", "sku_id", sku_id)
    cutoff = datetime.now(timezone.utc) - timedelta(days=days)
    return [
        s for s in sales
        if s.get("store_id") == store_id
        and (dt := parse_iso_utc(s.get("sale_date"))) is not None
        and dt >= cutoff
    ]


def daily_demand_simple(sku_id, store_id, days=30, _sales=None):
    """Calculate avg daily demand over last N days."""
    sales = _sales if _sales is not None else _get_recent_sales(sku_id, store_id, days)
    return sum(s["qty_sold"] for s in sales) / days if days > 0 else 0


def daily_demand_weighted(sku_id, store_id, days=30, _sales=None):
    """Calculate weighted avg daily demand (recent sales more weight)."""
    sales = _sales if _sales is not None else _get_recent_sales(sku_id, store_id, days)
    split_point = datetime.now(timezone.utc) - timedelta(days=days // 2)
    recent_qty, prior_qty = _split_sales_qty(sales, split_point)
    return ((recent_qty * 1.5) + prior_qty) / days if days > 0 else 0


def calc_safety_stock(sku_id, store_id, service_level=0.95, _sales=None, _sku=None):
    """Calculate safety stock based on demand variability."""
    recent_sales = (
        _sales if _sales is not None else _get_recent_sales(sku_id, store_id, 30)
    )

    today = datetime.now(timezone.utc).date()
    daily_qtys = [0] * 30
    for s in recent_sales:
        dt = parse_iso_utc(s.get("sale_date"))
        if dt is None:
            continue
        offset = (today - dt.date()).days
        if 0 <= offset < 30:
            daily_qtys[offset] += s["qty_sold"]

    mean_val = sum(daily_qtys) / 30
    variance = sum((x - mean_val) ** 2 for x in daily_qtys) / 30
    std_dev = variance ** 0.5
    sku = _sku if _sku is not None else get_one("skus", "sku_id", sku_id)
    lead_time = _lead_time(sku)

    safety_stock = 1.65 * std_dev * (lead_time ** 0.5)  # 95% service level z-score
    return max(1, round(safety_stock))


def calc_eoq(sku_id, store_id, _sales=None, _sku=None, _daily_demand=None):
    """Calculate Economic Order Quantity."""
    avg_daily = (
        _daily_demand
        if _daily_demand is not None
        else daily_demand_simple(sku_id, store_id, 30, _sales=_sales)
    )
    D = avg_daily * 365
    sku = _sku if _sku is not None else get_one("skus", "sku_id", sku_id)
    if not sku:
        return 0
    S = sku.get("order_cost") or 0
    H = sku.get("hold_cost_annual") or 0
    if D <= 0 or S <= 0 or H <= 0:
        return 0
    return round(((2 * D * S) / H) ** 0.5)


def calc_rop(
    sku_id, store_id, _sales=None, _sku=None, _safety_stock=None, _daily_demand=None
):
    """Calculate Reorder Point using unified safety stock."""
    avg_daily = (
        _daily_demand
        if _daily_demand is not None
        else daily_demand_simple(sku_id, store_id, 30, _sales=_sales)
    )
    sku = _sku if _sku is not None else get_one("skus", "sku_id", sku_id)
    lead_time = _lead_time(sku)

    if avg_daily <= 0:
        return max(1, math.ceil(lead_time * 0.2))

    safety_stock = (
        _safety_stock
        if _safety_stock is not None
        else calc_safety_stock(sku_id, store_id, _sales=_sales, _sku=sku)
    )
    return max(1, math.ceil((avg_daily * lead_time) + safety_stock))


def calc_days_of_cover(
    sku_id, store_id, _sales=None, _qty_on_hand=None, _daily_demand=None
):
    """Calculate Days of Cover based on current stock."""
    if _qty_on_hand is None:
        stock = get_records("stock", "sku_id", sku_id)
        store_stock = next((s for s in stock if s["store_id"] == store_id), None)
        qty_on_hand = store_stock["qty_on_hand"] if store_stock else 0
    else:
        qty_on_hand = _qty_on_hand

    d = (
        _daily_demand
        if _daily_demand is not None
        else daily_demand_simple(sku_id, store_id, 30, _sales=_sales)
    )
    return 999 if d <= 0 else round(qty_on_hand / d, 2)


def calc_trend(sku_id, store_id, window1=14, window2=14, _sales=None):
    """Calculate demand trend (% change between two periods)."""
    recent_sales = (
        _sales
        if _sales is not None
        else _get_recent_sales(sku_id, store_id, window1 + window2)
    )
    cutoff_dt = datetime.now(timezone.utc) - timedelta(days=window1)
    recent_qty, prior_qty = _split_sales_qty(recent_sales, cutoff_dt)

    avg_recent = recent_qty / window1
    avg_prior = prior_qty / window2
    if avg_prior == 0:
        return 0
    return round(((avg_recent - avg_prior) / avg_prior) * 100, 2)


def calc_all_metrics(
    sku_id, store_id, _sku=None, _sales_30d=None, _qty_on_hand=None, _persist=True
):
    """Calculate all metrics and optionally save atomically for this SKU and store."""
    sku = _sku if _sku is not None else get_one("skus", "sku_id", sku_id)
    sales_30d = (
        _sales_30d if _sales_30d is not None else _get_recent_sales(sku_id, store_id, 30)
    )
    cutoff_28d = datetime.now(timezone.utc) - timedelta(days=28)
    sales_28d = [
        s for s in sales_30d
        if (dt := parse_iso_utc(s.get("sale_date"))) is not None and dt >= cutoff_28d
    ]

    avg_daily = daily_demand_simple(sku_id, store_id, _sales=sales_30d)
    safety_stock = calc_safety_stock(sku_id, store_id, _sales=sales_30d, _sku=sku)
    metrics = {
        "sku_id": sku_id,
        "store_id": store_id,
        "timestamp": utc_now_iso(),
        "daily_demand_simple": avg_daily,
        "daily_demand_weighted": daily_demand_weighted(sku_id, store_id, _sales=sales_30d),
        "safety_stock": safety_stock,
        "eoq": calc_eoq(
            sku_id, store_id, _sales=sales_30d, _sku=sku, _daily_demand=avg_daily
        ),
        "rop": calc_rop(
            sku_id,
            store_id,
            _sales=sales_30d,
            _sku=sku,
            _safety_stock=safety_stock,
            _daily_demand=avg_daily,
        ),
        "days_of_cover": calc_days_of_cover(
            sku_id, store_id, _sales=sales_30d, _qty_on_hand=_qty_on_hand, _daily_demand=avg_daily
        ),
        "trend_14d": calc_trend(sku_id, store_id, _sales=sales_28d),
    }

    if _persist:
        replace_records("metrics", {"sku_id": sku_id, "store_id": store_id}, [metrics])
    return metrics


def get_fresh_metrics_map(store_id, _records=None):
    """Return {sku_id: metric} for cached store metrics younger than 1 hour."""
    now = datetime.now(timezone.utc)
    records = _records if _records is not None else get_records("metrics", "store_id", store_id)
    fresh = {}
    for m in records:
        ts = parse_iso_utc(m.get("timestamp"))
        if ts is not None and (now - ts).total_seconds() < 3600:
            fresh[m["sku_id"]] = m
    return fresh


def get_metrics_cached(sku_id, store_id):
    """Fetch metrics from cache if recent."""
    now = datetime.now(timezone.utc)
    for m in get_records_compound("metrics", {"sku_id": sku_id, "store_id": store_id}):
        ts = parse_iso_utc(m.get("timestamp"))
        if ts is not None and (now - ts).total_seconds() < 3600:
            return m
    return None


def get_metrics(sku_id, store_id, use_cache=True):
    """Get metrics, using cache if valid."""
    if use_cache:
        cached = get_metrics_cached(sku_id, store_id)
        if cached:
            return cached
    return calc_all_metrics(sku_id, store_id)


def refresh_all_metrics(store_id):
    """Recompute and atomically persist metrics for all SKUs in a store."""
    skus = get_records("skus", "store_id", store_id)
    if not skus:
        replace_records("metrics", {"store_id": store_id}, [])
        return []

    stock_map = {
        s["sku_id"]: s.get("qty_on_hand", 0)
        for s in get_records("stock", "store_id", store_id)
    }
    cutoff = datetime.now(timezone.utc) - timedelta(days=30)
    sales_by_sku = {}
    for s in get_records("sales_log", "store_id", store_id):
        dt = parse_iso_utc(s.get("sale_date"))
        if dt is not None and dt >= cutoff:
            sales_by_sku.setdefault(s["sku_id"], []).append(s)

    all_metrics = [
        calc_all_metrics(
            sku["sku_id"],
            store_id,
            _sku=sku,
            _sales_30d=sales_by_sku.get(sku["sku_id"], []),
            _qty_on_hand=stock_map.get(sku["sku_id"], 0),
            _persist=False,
        )
        for sku in skus
    ]
    replace_records("metrics", {"store_id": store_id}, all_metrics)
    return all_metrics

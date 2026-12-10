from backend.db.functions import get_records, get_one, replace_records, utc_now_iso
from backend.services.calculations import get_metrics, get_fresh_metrics_map

severity = ["critical", "warning", "info", "ok"]
SEV_RANK = {s: i for i, s in enumerate(severity)}
LOW_DEMAND_TREND_THRESHOLD = -10  # % slope

_BUY_REASONS = {
    "warning": "Stock below ROP",
    "critical": "Stock out! Critical situation",
    "info": "Low stock, reordering soon",
}


def check_stock_alert(sku_id, store_id, metrics=None, qty_on_hand=None):
    if qty_on_hand is None:
        stock = get_records("stock", "sku_id", sku_id)
        store_stock = next((s for s in stock if s["store_id"] == store_id), None)
        qty_on_hand = store_stock["qty_on_hand"] if store_stock else 0
    if metrics is None:
        metrics = get_metrics(sku_id, store_id)
    rop = metrics["rop"]

    if qty_on_hand <= 0:
        return "critical"
    if qty_on_hand < rop:
        return "warning"
    if qty_on_hand < rop * 2:
        return "info"
    return "ok"


def get_buy_recommendation(
    sku_id, store_id, metrics=None, qty_on_hand=None, _severity=None
):
    if metrics is None:
        metrics = get_metrics(sku_id, store_id)
    sev = (
        _severity
        if _severity is not None
        else check_stock_alert(
            sku_id, store_id, metrics=metrics, qty_on_hand=qty_on_hand
        )
    )
    eoq = metrics["eoq"]
    low_demand = metrics["trend_14d"] < LOW_DEMAND_TREND_THRESHOLD

    should_buy = False
    qty_to_buy = 0
    if sev == "ok":
        reason = (
            "Declining demand, no buy" if low_demand else "Sufficient stock, no buy"
        )
    elif eoq <= 0:
        reason = "No recent demand or EOQ unavailable, no buy"
    else:
        should_buy = True
        qty_to_buy = eoq
        reason = _BUY_REASONS.get(sev, "")

    return {
        "should_buy": should_buy,
        "qty_to_buy": qty_to_buy,
        "low_demand_flag": low_demand,
        "reason": reason,
    }


def build_alert(sku_id, store_id, _sku=None, _qty_on_hand=None, _metrics=None):
    sku = _sku if _sku is not None else get_one("skus", "sku_id", sku_id)
    if not sku:
        return None
    if _qty_on_hand is None:
        stock = get_records("stock", "sku_id", sku_id)
        store_stock = next((s for s in stock if s["store_id"] == store_id), None)
        qty_on_hand = store_stock["qty_on_hand"] if store_stock else 0
    else:
        qty_on_hand = _qty_on_hand

    metrics = _metrics if _metrics is not None else get_metrics(sku_id, store_id)
    sev = check_stock_alert(sku_id, store_id, metrics=metrics, qty_on_hand=qty_on_hand)
    rec = get_buy_recommendation(
        sku_id, store_id, metrics=metrics, qty_on_hand=qty_on_hand, _severity=sev
    )

    return {
        "sku_id": sku_id,
        "store_id": store_id,
        "product_name": sku["product_name"],
        "qty_on_hand": qty_on_hand,
        "rop": metrics["rop"],
        "eoq": metrics["eoq"],
        "days_of_cover": metrics["days_of_cover"],
        "trend_14d": metrics["trend_14d"],
        "severity": sev,
        "should_buy": rec["should_buy"],
        "qty_to_buy": rec["qty_to_buy"],
        "low_demand_flag": rec["low_demand_flag"],
        "reason": rec["reason"],
        "timestamp": utc_now_iso(),
    }


def run_all_alerts(store_id):
    skus = get_records("skus", "store_id", store_id)
    stock_map = {
        s["sku_id"]: s["qty_on_hand"]
        for s in get_records("stock", "store_id", store_id)
        if "qty_on_hand" in s
    }
    metrics_map = get_fresh_metrics_map(
        store_id, _records=get_records("metrics", "store_id", store_id)
    )

    new_alerts = [
        alert
        for sku in skus
        if (alert := build_alert(
            sku["sku_id"],
            store_id,
            _sku=sku,
            _qty_on_hand=stock_map.get(sku["sku_id"], 0),
            _metrics=metrics_map.get(sku["sku_id"]),
        )) is not None
    ]

    new_alerts.sort(key=lambda x: SEV_RANK.get(x["severity"], 99))
    replace_records("alerts", {"store_id": store_id}, new_alerts)
    return new_alerts

from collections import defaultdict
from datetime import datetime, timedelta, timezone
from backend.db.functions import get_records_compound, parse_iso_utc
from backend.services.calculations import get_metrics


def _fit_ols(xs, ys):
    """Fit 3-feature OLS with intercept via centered normal equations."""
    n = len(ys)
    if n == 0:
        return 0.0, [0.0, 0.0, 0.0]

    mx = [sum(r[j] for r in xs) / n for j in range(3)]
    my = sum(ys) / n
    mat = [[0.0] * 4 for _ in range(3)]
    for row, y in zip(xs, ys):
        dx = [row[j] - mx[j] for j in range(3)]
        dy = y - my
        for i in range(3):
            for j in range(3):
                mat[i][j] += dx[i] * dx[j]
            mat[i][3] += dx[i] * dy

    # Tiny ridge handles collinear calendar features on short date spans.
    for i in range(3):
        mat[i][i] += 1e-9

    for i in range(3):
        piv = max(range(i, 3), key=lambda r: abs(mat[r][i]))
        mat[i], mat[piv] = mat[piv], mat[i]
        diag = mat[i][i]
        for j in range(i, 4):
            mat[i][j] /= diag
        for r in range(3):
            if r != i:
                fac = mat[r][i]
                for j in range(i, 4):
                    mat[r][j] -= fac * mat[i][j]

    weights = [mat[i][3] for i in range(3)]
    bias = my - sum(weights[j] * mx[j] for j in range(3))
    return bias, weights


def predict_demand(sku_id, store_id, days_ahead=14, _sales=None, _metrics=None):
    """Forecast demand over `days_ahead` using OLS regression on daily sales."""
    if _sales is not None:
        store_sales = _sales
    else:
        store_sales = get_records_compound(
            "sales_log", {"sku_id": sku_id, "store_id": store_id}
        )

    if not store_sales:
        return fallback_prediction(sku_id, store_id, days_ahead, _metrics=_metrics)

    daily = defaultdict(int)
    for s in store_sales:
        dt = parse_iso_utc(s.get("sale_date"))
        if dt is not None:
            daily[dt.date()] += s.get("qty_sold", 0)

    if len(daily) < 10:
        return fallback_prediction(sku_id, store_id, days_ahead, _metrics=_metrics)

    today = datetime.now(timezone.utc).date()
    min_date = min(daily)
    end_date = max(max(daily), today)
    span = (end_date - min_date).days + 1
    dates = [min_date + timedelta(days=i) for i in range(span)]
    xs = [(d.weekday(), d.day, i) for i, d in enumerate(dates)]
    ys = [float(daily.get(d, 0)) for d in dates]

    bias, w = _fit_ols(xs, ys)
    total = 0.0
    for step in range(1, days_ahead + 1):
        d = today + timedelta(days=step)
        pred = bias + w[0] * d.weekday() + w[1] * d.day + w[2] * (d - min_date).days
        if pred > 0:
            total += pred
    return int(total)


def fallback_prediction(sku_id, store_id, days_ahead=14, _metrics=None):
    """Fallback heuristic forecast when history is insufficient for ML."""
    metrics = (
        _metrics
        if _metrics is not None
        else get_metrics(sku_id, store_id, use_cache=True)
    )
    daily_demand = metrics.get("daily_demand_simple", 0)
    trend = metrics.get("trend_14d", 0)
    return int(daily_demand * days_ahead * max(0, 1 + (trend / 100.0)))

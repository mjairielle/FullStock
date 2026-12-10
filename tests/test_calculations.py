"""
Regression tests for backend/services/calculations.py

These tests mock the data layer to verify calculation logic,
unified ROP/safety-stock behavior, timestamp handling, and scoped caching.
"""

import unittest
from unittest.mock import patch
from datetime import datetime, timedelta, timezone


# ── Test Fixtures ────────────────────────────────────────────────

def _make_sales(sku_id, store_id, daily_qty=5, days=30, legacy_ts=False):
    """Generate mock sales records for the last N days."""
    sales = []
    for i in range(days):
        dt = datetime.now(timezone.utc) - timedelta(days=i)
        ts = dt.isoformat() + "Z" if legacy_ts else dt.isoformat().replace("+00:00", "Z")
        sales.append({
            "sale_id": f"SL{i:03d}",
            "sku_id": sku_id,
            "store_id": store_id,
            "qty_sold": daily_qty,
            "sale_date": ts,
        })
    return sales


def _make_sku(sku_id="SKU001", store_id="STR001"):
    return {
        "sku_id": sku_id,
        "store_id": store_id,
        "product_name": "Test Product",
        "category": "electronics",
        "unit_cost": 100,
        "order_cost": 50,
        "hold_cost_annual": 25,
        "lead_time_days": 7,
    }


def _make_stock(sku_id="SKU001", store_id="STR001", qty=100):
    return {
        "sku_id": sku_id,
        "store_id": store_id,
        "qty_on_hand": qty,
    }


# ── Tests ────────────────────────────────────────────────────────

class TestDailyDemandSimple(unittest.TestCase):

    @patch("backend.services.calculations.get_records")
    def test_basic_demand(self, mock_get):
        """5 units/day for 30 days → daily demand = 5.0"""
        mock_get.return_value = _make_sales("SKU001", "STR001", daily_qty=5, days=30)
        from backend.services.calculations import daily_demand_simple
        result = daily_demand_simple("SKU001", "STR001", 30)
        self.assertAlmostEqual(result, 5.0, places=1)

    @patch("backend.services.calculations.get_records")
    def test_legacy_double_tz_sales_parsed(self, mock_get):
        """Legacy +00:00Z timestamps still parse accurately."""
        mock_get.return_value = _make_sales("SKU001", "STR001", daily_qty=4, days=30, legacy_ts=True)
        from backend.services.calculations import daily_demand_simple
        result = daily_demand_simple("SKU001", "STR001", 30)
        self.assertAlmostEqual(result, 4.0, places=1)

    @patch("backend.services.calculations.get_records")
    def test_zero_demand(self, mock_get):
        """No sales → daily demand = 0"""
        mock_get.return_value = []
        from backend.services.calculations import daily_demand_simple
        result = daily_demand_simple("SKU001", "STR001", 30)
        self.assertEqual(result, 0.0)

    @patch("backend.services.calculations.get_records")
    def test_filters_by_store(self, mock_get):
        """Sales for other stores are excluded."""
        sales = _make_sales("SKU001", "STR001", daily_qty=5, days=30)
        sales += _make_sales("SKU001", "OTHER_STORE", daily_qty=100, days=30)
        mock_get.return_value = sales
        from backend.services.calculations import daily_demand_simple
        result = daily_demand_simple("SKU001", "STR001", 30)
        self.assertAlmostEqual(result, 5.0, places=1)


class TestDailyDemandWeighted(unittest.TestCase):

    @patch("backend.services.calculations.get_records")
    def test_weighted_demand(self, mock_get):
        """Weighted demand with uniform sales should be > simple average
        because recent half gets 1.5× weight."""
        mock_get.return_value = _make_sales("SKU001", "STR001", daily_qty=5, days=30)
        from backend.services.calculations import daily_demand_weighted
        result = daily_demand_weighted("SKU001", "STR001", 30)
        self.assertGreater(result, 5.0)


class TestCalcSafetyStock(unittest.TestCase):

    @patch("backend.services.calculations.get_one")
    @patch("backend.services.calculations.get_records")
    def test_returns_at_least_one(self, mock_get_records, mock_get_one):
        """Safety stock is always >= 1."""
        mock_get_records.return_value = _make_sales("SKU001", "STR001", daily_qty=5, days=30)
        mock_get_one.return_value = _make_sku()
        from backend.services.calculations import calc_safety_stock
        result = calc_safety_stock("SKU001", "STR001")
        self.assertGreaterEqual(result, 1)

    @patch("backend.services.calculations.get_one")
    @patch("backend.services.calculations.get_records")
    def test_missing_sku_handled(self, mock_get_records, mock_get_one):
        """Missing SKU record falls back to default lead time instead of crashing."""
        mock_get_records.return_value = _make_sales("SKU001", "STR001", daily_qty=5, days=30)
        mock_get_one.return_value = None
        from backend.services.calculations import calc_safety_stock
        result = calc_safety_stock("SKU001", "STR001")
        self.assertGreaterEqual(result, 1)


class TestCalcEOQ(unittest.TestCase):

    @patch("backend.services.calculations.get_one")
    @patch("backend.services.calculations.get_records")
    def test_positive_eoq(self, mock_get_records, mock_get_one):
        """EOQ should be positive when there is demand."""
        mock_get_records.return_value = _make_sales("SKU001", "STR001", daily_qty=5, days=30)
        mock_get_one.return_value = _make_sku()
        from backend.services.calculations import calc_eoq
        result = calc_eoq("SKU001", "STR001")
        self.assertGreater(result, 0)

    @patch("backend.services.calculations.get_one")
    @patch("backend.services.calculations.get_records")
    def test_zero_demand_eoq(self, mock_get_records, mock_get_one):
        """EOQ is 0 when there's no demand."""
        mock_get_records.return_value = []
        mock_get_one.return_value = _make_sku()
        from backend.services.calculations import calc_eoq
        result = calc_eoq("SKU001", "STR001")
        self.assertEqual(result, 0)

    @patch("backend.services.calculations.get_one")
    @patch("backend.services.calculations.get_records")
    def test_missing_sku_eoq_zero(self, mock_get_records, mock_get_one):
        mock_get_records.return_value = _make_sales("SKU001", "STR001", daily_qty=5, days=30)
        mock_get_one.return_value = None
        from backend.services.calculations import calc_eoq
        self.assertEqual(calc_eoq("SKU001", "STR001"), 0)


class TestCalcROP(unittest.TestCase):

    @patch("backend.services.calculations.get_one")
    @patch("backend.services.calculations.get_records")
    def test_rop_positive(self, mock_get_records, mock_get_one):
        """ROP should be positive when there is demand."""
        mock_get_records.return_value = _make_sales("SKU001", "STR001", daily_qty=5, days=30)
        mock_get_one.return_value = _make_sku()
        from backend.services.calculations import calc_rop
        result = calc_rop("SKU001", "STR001")
        self.assertGreater(result, 0)

    @patch("backend.services.calculations.calc_safety_stock", return_value=12)
    @patch("backend.services.calculations.get_one")
    @patch("backend.services.calculations.get_records")
    def test_rop_uses_calc_safety_stock(self, mock_get_records, mock_get_one, mock_ss):
        """calc_rop integrates calc_safety_stock rather than a separate formula."""
        mock_get_records.return_value = _make_sales("SKU001", "STR001", daily_qty=5, days=30)
        mock_get_one.return_value = _make_sku()
        from backend.services.calculations import calc_rop
        result = calc_rop("SKU001", "STR001")
        mock_ss.assert_called_once()
        # 5 units/day * 7 days + 12 safety stock = 47
        self.assertEqual(result, 47)

    @patch("backend.services.calculations.get_one")
    @patch("backend.services.calculations.get_records")
    def test_rop_missing_sku(self, mock_get_records, mock_get_one):
        mock_get_records.return_value = []
        mock_get_one.return_value = None
        from backend.services.calculations import calc_rop
        self.assertGreaterEqual(calc_rop("SKU001", "STR001"), 1)


class TestCalcDaysOfCover(unittest.TestCase):

    @patch("backend.services.calculations.get_records")
    def test_days_of_cover(self, mock_get_records):
        """100 units at 5/day demand → ~20 days of cover."""
        stock = [_make_stock(qty=100)]
        sales = _make_sales("SKU001", "STR001", daily_qty=5, days=30)

        def side_effect(table, field=None, val=None):
            if table == "stock":
                return stock
            if table == "sales_log":
                return sales
            return []

        mock_get_records.side_effect = side_effect
        from backend.services.calculations import calc_days_of_cover
        result = calc_days_of_cover("SKU001", "STR001")
        self.assertAlmostEqual(result, 20.0, places=0)

    @patch("backend.services.calculations.get_records")
    def test_zero_demand_cover(self, mock_get_records):
        """Zero demand → 999 (infinite cover)."""
        stock = [_make_stock(qty=100)]

        def side_effect(table, field=None, val=None):
            if table == "stock":
                return stock
            if table == "sales_log":
                return []
            return []

        mock_get_records.side_effect = side_effect
        from backend.services.calculations import calc_days_of_cover
        result = calc_days_of_cover("SKU001", "STR001")
        self.assertEqual(result, 999)


class TestCalcTrend(unittest.TestCase):

    @patch("backend.services.calculations.get_records")
    def test_flat_trend(self, mock_get_records):
        """Uniform sales → trend ≈ 0%."""
        mock_get_records.return_value = _make_sales("SKU001", "STR001", daily_qty=5, days=28)
        from backend.services.calculations import calc_trend
        result = calc_trend("SKU001", "STR001")
        self.assertAlmostEqual(result, 0, delta=5)


class TestMetricsCache(unittest.TestCase):

    @patch("backend.services.calculations.replace_records")
    @patch("backend.services.calculations.get_one")
    @patch("backend.services.calculations.get_records")
    def test_calc_all_returns_dict_and_replaces_scoped(self, mock_get_records, mock_get_one, mock_replace):
        """calc_all_metrics saves atomically for (sku_id, store_id) and returns expected keys."""
        sales = _make_sales("SKU001", "STR001", daily_qty=5, days=30)
        stock = [_make_stock()]

        def side_effect(table, field=None, val=None):
            if table == "stock":
                return stock
            return sales

        mock_get_records.side_effect = side_effect
        mock_get_one.return_value = _make_sku()

        from backend.services.calculations import calc_all_metrics
        result = calc_all_metrics("SKU001", "STR001")

        expected_keys = {
            "sku_id", "store_id", "timestamp",
            "daily_demand_simple", "daily_demand_weighted",
            "safety_stock", "eoq", "rop",
            "days_of_cover", "trend_14d",
        }
        self.assertEqual(set(result.keys()), expected_keys)
        self.assertFalse(result["timestamp"].endswith("+00:00Z"))
        mock_replace.assert_called_once_with("metrics", {"sku_id": "SKU001", "store_id": "STR001"}, [result])

    @patch("backend.services.calculations.get_records_compound")
    def test_get_metrics_cached_parses_legacy_timestamp(self, mock_get_compound):
        legacy_ts = datetime.now(timezone.utc).isoformat() + "Z"
        mock_get_compound.return_value = [{"sku_id": "SKU001", "store_id": "STR001", "timestamp": legacy_ts}]
        from backend.services.calculations import get_metrics_cached
        cached = get_metrics_cached("SKU001", "STR001")
        self.assertIsNotNone(cached)
        mock_get_compound.assert_called_once_with("metrics", {"sku_id": "SKU001", "store_id": "STR001"})

    @patch("backend.services.calculations.replace_records")
    @patch("backend.services.calculations.get_records")
    def test_refresh_all_metrics_batches_store_replace(self, mock_get_records, mock_replace):
        """refresh_all_metrics computes all store SKUs in batch and writes once."""
        skus = [_make_sku("SKU001", "STR001"), _make_sku("SKU002", "STR001")]
        stock = [_make_stock("SKU001", "STR001", 50), _make_stock("SKU002", "STR001", 20)]
        sales = _make_sales("SKU001", "STR001", daily_qty=3, days=10)

        def side_effect(table, field=None, val=None):
            if table == "skus":
                return skus
            if table == "stock":
                return stock
            if table == "sales_log":
                return sales
            return []

        mock_get_records.side_effect = side_effect
        from backend.services.calculations import refresh_all_metrics
        refresh_all_metrics("STR001")

        self.assertEqual(mock_replace.call_count, 1)
        table, filt, rows = mock_replace.call_args.args
        self.assertEqual(table, "metrics")
        self.assertEqual(filt, {"store_id": "STR001"})
        self.assertEqual([r["sku_id"] for r in rows], ["SKU001", "SKU002"])


if __name__ == "__main__":
    unittest.main()

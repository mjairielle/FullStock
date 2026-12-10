"""
Regression tests for backend bug fixes (timestamps, ABC analysis,
route validation, IDOR delete protection, and SQLite support).
"""

import importlib
import os
import sys
import unittest
from datetime import datetime, timedelta, timezone
from unittest.mock import patch


def _import_backend_app_with_sqlite():
    """Ensure backend.app imports against an in-memory SQLite DB during tests."""
    prev_url = os.environ.get("DATABASE_URL")
    os.environ["DATABASE_URL"] = "sqlite:///:memory:"
    os.environ.setdefault("SECRET_KEY", "test-secret-key")
    try:
        if "backend.db.database" in sys.modules:
            importlib.reload(sys.modules["backend.db.database"])
        if "backend.db.functions" in sys.modules:
            importlib.reload(sys.modules["backend.db.functions"])
        if "backend.app" in sys.modules:
            return sys.modules["backend.app"]
        import backend.app as app_module
        return app_module
    finally:
        if prev_url is None:
            os.environ.pop("DATABASE_URL", None)
        else:
            os.environ["DATABASE_URL"] = prev_url


class TestTimestampHelpers(unittest.TestCase):

    def test_utc_now_iso_is_clean_z(self):
        from backend.db.functions import utc_now_iso
        ts = utc_now_iso()
        self.assertTrue(ts.endswith("Z"))
        self.assertFalse(ts.endswith("+00:00Z"))
        datetime.fromisoformat(ts.replace("Z", "+00:00"))

    def test_parse_iso_utc_variants(self):
        from backend.db.functions import parse_iso_utc

        clean = parse_iso_utc("2026-01-15T10:30:00Z")
        legacy = parse_iso_utc("2026-01-15T10:30:00+00:00Z")
        naive = parse_iso_utc("2026-01-15T10:30:00")

        expected = datetime(2026, 1, 15, 10, 30, 0, tzinfo=timezone.utc)
        self.assertEqual(clean, expected)
        self.assertEqual(legacy, expected)
        self.assertEqual(naive, expected)
        self.assertIsNone(parse_iso_utc("not-a-date"))
        self.assertIsNone(parse_iso_utc(""))
        self.assertIsNone(parse_iso_utc(None))


class TestABCClassification(unittest.TestCase):

    def test_single_sku_is_class_a(self):
        app_mod = _import_backend_app_with_sqlite()
        now = datetime(2026, 5, 10, tzinfo=timezone.utc)
        skus = [{"sku_id": "SKU1", "product_name": "Solo", "unit_cost": 100}]
        sales = [{"sku_id": "SKU1", "qty_sold": 10, "sale_date": "2026-05-09T00:00:00Z"}]
        res = app_mod.compute_abc_analysis(skus, sales, period=30, now=now)
        self.assertEqual(res[0]["category"], "A")

    def test_ninety_ten_split(self):
        app_mod = _import_backend_app_with_sqlite()
        now = datetime(2026, 5, 10, tzinfo=timezone.utc)
        skus = [
            {"sku_id": "SKU1", "product_name": "Big", "unit_cost": 90},
            {"sku_id": "SKU2", "product_name": "Small", "unit_cost": 10},
        ]
        sales = [
            {"sku_id": "SKU1", "qty_sold": 1, "sale_date": "2026-05-09T00:00:00Z"},
            {"sku_id": "SKU2", "qty_sold": 1, "sale_date": "2026-05-09T00:00:00Z"},
        ]
        res = app_mod.compute_abc_analysis(skus, sales, period=30, now=now)
        self.assertEqual(res[0]["category"], "A")
        self.assertEqual(res[1]["category"], "B")

    def test_zero_revenue_is_class_c(self):
        app_mod = _import_backend_app_with_sqlite()
        now = datetime(2026, 5, 10, tzinfo=timezone.utc)
        skus = [{"sku_id": "SKU1", "product_name": "Idle", "unit_cost": 50}]
        res = app_mod.compute_abc_analysis(skus, [], period=30, now=now)
        self.assertEqual(res[0]["category"], "C")

    def test_period_filters_out_old_sales(self):
        app_mod = _import_backend_app_with_sqlite()
        now = datetime(2026, 5, 10, tzinfo=timezone.utc)
        skus = [{"sku_id": "SKU1", "product_name": "Old", "unit_cost": 50}]
        old_sale = (now - timedelta(days=45)).isoformat().replace("+00:00", "Z")
        sales = [{"sku_id": "SKU1", "qty_sold": 10, "sale_date": old_sale}]
        res = app_mod.compute_abc_analysis(skus, sales, period=30, now=now)
        self.assertEqual(res[0]["revenue"], 0.0)
        self.assertEqual(res[0]["category"], "C")


class TestSQLiteConfig(unittest.TestCase):

    def test_sqlite_url_configures_engine_without_pool_error(self):
        import backend.db.database as db_mod
        prev_url = os.environ.get("DATABASE_URL")
        os.environ["DATABASE_URL"] = "sqlite:///:memory:"
        try:
            reloaded = importlib.reload(db_mod)
            self.assertTrue(reloaded.is_sqlite)
            self.assertEqual(reloaded.DATABASE_URL, "sqlite:///:memory:")
            self.assertIsInstance(reloaded._utcnow(), datetime)
        finally:
            if prev_url is None:
                os.environ.pop("DATABASE_URL", None)
            else:
                os.environ["DATABASE_URL"] = prev_url
            importlib.reload(db_mod)


class TestSKUAPISecurityAndValidation(unittest.TestCase):

    def setUp(self):
        self.app_mod = _import_backend_app_with_sqlite()
        self.app_mod.app.config["TESTING"] = True
        self.app_mod.app.config["WTF_CSRF_ENABLED"] = False
        self.client = self.app_mod.app.test_client()
        with self.client.session_transaction() as sess:
            sess["user_id"] = "USR001"
            sess["user_name"] = "Tester"
            sess["store_id"] = "STR001"

    def test_delete_idor_returns_404(self):
        with patch.object(self.app_mod, "get_one", return_value={"sku_id": "SKU999", "store_id": "STR_OTHER"}), \
             patch.object(self.app_mod, "delete_records_compound") as mock_del:
            resp = self.client.post("/api/sku/delete", json={"sku_id": "SKU999"})
            self.assertEqual(resp.status_code, 404)
            mock_del.assert_not_called()

    def test_delete_owned_sku_cleans_all_tables(self):
        with patch.object(self.app_mod, "get_one", return_value={"sku_id": "SKU001", "store_id": "STR001"}), \
             patch.object(self.app_mod, "delete_records_compound") as mock_del, \
             patch.object(self.app_mod, "add_audit_log"):
            resp = self.client.post("/api/sku/delete", json={"sku_id": "SKU001"})
            self.assertEqual(resp.status_code, 200)
            deleted_tables = [call.args[0] for call in mock_del.call_args_list]
            self.assertEqual(deleted_tables, ["skus", "stock", "metrics", "alerts"])

    def test_restock_rejects_non_positive_qty(self):
        for bad_qty in (0, -5, "abc"):
            resp = self.client.post("/api/sku/restock", json={"sku_id": "SKU001", "qty_to_add": bad_qty})
            self.assertEqual(resp.status_code, 400)
            self.assertIn("error", resp.get_json())

    def test_new_sku_rejects_invalid_inputs(self):
        bad_payloads = [
            {"product_name": "   "},
            {"product_name": "Widget", "unit_cost": -1},
            {"product_name": "Widget", "lead_time_days": 0},
            {"product_name": "Widget", "qty_on_hand": -3},
        ]
        for payload in bad_payloads:
            resp = self.client.post("/api/sku/new", json=payload)
            self.assertEqual(resp.status_code, 400)
            self.assertIn("error", resp.get_json())

    def test_update_sku_refreshes_alerts(self):
        with patch.object(self.app_mod, "get_one", return_value={"sku_id": "SKU001", "store_id": "STR001"}), \
             patch.object(self.app_mod, "update_record_compound"), \
             patch.object(self.app_mod, "calc_all_metrics"), \
             patch.object(self.app_mod, "run_all_alerts") as mock_alerts, \
             patch.object(self.app_mod, "add_audit_log"):
            resp = self.client.post("/api/sku/update", json={"sku_id": "SKU001", "qty_on_hand": 10})
            self.assertEqual(resp.status_code, 200)
            mock_alerts.assert_called_once_with("STR001")


class TestSupabasePostgresConfig(unittest.TestCase):

    def test_transaction_pooler_normalizes_url_strips_pgbouncer_and_uses_nullpool(self):
        from sqlalchemy.pool import NullPool
        from backend.db.database import build_engine_config

        url, kwargs, is_sqlite = build_engine_config(
            "postgres://postgres.proj:secret@aws-0-us-east-1.pooler.supabase.com:6543/postgres?pgbouncer=true"
        )
        self.assertFalse(is_sqlite)
        self.assertTrue(url.startswith("postgresql+psycopg://"))
        self.assertNotIn("pgbouncer", url)
        self.assertIn("sslmode=require", url)
        self.assertIs(kwargs.get("poolclass"), NullPool)
        self.assertIsNone(kwargs["connect_args"].get("prepare_threshold"))

    def test_session_pooler_preserves_sslmode_and_enables_pre_ping(self):
        from backend.db.database import build_engine_config

        url, kwargs, is_sqlite = build_engine_config(
            "postgresql://postgres.proj:secret@aws-0-us-east-1.pooler.supabase.com:5432/postgres?sslmode=verify-full"
        )
        self.assertFalse(is_sqlite)
        self.assertTrue(url.startswith("postgresql+psycopg://"))
        self.assertIn("sslmode=verify-full", url)
        self.assertNotIn("sslmode=require", url)
        self.assertNotIn("poolclass", kwargs)
        self.assertTrue(kwargs.get("pool_pre_ping"))

    def test_local_postgres_does_not_force_sslmode(self):
        from backend.db.database import build_engine_config

        url, kwargs, is_sqlite = build_engine_config("postgresql://postgres:pw@localhost:5432/fullstock")
        self.assertFalse(is_sqlite)
        self.assertTrue(url.startswith("postgresql+psycopg://"))
        self.assertNotIn("sslmode", url)
        self.assertTrue(kwargs.get("pool_pre_ping"))


class TestQueryOptimizations(unittest.TestCase):

    def setUp(self):
        self.app_mod = _import_backend_app_with_sqlite()
        import backend.db.database as db_mod
        import backend.db.functions as fn_mod
        db_mod.init_db()
        self.db_mod = db_mod
        self.fn_mod = fn_mod
        with db_mod.get_session() as db:
            for model in db_mod.TABLE_MAP.values():
                db.query(model).delete()

    def test_gen_id_rollover_and_legacy_non_numeric(self):
        self.fn_mod.add_records("skus", [
            {"sku_id": "SKU009", "store_id": "STR001", "product_name": "Nine"},
            {"sku_id": "SKU999", "store_id": "STR001", "product_name": "NineNineNine"},
            {"sku_id": "SKU_BAD", "store_id": "STR001", "product_name": "Bad"},
        ])
        self.assertEqual(self.fn_mod.gen_id("SKU", "skus"), "SKU1000")

    def test_has_any_get_in_and_get_since(self):
        self.assertFalse(self.fn_mod.has_any_record("users"))
        self.fn_mod.add_records("users", [
            {"user_id": "USR001", "name": "Alice", "email": "alice@example.com"},
            {"user_id": "USR002", "name": "Bob", "email": "bob@example.com"},
        ])
        self.assertTrue(self.fn_mod.has_any_record("users"))
        self.assertTrue(self.fn_mod.has_any_record("users", {"user_id": "USR001"}))
        self.assertFalse(self.fn_mod.has_any_record("users", {"user_id": "USR999"}))

        found = self.fn_mod.get_records_in("users", "user_id", ["USR002", "USR001", "USR002"])
        self.assertEqual({u["user_id"] for u in found}, {"USR001", "USR002"})
        self.assertEqual(self.fn_mod.get_records_in("users", "user_id", []), [])

        self.fn_mod.add_records("sales_log", [
            {"sale_id": "SAL001", "sku_id": "SKU001", "store_id": "STR001", "qty_sold": 2, "sale_date": "2026-01-01T00:00:00Z"},
            {"sale_id": "SAL002", "sku_id": "SKU001", "store_id": "STR001", "qty_sold": 5, "sale_date": "2026-05-01T00:00:00Z"},
        ])
        recent = self.fn_mod.get_records_since("sales_log", {"store_id": "STR001"}, "sale_date", "2026-04-01T00:00:00Z")
        self.assertEqual([r["sale_id"] for r in recent], ["SAL002"])


class TestSupabaseMigrationAndFrontendOptimizations(unittest.TestCase):

    def test_migration_enables_rls_and_revokes_api_roles_for_all_tables(self):
        from backend.db.database import TABLE_MAP

        root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
        sql_path = os.path.join(root, "supabase", "migrations", "20261204000000_initial_schema.sql")
        with open(sql_path, encoding="utf-8") as fh:
            sql = fh.read()

        for table in TABLE_MAP:
            self.assertIn(f"CREATE TABLE IF NOT EXISTS public.{table}", sql)
            self.assertRegex(sql, rf"ALTER TABLE public\.{table}\s+ENABLE ROW LEVEL SECURITY;")
            self.assertIn(f"public.{table}", sql)
        self.assertIn("REVOKE ALL ON TABLE", sql)
        self.assertIn("FROM anon, authenticated;", sql)

    def test_frontend_templates_defer_or_lazy_load_heavy_scripts(self):
        root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
        for page in ("stocks.html", "add_item.html"):
            with open(os.path.join(root, "frontend", "templates", "pages", page), encoding="utf-8") as fh:
                html = fh.read()
            self.assertNotIn('<script src="https://unpkg.com/html5-qrcode"></script>', html)
            self.assertIn("loadHtml5Qrcode()", html)

        with open(os.path.join(root, "frontend", "templates", "pages", "analytics.html"), encoding="utf-8") as fh:
            analytics_html = fh.read()
        self.assertIn('<script src="https://cdn.jsdelivr.net/npm/chart.js" defer></script>', analytics_html)
        self.assertIn("overviewLoaded", analytics_html)


class TestRefactorRegressions(unittest.TestCase):

    def test_pure_python_ols_cross_month_collinear_and_fallback(self):
        from backend.services.ml_forecasting import predict_demand

        now = datetime(2026, 5, 20, tzinfo=timezone.utc)
        cross_month = [
            {
                "sku_id": "SKU1",
                "store_id": "STR1",
                "qty_sold": (i % 7) + 2,
                "sale_date": (now - timedelta(days=i)).isoformat().replace("+00:00", "Z"),
            }
            for i in range(30)
        ]
        pred_30 = predict_demand("SKU1", "STR1", 14, _sales=cross_month)
        self.assertIsInstance(pred_30, int)
        self.assertGreaterEqual(pred_30, 0)

        # Single-month span keeps constant features / collinear slopes; must not ZeroDivisionError
        collinear = cross_month[:15]
        pred_15 = predict_demand("SKU1", "STR1", 14, _sales=collinear)
        self.assertIsInstance(pred_15, int)
        self.assertGreaterEqual(pred_15, 0)

        # Fewer than 10 unique days uses fallback metrics
        pred_fb = predict_demand(
            "SKU1",
            "STR1",
            14,
            _sales=cross_month[:5],
            _metrics={"daily_demand_simple": 4.0, "trend_14d": 10.0},
        )
        self.assertEqual(pred_fb, 61)

    def test_request_scoped_session_reused_and_closed(self):
        app_mod = _import_backend_app_with_sqlite()
        import backend.db.database as db_mod
        import backend.db.functions as fn_mod

        db_mod.init_db()
        app_mod.app.config["TESTING"] = True
        with app_mod.app.test_request_context("/api/summary"):
            app_mod.app.preprocess_request()
            with db_mod.get_session() as s1:
                fn_mod.has_any_record("users")
                with db_mod.get_session() as s2:
                    self.assertIs(s1, s2)
            slot = db_mod._req_session.get()
            self.assertIsNotNone(slot)
            self.assertIs(slot[0], s1)
        self.assertIsNone(db_mod._req_session.get())


if __name__ == "__main__":
    unittest.main()

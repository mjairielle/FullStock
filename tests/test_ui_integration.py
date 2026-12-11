"""
End-to-end integration tests verifying the synced frontend templates, static
assets, CSRF form/fetch flows, and backend API contracts.
"""

import importlib
import os
import re
import sys
import tempfile
import unittest


def _extract_csrf_token(html):
    m = re.search(r'<meta\s+name="csrf-token"\s+content="([^"]+)"', html)
    if m:
        return m.group(1)
    m = re.search(r'name="csrf_token"\s+value="([^"]+)"', html)
    return m.group(1) if m else None


class TestUIBackendIntegration(unittest.TestCase):

    def setUp(self):
        self._tmpdir = tempfile.TemporaryDirectory()
        self._db_path = os.path.join(self._tmpdir.name, "ui_integration.db")
        self._prev_db_url = os.environ.get("DATABASE_URL")
        self._prev_secret = os.environ.get("SECRET_KEY")

        os.environ["DATABASE_URL"] = f"sqlite:///{self._db_path}"
        os.environ["SECRET_KEY"] = "ui-integration-test-secret"

        if "backend.db.database" in sys.modules:
            importlib.reload(sys.modules["backend.db.database"])
        if "backend.db.functions" in sys.modules:
            importlib.reload(sys.modules["backend.db.functions"])
        if "backend.app" in sys.modules:
            self.app_mod = sys.modules["backend.app"]
        else:
            import backend.app as app_module
            self.app_mod = app_module

        self._prev_testing = self.app_mod.app.config.get("TESTING")
        self._prev_csrf = self.app_mod.app.config.get("WTF_CSRF_ENABLED")

        self.app_mod.app.config["TESTING"] = True
        self.app_mod.app.config["WTF_CSRF_ENABLED"] = True
        self.app_mod.init_data_dir()
        self.client = self.app_mod.app.test_client()

    def tearDown(self):
        self.app_mod.app.config["TESTING"] = self._prev_testing
        self.app_mod.app.config["WTF_CSRF_ENABLED"] = (
            True if self._prev_csrf is None else self._prev_csrf
        )
        if "backend.db.database" in sys.modules:
            sys.modules["backend.db.database"].engine.dispose()

        if self._prev_db_url is None:
            os.environ.pop("DATABASE_URL", None)
        else:
            os.environ["DATABASE_URL"] = self._prev_db_url
        if self._prev_secret is None:
            os.environ.pop("SECRET_KEY", None)
        else:
            os.environ["SECRET_KEY"] = self._prev_secret

        self._tmpdir.cleanup()

    def test_auth_pages_static_assets_and_full_user_workflow(self):
        # 1. Static assets served from updated frontend
        with self.client.get("/static/css/brutalist.css") as css_resp:
            self.assertEqual(css_resp.status_code, 200)
            self.assertIn(b"Industrial-Brutalist", css_resp.data)
            self.assertNotIn(b"ib-horizon-track", css_resp.data)

        with self.client.get("/static/js/common.js") as js_resp:
            self.assertEqual(js_resp.status_code, 200)
            self.assertIn(b"Low stock", js_resp.data)
            self.assertNotIn(b"backdrop-blur", js_resp.data)
            self.assertIn(b'role="dialog"', js_resp.data)

        # 2. Login and Register pages render with CSRF token and new UI
        login_resp = self.client.get("/login")
        self.assertEqual(login_resp.status_code, 200)
        login_html = login_resp.get_data(as_text=True)
        self.assertIn("Space+Grotesk", login_html)
        self.assertRegex(login_html, r'/static/css/brutalist\.css\?v=[0-9a-f]{10}')
        self.assertRegex(login_html, r'/static/js/common\.js\?v=[0-9a-f]{10}')
        self.assertIn("Sign in to your inventory workspace", login_html)
        self.assertIn('<label for="login_email"', login_html)
        self.assertIsNotNone(_extract_csrf_token(login_html))

        reg_resp = self.client.get("/register")
        self.assertEqual(reg_resp.status_code, 200)
        reg_html = reg_resp.get_data(as_text=True)
        self.assertIn('<label for="reg_name"', reg_html)
        csrf = _extract_csrf_token(reg_html)
        self.assertIsNotNone(csrf)

        # 3. Register new operator + default store with CSRF token
        reg_post = self.client.post(
            "/register",
            data={
                "csrf_token": csrf,
                "name": "Astrid Lindholm",
                "email": "astrid@example.com",
                "password": "password123",
                "confirm_password": "password123",
            },
            follow_redirects=False,
        )
        self.assertEqual(reg_post.status_code, 302)
        self.assertTrue(reg_post.headers["Location"].endswith("/dashboard"))

        # 4. Authenticated pages load with 200 and updated UI headings + CSRF meta
        page_checks = {
            "/dashboard": "Inventory Overview",
            "/stocks": "Stock Registry",
            "/analytics": "Replenishment &amp; Demand Intelligence",
            "/audit": "Audit History",
            "/add-item": "Add or Restock Item",
            "/add-store": "New Store Location",
        }
        latest_csrf = None
        for path, heading in page_checks.items():
            resp = self.client.get(path)
            self.assertEqual(resp.status_code, 200, f"{path} failed")
            html = resp.get_data(as_text=True)
            self.assertIn(heading, html)
            self.assertNotIn("backdrop-blur", html)
            self.assertNotIn("ib-horizon-track", html)
            self.assertNotIn("Automated EOQ &amp; Reorder Point Engine", html)
            self.assertNotIn(">Steady<", html)
            latest_csrf = _extract_csrf_token(html)
            self.assertIsNotNone(latest_csrf, f"Missing CSRF token on {path}")

        headers = {"X-CSRFToken": latest_csrf}

        # 5. Create SKU via /api/sku/new
        new_resp = self.client.post(
            "/api/sku/new",
            json={
                "product_name": "Mechanical Keyboard",
                "category": "Peripherals",
                "unit_cost": 80.0,
                "order_cost": 40.0,
                "hold_cost_annual": 12.0,
                "lead_time_days": 5,
                "qty_on_hand": 25,
            },
            headers=headers,
        )
        self.assertEqual(new_resp.status_code, 200)
        new_data = new_resp.get_json()
        self.assertEqual(new_data["status"], "ok")
        sku_id = new_data["sku_id"]

        # 6. Verify /api/stocks returns all fields expected by stocks.html & analytics.html
        stocks_resp = self.client.get("/api/stocks")
        self.assertEqual(stocks_resp.status_code, 200)
        stocks = stocks_resp.get_json()
        self.assertEqual(len(stocks), 1)
        row = stocks[0]
        self.assertEqual(row["sku_id"], sku_id)
        for key in ("product_name", "category", "unit_cost", "lead_time_days", "qty_on_hand", "rop", "eoq", "safety_stock", "daily_demand", "days_of_cover", "trend_14d", "severity"):
            self.assertIn(key, row)

        # 7. Restock, Sell, Update, Refresh
        restock_resp = self.client.post(
            "/api/sku/restock",
            json={"sku_id": sku_id, "qty_to_add": 10},
            headers=headers,
        )
        self.assertEqual(restock_resp.status_code, 200)
        self.assertEqual(restock_resp.get_json()["new_qty"], 35)

        sell_resp = self.client.post(
            "/api/sku/sell",
            json={"sku_id": sku_id, "qty_to_sell": 5},
            headers=headers,
        )
        self.assertEqual(sell_resp.status_code, 200)
        self.assertEqual(sell_resp.get_json()["new_qty"], 30)

        upd_resp = self.client.post(
            "/api/sku/update",
            json={
                "sku_id": sku_id,
                "product_name": "Mechanical Keyboard Pro",
                "category": "Input Devices",
                "unit_cost": 95.0,
                "qty_on_hand": 28,
            },
            headers=headers,
        )
        self.assertEqual(upd_resp.status_code, 200)
        self.assertEqual(upd_resp.get_json()["status"], "ok")

        refresh_resp = self.client.post("/api/refresh", headers=headers)
        self.assertEqual(refresh_resp.status_code, 200)
        self.assertEqual(refresh_resp.get_json()["status"], "ok")

        # 8. Dashboard summary & alerts endpoints
        summary = self.client.get("/api/summary").get_json()
        self.assertEqual(summary["total_skus"], 1)
        self.assertAlmostEqual(summary["total_stock_value"], 28 * 95.0, places=2)

        alerts = self.client.get("/api/alerts").get_json()
        self.assertEqual(len(alerts), 1)
        self.assertEqual(alerts[0]["product_name"], "Mechanical Keyboard Pro")

        # 9. Analytics endpoints
        sales_hist = self.client.get("/api/analytics/sales_history?period=30").get_json()
        self.assertIn("dates", sales_hist)
        self.assertIn("quantities", sales_hist)
        self.assertEqual(sum(sales_hist["quantities"]), 5)

        abc = self.client.get("/api/analytics/abc?period=30").get_json()
        self.assertEqual(len(abc), 1)
        self.assertEqual(abc[0]["category"], "A")

        dead = self.client.get("/api/analytics/dead_stock").get_json()
        self.assertEqual(dead, [])

        forecast = self.client.get("/api/analytics/forecast").get_json()
        self.assertEqual(len(forecast), 1)
        self.assertIn("predicted_14d", forecast[0])

        # 10. Add store, verify empty store analytics/stocks, switch back
        add_store_html = self.client.get("/add-store").get_data(as_text=True)
        store_csrf = _extract_csrf_token(add_store_html)
        add_store_post = self.client.post(
            "/add-store",
            data={"csrf_token": store_csrf, "store_name": "North Harbor", "location": "Manila"},
            follow_redirects=False,
        )
        self.assertEqual(add_store_post.status_code, 302)
        self.assertEqual(self.client.get("/api/stocks").get_json(), [])

        switch_resp = self.client.get("/switch-store/STR001", follow_redirects=False)
        self.assertEqual(switch_resp.status_code, 302)

        # 11. Audit log reflects actions
        audit_html = self.client.get("/audit").get_data(as_text=True)
        for action_name in ("CREATE", "RESTOCK", "SALE", "UPDATE"):
            self.assertIn(f'data-action="{action_name}"', audit_html)

        # 12. Delete SKU and sign out
        del_resp = self.client.post(
            "/api/sku/delete",
            json={"sku_id": sku_id},
            headers={"X-CSRFToken": _extract_csrf_token(audit_html)},
        )
        self.assertEqual(del_resp.status_code, 200)
        self.assertEqual(self.client.get("/api/stocks").get_json(), [])

        logout_csrf = _extract_csrf_token(self.client.get("/dashboard").get_data(as_text=True))
        logout_resp = self.client.post("/logout", data={"csrf_token": logout_csrf}, follow_redirects=False)
        self.assertEqual(logout_resp.status_code, 302)
        self.assertTrue(logout_resp.headers["Location"].endswith("/login"))

    def test_csrf_missing_session_recovery_and_no_store_headers(self):
        # 1. Auth HTML pages disallow caching; static CSS does not
        for path in ("/login", "/register"):
            resp = self.client.get(path)
            self.assertEqual(resp.status_code, 200)
            self.assertIn("no-store", resp.headers.get("Cache-Control", ""))

        css_resp = self.client.get("/static/css/brutalist.css")
        self.assertEqual(css_resp.status_code, 200)
        self.assertNotIn("no-store", css_resp.headers.get("Cache-Control", ""))
        css_resp.close()

        # 2. Simulate missing session cookie on POST /login and POST /register
        stale_token = _extract_csrf_token(self.client.get("/login").get_data(as_text=True))
        self.assertIsNotNone(stale_token)

        fresh_client = self.app_mod.app.test_client()
        login_400 = fresh_client.post(
            "/login",
            data={"csrf_token": stale_token, "email": "op@example.com", "password": "Password123!"},
        )
        self.assertEqual(login_400.status_code, 400)
        login_400_html = login_400.get_data(as_text=True)
        self.assertIn("Your session expired or was reset. Please try again.", login_400_html)
        self.assertNotIn("The CSRF session token is missing.", login_400_html)
        self.assertIn("Sign in to your inventory workspace", login_400_html)

        reg_client = self.app_mod.app.test_client()
        reg_400 = reg_client.post(
            "/register",
            data={
                "csrf_token": stale_token,
                "name": "Retry Operator",
                "email": "retry@example.com",
                "password": "Password123!",
                "confirm_password": "Password123!",
            },
        )
        self.assertEqual(reg_400.status_code, 400)
        reg_400_html = reg_400.get_data(as_text=True)
        self.assertIn("Your session expired or was reset. Please try again.", reg_400_html)
        self.assertNotIn("The CSRF session token is missing.", reg_400_html)
        self.assertIn("Create your operator account", reg_400_html)

        # Fresh CSRF token + session cookie issued on 400 allows immediate retry
        fresh_csrf = _extract_csrf_token(reg_400_html)
        self.assertIsNotNone(fresh_csrf)
        reg_retry = reg_client.post(
            "/register",
            data={
                "csrf_token": fresh_csrf,
                "name": "Retry Operator",
                "email": "retry@example.com",
                "password": "Password123!",
                "confirm_password": "Password123!",
            },
            follow_redirects=False,
        )
        self.assertEqual(reg_retry.status_code, 302)
        self.assertTrue(reg_retry.headers["Location"].endswith("/dashboard"))

        # 3. API CSRF failures return JSON 400 instead of HTML
        api_client = self.app_mod.app.test_client()
        api_resp = api_client.post("/api/refresh", json={})
        self.assertEqual(api_resp.status_code, 400)
        api_json = api_resp.get_json()
        self.assertEqual(api_json["status"], "error")
        self.assertIn("error", api_json)


if __name__ == "__main__":
    unittest.main()

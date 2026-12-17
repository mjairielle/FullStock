import hashlib
import math
import os
import re
import sys
import secrets

if __package__ in (None, ""):
    _root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    sys.path.insert(0, _root)

from collections import Counter, defaultdict
from datetime import datetime, timedelta, timezone
from functools import wraps
from authlib.integrations.flask_client import OAuth
from dotenv import load_dotenv
from flask import (
    Flask,
    g,
    jsonify,
    redirect,
    render_template,
    request,
    session,
    url_for,
)
from flask_talisman import Talisman
from flask_wtf.csrf import CSRFError, CSRFProtect
from werkzeug.middleware.proxy_fix import ProxyFix
from werkzeug.security import check_password_hash, generate_password_hash

from backend.db.database import (
    begin_request_session,
    close_request_session,
    commit_request_session,
)
from backend.db.functions import (
    add_audit_log,
    add_record,
    delete_records_compound,
    gen_id,
    get_one,
    get_records,
    get_records_compound,
    get_records_in,
    get_records_since,
    has_any_record,
    init_data_dir,
    parse_iso_utc,
    update_record_compound,
    utc_now_iso,
)
from backend.db.seed import seed_test_data
from backend.services.alerts import SEV_RANK, run_all_alerts
from backend.services.calculations import (
    calc_all_metrics,
    get_fresh_metrics_map,
    get_metrics,
    refresh_all_metrics,
)
from backend.services.ml_forecasting import predict_demand

load_dotenv()

_force_https = os.environ.get("FORCE_HTTPS", "0") == "1"
if os.environ.get("FLASK_DEBUG") == "1" or not _force_https:
    os.environ["AUTHLIB_INSECURE_TRANSPORT"] = "1"

_BASE_DIR = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
app = Flask(
    __name__,
    template_folder=os.path.join(_BASE_DIR, "frontend", "templates"),
    static_folder=os.path.join(_BASE_DIR, "frontend", "static"),
)
app.wsgi_app = ProxyFix(
    app.wsgi_app, x_for=1, x_proto=1, x_host=1, x_prefix=1
)

# ── Security Config ──────────────────────────────────────────────
_secret_key = (os.environ.get("SECRET_KEY") or "").strip()
if not _secret_key:
    if os.environ.get("FLASK_DEBUG") != "1":
        print(
            "[WARNING] SECRET_KEY is not set; using ephemeral key "
            "(sessions/CSRF will break across workers)."
        )
    _secret_key = secrets.token_hex(32)
app.secret_key = _secret_key

app.config["SESSION_COOKIE_HTTPONLY"] = True
app.config["SESSION_COOKIE_SAMESITE"] = "Lax"
app.config["PERMANENT_SESSION_LIFETIME"] = timedelta(minutes=30)
app.config["SEND_FILE_MAX_AGE_DEFAULT"] = 86400

_ASSET_HASH_CACHE = {}


def static_asset(filename):
    path = os.path.join(app.static_folder, filename)
    try:
        mtime_ns = os.stat(path).st_mtime_ns
        cached = _ASSET_HASH_CACHE.get(filename)
        if cached and cached[0] == mtime_ns:
            digest = cached[1]
        else:
            with open(path, "rb") as fh:
                digest = hashlib.sha256(fh.read()).hexdigest()[:10]
            _ASSET_HASH_CACHE[filename] = (mtime_ns, digest)
    except OSError:
        digest = "1"
    return url_for("static", filename=filename, v=digest)


app.jinja_env.globals["static_asset"] = static_asset

csrf = CSRFProtect(app)

csp = {
    "default-src": "'self'",
    "script-src": [
        "'self'",
        "'unsafe-inline'",
        "cdn.tailwindcss.com",
        "cdn.jsdelivr.net",
        "unpkg.com",
    ],
    "style-src": [
        "'self'",
        "'unsafe-inline'",
        "fonts.googleapis.com",
        "cdn.tailwindcss.com",
    ],
    "font-src": ["'self'", "fonts.gstatic.com"],
    "img-src": ["'self'", "data:"],
    "connect-src": "'self'",
}
Talisman(
    app,
    content_security_policy=csp,
    force_https=_force_https,
    session_cookie_secure=_force_https,
)


@app.errorhandler(CSRFError)
def handle_csrf_error(e):
    app.logger.warning(
        "CSRF validation failed on %s: %s", request.path, e.description
    )
    if request.path.startswith("/api/") or request.is_json:
        return _err(
            "Session expired or invalid security token. Please refresh and try again.",
            400,
        )
    msg = "Your session expired or was reset. Please try again."
    if request.path == "/register":
        return render_template("auth/register.html", error=msg), 400
    if request.path == "/add-store" and "user_id" in session:
        return render_template("pages/add_store.html", error=msg), 400
    return render_template("auth/login.html", error=msg), 400


@app.before_request
def _open_db_scope():
    g._db_token = begin_request_session()


@app.after_request
def _commit_db_scope(response):
    commit_request_session()
    if response.mimetype == "text/html":
        response.headers.setdefault("Cache-Control", "no-store")
    return response


@app.teardown_request
def _close_db_scope(exc=None):
    token = getattr(g, "_db_token", None)
    if token is not None:
        g._db_token = None
        close_request_session(token, had_error=exc is not None)


# ── Helpers & Validation ─────────────────────────────────────────
def is_valid_email(email):
    """Validate email format using a robust regex pattern."""
    if not email or not isinstance(email, str) or len(email) > 254:
        return False
    pat = r"^[a-zA-Z0-9._%+\-]+@[a-zA-Z0-9.\-]+\.[a-zA-Z]{2,63}$"
    return bool(re.match(pat, email))


def _get_json_body():
    data = request.get_json(silent=True)
    return data if isinstance(data, dict) else None


def _err(message, status=400):
    return jsonify({"status": "error", "error": message}), status


def _parse_num(val, cast, field, min_val=None):
    if val is None or val == "" or isinstance(val, bool):
        return None, f"Invalid {field}"
    if cast is int and isinstance(val, float) and not val.is_integer():
        return None, f"Invalid {field}"
    try:
        num = cast(val)
    except (TypeError, ValueError):
        return None, f"Invalid {field}"
    if cast is float and not math.isfinite(num):
        return None, f"Invalid {field}"
    if min_val is not None and num < min_val:
        return None, f"{field} must be >= {min_val}"
    return num, None


def _parse_opt_num(data, field, cast, default, min_val):
    raw = data.get(field)
    if raw in (None, ""):
        return default, None
    return _parse_num(raw, cast, field, min_val=min_val)


def _get_period():
    return min(max(request.args.get("period", 30, type=int), 1), 365)


def _require_sku_request(need_sku_id=True):
    data = _get_json_body()
    if data is None:
        return None, None, None, _err("Invalid JSON payload", 400)
    store_id = get_current_store_id()
    if not store_id:
        return None, None, None, _err("No store selected", 400)
    sku_id = data.get("sku_id")
    if need_sku_id and (not sku_id or not isinstance(sku_id, str)):
        return None, None, None, _err("SKU ID is required", 400)
    return data, store_id, sku_id, None


def compute_abc_analysis(skus, sales, period=30, now=None):
    """Compute ABC inventory classification over a trailing day window."""
    end_date = now or datetime.now(timezone.utc)
    start_date = end_date - timedelta(days=period)
    sku_map = {x["sku_id"]: x for x in skus}
    sku_revenue = defaultdict(float)

    for s in sales:
        sku = sku_map.get(s.get("sku_id"))
        if not sku:
            continue
        dt = parse_iso_utc(s.get("sale_date"))
        if dt is not None and start_date <= dt <= end_date:
            cost = sku.get("unit_cost") or 0
            sku_revenue[s["sku_id"]] += s["qty_sold"] * cost * 1.5

    sorted_skus = sorted(
        skus, key=lambda x: sku_revenue[x["sku_id"]], reverse=True
    )
    total_rev = sum(sku_revenue.values())
    abc, cum = [], 0.0
    for s in sorted_skus:
        rev = sku_revenue[s["sku_id"]]
        if total_rev <= 0 or rev <= 0:
            category = "C"
        else:
            prior_pct = cum / total_rev
            category = (
                "A" if prior_pct < 0.8 else "B" if prior_pct < 0.95 else "C"
            )
        cum += rev
        abc.append({
            "sku_id": s["sku_id"],
            "product_name": s["product_name"],
            "revenue": round(rev, 2),
            "category": category,
        })
    return abc


# ── Google OAuth Setup ───────────────────────────────────────────
oauth = OAuth(app)
google = oauth.register(
    name="google",
    client_id=os.environ.get("GOOGLE_CLIENT_ID"),
    client_secret=os.environ.get("GOOGLE_CLIENT_SECRET"),
    server_metadata_url=(
        "https://accounts.google.com/.well-known/openid-configuration"
    ),
    client_kwargs={"scope": "openid email profile"},
)


# ── Auth & Session Helpers ───────────────────────────────────────
def login_required(f):
    @wraps(f)
    def decorated_function(*args, **kwargs):
        if "user_id" not in session:
            return redirect("/login")
        return f(*args, **kwargs)
    return decorated_function


def _init_session(user_id, user_name, store_id=None):
    """Set up a fresh, authenticated session. Prevents session fixation."""
    session.clear()
    session["user_id"] = user_id
    session["user_name"] = user_name
    session.permanent = True
    if store_id:
        session["store_id"] = store_id


def _complete_login(user, detail="User logged in."):
    _init_session(user["user_id"], user.get("name", "User"))
    stores = get_records("stores", "user_id", user["user_id"])
    if stores:
        session["store_id"] = stores[0]["store_id"]
    add_audit_log(user["user_id"], session.get("store_id", ""), "LOGIN", detail)
    return redirect("/dashboard")


def _create_user_with_store(
    name,
    email,
    password_hash="",
    oauth_provider=None,
    oauth_id=None,
    detail="User registered.",
):
    user_id = gen_id("USR", "users")
    record = {
        "user_id": user_id,
        "name": name,
        "email": email,
        "password_hash": password_hash,
    }
    if oauth_provider:
        record.update({"oauth_provider": oauth_provider, "oauth_id": oauth_id})
    add_record("users", record)

    store_id = gen_id("STR", "stores")
    add_record("stores", {
        "store_id": store_id,
        "user_id": user_id,
        "store_name": f"{name}'s Store",
        "location": "Default",
    })
    _init_session(user_id, name, store_id)
    add_audit_log(user_id, store_id, "REGISTER", detail)
    return redirect("/dashboard")


def _get_user_stores():
    uid = session.get("user_id")
    if not uid:
        return []
    stores = getattr(g, "_user_stores", None)
    if stores is None:
        stores = get_records("stores", "user_id", uid)
        g._user_stores = stores
    return stores


def get_current_store_id():
    store_id = session.get("store_id")
    if not store_id:
        stores = _get_user_stores()
        if stores:
            store_id = stores[0]["store_id"]
            session["store_id"] = store_id
    return store_id


@app.context_processor
def inject_user_stores():
    if "user_id" in session:
        return dict(
            user_stores=_get_user_stores(),
            current_store_id=session.get("store_id"),
            current_user=session.get("user_name"),
        )
    return dict(user_stores=[])


# ── Auth Routes ──────────────────────────────────────────────────

@app.route("/login", methods=["GET", "POST"])
def login():
    if request.method == "POST":
        email = request.form.get("email", "").strip().lower()
        password = request.form.get("password", "")

        if not email or not password:
            return render_template(
                "auth/login.html", error="Email and password are required."
            )
        user = get_one("users", "email", email)
        if not user:
            return render_template(
                "auth/login.html", error="Invalid email or password."
            )
        pw_hash = user.get("password_hash") or ""
        if not pw_hash:
            return render_template(
                "auth/login.html",
                error=(
                    "This account uses Google Sign-In. "
                    "Please use the Google button below."
                ),
            )
        if not check_password_hash(pw_hash, password):
            return render_template(
                "auth/login.html", error="Invalid email or password."
            )

        return _complete_login(user)
    return render_template("auth/login.html")


@app.route("/register", methods=["GET", "POST"])
def register():
    if request.method == "POST":
        name = request.form.get("name", "").strip()
        email = request.form.get("email", "").strip().lower()
        password = request.form.get("password", "")
        confirm = request.form.get("confirm_password", "")

        if not name or not email or not password:
            return render_template(
                "auth/register.html", error="All fields are required."
            )
        if len(password) < 8:
            return render_template(
                "auth/register.html",
                error="Password must be at least 8 characters.",
            )
        if password != confirm:
            return render_template(
                "auth/register.html", error="Passwords do not match."
            )
        if not is_valid_email(email):
            return render_template(
                "auth/register.html",
                error="Please enter a valid email address.",
            )
        if get_one("users", "email", email):
            return render_template(
                "auth/register.html", error="Email already exists."
            )

        return _create_user_with_store(
            name, email, password_hash=generate_password_hash(password)
        )
    return render_template("auth/register.html")


@app.route("/login/google")
def login_google():
    cid = os.environ.get("GOOGLE_CLIENT_ID")
    csec = os.environ.get("GOOGLE_CLIENT_SECRET")
    if not cid or not csec:
        return render_template(
            "auth/login.html",
            error="Google OAuth is not configured on the server.",
        )
    return google.authorize_redirect(url_for("authorize_google", _external=True))


@app.route("/login/google/callback")
def authorize_google():
    try:
        token = google.authorize_access_token()
        user_info = token.get("userinfo") or google.userinfo()
    except Exception:
        app.logger.exception("Google OAuth callback failed")
        return render_template(
            "auth/login.html", error="Google sign-in failed. Please try again."
        )

    if user_info.get("email_verified") is False:
        return render_template(
            "auth/login.html",
            error="Your Google email address is not verified.",
        )

    email = user_info.get("email", "").strip().lower()
    if not email:
        return render_template(
            "auth/login.html",
            error="Could not retrieve email from Google.",
        )

    name = user_info.get("name", email.split("@")[0])
    oauth_id = user_info.get("sub", "")
    user = get_one("users", "email", email)

    if not user:
        return _create_user_with_store(
            name,
            email,
            oauth_provider="google",
            oauth_id=oauth_id,
            detail="User registered via Google OAuth.",
        )
    if user.get("oauth_provider") != "google":
        return render_template(
            "auth/login.html",
            error=(
                "This email is registered with a password. "
                "Please use the normal login form."
            ),
        )

    return _complete_login(user, detail="User logged in via Google OAuth.")


@app.route("/logout", methods=["POST"])
def logout():
    if "user_id" in session:
        add_audit_log(
            session["user_id"],
            session.get("store_id", ""),
            "LOGOUT",
            "User logged out.",
        )
    session.clear()
    return redirect("/login")


@app.route("/switch-store/<store_id>")
@login_required
def switch_store(store_id):
    store = get_one("stores", "store_id", store_id)
    if store and store.get("user_id") == session["user_id"]:
        session["store_id"] = store_id
    return redirect("/dashboard")


@app.route("/add-store", methods=["GET", "POST"])
@login_required
def add_store():
    if request.method == "POST":
        store_name = (request.form.get("store_name") or "").strip()
        location = (request.form.get("location") or "").strip()
        if not store_name or not location:
            return render_template("pages/add_store.html", error="All fields are required.")
        store_id = gen_id("STR", "stores")
        user_id = session["user_id"]
        add_record("stores", {
            "store_id": store_id,
            "user_id": user_id,
            "store_name": store_name,
            "location": location,
        })
        session["store_id"] = store_id
        add_audit_log(
            user_id, store_id, "CREATE_STORE", f"Created store: {store_name}"
        )
        return redirect("/dashboard")
    return render_template("pages/add_store.html")


@app.route("/health")
def health_check():
    return jsonify({"status": "healthy", "timestamp": utc_now_iso()}), 200


@app.route("/")
def index():
    return redirect("/dashboard" if "user_id" in session else "/login")


def _get_audit_logs_for_store(store_id):
    logs = get_records("audit_log", "store_id", store_id)
    logs.sort(key=lambda l: (l.get("timestamp") or "", l.get("created_at") or ""))
    unique_uids = [uid for uid in dict.fromkeys(log.get("user_id") for log in logs) if uid]
    users_cache = {
        u["user_id"]: u.get("name", u["user_id"])
        for u in get_records_in("users", "user_id", unique_uids)
    }
    for log in logs:
        uid = log.get("user_id")
        log["username"] = users_cache.get(uid, uid)
    return logs


@app.route("/dashboard")
@login_required
def dashboard():
    store_id = get_current_store_id()
    if not store_id:
        return "No store available."
    if not has_any_record("alerts", {"store_id": store_id}):
        run_all_alerts(store_id)
    return render_template("pages/app.html", initial_tab="dashboard", logs=[])


@app.route("/stocks")
@login_required
def stocks_page():
    return render_template("pages/app.html", initial_tab="stocks", logs=[])


@app.route("/add-item")
@login_required
def add_item_page():
    return render_template("pages/app.html", initial_tab="add-item", logs=[])


@app.route("/audit")
@login_required
def audit_page():
    store_id = get_current_store_id()
    logs = _get_audit_logs_for_store(store_id)
    return render_template("pages/app.html", initial_tab="audit", logs=logs)


@app.route("/api/audit")
@login_required
def api_audit():
    store_id = get_current_store_id()
    logs = _get_audit_logs_for_store(store_id)
    return jsonify(list(reversed(logs)))


# ── Core API Routes ──────────────────────────────────────────────

@app.route("/api/summary")
@login_required
def api_summary():
    store_id = get_current_store_id()
    alerts = get_records("alerts", "store_id", store_id)
    skus = get_records("skus", "store_id", store_id)
    stock_records = get_records("stock", "store_id", store_id)
    sku_map = {s["sku_id"]: s for s in skus}
    total_stock_value = sum(
        stk.get("qty_on_hand", 0) * sku_map[stk["sku_id"]].get("unit_cost", 0)
        for stk in stock_records
        if stk["sku_id"] in sku_map
    )
    severity_counts = Counter(a.get("severity") for a in alerts)
    return jsonify({
        "total_skus": len(skus),
        "critical": severity_counts.get("critical", 0),
        "warning": severity_counts.get("warning", 0),
        "info": severity_counts.get("info", 0),
        "ok": severity_counts.get("ok", 0),
        "total_stock_value": round(total_stock_value, 2),
    })


@app.route("/api/alerts")
@login_required
def api_alerts():
    store_id = get_current_store_id()
    alerts = get_records("alerts", "store_id", store_id)
    alerts.sort(key=lambda x: SEV_RANK.get(x["severity"], 99))
    return jsonify(alerts)


@app.route("/api/refresh", methods=["POST"])
@login_required
def api_refresh():
    store_id = get_current_store_id()
    if store_id:
        refresh_all_metrics(store_id)
        run_all_alerts(store_id)
    return jsonify({"status": "ok", "refreshed_at": utc_now_iso()})


@app.route("/api/stocks")
@login_required
def api_stocks():
    store_id = get_current_store_id()
    if not store_id:
        return jsonify([])
    skus = get_records("skus", "store_id", store_id)
    alert_map = {
        a["sku_id"]: a for a in get_records("alerts", "store_id", store_id)
    }
    stock_map = {
        s["sku_id"]: s for s in get_records("stock", "store_id", store_id)
    }
    metrics_map = get_fresh_metrics_map(
        store_id, _records=get_records("metrics", "store_id", store_id)
    )
    if any(sku["sku_id"] not in metrics_map for sku in skus):
        refreshed = refresh_all_metrics(store_id) or []
        metrics_map = {m["sku_id"]: m for m in refreshed}

    merged = []
    for sku in skus:
        sku_id = sku["sku_id"]
        metrics = metrics_map.get(sku_id) or get_metrics(sku_id, store_id)
        alert = alert_map.get(sku_id)
        merged.append({
            "sku_id": sku_id,
            "product_name": sku["product_name"],
            "category": sku.get("category", ""),
            "unit_cost": sku.get("unit_cost", 0),
            "lead_time_days": sku.get("lead_time_days", 7),
            "qty_on_hand": stock_map.get(sku_id, {}).get("qty_on_hand", 0),
            "rop": metrics.get("rop", 0),
            "eoq": metrics.get("eoq", 0),
            "safety_stock": metrics.get("safety_stock", 0),
            "daily_demand": metrics.get("daily_demand_simple", 0),
            "days_of_cover": metrics.get("days_of_cover", 0),
            "trend_14d": metrics.get("trend_14d", 0),
            "severity": alert["severity"] if alert else "info",
        })
    return jsonify(merged)


@app.route("/api/sku/new", methods=["POST"])
@login_required
def api_sku_new():
    data, store_id, _, err_resp = _require_sku_request(need_sku_id=False)
    if err_resp:
        return err_resp

    raw_name = data.get("product_name")
    product_name = raw_name.strip() if isinstance(raw_name, str) else ""
    if not product_name:
        return _err("Product name is required", 400)

    qty_on_hand, err = _parse_opt_num(data, "qty_on_hand", int, 0, 0)
    if err:
        return _err(err, 400)

    parsed_floats = {}
    for field in ("unit_cost", "order_cost", "hold_cost_annual"):
        val, err = _parse_opt_num(data, field, float, 0.0, 0)
        if err:
            return _err(err, 400)
        parsed_floats[field] = val

    lead_time_days, err = _parse_opt_num(data, "lead_time_days", int, 7, 1)
    if err:
        return _err(err, 400)

    category = data.get("category")
    if isinstance(category, str):
        category = category.strip()

    sku_id = gen_id("SKU", "skus")
    sku_rec = {
        "sku_id": sku_id,
        "store_id": store_id,
        "product_name": product_name,
        "category": category,
        "lead_time_days": lead_time_days,
        **parsed_floats,
    }
    add_record("skus", sku_rec)
    add_record("stock", {
        "sku_id": sku_id,
        "store_id": store_id,
        "qty_on_hand": qty_on_hand,
    })

    calc_all_metrics(
        sku_id,
        store_id,
        _sku=sku_rec,
        _sales_30d=[],
        _qty_on_hand=qty_on_hand,
    )
    run_all_alerts(store_id)
    add_audit_log(
        session["user_id"],
        store_id,
        "CREATE",
        f"Added new SKU: {sku_id} ({product_name}) with {qty_on_hand} units.",
    )
    return jsonify({"status": "ok", "sku_id": sku_id})


@app.route("/api/sku/sell", methods=["POST"])
@login_required
def api_sku_sell():
    data, store_id, sku_id, err_resp = _require_sku_request()
    if err_resp:
        return err_resp

    qty, err = _parse_num(data.get("qty_to_sell"), int, "qty_to_sell", min_val=1)
    if err:
        return _err(err, 400)

    scoped = {"sku_id": sku_id, "store_id": store_id}
    stock_rows = get_records_compound("stock", scoped)
    stock = stock_rows[0] if stock_rows else None
    if not stock:
        return _err("SKU not found", 404)

    current_qty = stock.get("qty_on_hand", 0)
    if qty > current_qty:
        return _err("Not enough stock", 400)

    new_qty = current_qty - qty
    update_record_compound("stock", scoped, {"qty_on_hand": new_qty})
    add_record("sales_log", {
        "sale_id": gen_id("SAL", "sales_log"),
        "sku_id": sku_id,
        "store_id": store_id,
        "qty_sold": qty,
        "sale_date": utc_now_iso(),
    })

    calc_all_metrics(sku_id, store_id, _qty_on_hand=new_qty)
    run_all_alerts(store_id)
    add_audit_log(
        session["user_id"],
        store_id,
        "SALE",
        f"Sold {qty} units of SKU: {sku_id}. New total: {new_qty}.",
    )
    return jsonify({"status": "ok", "new_qty": new_qty})


@app.route("/api/sku/restock", methods=["POST"])
@login_required
def api_sku_restock():
    data, store_id, sku_id, err_resp = _require_sku_request()
    if err_resp:
        return err_resp

    qty, err = _parse_num(data.get("qty_to_add"), int, "qty_to_add", min_val=1)
    if err:
        return _err("Quantity must be greater than 0", 400)

    scoped = {"sku_id": sku_id, "store_id": store_id}
    stock_rows = get_records_compound("stock", scoped)
    stock = stock_rows[0] if stock_rows else None
    if not stock:
        return _err("SKU not found", 404)

    new_qty = stock["qty_on_hand"] + qty
    update_record_compound("stock", scoped, {"qty_on_hand": new_qty})
    calc_all_metrics(sku_id, store_id, _qty_on_hand=new_qty)
    run_all_alerts(store_id)
    add_audit_log(
        session["user_id"],
        store_id,
        "RESTOCK",
        f"Restocked SKU: {sku_id} by {qty}. New total: {new_qty}.",
    )
    return jsonify({"status": "ok", "new_qty": new_qty})


@app.route("/api/sku/update", methods=["POST"])
@login_required
def api_sku_update():
    data, store_id, sku_id, err_resp = _require_sku_request()
    if err_resp:
        return err_resp

    sku = get_one("skus", "sku_id", sku_id)
    if not sku or sku.get("store_id") != store_id:
        return _err("SKU not found", 404)

    updates = {}
    if "product_name" in data:
        raw_name = data["product_name"]
        name = raw_name.strip() if isinstance(raw_name, str) else ""
        if not name:
            return _err("Product name cannot be empty", 400)
        updates["product_name"] = name
    if "category" in data:
        cat = data["category"]
        updates["category"] = cat.strip() if isinstance(cat, str) else cat
    if "unit_cost" in data:
        unit_cost, err = _parse_num(
            data["unit_cost"], float, "unit_cost", min_val=0
        )
        if err:
            return _err(err, 400)
        updates["unit_cost"] = unit_cost

    qty_on_hand = None
    if "qty_on_hand" in data:
        qty_on_hand, err = _parse_num(
            data["qty_on_hand"], int, "qty_on_hand", min_val=0
        )
        if err:
            return _err(err, 400)

    scoped = {"sku_id": sku_id, "store_id": store_id}
    if updates:
        update_record_compound("skus", scoped, updates)
    if qty_on_hand is not None:
        update_record_compound("stock", scoped, {"qty_on_hand": qty_on_hand})

    calc_all_metrics(sku_id, store_id, _qty_on_hand=qty_on_hand)
    run_all_alerts(store_id)
    add_audit_log(
        session["user_id"], store_id, "UPDATE", f"Updated details for SKU: {sku_id}."
    )
    return jsonify({"status": "ok"})


@app.route("/api/sku/delete", methods=["POST"])
@login_required
def api_sku_delete():
    _, store_id, sku_id, err_resp = _require_sku_request()
    if err_resp:
        return err_resp

    sku = get_one("skus", "sku_id", sku_id)
    if not sku or sku.get("store_id") != store_id:
        return _err("SKU not found", 404)

    scoped = {"sku_id": sku_id, "store_id": store_id}
    for table in ("skus", "stock", "metrics", "alerts"):
        delete_records_compound(table, scoped)

    add_audit_log(
        session["user_id"],
        store_id,
        "DELETE",
        f"Deleted SKU: {sku_id} from inventory.",
    )
    return jsonify({"status": "ok"})


# ── Analytics Routes ─────────────────────────────────────────────

@app.route("/analytics")
@login_required
def analytics_page():
    return render_template("pages/app.html", initial_tab="analytics", logs=[])


def _sales_cutoff_iso(days):
    # 1-day margin keeps non-UTC ISO offsets intact before exact parse_iso_utc filtering.
    cutoff = datetime.now(timezone.utc) - timedelta(days=days + 1)
    return cutoff.isoformat().replace("+00:00", "Z")


@app.route("/api/analytics/sales_history")
@login_required
def api_sales_history():
    store_id = get_current_store_id()
    period = _get_period()
    end_date = datetime.now(timezone.utc)
    start_date = end_date - timedelta(days=period)
    daily_sales = defaultdict(int)
    sales = get_records_since(
        "sales_log",
        {"store_id": store_id},
        "sale_date",
        _sales_cutoff_iso(period),
    )
    for s in sales:
        dt = parse_iso_utc(s.get("sale_date"))
        if dt is not None and start_date <= dt <= end_date:
            daily_sales[dt.strftime("%Y-%m-%d")] += s["qty_sold"]
    dates = [
        (start_date + timedelta(days=i)).strftime("%Y-%m-%d")
        for i in range(period + 1)
    ]
    return jsonify({
        "dates": dates, "quantities": [daily_sales[d] for d in dates]
    })


@app.route("/api/analytics/abc")
@login_required
def api_abc_analysis():
    store_id = get_current_store_id()
    period = _get_period()
    sales = get_records_since(
        "sales_log",
        {"store_id": store_id},
        "sale_date",
        _sales_cutoff_iso(period),
    )
    return jsonify(compute_abc_analysis(
        get_records("skus", "store_id", store_id), sales, period=period
    ))


@app.route("/api/analytics/dead_stock")
@login_required
def api_dead_stock():
    store_id = get_current_store_id()
    sku_map = {
        x["sku_id"]: x for x in get_records("skus", "store_id", store_id)
    }
    now = datetime.now(timezone.utc)
    recent_sales = get_records_since(
        "sales_log",
        {"store_id": store_id},
        "sale_date",
        _sales_cutoff_iso(30),
    )
    recent = {
        s["sku_id"]
        for s in recent_sales
        if (dt := parse_iso_utc(s.get("sale_date"))) is not None
        and (now - dt).days < 30
    }
    dead = [
        {
            "sku_id": s["sku_id"],
            "product_name": sku_map[s["sku_id"]]["product_name"],
            "qty_on_hand": s["qty_on_hand"],
            "capital_tied_up": (
                s["qty_on_hand"] * (sku_map[s["sku_id"]].get("unit_cost") or 0)
            ),
        }
        for s in get_records("stock", "store_id", store_id)
        if s["qty_on_hand"] > 0
        and s["sku_id"] not in recent
        and s["sku_id"] in sku_map
    ]
    return jsonify(dead)


@app.route("/api/analytics/forecast")
@login_required
def api_forecast():
    store_id = get_current_store_id()
    skus = get_records("skus", "store_id", store_id)
    metrics_map = get_fresh_metrics_map(store_id)
    sales_by_sku = defaultdict(list)
    for s in get_records("sales_log", "store_id", store_id):
        sales_by_sku[s["sku_id"]].append(s)

    return jsonify([
        {
            "sku_id": sku["sku_id"],
            "product_name": sku["product_name"],
            "predicted_14d": (
                pred := predict_demand(
                    sku["sku_id"],
                    store_id,
                    14,
                    _sales=sales_by_sku[sku["sku_id"]],
                    _metrics=metrics_map.get(sku["sku_id"]),
                )
            ),
            "message": f"Machine Learning predicts {pred} units needed.",
        }
        for sku in skus
    ])


# ── App Initialization ───────────────────────────────────────────
init_data_dir()
with app.app_context():
    try:
        if not has_any_record("users"):
            seed_test_data()
    except Exception as e:
        print(f"Startup failed: {e}")

if __name__ == "__main__":
    with app.app_context():
        try:
            for store in get_records("stores"):
                refresh_all_metrics(store["store_id"])
                run_all_alerts(store["store_id"])
        except Exception as e:
            print(f"Startup tasks failed: {e}")
    debug = os.environ.get("FLASK_DEBUG", "0") == "1"
    app.run(host="0.0.0.0", debug=debug, port=5000)

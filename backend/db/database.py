"""
FullStock Database Layer — Supabase PostgreSQL / SQLite via SQLAlchemy ORM

Models for: users, stores, skus, stock, sales_log, metrics, alerts, audit_log
"""

import os
from contextlib import contextmanager
from contextvars import ContextVar
from datetime import datetime, timezone
from urllib.parse import parse_qsl, urlencode, urlsplit, urlunsplit
from dotenv import load_dotenv
from sqlalchemy import (
    Boolean,
    Column,
    DateTime,
    Float,
    Index,
    Integer,
    String,
    Text,
    create_engine,
)
from sqlalchemy.orm import declarative_base, sessionmaker
from sqlalchemy.pool import NullPool

load_dotenv()

# ── Connection ────────────────────────────────────────────────────
_DEFAULT_SQLITE_URL = "sqlite:///data/local.db"


def build_engine_config(raw_url=None):
    """Return (url, engine_kwargs, is_sqlite) for Supabase Postgres or SQLite."""
    url = (raw_url or "").strip() or _DEFAULT_SQLITE_URL
    if url.startswith("sqlite"):
        return url, {"connect_args": {}, "echo": False}, True

    if url.startswith("postgres://"):
        url = url.replace("postgres://", "postgresql+psycopg://", 1)
    elif url.startswith("postgresql://"):
        url = url.replace("postgresql://", "postgresql+psycopg://", 1)

    parts = urlsplit(url)
    host = (parts.hostname or "").lower()
    is_supabase = (
        host.endswith(".supabase.co") or host.endswith(".supabase.com")
    )

    query_pairs = parse_qsl(parts.query, keep_blank_values=True)
    pgbouncer_val = next(
        (v.lower() for k, v in query_pairs if k == "pgbouncer"), ""
    )
    is_tx_pooler = parts.port == 6543 or pgbouncer_val in ("1", "true", "yes")

    # Strip pgbouncer query param because psycopg/libpq rejects unknown URI options.
    filtered = [(k, v) for k, v in query_pairs if k != "pgbouncer"]
    if is_supabase and not any(k == "sslmode" for k, _ in filtered):
        filtered.append(("sslmode", "require"))

    normalized_url = urlunsplit((
        parts.scheme,
        parts.netloc,
        parts.path,
        urlencode(filtered),
        parts.fragment,
    ))

    connect_args = {}
    engine_kwargs = {"connect_args": connect_args, "echo": False}
    if is_tx_pooler:
        engine_kwargs["poolclass"] = NullPool
        if normalized_url.startswith("postgresql+psycopg://"):
            # Disabling auto-prepare prevents statement-not-found errors under Supavisor transaction mode.
            connect_args["prepare_threshold"] = None
    else:
        engine_kwargs.update({
            "pool_size": 5,
            "max_overflow": 10,
            "pool_recycle": 1800,
            "pool_pre_ping": True,
        })

    return normalized_url, engine_kwargs, False


DATABASE_URL, engine_kwargs, is_sqlite = build_engine_config(
    os.environ.get("DATABASE_URL")
)

engine = create_engine(DATABASE_URL, **engine_kwargs)
SessionLocal = sessionmaker(bind=engine)
Base = declarative_base()
_req_session = ContextVar("_req_session", default=None)


def _utcnow():
    return datetime.now(timezone.utc)


class TimestampMixin:
    """Shared created_at / updated_at columns for mutable tables."""
    created_at = Column(DateTime(timezone=True), default=_utcnow)
    updated_at = Column(
        DateTime(timezone=True), default=_utcnow, onupdate=_utcnow
    )


# ── Session Helper ────────────────────────────────────────────────
def begin_request_session():
    """Start a lazy request-scoped session slot and return its reset token."""
    return _req_session.set([None])


def commit_request_session():
    """Commit the request-scoped DB session if one was opened."""
    slot = _req_session.get()
    if slot and slot[0] is not None:
        slot[0].commit()


def close_request_session(token, had_error=False):
    """Roll back on error, close any opened request session, and reset context."""
    slot = _req_session.get()
    try:
        if slot and slot[0] is not None:
            if had_error:
                slot[0].rollback()
            slot[0].close()
    finally:
        _req_session.reset(token)


@contextmanager
def get_session():
    """Yield request-scoped or standalone DB session with commit/rollback."""
    slot = _req_session.get()
    if slot is not None:
        if slot[0] is None:
            slot[0] = SessionLocal()
        try:
            yield slot[0]
            slot[0].flush()
        except Exception:
            slot[0].rollback()
            raise
        return

    session = SessionLocal()
    try:
        yield session
        session.commit()
    except Exception:
        session.rollback()
        raise
    finally:
        session.close()


# ── Models ────────────────────────────────────────────────────────

class User(TimestampMixin, Base):
    __tablename__ = "users"

    user_id        = Column(String(20), primary_key=True)
    name           = Column(String(100), nullable=False)
    email          = Column(String(255), nullable=False, unique=True)
    password_hash  = Column(String(255), nullable=True)  # Nullable for OAuth-only users
    oauth_provider = Column(String(50), nullable=True)   # e.g. "google"
    oauth_id       = Column(String(255), nullable=True)  # Provider's user ID

    __table_args__ = (Index("idx_users_email", "email"),)


class Store(TimestampMixin, Base):
    __tablename__ = "stores"

    store_id   = Column(String(20), primary_key=True)
    user_id    = Column(String(20), nullable=False)
    store_name = Column(String(100), nullable=False)
    location   = Column(String(100))

    __table_args__ = (Index("idx_stores_user_id", "user_id"),)


class SKU(TimestampMixin, Base):
    __tablename__ = "skus"

    sku_id           = Column(String(20), primary_key=True)
    store_id         = Column(String(20), nullable=False)
    product_name     = Column(String(150), nullable=False)
    category         = Column(String(100))
    unit_cost        = Column(Float, default=0)
    order_cost       = Column(Float, default=0)
    hold_cost_annual = Column(Float, default=0)
    lead_time_days   = Column(Integer, default=7)

    __table_args__ = (
        Index("idx_skus_store_id", "store_id"),
        Index("idx_skus_category", "category"),
    )


class Stock(TimestampMixin, Base):
    __tablename__ = "stock"

    id          = Column(Integer, primary_key=True, autoincrement=True)
    stock_id    = Column(String(20), nullable=True)
    sku_id      = Column(String(20), nullable=False)
    store_id    = Column(String(20), nullable=False)
    qty_on_hand = Column(Integer, default=0)

    __table_args__ = (
        Index("idx_stock_sku_id", "sku_id"),
        Index("idx_stock_store_id", "store_id"),
        Index("idx_stock_sku_store", "sku_id", "store_id"),
    )


class SalesLog(TimestampMixin, Base):
    __tablename__ = "sales_log"

    sale_id   = Column(String(20), primary_key=True)
    sku_id    = Column(String(20), nullable=False)
    store_id  = Column(String(20), nullable=False)
    qty_sold  = Column(Integer, nullable=False)
    sale_date = Column(String(50), nullable=False)  # Keep as string for backward compat

    __table_args__ = (
        Index("idx_sales_sku_id", "sku_id"),
        Index("idx_sales_store_id", "store_id"),
        Index("idx_sales_date", "sale_date"),
        Index("idx_sales_sku_store", "sku_id", "store_id"),
        Index("idx_sales_store_date", "store_id", "sale_date"),
    )


class Metric(Base):
    __tablename__ = "metrics"

    id                    = Column(Integer, primary_key=True, autoincrement=True)
    sku_id                = Column(String(20), nullable=False)
    store_id              = Column(String(20), nullable=False)
    timestamp             = Column(String(50))
    daily_demand_simple   = Column(Float, default=0)
    daily_demand_weighted = Column(Float, default=0)
    safety_stock          = Column(Float, default=0)
    eoq                   = Column(Float, default=0)
    rop                   = Column(Float, default=0)
    days_of_cover         = Column(Float, default=0)
    trend_14d             = Column(Float, default=0)

    __table_args__ = (
        Index("idx_metrics_store_id", "store_id"),
        Index("idx_metrics_sku_store", "sku_id", "store_id"),
    )


class Alert(Base):
    __tablename__ = "alerts"

    id              = Column(Integer, primary_key=True, autoincrement=True)
    sku_id          = Column(String(20), nullable=False)
    store_id        = Column(String(20), nullable=False)
    product_name    = Column(String(150))
    qty_on_hand     = Column(Integer, default=0)
    rop             = Column(Float, default=0)
    eoq             = Column(Float, default=0)
    days_of_cover   = Column(Float, default=0)
    trend_14d       = Column(Float, default=0)
    severity        = Column(String(20))
    should_buy      = Column(Boolean, default=False)
    qty_to_buy      = Column(Integer, default=0)
    low_demand_flag = Column(Boolean, default=False)
    reason          = Column(String(255))
    timestamp       = Column(String(50))

    __table_args__ = (
        Index("idx_alerts_store_id", "store_id"),
        Index("idx_alerts_sku_store", "sku_id", "store_id"),
    )


class AuditLog(TimestampMixin, Base):
    __tablename__ = "audit_log"

    log_id    = Column(String(20), primary_key=True)
    user_id   = Column(String(20), nullable=False)
    store_id  = Column(String(20))
    action    = Column(String(50), nullable=False)
    details   = Column(Text)
    timestamp = Column(String(50))

    __table_args__ = (
        Index("idx_audit_user_id", "user_id"),
        Index("idx_audit_store_id", "store_id"),
        Index("idx_audit_store_ts", "store_id", "timestamp", "created_at"),
    )


# ── Table Registry ───────────────────────────────────────────────
TABLE_MAP = {
    "users": User,
    "stores": Store,
    "skus": SKU,
    "stock": Stock,
    "sales_log": SalesLog,
    "metrics": Metric,
    "alerts": Alert,
    "audit_log": AuditLog,
}

# Primary ID field for each table (used by gen_id)
ID_FIELD_MAP = {
    "users": "user_id",
    "stores": "store_id",
    "skus": "sku_id",
    "stock": "stock_id",
    "sales_log": "sale_id",
    "audit_log": "log_id",
}


def init_db():
    """Create all tables if they don't exist."""
    if is_sqlite and DATABASE_URL.startswith("sqlite:///"):
        sqlite_path = DATABASE_URL[len("sqlite:///"):]
        if sqlite_path and sqlite_path != ":memory:":
            parent = os.path.dirname(os.path.abspath(sqlite_path))
            os.makedirs(parent, exist_ok=True)
    Base.metadata.create_all(engine)
    print("[OK] Database tables created/verified.")

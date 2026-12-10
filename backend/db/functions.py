"""
FullStock Data Access Layer — SQLAlchemy ORM-backed
"""

from datetime import datetime, timezone
from sqlalchemy import DateTime, func

from backend.db.database import ID_FIELD_MAP, TABLE_MAP, get_session, init_db

_MODEL_COLS = {
    m: tuple(c.name for c in m.__table__.columns) for m in TABLE_MAP.values()
}
_DT_COLS = {
    m: frozenset(
        c.name for c in m.__table__.columns if isinstance(c.type, DateTime)
    )
    for m in TABLE_MAP.values()
}


# ── Timestamp & Row Conversion ───────────────────────────────────

def utc_now_iso():
    """Return current UTC timestamp in clean ISO-8601 Z format."""
    return datetime.now(timezone.utc).isoformat().replace("+00:00", "Z")


def parse_iso_utc(value):
    """Parse an ISO-8601 string (including legacy +00:00Z) or datetime to UTC."""
    if isinstance(value, datetime):
        if value.tzinfo is None:
            return value.replace(tzinfo=timezone.utc)
        return value.astimezone(timezone.utc)
    if not isinstance(value, str):
        return None
    s = value.strip()
    if not s:
        return None
    if s.endswith("+00:00Z"):
        s = s[:-1]
    elif s.endswith("Z"):
        s = s[:-1] + "+00:00"
    try:
        dt = datetime.fromisoformat(s)
    except ValueError:
        return None
    if dt.tzinfo is None:
        return dt.replace(tzinfo=timezone.utc)
    return dt.astimezone(timezone.utc)


def row_to_dict(row):
    """Convert a SQLAlchemy model instance to a plain dict."""
    if row is None:
        return None
    cols = _MODEL_COLS.get(type(row)) or (
        c.name for c in row.__table__.columns
    )
    d = {}
    for name in cols:
        val = getattr(row, name)
        if isinstance(val, datetime):
            dt = (
                val.replace(tzinfo=timezone.utc)
                if val.tzinfo is None
                else val.astimezone(timezone.utc)
            )
            d[name] = dt.isoformat().replace("+00:00", "Z")
        else:
            d[name] = val
    return d


def _parse_dt(value):
    """Ensure datetime columns get Python datetime objects, not strings."""
    if value is None or isinstance(value, datetime):
        return value
    parsed = parse_iso_utc(value)
    return parsed if parsed is not None else value


def dict_to_model(model_class, data):
    """Convert a dict to a SQLAlchemy model instance for valid columns."""
    cols = _MODEL_COLS.get(model_class)
    dt_cols = _DT_COLS.get(model_class)
    if cols is None:
        cols = tuple(c.name for c in model_class.__table__.columns)
        dt_cols = frozenset(
            c.name
            for c in model_class.__table__.columns
            if isinstance(c.type, DateTime)
        )
    valid = {}
    for name in cols:
        if name in data:
            val = data[name]
            valid[name] = _parse_dt(val) if name in dt_cols else val
    return model_class(**valid)


def _apply_filters(query, model, filters):
    """Apply equality filters for valid columns; return (query, matched)."""
    matched = False
    for k, v in filters.items():
        if hasattr(model, k):
            query = query.filter(getattr(model, k) == v)
            matched = True
    return query, matched


# ── CRUD OPS ─────────────────────────────────────────────────────

def add_record(table, record):
    """Add record with created_at/updated_at timestamps."""
    now = datetime.now(timezone.utc)
    record["created_at"] = now
    record["updated_at"] = now

    model = TABLE_MAP.get(table)
    if model is None:
        return record

    with get_session() as db:
        db.add(dict_to_model(model, record))
    return record


def add_records(table, records):
    """Bulk-insert records with timestamps in one transaction."""
    if not records:
        return []
    now = datetime.now(timezone.utc)
    for r in records:
        r["created_at"] = now
        r["updated_at"] = now

    model = TABLE_MAP.get(table)
    if model is None:
        return records

    with get_session() as db:
        db.add_all([dict_to_model(model, r) for r in records])
    return records


def update_record_compound(table, filters, updates):
    """Update record matching ALL filter key-value pairs."""
    updates["updated_at"] = datetime.now(timezone.utc)
    model = TABLE_MAP.get(table)
    if model is None or not filters:
        return

    with get_session() as db:
        query, matched = _apply_filters(db.query(model), model, filters)
        if not matched:
            return
        row = query.first()
        if row:
            for k, v in updates.items():
                if hasattr(row, k):
                    setattr(row, k, v)


def get_records(table, filt_field=None, filt_val=None):
    """Fetch records, optionally filtered by a single column."""
    filt = {filt_field: filt_val} if filt_field else {}
    return get_records_compound(table, filt)


def get_records_compound(table, filters):
    """Fetch records matching ALL filter key-value pairs."""
    model = TABLE_MAP.get(table)
    if model is None:
        return []

    with get_session() as db:
        query, _ = _apply_filters(db.query(model), model, filters)
        return [row_to_dict(r) for r in query.all()]


def has_any_record(table, filters=None):
    """Return True if at least one row exists (matching optional filters)."""
    model = TABLE_MAP.get(table)
    if model is None:
        return False

    pk_col = next(iter(model.__table__.primary_key))
    with get_session() as db:
        query, _ = _apply_filters(db.query(model), model, filters or {})
        return query.with_entities(pk_col).limit(1).first() is not None


def get_records_in(table, field, values):
    """Fetch records where `field` matches any item in `values`."""
    model = TABLE_MAP.get(table)
    if model is None or not values or not hasattr(model, field):
        return []

    unique_vals = list(dict.fromkeys(values))
    with get_session() as db:
        col = getattr(model, field)
        rows = db.query(model).filter(col.in_(unique_vals)).all()
        return [row_to_dict(r) for r in rows]


def get_records_since(table, filters, date_field, min_date_iso):
    """Fetch records matching `filters` with `date_field >= min_date_iso`."""
    model = TABLE_MAP.get(table)
    if model is None or not hasattr(model, date_field):
        return []

    with get_session() as db:
        query, _ = _apply_filters(db.query(model), model, filters or {})
        query = query.filter(getattr(model, date_field) >= min_date_iso)
        return [row_to_dict(r) for r in query.all()]


def get_one(table, id_field, id_val):
    """Fetch single record."""
    model = TABLE_MAP.get(table)
    if model is None:
        return None

    with get_session() as db:
        row = db.query(model).filter(getattr(model, id_field) == id_val).first()
        return row_to_dict(row) if row else None


def delete_records_compound(table, filters):
    """Delete all records matching ALL filter key-value pairs."""
    model = TABLE_MAP.get(table)
    if model is None or not filters:
        return 0

    with get_session() as db:
        query, matched = _apply_filters(db.query(model), model, filters)
        return query.delete() if matched else 0


def replace_records(table, filters, records):
    """Atomically replace records matching ALL filters in one transaction."""
    model = TABLE_MAP.get(table)
    if model is None or not filters:
        return

    with get_session() as db:
        query, matched = _apply_filters(db.query(model), model, filters)
        if not matched:
            return
        query.delete()
        if records:
            db.add_all([dict_to_model(model, r) for r in records])


# ── HELPERS ──────────────────────────────────────────────────────

def gen_id(prefix, table):
    """Generate next sequential prefixed ID (e.g. USR001, STR001)."""
    # shortcut: max+1 ID generation can race under concurrent writers; move to Postgres sequences when scaling writes
    model = TABLE_MAP.get(table)
    id_field = ID_FIELD_MAP.get(table)
    if model is None or id_field is None:
        return f"{prefix}001"

    col = getattr(model, id_field)
    with get_session() as db:
        top = (
            db.query(col)
            .filter(col.like(f"{prefix}%"))
            .order_by(func.length(col).desc(), col.desc())
            .first()
        )
        if top and top[0]:
            try:
                return f"{prefix}{int(top[0][len(prefix):]) + 1:03d}"
            except ValueError:
                pass
        results = db.query(col).filter(col.like(f"{prefix}%")).all()

    max_num = 0
    for (val,) in results:
        if val and isinstance(val, str) and val.startswith(prefix):
            try:
                max_num = max(max_num, int(val[len(prefix):]))
            except ValueError:
                pass
    return f"{prefix}{max_num + 1:03d}"


def init_data_dir():
    """Initialize database tables."""
    init_db()


def add_audit_log(user_id, store_id, action, details):
    """Log an action to the audit log."""
    log = {
        "log_id": gen_id("LOG", "audit_log"),
        "user_id": user_id,
        "store_id": store_id,
        "action": action,
        "details": details,
        "timestamp": datetime.now(timezone.utc).strftime("%Y-%m-%d %H:%M:%S"),
    }
    add_record("audit_log", log)
    return log

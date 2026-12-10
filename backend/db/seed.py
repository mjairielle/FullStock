from backend.db.functions import add_record, add_records, gen_id
from datetime import datetime, timedelta, timezone
from werkzeug.security import generate_password_hash
import random


def seed_test_data():
    """Generate sample data."""

    # USER — with hashed password
    user_id = gen_id("USR", "users")
    add_record("users", {
        "user_id": user_id,
        "name": "Demo User",
        "email": "demo@test.com",
        "password_hash": generate_password_hash("demo1234")
    })

    # STORE
    store_id = gen_id("STR", "stores")
    add_record("stores", {
        "store_id": store_id,
        "user_id": user_id,
        "store_name": "Demo Store",
        "location": "Manila"
    })

    # SKUs (3 products)
    product_names = ["Wireless Mouse", "Mechanical Keyboard", "LED Monitor"]
    sku_base = int(gen_id("SKU", "skus")[3:])
    sku_rows = []
    skus = []
    for i, name in enumerate(product_names):
        sku_id = f"SKU{sku_base + i:03d}"
        skus.append(sku_id)
        sku_rows.append({
            "sku_id": sku_id,
            "store_id": store_id,
            "product_name": name,
            "unit_cost": 100 + (i * 50),
            "order_cost": 50,
            "hold_cost_annual": 25,
            "lead_time_days": 7,
            "category": "electronics"
        })
    add_records("skus", sku_rows)

    # STOCK
    stk_base = int(gen_id("STK", "stock")[3:])
    add_records("stock", [
        {
            "stock_id": f"STK{stk_base + i:03d}",
            "sku_id": sku_id,
            "store_id": store_id,
            "qty_on_hand": random.randint(50, 200)
        }
        for i, sku_id in enumerate(skus)
    ])

    # SALES_LOG (30 days)
    sal_num = int(gen_id("SAL", "sales_log")[3:])
    sales_rows = []
    now = datetime.now(timezone.utc)
    for day_offset in range(30):
        day_dt = now - timedelta(days=day_offset)
        sale_date = day_dt.isoformat().replace("+00:00", "Z")
        for sku_id in skus:
            if random.random() > 0.3:  # 70% chance sale
                sales_rows.append({
                    "sale_id": f"SAL{sal_num:03d}",
                    "sku_id": sku_id,
                    "store_id": store_id,
                    "qty_sold": random.randint(1, 10),
                    "sale_date": sale_date
                })
                sal_num += 1
    add_records("sales_log", sales_rows)

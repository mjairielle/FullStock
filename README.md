# FullStock: Intelligent Inventory Management

COLLABORATOR: cuteszme
CHECK-OUT OUR DEPLOYED APPLICATION IN RENDER: https://fullstock-l1pv.onrender.com/

FullStock is a modern, web-based Inventory Management and Demand Forecasting System. Built with Python and Flask, it transitions businesses from reactive stock tracking to **proactive inventory intelligence** using data analytics and predictive machine learning.

![FullStock Dashboard](https://img.shields.io/badge/Status-Production_Ready-brightgreen)
![Python](https://img.shields.io/badge/Python-3.13-blue)
![Flask](https://img.shields.io/badge/Flask-Web_Framework-black)

## 🎯 Core Features

*   **Smart Inventory Alerts**: Calculates Reorder Point (ROP) and Economic Order Quantity (EOQ) for every product.
*   **Quick Action Restocking**: Integrated UI buttons to instantly restock the optimal EOQ amount with a single click.
*   **Machine Learning Forecasting**: Uses linear regression (OLS) on historical sales and seasonality to predict future demand.
*   **Comprehensive Audit Trail**: Immutable logging of all system actions (sales, restocking, creation) for total accountability.
*   **Multi-Store Architecture**: Manage inventory across multiple geographic locations from a single unified dashboard.
*   **Sleek Dark Mode**: Includes a custom, smart CSS-inversion Dark Mode toggle.

## 🛠️ Technology Stack

*   **Backend:** Python 3, Flask
*   **Database:** Supabase PostgreSQL (psycopg 3, SQLAlchemy; SQLite fallback for local dev/tests)
*   **Authentication:** Google OAuth 2.0 (Authlib)
*   **Security:** Flask-Talisman (HTTPS, CSP, CSRF protection)
*   **Forecasting:** Pure-Python linear regression (OLS)
*   **Frontend:** Vanilla HTML/JS, Tailwind CSS, Chart.js

## 🚀 Getting Started

### Local Development

1. Clone the repository
2. Set up a Python virtual environment:
   ```bash
   python -m venv .venv
   source .venv/bin/activate  # On Windows use: .venv\Scripts\activate
   ```
3. Install dependencies:
   ```bash
   pip install -r requirements.txt
   ```
4. Configure Environment Variables. Copy `.env.example` to `.env`:
   ```env
   SECRET_KEY=your_secret_key
   DATABASE_URL=postgresql://postgres.<project-ref>:<db-password>@aws-0-<region>.pooler.supabase.com:6543/postgres?sslmode=require
   # Or use SQLite locally: DATABASE_URL=sqlite:///data/local.db
   GOOGLE_CLIENT_ID=your_google_id
   GOOGLE_CLIENT_SECRET=your_google_secret
   ```
5. (Supabase only) Apply the schema and RLS lockdown in [`supabase/migrations/20261204000000_initial_schema.sql`](supabase/migrations/20261204000000_initial_schema.sql) via the Supabase SQL Editor or `supabase db push`.
6. Run the application:
   ```bash
   FLASK_APP=backend.app flask run
   ```

### Docker Deployment

To run the application in Docker connected to Supabase:

1. Configure your `.env.docker` file with your Supabase `DATABASE_URL` (and secrets).
2. Run the build command:
   ```bash
   docker compose up --build -d
   ```

To run with an isolated local PostgreSQL container instead of Supabase, switch `DATABASE_URL` in `.env.docker` to the local `db` service URL and start the `local-db` profile:
```bash
docker compose --profile local-db up --build -d
```

## 🔒 Security Requirements for Production
When deploying to a production environment (such as Render or AWS), ensure you set `FORCE_HTTPS=1` in your environment variables. This strictly enforces secure session cookies and prevents cross-site tracking issues during the Google OAuth handoff.

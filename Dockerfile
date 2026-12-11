# Use an official Python runtime as a parent image
FROM python:3.12-slim

# Set environment variables
ENV PYTHONDONTWRITEBYTECODE=1
ENV PYTHONUNBUFFERED=1
ENV FLASK_APP=backend.app

# Set work directory
WORKDIR /app

# Note: psycopg[binary] ships bundled libpq wheels, no system-level Postgres client libraries needed

# Install Python dependencies
COPY requirements.txt .
RUN pip install --no-cache-dir -r requirements.txt

# Copy the rest of the application code
COPY . .

# Expose the port the app runs on
EXPOSE 5000

# Run with Gunicorn: 2 workers, 120s timeout
CMD ["sh", "-c", "if [ -z \"$SECRET_KEY\" ]; then echo '[WARNING] SECRET_KEY is not set; generating a shared container key (set SECRET_KEY in env to persist sessions across restarts).'; export SECRET_KEY=\"$(python -c 'import secrets; print(secrets.token_hex(32))')\"; fi; exec gunicorn --bind 0.0.0.0:${PORT:-5000} --workers 2 --timeout 120 backend.app:app"]

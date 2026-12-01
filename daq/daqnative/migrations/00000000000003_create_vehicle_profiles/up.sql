CREATE TABLE IF NOT EXISTS vehicle_profiles (
    id              TEXT PRIMARY KEY NOT NULL,
    name            TEXT NOT NULL DEFAULT '',
    description     TEXT NOT NULL DEFAULT '',
    params_json     TEXT NOT NULL,
    updated_at_ms   BIGINT NOT NULL DEFAULT 0
);

CREATE INDEX IF NOT EXISTS idx_vehicle_profiles_updated_at ON vehicle_profiles(updated_at_ms);

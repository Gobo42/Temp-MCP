-- Additive performance repair for an existing schema-version-1 database.
-- Does not change records, grants, collector compatibility or schema version.
-- Run as an administrator before deploying the updated Tapo apps.d definition.
SET SESSION lock_wait_timeout = 5;
ALTER TABLE tapoagent.measurements
    ADD INDEX IF NOT EXISTS idx_measurements_latest_live
        (sensor_id, source, collected_at, id),
    ALGORITHM=INPLACE, LOCK=NONE;

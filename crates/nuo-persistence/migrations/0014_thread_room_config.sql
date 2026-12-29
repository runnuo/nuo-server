-- Migration 14: Multi-agent group chat roster on thread_policies (ADR-0050).
ALTER TABLE thread_policies
    ADD COLUMN room_config_json TEXT CHECK (room_config_json IS NULL OR json_valid(room_config_json));

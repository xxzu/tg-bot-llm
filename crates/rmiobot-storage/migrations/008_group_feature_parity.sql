ALTER TABLE group_settings
ADD COLUMN vl_image_mod_enabled INTEGER NOT NULL DEFAULT 0;

ALTER TABLE group_settings
ADD COLUMN delete_service_messages_enabled INTEGER NOT NULL DEFAULT 0;

ALTER TABLE group_settings
ADD COLUMN agent_web_tools_enabled INTEGER NOT NULL DEFAULT 1;

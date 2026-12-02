ALTER TABLE account_templates ADD COLUMN permissions TEXT NOT NULL DEFAULT '{}';
ALTER TABLE account_templates ADD COLUMN note TEXT NOT NULL DEFAULT '';

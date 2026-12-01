ALTER TABLE documents ADD COLUMN tenant_id text NOT NULL;
CREATE UNIQUE INDEX documents_title_idx ON documents (title);

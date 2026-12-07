-- Starred files: a pin now has a kind, 'dir' (a folder, the only kind before
-- this) or 'file'. Existing pins stay and read as folders.
ALTER TABLE pins ADD COLUMN kind TEXT NOT NULL DEFAULT 'dir';

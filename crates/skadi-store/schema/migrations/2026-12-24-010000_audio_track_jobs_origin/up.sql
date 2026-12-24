-- Who asked for a playable sound track on a file (SKADI-T-0836): `import` (a
-- file that an import placed) or `backfill` (an admin's pass over the files
-- already in the library). A stop of the pass removes its waiting rows and
-- leaves the rows of imports.
ALTER TABLE audio_track_jobs ADD COLUMN origin TEXT NOT NULL DEFAULT 'import';

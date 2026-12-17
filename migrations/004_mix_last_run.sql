-- #42: when each mix's playlist was last written by a run (web or CLI). NULL until
-- its first run. A preview, a dry run or a failed run never sets it.
ALTER TABLE podcast_mixes ADD COLUMN last_run_at timestamptz;

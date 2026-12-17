-- Multi-user (#20), stage 6: every mix and podcast pick has an owner.

-- The baseline seeds one unowned default mix. It is removed here only when it is
-- provably the untouched seed of a fresh install: no people, no podcast picks, exactly
-- one mix, unowned, with no music playlist set. Any other database with unowned rows
-- (an install from before #20 that has not yet been adopted) falls through to the check
-- below and is refused.
DELETE FROM podcast_mixes
 WHERE user_id IS NULL
   AND music_playlist_id = ''
   AND NOT EXISTS (SELECT 1 FROM interlude_users)
   AND NOT EXISTS (SELECT 1 FROM podcast_subscriptions)
   AND (SELECT count(*) FROM podcast_mixes) = 1;

DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM podcast_mixes WHERE user_id IS NULL)
       OR EXISTS (SELECT 1 FROM podcast_subscriptions WHERE user_id IS NULL) THEN
        RAISE EXCEPTION 'Interlude found mixes or podcast picks with no owner. Start Interlude at commit 05e2f94 once so the account in NAVIDROME_USERNAME adopts them, then upgrade.';
    END IF;
END
$$;

ALTER TABLE podcast_mixes         ALTER COLUMN user_id SET NOT NULL;
ALTER TABLE podcast_subscriptions ALTER COLUMN user_id SET NOT NULL;

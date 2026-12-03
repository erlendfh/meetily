-- Durable capture provenance: which capture device produced a transcript row
-- ('mic', 'system', or NULL when unknown). Speaker labels are not provenance
-- (a mic row may later be labelled "Speaker 2"), so new rows get this from the
-- capture device at save/retranscription time and diarization never writes it.
--
-- The backfill below infers it from labels written before this feature. It
-- mirrors `diarization::source_tracks::source_from_label`; keep them in sync.
--   * a lone "You" (trimmed, case-insensitive) -> 'mic'
--   * every " + "-separated component is generated ("Guest", "Unknown" or
--     "Speaker <digits>") -> 'system'
--   * anything else -> NULL. The old UI could rename a "You" line to "Bob", so
--     a typed name is not evidence of the track, and "You" plus another
--     speaker is an overlap.
ALTER TABLE transcripts ADD COLUMN source_type TEXT;

UPDATE transcripts
SET source_type = CASE
    WHEN lower(trim(speaker)) = 'you' THEN 'mic'
    WHEN trim(coalesce(speaker, '')) = '' THEN NULL
    -- Split the label on ' + ' and require every component to be generated.
    WHEN NOT EXISTS (
        WITH RECURSIVE parts(part, rest) AS (
            SELECT NULL, trim(transcripts.speaker) || ' + '
            UNION ALL
            SELECT lower(trim(substr(rest, 1, instr(rest, ' + ') - 1))),
                   substr(rest, instr(rest, ' + ') + 3)
            FROM parts
            WHERE rest <> ''
        )
        SELECT 1 FROM parts
        WHERE part IS NOT NULL
          AND part NOT IN ('guest', 'unknown')
          AND NOT (part GLOB 'speaker [0-9]*' AND substr(part, 9) NOT GLOB '*[^0-9]*')
    ) THEN 'system'
    ELSE NULL
END
WHERE source_type IS NULL;

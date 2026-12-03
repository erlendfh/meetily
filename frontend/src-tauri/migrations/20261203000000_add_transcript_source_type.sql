-- Durable capture provenance: which capture device produced a transcript row
-- ('mic', 'system', or NULL when unknown). Speaker labels are not provenance
-- (a mic row may later be labelled "Speaker 2"), so new rows get this from the
-- capture device at save/retranscription time and diarization never writes it.
--
-- The backfill below infers it from the label and is valid ONLY for labels
-- written before this feature, when mic rows always carried a lone "You"
-- component. It mirrors `diarization::source_tracks::source_from_label`.
ALTER TABLE transcripts ADD COLUMN source_type TEXT;

UPDATE transcripts
SET source_type = CASE
    WHEN lower(trim(speaker)) = 'you' THEN 'mic'
    -- "You" combined with another speaker is an overlap: ambiguous, leave NULL.
    WHEN (' + ' || lower(trim(speaker)) || ' + ') LIKE '% + you + %' THEN NULL
    WHEN trim(coalesce(speaker, '')) <> '' THEN 'system'
    ELSE NULL
END
WHERE source_type IS NULL;

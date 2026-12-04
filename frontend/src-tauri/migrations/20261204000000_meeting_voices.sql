-- A voice is a row: lines point at voices by id, so merges and single-line
-- reassignments are reversible pointers instead of rewritten label strings.
-- transcripts.speaker stays as the cache of the resolved display label.
-- No foreign keys: the app does not rely on ON DELETE CASCADE, and every
-- deleting path removes dependent rows explicitly.

CREATE TABLE meeting_voices (
    id TEXT PRIMARY KEY,
    meeting_id TEXT NOT NULL,
    label TEXT NOT NULL,
    source_type TEXT CHECK (source_type IN ('mic', 'system')),
    person_id TEXT,
    merged_into_id TEXT,
    merged_at TEXT,
    merge_kind TEXT CHECK (merge_kind IN ('voice', 'contact')),
    created_at TEXT NOT NULL,
    UNIQUE (meeting_id, label)
);

CREATE TABLE transcript_voices (
    transcript_id TEXT NOT NULL,
    slot INTEGER NOT NULL,
    detected_voice_id TEXT NOT NULL,
    assigned_voice_id TEXT,
    PRIMARY KEY (transcript_id, slot)
);

-- 1. Existing contact links become voices.
INSERT INTO meeting_voices (id, meeting_id, label, person_id, created_at)
SELECT 'voice-' || lower(hex(randomblob(16))), meeting_id, speaker_label, person_id, datetime('now')
FROM person_speakers;

DROP INDEX idx_person_speakers_person_id;
DROP INDEX idx_person_speakers_meeting_id;
DROP TABLE person_speakers;

-- 2. Split every line's label on ' + ' into ordered, non-empty components.
CREATE TEMP TABLE migration_components AS
WITH RECURSIVE split(transcript_id, meeting_id, idx, part, rest) AS (
    SELECT id, meeting_id, 0, '', speaker || ' + '
    FROM transcripts
    WHERE speaker IS NOT NULL AND length(trim(speaker)) > 0
    UNION ALL
    SELECT transcript_id, meeting_id, idx + 1,
           trim(substr(rest, 1, instr(rest, ' + ') - 1)),
           substr(rest, instr(rest, ' + ') + 3)
    FROM split
    WHERE rest <> ''
)
SELECT transcript_id,
       meeting_id,
       part,
       row_number() OVER (PARTITION BY transcript_id ORDER BY idx) - 1 AS slot
FROM split
WHERE idx > 0 AND part <> '';

INSERT OR IGNORE INTO meeting_voices (id, meeting_id, label, created_at)
SELECT DISTINCT 'voice-' || lower(hex(randomblob(16))), meeting_id, part, datetime('now')
FROM (SELECT DISTINCT meeting_id, part FROM migration_components);

-- 3. The only point where a "detected" voice is guessed: it equals the label
-- at migration time, so undo can only go back to here.
INSERT INTO transcript_voices (transcript_id, slot, detected_voice_id)
SELECT c.transcript_id, c.slot, v.id
FROM migration_components c
JOIN meeting_voices v ON v.meeting_id = c.meeting_id AND v.label = c.part;

DROP TABLE migration_components;

-- 4. Capture track the voice was heard on; NULL when mixed or unknown.
UPDATE meeting_voices SET source_type = (
    SELECT CASE
        WHEN COUNT(*) = 0 THEN NULL
        WHEN SUM(t.source_type = 'mic') = COUNT(*) THEN 'mic'
        WHEN SUM(t.source_type = 'system') = COUNT(*) THEN 'system'
    END
    FROM transcript_voices tv
    JOIN transcripts t ON t.id = tv.transcript_id
    WHERE tv.detected_voice_id = meeting_voices.id
);

CREATE INDEX idx_meeting_voices_meeting_id ON meeting_voices(meeting_id);
CREATE INDEX idx_meeting_voices_person_id ON meeting_voices(person_id);
CREATE INDEX idx_transcript_voices_detected ON transcript_voices(detected_voice_id);
CREATE INDEX idx_transcript_voices_assigned ON transcript_voices(assigned_voice_id);

-- 6. Read-only compatibility view for readers that move in a later phase.
-- Merged-away voices are hidden: their lines show the target's name, so a
-- reader matching on the label would find no lines.
CREATE VIEW person_speakers AS
SELECT person_id, meeting_id, label AS speaker_label
FROM meeting_voices
WHERE person_id IS NOT NULL AND merged_into_id IS NULL;

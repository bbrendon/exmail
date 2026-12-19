-- The time span of a calendar item as sortable UTC seconds, so a calendar view reads the items that can intersect its window
-- (`Store::calendar_window`) instead of loading and parsing every appointment of the folder.
--
-- The columns are VIRTUAL generated columns over `props` (the JSON the typed calendar model is stored in): every path that writes
-- calendar properties (EWS, EAS, OWA, MAPI, migration import) goes through `item.props`, so none of them can forget to maintain
-- them and there is no pending state to backfill -- an index over a generated column is kept by SQLite itself on every write.
-- Adding a virtual column rewrites no row; building the partial indexes below is one pass over the table.
--
--   cal_start      `props.start` as Unix seconds (SQLite parses RFC 3339 with `Z` or an offset, fractions truncated); NULL when the
--                  item has no start or it is not a date and time.
--   cal_end        `props.end`, never before cal_start (the typed model reads a missing end as the start); NULL without cal_start.
--   cal_recurring  1 when `props.recurrence` is set. Occurrences, exceptions and deletions live in the master, which is why a
--                  series is always a candidate of a window: its range is not stored.
ALTER TABLE item ADD COLUMN cal_start INTEGER GENERATED ALWAYS AS (
    CASE WHEN json_valid(props) THEN CAST(strftime('%s', json_extract(props, '$.start')) AS INTEGER) END) VIRTUAL;
ALTER TABLE item ADD COLUMN cal_end INTEGER GENERATED ALWAYS AS (
    CASE WHEN cal_start IS NOT NULL THEN max(cal_start, COALESCE(CAST(strftime('%s', json_extract(props, '$.end')) AS INTEGER), cal_start)) END) VIRTUAL;
ALTER TABLE item ADD COLUMN cal_recurring INTEGER GENERATED ALWAYS AS (
    CASE WHEN json_valid(props) AND json_extract(props, '$.recurrence') IS NOT NULL THEN 1 ELSE 0 END) VIRTUAL;

-- Single items by start (end in the index: the range test needs no table row).
CREATE INDEX item_cal_range ON item(account_id, folder_id, cal_start, cal_end) WHERE cal_start IS NOT NULL;
-- Series masters.
CREATE INDEX item_cal_recurring ON item(account_id, folder_id) WHERE cal_recurring = 1;
-- Appointments whose start SQLite cannot read: the window query hands them to the caller, which decides (normally empty).
CREATE INDEX item_cal_nostart ON item(account_id, folder_id) WHERE cal_start IS NULL AND substr(item_class, 1, 15) = 'IPM.Appointment';
